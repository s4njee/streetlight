# NOW-2: the KDE host on the shared desktop service

Planned on 2026-12-17 from the working tree, including uncommitted changes. Backlog item:
[NOW-2](backlog.md#now-finish-whats-started).

**Goal.** `streetlight-host` runs its sessions through `host-core`'s `desktop::Service`, like
the Mac host, instead of its own session code in [server.rs](crates/host/src/server.rs).
Features then land once and reach both hosts.

**Done when:**
- KDE implements `DesktopPlatform`.
- The session code in `server.rs` is gone.
- `scripts/e2e.sh` and `scripts/loss-matrix.sh` match a baseline recorded before the change.

## What exists

Both hosts already share the bottom two layers:

| Layer | KDE host | Mac host |
|---|---|---|
| QUIC, pairing, the wire (`host-core` `control.rs`) | Shared | Shared |
| UDP media, FEC, encryption, probes (`host-core` `media.rs`) | Shared | Shared |
| **Sessions:** who owns the stream, permissions, chat and file rooms, adaptive bitrate, keyframes, audio encoding | `AppState` in `server.rs`, about 1,000 lines | `desktop::Service` in `host-core` |
| Capture, encoding, input, audio capture | `capture/`, `encode.rs`, `video.rs`, `input.rs`, `audio.rs` | Swift, through the C interface |

Only the session layer is duplicated. The capture, encoder and input code stay where they are.

**xv has already written most of the KDE platform.** `~/Projects/xv/crates/xv-server/src/linux.rs`
has `Kde`, a `DesktopPlatform` built on `streetlight-host`'s own `capture`, `encode`, `video`,
`input` and `audio` modules (about 600 lines, plus `linux/curtain.rs` and `linux/window.rs`).
It already covers:
- mirroring the main output, and virtual displays that match the viewer's layout
- curtain mode
- gamescope games and Steam's library
- audio as PCM (`AudioCapture::start_pcm_layout`), so 5.1 and 7.1 work
- controller input and rumble
- input-only sessions
- H.264 4:4:4
- following the service's bitrate, frame-rate and keyframe requests with a control thread

The plan starts from that code rather than writing a platform from scratch.

## Gaps

What the KDE host does today, and where it stands on the service path.

| KDE host today | Service | xv's `Kde` | Work |
|---|---|---|---|
| Mirror the main output | Yes | Yes | None |
| Virtual monitor at the viewer's size | Yes, as a one-monitor layout | Yes, but only when `kscreen-doctor` is installed | Allow plain virtual displays without it; only curtain and multi-monitor layouts need it |
| Choose one display, or **All** with input limited to real screens | Display list fixed in `Config` | No | **Service:** a `DesktopPlatform::displays()` hook, read on every request. **Platform:** `Source::Region` for All, input regions, and the watcher that disconnects when the layout changes |
| Apps from `settings.json` on a KWin virtual output: window placement, focus on press, `stop_on_disconnect` | Yes: older viewers' app list already includes the platform's apps for devices with the app grant | gamescope and Steam only | **Platform:** KWin apps with `placement.rs` and `app.rs` |
| Cursor sent separately (`cursor_metadata`), so the viewer draws it without lag | Always off | Cursor drawn into the video | **Service:** add cursor support. The platform hands over snapshots, and the service sends the datagrams and bitmap stream (move `cursor_task`). **Platform:** `CursorMode::Metadata` |
| Text clipboard (`clipboard.rs`) | Yes, through the platform | No | **Platform:** `clipboard_available` and `clipboard` |
| Pause sharing from the web page, and resume | `halt()` closes for good | n/a | **Service:** `set_sharing(bool)`, which refuses starts and disconnects viewers while paused, but keeps the listener |
| Local file picker blocks remote input while it's open | No | No | **Platform:** a picker gate that releases held keys and drops input. The web page asks the platform |
| Web page and scripts read `output_name`, `last_feedback`, app status and bitrate from `/api/status` | `Status` has none of these | n/a | **Service:** the latest viewer feedback and the current bitrate in `Status`. **Host:** the web status merges `Service::status()` with the platform's own (output name, app, compositor) |
| Portal mode (`serve --portal`: GNOME and others) | No | No | A second platform, `Portal`: blocking approval, SDR only, at most 1920×1080 at 30 fps, input through RemoteDesktop, disconnect when the portal is revoked |
| Settings: render node, rate control, embedded cursor, maximum bitrate, adaptive bitrate on or off, HDR metadata | Partly, in `Config` | Fixed values | Map `Settings` to `Config` and the platform. Add `adaptive_bitrate` to `Config` |
| Codecs from the render node | `Config.codecs` and `hardware_video` | `hardware_encode_profiles` | None |
| Adaptive bitrate, keyframes, chat, files, rumble, sealed probes | Yes | Yes | None |

### Trusted devices

Both hosts keep their identity and devices in `~/.config/streetlight`, and the identity file is
compatible. The devices file is not:

- KDE writes `clients.json` as `{"clients": [...]}`. The service reads and writes a bare array,
  and refuses the KDE file.
- The service checks two grants the KDE host never had: `gamepad`, for controllers, and `apps`, for
  launching. Every device paired with KDE has both off, so controllers and the Pi's game launcher
  would stop working after the switch.
- New devices on KDE get view, control and audio (`Permissions::legacy()`). The service's
  default is view and audio.

## Decisions

These are recommendations; each changes what the steps below do.

1. **Where the KDE platform lives.** Move xv's `Kde` into `streetlight-host`, under
   `crates/host/src/desktop/`, and have xv use it from there (a separate change in xv). Two copies
   would drift apart again, which is the problem NOW-2 exists to fix.
2. **Existing devices keep what they can do today.** On first load of the KDE format, grant
   `gamepad` and `apps` to every device that has control. Mark the file as migrated so this
   happens once.
3. **New devices keep KDE's current default** (`Permissions::legacy()`), set through
   `Config::new_device_permissions`. Changing it is TRUST-1, and it should be a visible decision of
   its own, not a side effect of a refactor.
4. **The devices file keeps the format it was read in.** The service accepts both formats and
   writes back the one it found, so going back to an older build doesn't lose your devices.
5. **Portal mode moves too, last.** The old session code can't be deleted until it does.

## Steps

Each step is its own commit and leaves the host working. Until step 6 the old path stays the
default, and the new one runs with `streetlight-host serve --service`.

**Step 0 · Baseline (S).**
- Commit the work in the tree now (rumble, the docs, sealed probes). Much of it is in `server.rs`.
- Run `scripts/e2e.sh` and `scripts/loss-matrix.sh` on the current host and record the numbers in
  `docs/TESTING.md`. The loss matrix hasn't been run since the probe change.

**Step 1 · Close the service's gaps (M). Done.** All in `host-core`, each with a test against the
fake platform in `tests/desktop_service.rs`:
- `DesktopPlatform::supports_display_selection` and `display_list`, read on every request and capped
  at the configured maximum size
- cursor metadata: `supports_cursor_metadata`, `StreamFormat::cursor_metadata` and
  `Service::cursor`. The service sends positions and each new shape, as the KDE host's
  `cursor_task` did. A game's own display keeps its cursor in the picture
- `Service::set_sharing` and `Status::sharing`
- `Status::bitrate_kbps` and `Status::feedback`
- `Config::adaptive_bitrate`, on by default
- both devices formats, with the one-time grant migration

Older viewers' app list needed nothing: it already lists the platform's apps for a device with
the app grant, which the migration gives. The Mac host's Swift code decodes only the status fields
it knows, and its config keeps adaptive bitrate on. xv builds `StreamFormat` by hand, so it needs
`cursor_metadata: false` when it moves to this version.

**Step 2 · Bring in xv's platform (M). Done.**
- `crates/host/src/desktop/` holds xv's `Kde` with `curtain.rs`, `window.rs`, `held.rs` and the
  Linux half of `steam.rs`, on the host crate's own modules. Names that said xv now say
  Streetlight, including the Steam launch wrapper it recognises (`streetlight-host`); the
  `steam-run` command itself is NOW-3.
- `serve --service` opens the service from `settings.json` (`desktop::Host`): the encoders on the
  render node, HDR metadata when there is a 10-bit encoder, 240 fps, the maximum bitrate, adaptive
  bitrate, live frame-rate changes, and `Permissions::legacy()` for new devices. The service is
  opened before the web server's runtime and halted after it, on Ctrl+C or SIGTERM, so a curtain
  always gives the monitors back.
- Its web API so far: `/api/status` in the KDE host's shape (with the virtual output's name),
  `/api/pair`, `/api/sharing` and `/api/viewer/disconnect`. `streetlight-host pair` works
  unchanged.
- Checked on the live desktop (2026-12-17): the video part of `e2e.sh` against `serve --service`
  gave 468 frames at 60 fps and 37 Mbit/s, none lost, a clean decode, sealed probes, and a status
  with the stream and the viewer's report. The virtual monitor was gone afterwards. The step 0
  run had 464.

**Step 3 · KDE features in the platform (L). Done.**
- **KWin apps.** Apps in `settings.json` with a command run on the stream's own monitor, with a
  script placing their windows there. When mirroring, they run wherever KWin puts them.
  `stop_on_disconnect` applies when the stream ends. Games still use gamescope at their own size.
- **Display selection.** One monitor captures at its pixel size. All captures the desktop at the
  densest monitor's scale, up to 2×; input in the gaps between screens is dropped.
  - A single display (or our own virtual one) that moves keeps input mapped to it.
  - The stream ends if that display goes, or if anything in the layout changes during All. The
    old host also ended a chosen single display's stream on any change.
- **Cursor and clipboard.** Cursor metadata goes to viewers that ask for it, unless
  `embed_cursor` is off. The desktop's text clipboard is answered for the current stream only.
- **Focus and the file picker.** A press focuses the stream's monitor when a placement script is
  loaded. `Kde::hold_input` lets go of held input and drops remote input while a file picker is
  open; the web page uses it in step 4.
- **Without `kscreen-doctor`**, one virtual display still works where KWin places it. Several
  monitors and curtain mode still need it.
- **Settings.** `rc_mode` and `embed_cursor` are read, and streams may be up to 8192 on a side as
  before.
- **What the e2e found in the service.** Both fixes are in host-core with tests; the Mac host is
  unchanged.
  - `Config.new_device_controllers_and_apps`: a newly paired device that may control also gets
    the controller and app grants. Without it, gamepads didn't work for new devices.
  - `DesktopPlatform::supports_touch`: the service advertised no touch and dropped it.
- **Tests.**
  - The old host's competing-start and chat-epoch checks are service tests now. Its clipboard
    and rumble checks were already covered there.
  - The All input gate and the picker hold are unit tests in `desktop/kde.rs`.
- **Checked on the live desktop (2026-12-17):** `e2e.sh` passed in full against
  `serve --service`, and the loss matrix matched the baseline (docs/TESTING.md).

**Step 4 · Web page and scripts on the service (M). Done.**
- `web.rs` serves the whole page API from the service: status, PIN, devices, sharing,
  disconnect, chat, files (the page's picker and the `files` command) and settings.
- `files.rs` works with either host through a small `LocalFiles` trait. On the service, the
  picker holds remote input with `Kde::hold_input`.
- **Device grants.** The page shows Controllers, Launch apps and Curtain mode for each device on
  a host that offers them (status `grants`). Without these switches, turning control off and on
  would leave a device without controllers, because the service drops that grant with control.
- **Settings** are saved at once. Apps, the cursor and the rate control apply from the next
  stream. The name, GPU, bitrate cap, adaptive bitrate and HDR metadata need a restart, and the
  page says so.
- `scripts/web-api.sh` checks the API live in a private network namespace.
- **Checked on the live desktop (2026-12-17):** `web-api.sh` passed, `e2e.sh` passed in full
  against `--service`, and the loss matrix matched step 0 (docs/TESTING.md).
- Switching `serve` and the installed unit to the service is still step 6.

**Step 5 · Portal mode (M). Not started; step 6 went first.** A `Portal` platform for
`serve --portal`. Check it on a GNOME or wlroots session, as the portal path was checked before.
Since step 6 went first, this step also finishes the deletion:
- `AppState` and the rest of `server.rs`, with its tests
- the old web router (`web::run`)
- `tests/web_api.rs`: port its security test to the desktop router
- `examples/desktop_lab.rs`: move it to `desktop::Host`, or drop it

**Step 6 · Switch over (M). Done, apart from the deletion, which moved to step 5.**
- `serve` runs the desktop service; `--service` is gone. `serve --portal` still runs `server.rs`,
  which is now portal mode's code, its tests and the lab example. Trimming it before step 5
  replaces it would mean editing portal code this KDE desktop can't run.
- One gap from xv's code is closed. KScreen can reset a new monitor's scale, or KWin move it,
  just after it appears. For a single virtual monitor, the platform now puts it back each
  second, up to five times, as the old host did.
- Updated: `ARCHITECTURE.md`, the host-service section of `docs/PROTOCOL.md`, the README's host
  table and `backlog.md`.
- **Checked on the live desktop (2026-12-17):** `web-api.sh`, `e2e.sh` and `loss-matrix.sh` on
  plain `serve` all passed and matched step 0 (docs/TESTING.md).
- **Not run:** the Pi viewer launching Steam, and a gamescope game. Both start games on the
  desktop.
- The installed `streetlight-host` (`~/.cargo/bin`) switches when it is reinstalled.

**Afterwards, in xv:** drop its copy of `Kde` and use `streetlight-host`'s.

## What KDE gains

The shared service already implements the following, so the KDE host offers each one once the
platform does its part:

| Feature | Platform work |
|---|---|
| Curtain mode | Done in xv's code |
| Input-only sessions | Done in xv's code |
| Virtual monitors matching the viewer's layout | Done in xv's code |
| H.264 4:4:4 | Done in xv's code |
| 5.1 and 7.1 audio | Done in xv's code |
| Steam library with artwork | Done in xv's code |
| Live frame-rate change, resize without restarting | Set `live_video_quality`; the control thread already applies the frame-rate limit |
| Wake-on-LAN, and waking through this host | `send_wake` |
| Images and HTML on the clipboard | `rich_clipboard_available`, in `clipboard.rs` |
| Controller grant per device | None |

That covers most of the "No" column in the backlog's feature table.

## Risks

- **The service runs its own Tokio runtime.** The KDE host's `main` is async, and dropping a
  runtime inside another one panics. Shut the service down from a blocking thread.
- **Portal approval blocks.** `start` waits for the person to approve in a system dialog, while
  holding the service's lifecycle lock. Today's code holds its own lock the same way, and
  `control.rs` runs starts on blocking threads, so nothing else changes. It needs a timeout
  regardless.
- **One input stream per connection.** The service reads one; the KDE host accepted several.
  Every viewer in this repo sends input through `client-core`, which opens one
  (`input_worker.rs`), so only an outside viewer could notice.
- **Behaviour that is easy to lose:** focus following a click on the stream's monitor, refusing
  input on the gaps between screens in All, and releasing held keys before the file picker opens.
  Each needs a test in step 3.
- **This is the live desktop.** Follow plan.md §0.1: the test runs need your `streetlight-host`
  service stopped (the ports are fixed), and input only through the gated self-test.

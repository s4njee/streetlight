# gamescope as a capture source

**Goal.** An app stream (a game, or Steam Big Picture) runs inside its own
headless gamescope, sized to the stream, instead of on a KWin virtual
monitor. The game sees only that one display, so:

- it can't open on the PC's own monitors (Forza, 2e2bdb9–50d6ddb);
- it doesn't share a compositor with the desktop's monitors (the
  frame-rate drop after the primary-monitor change);
- it doesn't need KDE. Desktop streams keep KWin's virtual output.

**Not the goal.** HDR. gamescope's PipeWire stream is 8-bit (BGRx or
NV12), and its headless backend reports no HDR support
(`HeadlessBackend::SupportsHDR() = false`). The HDR path (`hdr.rs`) stays
KWin-only.

Facts below come from gamescope's source at 865a71c (2026-11-09) and the
3.17.0 package. CachyOS's build links libei, so the input server below
exists.

---

## 1. What gamescope gives us

| | gamescope (`--backend headless`) | What streetlight does with it |
|---|---|---|
| Display | One virtual output of `-W`×`-H` at `-r` Hz; nothing on the PC's screens | Width, height and fps from the client's request, as the KWin output is now |
| Video | A PipeWire `Video/Source` node named `gamescope`, from the gamescope process (its client's `pipewire.sec.pid`). It offers **BGRx** and **NV12** (BT.601/709, limited or full range), as DMA-BUF with the **linear** modifier only (or memfd). It paints on its vblank while a consumer is connected | `capture/pipewire.rs` connects to it by node ID, as to KWin's node. Find the node whose client's `pipewire.sec.pid` is our gamescope's PID (checked by the kernel; the node itself carries no PID) |
| Keyboard and mouse | **No libinput in headless mode**, so uinput keyboards and mice are *not* seen by gamescope. They'd reach KWin and the desktop instead. gamescope runs a libei server (`GamescopeInputServer`, pointer, absolute pointer, keyboard, button and scroll) at `$XDG_RUNTIME_DIR/<wayland-display>-ei`, and exports it to its children as `LIBEI_SOCKET` | A libei sender (`reis`, pure Rust) for keyboard and mouse during gamescope streams. The uinput keyboard and mouse device stays silent then, so no keystroke reaches the desktop |
| Gamepads | Games read evdev and hidraw directly, whatever the compositor | uinput gamepads unchanged |
| Cursor | Not painted into the PipeWire frame (only the focus and override windows are), and no cursor metadata | The client draws it from the pointer position the host injected (absolute moves). No shape: an arrow. Fine for Big Picture and pad games; mouse-driven games see their own cursor if they draw one |
| Audio | Games use the same PipeWire or Pulse server as now | `audio.rs` unchanged |
| Focus | `paint_pipewire` follows the focused app (or a Steam app ID the consumer asks for) | Nothing to place: one app, one display |

## 2. Two ways a game ends up in gamescope

Steam allows one client per user. While the desktop's Steam runs, a
second `steam` started inside gamescope just hands its URL to the running
one, and the game opens on the desktop. So:

**A. streetlight starts gamescope (G1).** A new per-app field,
`"compositor": "gamescope"` (default `"kwin"`). The host runs
`gamescope --backend headless -W w -H h -r fps [-e] -- sh -c '<command>'`
in the app's process group, so the stop and leave policies (APPS.md)
apply to gamescope and the game together. This covers non-Steam games
(Wine, emulators, native) and Big Picture *when the desktop's Steam isn't
running* (`-e -- steam -gamepadui`). If Steam is running, the host refuses
with "quit Steam on the PC first", rather than letting the game open on
the desktop.

**B. Steam starts gamescope, streetlight finds it (G3).** The host's own
wrapper goes in a game's Steam launch options:
`streetlight-host steam-run %command%`. If Steam can't find `streetlight-host` on its
`PATH`, give the full path, such as `"/home/you/.cargo/bin/streetlight-host" steam-run %command%`.
The host streams a Steam game this way only when the active Steam account's launch
options for it have exactly this form; otherwise it starts the game in its own gamescope
(section A), which needs Steam closed on the PC.
- When no streetlight stream is waiting, it just `exec`s `%command%`, so playing on the PC is unchanged.
- When an app stream asked for that game (the host leaves a short-lived note at `$XDG_RUNTIME_DIR/streetlight/launch`), it `exec`s `gamescope --backend headless -W … -H … -r … -- %command%` and reports its PID to the host over a Unix socket.

The host then attaches to that gamescope's node and libei socket. The app
command for such a game is `steam steam://rungameid/<id>`, through the
desktop's running Steam.

A covers the cases without Steam. B covers Forza and Cyberpunk the way
they're actually run, with Steam open.

## 3. Changes in streetlight

- **`config.rs`:** `App.compositor: Compositor { Kwin, Gamescope }`, plus optional `gamescope_args` (extra flags such as `--framerate-limit`, `-F fsr`). Config validation rejects `gamescope` when `gamescope` isn't on `PATH`.
- **`capture/gamescope.rs` (new):**
  - `Gamescope::start(cmd, w, h, fps)` spawns it, or `attach(pid)` for B.
  - It waits up to 10 s for the PipeWire node whose client's `pipewire.sec.pid` matches, and for the `-ei` socket.
  - It returns a `ScreencastHandle`-like value with `node_id`, the libei socket path and the PID.
  - `virtual_output::Source` grows a `Gamescope` variant, so `video.rs` keeps one path.
- **`capture/pipewire.rs`:**
  - Offer the `LINEAR` modifier for XRGB8888, and NV12 alongside RGB.
  - With NV12 from gamescope, import straight to an NV12 VA surface and skip the VPP colour conversion. gamescope already did it on its GPU, so that's one copy fewer.
  - Ask for BT.709 limited range, so the colour signalling matches the encoder's.
- **`input.rs`:** an `InputSink` trait with two implementations, `Uinput` (now) and `Libei`. The session picks `Libei` for keyboard, mouse and touch-as-pointer while the source is gamescope; gamepads always go through uinput. `kwin_set` and placement aren't called for gamescope streams.
- **`server.rs`:** no KWin virtual output and no `placement::Placement` for a gamescope app. `/api/status` reports `compositor`, the gamescope PID and the node.
- **`streetlight-host steam-run` (G3):** the wrapper in section 2B (`capture/gamescope/steam.rs`), plus the host's launch note and socket.
- **Docs:** APPS.md gets the `compositor` field, the Steam rule and the launch-option recipe; ARCHITECTURE.md gets the second source.

## 4. Stories

**G0 — Spike (S). Done 2026-11-12, passed** (TESTING.md, "gamescope G0 spike"):
linear BGRx imports and encodes at 1080p60 (3.5 ms) and 4K60 (11.2 ms), the node is
matched to its gamescope by `pipewire.sec.pid`, and libei keys and clicks arrive at
the right pixel. The original steps were: install gamescope (`pacman -S gamescope`; the user
runs it). By hand:
- `gamescope --backend headless -W 1920 -H 1080 -r 60 -- vkcube`;
- `pw-dump` shows the `gamescope` node;
- the existing PipeWire capture example connects to it at BGRx linear and NV12;
- a `reis` test client types into a `foot` running inside gamescope, while nothing reaches the desktop.

Write the numbers in TESTING.md. **Stop if** VA can't import gamescope's
linear buffers on the RX 9070 XT, or libei input doesn't arrive. Then
this plan changes before any host code does.

**G1 — Host starts gamescope (M). Done 2026-11-12** (TESTING.md,
"gamescope G1"): vkcube streamed to the iPad at 2732×2048@60. Two choices made while building it:
gamescope apps always stop with their stream (a headless game left running is out of
sight), and keyboard, mouse and touch were dropped until G2 rather than sent to the
desktop. The libei socket lookup moved to G2, which is the first to need it.
The original story: Section 2A and the config, capture
and server changes in section 3, with RGB only.
- [x] An app with `"compositor": "gamescope"` streams to the iPad. vkcube ran at 2732×2048@60 (above the 1440p60 target). No window appeared on the PC's monitors and KWin created no virtual output. An emulator is still to try.
- [x] On stream end, no gamescope process is left (`pgrep -a gamescope` is empty). Changed from the plan: gamescope apps always stop with the stream, so `false` doesn't apply to them. Changed again by GAME-2: they are kept running for `game_keepalive_secs` after the stream, then quit ([APPS.md](APPS.md#keeping-a-game-running)).
- [ ] Big Picture with Steam not running is still to try. With Steam running, the host refuses with a clear message (checked through `capture-test`).

**G2 — Input through libei (M). Host side done 2026-11-12** (TESTING.md, "gamescope G2");
the iPad check is still to run. As built:
- `capture/gamescope.rs` finds the libei socket as the listening `…-ei` Unix socket among gamescope's own descriptors (`/proc/PID/fd` against `/proc/net/unix`), not from a child's environment: no child needs to exist yet, and the kernel says whose it is.
- `input/ei.rs`: a `reis` sender on a thread of its own (it answers gamescope's events while no input comes), fed by a channel. The `Injector` sends a gamescope stream's keyboard, mouse, wheel and touch there and keeps uinput for gamepads, rather than a general `InputSink` trait: there's one alternative sink, chosen per stream.
- gamescope's device has no touch (its EIS code says so), so the first finger is the pointer and left button.
- Absolute positions are in the focused surface's pixels, so they're mapped to the app's size (`-w`/`-h`, else the output's). Windows smaller than that, which gamescope scales, get taps off target; games fill it.

The original story: the `InputSink` split. Keyboard, mouse
and wheel from the iPad and the Linux client reach the game. During the
stream, nothing typed on the client reaches the desktop (checked with a
focused text field on the desktop). Gamepads behave as before.

**G3 — Steam games with Steam open (M).** `streetlight-host steam-run`, the launch
note and the attach path. In place since 2026-12-17; `crates/host/tests/steam_run.rs` checks
the wrapper against a fake host and a fake gamescope. Not yet checked with real games:
- [ ] Forza and Cyberpunk, with `streetlight-host steam-run %command%` as launch options, start from the iPad's app list into gamescope.
- [ ] Started from the PC with no stream, they play on the desktop as before.

**G4 — NV12 straight through (S).** Skip VPP when gamescope sends NV12.
Measure host encode time and the GPU load against G1's RGB path at 4K60
and 1440p120 (TESTING.md).

**G5 — Cursor (S). Done 2026-12-21 (GAME-7).** The client-drawn pointer from injected absolute
positions (section 1), and hidden after 3 s without mouse input. `scripts/gamescope-pointer.sh`
checks it.

## 5. Risks and open questions

1. **Linear-only buffers.** gamescope renders the PipeWire frame into a linear buffer. At 4K that's more memory bandwidth than a tiled one, and VA's import of linear RGB on RDNA4 is the first thing G0 checks.
2. **Headless bugs.** gamescope's headless backend has had rendering bugs (for example, only the pointer being drawn, issue 1707). G0 pins a version that works, and the host logs the gamescope version for each stream.
3. **The Steam rule (section 2)** is a constraint of Steam, not of streetlight. G3's wrapper is the way around it. Steam's own `-gamepadui` inside gamescope only works with the desktop's Steam closed.
4. **Frame pacing.** gamescope paints the stream on its own vblank (`-r`), and the game's frame limiter interacts with it. G1 measures the jitter against the KWin path's numbers.
5. **HDR.** It would need gamescope's PipeWire HDR (issue 2126) and HDR in its headless backend. That's out of scope; KWin is still the HDR route.

Testing follows plan.md section 0.1: the PC is the user's live desktop.
No test types into its windows, every process the tests start is stopped
by PID, and installing gamescope is the user's step.

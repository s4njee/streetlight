# Streetlight Windows client backlog

## Goal

Run `streetlight-host` on this Linux PC (CachyOS, KDE Plasma Wayland, RX 9070 XT)
and a native **Windows viewer** on a second machine, for two jobs:

1. **Steam gaming.** Pick a game or Big Picture on the Windows machine. Play with a
   controller or keyboard and mouse, at the Windows monitor's native resolution and
   refresh rate, with low latency and game audio.
2. **Desktop remote use.** See and control the Plasma desktop from Windows like a
   VNC replacement. That covers display choice, fit or 1:1, a host cursor that
   tracks, clipboard, files, and reconnect.

**In scope:** the Windows viewer, and the host-side work these two jobs need.
**Out of scope:** a Windows *host* (plan-desktop.md DT-402 stays deferred),
streaming over the internet without a VPN, relays, and accounts. A WireGuard or
Tailscale address typed into the viewer is the supported way in from outside the LAN.

This backlog expands plan-desktop.md **DT-401** (Windows viewer) into buildable
stories. It does not block the Linux/macOS parity work there.

---

## Where things stand (2026-12-07)

| Piece | State | What it means for Windows |
|---|---|---|
| Host pipeline (KWin virtual output → VA-API → HEVC/AV1/H.264 → FEC/UDP) | Working, measured | Unchanged. Windows asks for its own size and fps |
| `client-core` (QUIC, pairing, reassembly, input worker, stats) | Working on Linux, Apple, Android | Not yet built for `x86_64-pc-windows-msvc`. A check from Linux fails at once because `ring` needs MSVC `lib.exe`. `file-io` (rustix) is already gated to Unix/Apple. `store.rs` and `proto/net.rs` restrict key-file permissions under `#[cfg(unix)]` only |
| Linux viewer (`client-linux`) | GTK4 + WebKitGTK + VA-API dmabuf | Not portable: GTK, Wayland, dmabuf. Its **bridge commands, Opus/cpal audio, and gilrs gamepad code** carry over |
| Shared viewer UI (`web/client/index.html`) | Used on Linux/Pi | Calls `window.webkit.messageHandlers.streetlight`. WebView2 needs a small shim. It has no clipboard, chat, or file UI yet (Mac and Android do those natively) |
| Steam on the host | Big Picture through KWin placement works. gamescope G1/G2 done | G3 (Steam games while desktop Steam is open) and G5 (gamescope cursor) are open. No Steam library import |
| Gamepads | One Xbox-360-style uinput pad per controller, buttons and axes | The host sends rumble, and the Linux and iOS viewers play it. No gyro or touchpad |
| Desktop features | Display list, all displays, mirror/virtual, client-drawn cursor, clipboard, chat, files (host side; files partly) | The Windows viewer has to implement each one |
| HDR | Guarded and off: this KWin rejects 10-bit capture | Stretch only |
| Audio | Stereo Opus, 5 ms | Stereo only |

---

## Architecture decision

**A native Rust app, `crates/client-windows`**, beside `client-linux`, reusing
`client-core` directly. No C ABI hop is needed: the Linux client already proves the
Rust API, and most of its non-GTK code carries over.

| Concern | Choice | Why |
|---|---|---|
| Language / bindings | Rust + `windows` crate (windows-rs) | Same toolchain as the rest. Official Microsoft bindings |
| Window | Plain Win32 window (`CreateWindowExW`), per-monitor DPI aware v2 | Full control of raw input, fullscreen, and the swap chain. winit hides raw-input details games need |
| Decode | FFmpeg (`ffmpeg-sys-next`) with the **D3D11VA** hwaccel | Same FFmpeg code shape as `client-linux/decode.rs`. Talks to the GPU driver directly, so the "HEVC Video Extensions" Store package isn't needed (Media Foundation would need it). H.264/HEVC/AV1 as the GPU supports |
| Present | D3D11 **flip-model** swap chain (`FLIP_DISCARD`, frame-latency waitable object, `ALLOW_TEARING` when the user turns off vsync) and a pixel shader for NV12/P010 → RGB | The decoded texture never leaves the GPU. Flip model plus waitable keeps present latency at about one frame |
| UI | **WebView2** showing `web/client/index.html`, with a JS shim that maps `window.webkit.messageHandlers.streetlight.postMessage` to `window.chrome.webview.postMessage` | One UI bundle for Linux, Pi, and Windows. The WebView2 runtime ships with Windows 10/11 |
| Audio | `opus` + `cpal` (WASAPI shared, low-latency buffer) | Same as `client-linux/audio.rs` |
| Gamepads | `gilrs` (Windows.Gaming.Input / XInput) first; SDL3 for DualSense/Switch Pro (WIN-607) | gilrs is already used and covers Xbox pads |
| Keyboard | Raw Input / `WM_KEYDOWN` scan codes → evdev `KEY_*` table; optional low-level hook (`WH_KEYBOARD_LL`) while focused and in control | The protocol carries evdev codes, so the host's layout decides characters. The hook grabs Win and Alt+Tab when the user wants them on the host |
| Mouse | Absolute (desktop) through `WM_MOUSEMOVE` mapped to video bounds; relative (games) through Raw Input with `ClipCursor` and a hidden cursor | Raw Input gives unaccelerated counts for mouse-look |
| Settings / identity | `%APPDATA%\Streetlight\` (identity, hosts, settings) | Per-user profile with its default ACL. See WIN-103 |

**Shared code.** Before WIN-2xx, move the platform-neutral parts of
`client-linux` (bridge command dispatch, settings schema, audio sink, gamepad snapshot)
into a small `crates/client-shell`. `client-linux` and `client-windows` then differ
only in window, decode, present, and native input. Don't fork `bridge.rs`.

---

## Milestones

| Gate | Deliverable | Exit check |
|---|---|---|
| W0 | Windows machine ready | Toolchain builds a hello-world Rust/D3D11 binary on it. Specs recorded |
| W1 | Shared crates build and test on Windows | `cargo test -p streetlight-proto -p streetlight-client-core` passes on Windows |
| W2 | View-only slice | Desktop stream from this PC at 1080p60 HEVC on Windows, paired by PIN, 5 minutes with 0 decode errors |
| W3 | Playable | Keyboard, mouse (abs and relative), Xbox pad, and audio work. A controller game and a mouse-look game are both playable through Big Picture |
| W4 | Daily-use app | WebView2 UI, discovery, saved hosts, settings, fullscreen, stats overlay |
| W5 | Steam done right | Steam games launch from the Windows app list with desktop Steam open, at native refresh, with rumble |
| W6 | Desktop remote parity | Display picker, 1:1/fit/pan, cursor, clipboard, chat, files, reconnect |
| W7 | Installed and verified | Installer, firewall, upgrade path, 30-minute soak, loss matrix, docs |

W2–W4 are the critical path. W5 (host side) can be built in parallel with W2–W4.

---

## WIN-E0 · Windows machine and toolchain

**WIN-001: As a developer, I can build and run Streetlight on the Windows machine.**
Acceptance:
- **User steps:** install Visual Studio 2022 Build Tools (C++ workload and the
  Windows SDK), rustup (`x86_64-pc-windows-msvc`), Git, CMake, and enable the
  OpenSSH server so this PC can drive builds over SSH. The same pattern is used for
  the Mac at 192.168.1.133.
- Pin an FFmpeg dev build (BtbN LGPL shared, or vcpkg `ffmpeg[avcodec]`) and document
  `FFMPEG_DIR`. The binary ships the matching DLLs.
- `scripts/windows/build.ps1` builds from a clean checkout. Optionally, cross-check
  from Linux with `cargo xwin check` (the user accepts the MSVC CRT/SDK licence).
- Record in `docs/WINDOWS-DEVICE-MATRIX.md`: Windows edition and build, CPU, GPU and
  driver, D3D11VA decoder profiles (H.264, HEVC Main/Main10, AV1), monitor resolution,
  refresh and HDR capability, and network path (wired or Wi-Fi, link rate).

**WIN-002: As a maintainer, I can test without touching anyone's live desktop.**
Acceptance: follow plan.md §0.1 and docs/TESTING.md. Input tests on the host go to
the gated probe window or a gamescope probe, never the user's apps. The Windows side
uses an isolated `%APPDATA%` profile (`SL_DATA_DIR`) and a separate test identity.

## WIN-E1 · Portable shared crates

**WIN-101: As a maintainer, `proto` and `client-core` build and pass their tests on Windows.**
Acceptance:
- `cargo test -p streetlight-proto -p streetlight-client-core` passes on the
  Windows machine.
- Fix whatever MSVC breaks, such as `socket2` options, `routes.rs` resolution off
  Apple, and `mdns-sd` interface enumeration.
- `now_us()` uses the `Instant` fallback (already the case off Linux). Check that the
  QUIC clock-offset estimate still gives sane latency numbers.
- The `ffi.rs` and `file_exchange` cfgs stay as they are until WIN-704.

**WIN-102: As a maintainer, the viewer's platform-neutral code lives in one place.**
Acceptance:
- Extract `crates/client-shell` from `client-linux`: bridge command dispatch
  (`discover`, `connect`, `pair`, `apps`, `displays`, `start`, `stop`, `stats`,
  `quit`), settings load/save, the Opus/cpal audio sink, and gilrs pad → `GamepadState`.
- The data directory is a parameter: `data_dir()` → XDG on Linux, `%APPDATA%\Streetlight`
  on Windows.
- `client-linux` behaviour is unchanged. `scripts/e2e.sh` and `scripts/check-bridge.mjs`
  pass before and after.

**WIN-103: As a Windows user, my viewer identity key is private to my account.**
Acceptance: on Windows, the identity and pinned-host files live under the user's
profile. Create them with an owner-only DACL (or DPAPI-wrap the private key) instead
of the silent no-op the `#[cfg(not(unix))]` path is now. A test reads back the ACL.
A changed host fingerprint is still refused before streaming.

## WIN-E2 · View-only vertical slice (W2)

**WIN-201: As a Windows user, I can connect to the host by address and pair.**
Acceptance:
- `streetlight-client-windows <host>` connects and shows the 4-digit PIN.
- Approving it on the host (web UI or `streetlight-host pair <PIN>`) pairs.
  Restarting reconnects without a PIN.
- A wrong PIN, a refused connection, an unreachable address, and a changed host
  identity each give a distinct message.

**WIN-202: As a Windows user, I see the Plasma desktop decoded on the GPU.**
Acceptance:
- D3D11VA decodes HEVC Main and H.264 into NV12 textures. A shader converts with the
  stream's matrix and range (BT.709 limited by default), presented through a
  flip-model swap chain.
- Advertise only the codecs the decoder actually opens (probe each one at startup).
  Auto picks AV1 → HEVC → H.264 from the intersection.
- Ask for a `virtual_display` at the window's or monitor's physical pixel size.
- Report the decoder (adapter name, profile) in the log and stats.
- Pass: 1080p60 Desktop for 5 minutes with 0 decode errors, and a forced IDR
  (`RequestIdr`) recovers the picture.
- Then 1440p60 and 4K60 if the monitor has them. Measure decode p95 and
  capture → present latency with the existing latency report.

**WIN-203: As a Windows user, the picture stays current under loss.**
Acceptance: keep bounded mailboxes on both the decode and present sides; drop old
frames and never queue them. After a missing reference frame, hold the last good
picture until the IDR arrives. Device-lost (`DXGI_ERROR_DEVICE_REMOVED`, driver update)
recreates the device and requests an IDR. Run the `SL_TEST_DROP`/`BURST`/`REORDER`
impairments at 2 % and 10 % and record the results next to the Linux ones in
docs/TESTING.md.

## WIN-E3 · Input, audio and controllers (W3)

**WIN-301: As a player or desktop user, my keyboard types on the host as if it were plugged in.**
Acceptance:
- A table maps Windows scan codes (with the E0/E1 extended prefixes) to evdev
  `KEY_*`, covering letters, digits, F1–F24, navigation, numpad, media keys,
  left/right modifiers, and ISO/JIS extra keys.
- Hold, auto-repeat, and modifier chords reach the host. Check this in the gated
  probe and with a German layout on the host (Y/Z, ISO key).
- All keys are released on focus loss, minimise, disconnect, and leaving control.
- **"Send system keys to host"** (default on in fullscreen, off windowed) installs
  `WH_KEYBOARD_LL` only while the stream window is focused and in control. Win,
  Alt+Tab, and Alt+Esc then go to the host. Ctrl+Alt+Del can't be captured; say so
  in the menu.

**WIN-302: As a desktop user, the mouse lands where I point.**
Acceptance:
- Absolute mode maps client pixels → `MouseAbs` 0..65535 over the *displayed* video
  rect, after letterboxing, 1:1 pan, and DPI scale. Clicks in the letterbox are
  dropped.
- Buttons 1–5 and high-resolution wheel (`WM_MOUSEWHEEL` delta 120 = one notch,
  horizontal too) work.
- The host cursor is drawn by the client from cursor metadata (shape stream plus
  position datagrams) at display rate, over the video, with the right hotspot
  and DPI. The local Windows cursor is hidden over the video.

**WIN-303: As a player, mouse-look works in games.**
Acceptance:
- Pointer lock (Ctrl+Alt+Shift+M, and automatically when the host app's cursor is
  hidden if WIN-505 lands) registers Raw Input (`RIDEV_NOLEGACY` off, `RIDEV_INPUTSINK`
  off), confines with `ClipCursor` to the window, hides the cursor, and sends
  unaccelerated `MouseMove` deltas.
- Losing focus releases the lock and the clip.
- Test with a mouse-look game in gamescope and on KWin: no drift and no acceleration
  (Windows "Enhance pointer precision" doesn't apply to raw counts).

**WIN-304: As a player, my Xbox controller works in Steam and games.**
Acceptance:
- gilrs on Windows enumerates Xbox One/Series pads over USB and Bluetooth. Each maps
  to its own `GamepadState.id`. Hot-plug sends `GamepadDisconnected`.
- Steam on the host sees an Xbox 360 pad per controller. Big Picture navigation, the
  Guide button (opens the Steam overlay), and both sticks and triggers work.
- Two controllers at once show up as two players in a local-multiplayer game.
- Pads are only read while the stream window is focused (an option to allow
  background, off by default).

**WIN-305: As a player, I hear the game with no lag build-up.**
Acceptance:
- Opus 48 kHz stereo is played through WASAPI (cpal) with a bounded buffer
  (≤ 30 ms target), Opus PLC on loss, and drop-on-overflow.
- Survives a default-device change (headphones plugged in, Bluetooth connects) by
  reopening the stream.
- Mute and volume in the stream menu. Underrun counters appear in stats.

## WIN-E4 · The app around the stream (W4)

**WIN-401: As a Windows user, I use the same launcher UI as the Linux client.**
Acceptance:
- WebView2 shows `web/client/index.html` from embedded resources. The shim script
  injected at document start provides `window.webkit.messageHandlers.streetlight`, so
  the page is unchanged.
- Replies come back through `ExecuteScriptAsync` / `PostWebMessageAsJson` in the same
  shape as `bridge.rs`.
- The webview is hidden while streaming, so the swap chain is the only thing composited.
- `scripts/check-bridge.mjs` gains a Windows run, or the same contract test runs
  against `client-shell`.

**WIN-402: As a Windows user, I find my PC on the LAN or type its address.**
Acceptance:
- mDNS discovery of `_streetlight._udp` lists the host. When the Windows firewall
  blocks it, the UI says so and the address field still works.
- Saved hosts keep their pinned identity across address changes. Recents are shown
  first.
- IPv4, IPv6, hostnames, and `host:port` all work, including over WireGuard or
  Tailscale.

**WIN-403: As a Windows user, I pick what to stream and how.**
Acceptance:
- The app list shows Desktop, Steam Big Picture, and the host's other apps.
- Settings: resolution (default the current monitor's native size), fps (default its
  refresh, including 120/144/165 when WIN-503 lands), codec (Auto/AV1/HEVC/H.264),
  bitrate preset, FEC %, pacing (off on wired, on for Wi-Fi), vsync on/off
  (tearing allowed), and audio on/off.
- Settings persist under `%APPDATA%`.

**WIN-404: As a Windows user, fullscreen and the stream menu behave predictably.**
Acceptance:
- F11 and Alt+Enter toggle borderless fullscreen on the window's current monitor,
  with no mode change.
- Ctrl+Alt+Shift+V opens the stream menu (refresh picture, take or release control,
  pointer lock, fit/1:1, stats, mute, disconnect). Ctrl+Alt+Shift+Q ends the stream.
- These shortcuts work even while system keys are being captured.
- Moving the window between monitors with different DPI keeps it sharp and keeps
  pointer mapping correct.

**WIN-405: As a player, I can see why a stream feels bad.**
Acceptance: the stats overlay (toggle in the menu) shows codec, size and fps,
bitrate (requested vs current adaptive), RTT, frames lost/rebuilt, IDRs, decode
time, capture → present latency p50/p95, and audio underruns. Plus a "copy
diagnostics" action that excludes keys, PINs, and host addresses.

## WIN-E5 · Steam gaming on the host (W5)

These stories are host work on this PC. They help every client, but Windows is the
reason to do them now.

**WIN-501: As a player, Steam games start into a stream while desktop Steam is open.**
Acceptance: finish **gamescope G3** (docs/GAMESCOPE.md §2B).
- `streetlight-host steam-run %command%` in a game's launch options runs the game in a headless
  gamescope sized to the stream when a stream asked for it, and runs it normally
  otherwise.
- Forza Horizon and Cyberpunk start from the Windows app list and never appear on
  the PC's monitors.
- Started on the PC with no stream, they play locally as before.
- The KWin + placement path stays available per app. Record which path each test game
  uses in docs/APPS.md.

**WIN-502: As a player, my Steam library appears in the app list without hand-editing.**
Acceptance:
- The host reads `~/.local/share/Steam/steamapps/libraryfolders.vdf` and each
  library's `appmanifest_*.acf`, and offers installed games as apps
  (`steam steam://rungameid/<id>`, compositor per WIN-501).
- Tools, runtimes, and Proton entries are excluded.
- Optional box art comes from Steam's local `librarycache`, served to the client
  over the control channel (new optional `streetlight/4` extension, ignored by older
  clients).
- The host web UI can hide entries.
- Imported apps are refreshed at host start and on request, and never overwrite
  hand-made apps.

**WIN-503: As a player with a high-refresh monitor, I get its refresh rate.**
Acceptance:
- A stream request for 120/144/165 Hz creates a KWin virtual output at that rate (or
  gamescope `-r`), and the host encodes at it.
- Measure host encode time at 1440p144 and 4K120 on the 9070 XT, and client decode
  time on the Windows GPU.
- If KWin can't create the mode, the host falls back to the nearest supported rate
  and reports it in `StreamStart`. The client shows the actual rate.
- *Host side done by GAME-3 (2026-12-20):* KWin virtual monitors get a custom mode at the
  asked rate (gamescope already ran at `-r`). `StreamStart` carries the rate the capture really
  gives. 1440p at 120, 144 and 165 measured; 4K120 encode time and the Windows client are left.

**WIN-504: As a player, I feel rumble.**
Acceptance:
- Done on the host: each uinput pad declares `FF_RUMBLE`, and the host answers games'
  uploads, erases and play events and sends `GamepadRumble` datagrams. Older clients ignore
  them, so nothing is negotiated.
- The Windows client reads them with `Client::take_gamepad_rumble` and plays them through
  gilrs force feedback, or XInput/WGI vibration if gilrs doesn't support it on Windows.
- A game with rumble (or `fftest` against the uinput node) is felt on the Windows pad.
- Old clients keep working.

**WIN-505: As a player, the cursor is right in every kind of game.**
Acceptance:
- Finish **gamescope G5**: draw the client-side pointer from injected absolute
  positions, hidden after 3 s without mouse input.
- On the KWin path, when the cursor metadata reports a hidden cursor for a while in a
  relative-mouse game, offer automatic pointer lock (the "automatic pointer-grab
  detection" item in README's open list). It's off by default for desktop streams.

**WIN-506: As a player, one launch path just works with a controller.**
Acceptance: picking Steam Big Picture from Windows with only a controller in hand
reaches a game and back with no keyboard needed. With desktop Steam closed it opens in
gamescope (`-e -- steam -gamepadui`, G1's unchecked item). With desktop Steam open it
goes through the placement path. Leaving the stream with `stop_on_disconnect: false`
leaves Steam running.

## WIN-E6 · Desktop remote parity (W6)

**WIN-601: As a desktop user, I choose which host screen I see.**
Acceptance: the launcher lists shareable displays (E6 extension). Choose one monitor,
All displays, or a new virtual monitor at the Windows window's size. Switching resets
input state. A display that disappears returns to the refreshed picker. Gaps in All
displays aren't clickable (docs/DESKTOP-DISPLAYS.md).

**WIN-602: As a desktop user, small text is readable.**
Acceptance: Fit to window and Actual pixels (1:1) with scroll-to-pan (Alt+scroll pans
while in control). Verify 14–28 px test text at 1:1 on a 100 % and a 150 %-scaled
Windows monitor. No stretching or cropping.

**WIN-603: As a desktop user, I copy and paste text both ways.**
Acceptance:
- Implement the negotiated plain-text clipboard channel on Windows (`OpenClipboard`
  / `CF_UNICODETEXT`).
- Send only on an explicit action or the host-granted auto mode. Never send the
  pre-session clipboard on connect.
- 64 KiB UTF-8 limit, loop suppression, and per-direction grants.
- Add the same controls to `web/client` so the Linux client gets them too.

**WIN-604: As a desktop user, I can chat and send files.**
Acceptance:
- Chat in the stream menu panel (session-scoped, never steals remote focus).
- File and folder send/receive through the Windows file dialogs, with progress,
  cancel, collision handling, and partial-file cleanup.
- This needs a Windows port of `crates/file-io`, which is rustix-only today: Win32
  `CreateFileW` with `FILE_FLAG_OPEN_REPARSE_POINT`, reject reparse points escaping
  the destination, and Windows reserved names (`CON`, `NUL`, trailing dots and spaces).
- Video and input stay smooth during a 1 GB transfer.

**WIN-605: As a desktop user, a Wi-Fi blip doesn't end my session.**
Acceptance: transient loss reconnects with 1, 2, 4, then 8 s backoff, cancelable. It
resumes view-only and never replays input. Revocation, an explicit stop, or a changed
identity doesn't retry (docs/DESKTOP-ACCESS.md).

**WIN-606: As a desktop user, I start view-only and take control on purpose.**
Acceptance: the host's per-device grants are honoured. A view-only grant hides input
controls and the host rejects input anyway. "Take control" is explicit after connect
and after every reconnect.

**WIN-607 (optional): As a player, my DualSense or Switch Pro pad works too.**
Acceptance: add SDL3 (HIDAPI) as the Windows pad backend behind a setting, mapping to
the same `GamepadState`. Gyro and touchpad are out of scope until the protocol has a
pad type beyond Xbox 360.

## WIN-E7 · Packaging and verification (W7)

**WIN-701: As a Windows user, I install Streetlight like any app.**
Acceptance:
- An installer (WiX or Inno Setup; MSIX if signing is set up) installs the exe and
  the FFmpeg/opus DLLs.
- It adds a Start-menu entry, registers a Windows Firewall rule for the app (private
  networks only), and checks for the WebView2 runtime.
- Upgrade keeps `%APPDATA%\Streetlight` (identity and hosts). Uninstall leaves it
  unless the user ticks "remove my data".
- Code signing is a user decision (certificate cost). Unsigned builds show
  SmartScreen; document that.

**WIN-702: As a player, I can wake the PC from the couch.**
Acceptance:
- The host reports its wired MAC address(es) in the paired-host record (new optional
  field).
- The Windows launcher offers "Wake" for an offline saved host and sends a
  Wake-on-LAN magic packet to the LAN broadcast address.
- Document the host-side BIOS/NIC setting (`ethtool -s <if> wol g`) and that
  streetlight-host must start at login (systemd user unit plus autologin, or the
  desktop's own login).
- A locked Plasma screen stays a limitation: the host streams the signed-in session
  only.

**WIN-703: As a maintainer, I know the Windows client meets the bar.**
Acceptance, recorded in `docs/WINDOWS-DEVICE-MATRIX.md` and docs/TESTING.md:
- 30-minute 1080p60 and native-resolution/native-refresh soaks with audio: ≥ 99 % of
  frames presented, 0 decode errors, and the audio underrun count.
- The loss matrix at 2 %, 10 %, and burst, with reorder.
- Capture → present latency p50/p95 on wired and on Wi-Fi.
- A controller game for 30 minutes (rumble, two pads), a mouse-look game
  (no drift), and a desktop session (clipboard, file, display switch, reconnect).
- Compare with the Pi and iPad numbers in README. Untested combinations are listed as
  untested.

**WIN-704: As a maintainer, the docs cover Windows.**
Acceptance: README gets a "Windows viewer" section (install, first pairing, Steam
recipe, shortcuts). ARCHITECTURE.md gets the Windows decode/present path. APPS.md
gets the Steam import and `streetlight-host steam-run` recipe. plan-desktop.md DT-401 links
here and is marked done when W7 passes.

---

## Stretch (after W7)

- **HDR on Windows.** The client side is straightforward: P010 → `DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020`
  swap chain with HDR10 metadata. It's blocked on the host: KWin 10-bit capture (README
  HDR row) or gamescope PipeWire HDR (GAMESCOPE.md risk 5). Re-check each KWin
  release.
- **5.1/7.1 audio** for games: `audio_channels` is already in `ClientCaps`. The host
  captures and encodes Opus multistream.
- **Microphone passthrough** for in-game voice chat: client WASAPI capture → Opus →
  a host PipeWire virtual source.
- **AV1 10-bit** and **4:4:4** for desktop text sharpness, where both GPUs support it.
- **Several hosts open at once** (plan-desktop.md DT-802).

## Open questions for the user

1. The Windows machine: Windows version, GPU, monitor resolution/refresh/HDR, and
   wired or Wi-Fi? This decides the default codec and refresh and whether WIN-503
   matters on day one.
2. Which controller(s)? Xbox only keeps WIN-607 optional.
3. Which Steam games are the acceptance set? Forza and Cyberpunk are named in
   GAMESCOPE.md; a mouse-look game is also needed.
4. Code-sign the installer, or accept SmartScreen warnings for personal use?
5. Build on the Windows box over SSH (recommended), or also set up `cargo xwin`
   cross-builds here?

## Suggested order

WIN-001 → WIN-101 → WIN-102 → WIN-201 → WIN-202 → WIN-301/302/304/305 → WIN-303
→ WIN-401–404 (W4). In parallel on the host: WIN-501 → WIN-506 → WIN-503 → WIN-504 →
WIN-502 → WIN-505. Then WIN-E6, then WIN-E7. WIN-103 and WIN-203 land before
anything is used outside a test.

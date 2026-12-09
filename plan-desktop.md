# Streetlight desktop remote access plan

## Product goal

Make Streetlight a remote desktop app people can use in place of a typical VNC app. Linux, macOS, and Windows can each **share a signed-in desktop** and **connect as a viewer**, in any combination. Use the existing Streetlight protocol and evolve it where needed. Compatibility with third-party VNC servers, viewers, and RFB is not a goal.

**Current build order:** Linux host → macOS viewer, then macOS host → Linux viewer, then E5 onward on Linux and macOS. M3 (both Windows roles) is deferred. Do not hold the remaining Linux/macOS parity work for Windows. Keep the existing Pi and iPad viewers working with Linux and avoid regressing the KDE game-streaming path.

### What parity means for the desktop release

| Area | Release commitment | Epic |
| --- | --- | --- |
| Connect and reconnect | LAN discovery, manual address, saved hosts, direct connections over a routed network or VPN, reconnect after a transient dropout | E1, E5 |
| View and control | Signed-in display sharing, keyboard and mouse, host shortcut handling, view-only mode, per-device permissions, visible host status and local disconnect | E2–E5 |
| Desktop ergonomics | Multi-monitor selection and all-displays view, HiDPI and correct pointer mapping, fullscreen, fit and 1:1 scaling | E6 |
| Exchange and assist | Bidirectional plain-text clipboard, bidirectional file and folder transfer, session chat, stereo system audio and mute | E7 |
| Shared access | One controller with additional view-only viewers, plus a viewer that can keep separate connections to multiple hosts | E8 |
| Daily use | Installable host and viewer on each desktop OS, diagnostics, upgrade path, and repeatable cross-platform tests | E9 |

The comparison set is [TigerVNC's viewer](https://tigervnc.org/doc/vncviewer.html), [RealVNC's viewer and server controls](https://help.realvnc.com/hc/en-us/articles/360002251297-RealVNC-Server-Parameter-Reference), and [UltraVNC's file-transfer and chat features](https://uvnc.com/products/ultravnc/18-ultravnc-features.html). This is parity for everyday desktop access and help sessions, not every feature of every VNC product. Remote printing, viewer-side recording, and a browser viewer are follow-ons. Pre-login, lock-screen control, headless sessions, Windows secure desktop/UAC control, cloud accounts and relays, and automatic port forwarding are outside this plan. Streetlight-specific features such as HDR, gamepads, multitouch, app launch, and virtual monitors remain available where already supported. They are not required on every platform for desktop parity.

## Milestones

| Gate | Deliverable | Exit check |
| --- | --- | --- |
| M1 | **Linux host → macOS viewer** on the existing wire protocol | Pair and reconnect over the LAN. Show one KDE display on the Mac at 1080p60 SDR, play audio, and pass focused keyboard/mouse and loss-recovery tests. No Mac host or Windows work is required. |
| M2 | **macOS host → Linux viewer** | Share one physical Mac display from a signed-in session. The existing Linux viewer receives video and audio and controls a test window. Permission denial, lock, and local disconnect behave correctly. |
| M3 | **Windows viewer and host (deferred)** | When resumed, test Linux host → Windows viewer and Windows host → Linux viewer independently, then both directions between macOS and Windows. |
| M4 | **Linux/macOS desktop parity** | Ship E5–E9 for Linux and macOS, exercise both cross-OS directions and same-OS smoke cases, and verify Pi/iPad compatibility. Extend the release matrix when M3 resumes. |

## Architecture and development

- **Share the Rust protocol and connection code.** Keep `crates/proto` and `crates/client-core` as the common packet, pairing, discovery, and receiver layers. Extract a portable host core when the Mac host needs it. Share authentication, session ownership, QUIC control, media packetization, pacing, loss recovery, and bitrate decisions. Isolate Linux/Apple/Windows build dependencies so a client-only build does not pull in a host SDK or Linux media libraries.
- **Put the host video boundary after encoding.** The backend owns selection, capture, and encoding and hands the host core encoded access units, keyframe state, and a monotonic capture timestamp. The core can request a keyframe, change bitrate, and stop the backend. Define a similar boundary for captured audio and platform input. Keep GPU surfaces inside each backend so KDE retains its DMA-BUF path. UDP segmentation is an optimization, not a requirement for identical wire packets.
- **Use the existing viewer boundary.** The Rust client delivers negotiated stream info plus video/audio to native renderers. Start the Mac viewer with AppKit and the existing Rust C ABI. Reuse or share the iPad's Apple-compatible framing and rendering logic where it fits, without importing UIKit into macOS. Reuse common connection and settings UI where practical, and preserve the Linux/Pi renderers. Build the renderer from the host's actual stream description, not a stale saved codec or geometry preference.
- **Keep the `streetlight/3` fallback.** M1 and M2 use the existing single-display stream. E5 negotiates `streetlight/4` for host capabilities and session permissions, falling back to an unchanged v3 message sequence. Both versions enforce the host policy. H.264 SDR is the first interchange target. HEVC remains the Pi 5 hardware path. Translate existing evdev key codes at the native endpoints. Do not send new message variants to legacy clients.
- **Mac development machine.** The MacBook Pro at `192.168.1.133` is available over SSH for development. Use it for toolchain and SDK checks, builds, tests, and log collection in a scratch checkout. Record its macOS version, architecture, and Xcode/Rust toolchain before choosing minimum targets. Test actual presentation, permissions, audio, and input in its signed-in graphical session. An SSH build alone is not evidence that any of those work. Use a dedicated test window or display, isolated config and identities, and input disabled until the probe has focus. Follow the existing live-desktop test practices in [plan.md](plan.md) and [docs/TESTING.md](docs/TESTING.md).

## E1 · Portable foundation and compatibility baseline

**DT-101 — As a maintainer, I can build and test the shared client without platform-specific host dependencies.**  
Acceptance: Run the current KDE host and Linux client smoke checks before changing the boundary. Build `streetlight-client-core` and its C ABI on the Mac independently of Wayland, PipeWire, and VA-API. Capture baseline Linux/Pi frame, input, and recovery results. Dependency cleanup does not alter production pairing data or require a repo-wide rewrite.

**DT-102 — As an existing Streetlight user, I can keep using my paired devices through the desktop rollout.**  
Acceptance: Keep known-good fixtures for handshake, pairing, packet framing, encryption, FEC, and input. A matching build still connects with a saved identity. A changed fingerprint never silently replaces the pinned identity. Any unsupported protocol combination either uses an explicitly tested legacy mode or reports what needs upgrading before starting capture or injecting input. Add release compatibility tests before extending the wire protocol.

## E2 · M1 — Linux host → macOS viewer

M1 is implemented on `streetlight/3`. Build and verification details are in the [macOS viewer notes](clients/macos/README.md). The GUI follows Blackbird's desktop toolbar, sidebar, and status strip. The lab evidence covers real LAN streams from a dedicated KDE output and an isolated Gamescope input probe, rather than the user's everyday Linux desktop.

**DT-201 — As a Mac user, I can find or enter my KDE host and pair with it.**  
Acceptance: Connect by address first, then verify LAN discovery. Show the existing PIN challenge. Reconnect after restarting the Mac app without pairing again. A wrong or expired PIN, refused connection, or changed host identity yields a distinct message. No host-side protocol changes are needed for basic pairing.

**DT-202 — As a Mac user, I can see and hear the KDE desktop in a resizable window.**  
Acceptance: Build a native app using the Rust receiver and Apple video presentation. Start with H.264 SDR, one existing display, and 1080p60 test content. Validate colors, aspect, Retina resizing, video recovery after a forced keyframe, and stereo Opus playback with mute and a bounded audio queue. Verify an HEVC session when supported. Keep render backlogs bounded and cleanly cancel callbacks on disconnect.

**DT-203 — As a Mac user, I can control a Linux test window without affecting the desktop after leaving the viewer.**  
Acceptance: Test keystrokes, modifiers, click/drag, and wheel in the focused probe. Verify pointer mapping in a letterboxed Retina window and no forwarding from the menus or an unfocused window. Release held keys and buttons on focus loss, stop, or connection failure. Keep Linux virtual-output and Pi/iPad paths intact.

## E3 · M2 — macOS host → Linux viewer

Implemented. The Linux viewer decoded and displayed the signed-in MacBook's real screen over LAN. Synthetic tests exercised native H.264/HEVC encoding, Opus audio, and keyframe recovery. A separate KDE lab re-ran Linux → Mac after the transport extraction. Physical Mac input was not exercised.

**DT-301 — As a maintainer, I can use the same host session code on KDE and macOS.**  
Acceptance: Extract the host boundary described above without moving KDE-specific capture, layout, uinput, or VA-API into the shared core. Prove portable UDP send with and without segmentation and verify that dropped video, new joins, and encoder reconfiguration request a fresh decodable keyframe. Re-run M1 on the migrated Linux host.

**DT-302 — As a Mac user, I can intentionally share one signed-in display with a Linux viewer.**  
Acceptance: Provide a visible Start/Stop Sharing control and pairing approval on the Mac. Use [ScreenCaptureKit](https://developer.apple.com/documentation/screencapturekit/capturing-screen-content-in-macos) and [VideoToolbox](https://developer.apple.com/documentation/videotoolbox/vtcompressionsession) for capture and encoding. Normalize video output to the expected Streetlight access-unit format, with codec parameters where the viewer needs them to start or recover. Linux can pair, view, hear stereo audio, stop, and reconnect without an on-wire fork. Report capture denial and unavailable audio clearly.

**DT-303 — As the person at the Mac, I decide whether the remote viewer can control my desktop.**  
Acceptance: Request screen-capture and input-control permissions separately. Missing input permission permits a view-only session if viewing is allowed. Map incoming keys and pointer coordinates to the selected display and validate with a real, unprivileged test window. Lock, logout, user switch, permission loss, or local stop ends or suspends capture as appropriate, releases held input, and does not resume control without a new allowed session. No login-screen streaming or privilege bypass.

## E4 · M3 — Windows viewer and host

**DT-401 — As a Windows user, I can use the desktop viewer to control a Linux host.**  
Acceptance: Reuse `client-core` with a native [Media Foundation decode](https://learn.microsoft.com/en-us/windows/win32/medfound/h-264-video-decoder) and Direct3D presentation path. Pass the M1 connection, H.264, audio, HiDPI, focus, and recovery checks on Windows. Report the selected decode path and any fallback. Test Windows viewer → macOS host once the Linux pairing passes.

**DT-402 — As a Windows user, I can share a signed-in desktop with Linux and macOS viewers.**  
Acceptance: Add a Windows host backend using [Desktop Duplication](https://learn.microsoft.com/en-us/windows/win32/direct3ddxgi/desktop-dup-api) as the first capture candidate, [Media Foundation H.264](https://learn.microsoft.com/en-us/windows/win32/medfound/h-264-video-encoder), [WASAPI loopback](https://learn.microsoft.com/en-us/windows/win32/coreaudio/loopback-recording), and [SendInput](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-sendinput) for ordinary signed-in applications. Test monitor reconfiguration, network changes, firewall setup on a trusted network, lock, and UAC or elevated-window limitations. The host does not run as a privileged service to gain input access.

## E5 · Connection management, consent, and trust

Linux and macOS are the current test matrix. The [desktop access notes](docs/DESKTOP-ACCESS.md) cover v3/v4 compatibility, saved identities, view-only reconnects, pair-once access, and deliberately unavailable collaboration channels.

**DT-501 — As a viewer, I can save frequent hosts and recover a dropped connection.**  
Acceptance: Support named saved entries, recents, manual hostname/IP and optional port, plus automatic discovery where available. A saved host retains its trusted identity across address changes. LAN and routed/VPN direct connections work without discovery. Reconnect can be canceled, uses backoff, and never restores a revoked session, replays old input, or auto-accepts a changed identity.

**DT-502 — As a host, I can decide who can connect and what they can do.**  
Acceptance: Provide accept/deny prompts and an option to remember a trusted device. Show the connected device and active permissions, and allow immediate local disconnect and revocation. Enforce view/control, audio, clipboard read/write, file send/receive, and chat on the host. View-only does not implicitly grant clipboard, file, or chat access. Unauthenticated, non-owning, and revoked clients cannot use these channels. Keep management local, secrets in per-user protected storage, and existing pairing rate limits intact.

**DT-503 — As a host, I can tell whether my desktop is being shared.**  
Acceptance: Hosting is off by default on a fresh desktop install. Show whether the host is ready, sharing, paused, or blocked by permissions. Provide a local stop action even when the viewer is fullscreen. Optional launch at user sign-in is user-controlled. Closing or logging out releases capture, audio, input, and listeners as appropriate. Never open router ports automatically.

**DT-504 — As a viewer, I only see controls that the host and my session can use.**  
Acceptance: Negotiate host and viewer capabilities separately from the permissions granted to this session. Cover codecs, mirror/virtual display modes, input types, audio, and parity extensions. The connection picker uses capabilities to choose a compatible starting mode, and session controls update when permissions change. The host still rejects unsupported or denied requests independently of the UI. Test old/new combinations and unknown optional capabilities before rollout.

## E6 · Displays, input, and viewer controls

**Delivery and verification:** Linux/macOS display selection and viewer controls are implemented. KDE native mixed-DPI monitor switching and Labwc portal view-only capture are verified. Real multi-monitor Mac capture and control on a second Wayland compositor with a RemoteDesktop input grant remain unverified. See [the E6 support matrix](docs/DESKTOP-DISPLAYS.md#e6-verification).

**DT-601 — As a viewer, I can select a monitor or see all host displays.**  
Acceptance: Advertise the usable display list, geometry, scale, and capture limits. Use one selected display by default. Support switching displays and an all-displays view with correct mapping, including negative origins, rotation, and mixed DPI. If a requested display disappears or permission covers only some displays, identify what remains available, reset the stream cleanly, and do not send input using stale geometry. Support remote resizing only when the backend can do it and the user requests it. Viewer resize never silently changes physical monitor settings.

**DT-602 — As a viewer, I can work comfortably in a window or fullscreen.**  
Acceptance: Provide fit-to-window, 1:1 with pan/scroll where needed, and fullscreen with a reliable exit shortcut. Offer quality/bitrate presets and manual refresh without reconnecting where supported. Keep the cursor aligned while scaling and changing displays. Verify readable test text at 1:1 and no unwanted cropping or stretching.

**DT-603 — As a viewer, I can use the host's shortcuts and keyboard layout.**  
Acceptance: Test letters, modifiers, common editor shortcuts, scrolling, drag, and at least one non-US layout. Expose a way to send supported key combinations the local OS would otherwise intercept, and document unavailable combinations. Release injected keys/buttons after focus loss, mode changes, disconnect, and host stop. No background input forwarding by default.

**DT-604 — As a Linux user, I know whether my desktop environment supports hosting.**  
Acceptance: Keep KDE as the first supported Linux host. Add and verify a second Wayland compositor through the [XDG Remote Desktop and ScreenCast portals](https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.RemoteDesktop.html) where capture and input are available, with a usable codec fallback on the documented hardware. List tested compositor, GPU, and distribution combinations. Report unsupported portal/backends instead of claiming generic Linux compatibility. X11 hosting is a separately scoped adapter if needed.

## E7 · Clipboard, file transfer, chat, and audio

**DT-701 — As a user, I can copy plain text in both directions.**  
Acceptance: Transfer Unicode and multiline plain text on Linux, macOS, and Windows when allowed. Apply per-direction permission and size limits, suppress copy loops, and do not transmit the pre-session clipboard automatically. Disabling clipboard sharing takes effect immediately. Rich text, images, and files are not sent through this channel.

**DT-702 — As a user, I can send or receive files and folders without leaving the session.**  
Acceptance: Offer explicit source and destination selection, progress, cancel, errors, and overwrite confirmation. Confine writes to the selected destination, reject paths or links that escape it, handle platform filename rules, and do not expose a remote filesystem browser outside host-approved locations. Verify large transfers, directory contents, denied requests, and interrupted transfer cleanup. Use bounded, separately flow-controlled reliable streams so file transfer does not stall input or video.

**DT-703 — As a local user or remote helper, I can chat without taking control of the desktop.**  
Acceptance: Show a visible session-scoped chat for both sides when granted, including for a view-only guest with explicit chat permission. Opening or receiving a message never grabs remote keyboard focus. Bound message length and rate, do not retain chat by default, and close the channel on revocation or disconnect.

**DT-704 — As a viewer, I can listen to host audio or mute it independently.**  
Acceptance: Verify the shared stereo Opus contract, volume and mute, actual versus silent audio state, independent host permission, bounded jitter buffering and loss concealment, and recovery after audio device changes. If host audio is unavailable or disallowed, keep video usable and report why. No microphone forwarding is required.

## E8 · Shared sessions

**DT-801 — As a host, I can let two people see my desktop without letting both control it.**  
Acceptance: Support at least one controller and one simultaneous view-only viewer on the signed-in desktop. Show who is connected and let the host hand off or withdraw control. Use independent authenticated media and authorization state per peer. A second viewer cannot replace the controller, and a stalled viewer does not stall the active session. Verify input release on control handoff and independent clipboard/file/chat permissions.

**DT-802 — As a viewer, I can keep more than one host open.**  
Acceptance: Support separate windows or tabs with at least two live connections. Isolate trust, state, and media queues per connection. Only the focused, control-enabled session receives input. A reconnect or close in one window does not affect the others.

## E9 · Verification, packaging, and release

**DT-901 — As a maintainer, I can verify interoperability and diagnose failures on real hardware.**  
Acceptance: Run shared tests on Linux, macOS, and Windows, plus reproducible native build jobs. For each milestone record the OS, GPU, codec, mode, build, permissions, and network. Test every directed cross-OS pairing against the parity matrix and the legacy Pi/iPad paths against their compatibility promises. Exercise clean LAN, seeded random/burst loss, reordering, reconnect, failed authorization, device revocation, display changes, and resource teardown. Run sensitive UI tests in a test session with synthetic content. Export useful logs and stats without clipboard, chat, PIN, keys, or desktop contents.

**DT-902 — As a user, I can install, launch, update, and remove Streetlight like a desktop app.**  
Acceptance: Provide a desktop entry and documented dependency/install path on Linux, a signed and [notarized macOS app](https://developer.apple.com/documentation/security/notarizing-macos-software-before-distribution) for public distribution, and a signed Windows installer. Offer Connect and Share This Computer from the desktop experience without requiring a terminal. Test first install and upgrade, preserve paired identities and permissions as appropriate, document undo/uninstall, and verify startup and firewall behavior. Publish the supported OS versions and architectures based on the hardware actually tested.

**DT-903 — As a maintainer, I can tell when the release is ready.**  
Acceptance: On each of the six directed cross-OS pairings, verify the parity table and run a 30-minute 1080p60 SDR moving-pattern test on a clean LAN, with at least 55 presented fps on average and no decoder errors. Then verify bounded recovery using the existing loss/reorder harness or its platform equivalent. Record frame delivery, clock-synced latency where measured, audio underruns, and CPU/GPU use. Compare Linux/Pi results with the pre-change baseline and investigate regressions before shipping. Mark unsupported or untested combinations explicitly rather than inferring support from a green build.

## After desktop parity

- **Viewer-side recording:** An authorized viewer can record a session to a local file with a visible indicator and no recording enabled by default.
- **Remote printing:** A user can send a document to a local printer through an explicit, per-session permission and preview workflow.
- **Browser viewer:** A user without a native install can join a signed-in sharing session if a separately designed gateway can retain device trust, permissions, and useful performance.

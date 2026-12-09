# Streetlight Android client implementation plan

## Goal and scope

Build a native Android **viewer** for Streetlight. A phone or tablet can connect to a signed-in Linux or macOS host, watch a selected display, and use the remote desktop when the host grants control. Start on the Samsung tablet, then validate the phone layout and another Android device before claiming broad support.

Use the Streetlight protocol, not VNC/RFB. This plan covers Android only. The standalone iPhone/iPad app is a separate native client that can reuse core changes and fixtures from this work. Android hosting, screen recording, cloud accounts and relays, and background remote control are out of scope. Windows host testing stays deferred.

## Architecture

- **App.** Create `clients/android` using Kotlin, Jetpack Compose, Gradle, and the Android SDK/NDK. Follow the [Blackbird design reference](#design-reference--blackbird) below.
- **Shared Rust core.** Reuse [client-core](crates/client-core) and [the protocol crate](crates/proto) for pairing, trust, QUIC control, media receive/authentication, loss recovery, and session events. Build an Android shared library behind a thin JNI adapter. Keep Android SDK code out of the portable core and Linux host dependencies out of the Android build.
- **Native media.** Pass negotiated stream information and encoded access units to a dedicated decode worker. Configure [MediaCodec](https://developer.android.com/reference/android/media/MediaCodec) from the negotiated format and render to a native `SurfaceView` embedded in Compose. Decoded pixels never cross JNI or Compose state. Bound the compressed-frame queue and reuse buffers. Use stereo Opus and native Android playback when the host grants audio.
- **Capabilities and permissions.** Prefer `streetlight/4`, honor advertised extensions and session grants independently, and preserve the existing `streetlight/3` fallback. Start with hardware H.264 SDR. Add HEVC after testing profile, resolution, and frame-rate support on real devices. AV1 and HDR are follow-ons. Never assume a decoder is suitable because its name appears in a codec list.
- **Session state.** Keep one active viewer session initially. The app owns the surface and input focus, while Rust owns the transport. Use a session generation to discard stale callbacks after stop, reconnect, rotation, or display switch. Start and reconnect in view-only mode.

## Design reference · Blackbird

Use **Blackbird at `~/Projects/blackbird`** as the primary design reference for the Android app. Review its `design/tokens.json`, `web/ui/src/styles/tokens.css`, and `web/ui/src/features/statusbar/` before building the Compose theme. Translate the design into native Compose components without taking a runtime dependency on Blackbird or its web UI.

| Blackbird pattern | Streetlight Android adaptation |
| --- | --- |
| Charcoal surfaces, thin dividers, and amber emphasis | Use a near-black canvas, layered charcoal panels, and amber for the primary action and active selection. Use labeled states as well as color for errors and control permissions. |
| Sidebar and compact toolbar | On the Samsung tablet in a wide window, use a host list beside the selected host or session. On phones and narrow split-screen windows, use a single-column host list and a full-width viewer with a touch-friendly toolbar. Keep control mode and disconnect easy to find. |
| Quiet status strip with a connection indicator | Show connection state and view-only versus control at a glance. Put resolution, codec, and link stats in the strip on wide layouts and behind a compact status control on phones. |

Keep the reference's restrained visual hierarchy, but use Android-sized touch targets, text scaling, TalkBack labels, and visible keyboard focus. Review the host picker, PIN prompt, and active viewer in both wide and narrow layouts on the Samsung tablet before closing AND-503.

## Milestones

| Gate | Deliverable | Exit check |
| --- | --- | --- |
| A0 | Samsung tablet bring-up | Build an arm64 debug APK from the repo, authorize the development workstation, and install and launch on the tablet. Record its model, Android/One UI version, ABI, and hardware decoder capabilities. |
| A1 | View-only vertical slice | On the tablet, manually connect and pair with the KDE Linux host first, then the macOS host. Show native H.264 video on both, starting with 720p30. Stop cleanly and reconnect with the saved trust. No input is sent. |
| A2 | Daily-use viewer | Add LAN discovery, profiles, trackpad gestures, keyboard and pointer support, fit and zoom, display selection, and stereo audio. Verify both hosts, including Linux and Mac shortcut behavior. |
| A3 | Android beta | Exercise the tablet, a phone from a second device family, and supported Android versions. Check recovery, 1080p60 on capable hardware, lifecycle, accessibility, and clean upgrade. Produce a signed beta artifact and publish the tested matrix. |
| A4 | Host-dependent parity | Add clipboard, file exchange, chat, and joining shared sessions as the corresponding desktop protocol and host features land. A1–A3 do not depend on E7 or E8. |

## AND-E1 · Device setup and native foundation

**A0 / AND-E1 verified.** The debug APK built, installed, and launched on the Samsung SM-X230 using USB ADB. The tablet reported Android 16 (API 36), One UI build property `80500`, and arm64-v8a. The readiness screen detected `c2.mtk.avc.decoder` and `c2.mtk.hevc.decoder`. Three on-device tests passed against the isolated Streetlight bridge fixture over Wi-Fi. They covered successful pairing and pinned reconnect, cancellation while approval was pending, negotiated metadata, H.264-framed and Opus packet delivery, permission-gated input, and ending or restarting a stream without stale packets. These were transport tests, not playback from a real Linux or macOS host. See the [Android build and test guide](clients/android/README.md).

**AND-101 — As a developer, I can build and run Streetlight on the attached Samsung tablet.**  
Acceptance — Document Android SDK, NDK, JDK, Rust target, and Gradle setup. Use the project wrapper and pin toolchain versions. Once the owner enables USB debugging and approves this workstation, use `adb devices -l` to confirm the intended tablet. Install only the debug app and record OS/ABI/decoder information using app diagnostics or ADB. USB is for build and debug, and the first streaming test uses the tablet's normal Wi-Fi route to the host. An unavailable tablet does not block emulator UI work, but an emulator is not evidence of real decode performance. See [Android's hardware device guide](https://developer.android.com/studio/run/device).

**AND-102 — As a maintainer, I can reuse client-core without a second protocol implementation.**  
Acceptance — Package the Rust library for arm64 first. Add an emulator ABI if needed for CI. Cover connect, pair, negotiated format, bounded media delivery, stats, input, and stop through integration tests. Blocking connect and pairing stay off the UI thread. Stop and cancellation are idempotent, callbacks cannot use disposed handles, and stale generations never present frames or forward input.

## AND-E2 · Connect, pair, and manage hosts

**A2 progress.** The Samsung tablet discovered the isolated KDE host through Android NSD. A separate on-device test used the isolated Mac synthetic host to verify profile creation, nickname and route edits, a pinned reconnect, refusal of a changed fingerprint, and forgetting a profile. The same test decoded stereo Opus and advanced a muted Android AudioTrack with the decoded PCM. The API 36 phone emulator also recovered its pinned session after a 7.5-second QUIC outage without opting back into control. Physical audio route changes still need verification.

**AND-201 — As a viewer, I can reach a host by address.**  
Acceptance — Accept IPv4, IPv6, and hostnames with an optional port. Make a wrong address, unreachable network, no shared codec, and host denial distinguishable. Verify manual pairing and subsequent connection with each existing host, including cancel and retry without freezing the UI. Direct addresses also work on a routed network or VPN when reachability and OS policy permit.

**AND-202 — As a viewer, I can discover available hosts on my LAN.**  
Acceptance — Find `_streetlight._udp` services through Android [Network Service Discovery](https://developer.android.com/reference/android/net/nsd/NsdManager). Merge rediscovery with saved profiles only after identity is verified. Handle local network permission and system service selection per the supported OS and target SDK. Explain denied access, stop browsing when the picker closes, and keep address entry visible without implying it bypasses Android's network permission. See [Android local network permissions](https://developer.android.com/privacy-and-security/local-network-permission).

**AND-203 — As a viewer, I can trust and reconnect to the right computer.**  
Acceptance — Reuse four-digit PIN pairing and honor host choices to remember, allow once, or deny. Keep private identity material in app-private storage and exclude it from backup. Save host pins, aliases, recents, and preferred addresses without treating address changes as identity changes. Reject a saved host fingerprint mismatch before starting a stream or sending input. Cancelable backoff applies to transient transport failures only. Do not auto-pair or auto-reconnect after denial, revocation, policy change, or explicit stop. A resumed session remains view-only.

## AND-E3 · Native video and audio

**A1 verified on Samsung SM-X230.** KDE Wayland → Android presented 9,016 frames at 1280 × 720 over five minutes with zero decode errors. macOS ScreenCaptureKit → Android presented 1,762 frames at 1112 × 720 over five minutes with zero decode errors, preserving the Mac display's aspect ratio. Both negotiated H.264 at 30 Hz and used the tablet's `c2.mtk.avc.decoder`. The quieter Mac desktop delivered fewer frames than the moving KDE test pattern. Each test manually approved a fresh PIN, disconnected, and reconnected to the same pinned identity without pairing again. No host input was sent. The Mac test used an isolated lab app with the user's screen recording approval and a temporary UDP forward between the two LANs.

**Codec expansion.** The Samsung negotiated HEVC Main at 720p30 and 1080p60 against the synthetic host. In the 30-minute 1080p60 moving-pattern test, the hardware MediaTek decoder presented 107,536 frames at 59.72 fps with zero decode errors. When an HEVC stream delivered unusable frames, the viewer stopped that generation, negotiated H.264 on the same pinned connection, and resumed view-only with no new PIN. The optional codec and frame-rate choices restart the stream. Bitrate presets retain their separate live update path.

**AND-301 — As a viewer, I can see a desktop promptly on both hosts.**  
Acceptance — Render one H.264 SDR display from Linux and macOS on the Samsung tablet. Configure the decoder from the actual stream description, correctly recognize codec configuration and keyframes, preserve aspect ratio, and report actual stream dimensions and codec. Log connection-to-first-presented-frame time and frame counts. A1 passes after five continuous minutes per host at the 720p30 test setting with no decoder errors on clean Wi-Fi.

**AND-302 — As a viewer, I recover after network loss or a surface change.**  
Acceptance — Bound queues to keep the picture current. Do not present dependent frames after a missing reference frame until recovery. Request a fresh keyframe after decoder reset, manual refresh, or format change as needed. Test loss and reordering with the existing harness or a repeatable equivalent. Rotation and app resume recreate or reattach the surface as required without stale frames or duplicated decode workers.

**AND-303 — As a viewer, I can choose a picture quality my device can sustain.**  
Acceptance — Offer data-saver, balanced, and sharp presets that respect host and decoder caps. Update bitrate live when supported and clearly distinguish any change that restarts the stream. Probe HEVC by profile and size, verify it on the tablet if offered, and fall back to a fresh H.264 negotiation when possible if startup fails. Keep H.264 usable on a device without HEVC.

**AND-304 — As a viewer, I can hear the desktop or mute it independently.**  
Acceptance — Decode the negotiated stereo Opus stream and play through Android's audio output with bounded buffering. Keep video usable with audio denied, missing, muted, or interrupted by Android audio focus. Verify silent versus unavailable status, Bluetooth or wired route change where available, and teardown on stop. No microphone permission or return audio is needed.

## AND-E4 · Touch, keyboard, and session control

**Verified on Samsung SM-X230, Android 16.** The viewer started view-only and required an explicit control action. An isolated Streetlight fixture played H.264 and logged exactly the expected primary and secondary clicks, long-press drag, scroll, modifier chord, basic IME typing, deletion and Enter, direct touch, and the held Shift release after window focus loss. No events were sent after focus loss or by taps before opting in. The fixture logged input without injecting it into any desktop. Physical keyboard and pointer devices, a non-US keyboard layout, real Linux and macOS editor shortcuts, and DeX or freeform are still unverified.

**AND-401 — As a touch user, I can operate a desktop without a mouse.**  
Acceptance — Use trackpad-style touch by default when control is enabled. Cover primary click, two-finger secondary click, drag, and two-finger scrolling with discoverable controls. Distinguish pinch/pan from remote clicks and scrolling. For hosts or display modes without relative pointer support, use an absolute cursor mapping instead. Add optional direct touch only when negotiated. Android system navigation remains available.

**AND-402 — As a viewer, I can use an on-screen or external keyboard.**  
Acceptance — Provide a keyboard toolbar with Esc, Tab, arrows, and modifiers. Map physical keyboards to evdev positions so the host's layout decides the characters. Test editor shortcuts on Linux and macOS and one non-US layout. Validate ordinary typing, deletion, and Enter with the Android IME. If composition or Unicode text cannot be represented by the current key protocol, report the limitation and keep text injection separate from physical key handling. Add an explicit paste action when the host supports it.

**AND-403 — As a tablet user, I can use a mouse or trackpad.**  
Acceptance — Test primary and secondary click, wheel, drag, focus, and pointer alignment on the Samsung tablet with a connected pointer device. Absolute coordinates use the displayed video bounds after letterboxing, zoom, pan, and rotation. Do not click outside the picture or into gaps between monitors. Test Samsung DeX or freeform windowing if the attached tablet supports it. Mark either path unverified if no suitable fixture is available.

**AND-404 — As a viewer, I can stop controlling the remote computer immediately.**  
Acceptance — Host grants and local control state must both allow input. Release held keys and buttons on focus loss, local pause, menu entry, switch, Android backgrounding, disconnect, and stop. When transport has already been lost, the host's session teardown is the release path. After recovery, require a new explicit control action. Verify view-only sessions reject input and that no Android overlay, lock screen, or unrelated app forwards gestures.

## AND-E5 · Adaptive viewer and display parity

**A2 progress.** Fit, actual-pixel view, pinch zoom, pan and fullscreen with a revealable toolbar are implemented. On the Samsung fixture, a display that disappeared between listing and selection returned to the refreshed picker without starting a replacement stream. Switching to All displays returned to view-only and a tap in a gap sent nothing. The phone emulator played a real rotated mixed-DPI KDE virtual layout, including the portrait screen and All displays composite. It also verified fullscreen control discovery, view-only after exit, and playback after rotation. Physical monitor hotplug, real Mac display changes, tablet split-screen, a physical narrow phone and TalkBack remain acceptance checks.

**AND-501 — As a viewer, I can choose a host display.**  
Acceptance — Show the default display and only the screens the host exposes. Offer all-displays and switching when the E6 extension is advertised. Reset geometry and remote input on a switch. Test a rotated, mixed-DPI KDE layout and a macOS host sharing one authorized display. If a display disappears, return to a refreshed picker without silently redirecting control. A legacy or portal-only host remains usable with its existing single-display flow.

**AND-502 — As a phone or tablet user, I can inspect a large desktop comfortably.**  
Acceptance — Provide fit, pinch-to-zoom, pan, and actual pixels at one encoded pixel per device pixel where feasible. Keep a clear way to reveal controls and exit fullscreen. Test portrait, landscape, tablet split-screen and a narrow phone. Do not stretch the picture or resize a physical host monitor when Android rotates or changes window size. Explicit KWin virtual-display sizing is optional and never offered on unsupported hosts.

**AND-503 — As a user, I can understand and leave a connection.**  
Acceptance — Apply the Blackbird design reference to the responsive host list, trust/pairing prompt, and session toolbar. Provide a clear view-only/control indicator, display picker, mute, refresh, and disconnect. Review wide and narrow layouts on the Samsung tablet and check the narrow layout on a phone before beta. Verify TalkBack labels, keyboard focus, large text, touch targets, and Android Back behavior. The toolbar is reachable even when system bars are hidden.

## AND-E6 · Host-dependent remote desktop features

**Text clipboard.** Android, KDE Wayland and the Mac host now implement the negotiated plain-text clipboard channel. Its independent read/write grants default to off and require an explicit viewer action. Samsung and API 29 emulator instrumentation verified Unicode and newlines, 64 KiB UTF-8 limits, read-only versus write-only access, foreground gating, stale generations and server-side revocation. On the API 36 phone emulator, connecting left its Android clipboard unchanged, explicit actions exchanged real clipboard text, and a focus-stealing dialog sent nothing. A real isolated KDE session verified the same-epoch QUIC path to Wayland clipboard, and a named macOS pasteboard verified the AppKit adapter without touching the Mac's general pasteboard. Clipboard traffic does not enter the input stream or diagnostics.

**AND-601 — As a viewer, I can exchange text when the host grants it.**  
Acceptance — Implement E7 clipboard permissions independently by direction. Respect Android clipboard policy and user gestures. Do not send the clipboard on join or while in the background. Test Unicode, multiline text, size limits, loop prevention, and immediate revocation.

**AND-602 — As a viewer, I can transfer files or chat with the host when supported.**  
Acceptance — Gate E7 features on negotiated support and permissions. Use Android's system file and destination pickers, with progress, cancellation, collision handling, and partial-transfer cleanup. Add folder transfer only when both endpoints support safe directory selection. Chat is session-scoped and never steals remote keyboard focus. Keep transfer and chat traffic from delaying video or input.

**Chat implemented.** Android, the Linux host page and the Mac host have session chat. It is off by default and independent of keyboard, clipboard and audio grants. The host can grant it to a paired device or explicitly allow it for a one-time view-only guest. It uses a separate reliable request stream, accepts up to 2 KiB per message, limits the send rate, and keeps only a bounded history in memory. Ending chat or revoking only chat clears the room without stopping video. Samsung and API 36 emulator instrumentation verified two-way Unicode, guest denial and opt-in, live revocation, stale-generation rejection, and that an incoming message does not open chat or focus the editor. Dismissing chat left the same video session view-only. The isolated Linux host also passed chat and clipboard testing over QUIC. The Mac host build passed its signed build checks, but live chat with the Mac host has not been verified. File and folder transfers are still open.

**File transfer checkpoint.** The protocol, low-priority request path, staged host filesystem engine, and Linux session plumbing are in progress. Unit tests cover portable paths, nested directories, collision handling, explicit approval, cancellation, and revocation cleanup. Linux does not advertise the capability until its local approval and picker UI is ready. Resume with the Linux and Mac picker adapters and Android document pickers, then verify actual two-way transfers, cancellation and playback during transfers on both hosts.

**AND-603 — As a participant, I can safely join a shared session.**  
Acceptance — When E8 supports multiple viewers, join as a view-only participant without displacing the controller. Honor host handoff and revocation. Do not infer control from viewer count or any other capability. Simultaneous connections to multiple hosts on Android remain optional and separate from joining a shared session.

## AND-E7 · Verification, packaging, and release

See the [Android verification matrix](docs/ANDROID-DEVICE-MATRIX.md) for physical Samsung and separate emulated phone coverage. A debug APK is not a signed beta. The production packaging and signing path has been rehearsed locally using a disposable key.

**AND-701 — As a maintainer, I can measure performance and recoverability on real devices.**  
Acceptance — Record model, OS, codec/decoder, host backend, capture dimensions, orientation, and network. On a capable test device, target a 30-minute 1080p60 moving-pattern run averaging at least 55 presented fps with no decoder errors on clean LAN. Also exercise a 720p30 fallback, host stop, app background/resume, screen rotation, network change, and bounded recovery under loss. Capture first-frame time, delivered versus presented frames, recovery time, audio underruns, and thermal throttling. Report unsupported and untested combinations explicitly.

**AND-702 — As a user, I can share diagnostic information without sharing my desktop.**  
Acceptance — Offer opt-in redacted diagnostics for connection, permission, codec, and playback failures. Exclude PINs, keys, host addresses by default, screen contents, clipboard, and typed text. Use separate identities and alternate ports in smoke tests. Exercise remote input only against a focused test window or isolated desktop, not an active personal session.

**AND-703 — As a tester, I can install and update the app reproducibly.**  
Acceptance — Provide an arm64 debug APK for tablet development and a signed beta build with the intended distribution channel and application ID. Keep signing credentials out of the repo and CI logs. Verify fresh install, upgrade, identity retention, and uninstall. Choose and document minimum SDK, target SDK, and production ABIs from device coverage and distribution requirements. Keep release review separate from local development.

## First build ticket

Start with AND-101, AND-102, AND-201, and AND-301. Use a minimal address screen, PIN pairing, a single H.264 surface, and a disconnect action. Prove Linux → Samsung tablet first, then macOS → Samsung tablet. Polish, discovery, input, audio, and codec expansion follow that working slice.

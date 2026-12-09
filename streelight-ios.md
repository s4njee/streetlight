# Streetlight iPhone and iPad viewer implementation plan

## Goal and scope

Build a native Swift viewer for iPhone and iPad that connects to a signed-in Streetlight desktop using the Streetlight protocol. Prove **KDE Linux host → iPad first, then macOS host → iPad**, and verify a physical iPhone before beta. Direct LAN connections and routes the user already provides, such as a VPN, are in scope. A mobile host, VNC/RFB compatibility, cloud relays, unattended access, recording, and background remote control are not.

Treat common VNC apps as the usability benchmark. The everyday experience includes saved hosts, discovery and manual addresses, reliable reconnect, view-only and control modes, touch and physical peripherals, monitor selection, zoom, clipboard, and file transfer where offered. Stereo audio and session chat are Streetlight features. Shared viewing follows the host’s E8 work. See the [desktop plan](plan-desktop.md) and [Android plan](streetlight-android.md) for protocol dependencies and reusable tests.

## Architecture and starting point

- **Start from the existing Apple project.** [The iOS target](clients/ios/project.yml) is currently iPad-only, landscape-only, and uses a UIKit session controller with a WebKit shell. Keep the working native media, Bonjour, and input components as migration candidates. Replace the shell with SwiftUI for hosts, pairing, settings, and session chrome. Keep a UIKit surface for video, focus, gestures, and peripherals. Adapt the existing target for iPhone and iPad instead of creating a second app.
- **One transport implementation.** Reuse [client-core](crates/client-core), [the Swift C bridge](clients/ios/include/StreetlightCore.h), and [the XCFramework build](clients/ios/build-rust.sh). Keep QUIC, media integrity, recovery, pairing, and capability negotiation in Rust. Share capabilities, profiles, and display structures with the Mac viewer where practical without pulling AppKit into iOS. Prefer `streetlight/4` and preserve supported `streetlight/3` view-only fallback. No decoder API, UIKit object, or file-provider URL belongs in the Rust transport.
- **Native media.** Reuse or replace the existing sample-buffer renderer based on device results. Start with H.264 SDR and add HEVC only after validating profile, dimensions, frame rate, and a working H.264 fallback. Keep compressed queues bounded and decoded frames out of SwiftUI state and the Rust bridge. Reuse the negotiated stereo Opus path with native playback and manage interruptions through the audio session. [Apple’s sample-buffer display layer](https://developer.apple.com/documentation/avfoundation/avsamplebufferdisplaylayer) · [Apple’s audio session API](https://developer.apple.com/documentation/avfaudio/avaudiosession).
- **Stream lifecycle.** Start with one foreground session. A session model owns generation, trust, permissions, view/control state, and surface attachment. Serialize connect, pair, start, and stop off the main thread. Ignore stale media and input after any replacement. Stop when the app goes to the background, and reconnect only under the documented foreground policy. Permission sheets and system overlays immediately pause remote input.

## Design reference · Blackbird

Use **Blackbird at `~/Projects/blackbird`** as the reference. Its `design/tokens.json` defines the charcoal canvas, slightly raised chrome, thin dividers, and amber primary accent. Its `web/ui/src/features/statusbar/` shows how to keep operational status visible without taking over the workspace. Adapt the hierarchy to native Apple controls and materials. Do not reuse the web UI at runtime.

| Blackbird pattern | iPhone and iPad adaptation |
| --- | --- |
| Sidebar and detail pane | Use a split layout for saved and nearby hosts in wide iPad windows. On iPhone and narrow iPad windows, use a single-column host list that opens the viewer. |
| Compact toolbar | Keep **View only** or **Controlling**, pause control, and disconnect visible or one action away. Place quality, display, clipboard, files, and chat in the session toolbar only when available. |
| Quiet status strip | Show connection and recovery status at a glance. Expand for codec, resolution, frame rate, and latency. Use text and symbols as well as color. |

Test Dynamic Type, VoiceOver announcements and reading order, visible keyboard focus, safe areas, and accessible touch targets. Fullscreen has a discoverable way back even with system bars hidden.

## Milestones

| Gate | Deliverable | Exit check |
| --- | --- | --- |
| I0 | Native development build | Reproducible XCFramework and Xcode build. Launch on a simulator and a physical iPad. Record model, OS, code-signing setup, and observed decoder capabilities. |
| I1 | View-only playback | Pair manually with signed-in KDE first, then ScreenCaptureKit on the Mac. Render five minutes per host at the 720p30 request setting without decoder errors. Stop and reconnect to the same pin. Verify no input is sent. |
| I2 | Daily-use remote desktop | Profiles, discovery, reconnect, monitor selection, picture controls, stereo audio, touch, keyboard, and iPad pointer support. Verify control and release on both hosts against isolated test windows. |
| I3 | iPhone and iPad beta | Install a signed TestFlight build on both form factors. Verify current and oldest supported OS coverage, narrow and wide layouts, accessibility, recovery, and upgrade behavior. Publish the tested matrix. |
| I4 | Host-dependent parity | Verify clipboard, bidirectional file transfer including folders where supported, chat, and joining shared sessions as E7/E8 features become available. Unavailable features do not block I0–I3. |

## IOS-E1 · Apple build and native foundation

**IOS-101 — As a developer, I can build and run the viewer on a simulator and a physical device.**  
Acceptance — Document and pin a tested Xcode, Swift, Rust, and XcodeGen combination. Build and verify the device and Apple silicon simulator slices. Allow for Intel simulator support only if needed by supported development machines. Use the MacBook for Apple builds and an owner-authorized iPad or iPhone for installation and physical checks. Keep the existing iOS/iPadOS 17.0 minimum as the initial baseline and confirm or revise it from hardware coverage before beta. Preserve the target’s bundle identifier unless a signing or migration decision calls for a change.

**IOS-102 — As a maintainer, I can evolve the UI without forking Streetlight’s wire behavior.**  
Acceptance — Add a native session model over the existing C ABI. Cover connect, pending-PIN cancellation, negotiated format and grants, start/stop races, and generation rollover in Swift and Rust tests. Maintain a single owner for each native handle and callback context. Stop and cancellation safely drain device work before objects are released. Remove the WebKit shell and its bundled HTML only after the equivalent native flows pass, preserving supported keyboard and gamepad behavior where the host offers it.

## IOS-E2 · Host discovery, trust, and consent

**IOS-201 — As a viewer, I can enter an address or find a nearby host.**  
Acceptance — Accept IPv4, bracketed IPv6 with an optional port, and DNS names. Browse `_streetlight._udp` with Network framework while the picker is open. Explain the Local Network permission before the first attempt and distinguish denial from no hosts found. Declare the service and usage description in the target. Test allow, deny, and recovery through Settings on a physical device. Direct LAN address entry remains available but does not bypass OS policy. [Apple’s Local Network privacy technote](https://developer.apple.com/documentation/technotes/tn3179-understanding-local-network-privacy).

**IOS-202 — As a viewer, I can pair once and return to the same host.**  
Acceptance — Use the existing four-digit PIN and host choices to remember, allow once, or deny. Save verified fingerprints, aliases, recents, and preferred routes independent of the advertised name or address. A changed fingerprint blocks connection before media or input. Never merge two same-name hosts before identity is verified. Store long-term key material in device-only secure storage or an equivalently protected, backup-excluded app container, depending on the shared ABI migration. Preserve upgrade identity where expected and provide an explicit reset. [Apple’s Keychain Services](https://developer.apple.com/documentation/security/keychain-services).

**IOS-203 — As a viewer, I can recover a dropped connection without rearming control.**  
Acceptance — Use cancelable, bounded retries for transient foreground failures. Retry the verified identity when the route changes. Stop retrying after denial, revocation, host stop, a fingerprint mismatch, or manual disconnect. Expose recovery and final failure in the UI. Start each new stream and reconnect in view-only mode.

## IOS-E3 · Native playback and audio

**IOS-301 — As an iPad user, I can see the Linux and Mac desktops immediately after pairing.**  
Acceptance — Render a single authorized H.264 SDR display at the initial 720p30 setting, respecting actual negotiated aspect ratio. Split and handle parameter sets and keyframes correctly. Record time to first presented frame, presented frames, and errors. Complete the I1 tests in the specified host order, using an isolated desktop or lab share and no remote input.

**IOS-302 — As a viewer, I keep a current picture after loss, window changes, or decoder failure.**  
Acceptance — Bound the media queue, discard dependent frames after reference loss, and request a keyframe after a decoder reset. Reattach or recreate the surface on rotation and iPad window changes without stale frames or competing decoders. Offer economy, balanced, and sharp presets. Try HEVC only when both sides support the selected mode, and verify a new H.264 negotiation after a failed HEVC startup. Distinguish live bitrate changes from settings that restart the session.

**IOS-303 — As a viewer, I can listen, mute, and change audio outputs without losing the picture.**  
Acceptance — Play stereo Opus with bounded buffering when allowed. Distinguish unavailable, muted, and silent audio. Check Bluetooth or wired route switch, Siri or call interruption, background teardown, and A/V recovery. No microphone permission is needed. A denied or failed audio path leaves video usable.

## IOS-E4 · Touch, keyboard, pointer, and safe control

**IOS-401 — As a touch user, I can work without a mouse.**  
Acceptance — Use an opt-in trackpad-style mode with primary click, two-finger secondary click, drag, and scrolling. Separate pinch and viewport pan from remote input. Use absolute pointer mapping when relative motion is unavailable. Offer direct touch only when negotiated. Preserve iOS navigation and system gestures.

**IOS-402 — As a keyboard or pointer user, I can operate the host naturally.**  
Acceptance — Provide Esc, Tab, arrows, and modifiers on the keyboard toolbar. Map physical keys so the host layout determines characters. Verify an iPad keyboard or Magic Keyboard plus a trackpad or mouse, host editor shortcuts on both platforms, and a non-US layout. Test primary and secondary click, wheel, drag, and pointer alignment after zoom. Respect OS-reserved shortcuts. Verify normal IME typing and document what cannot be represented by host key events. Use explicit clipboard paste for composed Unicode when supported.

**IOS-403 — As a viewer, I can stop sending input immediately.**  
Acceptance — Require both a current host grant and an explicit local control action. Release held keys, buttons, and contacts when focus is lost, an overlay or picker opens, the scene becomes inactive, displays switch, or the stream disconnects. If the link is gone, host teardown releases held input. Verify that new and resumed sessions are view-only, denied inputs never reach the host, and system sheets cannot accidentally forward a gesture.

## IOS-E5 · Displays, viewport, and adaptive layout

**IOS-501 — As a viewer, I can choose the screen I need.**  
Acceptance — List only the default and authorized host displays. Offer All Displays and switching only when supported. Reset input and geometry on switch, including mixed-DPI, rotated, and gapped displays. If a monitor disappears, refresh the selection without redirecting control. Test real KDE and Mac display scenarios and a single-display legacy fallback.

**IOS-502 — As an iPhone or iPad user, I can inspect a large desktop comfortably.**  
Acceptance — Provide fit, pinch to zoom, pan, and actual pixels when practical. Keep the image undistorted and do not resize a physical host display because the phone rotated. Test iPhone portrait and landscape plus compact and wide iPad windows, including multitasking or Stage Manager where supported. Keep controls available in fullscreen. Remote clicks never target letterbox margins or monitor gaps.

**IOS-503 — As a user, I can understand the session without relying on color or touch.**  
Acceptance — Verify the Blackbird-derived host picker, PIN prompt, status strip, and toolbar on both device types. Check Dynamic Type, VoiceOver labels and focus order, hardware keyboard navigation, contrast, and visible actions for pause, disconnect, and returning from fullscreen. Read actual connection status and control mode distinctly.

## IOS-E6 · Host-dependent parity

**IOS-601 — As a viewer, I can exchange plain text when granted.**  
Acceptance — Use distinct incoming and outgoing grants and explicit app or system paste actions. No clipboard access on discovery, connect, or background. Preserve Unicode and multiline text within the negotiated size limit. Verify denied paste, live revocation, no copy loops, and that remote input is not used to transport clipboard contents.

**IOS-602 — As a viewer, I can exchange files without exposing the device’s filesystem.**  
Acceptance — Use the system Files picker and explicitly selected source or destination. Coordinate security-scoped access, release it after the operation, and handle provider errors or unavailable cloud contents. Show progress, cancellation, collisions, and explicit overwrite confirmation where supported. Stage incoming data, remove partials on interruption, never follow escaping paths or links, and enable folders only with safe support on both sides. Verify multi-chunk transfers in both directions, directory contents, revocation, and continued video and input performance. [Apple’s directory picker guidance](https://developer.apple.com/documentation/uikit/providing-access-to-directories).

**IOS-603 — As a viewer, I can chat without taking over the desktop.**  
Acceptance — Gate chat on its separate grant, including explicit opt-in for temporary view-only guests. Do not focus the editor or arm input when a message arrives. Verify Unicode, bounds, revocation, and no history after disconnect. Keep chat traffic and content out of input and diagnostics.

**IOS-604 — As a participant, I can join a shared session without displacing its controller.**  
Acceptance — Once the host supports E8, join as view-only and honor handoff and revocation. A second viewer cannot acquire control by joining or inferred capability. Test simultaneous Android or desktop and iOS participants. Multiple independent host windows on iPad are optional follow-on work.

## IOS-E7 · Verification, packaging, and beta

**IOS-701 — As a maintainer, I can measure performance and recovery on actual hardware.**  
Acceptance — Publish a matrix of host backend, OS, device, mode, orientation, input and audio peripherals, and observed limitations. Record time to first frame, decoded versus presented frames, frame gaps, recovery time, codec errors, and thermal state. Target a 30-minute 1080p60 moving-pattern run averaging at least 55 presented fps on capable hardware, with zero decoder errors. Verify 720p30 fallback, a lossy LAN, foreground reconnect, idle/background/lock, window changes, and explicit host stop. Simulator and synthetic results do not substitute for physical-device and real-host results.

**IOS-702 — As a tester, I can report a problem without disclosing my desktop.**  
Acceptance — Add an opt-in diagnostic preview with build/device facts, negotiated media, permissions, and timing. Exclude keys, PINs, screen contents, typed input, clipboard/chat, and filenames. Redact addresses by default. Use scratch trust, alternate ports, and isolated input windows for smoke tests.

**IOS-703 — As a tester, I can install, update, and remove the signed app.**  
Acceptance — Produce a reproducible signed archive using the intended application ID and verified Apple build/upload requirements. Confirm fresh install, same-ID upgrade, trust migration, intentional reset, and uninstall/reinstall behavior. Keep developer signing and App Store Connect credentials out of source and logs. Review the app’s privacy disclosures and encryption declaration before upload. Prepare an internal TestFlight build first, with external distribution and App Store submission as separate release steps. [Apple’s TestFlight guide](https://developer.apple.com/testflight/).

## First build ticket

Start with **IOS-101, IOS-102, IOS-202’s manual PIN flow, and IOS-301**. Build the existing target on the MacBook, add the minimal native address and PIN screens, and render a view-only stream on a physical iPad. Prove KDE first, then Mac, with pinned reconnect and no input. Move to controls and iPhone layout once both paths are working.

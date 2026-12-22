# Streetlight for iPhone and iPad

The native viewer uses SwiftUI for desktop selection, pairing, and session controls and AVFoundation for video. Rust owns certificate pinning, the PIN exchange, QUIC, media integrity, and loss recovery. The original WebKit sources are retained during migration, but the app launches the native viewer. Each stream starts **view-only**, even when a desktop grants control.

## Build on Apple silicon

Tested on the M1 Max MacBook with **Xcode 27.2 (27B52), Apple Swift 6.4.2 in Swift 5 language mode, Rust 1.99.1 (58cf8f9c3), and XcodeGen 2.49.0**. The deployment target is iOS/iPadOS 17.0. The XCFramework contains an arm64 device slice and an arm64 simulator slice. It does not support Intel simulators.

From this directory, using those tool versions:

```bash
rustup target add aarch64-apple-ios aarch64-apple-ios-sim
./build-rust.sh
xcodegen generate

xcodebuild -project Streetlight.xcodeproj -scheme Streetlight \
  -destination 'generic/platform=iOS Simulator' -derivedDataPath build/sim \
  CODE_SIGNING_ALLOWED=NO build

xcodebuild -project Streetlight.xcodeproj -scheme Streetlight \
  -destination 'platform=iOS Simulator,id=<simulator-id>' \
  -derivedDataPath build/sim -parallel-testing-enabled NO CODE_SIGNING_ALLOWED=NO test
```

To build only for simulators and check the unsigned Release bundle on Apple silicon:

```bash
bash build-rust.sh --simulator-only
bash lab/release-sim.sh
```

The first command replaces the local XCFramework with a simulator-only one. Rerun `bash build-rust.sh` to restore both slices. Pass the UUIDs of booted disposable simulators to `release-sim.sh` to install and launch there as well. The [release review](../../docs/IOS-RELEASE-REVIEW.md) records packaging, privacy, and export items separately from simulator checks.

For the playback and lifecycle smoke test in Release configuration, use `python3 lab/lifecycle-mac.py <booted-simulator-id> <fresh-loopback-port> --configuration Release` with the Mac host fixture. That build enables XCTest instrumentation. It checks that debug prefills are ignored and that the diagnostics build information and offline privacy notice open. It does not replace the unsigned bundle check above.

The app icon's vector source is [app-icon.svg](artwork/app-icon.svg). Xcode builds from the checked-in opaque PNG. To refresh it from this directory:

```bash
rsvg-convert artwork/app-icon.svg | magick - -background '#0b0c0d' \
  -alpha remove -alpha off -strip PNG24:Streetlight/Assets.xcassets/AppIcon.appiconset/AppIcon.png
```

Use automatic development signing with your Apple team, registered device, and enabled Developer Mode. Keep the existing bundle ID `dev.streetlight.client`. On a Mac reached via SSH, build from the signed-in graphical session if the login keychain refuses noninteractive code signing. Do not put signing credentials in the project.

```bash
xcodebuild -project Streetlight.xcodeproj -scheme Streetlight \
  -destination 'platform=iOS,id=<device-id>' -derivedDataPath build/device \
  DEVELOPMENT_TEAM=<team-id> -allowProvisioningUpdates build
xcrun devicectl device install app --device <device-id> build/device/Build/Products/Debug-iphoneos/Streetlight.app
xcrun devicectl device process launch --device <device-id> dev.streetlight.client
```

For an isolated manual pairing check, a Debug build accepts `--prefill-host <address:port>` after the bundle identifier. This only fills the address field. The device user still taps **Connect** and reads the PIN, and the host still has to approve it.

## First connection

Enter a DNS name, IPv4 address, or bracketed IPv6 address, optionally with a port, or use **Find nearby desktops**. Approve Local Network access if prompted. Enter the four-digit PIN shown on the viewer into Streetlight on the desktop. **Remember** on the desktop enables reconnect without another PIN. **Allow once** grants only that connection and the desktop asks for approval again on the next connection.

For a link-local IPv6 address, include the viewer's interface scope, for example `[fe80::1234%en0]:47800`. If a host name resolves to both IPv6 and IPv4, the viewer tries alternate transport addresses without waiting for the first family to time out. It checks the winning route's certificate before pairing or starting playback.

The viewer initially requests one mirrored display at 1280×720, 30 fps, H.264 SDR. It fits the actual negotiated dimensions without stretching. **Picture and displays** shows the authorized monitor list when the desktop supplies one, including **All displays** when supported. Selecting a display restarts video in view-only mode. The Economy, Balanced, and Sharp presets change the requested bitrate without restarting. Use pinch and pan, **Fit picture**, or **Actual pixels** to change the local view without resizing the desktop.

**Try HEVC** is available when the device reports HEVC hardware decode and the host advertises both HEVC and H.264. Choosing it restarts video in view-only mode. The viewer accepts HEVC Main SDR, 8-bit 4:2:0, within 720p30 in either orientation. If the negotiated picture format is unsupported or no usable picture arrives within five seconds of starting video, it tries H.264 once on the same authenticated connection. This does not retry a host stop or a revoked view grant.

The status strip shows **View only** separately from connection state. Use **Stream details** to see the negotiated format, network timing, loss, and decoder metrics. The renderer’s first-frame-ready and presented-frame measurements are available on iOS/iPadOS 17.4 and later when the underlying API supplies metrics. First-picture time in the UI includes dialing and any time spent pairing. The video log also reports the interval from stream request, sampled at roughly 150 ms.

Select a saved desktop to reconnect to its verified identity. Press and hold a saved desktop to edit its alias or preferred route. Leaving the route blank uses the last verified address. A changed fingerprint blocks the connection. Verify any intentional host identity change independently before forgetting its pin. **Settings → Reset pairing** removes the local identity and saved hosts. The core keeps its existing app-support directory across same-ID upgrades. On iOS this directory is protected with Data Protection and excluded from backups.

A foreground transport timeout or reset triggers up to three pinned reconnect attempts with backoffs of 1, 2, and 4 seconds. The viewer retries the current route first, then other routes already saved for that fingerprint. It does not prompt for a new PIN automatically or retry after a host stop, denied access, identity mismatch, or a manual disconnect. Canceling or leaving the active scene ends pending recovery. Going to the background ends playback, and reopening the app does not start a session automatically.

## Control and audio

The desktop must grant control, and the viewer must still choose **Take control**. In trackpad mode, drag one finger to move the pointer, tap to click, use two fingers to right-click or scroll, and press and hold to drag. Direct touch is available in **Input mode** only when the host advertises it. The keyboard toolbar offers Escape, Tab, arrows, and modifiers, and an on-screen keyboard that types any text when the host takes it. **Pause control** releases held inputs and restores view-only mode for local zooming. Opening diagnostics, switching displays, leaving the active scene, or reconnecting also clears control. Basic physical key and pointer handling is present. To use the device as a trackpad and keyboard with no picture, hold a saved desktop and choose **Use as trackpad and keyboard**. Extended gamepads forward only on hosts that advertise gamepad support and only while control is armed. Physical peripheral behavior has not been verified.

Desktop audio is muted at the start of each stream. Use the speaker button to listen when the desktop has granted stereo Opus. The viewer distinguishes muted, silent, unavailable, and interrupted audio. It never requests microphone access.

The **Clipboard** button appears only when the desktop advertises text transfer and grants at least one direction. **Copy desktop text** writes one plain-text item to the local clipboard. The system **Paste** button sends a plain-text item to the desktop clipboard, without typing it into the focused window. Each action is explicit and limited to 64 KiB. Clipboard contents are never recorded in diagnostics.

**Session chat** uses its own desktop grant and works for temporary view-only guests when the host explicitly enables it. Opening chat pauses remote control. Messages never go through the input channel, and receiving one does not focus the composer. The viewer accepts up to 2 KiB of plain text per message. It keeps no chat history after disconnect and does not include messages in diagnostics.

## Files

**Files** appears when the host advertises file exchange and grants at least one direction. To send, choose one file or folder through the Files picker and wait for approval on the desktop. To receive, check for an explicit desktop offer, download it, then choose a destination folder in Files. Streetlight coordinates access only to the selected location and does not send its path to the other device.

The viewer stages incomplete items privately and publishes a completed download only after you choose where to save it. If the destination name already exists, choose a different folder, enter a new name, or select **Use a copy name**. The viewer never overwrites an existing item. Cancellation, disconnect, and revocation discard staging. The viewer rejects linked items, entries outside the selected tree, and unsupported names.

On the Mac, enable the desired direction for the remembered viewer in **Share this Mac → Paired devices**. On Linux, use **Paired devices** on the host's local management page at `http://127.0.0.1:47990/`. The new grants apply when the viewer connects again. Use **Session files** on either host to offer an item or approve an incoming one. Removing one direction does not interrupt video or remove the other direction.

## Isolated playback verification

The UI test `ViewerSmoke/testFixturePairAndPinnedReconnect` is opt-in. Set `TEST_RUNNER_STREETLIGHT_TEST_HOST` to an isolated fixture’s address when invoking `xcodebuild test`. Use scratch host trust and a fresh simulator so the test begins unpaired. The test writes the displayed temporary PIN into its own sandbox for a local lab harness to relay to host approval:

```bash
runner_dir=$(xcrun simctl get_app_container <simulator-id> dev.streetlight.StreetlightUITests.xctrunner data)
# When the test reaches the PIN screen, relay the contents of this file to the isolated host:
# "$runner_dir/tmp/streetlight-approve"
```

Remove the temporary file after use. The test checks presentation, decoder errors, view-only mode, and a pinned reconnect. `TEST_RUNNER_STREETLIGHT_TEST_SECONDS=300` adds a five-minute playback check on the first stream. Verify the fixture’s input log separately. The shared `android_bridge_lab` example can provide synthetic H.264 on alternate ports.

For real KDE, the [KDE lab script](lab/kde.sh) runs the production Linux host backend with a moving test pattern, private KWin/PipeWire session, and scratch pairing state. Run it as the signed-in Linux user with the host build dependencies, WirePlumber, FFmpeg with libx264, and mpv installed. Enter the viewer PIN in the terminal to approve pairing. Press Ctrl+C to stop all lab processes.

```bash
bash clients/ios/lab/kde.sh 48980 48981
```

Synthetic results are not physical-device or real-host evidence.

The [loopback recovery script](lab/reconnect-mac.sh) works with a booted disposable simulator and the Mac fixture from `clients/macos/build.sh --checks`. It interrupts only the dedicated synthetic fixture’s control packets, then checks that the viewer reconnects to its pin and presents video in view-only mode. Use a fresh simulator install for each run so previous fixture trust cannot affect the test.

Run `bash clients/ios/lab/displays-input-mac.sh <booted-iPad-simulator-id> <fresh-loopback-port>` for the live bitrate, multi-display, fullscreen rotation, and input smoke test. It checks the isolated host's exact input events, including release of a held modifier and direct-touch contact down and up. Prefix the same command with `STREETLIGHT_TEST_CLIPBOARD=1` to run the separate clipboard round trip and revocation check on a disposable simulator.

Run `bash clients/ios/lab/codec-mac.sh <booted-simulator-id> <fresh-loopback-port> <healthy|broken|main10>` to test HEVC Main playback, missing-parameter fallback, or Main 10 rejection. The fixture records each new stream negotiation and checks that none forwarded input. The healthy and Main 10 tests require FFmpeg with libx265. Simulator runs exercise the decoder and fallback policy but do not qualify physical hardware decode.

Run `bash clients/ios/lab/chat-mac.sh <booted-simulator-id> <fresh-loopback-port> <guest-chat|guest-no-chat>` to check the two guest grants. The approved case covers receiving and sending, revocation, and an empty history when the guest pairs again. Both modes check that there was no remote input.

Run `bash clients/ios/lab/files-mac.sh <booted-simulator-id> <fresh-loopback-port> <roundtrip|revoke|cancel>` for file exchange. The round trip opens both Files pickers, then uses scratch folders inside the simulator sandbox to compare the transferred trees byte for byte. The other modes verify partial download cleanup after live revocation and cancellation before host approval. These runs do not test external cloud providers.

After `bash clients/macos/build.sh --checks`, prefix the file lab command with `STREETLIGHT_TEST_NATIVE_MAC_FILES=1` to use the production Mac backend with synthetic video instead of the generic fixture. Leave the next UDP port free for media. The lab uses scratch folders only and does not invoke ScreenCaptureKit or inject input. Set `STREETLIGHT_MAC_FILES_FIXTURE` if `viewer-checks` was built in a different directory.

For the production Linux backend, run the [KDE file lab](lab/kde-files.py) on Linux. It needs an up-to-date checkout with a built iOS XCFramework on the Mac, SSH access, and a booted disposable simulator. It will reinstall Streetlight on that simulator.

```bash
python3 clients/ios/lab/kde-files.py <mac-ssh-host> <absolute-mac-checkout> \
  <simulator-uuid> <linux-lan-address> roundtrip 49040 49041 49042
```

Use `revoke` or `cancel` in place of `roundtrip` for those scenarios. The lab supplies Linux approvals through the loopback terminal API and uses app-private simulator folders. It does not drive the Linux native chooser or select an external Files provider.

The lifecycle labs use the same pairing fixture protocol. They verify that backgrounding cancels a pending PIN and ends an active stream, and that explicitly stopping the host preserves trust without triggering automatic playback when sharing returns. The Mac lab also starts audio before backgrounding and checks that a manual reconnect starts muted.

```bash
# Run on the Mac after building the XCFramework and viewer-checks.
python3 clients/ios/lab/lifecycle-mac.py <booted-simulator-id> 49094
# Run on Linux with SSH access to a built simulator checkout on the Mac.
python3 clients/ios/lab/kde-lifecycle.py <mac-ssh-host> <absolute-mac-checkout> \
  <simulator-uuid> <linux-lan-address> 49102 49103 49104
```

Add `--loss-port 49105 --viewer-ip <mac-lan-ipv4>` to the KDE command to drop one in every 40 original video data packets on the dedicated media path. The lab checks the viewer's reported FEC recovery and leaves the QUIC control connection untouched.

Pass `--ipv6` to the Mac lifecycle lab to bind both fixture ports only to `::1`. Pass `--hostname` instead to connect to `localhost` while the host listens only on IPv4, exercising address-family fallback. The KDE lifecycle lab also accepts a scoped IPv6 host address. These tests do not change network interfaces or create a DNS64/NAT64 test network.

Run `bash clients/ios/lab/accessibility-mac.sh <booted-simulator-id> <fresh-loopback-port>` after building the XCFramework and `viewer-checks`. It temporarily sets the largest Dynamic Type size, checks the host picker and active-session controls in portrait and landscape, and restores the prior size. At accessibility text sizes, the address can wrap and the iPad directory uses the full window width instead of the sidebar. The lab does not exercise VoiceOver or hardware keyboard focus.

The opt-in `ViewerSmoke/testHostPickerAccessibilityAudit` uses XCTest's contrast, touch-target, and element-description audits. Set `TEST_RUNNER_STREETLIGHT_TEST_ACCESSIBILITY_AUDIT=1` when running it directly. Set `TEST_RUNNER_STREETLIGHT_TEST_CLIPPING_AUDIT=1` on the lab command to include clipping checks at the largest text size.

Use the [upgrade lab](lab/upgrade-mac.sh) with an iPad simulator build of the pre-native WebKit viewer. The baseline used for this lab is commit `a755e21`, built in a separate checkout. For that baseline, use the simulator Rust slice and build with `SWIFT_VERSION=5 ARCHS=arm64 EXCLUDED_ARCHS=x86_64 CODE_SIGNING_ALLOWED=NO` on the MacBook. The upgrade lab removes and reinstalls Streetlight on the named disposable simulator.

```bash
bash clients/ios/lab/upgrade-mac.sh <booted-disposable-ipad-uuid> \
  </absolute/path/to/legacy/Streetlight.app> <fresh-loopback-port>
```

The lab pairs from the legacy app, installs the current app over it with the same bundle ID, verifies pinned playback without a second PIN, and checks reset plus uninstall/reinstall. It does not sign or upload a build.

Use **Preview diagnostics** in Settings or Stream details to review the report before sharing. The report includes the app/OS build, hardware decode support, and available media, grant, and timing details. It does not include addresses, names, keys, PINs, raw host messages, desktop content, or user input. Nothing is shared until you choose Share report and select a destination.

For physical validation, start with the KDE lab. Confirm a first picture, then run five minutes with no decoder errors, disconnect, and reconnect from the saved desktop without pairing. Repeat against an isolated macOS ScreenCaptureKit share. Record device and OS, negotiated mode, first-picture timing, presented count, errors, and the host’s observed input count. The local PIN exists only for the current approval. Do not add PINs, identities, screen contents, or addresses to exported diagnostics.

See the [device matrix](../../docs/IOS-DEVICE-MATRIX.md) for recorded results and the [iOS plan](../../streelight-ios.md) for the remaining acceptance gates.

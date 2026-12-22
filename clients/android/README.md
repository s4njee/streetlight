# Streetlight for Android

This is the native viewer from the [Android implementation plan](../../streetlight-android.md).
The Blackbird-inspired Compose app supports paired hardware H.264 and HEVC playback
from Linux and macOS, saved computers, LAN discovery, and stereo audio.
Sessions start view-only. When the host grants control, choose **Take control**
to use trackpad gestures, the keyboard toolbar or a connected mouse or
keyboard. Device info is available from the connect screen.

## Build and run

Use JDK 21, the Gradle 9.5.0 wrapper, Android SDK Platform 36, SDK Build Tools
36.0.0, Android NDK 28.2.13676358, and CMake for the bundled Opus decoder. The project uses AGP 9.3.1, Kotlin
2.3.20 and Rust 1.98.0. The Rust toolchain file selects the arm64 Android
target. The development APK is arm64 only, with provisional min SDK 29 and
target SDK 36. The release device and SDK matrix is a separate beta decision.

```sh
export ANDROID_HOME="$HOME/Android/Sdk"
cd clients/android
./gradlew :app:assembleDebug :app:assembleDebugAndroidTest
adb devices -l
adb -s "$TABLET_SERIAL" install -r app/build/outputs/apk/debug/app-debug.apk
adb -s "$TABLET_SERIAL" shell am start -W -n dev.streetlight.android.debug/dev.streetlight.android.MainActivity
```

Set `TABLET_SERIAL` to the serial of the intended tablet after enabling USB
debugging and approving the workstation on that tablet. The optional
`STREETLIGHT_ANDROID_BUILD_DIR` environment variable places the app build
tree at `<directory>/app`, which is useful on a low-space workspace.
`ANDROID_HOME` can alternatively be set through Android Studio's local SDK
configuration.

The readiness screen reports device, Android version, ABI, JNI version and
hardware decoder names. This does not prove that a decoder can render a
Streetlight session at a particular resolution or frame rate.

## Verification

Run the Rust queue and generation tests from the repository root:

```sh
cargo test --locked -p streetlight-client-android-jni --lib
```

For the tablet smoke test, install both APKs:

```sh
adb -s "$TABLET_SERIAL" install -r clients/android/app/build/outputs/apk/androidTest/debug/app-debug-androidTest.apk
adb -s "$TABLET_SERIAL" shell am instrument -w -r \
  -e class 'dev.streetlight.android.BridgeTest#deviceReadiness' \
  dev.streetlight.android.debug.test/androidx.test.runner.AndroidJUnitRunner
```

For JNI integration, put the tablet and development machine on a network where
the tablet can reach the machine's LAN address. Start the synthetic fixture
from the repository root on an alternate port. It approves the test PIN for
the fixture only and never captures a display or posts real input.

```sh
fixture_dir="$(mktemp -d)"
export STREETLIGHT_ANDROID_TEST_PIN=7624
cargo run --locked -p streetlight-client-android-jni --example android_bridge_lab -- \
  "$FIXTURE_LAN_IP:48770" "$fixture_dir"
```

In another shell, pass the same fixture address and PIN:

```sh
adb -s "$TABLET_SERIAL" shell am instrument -w -r \
  -e fixtureHost "$FIXTURE_LAN_IP:48770" -e pin 7624 \
  dev.streetlight.android.debug.test/androidx.test.runner.AndroidJUnitRunner
```

The test APK uses its own scratch identities. Tests cover pinned reconnect,
pair cancellation, format negotiation, video and Opus packet delivery, decoder
buffer resizing, permission-gated input, screen-generation changes, and
idempotent teardown. The test server prints the synthetic key pair it receives.
Stop the fixture after testing. Wi-Fi carries QUIC and UDP media. USB is only
used for deployment and test control.

## Real playback verification

The A1 instrumented test exercises the actual viewer UI and Android codec.
Use an isolated KDE or macOS test host. Set the exact advertised test name
as `expectedHost`, and enter the PIN shown on the tablet in the host's local
sharing controls. The test also logs its PIN under `StreetlightSmoke` for lab
runs. Run for at least 300 seconds per host on clean Wi-Fi. It reports decoded
and presented frames, hardware decoder name, time to the first frame, and
whether the same saved pin worked on reconnect.

```sh
adb -s "$TABLET_SERIAL" shell "am instrument -w -r \
  -e class dev.streetlight.android.ViewerPlaybackTest \
  -e playbackHost '$HOST_ADDRESS' -e expectedHost '$HOST_NAME' -e seconds 300 \
  dev.streetlight.android.debug.test/androidx.test.runner.AndroidJUnitRunner"
```

For a mostly static desktop, set `minPresented` to a number appropriate to
its update rate. A moving 30 Hz test pattern should continue to meet the
default floor. Recent test evidence is recorded in the Android plan.

In the viewer's **Picture** menu, Economy, Balanced, and Sharp adjust
bitrate without restarting when the host supports live changes. HEVC and
1080p60 appear only for shared codec options supported by the local
hardware probe. Codec and frame-rate changes restart the stream and return
to view-only. If HEVC fails at startup and H.264 is available, the viewer
tries H.264 without re-pairing. The toolbar reports the actual negotiated
size, frame rate, and codec.

Use the isolated pattern and network tests to exercise hardware playback,
HEVC-to-H.264 fallback, media packet loss and reordering, and QUIC reconnect:

```sh
clients/android/test-video.sh "$TABLET_SERIAL" "$FIXTURE_LAN_IP" positive 1800
clients/android/test-video.sh "$TABLET_SERIAL" "$FIXTURE_LAN_IP" broken
clients/android/test-network.sh "$TABLET_SERIAL" "$FIXTURE_LAN_IP" media
clients/android/test-network.sh "$TABLET_SERIAL" "$FIXTURE_LAN_IP" control
clients/android/test-network.sh "$TABLET_SERIAL" "$FIXTURE_LAN_IP" lifecycle
```

The positive run uses synthetic moving HEVC frames and logs actual presented
fps. A device without a shared 1080p60 hardware mode reports that limit
without counting the 720p result as a 1080p run. The relay tests need
Python 3 and affect only their dedicated local fixture ports.

The lifecycle run also checks the fullscreen toolbar, device rotation,
backgrounding, and host stop. For the real KDE layout test, run the
`desktop_lab` example on an isolated Wayland/PipeWire session with two
outputs, one rotated and scaled. Run `DisplayLayoutPlaybackTest` with
`layoutHost` and the exact `layoutName` and approve the tablet's PIN on
that lab host. The test changes display targets but sends no input.

## Diagnostics and release preparation

Open **Preview diagnostic report** from **Device info** or while viewing.
The report contains device and codec information, frame counts, timing,
and a failure category. It never includes addresses, fingerprints, pairing
secrets, screen contents, clipboard contents, typed input, or raw host
errors. Sharing opens Android's share sheet only after you choose **Share report**.

For disposable x86_64 phone emulators, install the Rust
`x86_64-linux-android` target and build the debug APKs with
`STREETLIGHT_ANDROID_TEST_X86_64=1`. This flag disables release variants.
To verify APK replacement, identity retention and uninstall, use
`test-upgrade.sh` with the old debug APK, new debug APK, and new test APK
on that disposable emulator. The script uninstalls only the debug package.

The arm64 release application ID is `dev.streetlight.android`. For a
direct-distribution beta, build an unsigned APK with `./gradlew :app:assembleRelease`,
then use `sign-beta-apk.sh` with the external beta keystore. Supply
`STREETLIGHT_ANDROID_KEYSTORE`, `STREETLIGHT_ANDROID_KEY_ALIAS`,
`STREETLIGHT_ANDROID_STORE_PASSWORD`, and `STREETLIGHT_ANDROID_KEY_PASSWORD`
in the environment. Use the same release key across upgrades. The helper
verifies the APK signature and ZIP alignment and does not modify its input.
This does not publish the APK or sign a Play App Bundle.

## Verify input on a tablet

Build both debug APKs and unlock the tablet. Run the input fixture from the
repository root with FFmpeg, Rust and ADB available:

```sh
clients/android/test-input.sh "$TABLET_SERIAL" "$FIXTURE_LAN_IP"
```

The fixture sends an H.264 test pattern and checks the exact sequence of input
events on UDP port 48778 without capturing or controlling a desktop. The
instrumentation covers clicks, drag, scroll, basic IME editing, modifier
chords, direct touch, focus-loss release, a display disappearing between
listing and selection, input dead zones, and activity recreation without
rearming control. It does not replace tests with physical peripherals or
real desktop input backends.

A saved computer's **Trackpad** button turns the device into a trackpad and
keyboard for it, with no picture.

In the viewer, slide one finger to move the pointer, tap to click, tap with
two fingers to right-click, hold to drag, and slide with two fingers to
scroll. Pinch to zoom. Android Back and system navigation stay local.
The soft keyboard types any text, with its corrections, into a KDE host
that takes it (KWin 6.8 or newer). For other hosts, it translates basic
characters to US key positions, which the host interprets using its own
layout. Use a physical keyboard for other layouts there. To transfer long
or multiline text, use the session's **Clipboard** panel, then
paste in the destination app using its normal shortcut. It offers **Send
tablet clipboard** and **Copy host clipboard** independently, depending on
the host's paired-device policy. Neither direction is automatic. The
clipboard transports one plain-text item up to 64 KiB in UTF-8.

The Mac host offers the two grants in **Paired devices**. The KDE Wayland
host offers the same grants in its local host page when it detects a
data-control protocol and compatible `wl-copy` and `wl-paste` tools
(`wl-clipboard` 2.3 or later for KDE's ext-data-control). Portal hosting
does not advertise these clipboard grants. Changing a device's grant
disconnects its current session, so it can reconnect with the new policy.
Use `test-clipboard.sh` to exercise the device's protocol against an
in-memory fixture, or add `ui` to use the clipboard of a disposable emulator.

**Chat** appears in the session toolbar when granted by the host. It works
without taking control. In the Mac host or Linux host page, enable **Chat**
for a paired device before it starts a session, or choose **Allow chat for
this connection** when approving a one-time guest. Messages are plain text
up to 2 KiB. Ending chat, revoking the grant or disconnecting clears its
history. Use `test-chat.sh DEVICE LAN_IP` for synthetic grant and revocation
tests, or add `ui` to exercise the panel during fixture playback.

## Bridge boundaries

- Create one `NativeSession` per connection. Disk-backed client data should be
  owned by the app, outside backup, with a separate directory for tests.
- Kotlin dispatches blocking work to background workers. Terminal cancellation
  removes the native handle and closes a connected peer, including during PIN
  approval. A connect cancelled during address resolution cannot publish a peer
  into a closed session.
- The decoder worker polls into one reusable direct buffer. The payload is valid
  only until the next poll on that reader. The encoded video queue is capped at
  eight frames and 8 MiB, and overflow drops dependent frames until the next
  keyframe. Audio has its own bounded queue.
- A stream generation is required for frame delivery and input. The bridge
  starts view-only and exposes input only after explicit opt-in and a positive
  host control grant. Android pauses input before opening the picture menu,
  switching displays, disconnecting or losing focus. Native code releases
  held keys, mouse buttons and touch contacts before closing the input gate.

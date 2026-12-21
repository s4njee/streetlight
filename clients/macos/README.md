# Streetlight for macOS

Streetlight can view a Linux/KDE desktop or share one physical display from a signed-in Mac. The native SwiftUI chrome takes its compact toolbar, charcoal sidebar, amber selection, and status strip from Blackbird's desktop design. An AppKit view presents video and only forwards input while it has focus. The Rust cores own the shared protocol, pairing, and media transport.

## Build and connect

Use Rust with the native macOS target and Xcode or its command-line tools. The build targets macOS 14 and newer. Apple silicon was tested on the development MacBook. The script also selects an Intel target on Intel Macs, which has not been hardware tested. The app is ad-hoc signed for development, not notarized.

```bash
bash clients/macos/build.sh --checks
open clients/macos/build/Streetlight.app
```

1. Select a host or enter its address, including a port if it isn't `47800`. If prompted, allow local network access. Manual addresses work even when mDNS discovery is unavailable.
2. Connect and enter the PIN shown on the Mac in the Linux host's local management UI or with `streetlight-host pair <PIN>` on the host. A saved host that presents a different certificate is blocked. Only forget and re-pair it after verifying the host change.
3. The default is view-only, H.264 SDR, and one mirrored display in a 1920×1080 envelope. A wide or portrait host display is fit without stretching it. HEVC is available when the Mac supports hardware decode and the host supports encode. KDE virtual displays are opt-in.
4. Click **Take control**, then click inside the picture. **Esc**, a menu, losing window focus, and disconnect all release remote input. **Mute** controls local playback without interrupting video. **Refresh picture** requests a fresh keyframe.
5. **Apps** (the grid) lists the host's apps and games, if the host lets this Mac start them. Picking one restarts the stream with it on a monitor of its own; **Desktop** goes back.
6. **Clipboard and chat** (the speech bubble) copies the host's text to this Mac, sends this Mac's text to the host, and chats with the host's user. Each works only if the host allows it for this Mac. Chat stays in the session.

Pairings live under `~/Library/Application Support/Streetlight`. Set `STREETLIGHT_DATA_DIR` to a scratch directory for test runs, so test identities and saved hosts do not touch daily-use settings.

## Host from the Mac

Open **Share this Mac** and use **Allow screen recording…** if needed. In System Settings, authorize the app under **Privacy & Security → Screen & System Audio Recording**. Use one stable copy of `Streetlight.app` for development. Rebuilding an ad-hoc signed app can require approving it again. Accessibility is separate and is not required for viewing.

Select the display, choose whether to share system audio, and click **Start sharing**. For the first connection, approve the PIN from your Linux viewer. Remote control is off unless you enable it locally and the paired device has permission. See [desktop access](../../docs/DESKTOP-ACCESS.md) for per-device grants, pair-once access, and saved profiles.

```bash
streetlight-client <mac-hostname-or-IP> --mirror --codec h264 --windowed
```

The Mac host mirrors an existing display and uses SDR. The Linux viewer and your Mac can pick a common codec automatically when both negotiate desktop capabilities.

For file exchange with a compatible viewer, set **Offer Mac files to this viewer** or **Accept file requests from this viewer** in **Paired devices**. Both are off by default, and temporary guests get neither. New grants take effect on the next stream. In **Session files**, choose one file or folder to offer. For an incoming request, choose the destination folder or decline. Streetlight does not overwrite existing files. If there is a collision, choose another folder or save a copy. Removing a file grant stops that direction without stopping video. Remote input is paused while Streetlight or its picker is active.

## Test a native build

`build.sh --checks` builds the app and runs native checks for Annex-B video framing, Retina/letterbox hit testing, the chat wire format, the app list, and AppKit input focus and release. The optional smoke modes use the same receiver, renderer, and AppKit view as the app:

```bash
export STREETLIGHT_DATA_DIR="$(mktemp -d)"
clients/macos/build/viewer-checks --discover
clients/macos/build/viewer-checks --lan <host:port> --require-audio
clients/macos/build/viewer-checks --lan <host:port> --hevc
clients/macos/build/viewer-checks --gui-smoke <host:port>
clients/macos/build/viewer-checks --snapshot /tmp/streetlight-preview.png
```

For a fresh lab host, set `STREETLIGHT_TEST_PIN` for the `--lan` run and approve that PIN on the host. The GUI smoke expects an already paired lab host. The screenshot mode renders just Streetlight's offline connect view and does not capture the Mac desktop. LAN smoke stays muted and sends no input by default. To test recovery, run with `SL_TEST_DROP=0.08 SL_TEST_BURST=12:0.005 SL_TEST_SEED=7` on a scratch connection.

For an isolated ScreenCaptureKit check, the development check executable also
supports `--capture-lab CONTROL_PORT MEDIA_PORT ABSOLUTE_SCRATCH_DIR`. Run it
from a signed-in Mac with screen recording permission. It creates an animated
test window, captures only that window from its own process, and uses the
production VideoToolbox encoder and host transport. It does not capture other
windows, audio, or the clipboard, and cannot post remote input. Enter the
viewer's PIN on stdin. Set `STREETLIGHT_FIXTURE_SECONDS=420` to allow time for
a five-minute run and reconnect. For a test of full display capture, use the
normal host app with a dedicated test display.

For an end-to-end input check, use a scratch Linux config and an isolated Wayland/PipeWire session. The `streetlight-host` example `desktop_lab` runs the production session code on alternate ports and accepts PINs on stdin. Set `STREETLIGHT_LAB_PROBE_COMMAND` to `python3` followed by the absolute path to the [GTK input probe](Tests/input-probe.py) to expose one test app in **headless Gamescope**. Use the following on that fixture only:

```bash
clients/macos/build/viewer-checks --lan <lab-host:port> --input-probe
```

Check the Linux probe log for an active window, pointer/drag, key and button presses, and release events. The fixture routes the events through Gamescope's libei rather than the Linux user's live desktop. Do not point automated input checks at a normal desktop host.

## M1 evidence

- Native Apple-silicon app build, ad-hoc signature verification, launch, and offline GUI render on the MacBook Pro. The GUI smoke reached view-only on a pinned host and drained the session on disconnect. The shared Rust library and the standalone iPad app also built for the arm64 iOS simulator, and the Linux viewer passed `cargo check`.
- Real LAN discovery, PIN pairing, reconnect with the previously pinned identity, and stream teardown against the Linux KDE/PipeWire fixture. H.264 and HEVC both negotiated 1920×1080 at 60 Hz, submitted about 60 fps to the native renderer on a clean LAN, and recovered after explicit keyframe requests. The muted Opus test decoded more than 1,700 stereo packets in each clean run.
- Under seeded H.264 loss, the Rust client recovered 381 frames with FEC and the native renderer continued submitting frames while the host reduced bitrate. This was an impairment test, not a 60 fps target under loss.
- AppKit focus/letterbox tests and the separate headless Gamescope probe checked keyboard, Shift, mouse, drag, and releases without sending input to the user's live desktop. Scroll conversion passed on the Mac, but the isolated GTK probe did not observe a scroll event. The KDE mirror smoke used a dedicated 1080p test output. Physical mixed-DPI displays, live hardware input on the everyday desktop, listening quality, and Intel macOS runtime behavior were not tested.

File transfer and the remaining parity work are tracked in the [Apple verification matrix](../../docs/IOS-DEVICE-MATRIX.md) and [desktop roadmap](../../plan-desktop.md).

# Verification

P0 verification on **2026-11-08** on the development desktop (KWin/Wayland,
RX 9070 XT). The P0 results apply to this machine. Pi P1 results follow below; iPad remains unverified.

## What runs on every push

`.github/workflows/checks.yml` builds and tests the Linux host and viewer, the shared crates on Windows, the Apple
apps and the Android app. It has not run yet: the first run comes with the first push that has it.

| Check | What it shows |
|---|---|
| `cargo test -p streetlight-proto --test fuzz` | Random and damaged input to everything that reads the network. `SL_FUZZ_SECS=45 SL_FUZZ_SEED=7` with `--release` for a long run |
| `cargo test -p streetlight-proto --test wire` | The bytes of every message in both protocol versions. A change that breaks old peers fails here. `SL_WIRE_WRITE=1` rewrites the files after a deliberate addition |
| `node scripts/check-pages.mjs` | The two web pages' scripts parse |

On 2026-12-24 fuzzing found three bugs, all fixed: a host could crash a viewer's video with an error-correction header
that no decoder takes, or fill up to 1.8 GB of its memory with frames it never finished, and a controller's calibration
could overflow a check. Three seeds then ran 40 to 45 seconds each without a failure.

`scripts/hidden-desktop.sh <command>` runs any check in a KWin, PipeWire and D-Bus of its own, so it neither shows on
nor touches the desktop. `scripts/pair-desk.sh` checks pairing from a notification and by link, the tray menu and the
setup check that way, and `scripts/still-desk.sh` what a still desktop costs.

## Host web API

`cargo test -p streetlight-host --test web_api` serves the actual router on an ephemeral
loopback TCP port and makes HTTP requests. Its Host allowlist stays fixed at port 47990
so a test port does not widen the production policy.

Verified:

- Invalid/missing-port Host values return 403, including `GET /api/status` with
  `Host: evil.example:47990`.
- All three allowed authorities (`127.0.0.1:47990`, `localhost:47990`, `[::1]:47990`)
  accept settings updates with the correct token. A missing/wrong/duplicate token fails.
- Foreign, `null`, lookalike and HTTPS Origins fail for non-GET requests;
  an absent Origin is permitted with a valid token (CLI requests).
- App command changes require `"confirm": true` (409 otherwise), including additions,
  removals, changes by app ID, and duplicate-ID shadowing/reordering. Successful
  command changes are logged at warn level.
- Both `/` and `/index.html` contain the process token, with `Cache-Control: no-store`.
- Token files are atomically replaced with mode 0600 in a private, user-owned 0700
  directory. Token symlinks are replaced without modifying their targets; unsafe
  directory permissions are rejected.

The host requires `XDG_RUNTIME_DIR`; its token is written to
`$XDG_RUNTIME_DIR/streetlight/token`. The `pair` CLI reads that file and sends the
correct Host and `X-Streetlight-Token`. A fresh random 256-bit token is generated per
host run, after binding HTTP so a second host cannot overwrite a running host's token.

Live verification: the host UI rendered in the browser pane, populated status/devices/
settings, and tracked a running stream. `streetlight-host pair <PIN>` successfully
approved a real client using the isolated test token/config. UI mutation handling is
covered by HTTP tests and the shared fetch helper; app command confirmation was not
clicked in the browser.

## Loss/reordering matrix

Run from an idle host desktop:

```bash
scripts/loss-matrix.sh
```

The script refuses non-Wayland/non-KWin sessions and occupied host ports, builds release
binaries/examples, creates scratch config and runtime/token directories, then pairs a
headless dump client. For each case it plays `testsrc2` at 1920×1080@60 on the streamed
virtual output for a 15-second, 30,000 kbit/s HEVC session with default 20% FEC. It never
sends input or plays decoded audio. Every background process is bounded by `timeout`
and cleaned up by PID in an EXIT trap. Original Wayland/PipeWire sockets are used via
explicit runtime paths; real Streetlight settings, certificates and pairings are untouched.
Logs/dumps remain in the printed `/tmp/streetlight-loss.*` directory for inspection.
`SL_SKIP_BUILD=1` skips only the build when freshly built binaries already exist.

The test-only impairment variables apply to **both video and audio datagrams**, before
decryption/reassembly. They are off by default, validated at stream start, and log a
warning when enabled:

| Variable | Meaning |
|---|---|
| `SL_TEST_DROP=0.05` | Independently drop each packet with probability 0.05 |
| `SL_TEST_BURST=20:0.01` | When not already in a burst, start a 20-packet drop burst with probability 0.01 |
| `SL_TEST_REORDER=0.01` | Hold a packet, pass the next accepted packet first, then release it (1 ms idle fallback) |
| `SL_TEST_SEED=7` | Seed for reproducible decisions on the same packet arrival sequence |

Only the media client receives impairment variables; QUIC control remains unimpaired.
The reassembler permits 2 ms for a missing older frame when a newer frame completes,
then reports `Lost` and releases newer frames. Socket-timeout polling releases held
packets and completed frames even if traffic stops. Reordering, trailing gaps and
u32 sequence rollover have deterministic unit tests.

`--dump file.hevc --report json` emits one Stats JSON line per second, alongside normal
connection/log output. Totals include reassembled video frames, frames actually delivered
past keyframe gating, lost/recovered frames, IDR requests successfully sent, keyframes,
missing audio packets, injected drops, and maximum delivery gap/recovery time. `fps`
counts delivered frames; `frames` counts complete frames even if skipped while waiting
for a keyframe. Packet counters exclude injected drops. Maxima include an ongoing stall;
startup before the first keyframe is excluded from the delivery gap. Recovery time is
measured from the client's first outstanding Lost event to a delivered keyframe.
Host media logs include IDR-request and keyframe-send counts in each 5-second interval.

Measured final run (seed 7; artifacts `/tmp/streetlight-loss.Q8bzN1QW`):

| Impairment | Frames | Lost | FEC recovered | IDR requests | Keyframes | Dropped packets | Max gap ms | Max recovery ms | Decode errors |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| none | 894 | 0 | 0 | 1 | 1 | 0 | 83.30 | 0.00 | 0 |
| random2 | 896 | 0 | 529 | 1 | 1 | 1051 | 67.50 | 0.00 | 0 |
| random10 | 870 | 23 | 862 | 24 | 24 | 5423 | 67.20 | 15.07 | 0 |
| burst | 526 | 363 | 47 | 236 | 108 | 9220 | 349.98 | 313.67 | 0 |
| reorder | 892 | 0 | 4 | 1 | 1 | 0 | 84.33 | 0.00 | 0 |

Baseline averaged **59.6 fps** including startup. Random10's maximum recovery was
**15.07 ms**, below two 60 Hz intervals plus measured RTT (33.33 + 0.083 ms).
Burst loss's largest delivery gap was **349.98 ms**, below 500 ms. Random10 lost
33 audio packets; burst loss lost 428. Those audio counts come from the headless
receiver; PLC itself is verified separately below.

`ffmpeg -v error -threads 1 -i <dump>.hevc -f null -` produced no errors in any case,
including no RPS errors after recovery. `scripts/report-loss.py <artifact-directory>`
checks all five reports, decode logs, FEC recovery, no spurious baseline/reorder loss,
≥55 average baseline fps, ≤500 ms gaps, and ≤2 frame intervals plus RTT for random10
recovery. Startup is included in the 15-second frame totals. Reorder-only FEC recovery
can be nonzero when a parity packet arrives before a delayed original shard.

## Audio loss

The UDP receiver test drops an entire audio sequence number, verifies a single loss
callback between the surrounding packets, and verifies that later audio/video continues.
Linux playback and the diagnostic self-test use Opus PLC for that callback:
`decode_float(&[], <240 stereo samples>, true)`. A real Opus encoder/decoder test verifies
240 samples/channel from concealment and successful subsequent decoding, without
opening an audio device. At most 100 missing packets are concealed after a long outage
to avoid building a playback backlog. The default platform loss callback leaves a short
gap; C ABI/iPad playback does not yet implement PLC and remains untested on hardware.

## Build and static checks

```bash
cargo build --release --workspace --bins --examples
cargo test --workspace
cargo build --release -p streetlight-client --features webview --bins --examples
cargo clippy --workspace
```

The P0 release workspace/webview builds and their 13 tests passed. At that checkpoint, `client-core/src/ffi.rs` had 20
existing `clippy::not_unsafe_ptr_arg_deref` errors, so the plain workspace clippy command
failed. With only that lint allowed:

```bash
cargo clippy --workspace -- -A clippy::not_unsafe_ptr_arg_deref
```

the workspace check passes with existing warnings (generated VA bindings, unused decoder/
settings/modifier fields, and existing audio/capture/input/session-start style warnings).
No new warnings were introduced by P0. P1 status follows below.


## P1 / Pi verification (2026-11-09)

Native Pi build: Rust 1.99.1, GTK 4.18.6, WebKitGTK 2.54.0, FFmpeg 7.1.5 (Raspberry Pi
request-decoder/SAND patches), 4 GB Pi 5 at `neo.local` on Gigabit Ethernet. The same
`ffmpeg-sys-next` 9 crate builds against those installed FFmpeg 7 headers. See [PI.md](PI.md)
for setup, exact scripts, install/launch steps, and outstanding physical-device checks.

The decoder discovers vc4-drm `/dev/dri/card1` and logs hardware HEVC via `/dev/media0`
and `/dev/video19`. Cage advertises NV12/SAND128. GTK offload logs show the dmabuf
subsurface attached, and `kmsprint` confirms NV12 directly on a 3840×2160 HDMI plane.
No separate KMS implementation or CPU pixel-copy fallback was needed on this machine.

The host now requests `spa_meta_header` metadata and sends its per-buffer `pts`, which
was verified in the host log. The former `pw_stream_get_time().now` fallback was stale
for this video source and produced a growing, invalid latency; it is no longer used.
An explicit receive-time approximation is logged if a source supplies no metadata.
Only samples after clock synchronization contribute to capture-to-complete percentiles.
Actual GDK presentation feedback is associated with the frame clock's painted frame;
zero/absent feedback is not replaced with a predicted time. Decode work is measured
separately from decode-complete → presentation queue time.

Each smoke mode ran for approximately 15 seconds. Counts include startup; the GUI
one-second timer can extend the first interval. Values below are the largest p95 of
the five-second windows from the final timestamp/color-corrected run (BT.601/full). All modes had **zero
lost frames, bad packets, and decode errors**.

| Mode | Decoded frames | Presented frames | Capture→complete p95 ms | Decode p95 ms | Queue→present p95 ms | Capture→present p95 ms |
|---|---:|---:|---:|---:|---:|---:|
| 1080p60 decode only, 30 Mbit/s | 882 | — | 4.416 | 3.112 | — | — |
| 4K60 decode only, 80 Mbit/s | 890 | — | 12.764 | 10.490 | — | — |
| 1080p60 GTK | 883 | 879 | 4.403 | 3.079 | 16.244 | 23.368 |
| 4K60 GTK | 887 | 886 | 12.727 | 10.990 | 16.617 | 39.505 |

Artifacts: host `/tmp/streetlight-pi.z50Gf2Cb`, Pi `/tmp/streetlight-test.XhZWGqlV`.
Both dump modes passed color metadata and six-bar checks: maximum channel error
4/255 at 1080p and 2/255 at 4K. Both presentation modes report an active NV12 plane
with BT.601/full, matching the negotiated stream.
The **4K ≤8 ms decode target is not met**. `scripts/pi-smoke.sh` exits nonzero for
those two latency checks; all functional/loss/presentation checks pass. 1080p meets
the Pi's decode target and the 5 ms capture→complete target over the tested LAN.

The Pi's actual WebKit UI connected using a bootstrap pairing, cancelled an
in-flight Start and restarted Desktop through the asynchronous bridge. The test waits
for all three host sessions (bootstrap, cancelled start, restarted stream), ensuring
it cannot pass on the first start alone. After six seconds the final feedback was
`last_frame=344`, `frames_lost=0`, `idr_requests=1`, `decode_us_avg=2942`.
Normal UI exit stopped the session and closed QUIC without an abort. Artifacts:
`/tmp/streetlight-pi-ui.d55iqhcy`, Pi `/tmp/streetlight-ui.FPVUSK2M`.

Audio initially failed because ALSA default playback bypassed PipeWire; it entered a
`POLLERR` loop after opening its fixed buffer. The failed 30-second check was stopped,
and its repeated-error log was compacted. `pipewire-alsa` is now installed/documented.
Playback appears as `PipeWire ALSA [streetlight-client]` linked to both channels of the
HDMI sink. Backend errors are counted, only the first is logged, and a failed stream
is closed promptly. A fresh 30-second 4K60/audio check passed with zero underruns/errors
at fixed 240 frames (5 ms). Physical tone audibility is pending user confirmation.

The **30-minute 4K60 / 80 Mbit/s audio-enabled soak passed** (1800 Stats reports):

| Metric | Measured |
|---|---:|
| Decoded / presented frames | 107,610 / 106,752 |
| Lost frames / decode errors / bad packets | 0 / 0 / 0 |
| Audio underruns / backend errors / lost packets | 0 / 0 / 0 |
| Client CPU, mean / max (100% = one core) | 9.43% / 9.76% |
| Temperature maximum / throttle flags | 51.25°C / 0 |
| RSS, first → last | 155.97 → 156.97 MiB |
| Largest five-second decode p95 | 10.978 ms |
| Final delivered fps | 59.985 |

Artifacts: host `/tmp/streetlight-soak.FGQfYJom`, Pi `/tmp/streetlight-soak.Lb7wG05K`;
`summary.json`, per-minute `metrics.jsonl`, client/host logs, and KMS properties are retained.
This run validates sustained transport, decode, presentation and HDMI audio routing.
It used the original BT.709 limited stream. Its active NV12 plane reported **BT.601/full**,
exposing a color mismatch; it does **not** establish correct color presentation.

The subsequent compatibility fix negotiates BT.601/full on Pi/GTK <4.20 and explicitly
converts/encodes it at the host. See [PI.md](PI.md) for the GTK limitation and override.
The broad VA BT.601 preset initially altered primaries as well as the matrix; flat
samples exposed that error. Explicit VA properties retain sRGB primaries/TRC and
select only the BT.601 matrix. `scripts/check-color.py` verifies full-range/BT.470BG
matrix/sRGB transfer/BT.709 primaries metadata and median RGB values in six flat bars
against the tagged source. A 1080p check gave maximum channel error **3/255**
(tolerance 6); artifacts `/tmp/streetlight-pi.A7okFAmx/decode1080.color-check.json`.
The source is explicitly tagged to prevent mpv guessing a different HD matrix.

The user confirmed the corrected 4K60 TV picture looked good during a separate
preview (`/tmp/streetlight-soak.3yoO8wt2`, Pi `/tmp/streetlight-soak.Za8z16V9`). That
preview was stopped after confirmation and is not counted as another full soak.
The final corrected-color smoke table is above; the 30-minute run was not repeated
merely to attach its duration to the color fix.

Additional P1 regression coverage:

- Actual QUIC tests reject a concurrent pairing, retain the first pending request,
  clear it on disconnect, and enforce one accepted attempt per IP per five seconds.
  A competing paired client's Start returns `host busy` before capture is touched.
- Input and feedback are accepted only from the session owner; ending a session drops
  its virtual input devices. `--no-input` also disables gamepad forwarding.
- Feedback sends the actual delivered frame number plus IDR requests. The ALPN was
  changed to `streetlight/2`; both clients and host must be rebuilt.
- Virtual output names include the certificate fingerprint prefix and display name.
  `/api/status.status.output_name` lets scripts target the exact monitor.
- `node scripts/check-bridge.mjs` verifies one-shot PIN delivery and 500 cancelled
  pairing subscriptions without stale callbacks.
- The input probe writes a heartbeat only while fullscreen/focused on the target output;
  selftest stops new keyboard/mouse events if that heartbeat becomes stale. Release
  events remain permitted. A unit test rejects a stale heartbeat.
- The unimplemented Text message and unused `sl_input_text` entry point were removed.
  Hardware key scancodes remain supported. DESK-11 brought both back, with a host that types them.
- Raw-pointer C exports have explicit unsafe Rust contracts and safety documentation.
  Their C calling conventions are unchanged. Plain workspace clippy now completes;
  only existing warnings remain.

`scripts/e2e.sh` passed on the final source (artifacts `/tmp/streetlight-e2e.Kwqp3aA7`):
471 frames in eight seconds, zero lost frames and an error-free FFmpeg decode; exact
absolute/relative pointer coordinates, safe key down/up pairs, scroll/button/touch
sequences; virtual gamepad press/release/stick/removal; 440 Hz at −31.0 dBFS; actual
WebKit stream with zero-loss frame feedback. Only the focused virtual-output probe
received keyboard/mouse events.

The script exposed two lifecycle issues now corrected: fire-and-forget Stop followed
by immediate runtime shutdown left the host busy, and lazily created uinput devices
could lose the first event before KWin discovered them. Stop now awaits host release
and flushes QUIC close; the injector waits for compositor discovery. GUI shutdown
explicitly releases transport before main-thread Tokio TLS teardown, avoiding an
exit-time abort. In-flight UI cancellation queues Stop without blocking GTK.

Final release workspace and webview builds, **18 Rust tests**, plain workspace clippy,
`node scripts/check-bridge.mjs`, shell syntax and Python compilation pass. Existing
clippy warnings remain; the former raw-pointer C ABI lint failures are fixed.

Still pending beyond this Pi-focused pass: automatic host GPU selection on multi-GPU
systems, measured 120/144 Hz virtual refresh selection, encoder quality/QVBR/VMAF tuning,
physical Pi keyboard/mouse/Xbox/DualSense checks and tone audibility confirmation,
and the Mac/iPad build and hardware matrix.


## P2 verification (2026-11-09)

[P2.md](P2.md) records the changing-loss bitrate/codec matrix, focused Wayland lock
and cursor checks, native Pi Auto/HEVC negotiation, app process lifecycle tests, and
negative HDR negotiation evidence. The current ALPN is `streetlight/3`; earlier P1
protocol/version references above are historical. The P2 source passes 27 Rust tests,
plain clippy with existing warnings and release workspace/webview builds. Earlier
normal and locked E2E runs passed; the latest rerun skipped keyboard/mouse after
probe focus changed and correctly failed its strict input assertions. Details and
final input-free Pi NV12/color checks are in P2.md.
HDR acceptance remains incomplete because the available KWin source rejects the
required 10-bit capture format. The previous 30-minute Pi soak was a P1 measurement;
it has not been relabeled as a full P2 soak.


## gamescope G0 spike (2026-11-12)

The by-hand spike in [GAMESCOPE.md](GAMESCOPE.md), on this PC (RX 9070 XT, RADV,
gamescope 3.17.0 from CachyOS). Each gamescope ran headless in its own process group
and was stopped by that group. Nothing was injected through uinput, and the running
host was not touched.

| Check | Result |
|---|---|
| `gamescope --backend headless -W 1920 -H 1080 -r 60 -- vkcube` | Starts on the 9070 XT with Xwayland on `:2`. Wayland display `gamescope-0`, libei socket `$XDG_RUNTIME_DIR/gamescope-0-ei` |
| PipeWire node | `Video/Source` node named `gamescope`. Its client carries `pipewire.sec.pid` = gamescope's PID (kernel-checked), so the host can match its own instance |
| Capture (`capture-test 6 … 1920x1080 --node 86`) | Negotiated **BGRx, modifier 0x0 (linear)**, max 60/1. 358 frames in 6 s. Import + VPP + HEVC encode averaged **3.5 ms**. The extracted frame shows vkcube, pillarboxed 4:3 in 16:9 |
| Capture at 3840×2160 | Linear BGRx again, 359 frames in 6 s, **11.2 ms** average (11.5–11.8 ms steady), within the 16.7 ms budget at 60 Hz. No KWin-path host encode figure exists to compare with; G1 measures both |
| Keyboard and mouse through libei (`reis` 0.7.1) into an X11 logger running as gamescope's app | Seat offers pointer, absolute pointer, keyboard, button and scroll. Keys `h` and `i` arrived as down/up pairs. An absolute move to (960, 540) and a left click arrived at **960,540**: libei's coordinates are the output's pixels |
| uinput keyboard and mouse under headless gamescope | **Not tested on purpose**: per the source, headless gamescope has no libinput, so they would go to the desktop. That's why G2 uses libei |
| NV12 from gamescope | Not tried. `capture/pipewire.rs` offers RGB only; that's G4 |

`capture-test` gained `--node ID` (`Source::Node`) for this. The source capture
timestamp is the receive-time approximation: gamescope's buffers carry no
`spa_meta_header`. Release build and `cargo test -p streetlight-host` (18 tests) pass.


## gamescope G1, host side (2026-11-12)

`capture-test … --gamescope CMD` launches CMD through `capture::gamescope::launch`,
the same function a gamescope app's stream uses, and captures its node. No client
ran on this PC and the user's `settings.json` wasn't touched.

| Case | Result |
|---|---|
| `--gamescope vkcube`, 1920×1080 | Node found by its client's `pipewire.sec.pid`. BGRx linear, 359 frames in 6 s, 3.6 ms average import + encode. gamescope's group stopped at the end |
| `--gamescope glxgears`, 2560×1440 (OpenGL through gamescope's Xwayland) | 359 frames in 6 s, 5.6 ms average. The extracted frame shows the gears |
| `--gamescope "steam steam://open/bigpicture"` with Steam running on the desktop | Refused before anything starts: "quit Steam on the PC first …" |
| `--gamescope "exit 3"` | "gamescope exited before it started streaming", group stopped |
| After every case | `pgrep gamescope` empty |

Release build, `cargo test -p streetlight-host` (**21 tests**, 3 new in
`capture::gamescope`: command quoting, Steam detection, node lookup) pass. Clippy adds
no warnings in touched files.

**iPad stream (2026-11-12).** The installed host was rebuilt at cef5df5 and given the app
`{"id": "vkcube-gs", "command": "exec vkcube", "compositor": "gamescope"}`. mpimc on the
iPad started it at its native **2732×2048@60**, HEVC 20 Mbit/s:

| Check | Result |
|---|---|
| Launch | gamescope up and its node (74) found 0.2 s after spawn; BGRx, modifier 0x0 (linear) |
| Frame rate | 60.0 fps for the whole stream, 0 lost frames, 0 send errors, 1 IDR (the first), RTT 4 ms |
| PC's screens | KWin's outputs stayed DP-3 only: no virtual output, nothing on the monitor |
| Input | "keyboard, mouse and touch withheld" logged once; the DualSense connected as gamepad 0 |
| Stream end | "stopped app 'vkcube-gs' process group", then `pgrep -a gamescope` empty |
| Host memory | 60 MB RSS during the stream, 54 MB after |

## gamescope G2, host side (2026-11-12)

`capture-test … --gamescope CMD --input-test` launches CMD in gamescope as an app
stream does, then sends a fixed list of client events (`InputEvent`s) through the
same `Translator` and `EiSender` the stream's injector uses. Nothing went through
uinput and the running host wasn't touched. `SL_INPUT_DELAY_MS` gives a slow app
time to open its window first.

| Case | Result |
|---|---|
| Socket lookup | `/run/user/1000/gamescope-0-ei`, found 0 s after the node. gamescope's device was ready ("5 interfaces") within about 1 s |
| X11 logger (G0's `keylog`, a 1920×1080 window) at 1920×1080 | `h` and `i` down/up; absolute move to the middle then left click at **959,539**; relative move of 100,50 then right click at **1059,589**; wheel up as **button 4**, down as **button 5**; a first-finger tap at a quarter of the screen as a left click at **479,269**; a second finger ignored |
| alacritty (winit, X11) running `stty raw; head -c 2` | The terminal received `hi` |
| alacritty running `cat`, fullscreen | The stream's last frame shows `hi` echoed |
| Leaving | Disconnects with `ei_connection.disconnect`; gamescope logs no client error. `pgrep gamescope` empty after every case |

Notes:
- Frame grabs from these raw HEVC files must pick frames by index. `-sseof` gave a stale frame and made a working echo look broken.
- gamescope sends a frame only when the picture changes: 6 frames in 5 s for an idle terminal, about 5 a second for one printing the time 5 times a second.
- alacritty left windowed opens at 1000×690 and gamescope scales it to fit, pillarboxed. Absolute positions would land off target in such a window (APPS.md).

`cargo test -p streetlight-host`: **27 tests** pass, 6 new since G1 (translation,
socket lookup, `-w`/`-h` parsing). Clippy adds no warnings in the new code.

## Controller rumble (2026-12-15)

Before the fix, a program uploading a rumble effect to the host's virtual pad was blocked
for **30.24 s** and then got `ETIMEDOUT`, because nothing answered it. Virtual devices only;
no real controller has been tried yet.

```bash
cargo test -p streetlight-host --lib -- rumble effects_add --include-ignored     # needs /dev/uinput
cargo test -p streetlight-client --bins -- host_rumble --include-ignored         # needs /dev/uinput
cargo test -p streetlight-host-core --features desktop --test desktop_service rumble
```

| Check | Result |
|---|---|
| A game uploads to the host's virtual pad while a viewer is connected over QUIC | Returns within 250 ms. The viewer gets the start, a renewal and the stop |
| Effect delay, length, endless effects, overlapping effects, repeated stops | Unit tests pass |
| Shared service to `Client::take_gamepad_rumble` | Delivered once, only with the controller grant, and not for a stale stream |
| Linux viewer playing on a virtual controller with motors | Both motors reach the requested level, and stop on a stop command or when the command expires |
| iOS viewer, Xcode 27.2 | Simulator and unsigned device builds succeed, and 29 unit tests pass. Simulators have no controller motors, so playback itself is unverified |

## Sealed media probes (2026-12-15)

A probe tells the host where to send video. It used to carry the stream's token in the clear, so anyone who saw one
could send a copy from another machine and take the stream. Viewers now encrypt and number it when the host supports
that, and the host accepts an older viewer's plain probe only from its control address.

```bash
cargo test -p streetlight-proto --lib -- probes
cargo test -p streetlight-host-core --lib -- probes
cargo test -p streetlight-client-core --lib -- sealed_probes
cargo test -p streetlight-host-core --all-features --test desktop_service
```

| Check | Result |
|---|---|
| A plain probe from another address (127.0.0.2 against a viewer on 127.0.0.1) | Refused. Accepted from the viewer's own address |
| A copy of a sealed probe, from either address | Refused. So is an older counter, another stream's key, a changed byte, and a plain probe after a sealed one |
| A new stream | Starts over, and refuses the previous stream's probes |
| The viewer against a host that supports it | Sealed probes only, the token never on the wire, counters growing across two streams |
| Viewer to the shared desktop service over loopback | The host lists the extension, and video streams |

| `scripts/e2e.sh` on the live KDE desktop (2026-12-17) | `PASS: video, gated input, gamepad, audio, webview UI`. 451 frames at 59.9 fps and 37 Mbit/s, none lost, no bad packets, decodes cleanly |
| The same viewer and KDE host, video only, in a private network namespace | The host logs `media peer is [::ffff:127.0.0.1]:52961 (sealed probe)`. The stream decodes cleanly |

`e2e.sh` needs the desktop's own `XDG_SESSION_TYPE=wayland` and `WAYLAND_DISPLAY`, and the host's fixed ports, so stop
an installed `streetlight-host` service first. The video-only check runs beside it under `unshare -rn`, with
`ip link set lo up`, the desktop's absolute `WAYLAND_DISPLAY` and `PIPEWIRE_RUNTIME_DIR=/run/user/1000`.

Not run: the loss matrix, and the Apple and Android apps against a new host. Their Rust core is the one tested here. Lab relays that forward media from another machine need viewers built
from this version, because the host refuses an older viewer's probe from a relay's address.

## NOW-2 baseline: the KDE host before the shared service (2026-12-17)

Recorded at commit `11cd92e` on the live KDE desktop, as step 0 of
[plan-kde-host.md](../plan-kde-host.md). Step 4 runs the same tests against `serve --service` and compares
with these numbers. Both tests need the installed `streetlight-host` service stopped; it was started again afterwards.

`scripts/e2e.sh`: `PASS: video, gated input, gamepad, audio, webview UI`. 464 frames at 59.9 fps and 37.1 Mbit/s,
none lost, no bad packets, decodes cleanly. The 440 Hz tone arrived at −31.0 dBFS.

`SL_SKIP_BUILD=1 scripts/loss-matrix.sh` (seed 7; artifacts `/tmp/streetlight-loss.MlpB4sXh`):

| Impairment | Frames | Lost | FEC recovered | IDR requests | Keyframes | Dropped packets | Max gap ms | Max recovery ms | Decode errors |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| none | 890 | 0 | 0 | 1 | 1 | 0 | 169.22 | 0.00 | 0 |
| random2 | 889 | 0 | 517 | 1 | 1 | 1040 | 200.10 | 0.00 | 0 |
| random10 | 866 | 22 | 853 | 23 | 23 | 5412 | 173.13 | 14.80 | 0 |
| burst | 528 | 365 | 51 | 233 | 111 | 9220 | 349.96 | 297.70 | 0 |
| reorder | 855 | 0 | 5 | 1 | 1 | 0 | 166.83 | 0.00 | 0 |

Against the earlier run above, losses, repairs and keyframes are within a few percent. Two differences:

- **Max gap** is about twice as long in four rows. Every one falls in the first second, before the test pattern
  starts moving on the new virtual monitor; after that each run holds 60 fps. It measures the idle start, not
  recovery.
- **Reorder** delivered 855 frames instead of 892. A few seconds fell to 46–57 frames with nothing lost and no decode
  errors, so capture or delivery slowed rather than repair. One run can't tell which; repeat it in step 4.

### The same tests against `serve --service` (step 3, 2026-12-17)

Both scripts take the serve mode from `STREETLIGHT_SERVE`; empty runs plain `serve`, as before.

`STREETLIGHT_SERVE=--service scripts/e2e.sh`: `PASS: video, gated input, gamepad, audio, webview UI`. 463 frames,
none lost, decodes cleanly; the tone arrived at −31.0 dBFS. Its first two runs found what the service lacked:
newly paired devices had no controller grant, and touch never reached the platform.

`STREETLIGHT_SERVE=--service scripts/loss-matrix.sh` (artifacts `/tmp/streetlight-loss.57ZSSwLq`):

| Impairment | Frames | Lost | FEC recovered | IDR requests | Keyframes | Dropped packets | Max gap ms | Max recovery ms | Decode errors |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| none | 884 | 0 | 0 | 1 | 1 | 0 | 231.58 | 0.00 | 0 |
| random2 | 890 | 0 | 500 | 1 | 1 | 1043 | 168.76 | 0.00 | 0 |
| random10 | 864 | 22 | 855 | 22 | 22 | 5402 | 234.08 | 15.10 | 0 |
| burst | 523 | 379 | 49 | 234 | 110 | 9260 | 360.61 | 297.70 | 0 |
| reorder | 891 | 0 | 9 | 1 | 1 | 0 | 169.94 | 0.00 | 0 |

Within a few percent of the baseline. Reorder delivered 891 frames this time, so the baseline's 855 was the slow
run. The longer max gaps are again in the first second.

### With the whole web API on the service (step 4, 2026-12-17)

`scripts/web-api.sh` checks the host page's API against `serve --service` while a viewer streams: status, PIN
entry, host chat, the file room, settings (which apply at once and which need a restart, and that new app commands
need confirming), device grants, and that mutations need the token. It runs itself in a private network
namespace, so it can run beside an installed host, and opens no file picker. All 15 checks passed, with no
warnings in the host log.

`STREETLIGHT_SERVE=--service scripts/e2e.sh`: `PASS: video, gated input, gamepad, audio, webview UI`. 465 frames
at 59.9 fps and 37.0 Mbit/s, none lost; the tone arrived at −31.0 dBFS.

`STREETLIGHT_SERVE=--service scripts/loss-matrix.sh` (artifacts `/tmp/streetlight-loss.CbH88Jjh`):

| Impairment | Frames | Lost | FEC recovered | IDR requests | Keyframes | Dropped packets | Max gap ms | Max recovery ms | Decode errors |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| none | 889 | 0 | 0 | 1 | 1 | 0 | 161.89 | 0.00 | 0 |
| random2 | 888 | 0 | 492 | 1 | 1 | 1040 | 198.52 | 0.00 | 0 |
| random10 | 861 | 25 | 854 | 26 | 26 | 5409 | 183.01 | 29.93 | 0 |
| burst | 524 | 379 | 39 | 236 | 106 | 9260 | 299.95 | 263.34 | 0 |
| reorder | 892 | 0 | 3 | 1 | 1 | 0 | 150.26 | 0.00 | 0 |

Against the baseline, every row is within a few percent; reorder is back to a full run.

### `serve` on the service by default (step 6, 2026-12-17)

Plain `serve` now runs the desktop service, so the scripts need no `STREETLIGHT_SERVE`. `scripts/web-api.sh` passed.
`scripts/e2e.sh`: `PASS: video, gated input, gamepad, audio, webview UI`, 466 frames at 60.0 fps and 37.2 Mbit/s, none
lost; the tone at −30.9 dBFS. `SL_SKIP_BUILD=1 scripts/loss-matrix.sh` (artifacts `/tmp/streetlight-loss.eEus6p0h`):

| Impairment | Frames | Lost | FEC recovered | IDR requests | Keyframes | Dropped packets | Max gap ms | Max recovery ms | Decode errors |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| none | 879 | 0 | 0 | 1 | 1 | 0 | 211.04 | 0.00 | 0 |
| random2 | 890 | 0 | 512 | 1 | 1 | 1042 | 168.67 | 0.00 | 0 |
| random10 | 862 | 29 | 852 | 30 | 30 | 5445 | 171.92 | 15.15 | 0 |
| burst | 528 | 362 | 41 | 237 | 108 | 9220 | 316.90 | 264.88 | 0 |
| reorder | 886 | 0 | 5 | 1 | 1 | 0 | 218.03 | 0.00 | 0 |

In line with the baseline. random10 lost 29 frames to the baseline's 22, about 1% of the run; the three service runs
lost 22, 25 and 29, so that is run-to-run spread. No run logged a warning or left a virtual monitor behind.

Not run: the Pi viewer launching a Steam game, and a gamescope game. Both start games on the host's desktop.

## Clipboard and chat in the Linux and Mac viewers (NOW-4, 2026-12-20)

`scripts/viewer-panel.sh` runs beside the installed host in its own network namespace. It pairs the real webview
viewer with a scratch `serve`, grants chat and the clipboard, and scripts the viewer through its web UI while the host
answers through `/api/chat`. It passed:

- the viewer posts through the bridge, and the host reads it back as a viewer message
- the host's reply and both viewer messages show in the panel
- a message typed into the panel and sent with Enter reaches the host
- Escape closes the panel and keeps the stream
- this host has no `wl-clipboard`, so it advertises no clipboard; the viewer refuses "Copy host text here" with "host
  does not support the requested clipboard format", before touching the local clipboard
- the host logged no warnings, and no virtual monitor was left behind

The script fires the panel's opening event itself, because it can't press Ctrl+Alt+Shift+C.

The Mac viewer builds on the MacBook with no Swift warnings, and `build.sh --checks` passed, now with the chat wire
format: every reply the core sends decodes, both actions encode as the core expects, and the 2 KiB and control
character limits match.

### With `wl-clipboard` on the host (2026-12-20)

With `wl-clipboard` 2.3.0 installed, the host advertises its clipboard. The script now runs the viewer in an
invisible nested KWin (`kwin_wayland --virtual` under its own D-Bus), so the viewer has a clipboard of its own and its
window stays off the desktop. It saves the desktop clipboard first and puts it back afterwards. It passed:

- the two clipboards are separate
- **Send my clipboard to the host** put the viewer's text on the desktop clipboard
- **Copy host text here** fetched the desktop's text, and the viewer reported it copied
- chat and Escape as before; no host warnings, nothing left behind, the desktop clipboard restored

One hop can't be scripted: the fetched text reaching the viewer's own clipboard. The Wayland log
(`SL_PANEL_DEBUG=1`) shows why. GTK offers the text with `set_selection(…, 0)`, and KWin cancels it at once,
because no real input gave the viewer an event serial. A real click gives one.

Not yet checked: that hop by hand, and the Mac viewer's panel against a live host.

## App launcher in the Mac, iOS and Android viewers (NOW-5, 2026-12-20)

All three list the host's apps through the existing app list call, and start one with `app` set and
`virtual_display: true`, as the Linux viewer does. Android's bridge gains one call (`apps`, JNI ABI 2).

- **Mac:** `build.sh --checks` passed on the MacBook, with no Swift warnings. A new check covers the
  list filter, which drops the plain desktop and anything unreadable.
- **iOS:** the app and its tests compile for the simulator (`build-for-testing`), with no new warnings.
  `testAppListLaunchesAnAppAndReturnsToTheDesktop` is written but did not run. Xcode on the MacBook
  reports CoreSimulator out of date (1174.21 against 1215.3) and needs an administrator to install its
  components.
- **Android:** `:app:assembleDebug :app:assembleDebugAndroidTest` built. The device tests did not run:
  no device or emulator was attached.

Not yet tried: any of the three starting an app on a live host. That launches the app on the host's
desktop.

## Steam library with artwork (GAME-1, 2026-12-20)

The host sends each app's picture over the control connection (extension 20, `APP_ARTWORK`),
read from Steam's local cache, and the host page hides games.

- **Host:** `cargo test -p streetlight-host-core --features desktop --test desktop_service` passed,
  19 tests. `app_grant_gates_catalog_and_direct_launch` now checks that pictures need the apps
  grant and come only for listed apps. `cargo test -p streetlight-host --lib banner` passed. It
  covers both cache layouts and refuses non-pictures, oversized files and symlinks.
- **Linux viewer, live:** `scripts/viewer-apps.sh` passed against a scratch host on this PC's
  real Steam library, with 11 games. With one hidden, the other 10 were listed, all 10 with
  banners, matching the files in Steam's cache. The hidden game was neither listed nor pictured.
  Nothing was launched.
- **Mac:** `build.sh --checks` passed with no Swift warnings. A new check decodes a picture and
  refuses data that isn't one.
- **iOS:** the app and tests compile for the simulator. The app list test now also waits for a
  picture, but it didn't run: the MacBook's simulator support still needs updating.
- **Android:** the app and its device tests built (JNI ABI 2 gains `artwork`). The device tests
  didn't run: no device was attached.

## Resume, quit and switch games (GAME-2, 2026-12-20)

The KDE host keeps a game in gamescope running after its stream stops (`game_keepalive_secs`,
default 300). Viewers learn about it through extension 21, `APP_SESSION`. Both live tests run
`vkcube` in a headless gamescope as the game, in private network and mount namespaces beside the
installed host. Nothing appeared on the desktop, and no real game was started.

- **`scripts/game-resume.sh` passed** (command-line viewer, keep time 12 s):
  - a viewer killed mid-stream left the game running and kept
  - starting it again, asking for 1920×1080, resumed the same gamescope at its 1280×720
  - Quit on the host page ended it
  - an unclaimed game quit after 12 s
  - stopping the host quit a kept game (this found a bug, now fixed: the host left it running)
- **`scripts/viewer-games.sh` passed** (the Linux viewer):
  - an 8 s network blip (100% loss on loopback) cut the viewer off mid-game
  - it reconnected by itself, into the same gamescope ("Back in Cube")
  - leaving the stream showed the game in the app list as "Running · Resume", with **Quit Cube**
  - Quit ended it, and no gamescope was left
- **Service tests** (`desktop_service`, 19 passed): kept games are reported only to devices
  allowed to start apps, Quit works, and a resume asks for the kept size.
- **Mac:** a new check covers decoding a kept game, and that a viewer resumes only its own game,
  with time left.
- **iOS:** two new tests: a dropped viewer comes back only to a kept game, and Quit and Switch.
  They compile but didn't run, because the MacBook's simulator support still needs updating.
- **Android:** builds. Its reconnect could relaunch an app (a NOW-5 bug), and that is fixed now.
  The device tests didn't run: no device was attached.

## Games of Lutris, Heroic and RetroArch (GAME-1, 2026-12-22)

```bash
cargo test -p streetlight-host library
cargo build --release -p streetlight-host -p streetlight-client --features streetlight-client/webview
scripts/game-library.sh              # under a minute; hidden KWin, made-up libraries, no real game
```

The tests read each launcher's files as its source code writes them. The script plays one game from
each through a stand-in for the launcher and checks what it was started with, that a picture arrives,
and that a game whose launcher is open is refused. No real Lutris, Heroic or RetroArch was run.

`scripts/viewer-apps.sh` passes again with the changed library (2026-12-22). It had failed since DESK-13, because in its
private network it could not ask the lock screen. It now runs in a hidden KWin.

## Lowest latency or smoothest (GAME-8, 2026-12-22)

```bash
cargo test -p streetlight-client-core pacing
cargo test -p streetlight-client frames_keep
cargo build --release -p streetlight-host -p streetlight-client --features streetlight-client/webview
scripts/frame-pacing.sh              # about a minute; hidden KWins, vkcube, delay on a private loopback
```

The script delays each packet 8 ms give or take 6. "Frame-time error" is how much the time between two
frames on screen differs from the time between their captures, from KWin's own presentation times on
a 60 Hz virtual screen.

| Stream | Mode | Error, median | Error, p95 | Decoded to shown, median |
|---|---|---|---|---|
| 720p30 | Lowest latency | 0.00 ms | 16.67 ms | 10.9 ms |
| 720p30 | Smoothest | 0.00 ms | 0.00 ms | 21.5 ms |
| 720p60 | Lowest latency | 0.00 ms | 16.67 ms | 10.4 ms |
| 720p60 | Smoothest | 0.00 ms | 0.00 ms | 22.8 ms |

`frame_jitter_ms` in the viewer's `--report json` is the average of the last 120. The Mac, iPad and
Android viewers are built with the same timing; no jitter was measured on their screens.

## Settings for each game (GAME-12, 2026-12-22)

```bash
cargo test -p streetlight-client-core games
cargo build --release -p streetlight-host -p streetlight-client --features streetlight-client/webview
scripts/game-settings.sh             # a hidden KWin; the "game" is `sleep`
```

| Check | Result |
|---|---|
| Kept by host and game, gone once all are as for the desktop or the host is forgotten; a layout swaps only what it says | Pass |
| Live, the Linux viewer's own page: the picks are kept, the game streams at 720p30 and the desktop at 1080p60 as before | Pass |
| Live: a controller's A is the game's B, and still the desktop's A | Pass |
| iPad simulator: `testAGamesSettingsLastAsLongAsTheGame` | Pass |
| Mac: built and its checks pass; the settings were not used with a host | Built |
| Android: app, test app and lint; `GameSettingsTest` not run on a device | Built |

`testRichClipboardPutsEachFormAndReadsThePasteButtonsItems` fails on the iPad simulator here, and
fails the same way on the code from before the GAME work (145dbbb).

## Microphone to the host (GAME-10, 2026-12-22)

```bash
cargo test -p streetlight-proto microphone
cargo test -p streetlight-client-core microphone
cargo test -p streetlight-host-core --all-features microphone
cargo test -p streetlight-host --lib audio
cargo build --release -p streetlight-host -p streetlight-client
scripts/microphone-desk.sh           # a hidden KWin with its own PipeWire: nothing is heard or recorded
```

| Check | Result |
|---|---|
| Sound of any length goes out in numbered 10 ms packets; lost ones are filled in, late ones dropped, and a long gap skipped | Pass |
| The PC's side waits for 30 ms of sound before it plays, and never keeps more than 100 | Pass |
| Service: no microphone without the grant, without control or while the PC is locked; it goes off when the grant goes, the PC locks and the stream ends, and the viewer hears of it | Pass |
| Live, the Linux viewer: a program recording from the PC's default input gets the viewer's 440 Hz tone at its level (0.50), with no gap in 3 s; the PC's own input comes back after | Pass |
| A first run lost 10 ms a few times a second: the viewer's recording buffer was shorter than PipeWire's cycle. Fixed | Pass |
| `scripts/surround-sink.sh` again, as the default output is now given back by the same code | Pass |
| iPad simulator: `testMicrophoneSoundBecomesMonoAt48kHz` | Pass |
| Mac and iPad with a host | Built, not run |
| Android: app, test app and lint | Built |
| A real voice chat | Not run |

## Playing together (GAME-13, 2026-12-22)

```bash
cargo test -p streetlight-proto players
cargo test -p streetlight-host-core --all-features --lib play
cargo test -p streetlight-host-core --all-features --test desktop_service a_watcher_let_in
cargo build --release -p streetlight-host -p streetlight-client
scripts/co-op.sh                     # two viewers and a virtual controller each, in a hidden KWin
```

| Check | Result |
|---|---|
| Viewers share four controllers, keep their own numbers, and one that leaves frees its places | Pass |
| Service: no asking without the Controllers grant, which stands without Control; a watcher asks and is let in; its key press is dropped and its controller gets through; rumble reaches it under its own number | Pass |
| Service: control moves and the old controller plays on; stopping it, or its leaving, unplugs its controller | Pass |
| Live, two Linux viewers: the PC's first controller shows Desk's button and stick, its second Lap's, and Lap's goes when Lap leaves | Pass |
| Mac (`build.sh --checks`): a room with players, and one from an older host | Pass |
| iPad simulator: `testAWatcherLetInPlaysAlong` | Pass |
| iPad simulator: `testRichClipboardPutsEachFormAndReadsThePasteButtonsItems`, which this didn't change | Fails |
| Android: app, test app and lint | Built, not run: a test run uninstalls the app on the attached emulator |

## Automatic mouse capture (GAME-7, 2026-12-21)

```bash
cargo test -p streetlight-host --lib -- cursor drawn             # KWin's hidden pointers; gamescope's drawn one
cargo test -p streetlight-client-core --lib pointer              # when a viewer takes the mouse
cargo test -p streetlight-host-core --all-features --test desktop_service pointer
cargo build --release -p streetlight-host && cargo build --release -p streetlight-client-core --example pointer_probe
scripts/gamescope-pointer.sh
```

| Check | Result |
|---|---|
| KWin's marks, from its screencast source: an empty or transparent image is a game hiding the pointer, id 0 is a pointer elsewhere | Pass |
| The viewer takes the mouse after 100 ms of a game hiding the pointer, not for a pointer elsewhere, and lets go when it shows | Pass |
| A game's stream sends a pointer only when the platform draws one | Pass |
| `scripts/gamescope-pointer.sh`: the pointer drawn where the mouse is, with its image; gone after 3.0 s at rest and on relative motion; back on a click; never taken for a game hiding it. Three runs | Pass |
| A pointer image sent before the viewer's start reply is kept (it was lost, which the script found) | Pass |
| Mac: the host's pointer drawn at its place, or under the Mac's own pointer while controlling, scaled with its hotspot; the image from the host's pixels (`clients/macos/build.sh --checks`, a stand-in lock) | Pass |
| Mac: a game hiding the pointer takes the Mac's (not for all monitors); relative motion and clicks without positions; let go where the host's pointer shows, or in place on losing focus, and not taken again until control returns | Pass |
| iPad: the host's pointer drawn at its place; a game hiding it takes the mouse only while in control; motion as whole steps with the rest kept; let go where the pointer shows (a stand-in for iPadOS's lock) | Pass |
| Android: the pointer drawn, and the mouse taken with Android's pointer capture | Built only |
| iPadOS's own pointer lock with a real mouse; Android's with a real mouse or trackpad | Not run |
| A mouse-look game on KWin through any viewer: the lock comes and goes by itself | Not run: the host's mouse is a uinput device that would move the desktop's real pointer |

## Privacy screen (DESK-8, 2026-12-22)

```bash
cargo test -p streetlight-host --lib curtain
cargo test -p streetlight-host-core --features desktop --test desktop_service curtain
cargo build --release -p streetlight-host -p streetlight-client --features streetlight-client/webview
scripts/privacy-desk.sh              # about a minute, all in a hidden KWin
```

`scripts/privacy-desk.sh` runs the host, the viewer and a KWin of two outputs on a D-Bus of their own. The outputs
stand in for the PC's monitors, so the real ones stayed on and the real session was never locked. Its sound has a sealed
PipeWire with a null sink for the PC's speakers.

| Check | Result |
|---|---|
| A device without the right is refused, and the monitors stay on | Pass |
| Both monitors go dark during the stream, the viewer gets its picture, and they come back after | Pass |
| The host killed (SIGKILL) during a stream: the monitors come back, and are on after it starts again | Pass |
| The PC's sound leaves its speakers with the monitors, though the viewer takes no sound; it comes back after the stream, and after a killed host starts again (DESK-9) | Pass |
| The PC's shortcut, called through KDE's shortcut service: the monitors come back with the PC locked, the viewer is told why, and can't start another at once | Pass |
| Behind that lock, starting an app is refused because the PC is locked (DESK-13) | Pass |
| The way out on grabbed keyboards: either side's Ctrl, Alt and Shift, across two keyboards, and only all four keys together | Pass (unit test) |
| Service: a viewer that asked for the privacy screen gets it with every stream, or no stream; not on one of the PC's monitors | Pass |
| Mac (`build.sh --checks`), the iPad app and its tests for the simulator, Android with its tests and lint | Built |
| Real monitors, a real keyboard grabbed and Ctrl+Alt+Shift+Esc typed on it; the Mac, iPad and Android viewers with a host | Not run |

## Locked and restarted PCs (DESK-13, 2026-12-22)

```bash
cargo test -p streetlight-host-core --features desktop --test desktop_service locked
cargo build --release -p streetlight-host -p streetlight-client-core --bin streetlight-host --example lock_probe
scripts/lock-desk.sh                 # about a minute, all in a hidden KWin
```

`scripts/lock-desk.sh` locks a hidden KDE desktop that has a made-up password and its own PAM files, so the real password
is never checked and the real session is never locked. It won't run without them.

| Check | Result |
|---|---|
| With Start locked on, a desktop that starts open is locked before the host listens | Pass |
| A device without the right can't connect; one with it sees the lock screen | Pass |
| A wrong password reaches PAM and the PC stays locked; the right one opens it | Pass |
| The PC locks again when the device leaves, and when a host killed with the PC open starts again | Pass |
| After two wrong ones, the right one isn't tried, the viewer is told, and the PC stays locked | Pass |
| Without the right, a stream pauses when the PC locks | Pass |
| The host's log has no password | Pass |
| The page's setting changes Plasma's | Pass |
| Passwords on the us, de, fr and us+de layouts turn into the right keys | Pass (unit test) |
| The host page's settings, warning and steps, with made-up data | Pass |
| Mac (`build.sh --checks`), Android with its lint | Built |
| iPad unit tests, with the lock message coming and going | Pass, but the older rich clipboard test fails, as before |
| A real lock screen, a real restart with automatic sign-in, and real devices | Not run |

## Private sound (DESK-9, 2026-12-22)

```bash
cargo build --release -p streetlight-host --example surround_probe
scripts/surround-sink.sh              # sealed PipeWire and WirePlumber, as for surround sound
```

| Check | Result |
|---|---|
| A private stereo stream: a tone reaches the stream at 0.500, and the PC's sink stays at 0.000 for 113,664 frames; the default comes back after | Pass |
| The host killed during a private stream: the next start gives the default back | Pass |
| A stream that isn't private: the PC's sink still plays, and a stereo one makes no sink | Pass |
| Listening at a real PC | Not run |

## Keeping the PC awake (DESK-10, 2026-12-22)

```bash
cargo test -p streetlight-host --lib plasma_lists_the_hold -- --ignored   # in a Plasma session
```

| Check | Result |
|---|---|
| Plasma lists both holds, on sleep and on the screen, with Streetlight's reason while they last, and neither after | Pass, on the host PC's own session |
| A PC left alone past its sleep and lock times during a stream | Not run |

## Typing any text (DESK-11, 2026-12-22)

```bash
cargo test -p streetlight-client-core typing
cargo test -p streetlight-host-core --features desktop --test desktop_service text
cargo build --release -p streetlight-host -p streetlight-client-core --bin streetlight-host --example text_probe
scripts/text-desk.sh                 # half a minute, all in a hidden KWin
```

| Check | Result |
|---|---|
| Accents, Japanese, Cyrillic and emoji typed into a Qt and a GTK dialog, in order | Pass |
| A keyboard's corrections, and a Korean syllable composed in steps, replace what was typed | Pass |
| An X11 program gets what the PC's keyboard layout has | Pass |
| Service: text arrives in order with keys, and only at a host that takes it | Pass |
| The iPad app and its tests for the simulator, Android with its tests and lint | Built |
| A phone's or tablet's own keyboard, with autocorrect and dictation, typing into a host | Not run |

## Pen and stylus (DESK-12, 2026-12-22)

```bash
cargo test -p streetlight-host --lib input
cargo test -p streetlight-host --lib kwin_takes_it_for_a_drawing_tablet -- --ignored   # in a Plasma session
cargo test -p streetlight-host-core --features desktop --test desktop_service pen
```

| Check | Result |
|---|---|
| KWin lists the host's device as a drawing tablet | Pass, on the host PC's own session. The test draws nothing, as strokes would land on the real desktop |
| Service: the pen reaches a host that takes one, and lifts when control pauses | Pass |
| The pencil's angles become tilt (iPad unit test) | Pass |
| The iPad app for the simulator, Android with its tests and lint | Built |
| A real pencil or S Pen drawing in a drawing program | Not run |

## A phone as trackpad and keyboard (DESK-14, 2026-12-22)

```bash
cargo test -p streetlight-host-core --features desktop --test desktop_service input_only
scripts/text-desk.sh                 # its last check types with no picture
```

| Check | Result |
|---|---|
| A viewer with no stream types into a dialog on a hidden KWin | Pass |
| Service: input arrives without any capture, and a device without control is refused | Pass |
| iPad unit tests: tap, two-finger tap, slide, scroll and held drag; a host without the feature says so; the reason when the PC ends it | Pass, on the simulator |
| Android with its tests and lint | Built |
| Pointer movement and clicks from a real phone | Not run: they would move the host PC's real pointer |

`ViewerAddressTests.testRichClipboardPutsEachFormAndReadsThePasteButtonsItems` fails on the iPad simulator here, and
fails the same way without DESK-8 to DESK-14: the pasteboard gives back no HTML as a string (DESK-3's test).

## Recording the stream (DESK-15, 2026-12-21)

```bash
cargo test -p streetlight-client-core record
cargo test -p streetlight-proto a_recording_notice
cargo test -p streetlight-host-core --features desktop --test desktop_service a_viewer_that_records
cargo build --release -p streetlight-host -p streetlight-client --features streetlight-client/webview
scripts/record-desk.sh               # a scratch host; mpv scrolls a test picture on its monitor
```

| Check | Result |
|---|---|
| Writer: H.264 and HEVC parameter sets, 4:4:4 read from the SPS, AV1's config; 5.1 and 7.1 sound mapped in Vorbis order; times through the host clock's wrap | Pass |
| Writer: a Matroska file with clusters at keyframes and cues; a new size starts "name (2).mkv" | Pass |
| Service: a viewer that records is listed on the host, which is told once; it's cleared when it stops or leaves | Pass |
| Live, HEVC 1280 × 720 for 10 s: ffprobe reads 10.0 s with Opus stereo, ffmpeg decodes every frame, the viewer counted the same time | Pass |
| Live, Sharp text: H.264 4:4:4 (yuv444p) for 9.9 s, every frame decodes | Pass |
| Live, a resize to 1024 × 768 midway: two files, one of each size, every frame of both decodes | Pass |
| Live, the windowed viewer with `--record` in a hidden KWin: it records from the start, 10.6 s, every frame decodes | Pass |
| Live: the host logs each start and stop, its status lists the viewer, and asks for a notification for each (seen on a private bus, as D-Bus refuses the test's namespace) | Pass |
| A resize recorded each frame twice (ffmpeg: "Duplicate POC"), and two frames in one millisecond broke the time order; both found by the script and fixed | Pass |
| Android: built, its tests built, lint with no new findings | Built |
| Mac (`build.sh --checks`): built; the core's status, the red mark's time, the file's name, what it says it saved, and a room from a host without the notice | Pass |
| iPad: the app and its tests built for the simulator; the built app has the two settings that show its folder in Files | Built |
| The notification on the real desktop, and the Mac, iPad and Android viewers with a host | Not run |

## A monitor for each of the viewer's screens (DESK-7, 2026-12-21)

```bash
cargo test -p streetlight-proto each_monitor_has_its_tile
cargo test -p streetlight-client monitor
cargo build --release -p streetlight-host -p streetlight-client --features streetlight-client/webview
scripts/monitors-desk.sh             # a scratch host; mpv paints each of its new monitors
```

| Check | Result |
|---|---|
| Tiles: side by side, a 4K screen at 2× beside a 1080p one, stacked above with a negative top | Pass |
| Linux viewer: a tile fills its window, and a monitor keeps its place and native pixels at 1.25× | Pass |
| Live, the CLI viewer asking for two 1280 × 720 monitors side by side: one 2560 × 720 stream; each tile the colour mpv painted on its monitor (red #cf2525, blue #2441de) | Pass |
| Live, 1280 × 720 beside 1024 × 768 placed 120 lower: a 2304 × 888 stream; each tile its own colour | Pass |
| Live, the windowed viewer with `--monitors` in a hidden KWin of two outputs: the host makes two monitors, a window opens on each output, frames shown at 30 a second | Pass |
| Mac (`build.sh --checks`): two screens' layout, the core's tiles and size, H.264 refused at 6864 across, the laptop's tile filling its window and the pointer mapped to the frame | Pass |
| iPad: built with the new display target | Built |
| Mac with a host and two screens | Not run: the MacBook has one screen |

## More than one viewer (DESK-6, 2026-12-21)

```bash
cargo test -p streetlight-proto viewer_room
cargo test -p streetlight-host-core --all-features media
cargo test -p streetlight-host-core --all-features --test desktop_service a_second_viewer
cargo build --release -p streetlight-host -p streetlight-client
scripts/multi-viewer.sh              # two headless viewers, a scratch host in a private network namespace
```

| Check | Result |
|---|---|
| The room's messages are appended to the protocol and round-trip | Pass |
| The media server sends one stream to two viewers under their own keys; a viewer that leaves gets nothing more | Pass |
| Service: a second viewer finds the host busy and asks; an older viewer is refused; a refusal, then an allow; one epoch, two keys, frames to both; only the viewer in control types | Pass |
| Service: a resize carries the watcher to 800 × 600; control asked for and agreed, then given back; the viewer in control leaves and the watcher gets the stream | Pass |
| Live, two Linux viewers at 1280 × 720 30 Hz, each decoding: Lap watches (717 frames, 0 errors, 30.1 fps), asks for control at 6 s and gets it, and keeps decoding after Desk leaves | Pass |
| Live: Desk leaves while in control; Lap gets control and the stream goes on (645 frames, 0 errors) | Pass |
| Mac (`build.sh --checks`): a room decodes, and an ask shows once | Pass |
| iPad: `testABusyDesktopIsWatchedAndControlIsAskedFor` | Built, not run: the MacBook's simulator support is out of date |
| Android: `ViewerRoomTest`; app, test app and lint (no new findings) | Built, not run: a test run uninstalls the app on the attached emulator |

The browser viewer and the windowed Linux viewer have the same panel, checked by `node scripts/check-bridge.mjs`.

## Sharp text (DESK-5, 2026-12-21)

```bash
cargo test -p streetlight-host-core --all-features --test desktop_service rust_platform_pairs_streams
cargo test -p streetlight-host --release rgb_converts_to_444
cargo test -p streetlight-client --features webview sharp_text
cargo build --release -p streetlight-host -p streetlight-client
scripts/sharp-text.sh                # a scratch host; mpv scrolls on the stream's own monitor
```

The encoder was measured first with `ffmpeg` on a Ryzen 9 7950X: testsrc2 scrolling, 600 frames, x264 `ultrafast`,
`zerolatency`, High 4:4:4, 40 Mbit/s. On 4 threads, 1440p ran at about 84 frames a second and 4K at about 46; on 8,
113 and 54. Those figures overlap capture, conversion and encoding, which the host does one after another: there, x264
alone takes about 12 ms of CPU for a 1080p frame and the RGB conversion about 5, before it was split into bands.

| Check | Result |
|---|---|
| The cap: 1440p keeps 60 and gets 67 when 144 is asked for, 4K60 becomes 30, 1080p keeps 60; a stream asked for at 240 stays within the cap | Pass |
| RGB to 4:4:4 in eight bands of rows matches one conversion of the whole, byte for byte; a capture of another size still scales | Pass |
| Linux viewer: FFmpeg decodes a 48 × 32 4:4:4 picture; GTK's conversion of its planes matches FFmpeg's RGB (98 % of values within 1, saturated edges within 12) | Pass |
| Live, the CLI viewer decoding: 1080p60 and 1440p60 kept, 4K60 becomes 30; every frame decoded, none in error | Pass |
| Live frame rates, on a machine at load average 95 from other work: 48 a second at 1080p, 34 at 1440p, 15 at 4K; the host used 1.1 to 1.5 cores; the viewer decoded a 1080p frame in 5.7 ms | Measured |
| The same machine and scroll with hardware H.264: 60 at every size, 0.1 core | Measured |
| Live, the windowed viewer in a nested KWin: 309 frames of Sharp text shown at 1280 × 720, converted by GTK | Pass |
| Mac (`build.sh --checks`): VideoToolbox decodes the 64 × 64 test picture; the stream's layer takes it as H.264 | Pass |
| iPad: `testSharpTextRequiresLocalDecodeAndTheHostsFullChroma`, `testFailedSharpTextStartupFallsBackToH264OnSamePeer` | Built, not run: the MacBook's simulator support is out of date |
| Android: Sharp text first then H.264 in `CodecPlaybackTest` | Built, not run: a test run uninstalls the app on the attached emulator |

VideoToolbox decodes nothing smaller than 64 × 64: a 16 × 16 test picture failed on the M1 Max, which decodes 4:4:4.

## Files everywhere, dropped and resumed (DESK-4, 2026-12-21)

```bash
cargo test -p streetlight-proto resumed
cargo test -p streetlight-host-core --all-features --test desktop_service transfer
cargo build --release -p streetlight-host -p streetlight-client
scripts/viewer-files.sh              # the real Linux viewer in a hidden KWin, against a scratch host
```

| Check | Result |
|---|---|
| Upload cut a third of the way in: the job says it was interrupted, the host keeps the room for the same viewer, the next stream goes on from at least a third, and the file arrives whole | Pass |
| Download cut two thirds of the way in: nothing appears half-way, and it goes on into the same download after the reconnect | Pass |
| A dropout with nothing moving keeps nothing; a finished job doesn't run again | Pass |
| A resize in the middle of a download restarts the stream under a new epoch; the download follows it | Pass |
| Linux viewer, live: a folder sent from the panel and approved with `streetlight-host files`, the same tree on the host; a 96 MiB offer received through a relay that cuts the connection at a third; paused, reconnected by itself, finished with 67 MiB moved after the cut | Pass |
| Mac (`build.sh --checks`): the host's offer for the panel, failures in words | Pass |
| Mac, iPad and Android against a host, drops on each | Not run: built only. The iPad simulator is out of date on the MacBook, and Android's tests uninstall the app on the attached emulator |
| Android: `FileTransferTest` (the offer, failures in words, a job made and ended through the bridge) | Built, not run |

The live script uses two bridge calls that exist only with `SL_UI_EVAL`, as a script can't use the file dialogs or
drop a file.

## Formatted text and pictures on the clipboard (DESK-3, 2026-12-21)

```bash
cargo test -p streetlight-proto clipboard
cargo test -p streetlight-host --lib clipboard
scripts/clipboard-host.sh            # the host's clipboard on a hidden nested KWin, never the desktop's
cargo build --release -p streetlight-host -p streetlight-client
scripts/viewer-panel.sh              # the real Linux viewer in a hidden KWin, against a scratch host
```

| Check | Result |
|---|---|
| HTML from any app: UTF-8, UTF-8 with a mark, or UTF-16 as some browsers write it; a copy too large to send drops its formatting or its plain text, or is refused with why | Pass |
| The host's copy of formatted text offers HTML to editors and plain text, under every name, to terminals and older apps; a text-only viewer gets the text | Pass |
| A picture lands as the same PNG; a browser's copied image (HTML for it and the picture) reads as the picture; another app's copy replaces the host's; a refused copy leaves the clipboard alone | Pass |
| The host advertises it only where KWin has `ext-data-control`, from both the desktop service and `serve` | Pass |
| Linux viewer: text, formatted text and a 40×30 picture sent to the desktop clipboard and arriving as sent (HTML, the same PNG); text, formatted text and a picture copied back, each reported by kind. The desktop clipboard saved and restored | Pass |
| Mac (`build.sh --checks`, a pasteboard of its own): formatted text as HTML, RTF and plain text; RTF-only copies, as TextEdit makes, sent as HTML; pictures as PNG and TIFF; a copied file's icon left out for its name | Pass |
| iPad: `testRichClipboardPutsEachFormAndReadsThePasteButtonsItems` | Built, not run: the MacBook's simulator support is out of date |
| Android: `RichClipTest` (the bridge's framing, the tablet's copies, the host's picture served and replaced) | Built, not run: the attached emulator isn't ours, and a test run uninstalls the app |
| The host's copy reaching the Linux viewer's own clipboard | Not scripted: KWin refuses a clipboard change that no real input caused |

`scripts/viewer-panel.sh` gained two fixes on the way. It read only the first page of chat, 16 messages, so it lost
the viewer's later answers, and its helper that posts an answer retried only one form of the chat's rate limit.

## Resize the desktop with the window (DESK-2, 2026-12-21)

```bash
cargo test -p streetlight-host-core --all-features --test desktop_service a_stream_on_its_own_monitor
cargo test -p streetlight-host --lib -- kept_monitors custom_modes
cargo test -p streetlight-client follow
cargo build --release -p streetlight-host -p streetlight-client
scripts/resize-desk.sh                                             # live, on KWin monitors no screen shows
```

The live script runs a scratch host in private namespaces beside the installed one. A CLI viewer asks for new sizes
with `--resize WxH@S`. mpv shows magenta full screen on the stream's monitor, stretched to fill it, and is closed before
that monitor goes.

| Check | Result |
|---|---|
| A host without resizing says so; a mirrored stream can't be resized; a stream on its own monitor resizes under new keys, sizes even, the same sink configured again and given frames | Pass |
| A size the platform refuses keeps the old one; one beyond the host's limit is an error; the same size again changes nothing | Pass |
| Kept monitors are resized for the same viewer at another size, not another viewer, scale or refresh rate | Pass |
| KWin's custom mode listing parsed to sizes | Pass |
| The Linux viewer asks for its window in even pixels, once, never below 64 | Pass |
| Live: 1280x720, then 1920x1080, 720x1280 and back to 1280x720 on the same monitor; one custom mode at most, none at its own size. Two runs | Pass |
| Live: the picture came at each size, and the window filled the monitor at each | Pass |
| Live: back from a dropout at 720x1280, the kept monitor turned | Pass |
| Live: no custom modes left in KWin's saved settings | Pass |
| `scripts/reconnect-desk.sh` still passes; its last case is now another refresh rate | Pass |
| Mac checks: the window's size in even pixels | Pass |
| iPad and Android: build with the new option; size tests compile | Pass, not run: the Mac's simulator is out of date, and the attached emulator wasn't ours to reinstall |
| A real window resized in the Linux or Mac viewer, a turned iPad or Android device | Not run |

## Reconnect without losing your place (DESK-1, 2026-12-21)

```bash
cargo test -p streetlight-host --lib kept_monitors                 # who gets kept monitors back
cargo test -p streetlight-host-core --all-features --test desktop_service a_dropped_connection
cargo build --release -p streetlight-host -p streetlight-client
scripts/reconnect-desk.sh                                          # live, on KWin monitors no screen shows
```

The service test cuts a viewer's QUIC packets with a relay. The live script runs a scratch host in private namespaces
beside the installed one. Its window is mpv showing magenta full screen on the stream's monitor, killed before that
monitor could go, so nothing reached a real screen. A viewer killed with `kill -9` gives the host a timeout, not a
close, as a network that goes away does.

| Check | Result |
|---|---|
| A connection cut by the relay ends as lost after QUIC's 6 s; one the viewer closes ends as stopped; the stream says whose it is | Pass |
| Kept monitors fit only the same viewer, monitors, curtain and refresh rate; codec and pointer may change | Pass |
| Live: the window on the stream's monitor; the viewer dropped; the monitor kept; back 22 s later to the same monitor, still magenta. Two runs | Pass |
| Live: a stream that ends normally takes its monitor with it | Pass |
| Live: a viewer that doesn't come back: the monitor kept for the grace time (30 s here), then gone | Pass |
| Live: back at another size: a new monitor, and the kept one gone | Pass |
| Mac, iPad and Android viewers build with the longer retries (1, 2, 4, 8, 15 and 30 s) | Pass |
| A real move from Wi-Fi to cellular | Not run: the host is reachable only on the LAN |

## Surround sound (GAME-9, 2026-12-21)

```bash
cargo test -p streetlight-client-core --lib audio                     # each speaker out where it went in
cargo test -p streetlight-host --lib surround                         # the sink's speakers, the default given back
cargo test -p streetlight-client --bin streetlight-client audio       # Linux: ALSA's order, the default sink's speakers
cargo test -p streetlight-client-android-jni audio                    # Android: the stream's layout, that stream only
scripts/surround-sink.sh                                              # sealed PipeWire and WirePlumber
clients/macos/build.sh --checks                                       # on the Mac
```

`scripts/surround-sink.sh` runs its own PipeWire and WirePlumber in a user and mount namespace, with an empty
`/dev/snd`, WirePlumber's hardware monitors off, its state in memory and no D-Bus, so the sound card and this PC's sound
were not touched. A stereo null sink stands in for the PC's HDMI output.

| Check | Result |
|---|---|
| Stereo, 5.1 and 7.1 decoded by client-core: a tone on each speaker comes out on that speaker only; a lost packet is 5 ms | Pass |
| 7.1 with nothing chosen in the PC's sound settings: the host's sink becomes the default; a game's tone on SR reaches only SR of the stream (0.5, the rest 0.0); the PC's stereo sink still plays it (0.354); afterwards the PC's sink is the default again, nothing is left chosen and the sink is gone | Pass |
| 5.1 with the PC's sink chosen in its sound settings: the same, on RR, and the choice given back | Pass |
| A stereo stream: no sink made, the default unchanged | Pass |
| cpal's channels through PipeWire's ALSA plugin, on a 7.1 sink: FL FR RL RR FC LFE SL SR, the order the Linux viewer writes | Pass |
| Mac: what to ask for, WAVE 5.1 and 7.1 layouts, one buffer per speaker, the core's decoder (`--checks`); iPad: builds, with a test for the same | Pass |
| Android: the bridge decodes 7.1 for the stream that agreed to it and stereo for the next; app, test APK and lint build | Pass |
| Real 5.1 or 7.1 speakers on any viewer | Not run: none here |

## On-screen controls (GAME-6, 2026-12-22)

```bash
cargo test -p streetlight-client-core --lib -- touch games
cargo test -p streetlight-client-android-jni
cd clients/android && ./gradlew :app:assembleDebug :app:assembleDebugAndroidTest :app:lintDebug
cd clients/ios && xcodebuild ... -only-testing:StreetlightTests test    # as under the iPad viewer
```

| Check | Result |
|---|---|
| Fingers on sticks, buttons, arrows and triggers become a controller's state; the gyro turns the right stick by the screen's rotation, always or while the left trigger is held | Pass |
| A layout is checked, kept by host and game, and put back to the usual one | Pass |
| iPad: a layout moved past the middle is measured from the nearer edges; touches beside the controls reach the picture | Pass |
| Android app, test app (`TouchControlsTest`) and lint | Built; the tests need a device |
| A game played with it on a real iPhone, iPad or Android device, and aiming with the gyro | Not run |

## Controllers on the Mac and Android viewers (GAME-5, 2026-12-21)

No real controller was attached to the Mac or to an Android device, so these are the checks that run without one.

```bash
cargo test -p streetlight-client-android-jni                 # the JSON the Android viewer sends, and the input gate
clients/macos/build.sh --checks                              # on a Mac
cd clients/android && ./gradlew :app:assembleDebug :app:assembleDebugAndroidTest :app:lintDebug
```

| Check | Result |
|---|---|
| Mac: Game Controller buttons, sticks and triggers in the core's layout; motion in SDL's axes; touchpad fingers; player lights | Pass |
| Mac and iPad apps build with the new C calls | Pass |
| Android: every controller message parses as the core's event; motion, touchpad and battery need a controller the host has; losing control disconnects each controller once | Pass |
| Android app, test app and lint | Pass |
| Android: a DualSense's touchpad read through pointer capture (`ControllerTouchpadTest` needs a device) | Built only |
| An Xbox pad and a DualSense on the Mac: buttons, rumble, and Steam Input's gyro | Not run |
| An Xbox pad and a DualSense on Android: buttons, rumble, and Steam Input's gyro | Not run |

## DualSense controllers (GAME-4, 2026-12-21)

The live check, run on 2026-12-22, needs `/dev/uhid`, which the updated `packaging/60-streetlight-uinput.rules` grants.

```bash
cargo test -p streetlight-proto dualsense                     # reports, calibration, output reports
cargo test -p streetlight-host-core --all-features --test desktop_service dualsense
cargo test -p streetlight-client --bins dualsense
cargo test -p streetlight-host --lib -- dualsense --include-ignored   # needs /dev/uhid
scripts/dualsense.sh                                          # needs /dev/uhid and SDL 3
```

| Check | Result |
|---|---|
| Input reports, USB and Bluetooth, round trip: buttons, hat, sticks, triggers, gyro, accelerometer, sensor time, touch, charge | Pass |
| Motion through the presented calibration, and SDL's own sanity check of it | Pass, within 0.002 |
| Output reports as the kernel, SDL and the viewer write them: motors, light bar, player lights | Pass |
| Service: pad events need the controller grant; light bars reach the viewer once, renewals don't repeat, stale streams can't set them | Pass |
| Viewer: every report becomes motion, the rest only on change | Pass |
| The host's controller read back through hidraw, and Steam-style writes coming back (ignored test) | Not run |
| `scripts/dualsense.sh`: a stand-in DualSense through the Linux viewer and host, read by SDL 3: gyro, accelerometer, buttons, stick, charge; its light bar and rumble come back | Pass |
| Steam Input with a real DualSense | Not run |

## High refresh rates (GAME-3, 2026-12-20)

`scripts/high-refresh.sh` streams `vkcube` at 1440p to the command-line viewer, in a headless
gamescope and on a KWin virtual monitor, from a scratch host in private namespaces. Nothing showed
on the desktop. The PC was busy throughout: other encodes kept the load average at 45–65 on
32 threads.

- **Before:** a KWin monitor gave 60 fps when 120 was asked for, and the viewer was told 120.
  KWin makes new monitors 60 Hz, and the capture's rate is fixed when it opens. gamescope already
  ran at the asked rate.
- **After, 15 s at each rate**, both paths, all with 0 frames lost and the viewer told the rate:

  | Rate | gamescope | KWin monitor |
  |---|---|---|
  | 120 | 119.7–120.1 fps | 119.8–119.9 fps |
  | 144 | 143.7–144.1 fps | 143.8 fps |
  | 165 | 164.8 fps (147 in one run, while the CPU was busiest) | 164.8 fps |
  | 240 (once) | 215 fps | 236 fps |

  Decoding took 2.0–2.7 ms a frame on the viewer's GPU.
- **30 minutes at 1440p120 on a KWin monitor:**
  - 119.7 fps on average, and every five minutes averaged 119.5–119.8
  - 0 frames lost
  - 1,767 of 1,795 seconds at 118 fps or more
  - the longest gap was 141 ms, in four short dips; the worst 10 s averaged 112.8, so the script's
    97% bar failed
- **30 minutes at 1440p120 in gamescope:** 120 fps for five minutes, then 113–116, 115.4 on
  average, with 0 frames lost. A 10-minute rerun logged the host's encode time per frame. It stayed
  at 4.0 ms (p50) and about 7 ms (p99) while the rate fell to 114. So the frames never reached the
  host: vkcube in gamescope rendered fewer under the load. To rerun on a quiet PC:
  `SOAK=1800 APP=gs scripts/high-refresh.sh`.
- **A refused rate:** a service test checks that a capture slower than asked lowers the rate the
  viewer is told, and the live quality limit with it.
- **KWin's saved settings:** KWin keeps one saved entry for all virtual monitors, custom modes
  included. A mode left in it gave every later new monitor its size, so a 1280×720 stream failed.
  The host removes its mode when the stream ends. The script kills a host mid-stream, and the next
  stream removes the leftover and gets its own size. Afterwards KWin's saved settings for virtual
  monitors hold no custom modes.

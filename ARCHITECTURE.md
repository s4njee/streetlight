# Architecture

This document explains why Streetlight gives each viewer its own monitor, why video travels over plain UDP with
error correction, and why it uses KWin, VA-API, HEVC and QUIC and not their alternatives. It also says what each
choice costs. The [README](README.md) covers what Streetlight does and how to use it, and
[docs/PROTOCOL.md](docs/PROTOCOL.md) has the packet format and the session messages.

[The layers](#the-layers) ·
[One rule](#one-rule) ·
[A monitor per viewer](#a-monitor-per-viewer) ·
[Encoding](#encoding) ·
[UDP for video](#udp-for-video) ·
[QUIC for everything else](#quic-for-everything-else) ·
[Input](#input) ·
[Decoding and display](#decoding-and-display) ·
[Security](#security) ·
[The libraries](#the-libraries) ·
[What Streetlight adds](#what-streetlight-adds)

## The layers

```mermaid
flowchart TB
  subgraph H["Host"]
    direction TB
    A["KWin virtual monitor, or gamescope"] -->|"PipeWire, DMA-BUF"| B["VA-API: colour conversion"]
    B --> C["VCN: HEVC, AV1 or H.264"]
    C --> D["Reed-Solomon, AES-GCM"]
    I["uinput or libei: keys, mouse, touch, controllers"]
  end
  subgraph V["Viewer"]
    direction TB
    E["client-core: decrypt, rebuild, put in order"] --> F["Hardware decoder"]
    F --> G["Screen"]
    J["Keyboard, mouse, touch, controllers"]
  end
  D ==>|"UDP: video and audio"| E
  J -->|"QUIC: input"| I
  I -.->|"QUIC: rumble, cursor"| J
```

The two network paths are the main design decision. Video and audio use UDP, where a late packet is worthless.
Everything that must arrive uses QUIC.

Both hosts share one session engine, `desktop::Service` in `host-core`. It runs pairing, permissions, the control
protocol, adaptive bitrate, audio encoding and the encrypted media. Each platform brings its own capture, encoder and
input through the `DesktopPlatform` trait. On KDE that is [`Kde`](crates/host/src/desktop/kde.rs), described here; on
the Mac it is the Swift app, through a C bridge. `serve --portal`, for other desktops, still runs older session code
in [server.rs](crates/host/src/server.rs) until it moves too.

## One rule

**No frame waits behind another frame.** Throughput is easy to add with queues, and each queue adds delay to every
frame that follows. At 60 fps, one queued frame is 16.7 ms.

Three habits follow from it:

- **Frames stay in GPU memory.** The compositor's buffer is imported into the encoder and not copied. On the
  viewer, the decoder's buffer goes to the screen the same way.
- **Queues are short and drop.** If the network cannot keep up, the host drops a frame. It does not save it for later.
- **Loss is repaired, not resent.** A resend costs a round trip. Spare packets cost bandwidth, which a home network
  usually has.

## A monitor per viewer

Most streaming hosts send a picture of a monitor that already exists. If the viewer's screen has another shape or
size, the picture is scaled or gets black bars.

Streetlight asks KWin for a **new monitor** with the viewer's own resolution and scale. A 4K TV gets 3840×2160. An
iPad got a 2732×2048 desktop at 2× in our tests. The video is not scaled, and the physical monitors keep their
settings. When the stream ends, the monitor goes away.

The viewer has to ask for it. The Linux and Pi viewers do so by default and the Mac viewer on request. The phone and
tablet viewers in this repository still show an existing monitor. The iPad test used another app built on
`client-core`.

| Source | Strengths | Why not the default |
|---|---|---|
| **KWin's screencast protocol** | Creates a monitor of any size. Hands over GPU buffers through PipeWire. Sends the cursor separately | *Used* |
| [XDG desktop portal](https://flatpak.github.io/xdg-desktop-portal/) | Works on several desktops, and the user approves each capture | It asks at the host each time, and our adapter cannot create a monitor. Available with `serve --portal`, limited to 1080p at 30 Hz |
| KMS, reading the display hardware | Works under any compositor | Needs administrator rights (`cap_sys_admin`), and shows only monitors that exist |
| wlroots' screencopy | Simple and well supported | KWin does not offer it |
| **[gamescope](docs/GAMESCOPE.md)** | One game in its own compositor, with nothing on the PC's monitors | *Used* for apps that ask for it. It cannot show a desktop |

### What a new monitor brings with it

KWin treats the new output like a monitor you just plugged in, and so do Plasma and your games. The host has to
tidy up after all three:

- **Position.** KWin once placed the new output exactly on top of a physical one. The host reads the layout through
  `xdg-output` and moves the output to the right of the others.
- **Scale.** KScreen reset an iPad's 2× output to 1× a moment after it appeared. The host sets it again, and KScreen
  remembers it by the output's name, which is the same each time for the same device.
- **Windows.** KWin opens windows on the active screen, which is usually the PC's own. While a stream runs an app,
  a small KWin script sends new windows to the stream. It moves a game back at most twice. Without that limit, one
  game rebuilt its graphics buffers until the PC ran out of memory.
- **Refresh rate.** KWin makes every new output 60 Hz, and the capture's rate is fixed when it opens. For a faster
  stream the host adds a custom mode at the asked rate first. KWin saves custom modes in one entry that all its
  virtual outputs share, so a mode left behind would give the next output its size. The host removes its mode when
  the stream ends, and clears any leftover (after a crash) from each new output.
- **Pointer.** KWin spreads an absolute pointer over *all* monitors together. The host converts each touch from
  the viewer's screen to that larger area, and checks the layout every second in case it moved.

**What we give up.** The protocol is private to KDE and can change without notice. The full host therefore needs
Plasma 6 on Wayland.

### A monitor for each of the viewer's screens

A viewer with two screens can ask for two monitors, arranged as its screens are. The host makes each at its screen's
size and scale and places them side by side as the layout says, and the viewer opens a window full screen on each
screen. It is still one stream: the host captures the region that covers all of them, at the largest scale, and
encodes it as one picture.

Several streams would let each monitor have its own rate, but KWin's capture, the encoder and the network would all
have to run two or three times over, and the viewer would have to keep them in step. One picture keeps them in step
for free. The cost is in the edges: one frame rate and bitrate for all, a size limit (H.264 goes up to 4096 pixels
across, HEVC to 8192), and the gap beside a shorter monitor, which is encoded like the rest.

`DisplayLayout::tiles` gives each monitor's rectangle in the frame. The viewer and host compute it the same way from
the layout, so nothing extra goes over the network. The Linux viewer decodes once and shows the same texture in each
window, each clipped to its tile. The Mac feeds the same packets to a decoding layer per window. Input from a window
maps to the frame through its tile, so the host's pointer crosses from one monitor to the next as the viewer's does.

## More than one viewer

One viewer has the desktop, and up to three others can watch it. Nobody watches unannounced: a viewer that finds the
desktop busy asks, and the viewer in control allows or refuses within a minute. A watcher can ask for control in the
same way, and the viewer in control can give it away. When it leaves, the stream goes on: the first watcher whose
device may control gets it.

The host encodes once. Each viewer gets the same packets, sealed under a key of its own, so one viewer can't read
another's stream or send a probe for it. A new watcher gets a fresh keyframe. A handoff moves the input, clipboard and
files to the new viewer in control and leaves the video as it is, so nobody's picture stops. Chat is shared.

| | Viewer in control | Watcher |
|---|---|---|
| Picture, pointer, a fresh keyframe | Yes | Yes |
| Sound, chat | If its device may | If its device may |
| Keyboard, mouse, touch and controllers | Yes | No |
| Clipboard and files | If its device may | No |
| Picture size, bitrate | Sets them | Follows them |

When the viewer in control resizes its monitor, the stream starts again under new keys. Each watcher follows without
asking, and one that can't decode the new size is let go.

## Encoding

### Why HEVC

The Raspberry Pi 5 has one hardware video decoder, and it decodes HEVC. That decided the default. Every other
viewer we support can decode it too.

| Codec | Strengths | Where it is used |
|---|---|---|
| **HEVC** | Hardware decoding on every viewer we tested, including the Pi 5 | The default on Linux and the Pi |
| **AV1** | Better compression | Chosen by **Automatic** when both ends have hardware for it. Not on the Pi |
| **H.264** | Works nearly everywhere | The default in the phone, tablet and Mac viewers, and the fallback when HEVC fails |
| **H.264 4:4:4** | Full colour detail: coloured text stays sharp | **Sharp text**, chosen in the viewer, from a KDE host with libx264 |

### Sharp text

Other video keeps colour at half the resolution in each direction, which blurs coloured text and thin coloured lines.
Sharp text keeps all of it. GPUs don't encode that, so the KDE host captures RGB through shared memory and encodes it
with libx264 (`ultrafast`, `zerolatency`, sliced threads, so no frame waits for another). RGB becomes YUV in bands of
rows on up to eight threads, and x264 uses as many. A 1080p frame costs x264 about 12 ms of CPU. On a Ryzen 9 7950X,
with a whole page scrolling, the stages alone run 1440p at about 85 frames a second and 4K at about 45, so the host
gives each stream at most 3840 × 2160 × 30 pixels a second: 1080p at 120, 1440p at 60, 4K at 30.

A viewer asks for it only where it decodes it, and falls back to H.264 when the host lacks it:

| Viewer | Decoding |
|---|---|
| Linux | FFmpeg on the CPU (5.7 ms a 1080p frame). GTK 4.20 or newer takes the three planes and converts them on the GPU; older GTK gets RGB. Not on the Pi |
| Mac, iPhone, iPad | VideoToolbox, where it decodes a 64 × 64 test picture at start. An M1 Max does, in hardware |
| Android | MediaCodec, where a hardware AVC decoder lists the High 4:4:4 profile |

### Settings for delay, not for size

A video encoder saves space by looking ahead and waiting. Streetlight turns this off:

| Setting | Why |
|---|---|
| No B-frames | A B-frame needs a later frame, so the encoder would have to wait for it |
| `async_depth = 1` | One frame in the encoder at a time |
| No regular keyframes | A keyframe is several times larger than other frames. The host sends one at the start and when a viewer asks |

Capture, colour conversion and HEVC encoding together take **about 3.4 ms** per frame at 1080p60 on a Radeon
RX 9070 XT. At 4K60, through gamescope, the average was 11.2 ms.

### When the network slows down

The viewer reports loss and delay. The host treats them differently, because they mean different things:

| Signal | Reaction | Lowest |
|---|---|---|
| **Loss** for two seconds | Cut 15% | A fifth of the requested bitrate |
| **Growing delay** for three seconds | Cut 10% | Half of the requested bitrate |
| Neither, for three seconds | Raise 10% | Up to the requested bitrate |

Delay gets the gentler reaction because Wi-Fi delay wanders between 5 and 15 ms without any congestion. An earlier
version cut an iPad's stream from 30 to 8 Mbit/s without a single lost frame. A change reopens only the encoder.
Capture and the monitor stay as they are.

**What we give up.** Without B-frames and look-ahead, the same quality needs more bitrate. VA-API is tested only on
AMD. NVIDIA and Intel cards [are not supported yet](backlog.md).

## UDP for video

### Why not TCP, or QUIC streams

Both deliver everything in order. When a packet is lost, what follows it in the stream waits for the resend. For a
file that is right. For video it stops the picture to repair a frame that nobody needs any more.

QUIC can also send [unreliable datagrams](https://www.rfc-editor.org/rfc/rfc9221.html), and Streetlight uses them for
small messages. But they share QUIC's congestion control, which may hold a datagram back or drop it before it is
sent. Streetlight would rather lower the encoder's bitrate than have the transport delay frames.

| Transport | Strengths | Why not here |
|---|---|---|
| **UDP with our own error correction** | Nothing waits. One frame is one unit, to send, to repair and to drop | *Used* |
| [WebRTC](https://webrtc.org) | Runs in every browser and crosses NAT. Repairs loss too | A large stack built for calls. It chooses the buffering and the bitrate, which are the parts we need to control |
| [SRT](https://github.com/Haivision/srt) | Made for live video over bad links | Built around resending, with a 120 ms latency window by default |
| [Moonlight's protocol](https://github.com/moonlight-stream/moonlight-common-c) | Proven, with clients for nearly everything. Also uses Reed-Solomon | It follows NVIDIA GameStream. Clipboard, files, per-device permissions and monitors made for the viewer would have to be bolted on |
| QUIC datagrams | Already there, already encrypted | Congestion control, as above |

### Error correction

Each frame is cut into equal packets, and 20% more are added with Reed-Solomon. The viewer can rebuild the frame
from **any** packets, as long as it has as many as the original. It does not matter which ones were lost.

This is the loss test from [docs/TESTING.md](docs/TESTING.md), with 15 seconds of 1080p60 at 30 Mbit/s:

| Packets lost | Frames received | Rebuilt | Lost for good | Longest gap |
|---|---:|---:|---:|---:|
| None | 894 | 0 | 0 | 83 ms |
| 2%, at random | 896 | 529 | **0** | 68 ms |
| 10%, at random | 870 | 862 | 23 | 67 ms |
| Bursts of 20 packets | 526 | 47 | 363 | 350 ms |

Random loss is what it repairs well. **Bursts are its weak point**: they often take more packets of one frame than
were added. The viewer then keeps the last good picture and asks for a keyframe.

### What it costs

We measured the work for one frame on one core of a Ryzen 9 7950X, while the machine was busy with other work. The
figures are medians of 600 frames, and the range covers three runs. The last column loses as many packets as can
still be repaired.

| Frame | Send, no correction | Send, 20% | Receive | Receive and rebuild |
|---|---:|---:|---:|---:|
| 62 KB (30 Mbit/s at 60 fps) | 0.01 ms | 0.02–0.03 ms | 0.01–0.02 ms | 0.15–0.25 ms |
| 167 KB (80 Mbit/s at 60 fps) | 0.03–0.04 ms | 0.08 ms | 0.04 ms | 0.34–0.37 ms |
| 1 MB keyframe | 0.22–0.24 ms | 0.66–0.67 ms | 0.44–0.50 ms | 1.7–1.9 ms |

These include encryption, and leave out the network calls. The processor time is small. The real cost is **20% more
bandwidth** all the time, also on a cable that never loses anything.

### Sending a frame

A large frame is hundreds of packets. The host gives the kernel up to 64 of them in one call (GSO), and the kernel
splits them.

A burst like that can overflow a Wi-Fi access point. The viewer can ask for **pacing**, which spreads a frame's
packets over time. It is off by default, because it adds delay that a cable does not need.

**What we give up.** We have to do everything that a transport normally does: order, loss, speed and encryption.
Streetlight has no way through NAT either. It is made for a local network or a VPN.

## QUIC for everything else

Pairing, starting a stream, input, clipboard, chat and files must all arrive. They use [QUIC](https://www.rfc-editor.org/rfc/rfc9000.html)
through [Quinn](https://github.com/quinn-rs/quinn). It gives us three things:

- **Streams that do not wait for each other.** A large file does not hold up a key press that follows it.
- **Datagrams** for messages where only the newest counts: statistics, cursor positions and controller rumble.
- **TLS 1.3 on both sides**, so that each end proves who it is.

A datagram can be lost, so nothing may depend on one. Rumble is a good example. A command lasts at most one second,
and the host repeats it every 400 ms while a game keeps the motors on. If the command to stop is lost, the
controller still stops by itself.

**The clipboard** moves only when you press a button in the viewer, never by itself. A copy goes in the
richest form the other side can paste: formatted text as HTML with its plain text, a picture as a PNG of up to
4 MiB, or plain text. On the PC the host offers every form at once, as an app does, through KWin's
[`ext-data-control`](https://wayland.app/protocols/ext-data-control-v1), so an editor pastes the formatting and a
terminal pastes the text. `wl-copy` can offer only one form per copy. Formatted text too large to send goes as its
plain text.

Peers agree on `streetlight/4`, and fall back to `streetlight/3` with older versions. New features are numbered
extensions. A viewer that does not know one ignores it.

## Input

Keys, mouse, touch and controllers become virtual Linux devices through `uinput`. KWin, Steam and games cannot tell
them from real ones, and no desktop has to cooperate.

| Method | Strengths | Why not the default |
|---|---|---|
| **`uinput`** | Works with everything, including games that read controllers directly | *Used* |
| [libei](https://gitlab.freedesktop.org/libinput/libei) | The compositor knows that the input is remote, and can limit it | *Used* for gamescope, which ignores `uinput` keyboards and mice when it runs without a screen. No controllers |
| RemoteDesktop portal | The user approves it | *Used* with `serve --portal`. Our adapter offers keyboard and pointer only |

Games also talk back. When a game wants rumble, the kernel stops the game until the virtual controller answers. If
nobody answers, the game hangs for **30 seconds**. The host therefore checks each controller every 4 ms for as long
as the stream lasts.

A DualSense is different. Steam Input and SDL read it through `hidraw`, not as an input device, and the kernel's
`hid-playstation` driver splits it into three devices that `uinput` can't tie together. So the host makes it through
`uhid`, as a USB DualSense with its own report descriptor. The kernel's driver runs it as it would a real one, and a
thread per controller answers the feature reports the driver and Steam ask for (calibration, address, firmware) and
reads the light bar and motors games write. The Linux viewer reads a real DualSense through `hidraw` too, so the gyro
leaves it at the controller's own rate and with its own timestamps. The Mac viewer reads it through Game Controller and
Android through the controller's own sensors (Android 12 and later), both turned into SDL's axes. The host tells KWin to ignore the controller's
touchpad, which would otherwise move the desktop pointer.

**The pointer.** The Linux and Mac viewers draw the host's pointer themselves, from KWin's cursor metadata, so it moves
without the video's delay; the others get it in the picture. That metadata also shows when a game takes the mouse: games hide the pointer, which KWin sends as an
empty image (a transparent one for X11 games). The host reports a pointer hidden this way at its position, and one that
is off the stream or hidden by KWin at -1, -1. After 100 ms of the first, the viewer locks its own pointer (Wayland's pointer constraints on Linux,
`CGAssociateMouseAndMouseCursorPosition` on the Mac) and sends
relative motion, which a game's locked pointer takes; when the pointer reappears it lets go there. gamescope sends no
pointer at all, so for its games the host sends one where the viewer last put the mouse, hidden 3 s after the mouse
rests or as soon as relative motion takes it somewhere only the game knows.

**Resizing.** A stream on one monitor of its own can change size without a new stream (`RESIZE_DISPLAY`). The
viewer sends `ResizeDisplay` once its window or screen has held a new size for 0.4 s. The KDE host gives the monitor a
custom mode of that size, removes any other custom mode so none pile up in KWin's saved settings, and restarts capture
on the same monitor, so KWin keeps its windows where they are. A size the monitor was made at needs no custom mode. The
stream goes on under new keys, like a play-video resize. Client-core takes the sink back from the media thread and calls
its `configure` again, so viewers restart their decoder at the new size and keep everything else. A viewer back from a
dropout at another size, such as a turned tablet, gets its kept monitor resized the same way.

**Dropouts.** QUIC sends a keep-alive every 500 ms, and the viewer a media probe, so a viewer whose address changes,
as a phone's does between networks, keeps its stream: QUIC moves the connection and the host sends media wherever the
newest sealed probe came from. After 6 s with no packets, though, the connection is gone. The host tells a dropout
(timed out or reset) from a viewer that closed, and for a dropout the KDE host keeps the stream's own monitors, and its
curtain, for `reconnect_grace_secs` (90 by default). Viewers reconnect for about a minute, view-only, and ask for the
same layout. If the same viewer asks for the same monitors, curtain and refresh rate, it gets them back, windows and
all. Any other stream lets them go first, and so does the end of the grace time. Games are kept by their own timer.
Streams with an app on their monitor are not kept.

**Files.** A file or folder moves in 64 KiB chunks over the control connection, one item each way at a time, and the
PC's user approves what arrives. Viewers move it with client-core's `FileJob`, which outlives the connection it started
on. When the connection drops in the middle, the KDE host keeps that viewer's transfers for 120 s, and the job says it
was interrupted instead of failing. The viewer runs it again on its next stream with the same host, and it goes on
from the last chunk: for an upload the host says how much it has, and for a download the viewer pulls from what it
already wrote, which stays hidden until the whole item is there. A resize or a quality change restarts the stream
under a new epoch on the same connection; the job follows it. Viewers take files dropped on the stream too.

**Surround sound.** A viewer asks for as many channels as its speakers have: stereo, 5.1 or 7.1. The host captures
PipeWire's default sink in that layout and sends it as multistream Opus, and every viewer decodes it with client-core's
`audio::OpusDecoder`. Most PCs have a stereo sink, though, and games open as many channels as the default sink has. So
when the viewer has more, the host loads PipeWire's loopback module into its own audio thread: a 5.1 or 7.1 sink that
becomes the default for the stream, and that plays into the PC's own sink, downmixed, so the PC keeps its sound. The
host puts the PC's default back when the stream ends; if the host dies, the sink goes with its process and WirePlumber
falls back to the PC's own. `surround_sink: false` in `settings.json` turns this off. The stream's channels are in WAVE
order; the Linux viewer reorders them for ALSA, which cpal plays through, and the others hand them to their platform
with a matching channel layout.

**What we give up.** The host needs write access to `/dev/uinput`, which can type anything into the session, and to
`/dev/uhid` for DualSenses. Other controllers look like an Xbox 360 pad. Only keys are sent and not text, so an emoji
from a phone keyboard has no key to press.

## Decoding and display

Every viewer uses its own system's decoder and display path. The shared part is
[`client-core`](crates/client-core), which is Rust with a C interface. It finds hosts, pairs, receives, decrypts and
repairs, and hands over complete frames.

| Viewer | Decoder | To the screen |
|---|---|---|
| Raspberry Pi 5 | V4L2 request API, HEVC only | GTK passes the buffer to the compositor, which shows it on a hardware plane |
| Linux desktop | VA-API | The same GTK path |
| iPhone, iPad, Mac | VideoToolbox | `AVSampleBufferDisplayLayer`, showing each frame as it arrives |
| Android | MediaCodec | Straight to the app's surface |

On the Pi, nothing draws the video: the display hardware reads the decoder's buffer. A 4K60 stream used **9.4% of
one processor core** over 30 minutes.

**What we give up.** There are four display paths to maintain. They behave differently and have to be tested
separately. An iPad test says nothing about the Pi.

### Recording

A viewer records what it already receives. The core copies each complete frame and sound packet, before decoding,
to a writer thread that puts them in a Matroska file. Nothing is encoded again, so recording costs almost nothing and
keeps the host's quality, Sharp text included. The writer turns the host's frames into what Matroska expects: H.264
and HEVC get their parameter sets moved into the track's header, and AV1 loses its frame separators. Video is timed
by the host's capture clock, and sound by counting its 5 ms packets.

A file starts at a keyframe, and after a loss the writer waits for the next one rather than save a broken picture. A
new size or codec starts the next file. Each cluster of frames is written with its size left open and patched when it
closes, so a file cut off by a crash or a full disk still plays up to that point.

The viewer tells the host it records, and a KDE host shows a desktop notification for as long as it does. This is a
courtesy, not a lock: the picture is already on the viewer's screen, and a viewer that doesn't say so can't be stopped.

## Security

### What is protected

Every QUIC connection uses TLS 1.3 with a certificate on both sides. There are no certificate authorities. Each
machine makes its own certificate, and the other side **remembers its fingerprint** when you pair them.

Each stream has a new random key, sent over QUIC. Every video and audio packet is encrypted with AES-128-GCM, which
also detects changes to the packet.

### Pairing with four digits

A four-digit PIN has only 10,000 values. If an attacker could record the pairing and try them all later, it would
be useless. Streetlight uses [SPAKE2](https://www.rfc-editor.org/rfc/rfc9382.html), which lets both sides prove that they
know the PIN without sending anything that could be used to test guesses.

An attacker therefore has one guess per attempt. The viewer shows the PIN, and a person must enter it at the host.
The host handles one attempt at a time, and accepts one per address every five seconds. The proof covers both
certificates, so nobody can sit in the middle.

### Where the video goes

The host sends video to whatever address a valid **probe** comes from. That lets a viewer keep its stream when its
address changes, so nobody else may be able to send a valid probe:

- A current viewer encrypts its probe with the stream's key and numbers it. The host accepts a probe only if its
  number is higher than the last one, so a copy is worthless. Nothing in it can be read.
- An older viewer sends its probe in the clear. The host accepts that only from the address of the viewer's own
  control connection, so a copy sent from another machine is refused.

### Permissions

Each paired device has its own rights for viewing, control, audio, clipboard, chat and files. The host checks them
when a feature is used and not only at the start. Only the viewer in control can send input; a watcher gets only
what its own device may have.

On the KDE host, a device that you approve and remember can **view, listen and control** at once, and use controllers
and start apps. Clipboard, chat and files stay off until you allow them. A device that you approve for one connection only can view.

### What it does not protect

- **It is not safe against future quantum computers.** The key exchange uses elliptic curves only. Someone could
  record a session now and decrypt it years later. The same version of rustls offers X25519MLKEM768 with AWS-LC in
  place of ring, so this can change.
- **Older viewers can still be disturbed.** Their probe can be read. Someone on your network who also forges the
  viewer's address can keep sending the video somewhere else, so the picture stops. They still cannot decrypt it.
  Updating the viewer closes this.
- **It does not protect the ends.** A paired device with control can do anything that you can do at the keyboard.
- **The host's web page** accepts connections only from the same computer, and changes need a token that only your
  user can read. Another program running as you can read it too.

## The libraries

We looked for libraries that already use the hardware well, and for Rust where code reads data from the network.

| Library | What it does | Why this one | What we give up |
|---|---|---|---|
| [FFmpeg](https://ffmpeg.org) | Drives the VA-API encoder and the Linux decoders | Supports the Pi's decoder and AMD's encoder through one interface | C code with unsafe bindings. Changing the bitrate means reopening the encoder |
| [PipeWire](https://pipewire.org) | Carries screen and audio capture | KWin and gamescope both use it | The host needs a running desktop session |
| [reed-solomon-simd](https://github.com/AndersTrier/reed-solomon-simd) | Error correction | Stays fast with hundreds of packets per frame. Written in Rust, uses SIMD on x86 and ARM | Rebuilding has a fixed cost, even for a single lost packet |
| [Quinn](https://github.com/quinn-rs/quinn) | QUIC, and GSO for the video socket | The best known QUIC library in Rust | Needs an address. No hole punching and no relays |
| [rustls](https://github.com/rustls/rustls) and [ring](https://github.com/briansmith/ring) | TLS and encryption | Memory safe TLS, with one small cryptography library under both TLS and the video encryption | No post-quantum key exchange in ring 0.17.14 |
| [spake2](https://github.com/RustCrypto/PAKEs) | Pairing | A complete implementation in Rust | Its authors say that it has never been independently audited |
| [Opus](https://opus-codec.org) | Audio | 5 ms packets, and it can hide a lost one | Nothing that matters here |

## What Streetlight adds

These parts are ours. They are where a mistake would most likely be, and nobody outside the project has reviewed
them:

| Part | What it must get right |
|---|---|
| [Pairing and remembered fingerprints](crates/proto/src/pair.rs) | Only a device that you approved is accepted, and a removed one stops working |
| [The check after the handshake](crates/proto/src/net.rs) | TLS accepts any certificate here, and our own code compares the fingerprint. Only pairing may happen before that |
| [Permissions](crates/host-core/src/control.rs) | Each feature checks the device's rights before it acts |
| [Probes](crates/host-core/src/media.rs) | Only the viewer decides where its video goes, and a copy of its probe changes nothing |
| [Packets and repair](crates/proto/src/fec.rs) | Never uses a nonce twice with one key. Damaged or hostile packets cannot crash the viewer |
| [Window and pointer placement](crates/host/src/capture/layout.rs) | A click lands where you see it, also after the monitors move |
| [Virtual devices](crates/host/src/input.rs) | Keys are released when a stream ends, and a game never waits for an answer |

[docs/TESTING.md](docs/TESTING.md) holds the measurements, [docs/PI.md](docs/PI.md) the Raspberry Pi work, and
[backlog.md](backlog.md) what is left to do.

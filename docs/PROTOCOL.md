# Protocol

The ports, packets and messages that a host and a viewer exchange. [ARCHITECTURE.md](../ARCHITECTURE.md) explains
why they look like this.

[Ports](#ports) ·
[A session](#a-session) ·
[Versions](#versions) ·
[Control messages](#control-messages) ·
[Media packet](#media-packet) ·
[Probes](#probes) ·
[Desktop host service](#desktop-host-service)

## Ports

| Port | Protocol | Use |
|---|---|---|
| 47800 | UDP (QUIC) | Pairing, control, input, feedback, cursor, rumble, clipboard, chat, files |
| 47801 | UDP | Video and audio |
| 47990 | TCP (HTTP, this computer only) | The host's web page |
| 5353 | UDP (mDNS) | Discovery, as `_streetlight._udp.local` |

## A session

1. The viewer finds the host through mDNS, or you type an address. It opens a QUIC connection with its own
   certificate.
2. The first time, the two pair: SPAKE2 over the PIN, then each side proves that it saw the same two certificates.
   Both remember the other's fingerprint.
3. The viewer sends `Hello` with what it can decode.
4. It sends `Start` with the display size, codec, bitrate, error correction, pacing and app.
5. The host creates the virtual monitor, or selects an existing one, and answers with the codec, size, frame rate,
   media port, a key and a token. The frame rate is the one the capture really gives: lower than asked when the
   monitor or game can't go faster.
6. The viewer sends a UDP [probe](#probes) every 500 ms. The host sends video and audio to the address the last
   valid one came from.
7. The viewer sends feedback and asks for keyframes over QUIC. Input has a QUIC stream of its own.

## Versions

Peers negotiate a version through QUIC's ALPN. `streetlight/4` adds host capabilities, session permissions and
numbered extensions. Against an older peer, both fall back to `streetlight/3`, whose messages have not changed. The
host enforces permissions in both. Unknown extension numbers are ignored.

## Control messages

- **Codecs.** The viewer lists the codecs it has hardware for. **Automatic** picks the best one that both sides
  support, in the order AV1, HEVC, H.264.
- **Feedback** carries the last frame number, running totals of repaired and lost frames and keyframe requests,
  decode and display times, and the round-trip time. The host's adaptive bitrate uses it.
- **Cursor.** Shapes use a reliable stream from the host, and positions use datagrams. A viewer that cannot draw the
  cursor gets it in the picture.
- **Rumble** uses datagrams: controller, strong motor, weak motor and a length of at most one second. The host repeats
  a command every 400 ms while the motors should run, and sends each stop three times.
- **DualSense.** When the host lists extension 22, `PAD_DUALSENSE`, a viewer may send `PadState`: a controller's
  state with the kind the host should present, Xbox 360, DualSense or DualSense Edge. A change of kind replaces the
  host's controller. With a DualSense, `PadMotion` carries each sensor reading: gyro in radians per second and
  acceleration in m/s², in SDL's axes (x right, y up, z toward the player), stamped with the controller's own clock
  in microseconds. `PadTouchpad` carries up to two fingers, and `PadBattery` the charge. Extra buttons are the
  touchpad click, the microphone button and four back paddles. The host sends back `GamepadLight` datagrams with the
  light bar colour and player lights a game set, again every second. Rumble works as for any controller. All of
  these need the controller grant.
- **Playing together.** When the host lists extension 28, `CO_OP`, a viewer may send `FollowPlayers`. The host then
  sends it `Players` as that changes: which watchers play, who asks to, and whether this device may use controllers.
  A watcher sends `AskToPlay`, and the viewer in control answers with `LetPlay { id, play }`, which also stops one that
  plays. The host takes controller events, and no others, from a watcher that plays. A stream has four controllers in
  all. The host maps each viewer's own numbers to those, and sends rumble and lights to the viewer that has the
  controller, under that viewer's number.
- **Microphone.** When the host lists extension 29, `MICROPHONE`, the viewer in control may send `Microphone(true)`,
  answered with `Microphone(true)` or an error. Its sound then goes in datagrams: the tag `7F 53 4C 6D 69 63 01`, a
  32-bit little-endian count, and one 10 ms Opus frame, mono at 48 kHz. The host fills in up to five lost frames and
  drops late ones. It sends `Microphone(false)` when it stops taking the sound: control moved, the viewer's grant
  went, the PC locked or the stream ended. The viewer then stops recording.
- **Routes.** When the host lists extension 30, `ROUTES`, a remembered viewer may send `ListRoutes`. The host answers
  with every address it can be reached at, those of a VPN too. The viewer saves them and tries them all when it connects.
- **Network test.** When the host lists extension 31, `NETWORK_TEST`, a remembered viewer may send
  `TestNetwork { run, kbps }`, up to 200,000 kbit/s. The host sends datagrams at that rate for half a second, each with
  the tag `7F 53 4C 6E 65 74 01`, the run and a number, then `NetworkTest`. The viewer works out speed, loss and delay.
- **Adaptive sending.** When the host lists extension 32, `ADAPTIVE_SENDING`, a stream request whose `pace_mbps` is
  `4294967295` leaves pacing and the share of repair data to the host, which follows the viewer's feedback.
- **Invitations.** When the host lists extension 33, `INVITATIONS`, a viewer with one of its links may pair with
  `PairInvited`. It is `PairStart` with the link's 128-bit secret in place of the PIN, so the host answers without asking
  anyone. The link is `streetlight://pair?f=<fingerprint>&s=<secret>&a=<address>…&n=<name>`. The viewer checks the
  fingerprint before it sends anything. A link works once, for five minutes.
- **App pictures.** When the host lists extension 20, `APP_ARTWORK`, a viewer may send `AppArtwork(id)` for an
  entry in the app list. The host answers with a JPEG or PNG of at most 768 KiB, or none. It reads them from files it
  already has (for Steam games, Steam's local artwork cache), so viewers never fetch pictures from the internet. Only
  devices allowed to start apps get any, and only for entries the host lists to them.
- **Kept games.** When the host lists extension 21, `APP_SESSION`, it keeps a game running for a while after its
  stream stops. `AppSession` asks which game is running: its id and name, whether it is live on a stream, and how
  many seconds it is kept otherwise. `QuitApp(id)` quits it and answers the same way. Starting the same app id
  resumes the game. Only devices allowed to start apps get any of this. Quitting a game that is live on a stream ends
  that viewer's connection, so a viewer leaves its own stream of the game first.
- **Epochs.** Each stream has a number. Messages from an earlier stream are dropped, and datagrams that arrive out of
  order are too.

## Media packet

UDP, little endian:

```text
 0  u8   magic/version (0x5A)
 1  u8   stream        0 = video, 1 = audio, 2 = probe
 2  u16  shard_index
 4  u32  frame_number  (video frame / audio packet sequence)
 8  u16  data_shards
10  u16  parity_shards
12  u32  frame_bytes   (payload length before padding)
16  u32  capture_us    (host monotonic µs, low 32 bits)
20  u16  shard_bytes
22  u8   flags         bit 0 keyframe, bit 1 end of stream,
                       bit 2 new capture, bit 3 repeated capture,
                       bit 4 sealed probe
23  u8   reserved
24  ..   AES-128-GCM(shard) || 16-byte tag   AAD = header, nonce = stream|shard|frame
```

A frame is one HEVC or H.264 Annex B access unit, or one AV1 temporal unit. It is split into `data_shards` equal
parts. The sender adds `ceil(data_shards × fec_percent / 100)` parity shards, and at least two for video. Audio always
uses 50%, and at least one. Any `data_shards` of them rebuild the frame.

A viewer waits 2 ms for a missing older frame once a newer one is complete. Then it counts the older frame as lost,
asks for a keyframe and keeps the last good picture.

## Probes

A probe tells the host where to send a stream. It has the same header, with stream 2, and comes in two forms:

| | Sealed | Plain |
|---|---|---|
| When | The host lists extension 19, `SEALED_PROBE` | Older hosts |
| Size | 56 bytes | 40 bytes |
| `flags` | Bit 4 | 0 |
| `frame_number` | A counter that grows with every probe on the connection | 0 |
| Body | The token, encrypted like a shard: its nonce comes from stream 2 and the counter | The token, in the clear |
| The host accepts it | If the counter is higher than the last one it accepted for this stream | Only from the IP address of the viewer's control connection, and only until a sealed probe has arrived |

A sealed probe depends only on the counter, so even a repeated counter shows nothing new. Its nonce can't collide with
a media packet's, which has stream 0 or 1.

## Desktop host service

`host-core`'s `desktop::Service` (feature `desktop`) is the host for platforms that capture and
encode natively. It runs QUIC control, pairing, device trust, per-session grants, adaptive bitrate,
Opus and the encrypted media; the platform implements `desktop::DesktopPlatform` (start/stop a
capture epoch, typed `InputEvent`s, optional clipboard) and feeds back encoded access units
(`Service::video`) and PCM in the negotiated channel layout (`Service::pcm`). `Service::changes` ticks on pairing prompts,
session changes and trust changes. `streetlight-host serve` runs on it with the KDE platform in `crates/host/src/desktop/`, and
the Swift Mac host uses it through the C ABI in `desktop_ffi.rs` (feature `desktop-ffi`). `Config` sets the ports, limits, codecs, mDNS service type
and TXT records, so other hosts (xv) can run beside `streetlight-host`. Session file transfer is
Linux and macOS only; elsewhere it is not offered.

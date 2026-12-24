<div align="center">

<img src="clients/ios/Streetlight/Assets.xcassets/AppIcon.appiconset/AppIcon.png" alt="Streetlight icon: an amber street lamp shining inside a monitor" width="128" height="128">

# Streetlight

**Low-latency desktop and game streaming, on a monitor made for your device.**<br>
A Linux PC or a Mac shares its screen. A Raspberry Pi, an iPad, a phone or another computer shows it.

[![License](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue?style=flat-square)](#license)
[![Rust](https://img.shields.io/badge/Rust-2024%20edition-b7410e?style=flat-square&logo=rust&logoColor=white)](Cargo.toml)
[![Hosts](https://img.shields.io/badge/hosts-KDE%20Plasma%206%20%C2%B7%20macOS-2b2d33?style=flat-square&logo=kdeplasma&logoColor=white)](#what-works-where)
[![Viewers](https://img.shields.io/badge/viewers-Linux%20%C2%B7%20Pi%205%20%C2%B7%20iOS%20%C2%B7%20macOS%20%C2%B7%20Android-2b2d33?style=flat-square)](#what-works-where)
[![Video](https://img.shields.io/badge/video-HEVC%20%C2%B7%20AV1%20%C2%B7%20H.264-f59e0b?style=flat-square)](ARCHITECTURE.md#encoding)
[![Transport](https://img.shields.io/badge/transport-UDP%20%2B%20QUIC-f59e0b?style=flat-square)](ARCHITECTURE.md#udp-for-video)
[![Status](https://img.shields.io/badge/status-early%20development-e6a700?style=flat-square)](#status)

[Why](#why) ·
[What works where](#what-works-where) ·
[Measurements](#measurements) ·
[Quick start](#quick-start) ·
[Usage](#usage) ·
[How it works](#how-it-works) ·
[Security](#security) ·
[Status](#status) ·
[Architecture](ARCHITECTURE.md)

</div>

---

Streetlight streams a desktop or a game from one computer to another screen on your network. The host needs no
account and no cloud service. You pair a device once, with a four-digit PIN or a QR code.

## Why

Most streaming hosts send a picture of a monitor you already have. On an iPad or a TV it has the wrong shape, so it
is scaled or gets black bars, and changing that means changing your PC's own monitor.

Streetlight does it the other way round:

- **A monitor for each stream.** KDE creates a real monitor with the viewer's own resolution and scale. A 4K TV on a
  Raspberry Pi gets 3840×2160, whatever your PC has. Your own monitors keep their settings. The Linux, Pi and Mac
  viewers can do this. The phone and tablet viewers show an existing monitor for now.
- **A dropout doesn't cost you your windows.** If the connection drops, a KDE host keeps the stream's monitor, and its
  curtain, for 90 seconds. The viewer reconnects on its own, back to the same windows, with control off until you take it.
- **The desktop follows the window.** On a KDE host, the stream's own monitor takes the size of the Linux or Mac
  viewer's window as you resize it. On an iPad or Android device, it turns with the screen. The windows on it stay put,
  and the PC's own monitors never change.
- **Frames stay on the GPU.** On KDE, capture, colour conversion and encoding use the same GPU memory. On a
  Raspberry Pi 5, the display hardware shows the decoded frame directly.
- **Lost packets are repaired, not resent.** Each frame carries 20% extra data. With 2% packet loss, no frame was lost.
- **Real input devices.** Keyboard, mouse, touch and controllers arrive as Linux devices, so Steam sees a gamepad.
  A DualSense on the Linux viewer arrives as a DualSense, with its gyro, touchpad, light bar and battery.
- **The mouse follows the game.** When a game on a KDE host hides the pointer to take the mouse, the Linux and Mac
  viewers lock their own and send raw motion, and let go where the host's pointer reappears. Games in gamescope get a
  pointer drawn by the viewer.
- **Native viewers.** SwiftUI on Apple devices, Compose on Android and GTK on Linux, around one shared Rust core.

**When to use something else.** [Sunshine](https://github.com/LizardByte/Sunshine) with
[Moonlight](https://moonlight-stream.org) supports Windows hosts, NVIDIA cards and many more devices.
[RustDesk](https://rustdesk.com) reaches computers over the internet. Streetlight does none of these yet.

## What works where

### Hosts

| Host | Shares | Needs |
|---|---|---|
| **KDE Plasma 6, Wayland** | New monitors (one, or a copy of the viewer's layout), existing monitors (one or all), apps, games and the libraries of Steam, Lutris, Heroic and RetroArch, with sound up to 7.1 (a temporary surround sink when the PC's own has fewer speakers), on the viewer only if you like, and all input. A privacy screen turns the PC's own monitors off. A device you allow can unlock a locked PC | An AMD GPU with VA-API |
| **macOS 14 or newer** | Existing displays, with sound, keyboard and mouse | Screen recording permission, and Accessibility for control |
| **Any Linux, or no desktop at all** | Games in gamescope, with sound, keyboard, mouse and controllers: `serve --games` | PipeWire, gamescope and an AMD GPU with VA-API. Tested with a test cube, not yet with Steam |
| Other Wayland desktops | One existing monitor, up to 1080p at 30 Hz, without sound | A suitable desktop portal, and VA-API. Experimental: `serve --portal` |

### Viewers

| | Linux, Pi 5 | iPhone, iPad | Mac | Android |
|---|:---:|:---:|:---:|:---:|
| Video codecs | HEVC, AV1\*, H.264\* | H.264, HEVC | H.264, HEVC | H.264, HEVC |
| Own monitor, from a KDE host | ✅ | ➖ | ✅ | ➖ |
| Sound | ✅ | ✅ | ✅ | ✅ |
| 5.1 and 7.1 sound, when the viewer's speakers have it§ | ✅ | ✅ | ✅ | ✅ |
| Keyboard and mouse | ✅ | ✅ | ✅ | ✅ |
| Touch | ➖ | ✅ | ➖ | ✅ |
| Any text from the on-screen keyboard, emoji and autocorrect too, into a KDE host*† | ➖ | ✅ | ➖ | ✅ |
| A pen as a drawing tablet on a KDE host: pressure, tilt, hover and eraser*‡ | ➖ | ✅ (iPad) | ➖ | ✅ |
| The device as a trackpad and keyboard, with no picture*§ | ➖ | ✅ | ➖ | ✅ |
| Controllers, with rumble† | ✅ | ✅ | ✅ | ✅ |
| A DualSense as a DualSense, with gyro‡ | ✅ | ➖ | ✅ | ✅ |
| A controller drawn on the screen, laid out for each game, with gyro aiming | ➖ | ✅ | ➖ | ✅ |
| The mouse taken when a game takes it | ✅ | ✅ | ✅ | ✅ |
| Start apps and games, with their pictures | ✅ | ✅ | ✅ | ✅ |
| Clipboard with formatted text and pictures, chat | ✅ | ✅ | ✅ | ✅ |
| Files each way, dropped on the stream, resumed after a dropout¶ | ✅ | ✅ | ✅ | ✅ |
| Sharp text (H.264 4:4:4), from a KDE host‖ | ✅ | ✅ | ✅ | ✅ |
| Watch with others, and hand control over, from a KDE host†† | ✅ | ✅ | ✅ | ✅ |
| Play in one game together, each with a controller, from a KDE host*¶ | ✅ | ✅ | ✅ | ✅ |
| Your microphone in the PC's games and calls, from a KDE host*‖ | ✅ | ✅ | ✅ | ✅ |
| Frames as soon as they come, or a little later and evenly spaced | ✅ | ✅ | ✅ | ✅ |
| Its own picture size, frame rate, bitrate, codec and controller layout for each game (⚙ in the app list) | ✅ | ✅ | ✅ | ✅ |
| A monitor for each of the viewer's screens, each in a window on its screen, from a KDE host‡‡ | ✅ | ➖ | ✅ | ➖ |
| Record the stream, with a red mark; a KDE host shows it§§ | ✅ | ✅ | ✅ | ✅ |
| Privacy screen: the PC's own monitors off, on a KDE host¶¶ | ✅ | ✅ | ✅ | ✅ |

\* Not on the Pi, which has a hardware decoder for HEVC only.<br>
† Rumble is tested with virtual controllers only. The Mac and Android viewers are not yet tested with real controllers.<br>
‡ Light bar and battery too. The Linux and Mac viewers send the touchpad; Android needs Android 12 for gyro, light bar and battery.<br>
§ From a KDE host. Linux reads the default sink's speakers (or `SL_AUDIO_CHANNELS`), the Mac its output's in Audio MIDI
Setup, the iPad its route's, as with HDMI, and Android 13 or newer where media plays. Not yet heard on real speakers.<br>
¶ One item at a time, approved on the PC. Android sends and receives single files, not folders. Only the Linux viewer
is tested live; the Mac, iPad and Android viewers are built and not yet tried with a host.<br>
‖ Full colour detail, so coloured text stays crisp. The host encodes it on its CPU, so a stream gets up to 1440p at
60 Hz or 4K at 30. Each viewer offers it only where it decodes it: Linux in software (not the Pi), Apple devices that
decode a test picture of it, and Android phones whose hardware lists the profile. Only the Linux viewer is tested live.<br>
†† Up to three more viewers watch the desktop that one viewer controls. The viewer in control lets each in, and
agrees when one asks for control or gives it away. When it leaves, the stream goes on for the others. The browser
viewer does this too. Only the Linux viewer is tested live.<br>
‡‡ The host makes monitors arranged like the viewer's screens and sends them as one stream, so they share a frame
rate and bitrate. H.264 takes up to 4096 × 2304 in all, so two screens usually need HEVC. Only the Linux viewer is
tested live.<br>
§§ Saved as it arrives, without re-encoding, in a Matroska file: in Videos on Linux, Movies on the Mac, the app's
folder in Files on the iPad, and Movies/Streetlight on Android. A new file starts when the stream changes size. A KDE
host shows a notification naming the viewer while it records. Only the Linux viewer is tested live.<br>
¶¶ Allow it for the device on the host's page first. Ctrl+Alt+Shift+Esc at the PC ends it and locks the PC. Blocking the
PC's keyboard and mouse too needs [a permission](docs/DESKTOP-ACCESS.md#privacy-screen). Only the Linux viewer is tested
live.<br>
*† Needs KWin 6.8 and libei 1.6 on the host. X11 programs get only what the PC's own keyboard layout has. Not yet tried
from a phone.<br>
*‡ KWin takes it for a drawing tablet. Not yet tried with a real pen or a drawing program.<br>
*¶ A watcher asks to play, and the viewer in control allows it. Its controllers then reach the PC, and nothing else of
it does. Allow Controllers for its device on the host's page first; it doesn't need Control. A stream has four
controllers in all. Only the Linux viewer is tested live, with virtual controllers.<br>
*‖ Allow Microphone for the device on the host's page first. The device turns it on while it is in control. It is then
the PC's default input, and a notification there names the device. Use headphones with the Linux and Mac viewers, or
others hear the PC's sound again; the iPad and Android viewers cancel it. Only the Linux viewer is tested live.<br>
*§ From a saved computer, as for a PC on a TV. The device needs the control permission. Not yet tried from a phone.

A Windows viewer is [planned](backlog-windows.md).

## Measurements

The host is a KDE Plasma PC with a Radeon RX 9070 XT. [docs/TESTING.md](docs/TESTING.md) has the methods and all the
numbers.

| What | Result |
|---|---|
| Capture, convert and encode, 1080p60 HEVC | **about 3.4 ms** per frame |
| 2% random packet loss, 1080p60 at 30 Mbit/s | **0 frames lost**, 529 rebuilt |
| 10% random packet loss | 23 of 893 frames lost, and back in 15 ms or less |
| Bursts of 20 lost packets | 363 frames lost, longest gap 350 ms |
| Pi 5, 1080p60, from capture to screen | 23.4 ms (p95) |
| Pi 5, 4K60 at 80 Mbit/s for 30 minutes | 107,610 frames, **0 lost**, 9.4% of one CPU core |
| Samsung tablet, 1080p60 HEVC for 30 minutes | 107,536 frames shown, 59.7 fps, 0 decoder errors (test pattern) |
| 1440p at 120 fps on a new monitor for 30 minutes | 119.7 fps on average, **0 lost**, with the PC busy (test cube) |
| 1440p at 120, 144 and 165 fps, new monitor or gamescope | every rate held, 0 lost (test cube) |
| iPad Air (M2), 2732×2048 at 60 fps over Wi-Fi | 16,543 frames, 0 lost, 0 decoder errors (in a media app built on `client-core`) |

**What is not good enough yet.** 4K decoding on the Pi takes 10.5–11 ms (p95), and the target is 8 ms. From capture to
screen, 4K60 on the Pi takes 39.5 ms (p95). Bursts of lost packets still show.

## Quick start

There are no ready-made downloads yet, so you build from source, with a current stable Rust or as a package.

**As a package**, with Docker and nothing else installed. Each script builds in a clean container, checks that the
result installs in another, and puts it in `target/`:

```bash
scripts/arch-package.sh        # or cd packaging/arch && makepkg -si, without Docker
scripts/deb-package.sh         # Debian 13
scripts/fedora-package.sh      # Fedora; encoding and decoding need RPM Fusion's FFmpeg and Mesa
scripts/flatpak-package.sh     # the viewer alone, for any Linux
```

**From source**, step by step:

**On the KDE PC**, with the development packages for FFmpeg, PipeWire, VA-API and libxkbcommon:

```bash
git clone https://github.com/s4njee/streetlight.git && cd streetlight
```

```bash
cargo install --path crates/host && streetlight-host
```

`streetlight-host check` says what the PC still needs, with a command for each fix. The host's page shows the same.

**On the Pi or a Linux PC**, from a checkout there ([packages for the Pi](#raspberry-pi-5)):

```bash
cargo install --path crates/client-linux --features webview && streetlight-client
```

Choose the host and note the PIN. Then approve it on the host, at <http://127.0.0.1:47990> or in a terminal:

```bash
streetlight-host pair 1234
```

Pick **Desktop**, and your PC has one more monitor. Press **Ctrl+Alt+Shift+Q** to leave.

## Installation

### The KDE host

1. **Allow virtual input devices.** The host needs to write to `/dev/uinput`:

   ```bash
   sudo cp packaging/60-streetlight-uinput.rules /etc/udev/rules.d/ && sudo udevadm control --reload && sudo udevadm trigger
   ```

   The same rule gives `/dev/uhid`, through which a viewer's DualSense becomes one the kernel's own driver runs.
   Without it, a DualSense arrives as an Xbox pad.

2. **Open the firewall** on your local network for UDP 47800, 47801 and 5353. The web page on port 47990 is only for
   the PC itself.

3. **Start it with your session**, if you like:

   ```bash
   mkdir -p ~/.config/systemd/user && cp packaging/streetlight-host.service ~/.config/systemd/user/
   ```

   ```bash
   systemctl --user daemon-reload && systemctl --user enable --now streetlight-host
   ```

4. **For the clipboard**, install `wl-clipboard` from your distribution. Without it, viewers can't copy to or from
   the PC.

Settings, paired devices and the host's certificate are in `~/.config/streetlight/`. To test capture and encoding
without a viewer, run `streetlight-host capture-test 5 out.hevc 2560x1440`.

### Raspberry Pi 5

On 64-bit Raspberry Pi OS Trixie with a desktop:

```bash
sudo apt install build-essential clang libclang-dev cmake ninja-build pkg-config libgtk-4-dev libwebkitgtk-6.0-dev \
    libavcodec-dev libavutil-dev libopus-dev libasound2-dev libudev-dev pipewire-alsa
```

Keep Raspberry Pi's own FFmpeg, which contains the hardware decoder. After `cargo build --release -p streetlight-client
--features webview`, `scripts/install-client.sh` adds a desktop launcher. For a Pi that only streams, run
`cage -s -- ~/.local/bin/streetlight-client`. [docs/PI.md](docs/PI.md) has the details.

### iPhone, iPad, Mac and Android

| Viewer | Build | Guide |
|---|---|---|
| **Mac**, viewer and host | `bash clients/macos/build.sh`, then open `clients/macos/build/Streetlight.app` | [clients/macos](clients/macos/README.md) |
| **iPhone and iPad**, iOS 17 or newer | Xcode and XcodeGen, with your own signing | [clients/ios](clients/ios/README.md) |
| **Android** 10 or newer, arm64 | `./gradlew :app:assembleDebug` in `clients/android` | [clients/android](clients/android/README.md) |

## Usage

### The Linux viewer

```bash
streetlight-client                                     # find a host, pair, pick an app
streetlight-client 192.168.1.20                        # connect to an address
streetlight-client 192.168.1.20 --list-displays        # what the host can share
streetlight-client 192.168.1.20 --display all          # every monitor in one picture
streetlight-client 192.168.1.20 --monitors             # a new monitor for each of your screens, a window on each
streetlight-client 192.168.1.20 --mirror --windowed    # the host's own monitor, in a window
streetlight-client 192.168.1.20 --codec auto           # the best codec that both sides support
streetlight-client 192.168.1.20 --record desk.mkv      # save the stream as it plays
```

| Keys | |
|---|---|
| **F11** | Full screen |
| **Ctrl+Alt+Shift+M** | Lock the mouse to the stream, for games, or let go of a lock a game took |
| **Ctrl+Alt+Shift+V** | The stream menu |
| **Ctrl+Alt+Shift+C** | Clipboard and chat, over the stream |
| **Ctrl+Alt+Shift+R** | Record the stream into Videos, or stop |
| **Ctrl+Alt+Shift+S** | Statistics, with what is wrong in plain words |
| **Ctrl+Alt+Shift+Z** | Let go of the keyboard, mouse and controllers. This one always works |
| **Ctrl+Alt+Shift+Q** | Leave |

The settings change every shortcut but **Ctrl+Alt+Shift+Z**.

Every menu works with a controller: D-pad or stick, **A** to choose and **B** to go back. **L1 + R1 + Select + Start**
together leave a stream. **New window** opens another viewer for another host; on the Mac it is **New Viewer**.

The phone, tablet and Mac viewers start **view-only**. Choose **Take control** to use the host.

### Games and Steam

Add apps on the host's web page. Each has a name and a shell command, and can stop when the stream ends. Steam Big
Picture is there from the start. Its window and the games you start from it open on the stream's monitor. Close Big
Picture on the PC first, because a window that is already open stays where it is.

A game can also run inside [gamescope](docs/GAMESCOPE.md), away from the PC's monitors. Steam itself must not be
running on the PC for this yet. [docs/APPS.md](docs/APPS.md) has the settings.

Streams run at up to 240 fps. A new monitor or a game in gamescope runs at the rate the viewer asks for, and a
monitor that is already there runs at its own. When the host can't reach the asked rate, it tells the viewer the
rate it really gets.

A game in gamescope keeps running for five minutes after its stream stops. A viewer that loses its connection goes
back into it when it reconnects, and the app list offers **Resume** and **Quit** for it.

### On Wi-Fi

The host follows the network by itself: bitrate, how evenly it sends, and how much repair data it adds. **Test network**
on a saved computer measures speed, loss and delay, and recommends a bitrate. The statistics say in plain words when
the network or the device can't keep up.

### Away from home

Streetlight does not open ports or cross routers. Use a VPN such as WireGuard or Tailscale. A paired KDE host tells the
viewer its VPN address, so the saved computer works at home and away. **Wake** turns on a PC with Wake-on-LAN; it is
not yet tried on a sleeping PC.

### Pairing with a code

On the KDE host's page, **Pair a phone or tablet** shows a QR code to scan instead of typing a PIN. See
[docs/DESKTOP-ACCESS.md](docs/DESKTOP-ACCESS.md#pair-with-a-code).

## How it works

```mermaid
flowchart LR
    A["KWin makes<br/>a monitor"] --> B["GPU converts<br/>and encodes"] --> C["Add repair data,<br/>encrypt"]
    C ==>|"UDP"| D["Decrypt,<br/>repair"] --> E["Hardware<br/>decoder"] --> F["Screen"]
    G["Your keyboard, mouse,<br/>touch, controllers"] -->|"QUIC"| H["Virtual devices<br/>on the host"]
```

1. **A monitor appears.** The host asks KWin for an output of the viewer's size and places it beside the others.
2. **The GPU does the work.** PipeWire hands over each frame as GPU memory. VA-API converts and encodes it.
3. **Each frame travels alone.** It is cut into packets with repair data, encrypted and sent over UDP. No frame waits
   for another.
4. **The viewer repairs and decodes.** If too much is missing, it keeps the last picture and asks for a fresh one.
5. **Input goes the other way** over QUIC, and becomes virtual Linux devices.

[ARCHITECTURE.md](ARCHITECTURE.md) explains why it is built this way, and what each choice costs.
[docs/PROTOCOL.md](docs/PROTOCOL.md) describes the packets and messages.

## Security

- **Both sides prove who they are.** Each machine has its own certificate, and the other side remembers it when you
  pair. A host that shows up with a different one is blocked.
- **The PIN cannot be guessed offline.** Each attempt allows one guess, and a person has to enter the PIN at the host.
- **Everything you see, hear and type is encrypted**, with TLS 1.3 over QUIC and AES-128-GCM for video and audio.
- **You decide what a device may do, and for how long.** Viewing, control, audio, clipboard, chat and files are
  separate rights. The host keeps a history of connections.

> [!IMPORTANT]
> A device that you approve and remember can **see and hear** your desktop until you revoke it, and **control** it if you
> allow that when it pairs. Choose an hour, a day or a week to let it in for a while.

Nobody outside the project has reviewed the security. [What it does not protect](ARCHITECTURE.md#what-it-does-not-protect)
lists the known gaps.

## Status

Streetlight is at version 0.1.0. It is tested on a small set of hardware, so expect rough edges on anything else.

| Part | State |
|---|---|
| KDE host, video, sound and recovery from loss | Working, on the shared session engine since December 2026 |
| Linux viewer | Working |
| Raspberry Pi 5 viewer | Working. Checked for 30 minutes at 4K60 |
| iPhone and iPad viewer | Working at 720p30. Checked on an iPad Air. Not on a physical iPhone |
| Mac viewer and host | Working on Apple silicon. Not tried on Intel |
| Android viewer | Working. Checked on one Samsung tablet |
| Steam games in gamescope while Steam is open | In progress |
| HDR | Off. KWin refused 10-bit capture when we last tested it |
| NVIDIA and Intel GPUs, Windows | Not supported yet |

[docs/HARDWARE.md](docs/HARDWARE.md) lists what it was tested on. [backlog.md](backlog.md) has the plan, in order.

## Testing

```bash
cargo test --workspace                                  # the Rust tests
cargo test -p streetlight-host-core --all-features      # and those of the desktop service
scripts/loss-matrix.sh                                  # packet loss, bursts and reordering
scripts/e2e.sh                                          # video, sound and input on a live KDE session
scripts/viewer-panel.sh                                 # the Linux viewer's clipboard and chat
scripts/clipboard-host.sh                               # the host's clipboard, on a hidden KWin of its own
scripts/viewer-apps.sh                                  # the Linux viewer's app list, pictures and hiding
scripts/game-resume.sh                                  # games kept after their stream, resumed and quit
scripts/viewer-games.sh                                 # the Linux viewer back in its game after a dropout
scripts/high-refresh.sh                                 # 1440p at 120, 144 and 165 fps; SOAK=1800 for 30 minutes
scripts/dualsense.sh                                    # a viewer's DualSense, read by SDL as Steam Input reads it
scripts/gamescope-pointer.sh                            # the pointer the viewer draws over a gamescope game
scripts/surround-sink.sh                                # the temporary surround sink, on a sealed PipeWire
scripts/reconnect-desk.sh                               # a stream's monitor and windows kept through a dropout
scripts/resize-desk.sh                                  # a stream's monitor resized with its windows on it
scripts/privacy-desk.sh                                 # the privacy screen and its way out, in a hidden KWin
scripts/lock-desk.sh                                    # unlocking from a viewer, with a made-up password, in a hidden KWin
scripts/hidden-desktop.sh scripts/web-api.sh             # the host page's API, on a hidden desktop
scripts/pair-desk.sh                                    # pairing by notification and by link, and the tray
scripts/games-only.sh                                   # games from a host with no desktop
scripts/text-desk.sh                                    # accents, Japanese, emoji and corrections typed, in a hidden KWin
```

> [!CAUTION]
> `e2e.sh` types and clicks in the session it runs in. It does so only while its own test window has the focus, but
> leave the computer alone while it runs.

[docs/TESTING.md](docs/TESTING.md) describes every test and records the results.

## Repository

```text
streetlight/
├── crates/
│   ├── proto               packets, error correction, encryption, pairing, messages
│   ├── host                streetlight-host, the KDE host and its web page
│   ├── host-core           what every host shares: control, permissions, sending
│   ├── client-core         what every viewer shares, with a C interface
│   ├── client-linux        streetlight-client, for Linux and the Pi
│   ├── client-android-jni  the bridge from client-core to Kotlin
│   └── file-io             safe file access for transfers
├── clients/
│   ├── ios                 iPhone and iPad (SwiftUI)
│   ├── macos               Mac viewer and host (SwiftUI, AppKit)
│   └── android             Android (Compose)
├── web/                    the host's web page, and the Linux viewer's menus
├── packaging/              systemd units, udev rule, desktop entry
├── scripts/                end-to-end, loss and Raspberry Pi tests
└── docs/                   guides, measurements and device results
```

| Document | |
|---|---|
| [ARCHITECTURE.md](ARCHITECTURE.md) | Why it is built this way |
| [docs/PROTOCOL.md](docs/PROTOCOL.md) | Ports, packets and messages |
| [docs/APPS.md](docs/APPS.md), [docs/GAMESCOPE.md](docs/GAMESCOPE.md) | Apps, Steam and gamescope |
| [docs/DESKTOP-DISPLAYS.md](docs/DESKTOP-DISPLAYS.md), [docs/DESKTOP-ACCESS.md](docs/DESKTOP-ACCESS.md) | Choosing displays, pairing and permissions |
| [docs/HARDWARE.md](docs/HARDWARE.md) | Tested, expected and unsupported hardware |
| [docs/PI.md](docs/PI.md) | Raspberry Pi 5 |
| [docs/TESTING.md](docs/TESTING.md) | Tests and measurements |
| [backlog.md](backlog.md) | What comes next |

## License

Streetlight is dual-licensed under either of

- [MIT License](LICENSE-MIT)
- [Apache License, Version 2.0](LICENSE-APACHE)

at your option.

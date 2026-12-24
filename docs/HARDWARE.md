# Hardware

What Streetlight was tested on, what should work, and what doesn't. *Tested* means someone streamed with it and the
result is written down. Details are in [TESTING.md](TESTING.md), the [Android](ANDROID-DEVICE-MATRIX.md) and
[Apple](IOS-DEVICE-MATRIX.md) results and [PI.md](PI.md).

## Hosts

| | Hardware | |
|---|---|---|
| **Tested** | Radeon RX 9070 XT, KDE Plasma 6 on Wayland | All features except HDR. 1440p at 165 fps with a test cube |
| **Tested** | Apple silicon Mac (M1 Max) | Screen and sound. Keyboard and mouse were not tried on the real desktop |
| **Expected** | Other AMD GPUs with VA-API that encode HEVC or H.264 | `streetlight-host check` says what the GPU offers |
| **Expected** | Intel GPUs | They use VA-API too. Nobody has tried one |
| **Expected** | GNOME, Hyprland and other Wayland desktops | Experimental: 1080p at 30 Hz, no sound, `serve --portal` |
| **Unsupported** | NVIDIA GPUs | Needs an NVENC encoder (HOST-1) |
| **Unsupported** | Windows, X11 desktops, PCs with no desktop session | HOST-4, HOST-5 |
| **Unsupported** | HDR | KWin refuses 10-bit capture (GAME-11) |

## Viewers

| | Hardware | |
|---|---|---|
| **Tested** | Linux PC with a Radeon GPU | HEVC, AV1 and H.264 |
| **Tested** | Raspberry Pi 5 | HEVC, 4K60 for 30 minutes |
| **Tested** | Apple silicon Mac (M1 Max) | H.264 and HEVC |
| **Tested** | iPad Air 13-inch (M2) | 720p30 H.264 for nine minutes in this app. 2732×2048 at 60 fps in another app built on `client-core` |
| **Tested** | Samsung SM-X230 tablet, Android 16 | 1080p60 HEVC for 30 minutes |
| **Simulators only** | iPhone 18 Pro, iOS 27.2; Android 10 and a Pixel 6 profile | No physical phone yet |
| **Expected** | iPhones and iPads with iOS 17 or newer | |
| **Expected** | arm64 Android 10 or newer with a hardware H.264 or HEVC decoder | |
| **Expected** | Linux PCs with VA-API decoding on Intel | |
| **Unsupported** | Raspberry Pi 4 and older, Windows, TVs | |

## Accessories

| | |
|---|---|
| **Tested with virtual devices only** | Xbox and DualSense controllers, rumble, light bar and gyro; pens; microphones; 5.1 and 7.1 sound |
| **Not tried** | Any of those for real, and Wake-on-LAN on a sleeping PC |

If you try something that isn't listed, please [open an issue](https://github.com/s4njee/streetlight/issues) and say how
it went. **Save a support file** in the viewer and on the host's page holds no PINs, keys, addresses or screen contents.

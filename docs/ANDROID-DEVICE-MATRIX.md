# Streetlight Android verification matrix

The development build is arm64 debug. The optional x86_64 build is for a
disposable Android emulator. It does not count as a second physical device.

| Android target | Host or fixture | Verified behavior |
| --- | --- | --- |
| Samsung SM-X230, Android 16/API 36, arm64-v8a | Isolated KDE Wayland and Mac ScreenCaptureKit | Five minutes of view-only H.264 from each backend. KDE presented 9,016 frames at 1280 × 720. Mac presented 1,762 at 1112 × 720. Both negotiated 30 Hz and used `c2.mtk.avc.decoder` without decode errors. The same pinned host reconnected without a new PIN. |
| Same Samsung, Wi-Fi | Isolated Streetlight input logger | Opt-in control, tap, right-click, drag, scroll, text and modifier chords, direct touch, focus-loss release, no gap input, refreshed display picker, view-only after activity recreation. The fixture received packets but controlled no desktop. |
| Same Samsung, Wi-Fi | Synthetic H.264 and HEVC pattern | 720p30 and 1080p60 HEVC Main on `c2.mtk.hevc.decoder`. A 12.14-second 1080p60 sample averaged 59.3 fps with zero decode errors and Android thermal status 0. Malformed HEVC triggered fresh H.264 negotiation and working video without re-pairing. |
| Same Samsung, Wi-Fi | 30-minute synthetic HEVC moving pattern | At 1920 × 1080 and 60 Hz, MediaCodec received, decoded, and presented 107,536 frames. The measured average was 59.72 fps over 1800.147 seconds. First frame 318 ms, zero decode errors, maximum reported Android thermal status 0. This measures transport and decoding, not KDE or Mac capture performance at 1080p60. |
| Same Samsung, Wi-Fi | Fixture clipboard and fresh v2 APK | Read-only and write-only grants behaved independently of input. Unicode/newlines round-tripped, oversize and stale requests were rejected, and live revocation took effect without a transport change. The fixture did not touch the tablet's personal clipboard. The latest playback rerun also passed H.264 fallback, input and media recovery (774 ms max picture gap and 28 ms after loss detection, with no decoder errors). |
| Same Samsung, Wi-Fi | Synthetic chat host | Unicode and newlines worked both ways. One-time guests could chat only with an explicit separate grant. Revocation and stale generations were denied. Chat opened without focusing the editor and closed without stopping or arming input on the H.264 session. Clipboard grant tests passed on the same build. |
| Same Samsung, Wi-Fi | Synthetic host and QUIC relay | Reconnected in 8.68 seconds after a 7.5-second QUIC outage without a new PIN or rearming control. Fullscreen toolbar, rotation, background/resume, explicit host stop and the redacted report also passed on the tablet. |
| Android 16/API 36, x86_64 Pixel 6 profile emulator | Synthetic Streetlight host | Starting from the v1 debug package, v2 retained the client identity, host fingerprint and saved nickname. Uninstall and reinstall cleared that identity and profile. |
| Same emulator, 360 dp portrait, font scale 1.6 | Synthetic host; no physical desktop | Inspected connection and device-readiness layouts. Diagnostic tests verified typed output and excluded injected endpoint, PIN, fingerprint, and clipboard values. |
| Same emulator | Synthetic HEVC plus seeded UDP media relay | Recovered on the same stream after a 700 ms media outage. Relay dropped 543 packets and reordered 344 pairs. The measured max gap was 802 ms and keyframe recovery after loss detection was 30 ms, with zero decoder errors. |
| Same emulator | Synthetic HEVC plus dedicated QUIC relay | Reconnected in 8.17 seconds after a 7.5-second QUIC outage, reused the pinned identity without a PIN, and stayed view-only. |
| Same emulator | Synthetic host | Fullscreen hid the system bars, exposed the control toolbar on demand, and returned to view-only on exit. Real emulator rotation reattached the same stream. Backgrounding ended it, a foreground reconnect went through saved trust, and an explicit host stop returned to idle. |
| Same emulator | Real KDE Wayland with isolated mixed-DPI virtual outputs | Played the 1280 × 720 landscape output, the rotated 1.5× output at 404 × 720, and the All displays composite at 1250 × 720. Each selected stream reported H.264 at 30 Hz without decode errors. No desktop input was sent. |
| Same emulator | Synthetic clipboard host and real Android clipboard UI | Explicit receive/send/receive preserved Unicode and newlines. Connecting and opening the panel left the local clipboard unchanged. A focus-stealing dialog caused neither a send nor a read at the fixture. |
| Same emulator | Synthetic chat host | View-only guests required a separate opt-in. Both directions preserved Unicode and newlines. Revocation and stale sessions denied chat, and the fixture received no desktop input. Incoming messages did not open the dialog or focus its text editor. Closing the dialog kept the same view-only video session. |
| Android 10/API 29, disposable x86_64 emulator | Synthetic Streetlight clipboard host | The debug APK installed. Clipboard instrumentation passed grants, revocation and UTF-8 limits at the minimum supported API. This does not prove hardware playback on a physical Android 10 device. |
| Isolated KDE Wayland and named macOS pasteboard | Real platform clipboard adapters | The Linux desktop host exchanged Unicode through its QUIC channel, denied a stale stream epoch and applied live per-direction revocation. The Mac signed build and its named-pasteboard tests passed Unicode, trailing newlines, oversize rejection and non-text rejection without reading the general Mac clipboard. |
| Isolated KDE Wayland Linux host | Real host chat over QUIC | Host and viewer exchanged text, the host endpoint rejected a stale epoch, and chat-only revocation erased the room without disconnecting video or affecting clipboard permission. The updated Mac host compiled and passed its signed build checks. |

## Still open

- A physical phone from a second device family, physical older-Android playback,
  real Bluetooth or wired audio switching, and physical keyboard and mouse
  behavior on both desktop hosts have not been signed off.
- A real rotated mixed-DPI KDE layout was checked with isolated virtual
  outputs. Physical monitor hotplug, actual Mac display changes, tablet
  split-screen, and full TalkBack navigation still need verification.
- The provisional production envelope is arm64, minimum SDK 29, target SDK
  36, application ID `dev.streetlight.android`. A disposable signing
  rehearsal verified the release APK signature, 16 KiB ZIP alignment and
  16 KiB ELF load alignment. A real beta still needs its release key and
  distribution channel.

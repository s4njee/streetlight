# Streetlight backlog

Ideas for turning Streetlight into a full remote desktop and game-streaming app.
Checked against the working tree on 2026-12-15, including uncommitted changes.

This file holds the product-wide list. Detailed stories that already exist stay where
they are, and items here link to them:

- [backlog-windows.md](backlog-windows.md): the Windows viewer and the Steam work it needs (WIN-*)
- [plan-desktop.md](plan-desktop.md): the desktop roadmap (DT-*)
- [docs/GAMESCOPE.md](docs/GAMESCOPE.md): games in their own compositor (G0–G5)
- [streetlight-android.md](streetlight-android.md) and [streelight-ios.md](streelight-ios.md): the mobile viewers

**Size** is scope, not time. **S**: one crate or one screen. **M**: host and one client, or
a protocol change. **L**: several platforms, or a new subsystem. **XL**: a project with
its own plan.

## Where things stand

The streaming engine is strong: zero-copy capture, low latency, loss recovery, pairing
and per-device permissions all work. The main gap is that **the shared protocol and cores
are well ahead of the apps**. `host-core` and `client-core` already implement features that
`streetlight-host` doesn't offer and no viewer in this repo shows.

| Feature | Protocol and cores | `streetlight-host` (KDE) | Viewers with it |
|---|---|---|---|
| Plain-text clipboard | Yes | Yes, with `wl-clipboard` | All |
| Session chat | Yes | Yes | All |
| File transfer | Yes | Yes | **iOS only** |
| App and game launch | Yes | Yes | All |
| Game controllers | Yes | Yes | Linux/Pi, iOS. Not Mac or Android |
| Controller rumble | Yes | Yes | Linux/Pi, iOS. Not tried on real pads (NOW-1) |
| App details and artwork | Yes | Yes (Steam library, from xv) | All, pictures from the host |
| Images and HTML on the clipboard | Yes | No | None |
| Wake-on-LAN, and wake through another host | Yes | Yes | All (REACH-1). Not tried on a sleeping PC |
| Live frame-rate change, resize without restarting | Yes | Yes | Bitrate only |
| Curtain mode (privacy screen) | Yes | Yes | All, as Privacy screen (DESK-8) |
| Input-only sessions | Yes | Yes (from xv) | Android, iPhone and iPad, as a trackpad (DESK-14) |
| Virtual monitors matching the viewer's layout | Yes | Yes (from xv) | None |
| H.264 4:4:4 for sharp text | Yes | Yes, capped at 4K30 or 1440p60 | All, as Sharp text (DESK-5) |
| HDR10 | Yes | Guarded; capture blocked | None verified |
| 5.1 and 7.1 audio | Yes | Yes (from xv) | All viewers, from a KDE host (GAME-9) |

"From xv": `streetlight-host` has offered these since NOW-2 moved it onto the shared service with xv's KDE
code. This repository's tests don't exercise them yet.

## Suggested order

1. **Fix and connect what exists:** NOW-1 to NOW-6.
2. **Make it good for games:** GAME-1 to GAME-5.
3. **Make it a daily remote desktop:** DESK-1 to DESK-7.
4. **Make it installable by someone else:** SHIP-1 to SHIP-4.
5. **Reach more places:** the Windows viewer, NVIDIA and Intel hosts, then access from outside the LAN.

---

## NOW: finish what's started

**NOW-1 · Feel controller rumble on real hardware (S).**
The host now answers games' rumble requests and sends them to the viewer, and the Linux/Pi
and iOS viewers play them. Before this, a game's request froze for 30 seconds. It's tested
with virtual controllers only.
*Done when:* an Xbox pad and a DualSense rumble in a real game from the Pi and an iPad, and
stop promptly when the stream ends. Windows still needs playback (WIN-504).

**NOW-2 · Move `streetlight-host` onto the shared desktop service (L). Done for `serve`
(2026-12-17); `serve --portal` still runs the old code until plan step 5.**
The KDE host has its own session code in [server.rs](crates/host/src/server.rs). The Mac
host uses `host-core`'s `desktop::Service`, where most new features land. Until the two
meet, every feature is built twice or is missing on KDE.
*Done when:* KDE implements `DesktopPlatform`, the old session code is gone, and
`scripts/e2e.sh` and the loss matrix match their earlier results.
*Plan:* [plan-kde-host.md](plan-kde-host.md). xv already has most of the KDE platform.

**NOW-3 · Finish Steam games with Steam already open (M). Built 2026-12-17; not yet tried
with real games.**
The host side came with NOW-2, and `streetlight-host steam-run %command%` is the wrapper for a
game's launch options. Tests run it against a fake host and a fake gamescope.
*Done when:* GAMESCOPE.md G3 passes with two real games. Same as WIN-501.

**NOW-4 · Clipboard and chat in the Linux/Pi and Mac viewers (M). Built 2026-12-20.**
Linux has a panel over the stream in `web/client` (Ctrl+Alt+Shift+C, or the stream menu); the
planned Windows viewer reuses that UI. The Mac has a toolbar popover. Checked with
`scripts/viewer-panel.sh`: Linux chat, and the clipboard both ways against the KDE host, except
the last hop into the viewer's clipboard, which needs a real click. Not yet: that hop by hand,
and the Mac viewer against a live host.
*Done when:* both work from each viewer against KDE and Mac hosts. Files are DESK-4.

**NOW-5 · App launcher in the native viewers (M). Built 2026-12-20; not yet tried live.**
While a stream runs, the Mac (toolbar **Apps** menu), iOS (**Apps** menu beside the picture
menu) and Android (**Picture** menu) list the host's apps and restart the stream with the one
picked, on its own monitor, or go back to the desktop. A reconnect never relaunches an app.
Builds and unit checks pass; the iOS simulator tests and the Android device tests didn't run.
*Done when:* each shows the host's app list and can start an entry.

**NOW-6 · Automated checks on every push (M). Built 2026-12-24.**
There's no CI. Build and test Linux, macOS, Windows (shared crates) and Android, plus
protocol compatibility fixtures for v3 and v4.
*Done when:* a broken build or wire change is caught before merge.
`.github/workflows/checks.yml` builds and tests Linux, the shared crates on Windows, the Apple apps and Android. The wire format of both protocol versions is pinned by tests. Left: its first run, after a push to GitHub.

---

## GAME: playing games

**GAME-1 · Game library with artwork (M). Steam part built 2026-12-20; Lutris, Heroic and RetroArch
2026-12-22, tested live with stand-ins.** Import installed games automatically, with box
art, using the existing `AppDetails` message. Add Lutris, Heroic and emulators through the
same importer. Steam part: WIN-502.
*Built:* every viewer shows installed Steam games with their banners. The host sends them from
Steam's local cache (extension 20, `APP_ARTWORK`), so viewers never contact Steam. The host
page's **Game library** hides games. Installed games of Lutris, Heroic (Epic, GOG, Amazon, ZOOM and
added by hand) and RetroArch's playlists join them, from a package or Flatpak, each with the picture
its launcher already has. They run in gamescope through their launcher, which must not be open on the
PC already. *Left:* the real launchers, as none is installed on the test PC. Emulators outside
RetroArch keep no common list; add those games as commands.
*Done when:* a fresh host lists installed games with no hand editing.

**GAME-2 · Resume, quit and switch games (M). Built 2026-12-20.** Show what's running and offer **Resume**,
**Quit** and **Switch**. Keep the game alive for a set time after a dropout.
*Built:* the KDE host keeps a gamescope game for `game_keepalive_secs` (default 5 min) after any
stop, and resumes it at its own size (extension 21, `APP_SESSION`). After a dropout, every viewer
goes back into it, but only if it is still kept. App lists and the host page show it with
**Quit**, and starting another game asks first. Checked live with the Linux viewer and a test game
in gamescope. Not covered: KWin apps, which still follow `stop_on_disconnect`.
*Done when:* a dropped viewer returns to the same game, including in gamescope.

**GAME-3 · Verified 120, 144 and 165 Hz (M). Built 2026-12-20.** The host accepts up to 240 fps, but high
refresh has never been measured. Same as WIN-503.
*Built:* KWin made every new monitor 60 Hz, so a 120 fps desktop stream ran at 60. Now it gets a
custom mode at the asked rate, removed when the stream ends. The viewer is told the rate the
capture really gives. At 1440p, 120, 144 and 165 fps hold through KWin and gamescope.
30 minutes at 1440p120 on a KWin monitor averaged 119.7 fps with 0 frames lost. *Left:* the same
30 minutes in gamescope on a quiet PC. With the PC's CPU busy (load average about 50), vkcube in
gamescope fell to about 114 fps after five minutes, while the host's encode time stayed flat.
*Done when:* 1440p120 runs for 30 minutes with the actual rate reported to the viewer.

**GAME-4 · Better controllers (L). Built 2026-12-21; tested live with a stand-in DualSense 2026-12-22.** A DualSense on the
Linux viewer becomes a DualSense on the host, made through uhid for the kernel's own driver, with
gyro, touchpad, light bar, battery and, as a DualSense Edge, back paddles (extension 22,
`PAD_DUALSENSE`). `scripts/dualsense.sh` passes on the test PC, where Sunshine's udev rule already
gives access to uhid; without that, install the updated rule. *Left:* Steam itself with a real
DualSense.
*Done when:* Steam Input sees gyro from a DualSense connected to a viewer.

**GAME-5 · Controller support on Mac and Android (S each). Built 2026-12-21, not yet tested with
real controllers.** Both viewers forward up to four controllers while they control the host, with
rumble. A DualSense becomes a DualSense when the host can present one, with gyro, light bar and
battery, and on the Mac its touchpad (the C interface gained `sl_input_pad_*` and
`sl_take_lights`; Android gained `padFeedback`). *Done when:* an Xbox pad and a DualSense work on
both. Android reads a DualSense's touchpad too since 2026-12-22, by taking Android's pointer; with a mouse
connected it does so only while a game has the mouse. *Left:* try each with real controllers.

**GAME-6 · On-screen controls for touch (M). Built 2026-12-22, not yet tried on a real screen.** Virtual sticks
and buttons with editable layouts saved per game, plus gyro aiming from the phone.
*Built:* the iPad, iPhone and Android viewers can draw a controller over the picture, which the host sees as
an Xbox pad. Each control can be moved, resized, hidden or shown. The layout is kept in `games.json` by host and
game. The device's gyro turns the right stick, always or while the left trigger is held. Touches beside the
controls still reach the picture. *Left:* the feel on a real phone and tablet, and the gyro's direction and speed.

**GAME-7 · Automatic mouse capture (M). Built 2026-12-21; the gamescope half tested live.** A game
on a KDE host that hides the pointer now locks the Linux viewer's pointer, which sends relative
motion until the pointer reappears. The host reads this from KWin's cursor metadata, which it used
to drop for a hidden pointer. Games in gamescope get a viewer-drawn pointer (gamescope G5).
The Mac viewer now draws the host's pointer too and does the same, with Escape to let go.
Same as WIN-505. The iPad and Android viewers draw it too since 2026-12-22, and take a mouse or
trackpad, or send a finger's motion as steps when there is none. iPadOS gives the mouse only to an app that
fills the screen. *Left:* a real mouse-look game on KWin with each viewer.

**GAME-8 · Frame pacing choices (M). Built 2026-12-22; measured with the Linux viewer.** Offer
**Lowest latency** and **Smoothest**, and use variable refresh on viewers that support it.
*Done when:* frame-time jitter is measured in both modes.
*Built:* every viewer has the choice. Smoothest has each frame wait as long after its capture as the
slowest of the last few seconds took, 60 ms at most. With 6 ms of network jitter the Linux viewer's
p95 frame-time error went from 16.7 ms to 0, for about 12 ms more delay (`scripts/frame-pacing.sh`).
The Mac, iPad and Android viewers ask a variable-refresh screen for a rate that suits the stream. The
Linux viewer sends each frame as it's ready, so the compositor's own setting decides.
*Left:* the feel and the jitter on real Mac, iPad and Android screens, and on a variable-refresh one.

**GAME-9 · Surround sound (M). Built 2026-12-21; tested on a sealed PipeWire.** Capture and protocol
already carried 5.1 and 7.1. Each viewer now asks for what its speakers have and plays it. When the
PC's own sink has fewer channels, the KDE host makes a temporary surround sink the default for the
stream, played back into the PC's sink downmixed (`surround_sink` in `settings.json`). *Left:* real
5.1 or 7.1 speakers on each viewer, and a game started during a stream (one already running keeps
the channels it opened with).

**GAME-10 · Microphone to the host (M). Built 2026-12-22; tested on a sealed PipeWire.** Voice chat
in games and calls. Needs a virtual microphone on the host, a separate permission and a visible
indicator.
*Built:* the viewer in control turns its microphone on (extension 29, `MICROPHONE`), and the KDE host
makes a PipeWire source with its sound and has it be the default input until it goes off. Each device
needs the new **Microphone** grant, off by default. A notification at the PC, the host page and a mark
in the viewer show that it's on. It goes off when control moves, the PC locks or the stream ends.
*Left:* a real voice chat from each viewer; a program that already records keeps the input it has if
it was told to use that one.

**GAME-11 · HDR (L, blocked).** The encoder path exists, but KWin rejected 10-bit capture
when last tested and gamescope's stream is 8-bit. Recheck on each KWin release with
`scripts/hdr-smoke.sh`, which runs in a hidden KWin. Last checked with KWin 6.8.3 on 2026-12-22: still
refused, and KWin's development source lists no 10-bit capture format either.

**GAME-12 · Per-game profiles (S). Built 2026-12-22; tested live with the Linux viewer.** Remember
resolution, frame rate, bitrate, codec and controller layout for each game.
*Built:* each game in the app list has a settings button in every viewer. The viewer keeps them in
`games.json`, by host and game, and what is left alone stays as for the desktop. The layout swaps
A with B and X with Y, the two sticks, or both.

**GAME-13 · Couch co-op over the network (L). Built 2026-12-22; tested live with virtual
controllers.** Several viewers in one game, each with their own controller and no keyboard or mouse
access.
*Built:* a watcher asks to play, or the viewer in control picks **Let play** (extension 28,
`CO_OP`). Its controllers then reach the PC beside the others', four in all, and rumble goes back
to the right viewer. The Controllers grant no longer needs Control. All viewers and the browser
have it. *Left:* a real game with two people.

---

## DESK: everyday remote desktop

**DESK-1 · Reconnect without losing your place (M). Done 2026-12-21.** After a dropout (a timeout
or reset, not a viewer closing), a KDE host keeps the stream's monitors and curtain for
`reconnect_grace_secs` (90). The same viewer asking for the same layout gets them back with
their windows. Viewers retry for about a minute, view-only. An address change under 6 s
already moves with QUIC and the media probes. `scripts/reconnect-desk.sh` checks a 20-second
outage live. *Left:* streams with an app on their monitor aren't kept; a real Wi-Fi to cellular
move needs a host reachable from both (REACH).

**DESK-2 · Resize the desktop with the window (M). Done 2026-12-21.** `ResizeDisplay` (extension
23) gives a stream's own KDE monitor a new size in place, windows and all, with one custom
mode at most. The Linux and Mac viewers follow their window when asked for "this display's"
or "Fit this window" size. The iPad and Android viewers get "a screen of its own" that turns
with the device. A viewer back from a dropout at another size gets its kept monitor resized.
`scripts/resize-desk.sh` checks it live. *Left:* the iPad and Android resizes are built but
untested on a device; layouts of several monitors and app streams keep their size.

**DESK-3 · Images and formatted text on the clipboard (M). Done 2026-12-21.** The KDE host reads
and writes formatted text and pictures, and offers each copy in every form it has, through
`ext-data-control`. Every viewer sends and copies them: Linux through GTK, the Mac with RTF for
TextEdit, the iPad through the system paste button, Android with a provider that serves the
host's picture to the app that pastes it. The C and Android bindings gain rich calls (JNI ABI 3).
`scripts/clipboard-host.sh` and `scripts/viewer-panel.sh` check the host and Linux viewer live.
*Left:* the iPad and Android are built but untested on a device; the last hop into a Wayland
viewer's own clipboard needs a real click, as before.

**DESK-4 · File transfer everywhere (M). Done 2026-12-21.** The Linux viewer's panel, the Mac's
session popover and Android's session strip send and receive files, as the iPad already did; Linux,
the Mac and the iPad send folders too. Each viewer takes a file dropped on the stream. A transfer
that a dropout interrupts waits: the KDE host keeps a dropped viewer's transfers for 120 s, and the
viewer's next stream with the same host goes on from the last chunk, either way. Client-core's
`FileJob` does it, with C calls and the JNI (ABI 4). A resize no longer stops a transfer.
`scripts/viewer-files.sh` checks the Linux viewer live. *Left:* the Mac, iPad and Android are built
but not yet tried with a host; Android receives single files only; one item per drop.

**DESK-5 · Sharp text mode (M). Done 2026-12-21.** Every viewer offers **Sharp text**, H.264
4:4:4 from a KDE host, where it can decode it: Linux in software, with GTK 4.20 converting the
planes on the GPU (not the Pi); the Mac, iPhone and iPad where VideoToolbox decodes a test
picture; Android where a hardware decoder lists the profile. Each falls back to H.264. The
host's encoder costs about 12 ms of CPU per 1080p frame, so a stream gets at most
3840 × 2160 × 30 pixels a second, and RGB becomes YUV on up to eight threads.
`scripts/sharp-text.sh` checks the host and the Linux viewer live. *Left:* the Mac, iPad and
Android are built but not tried with a host; frame rates on an idle machine; shrinking a window
doesn't raise a capped frame rate again until the next stream.

**DESK-6 · More than one viewer (L). Done 2026-12-21.** A viewer that finds a KDE host busy asks
to watch, and the viewer in control allows or refuses; up to three watch at once. A watcher asks
for control and the viewer in control agrees, or gives it away. When it leaves, the stream goes
on with the first watcher whose device may control. The host encodes once and seals each
viewer's packets under its own key; a resize carries the watchers along. Every viewer, and the
browser's, does it (JNI ABI 5). `scripts/multi-viewer.sh` checks two Linux viewers live. *Left:* the Mac,
iPad and Android are built but not tried with a host; the bitrate follows only the viewer in
control's network, and the host sends to each viewer in turn; a monitor kept after a dropout
(DESK-1) stays keyed to the first viewer; chat shows every viewer as "Viewer"; the old
controller's controllers stay plugged in after a handoff.

**DESK-7 · Multiple monitors in separate windows (L). Done 2026-12-21.** The Linux and Mac viewers
offer a monitor for each of their own screens: the KDE host makes monitors in the same arrangement,
at each screen's size and scale, and sends them as one stream. The viewer opens a window full
screen on each screen and shows that monitor's part of the picture there, with the pointer and
input mapped to it. One decode on Linux feeds every window; the Mac decodes once per window.
`scripts/monitors-desk.sh` checks it live: each tile shows its own monitor's colour, and the
windowed viewer opens one on each output of a hidden two-output KWin. *Left:* one frame rate and
bitrate for all the monitors; H.264 takes only up to 4096 × 2304 in all, so most pairs need HEVC;
monitors of different heights encode the gap beside the shorter one; the Mac is built and checked
but not tried with a host or more than one screen; the iPad, Android and browser viewers don't
offer it.

**DESK-8 · Privacy screen (M). Done 2026-12-22.** Every viewer can ask a KDE host to turn the PC's
own monitors off during a stream, and to block its keyboard and mouse too. The host allows it per
device. Ctrl+Alt+Shift+Esc at the PC ends it, locks the PC and brings the monitors back, from a
thread of its own that waits for neither the stream nor KWin. A viewer that asks for it gets it or no
stream. Killing the host brings the monitors back too. `scripts/privacy-desk.sh` checks it live, in a
hidden KWin. *Left:* blocking the keyboard needs the user in the `input` group
([DESKTOP-ACCESS.md](docs/DESKTOP-ACCESS.md#privacy-screen)), so it, and its way out on a grabbed
keyboard, are not tried on real ones; no real monitor has gone dark yet; the Mac, iPad and Android
viewers are built but not tried with a host.

**DESK-9 · Private audio (S). Done 2026-12-22.** **Play sound on the viewer only, not at this PC** on
the host's page, off at first, makes a silent output the PC's default for the length of a stream. A
privacy screen does this anyway. The host writes down the output it replaced, so after a crash the
next start gives it back. `scripts/surround-sink.sh` and `scripts/privacy-desk.sh` check it on a
sealed PipeWire. *Left:* a program told to use one particular output still plays there; if the silent
output can't be made, the stream goes on without sound and the PC keeps playing; after a crash the
sound goes to the silent output's replacement that PipeWire picks until the host starts again; not yet
heard on a real PC.

**DESK-10 · Keep the host awake (S). Done 2026-12-22.** While a KDE host streams, and while it keeps a
dropped viewer's monitors (DESK-1), Plasma neither sleeps nor locks nor turns the screens off for want
of someone at the PC. The battery and brightness applet names Streetlight as the reason. The hold ends with the host, even when it is killed. *Left:* sleep that someone asks for, or
closing a laptop's lid, still happens; a game kept after its viewer left doesn't hold the PC awake.

**DESK-11 · Type any text (M). Done 2026-12-22.** The on-screen keyboards of the Android, iPhone and
iPad viewers type any text into a KDE host: accents, other scripts, emoji, dictation, and autocorrect's
changes to a word already typed. `TextInput` (extension 26) carries it, and KWin types it through its own
input service, so the PC's keyboard layout doesn't matter. A letter with Ctrl or Alt held still goes as a
key. `scripts/text-desk.sh` checks it live, in a hidden KWin. *Left:* it needs KWin 6.8 and libei 1.6, and
without them phones type US keys as before; programs that run through Xwayland get only the characters on
the PC's layout; so do games in gamescope, from a US keyboard; a Mac host doesn't take text; the Linux and
Mac viewers still send only keys; the phones are built but not tried with a host.

**DESK-12 · Pen and stylus (M). Done 2026-12-22.** While a viewer controls a KDE host, an Apple Pencil on
the iPad or a stylus such as the S Pen on Android draws as a pen: pressure, tilt, hover, the eraser and a
stylus's buttons. `PenInput` (extension 27) carries it, and the host gives the PC a drawing tablet, made at
the first stroke. The iPad's pencil has no eraser end, so a double tap or the Eraser button switches it. In
gamescope a pen is a mouse. *Left:* no real pen and no drawing program has been tried; it isn't offered
while a stream shows all displays at once; the Linux and Mac viewers send no pen.

**DESK-13 · Locked and signed-out computers (XL). Built 2026-12-22, for a KDE host.** A device with **Connect
while locked** (off for every device, needs control) sees the lock screen and types the PC's password there.
Only characters, Shift, Backspace and Enter get through, and after two tries that don't unlock, that device waits 15
minutes. Every other viewer's picture pauses and it is told why. Sound, apps, the clipboard and new files are closed
to everyone while the PC is locked, and if the host can't tell, it counts as locked. The PC locks again when the
device that unlocked it leaves. For a PC that restarts, the user turns on automatic sign-in and the host page's
**Start locked**: Plasma locks as it starts, and the host takes no viewer before it has seen the lock.
*Left:* the outside review (TRUST-5) before it ships; a real lock screen, a real restart and real devices; the disk's
encryption password and the sign-in screen itself can't be reached; Mac and Windows hosts.

**DESK-14 · Phone as trackpad and keyboard (S). Done 2026-12-22.** A saved computer has **Trackpad** in
the Android app, and **Use as trackpad and keyboard** in the iPhone and iPad app (hold the computer, or swipe
right on it). It opens a trackpad with a keyboard, arrows, modifiers and media keys, and no picture or sound. The
device needs the control permission, and is told the PC is busy while another viewer uses it. Leaving
the app disconnects, and coming back connects again. *Left:* moving a real PC's pointer from a phone is not
tried; there are no controllers on this screen; a PC that sleeps can't be woken from it (REACH).

**DESK-15 · Session recording (M). Done 2026-12-21.** The Linux, Mac, iPad and Android viewers have
a Record button (on Linux also Ctrl+Alt+Shift+R and `--record file.mkv`). The shared core saves the
stream it receives, without re-encoding, into a Matroska file: H.264 (4:4:4 too), HEVC or AV1, with
the Opus sound in stereo, 5.1 or 7.1. It starts at a keyframe, waits for the next one after a loss,
and starts a new file when the stream changes size. A file cut off by a crash still plays. While it
records, a red mark with the time shows over the stream. A KDE host shows a notification naming the
viewer for as long as it records, the room's viewer list says "recording", and the host page shows it
too. Files go to Videos on Linux, Movies on the Mac, the app's folder in Files on the iPad, and
Movies/Streetlight on Android. `scripts/record-desk.sh` checks it live. *Left:* the browser viewer
doesn't record; nothing stops a viewer that doesn't say it records, as the stream is already on
its screen; sound is timed by its packets, so it can drift from the picture by up to 150 ms; the
Mac, iPad and Android viewers are not tried with a host.

---

## REACH: connecting from anywhere

**REACH-1 · Wake a sleeping PC (M). Built 2026-12-24; not yet tried on a sleeping PC.** Store the host's network address when paired and offer
**Wake**. The messages exist, including relaying through another host that's awake.
Related: WIN-702.
Every viewer offers **Wake** on a saved PC, directly or through another paired PC. Left: enable Wake-on-LAN on a PC and wake it.

**REACH-2 · Guided VPN setup (S). Done 2026-12-24.** Streaming over Tailscale or WireGuard is the supported
route today. Detect those addresses, try every known route, and set packet size and bitrate
to suit.
The host tells paired viewers all its addresses, a VPN's too, and they try them all. Not yet tried over a real VPN.

**REACH-3 · Direct internet connections (XL).** Connect through home routers without a VPN,
with an optional self-hosted relay that can't read the stream. The current plans rule this
out, so it needs a decision first.

**REACH-4 · Connection test (S). Done 2026-12-24.** Measure speed, loss and delay before streaming, then
recommend settings.
**Test network** on a saved computer, in every viewer.

---

## VIDEO: quality and latency

**VIDEO-1 · Recover without full keyframes (L).** Unrecoverable loss costs a large IDR frame,
which can cause more loss on weak Wi-Fi. Try intra refresh or reference invalidation where
the VA-API driver allows it.
*Done when:* recovery traffic and stall length beat the current loss matrix.

**VIDEO-2 · Adaptive error correction (M). Done 2026-12-24.** The repair percentage is fixed for a stream.
Raise it on lossy links and lower it on clean ones, within the same bitrate budget.
The host sets the repair share from the viewer's feedback when pacing is automatic.

**VIDEO-3 · Automatic pacing (S). Done 2026-12-24.** Users must currently know to set pacing for Wi-Fi. Derive
it from bitrate and measured link behaviour.
Automatic is the standard choice against hosts with `ADAPTIVE_SENDING`.

**VIDEO-4 · Skip a conversion for games (S).** Take NV12 straight from gamescope. Same as G4.
Left: measure on a quiet PC whether the conversion costs anything worth saving. Also, a repeated still picture needs a copy, since gamescope draws into its buffers again.

**VIDEO-5 · Idle desktop savings (S). Done 2026-12-24, but for battery use.** Measure bitrate, GPU and battery use on a still
desktop, then lower the frame rate when nothing changes.
A still picture is repeated once a second (`scripts/still-desk.sh`).

**VIDEO-6 · Quality benchmarks (M).** Compare codecs and rate control with a repeatable test.
Covers the unfinished QVBR and VMAF work in plan.md.

**VIDEO-7 · Faster 4K decode on the Pi (M).** p95 is 10.5–11 ms against an 8 ms target. It
already sustains 4K60, so this is an improvement rather than a blocker.

---

## HOSTS: more computers can share

**HOST-1 · NVIDIA and Intel GPUs (L).** Encoding is VA-API and tested only on AMD. Verify
Intel first, since it also uses VA-API, then add NVENC.

**HOST-2 · Choose the GPU automatically (S). Done 2026-12-24.** The default is fixed to `renderD128`, which
can be the wrong GPU on a laptop or multi-GPU PC.
The host takes the GPU that draws the desktop. Not yet tried on a PC with two that both encode.

**HOST-3 · GNOME, Hyprland and other desktops (L). Games built 2026-12-24.** The portal mode is limited to 1080p30
with no audio, gamepads or app launch. Lift those limits one at a time. gamescope streams
shouldn't need KDE and could come first.
`streetlight-host serve --games` shares games in gamescope and needs no KDE (`scripts/games-only.sh`). Left: the desktop itself through the portal, beyond 1080p30.

**HOST-4 · Windows host (XL).** Opens Streetlight to most gaming PCs. Deferred as DT-402. The
shared desktop service already gives it a starting point.

**HOST-5 · Headless Linux host (L). Games built 2026-12-24.** Stream from a PC with no monitor or signed-in desktop,
starting with games in gamescope.
`serve --games` needs no monitor and no signed-in desktop, only PipeWire and the GPU. Left: starting it at boot (`loginctl enable-linger`) and trying Steam that way.

**HOST-6 · Better Mac host (M).** Verify several monitors and real input, then add virtual
displays if macOS allows it.

## VIEWERS: more screens to watch on

**VIEW-1 · Windows viewer (XL).** Already planned in full in
[backlog-windows.md](backlog-windows.md).

**VIEW-2 · Steam Deck (M). Controller menus built 2026-12-24.** Package the Linux viewer, make it fully usable with a controller,
and launch it from Gaming Mode.
Every menu works with a controller, and L1 + R1 + Select + Start leaves a stream. The Flatpak is what a Deck installs. Left: a real Deck, and Gaming Mode.

**VIEW-3 · Android TV and Google TV (M). First step 2026-12-24.** Adapt the Android app for a remote and controller.
The Android app installs on a TV and has a tile there; its menus follow the D-pad. Left: a layout for a TV, and trying one.

**VIEW-4 · Apple TV (M).** Reuse the iOS core and renderer with a focus-based interface.

**VIEW-5 · Browser viewer (XL).** Useful for quick help sessions. It needs a WebRTC or
WebTransport gateway and will have higher latency.

**VIEW-6 · Several hosts at once (M). Done 2026-12-24 for Linux and the Mac.** Tabs or windows with separate connections. Same as
DT-802.
**New window** and **New Viewer** open another viewer beside the first.

---

## UX: easy to use and understand

**UX-1 · First-run setup (M). Built 2026-12-24.** Check the GPU, input permission, audio, firewall and desktop
support, and explain how to fix each problem.
*Done when:* a new user reaches a first stream without editing a file.
`streetlight-host check` and **This PC's setup** on the host's page. Left: someone new following it on a PC that isn't set up.

**UX-2 · Host tray app (M). Built 2026-12-24; tested on a hidden desktop.** Show who's connected, approve pairing from a notification, and
pause or disconnect. Today that needs a browser page or terminal.
A tray icon, pairing from a notification, pause and disconnect. Left: a look at it in a real Plasma panel.

**UX-3 · One stats overlay (S). Done 2026-12-24.** Show the same numbers on every viewer, plus a plain
explanation such as "Wi-Fi is dropping packets" or "this device can't decode fast enough".
The core writes the lines and the explanation for every viewer (`health.rs`).

**UX-4 · Support bundle (S). Done 2026-12-24.** Export logs and stats from both ends without PINs, keys,
addresses or screen contents.
**Save support file** in the viewers and on the host's page.

**UX-5 · Customizable shortcuts (S). Done 2026-12-24, for the Linux viewer.** Including one to release control that always works.
Ctrl+Alt+Shift+Z always releases control and can't be changed.

**UX-6 · Accessibility and translation (M). Partly.** Full keyboard, controller and screen-reader use.
Move text into translation files before there's much more of it.
The Linux viewer's fields have names for screen readers, and its menus work by keyboard and controller. Left: a run with a real screen reader, and translation, which needs a choice of languages.

## TRUST: security

**TRUST-1 · Safer permissions for new devices (S). Done 2026-12-24.** A device paired with the KDE host gets
view, **control** and audio at once. The shared service defaults to view and audio only.
Ask during pairing instead.
Pairing asks; without an answer a device sees and hears only.

**TRUST-2 · QR pairing (S). Built 2026-12-24; the link tested on a hidden desktop.** Faster than typing a PIN, and it can carry a much stronger
secret than four digits. Keep the PIN as a fallback.
A code on the host's page, for five minutes and one device. Left: scan it with a real phone.

**TRUST-3 · Connection history and alerts (S). Done 2026-12-24.** Record who connected, when and with what
access. Notify the host when a session starts.
**Connection history** on the host's page, and a notification when a stream starts.

**TRUST-4 · Expiring access (S). Done 2026-12-24.** Allow a device for an hour, a day or until revoked.
An hour, a day, a week or until revoked.

**TRUST-5 · Fuzzing and outside review (M). Fuzzing done 2026-12-24; the outside review is to come.** Fuzz every parser that sees network data. Get a
review before REACH-3 or DESK-13 ships.
`crates/proto/tests/fuzz.rs` found three bugs, now fixed. **Connect while locked** and **Start locked** should stay off until the review.

## SHIP: install and update

**SHIP-1 · Linux packages (M). Built 2026-12-24.** Arch/AUR first, then Flatpak for the viewer and packages for
Fedora, Debian and Raspberry Pi OS. Today every install builds from source.
`scripts/{arch,deb,fedora,flatpak}-package.sh` build each in a clean container and install it in another. Left: the Raspberry Pi package (`PI=1`, on an arm64 computer), publishing to the AUR and Flathub, and streaming from an installed package.

**SHIP-2 · Signed mobile and Mac apps (M).** TestFlight, a Play testing track and a notarized
Mac app. Signing accounts and keys are yours to provide.

**SHIP-3 · Versions and updates (S). Versions done 2026-12-24.** Publish releases with notes, show both versions in the
app, and explain which side needs updating when they don't match.
Every viewer shows both versions and says which side to update. [CHANGELOG.md](CHANGELOG.md) has the notes for a first release. Left: publishing one.

**SHIP-4 · Tested hardware list (S). Done 2026-12-24.** Combine the device matrices into one public page that
separates tested, expected and unsupported.
[docs/HARDWARE.md](docs/HARDWARE.md).

**SHIP-5 · Update the README (S). Done 2026-12-24.** It's behind the code. For example, it says the iOS app
hasn't been built, but the device matrix records it running on an iPad.

---

## Decisions to make

1. **What comes first: games or remote desktop?** I'd do games first. That's where low latency
   sets Streetlight apart.
2. **Who is it for?** If it's only for your devices, SHIP and much of UX can wait. If it's for
   other people, they move ahead of most new features.
3. **Should it work over the internet without a VPN?** REACH-3 brings relay costs, abuse
   handling and a larger attack surface. I'd improve the VPN route first.
4. **How does Streetlight relate to xv?** Code comments say xv uses these crates for its own
   host. Decide which features belong in the shared crates and which app ships them, or the
   gap in the table above will keep growing.

## Left out for now

Cloud accounts, hosted game servers, remote printing, VNC/RDP compatibility and hosting from
a phone. Each adds a lot of work without making the core experience better.

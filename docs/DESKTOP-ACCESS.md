# Desktop access on Linux and macOS

Windows is deferred. This covers the Linux WebKit viewer and host management page and the native Mac app. The direct Linux CLI remains a useful diagnostic or explicit view-only connection.

## Connect and reconnect

Discover computers on the LAN or enter a hostname, IP address, or `host:port`. Use a reachable address on a trusted routed network or VPN if discovery is unavailable. Streetlight does not forward router ports. Saved entries are shown most recent first. **Edit saved host** can change the name or endpoint without changing its pinned certificate fingerprint. Discovery matches saved addresses, not host names. If a computer moves, edit its saved address instead of forgetting its trusted identity.

After a timeout or transport reset, the desktop GUI waits 1, 2, 4, then 8 seconds between attempts. Cancel stops the retries. A new connection must prove the same saved identity and already be paired on the host. A successful automatic reconnect begins view-only and never replays input, pairs in the background, or relaunches a Linux app. An explicit disconnect, revocation, or policy change stops the session instead of triggering automatic reconnect.

**Every address.** A KDE host tells a remembered viewer all of its addresses, those of Tailscale or WireGuard too. The viewer tries them all, so a saved computer connects at home and through the VPN without an edit. Streetlight still opens no ports.

**Wake** turns on a saved PC that sleeps or is off. The viewer sends the wake-up packet itself, or asks another saved PC that is on and in the same network. Wake-on-LAN has to be enabled in the PC's firmware and for its network connection, for example `nmcli connection modify <name> 802-3-ethernet.wake-on-lan magic`. It has not been tried on a sleeping PC yet.

**Test network** on a saved computer measures speed, loss and delay for about four seconds and recommends a bitrate.

## Pair with a code

On the host's page, **Pair a phone or tablet** shows a QR code. Choose first whether the device may use the keyboard and mouse, and how long to remember it. Scan it with the device's camera; Streetlight opens there and asks before it pairs. Every viewer also takes the link in place of an address. The code works once, for five minutes, and carries a 128-bit secret and the PC's identity. Whoever has it is let in, so show it to nobody else.

## Tray, notifications and history

`streetlight-host` has a tray icon in Plasma that names who is connected and can disconnect them or pause sharing. When a new device wants to pair, a notification takes its PIN; a device approved there may see and hear, and no more. A notification also says when a stream starts. **Connection history** on the host's page lists who connected, when and with what access.

## Host consent and permissions

Approve the PIN shown in the viewer. Keep **Remember device** checked to authorize the device again in the future, or uncheck it to grant only this connection. A pair-once guest gets view-only access without audio. Denying a prompt does not overwrite another pending request.

Pairing asks whether the device may use the keyboard and mouse, and whether to remember it for an hour, a day, a week or until you revoke it. A device whose time is up is disconnected and has to pair again.

For remembered devices, edit **View**, **Keyboard and mouse**, and **Audio** in the host's paired-device list. Granting control or audio never overrides a denied view. On macOS, input additionally requires macOS Accessibility permission and the host's local **Allow keyboard and mouse control** switch, and is paused while Streetlight or its file picker is active. Changes to view, control, or audio end the old connection. **Disconnect viewer** stops the current connection without forgetting trust. **Revoke** removes the paired device and ends any of its connections. Legacy viewers are subject to the same host checks even though they do not display every permission.

Clipboard, file exchange, and chat each require their own grant and a host that advertises the feature. View-only does not imply access to any of them. The Mac and Linux hosts have separate file send and receive grants for remembered devices. New file grants apply on the next stream, and removing one invalidates that direction without interrupting video. In **Session files**, the host chooses exactly one item to offer or approves an incoming item by choosing its destination folder. Viewer input pauses while the host's local file picker is open. Existing destination items are not replaced.

The Linux host management page is loopback-only and token protected. It uses the desktop's XDG FileChooser portal. If a chooser is unavailable, a terminal on the host can use `streetlight-host files status` to list the current offers, `streetlight-host files offer <path>` to offer an item, or `streetlight-host files approve <id> <folder> [--as <name>]` to approve and optionally rename an incoming item.

On the Mac, sharing starts off. Closing **Share this Mac**, choosing **Stop sharing**, or losing the active unlocked desktop shuts down the host. **Open Streetlight at sign-in** is opt-in and does not start sharing. On Linux, the host runs only after someone explicitly starts the process or enables its user service. **Pause sharing** disconnects viewers and rejects capture and pairing while keeping the local management page available. Stop the host process to release its listeners.

## A locked or restarted PC

This is for KDE hosts (DESK-13). While the PC is locked, no viewer can start or quit apps, use the clipboard, begin a file transfer or hear the PC, whatever its grants. A game already on screen and a transfer already approved go on. If the host can't tell whether the PC is locked, it treats it as locked.

**Connect while locked** is a permission on the host's page, off for every device, and it needs **Control**. A device with it sees the lock screen and can type the PC's password there. Characters, Shift, Backspace and Enter are all that reach the PC. A device without it is told that the PC is locked, can't start a stream, and a stream it already has pauses until the PC is open. Give it only to devices that lock themselves.

- The password goes to Plasma's own lock screen, which checks it. Streetlight doesn't store or log it.
- After two tries that don't unlock the PC, that device waits 15 minutes. You can always unlock at the PC.
- When a device unlocks the PC, the PC shows a notification, and it locks again when the device leaves, once the time to reconnect has passed. **Lock this PC again when the device that unlocked it leaves** turns that off.

**After a restart** nothing can connect until someone is signed in, because the host runs in the desktop. To reach the PC then:

1. Turn on **Start locked** on the host's page. Plasma then locks the desktop as it starts, and the host takes no device before it has seen the lock.
2. Turn on automatic sign-in yourself; the page has the steps for LightDM, SDDM and Plasma Login Manager.
3. Restart once while you are at the PC, and check that it comes up locked.

Automatic sign-in without **Start locked** leaves the PC open to anyone at it, and the page warns about it. A disk's encryption password still has to be typed at the PC, and KWallet may ask for its own.

## Privacy screen

A viewer can ask a KDE host to keep the desktop from showing at the PC (DESK-8). The stream gets a monitor of its own, and the PC's monitors turn off until it ends. Choose it in the viewer: **Privacy screen** in the Linux viewer's settings, in the Mac viewer under **Create a KDE virtual display**, or in the picture menu on the iPad and Android; or `--privacy blank` on the Linux command line. First allow **Privacy screen** for that device on the host's page: it is off for every new device. A stream that can't have the privacy screen doesn't start.

**The way out, at the PC: Ctrl+Alt+Shift+Esc.** It locks the PC, turns its monitors back on and ends the stream. No viewer can start another privacy screen for a minute, or while the PC stays locked. It works without the viewer, the network or the stream. While only the monitors are off, it is an ordinary KDE shortcut, *Streetlight: End the privacy screen*, which System Settings can change. The monitors also come back when the stream ends, when a dropped viewer's 90 seconds run out, and when the host stops.

**Blocking the PC's keyboard and mouse** is a second choice (`--privacy block`). The host has to read those devices to hold them, and Linux doesn't let an ordinary user do that. To allow it, add yourself to the `input` group with `sudo usermod -aG input "$USER"` and sign in again. Every program you run can then read what is typed on the PC, passwords too, so do this only if you need it. Without it, a viewer that asks for the block is told why it can't have it, and nothing goes dark. The PC's power button is never blocked.

**Sound.** A privacy screen also keeps the desktop's sound off the PC's speakers. To have that with every stream, turn on **Play sound on the viewer only, not at this PC** on the host's page (DESK-9). A silent output is the PC's default until the stream ends, then the old one comes back; if the host was killed, it comes back when the host starts again. A program set to play on one particular output still plays there.

## Compatibility

The QUIC handshake negotiates `streetlight/4` for capability and permission messages or falls back to `streetlight/3`. The v3 message discriminants and media packets are unchanged. Host capabilities describe codecs, mirroring, virtual displays, inputs, and audio. A separate grant describes what the viewer may actually use for this session. Unknown optional extension numbers are ignored. The desktop connection setup uses available display modes and a common codec when the saved preference cannot work.

The access tests exercise both ALPN versions, denied view, view-only audio denial, closing an affected connection, rejection of a changed fingerprint, and pair-once access that expires on reconnect. The portable UDP test compares segmented and ordinary sends. The Mac GUI resumed the same paired host in view-only mode after a deliberate control-path timeout in the [loopback smoke test](../clients/macos/Tests/reconnect-smoke.sh). The Linux WebKit frontend builds, and a new Linux receiver also streamed from the legacy-only Mac lab. Physical control on the Mac was intentionally not exercised during the live M2 viewing test.

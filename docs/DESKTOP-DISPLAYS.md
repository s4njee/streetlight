# Desktop displays and viewer controls

Streetlight uses its own protocol. Display selection is optional and uses the
desktop negotiation from E5. A legacy host still gives a legacy single display.
A new host only lists displays after pairing and only to a client allowed to view.
A physical-display switch restarts video and resets remote control state. Input
queued for the old selection is rejected.

## Choose a display

- **macOS viewer:** Connect to start on the host's default display. In **Display
  options**, choose a monitor or **All displays** when the host offers it. On a
  Mac host, the local user selects the default display and can opt in to making
  the other connected screens available. Only approved screens are listed.
- **Linux viewer:** The WebKit launcher lists shareable displays above the app
  tiles. The stream menu's **Return / disconnect** action returns to the picker.
  The same paired connection can then start another display. The CLI accepts
  `streetlight-client HOST --list-displays` and
  `streetlight-client HOST --display ID` or `--display all`.
- **Virtual displays:** Both viewers can request a KWin virtual output and its
  resolution at startup. A new size requires starting a new virtual stream.
  Changing the window, fullscreen or zoom never changes physical monitor settings.
  macOS and the portal path don't implement virtual displays.

If a selected monitor or the layout changes, the host stops the stream rather
than remapping clicks against stale geometry. Reconnect to see the refreshed list.
The all-displays picture follows the host's logical layout. Blank gaps are not
clickable. The all-displays view uses absolute pointer positioning and does not
offer relative pointer lock. Geometry includes logical origin and size, native pixel dimensions in
desktop orientation, and rotation. The ratio of native pixels to logical size
describes display scale.

## Viewer controls

Both viewers offer **Fit to window** and **Actual pixels (1:1)**. Actual pixels
means one encoded video pixel per viewer backing pixel, not one logical UI point
or one native host pixel when the stream is downscaled. Scroll to pan in view-only.
When controlling, hold **Option** on the Mac or **Alt** on Linux to pan without
scrolling the remote application. The Linux CLI can start in this mode with
`--actual-pixels`.

Use the stream menu to enter fullscreen. **Esc** exits fullscreen on the Mac.
**F11** toggles fullscreen on Linux, **Ctrl+Alt+Shift+V** opens its stream menu
even when the gear is hidden, and **Ctrl+Alt+Shift+Q** ends the stream. The Mac uses **Esc** to release control when windowed. Both menus can
send Escape and common shortcuts such as Alt–Tab explicitly. They can't override
shortcuts that the host OS reserves or filters. Keyboard messages use physical key
positions. The host's current keyboard layout decides what character is typed.

Use **Refresh picture** to request a keyframe. Live quality presets change the
adaptive bitrate ceiling without disconnecting. They can't raise it above the
initial request or host configuration.

## Linux portal backend

KWin's native backend remains the default. To try another signed-in Wayland
desktop with the appropriate XDG backend installed, start
`streetlight-host serve --portal`. On connection the host desktop's portal owns
the chooser and permission. The viewer uses the one monitor granted there. The
host opens only the portal-provided PipeWire connection and does not retain a
restore token or fall back to unrestricted capture or input.

This implementation requires a ScreenCast backend that returns monitor geometry
and offers a shared-memory RGB stream. It uses VA-API for video encoding and is
capped at 1920 × 1080 and 30 Hz. It does not share audio, virtual displays,
application launch, touch, gamepad or HDR through the portal. When RemoteDesktop
is available, it can request keyboard and pointer authorization through that
same local portal. If the input interface or grant is absent, it is view-only.
X11 and software encoding are not supported by this adapter.

## E6 verification

| Path | Verified | Not verified |
|---|---|---|
| CachyOS · KWin 6.8.3 · Radeon RX 9070-class (Navi 48) | H.264 captures of both nested outputs and their combined picture, including a rotated 2× output and a black gap. Pixel samples identified both displays. Geometry stayed unchanged while streaming. Removing an output ended the stream and the refreshed list contained the remaining output. | A physical multi-monitor Linux fixture with negative coordinates. Negative origins were exercised in geometry tests. |
| CachyOS · Labwc 0.20.3 · xdg-desktop-portal-wlr 0.8.4 · same Radeon | Portal-approved, view-only ScreenCast. H.264, HEVC and AV1 decoded without errors. Auto selected AV1 on these peers. | Remote input on Labwc. The installed wlr backend does not offer RemoteDesktop. No second compositor with input authorization was available to verify that path. |
| Apple silicon MacBook Pro · native viewer and host | The Mac viewer switched between both KWin displays and the all-displays view on one paired connection. Linux decoded the E6 Mac synthetic host's selected display. AppKit tests covered Retina 1:1, mixed-display geometry, focus, drag, scroll and releasing held input. | A real multi-monitor Mac capture or live Mac input. The running M2 test session was left untouched. |

A windowed Linux viewer rendered 14 px through 28 px test text at 1:1 in the
nested Labwc lab. German XKB layout compilation verified the physical Y/Z and ISO key mappings.
The AppKit responder tests do not post events to the live desktop.

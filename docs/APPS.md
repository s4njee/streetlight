# Apps and stream lifecycle

The host app list supports multiple entries with an ID, label, shell command and
`stop_on_disconnect` policy. Clients select the ID from the app menu. Desktop has
no command. Unknown app IDs are rejected before the current stream is replaced.

```json
{
  "id": "my-game",
  "name": "My game",
  "command": "exec /path/to/game",
  "stop_on_disconnect": true
}
```

Each launch owns a new Unix process group. `stop_on_disconnect: true` sends TERM to
that group when its stream ends, permits up to 500 ms for exit, then sends KILL to
remaining members and reaps the direct child. `false` (the default) leaves it running
and reaps the direct child when it eventually exits. Only the group launched for
this stream is managed. A program that delegates to an existing daemon or escapes
its process group cannot be stopped through that group. The host never kills by
process name or adopts an already-running Steam instance.

## Keeping a game running

A game in gamescope (an app with `"compositor": "gamescope"`, or a Steam game) keeps running for
`game_keepalive_secs` (default 300, set on the host page) after its stream stops, whether the
viewer left or the network dropped. Zero quits it with the stream.

- **Resume:** starting the same app again within that time picks the game up where it was, at the
  size it was started at. A viewer that lost its connection does this by itself when it reconnects,
  and only then: it never starts a game that is no longer running.
- **Quit:** the viewers' app lists and the host page have a **Quit** button for the kept game.
- **Switch:** starting a different game quits the kept one first. The viewers ask before they do.
- The host runs one game at a time. A kept game quits when the host stops, and when its time is up.
- The game's sound still plays on the PC while it is kept, as it does while streaming.
- KWin apps aren't kept: they follow `stop_on_disconnect` as before.

Viewers learn about the kept game through extension 21, `APP_SESSION` ([PROTOCOL.md](PROTOCOL.md)).

## Installed Steam games

The KDE host lists installed Steam games on its own (tools, runtimes and Proton are left out), and
reads the list again at most every five seconds, so a new install shows up without a restart.
Viewers show each game with its banner from Steam's local artwork cache, which the host sends
over the encrypted control connection. A game with no cached banner gets a plain tile.

To leave a game out, untick it under **Game library** on the host page. That stores its ID in
`hidden_apps` in `settings.json`; a hidden game is neither listed, pictured nor startable.

The command receives `STREETLIGHT_OUTPUT` (the exact KWin connector, including
`Virtual-`), `STREETLIGHT_WIDTH` and `STREETLIGHT_HEIGHT`. These describe the stream;
an application still needs to place its window on that output. `/api/status` reports
`app_id`, `app_pid`, and whether the direct child is still running. App command
changes retain the host API's confirmation/token requirements.

## Steam Big Picture on the virtual output

KWin opens new windows on the active screen, which at the start of a stream is the
PC's own. While a stream runs an app with a command, the host loads a KWin script
(`crates/host/src/placement.rs`, through `org.kde.kwin.Scripting` on the session bus)
that sends each new normal window to the stream's output, keeps full screen, and
returns a window that goes full screen on another monitor. It is unloaded when the
stream ends; Desktop streams load nothing. So selecting **Steam Big Picture**
(`steam steam://open/bigpicture`, `stop_on_disconnect: false` for a shared Steam
instance) brings Big Picture, and the games it starts, onto the stream's monitor.

A Big Picture window already open before the stream isn't moved: close it first. A KWin
window rule on the stream's output (System Settings → Window Management → Window
Rules, property **Screen**) still works if you prefer fixed placement; the output's
name (`/api/status.status.output_name`, connector `Virtual-` + name) is stable per
client certificate and display name. The host never edits Plasma's window rules.

## Apps in gamescope

An app can run inside its own headless gamescope instead of on a KWin virtual
output (`docs/GAMESCOPE.md`). The game then sees one display, the stream's size and
refresh rate, and can't open on the PC's monitors:

```json
{
  "id": "vkcube",
  "name": "vkcube (gamescope)",
  "command": "exec vkcube",
  "compositor": "gamescope",
  "gamescope_args": ["--framerate-limit", "60"]
}
```

- `compositor` is `"kwin"` (the default; omitted when saved) or `"gamescope"`. `gamescope_args` go before gamescope's `--`. Changing either through the web API needs the same confirmation as changing a command.
- The host runs `gamescope --backend headless -W <width> -H <height> -r <fps> … -- sh -c '<command>'` in the app's process group, waits up to 10 s for its PipeWire stream, and reads video from it. No KWin output is created and no placement script is loaded. `STREETLIGHT_OUTPUT` is `gamescope`.
- **gamescope apps are kept running for a while when their stream ends**, whatever `stop_on_disconnect` says, then quit. See [Keeping a game running](#keeping-a-game-running).
- **Lutris, Heroic and RetroArch:** their installed games are listed by themselves ([crates/host/src/desktop/library.rs](../crates/host/src/desktop/library.rs)). RetroArch's are those in its playlists, so scan the games there first. Lutris and Heroic also allow one instance: if it's open on the PC, the host asks you to quit it first.
- **Steam:** Steam allows one client per user. If the command starts Steam (`steam …`) while Steam is running on the PC, the host refuses with "quit Steam on the PC first", because Steam would hand the request to the desktop's instance and the game would open there. For a Steam game with Steam open, set its launch options to
  `streetlight-host steam-run %command%` and start it from the viewer's app list ([GAMESCOPE.md](GAMESCOPE.md) section 2B).
- **Input:** gamepads work as usual, through uinput. A headless gamescope can't see the host's uinput keyboard and mice (they'd type into the desktop), so keyboard, mouse and wheel go to **that gamescope's own libei socket** instead, found among its open sockets when it starts. Nothing typed during the stream reaches the desktop.
  - gamescope has no touch input: the **first finger** drives the pointer and the left button (a tap is a click, a drag is a drag); other fingers are ignored.
  - Absolute positions (taps, the iPad's pointer) are mapped to the app's size: `-w`/`-h` from `gamescope_args` if given, else the stream's. Games and Big Picture fill that. A window that doesn't (say an 800×600 one, which gamescope scales up to fit) gets taps in the wrong place; relative mouse motion is fine.
  - gamescope paints no cursor into the stream yet (G5), so the pointer is invisible unless the app draws its own.
  - If a gamescope has no libei socket (a build without libei), keyboard, mouse and touch are dropped, with a warning in the log.
- `/api/status` shows `compositor` (`gamescope` or `kwin`) and `gamescope_node`.

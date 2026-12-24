#!/usr/bin/env bash
# The Linux viewer's app list against `streetlight-host serve` (GAME-1): installed Steam games are
# listed with their banners from Steam's local cache, sent by the host, and a game hidden on the
# host page is neither listed nor pictured. Runs in a hidden KWin with a D-Bus, a PipeWire and a
# network of its own, so it can run beside an installed host. Launches nothing: the viewer reports through
# session chat over a view-only desktop stream, and sends no input.
# Needs KWin, release builds of the host and the webview viewer, and at least two installed Steam games.
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ -z ${SL_APPS_STAGE:-} ]]; then
    H=$(mktemp -d /tmp/slg.XXXX)
    trap 'rm -rf "$H"' EXIT
    mkdir -m700 "$H/run"
    env -u DISPLAY -u WAYLAND_DISPLAY XDG_RUNTIME_DIR="$H/run" SL_APPS_STAGE=sealed SL_APPS_RESULT="$H/result.log" \
        timeout 170 unshare -rnm "$0" > "$H/kwin.log" 2>&1 || true
    cat "$H/result.log" 2>/dev/null || tail -20 "$H/kwin.log"
    grep -qx 'exit 0' "$H/result.log"
    exit
fi
if [[ $SL_APPS_STAGE == sealed ]]; then
    export DBUS_SESSION_BUS_ADDRESS=unix:path=/nonexistent
    pipewire & PW=$!
    trap 'kill $PW $WP 2>/dev/null || true' EXIT
    WP=
    for _ in {1..50}; do [[ -S "$XDG_RUNTIME_DIR/pipewire-0" ]] && break; sleep .1; done
    wireplumber & WP=$!
    env -u DBUS_SESSION_BUS_ADDRESS SL_APPS_STAGE=inside QT_QPA_PLATFORM=wayland KWIN_WAYLAND_NO_PERMISSION_CHECKS=1 \
        dbus-run-session -- kwin_wayland --virtual --socket sl-apps --width 1280 --height 720 \
        --no-kactivities --exit-with-session "$PWD/scripts/viewer-apps.sh"
    exit
fi
exec > "$SL_APPS_RESULT" 2>&1
SL_RUN=$XDG_RUNTIME_DIR SL_DISPLAY="$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY"
ip link set lo up
S=$(mktemp -d /tmp/streetlight-apps.XXXXXXXX)
export XDG_CONFIG_HOME="$S/config" WAYLAND_DISPLAY="$SL_DISPLAY" PIPEWIRE_RUNTIME_DIR="$SL_RUN"
export XDG_RUNTIME_DIR="$S/runtime" RUST_LOG=info NO_COLOR=1
mkdir -m700 "$XDG_RUNTIME_DIR"
# A short path: a Wayland socket's path must fit in 108 bytes.
N=$(mktemp -d /tmp/sl-view.XXXXXX)
mkdir -m700 "$N/run" "$N/config"
HP= CP=
cleanup() {
    echo "exit $?"
    for p in "$CP" "$HP"; do [[ -n $p ]] && { kill "$p" 2>/dev/null || true; wait "$p" 2>/dev/null || true; }; done
    rm -rf "$N"
}
trap cleanup EXIT
echo "Artifacts: $S"
timeout 90 ./target/release/streetlight-host serve > "$S/host.log" 2>&1 & HP=$!
for _ in {1..150}; do [[ -f "$XDG_RUNTIME_DIR/streetlight/token" ]] && break; kill -0 "$HP" || { cat "$S/host.log"; exit 1; }; sleep .1; done
timeout 40 ./target/release/streetlight-client 127.0.0.1 --windowed --no-input --no-audio --dump "$S/video.hevc" --seconds 2 --size 1280x720 --fps 30 > "$S/pair.log" 2>&1 & CP=$!
for _ in {1..100}; do
    pin=$(sed -n 's/.*Pairing PIN: \([0-9]\{4\}\).*/\1/p' "$S/pair.log" | head -1)
    if [[ -n $pin ]] && ./target/release/streetlight-host pair "$pin" --control | grep -q 'PIN accepted'; then break; fi
    kill -0 "$CP"; sleep .1
done
wait "$CP"; CP=
cat > "$S/api.py" <<'PY'
import json, os, sys, time, urllib.request
token = open(sys.argv[1]).read().strip()
def call(method, path, body=None):
    req = urllib.request.Request("http://127.0.0.1:47990" + path, method=method, data=None if body is None else json.dumps(body).encode(),
        headers={"content-type": "application/json", "x-streetlight-token": token})
    with urllib.request.urlopen(req) as r: raw = r.read(); return json.loads(raw) if raw else None
def check(what, ok):
    print(("ok   " if ok else "FAIL ") + what)
    if not ok: sys.exit(1)
PY
# Grant chat and apps, then hide the first game on the host page's list.
hidden=$(python3 - "$XDG_RUNTIME_DIR/streetlight/token" <<PY
exec(open("$S/api.py").read())
dev = call("GET", "/api/status")["clients"][0]
call("PUT", "/api/clients/" + dev["fingerprint"], {**dev["permissions"], "chat": True, "apps": True})
games = call("GET", "/api/library")
if len(games) < 2: print("FAIL the host found fewer than two Steam games", file=sys.stderr); sys.exit(1)
settings = call("GET", "/api/settings")
call("PUT", "/api/settings", {**settings, "hidden_apps": [games[0]["id"]]})
check("the library marks the hidden game", [g["hidden"] for g in call("GET", "/api/library")][:2] == [True, False])
json.dump(games, open("$S/games.json", "w"))
print(games[0]["id"])
PY
)
hidden=${hidden##*$'\n'}
export SL_UI_EVAL='(async () => {
  const sl = streetlight, pause = ms => new Promise(r => setTimeout(r, ms));
  const say = async text => {
    for (let i = 0; i < 12; i++) {
      if (await sl.call("chat", { text }).catch(() => null) !== "RateLimited") return;
      await pause(700);
    }
  };
  setTimeout(() => sl.call("quit"), 45000);
  try {
    const w = await sl.call("connect", { host: "127.0.0.1" });
    if (!w.paired) throw Error("not paired");
    connected = w;
    await showApps();
    const tiles = () => [...document.querySelectorAll(".app-tile")];
    // Pictures arrive one at a time; wait until the count settles.
    let seen = -1;
    for (let i = 0; i < 40; i++) {
      await pause(400);
      const now = tiles().filter(t => t.classList.contains("art")).length;
      if (now === seen && now > 0) break;
      seen = now;
    }
    const report = {
      artwork: w.capabilities.extensions.includes(20),
      tiles: tiles().map(t => ({ id: t.dataset.app, art: t.classList.contains("art") })),
      hidden: await sl.call("appArtwork", { id: "'"$hidden"'" }),
      desktop: await sl.call("appArtwork", { id: "desktop" }),
    };
    await start({ id: "desktop", name: "Desktop" });
    if (document.body.className !== "streaming") throw Error("the page did not start streaming");
    const text = JSON.stringify(report);
    for (let i = 0; i < text.length; i += 1500) await say("apps " + (i + 1500 >= text.length ? "end " : "part ") + text.slice(i, i + 1500));
  } catch (e) { await say("error: " + e.message); }
  setTimeout(() => sl.call("quit"), 1000);
})();'
cat > "$N/viewer.sh" <<SH
#!/usr/bin/env bash
export XDG_CONFIG_HOME="$S/config" RUST_LOG=info NO_COLOR=1
exec timeout 60 "$PWD/target/release/streetlight-client" --windowed --no-input --no-audio > "$S/ui.log" 2>&1
SH
chmod +x "$N/viewer.sh"
env -u DISPLAY -u WAYLAND_DISPLAY XDG_RUNTIME_DIR="$N/run" XDG_CONFIG_HOME="$N/config" QT_QPA_PLATFORM=wayland \
    timeout 75 dbus-run-session -- kwin_wayland --virtual --socket sl-viewer --width 1600 --height 1000 --no-lockscreen \
    --no-global-shortcuts --no-kactivities --exit-with-session "$N/viewer.sh" > "$S/kwin.log" 2>&1 & CP=$!
python3 - "$XDG_RUNTIME_DIR/streetlight/token" "$hidden" <<PY
exec(open("$S/api.py").read())
from pathlib import Path
hidden = sys.argv[2]
room = None
for _ in range(400):
    st = call("GET", "/api/status")["status"]
    if st["streaming"] and st["chat_room"]: room = st["chat_room"]; break
    time.sleep(.1)
check("viewer streaming with a chat room", room is not None)
parts = []
for _ in range(300):
    page = call("POST", "/api/chat", {"room": room, "action": {"Since": 0}})["Page"]
    lines = [m["text"] for m in page if m["author"] == "Viewer"]
    if any(t.startswith("error") for t in lines): check("no errors in the viewer: " + json.dumps(lines), False)
    if any(t.startswith("apps end ") for t in lines): parts = [t.split(" ", 2)[2] for t in lines if t.startswith("apps ")]; break
    time.sleep(.1)
check("the viewer reported its app list", bool(parts))
report = json.loads("".join(parts))
games = json.load(open("$S/games.json"))
ids = [t["id"] for t in report["tiles"]]
check("the host offers pictures", report["artwork"])
check("the desktop comes first", ids[0] == "desktop")
check("the hidden game is not listed", hidden not in ids)
check("every other game is listed", all(g["id"] in ids for g in games[1:]))
check("no picture for the hidden game or the desktop", report["hidden"] is None and report["desktop"] is None)
# Which games should have a banner: the same places the host looks.
def banner(id):
    for cache in [Path.home() / ".local/share/Steam/appcache/librarycache", Path.home() / ".steam/steam/appcache/librarycache"]:
        folder = cache / id
        names = ("header.jpg", "library_header.jpg")
        found = [folder / n for n in names] + [d / n for d in (folder.iterdir() if folder.is_dir() else []) if d.is_dir() for n in names]
        if any(p.is_file() and not p.is_symlink() for p in found + [cache / f"{id}_header.jpg"]): return True
    return False
expected = {g["id"] for g in games[1:] if banner(g["id"].removeprefix("steam:"))}
pictured = {t["id"] for t in report["tiles"] if t["art"]}
print(f"     {len(pictured)} of {len(games) - 1} listed games pictured")
check("the games with a cached banner have pictures, and only they", pictured == expected)
PY
wait "$CP" || true; CP=
grep -q 'bad bridge message' "$S/ui.log" && { echo "FAIL: bridge errors"; exit 1; }
# The hidden desktop has no power service to keep awake.
if grep -E 'WARN|ERROR' "$S/host.log" | grep -v 'PowerManagement'; then echo "FAIL: the host logged warnings"; exit 1; fi
echo "PASS: app list with artwork and hiding in the Linux viewer"

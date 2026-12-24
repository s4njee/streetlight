#!/usr/bin/env bash
# This viewer's settings for one game (GAME-12) against `streetlight-host serve`: the Linux viewer's
# own page opens the game's settings, picks a size, a frame rate and Nintendo buttons, and saves
# them. The game must then stream that way and the desktop as before, and a controller's A must
# reach the game as B. All of it runs in a hidden KWin with a network of its own, beside an installed
# host. Needs KWin, write access to /dev/uinput (packaging/60-streetlight-uinput.rules), python-evdev,
# and release builds of the host and of the viewer with its webview feature.
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ -z ${SL_GSET_STAGE:-} ]]; then
    N=$(mktemp -d /tmp/slg.XXXX)
    S=$(mktemp -d /tmp/streetlight-gset.XXXXXXXX)
    trap 'rm -rf "$N"' EXIT
    mkdir -m700 "$N/run" "$N/config"
    echo "Artifacts: $S"
    env -u DISPLAY -u WAYLAND_DISPLAY -u PULSE_SERVER SL_GSET_STAGE=inside SL_S="$S" XDG_RUNTIME_DIR="$N/run" \
        PIPEWIRE_RUNTIME_DIR="/run/user/$(id -u)" XDG_CONFIG_HOME="$N/config" QT_QPA_PLATFORM=wayland KWIN_WAYLAND_NO_PERMISSION_CHECKS=1 \
        timeout 120 unshare -rnm dbus-run-session -- kwin_wayland --virtual --socket sl-gset --width 1920 --height 1080 \
        --no-kactivities --no-lockscreen --exit-with-session "$PWD/scripts/game-settings.sh" > "$S/kwin.log" 2>&1 || true
    cat "$S/result.log" 2>/dev/null || tail -20 "$S/kwin.log"
    grep -qx PASS "$S/result.log"
    exit
fi
S=$SL_S
exec > "$S/result.log" 2> "$S/script.log"
ip link set lo up
export XDG_CONFIG_HOME="$S/config" RUST_LOG=info NO_COLOR=1
HP= AP= PP= WP=
cleanup() {
    for p in "$WP" "$AP" "$PP" "$HP"; do [[ -n $p ]] && { kill "$p" 2>/dev/null || true; wait "$p" 2>/dev/null || true; }; done
}
trap cleanup EXIT
mkdir -p "$S/config/streetlight"
cat > "$S/config/streetlight/settings.json" <<JSON
{"game_keepalive_secs": 0, "apps": [{"id": "desktop", "name": "Desktop", "command": null}, {"id": "game", "name": "Game", "command": "exec sleep 60"}]}
JSON
timeout 280 ./target/release/streetlight-host serve > "$S/host.log" 2>&1 & HP=$!
for _ in {1..150}; do [[ -f "$XDG_RUNTIME_DIR/streetlight/token" ]] && break; kill -0 "$HP" || { cat "$S/host.log"; exit 1; }; sleep .1; done

export SL_CLIENT_NAME=Desk
timeout 30 ./target/release/streetlight-client 127.0.0.1 --no-audio --no-input --size 1280x720 --fps 30 --dump /dev/null --seconds 2 > "$S/pair.log" 2>&1 & AP=$!
for _ in {1..100}; do
    pin=$(sed -n 's/.*Pairing PIN: \([0-9]\{4\}\).*/\1/p' "$S/pair.log" | head -1)
    if [[ -n $pin ]] && ./target/release/streetlight-host pair "$pin" --control | grep -q 'PIN accepted'; then break; fi
    kill -0 "$AP"; sleep .1
done
wait "$AP"; AP=
cat > "$S/api.py" <<'PY'
import json, sys, time, urllib.request
token = open(sys.argv[1]).read().strip()
def call(method, path, body=None):
    req = urllib.request.Request("http://127.0.0.1:47990" + path, method=method, data=None if body is None else json.dumps(body).encode(),
        headers={"content-type": "application/json", "x-streetlight-token": token})
    with urllib.request.urlopen(req) as r: raw = r.read(); return json.loads(raw) if raw else None
PY
python3 - "$XDG_RUNTIME_DIR/streetlight/token" <<PY
exec(open("$S/api.py").read())
dev = call("GET", "/api/status")["clients"][0]
call("PUT", "/api/clients/" + dev["fingerprint"], {**dev["permissions"], "view": True, "control": True, "gamepad": True, "apps": True, "chat": True})
PY

# The viewer's own page, used as a person would; it reports through session chat.
export SL_UI_EVAL='(async () => {
  const sl = streetlight, pause = ms => new Promise(r => setTimeout(r, ms)), seen = {};
  const until = async (test, what) => { for (let i = 0; i < 60; i++) { const r = test(); if (r) return r; await pause(250); } throw Error("no " + what); };
  setTimeout(() => sl.call("quit"), 45000);
  try {
    const w = await sl.call("connect", { host: "127.0.0.1" });
    connected = { addr: "127.0.0.1", ...w };
    showApps();
    (await until(() => document.querySelector(".gear[title=\"Settings for Game\"]"), "settings button")).click();
    for (const [key, value] of [["size", "1280x720"], ["fps", "30"], ["bitrate_kbps", "20000"], ["pads", "buttons"]]) {
      const box = await until(() => document.querySelector("#game-" + key), key);
      box.value = value; box.dispatchEvent(new Event("change"));
    }
    [...document.querySelectorAll("button")].find(b => b.textContent === "Save").click();
    await until(() => document.querySelector(".app-tile"), "app list");
    seen.kept = await sl.call("gameSettings", { app: "game" });
    seen.game = await sl.call("start", { app: "game" });
    await pause(1500);
    await sl.call("stop"); await pause(1500);
    seen.desktop = await sl.call("start", { app: "desktop" });
  } catch (e) { seen.error = e.message; }
  await pause(500);
  for (let i = 0; i < 8; i++) { if (await sl.call("chat", { text: "SEEN " + JSON.stringify(seen, (k, v) => k === "permissions" ? undefined : v) }).catch(() => null) !== "RateLimited") break; await pause(700); }
  setTimeout(() => sl.call("quit"), 3000);
})();'
mkdir -p "$S/config/streetlight-client"
timeout 60 ./target/release/streetlight-client --windowed --no-input --no-audio > "$S/ui.log" 2>&1 & AP=$!
python3 - "$XDG_RUNTIME_DIR/streetlight/token" > "$S/seen.log" <<PY || true
exec(open("$S/api.py").read())
end = time.monotonic() + 50
while time.monotonic() < end:
    try:
        room = call("GET", "/api/status")["status"]["chat_room"]
        page = call("POST", "/api/chat", {"room": room, "action": {"Since": 0}})["Page"] if room else []
        hit = [m["text"][5:] for m in page if m["text"].startswith("SEEN ")]
        if hit: print(hit[0]); break
    except Exception: pass
    time.sleep(.2)
PY
wait "$AP" || true; AP=
unset SL_UI_EVAL

# A controller that presses A, and what the game's own controller shows
cat > "$S/pads.py" <<'PY'
import time
import evdev
from evdev import AbsInfo, UInput, ecodes as e
stick, trigger, hat = AbsInfo(0, -32768, 32767, 16, 128, 0), AbsInfo(0, 0, 255, 0, 0, 0), AbsInfo(0, -1, 1, 0, 0, 0)
pad = UInput({e.EV_KEY: [e.BTN_SOUTH, e.BTN_EAST, e.BTN_NORTH, e.BTN_WEST, e.BTN_TL, e.BTN_TR, e.BTN_SELECT, e.BTN_START, e.BTN_MODE, e.BTN_THUMBL, e.BTN_THUMBR],
    e.EV_ABS: [(e.ABS_X, stick), (e.ABS_Y, stick), (e.ABS_RX, stick), (e.ABS_RY, stick), (e.ABS_Z, trigger), (e.ABS_RZ, trigger), (e.ABS_HAT0X, hat), (e.ABS_HAT0Y, hat)]},
    name="Settings test pad", vendor=0x045e, product=0x028e, version=0x0110)
print("READY", flush=True)
end, down, host = time.monotonic() + 22, 0, None
while time.monotonic() < end:
    down ^= 1
    pad.write(e.EV_KEY, e.BTN_SOUTH, down); pad.syn()
    time.sleep(.2)
    for path in evdev.list_devices() if host is None else []:
        d = evdev.InputDevice(path)
        if d.name.startswith("Streetlight gamepad "): host = d
    try:
        while host and (ev := host.read_one()):
            if ev.type == e.EV_KEY and ev.value: print("GAME", {e.BTN_SOUTH: "A", e.BTN_EAST: "B"}.get(ev.code, ev.code), flush=True)
    except OSError: host = None
PY
python3 "$S/pads.py" >> "$S/pads.log" 2>&1 & PP=$!
for _ in {1..50}; do grep -q READY "$S/pads.log" && break; kill -0 "$PP"; sleep .1; done
timeout 40 ./target/release/streetlight-client 127.0.0.1 --no-audio --app game --decode-only --seconds 8 > "$S/play.log" 2>&1 || true
echo "PLAYED DESKTOP" >> "$S/pads.log"
timeout 40 ./target/release/streetlight-client 127.0.0.1 --no-audio --size 1280x720 --fps 30 --decode-only --seconds 6 > "$S/desk.log" 2>&1 || true
python3 - "$S" <<'PY'
import json, sys
S, ok = sys.argv[1], True
def check(cond, what):
    global ok
    print(("ok   " if cond else "FAIL ") + what)
    ok = ok and bool(cond)
text = open(f"{S}/seen.log").read().strip()
seen = json.loads(text) if text else {}
print("     " + text)
game, desk = seen.get("game", {}), seen.get("desktop", {})
check(seen.get("kept") == {"size": [1280, 720], "fps": 30, "bitrate_kbps": 20000, "pads": "buttons"}, "the viewer's page keeps what was picked")
check((game.get("width"), game.get("height"), game.get("fps")) == (1280, 720, 30), "the game streams at 720p30")
check(desk and (desk.get("width"), desk.get("height"), desk.get("fps")) == (1920, 1080, 60), "the desktop streams as this viewer's own settings say")
pads = open(f"{S}/pads.log").read()
first, _, second = pads.partition("PLAYED DESKTOP")
check("GAME B" in first and "GAME A" not in first, "the controller's A is the game's B")
check("GAME A" in second and "GAME B" not in second, "and the desktop's A")
print("PASS" if ok else "FAIL")
sys.exit(0 if ok else 1)
PY

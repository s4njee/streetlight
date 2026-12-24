#!/usr/bin/env bash
# Games of Lutris, Heroic and RetroArch (GAME-1) against `streetlight-host serve`: made-up libraries
# in those launchers' own formats, and stand-ins for the launchers that draw vkcube. Each game is
# listed, starts in gamescope through its launcher and shows a picture, and one whose launcher is
# already open is refused. Starts no real game. Runs in under a minute in a hidden KWin, beside an
# installed host. Needs KWin, gamescope, vkcube, and release builds of the host and viewer.
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ -z ${SL_LIB_STAGE:-} ]]; then
    N=$(mktemp -d /tmp/sll.XXXX)
    S=$(mktemp -d /tmp/streetlight-library.XXXXXXXX)
    trap 'rm -rf "$N"' EXIT
    mkdir -m700 "$N/run" "$N/config"
    echo "Artifacts: $S"
    env -u DISPLAY -u WAYLAND_DISPLAY -u PULSE_SERVER SL_LIB_STAGE=inside SL_S="$S" XDG_RUNTIME_DIR="$N/run" \
        PIPEWIRE_RUNTIME_DIR="/run/user/$(id -u)" XDG_CONFIG_HOME="$N/config" QT_QPA_PLATFORM=wayland KWIN_WAYLAND_NO_PERMISSION_CHECKS=1 \
        timeout 110 unshare -rnm dbus-run-session -- kwin_wayland --virtual --socket sl-lib --width 1920 --height 1080 \
        --no-kactivities --no-lockscreen --exit-with-session "$PWD/scripts/game-library.sh" > "$S/kwin.log" 2>&1 || true
    cat "$S/result.log" 2>/dev/null || tail -20 "$S/kwin.log"
    grep -qx PASS "$S/result.log"
    exit
fi
S=$SL_S
exec > "$S/result.log" 2> "$S/script.log"
ip link set lo up
mount -t tmpfs -o mode=1777 tmpfs /tmp/.X11-unix  # gamescope wants one it owns
export XDG_CONFIG_HOME="$S/config" RUST_LOG=info NO_COLOR=1
HP= AP= VP=
cleanup() {
    for p in "$AP" "$VP" "$HP"; do [[ -n $p ]] && { kill "$p" 2>/dev/null || true; wait "$p" 2>/dev/null || true; }; done
}
trap cleanup EXIT
mkdir -p "$S/config/streetlight"
cat > "$S/config/streetlight/settings.json" <<JSON
{"game_keepalive_secs": 0, "apps": [{"id": "desktop", "name": "Desktop", "command": null}]}
JSON
export XDG_DATA_HOME="$S/data" PATH="$S/bin:$PATH"
mkdir -p "$S/bin" "$S/roms"
for name in lutris heroic retroarch; do
    printf '#!/usr/bin/env bash\nprintf "%%s\\n" "%s $*" >> "%s/started.log"\nvkcube & wait\n' "$name" "$S" > "$S/bin/$name"
    chmod +x "$S/bin/$name"
done
touch "$S/roms/core.so" "$S/roms/it's here.gb"
python3 - "$S" <<'PY'
import hashlib, json, os, sqlite3, sys
S = sys.argv[1]
def put(path, data):
    os.makedirs(os.path.dirname(f"{S}/{path}"), exist_ok=True)
    open(f"{S}/{path}", "wb").write(data if isinstance(data, bytes) else json.dumps(data).encode())
picture = b"\xff\xd8\xff\xe0picture"
put("data/lutris/banners/sky-quest.jpg", picture)
db = sqlite3.connect(f"{S}/data/lutris/pga.db")
db.execute("CREATE TABLE games (id INTEGER PRIMARY KEY, name TEXT, slug TEXT, runner TEXT, installed INTEGER)")
db.execute("INSERT INTO games VALUES (3, 'ZZ Sky Quest', 'sky-quest', 'wine', 1)")
db.commit()
cover = "https://cdn.example/quail.jpg"
put("config/heroic/legendaryConfig/legendary/installed.json", {"Quail": {"title": "ZZ Quail", "is_dlc": False}})
put("config/heroic/store_cache/legendary_library.json", {"library": [{"app_name": "Quail", "title": "ZZ Quail", "art_cover": cover}]})
put("config/heroic/images-cache/" + hashlib.sha256(cover.encode()).hexdigest(), picture)
put("config/retroarch/playlists/Nintendo - Game Boy.lpl", {"version": "1.5", "default_core_path": f"{S}/roms/core.so",
    "items": [{"path": f"{S}/roms/it's here.gb", "label": "ZZ Cat", "core_path": "DETECT"}]})
PY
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
call("PUT", "/api/clients/" + dev["fingerprint"], {**dev["permissions"], "view": True, "apps": True})
PY

play() {
    timeout 20 ./target/release/streetlight-client 127.0.0.1 --app "$1" --no-input --no-audio --size 1280x720 --fps 30 --dump "$S/$2.hevc" --seconds 3 > "$S/$2.log" 2>&1 || true
}
ids=$(python3 - "$XDG_RUNTIME_DIR/streetlight/token" <<PY
exec(open("$S/api.py").read())
games = {g["name"]: g["id"] for g in call("GET", "/api/library")}
print(games["ZZ Sky Quest"], games["ZZ Quail"], games["ZZ Cat"])
PY
)
read -r lutris heroic retroarch <<< "$ids"
play "$lutris" lutris; play "$heroic" heroic; play "$retroarch" retroarch
# Lutris is open on the PC already.
cp "$S/started.log" "$S/before.log"
printf '#!/usr/bin/env bash\nsleep 30 & trap "kill $!" EXIT TERM; wait\n' > "$S/open-lutris"; mkdir "$S/open"; mv "$S/open-lutris" "$S/open/lutris"; chmod +x "$S/open/lutris"
"$S/open/lutris" & VP=$!
play "$lutris" refused
python3 - "$S" "$lutris" "$heroic" "$retroarch" <<'PY'
import os, sys
S, ids, ok = sys.argv[1], sys.argv[2:], True
def check(what, good):
    global ok
    ok = ok and good
    print(("ok   " if good else "FAIL ") + what)
started = open(f"{S}/started.log").read().splitlines()
check("each game starts through its launcher", started == ["lutris lutris:rungameid/3", "heroic --no-gui heroic://launch/legendary/Quail",
    f"retroarch -f -L {S}/roms/core.so {S}/roms/it's here.gb"])
for name in ("lutris", "heroic", "retroarch"):
    check(f"{name}'s game sends a picture", os.path.exists(f"{S}/{name}.hevc") and os.path.getsize(f"{S}/{name}.hevc") > 10000)
check("a game whose launcher is open is refused, in words", "quit Lutris on the PC first" in open(f"{S}/refused.log").read())
print("PASS" if ok else "FAIL")
sys.exit(0 if ok else 1)
PY

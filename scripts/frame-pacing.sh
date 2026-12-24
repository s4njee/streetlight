#!/usr/bin/env bash
# How evenly the Linux viewer shows frames (GAME-8), for the lowest latency and at its smoothest,
# against `streetlight-host serve` streaming vkcube. The network between them delays each packet by
# its own time, 8 ms give or take 6. The viewer runs in a second hidden KWin, whose presentation
# times it reports: the script compares how much the time between two frames on screen differs from
# the time between their captures, and what the wait costs. Runs for about a minute, beside an
# installed host. Needs KWin, vkcube, tc, and release builds of the host and viewer.
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ -z ${SL_PACE_STAGE:-} ]]; then
    N=$(mktemp -d /tmp/slp.XXXX)
    S=$(mktemp -d /tmp/streetlight-pace.XXXXXXXX)
    trap 'rm -rf "$N"' EXIT
    mkdir -m700 "$N/run" "$N/config"
    echo "Artifacts: $S"
    env -u DISPLAY -u WAYLAND_DISPLAY -u PULSE_SERVER SL_PACE_STAGE=inside SL_S="$S" XDG_RUNTIME_DIR="$N/run" \
        PIPEWIRE_RUNTIME_DIR="/run/user/$(id -u)" XDG_CONFIG_HOME="$N/config" QT_QPA_PLATFORM=wayland KWIN_WAYLAND_NO_PERMISSION_CHECKS=1 \
        timeout 170 unshare -rnm dbus-run-session -- kwin_wayland --virtual --socket sl-pace --width 1920 --height 1080 \
        --no-kactivities --no-lockscreen --exit-with-session "$PWD/scripts/frame-pacing.sh" > "$S/kwin.log" 2>&1 || true
    cat "$S/result.log" 2>/dev/null || tail -20 "$S/kwin.log"
    grep -qx PASS "$S/result.log"
    exit
fi
S=$SL_S
exec > "$S/result.log" 2> "$S/script.log"
ip link set lo up
export XDG_CONFIG_HOME="$S/config" RUST_LOG=info NO_COLOR=1
HP= AP= VP=
cleanup() {
    for p in "$AP" "$VP" "$HP"; do [[ -n $p ]] && { kill "$p" 2>/dev/null || true; wait "$p" 2>/dev/null || true; }; done
}
trap cleanup EXIT
mkdir -p "$S/config/streetlight"
cat > "$S/config/streetlight/settings.json" <<JSON
{"game_keepalive_secs": 0, "apps": [{"id": "desktop", "name": "Desktop", "command": null}, {"id": "cube", "name": "Cube", "command": "exec vkcube"}]}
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
call("PUT", "/api/clients/" + dev["fingerprint"], {**dev["permissions"], "view": True, "apps": True})
PY

tc qdisc add dev lo root netem delay 8ms 6ms distribution normal limit 20000
mkdir -m700 "$S/run"
view() {
    printf '#!/usr/bin/env bash\nexport XDG_CONFIG_HOME="%s" RUST_LOG=info NO_COLOR=1\nexec timeout 25 "%s" 127.0.0.1 --app cube --no-input --no-audio --size 1280x720 --fps "%s" --pacing "%s" --latency --report json --seconds 14 > "%s" 2>&1\n' \
        "$S/config" "$PWD/target/release/streetlight-client" "$2" "$1" "$S/$1-$2.log" > "$S/view.sh"
    chmod +x "$S/view.sh"
    env -u WAYLAND_DISPLAY XDG_RUNTIME_DIR="$S/run" XDG_CONFIG_HOME="$S/kwin" timeout 30 dbus-run-session -- kwin_wayland --virtual --socket sl-view \
        --width 1280 --height 720 --no-lockscreen --no-global-shortcuts --no-kactivities --exit-with-session "$S/view.sh" > "$S/kwin-view.log" 2>&1 || true
}
for fps in 30 60; do for mode in latency smooth; do view "$mode" "$fps"; done; done
python3 - "$S" <<'PY'
import json, sys
S, ok = sys.argv[1], True
found = {}
for fps in (30, 60):
    for mode in ("latency", "smooth"):
        rows = [json.loads(l[8:]) for l in open(f"{S}/{mode}-{fps}.log") if l.startswith("LATENCY ")][1:]
        if not rows or not rows[-1]["frame_time_error"]["samples"]:
            print(f"FAIL {mode} at {fps}: no presentation times"); ok = False; continue
        mean = lambda k, p: sum(r[k][p] for r in rows) / len(rows)
        found[mode, fps] = (mean("frame_time_error", "p50_ms"), mean("frame_time_error", "p95_ms"), mean("queue_to_present", "p50_ms"))
        print("%7s at %d: frame-time error %5.2f ms median, %5.2f ms p95; decoded to shown %5.2f ms median" % ((mode, fps) + found[mode, fps]))
    if ("latency", fps) in found and ("smooth", fps) in found:
        better = found["smooth", fps][1] < found["latency", fps][1]
        ok = ok and better
        print(("ok   " if better else "FAIL ") + f"smoothest is steadier at {fps} fps")
print("PASS" if ok else "FAIL")
sys.exit(0 if ok else 1)
PY

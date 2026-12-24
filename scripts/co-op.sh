#!/usr/bin/env bash
# Two viewers in one game (GAME-13) against `streetlight-host serve`: Desk controls the stream and
# lets in anyone who asks; Lap watches and asks to play. Each has a virtual Xbox controller of its
# own, which the other can't see. Checks, on the controllers the host makes:
# - Desk's is one and Lap's another, and each shows what its viewer presses
# - Lap's is gone when Lap leaves, and Desk's stays
# All of it runs in a hidden KWin with a network of its own, beside an installed host, and the
# viewers send no keyboard or mouse. Needs KWin, write access to /dev/uinput
# (packaging/60-streetlight-uinput.rules), python-evdev, and release builds of the host and viewer.
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ -z ${SL_COOP_STAGE:-} ]]; then
    N=$(mktemp -d /tmp/slc.XXXX)
    S=$(mktemp -d /tmp/streetlight-coop.XXXXXXXX)
    trap 'rm -rf "$N"' EXIT
    mkdir -m700 "$N/run" "$N/config"
    echo "Artifacts: $S"
    env -u DISPLAY -u WAYLAND_DISPLAY -u PULSE_SERVER SL_COOP_STAGE=inside SL_S="$S" XDG_RUNTIME_DIR="$N/run" \
        PIPEWIRE_RUNTIME_DIR="/run/user/$(id -u)" XDG_CONFIG_HOME="$N/config" QT_QPA_PLATFORM=wayland KWIN_WAYLAND_NO_PERMISSION_CHECKS=1 \
        timeout 120 unshare -rnm dbus-run-session -- kwin_wayland --virtual --socket sl-coop --width 1280 --height 720 \
        --no-kactivities --no-lockscreen --exit-with-session "$PWD/scripts/co-op.sh" > "$S/kwin.log" 2>&1 || true
    cat "$S/result.log" 2>/dev/null || tail -20 "$S/kwin.log"
    grep -qx PASS "$S/result.log"
    exit
fi
S=$SL_S
exec > "$S/result.log" 2> "$S/script.log"
ip link set lo up
export XDG_CONFIG_HOME="$S/config" RUST_LOG=info NO_COLOR=1
HP= AP= BP= PP= WP=
cleanup() {
    for p in "$WP" "$AP" "$BP" "$PP" "$HP"; do [[ -n $p ]] && { kill "$p" 2>/dev/null || true; wait "$p" 2>/dev/null || true; }; done
}
trap cleanup EXIT
timeout 280 ./target/release/streetlight-host serve > "$S/host.log" 2>&1 & HP=$!
for _ in {1..150}; do [[ -f "$XDG_RUNTIME_DIR/streetlight/token" ]] && break; kill -0 "$HP" || { cat "$S/host.log"; exit 1; }; sleep .1; done

# Each viewer is its own device, and sees only its own controller, if it has one.
cat > "$S/only-pad.sh" <<'SH'
set -e
pad=$1; shift
if [[ -n $pad ]]; then
    touch "$SL_PADS/$(basename "$pad").$$"; mount --bind "$pad" "$SL_PADS/$(basename "$pad").$$"
    mount -t tmpfs tmpfs /dev/input
    touch "$pad"; mount --bind "$SL_PADS/$(basename "$pad").$$" "$pad"
fi
exec "$@"
SH
export SL_PADS="$S"
PAD=
viewer() {
    local who=$1; shift
    unshare -rm bash "$S/only-pad.sh" "$PAD" env XDG_CONFIG_HOME="$S/$who" SL_CLIENT_NAME="$who" timeout 60 ./target/release/streetlight-client 127.0.0.1 \
        --no-audio --size 1280x720 --fps 30 "$@"
}
pair() {
    viewer "$1" --no-input --dump /dev/null --seconds 2 > "$S/pair-$1.log" 2>&1 & local p=$!
    for _ in {1..100}; do
        pin=$(sed -n 's/.*Pairing PIN: \([0-9]\{4\}\).*/\1/p' "$S/pair-$1.log" | head -1)
        if [[ -n $pin ]] && ./target/release/streetlight-host pair "$pin" --control | grep -q 'PIN accepted'; then break; fi
        kill -0 "$p"; sleep .1
    done
    wait "$p"
}
pair Desk
sleep 6 # one pairing per address every five seconds
pair Lap
cat > "$S/api.py" <<'PY'
import json, sys, time, urllib.request
token = open(sys.argv[1]).read().strip()
def call(method, path, body=None):
    req = urllib.request.Request("http://127.0.0.1:47990" + path, method=method, data=None if body is None else json.dumps(body).encode(),
        headers={"content-type": "application/json", "x-streetlight-token": token})
    with urllib.request.urlopen(req) as r: raw = r.read(); return json.loads(raw) if raw else None
PY
# Desk may control. Lap may only watch, and use controllers when let in.
python3 - "$XDG_RUNTIME_DIR/streetlight/token" <<PY
exec(open("$S/api.py").read())
for dev in call("GET", "/api/status")["clients"]:
    call("PUT", "/api/clients/" + dev["fingerprint"], {**dev["permissions"], "view": True, "control": dev["name"] == "Desk", "gamepad": True})
PY

# The viewers' controllers: each presses its own button and holds its stick its own way.
cat > "$S/pads.py" <<'PY'
import sys, time
from evdev import AbsInfo, UInput, ecodes as e
stick = AbsInfo(0, -32768, 32767, 16, 128, 0)
trigger = AbsInfo(0, 0, 255, 0, 0, 0)
hat = AbsInfo(0, -1, 1, 0, 0, 0)
caps = {e.EV_KEY: [e.BTN_SOUTH, e.BTN_EAST, e.BTN_NORTH, e.BTN_WEST, e.BTN_TL, e.BTN_TR, e.BTN_SELECT, e.BTN_START, e.BTN_MODE, e.BTN_THUMBL, e.BTN_THUMBR],
    e.EV_ABS: [(e.ABS_X, stick), (e.ABS_Y, stick), (e.ABS_RX, stick), (e.ABS_RY, stick), (e.ABS_Z, trigger), (e.ABS_RZ, trigger), (e.ABS_HAT0X, hat), (e.ABS_HAT0Y, hat)]}
desk, lap = (UInput(caps, name=f"Coop test {who}", vendor=0x045e, product=0x028e, version=0x0110) for who in ("Desk", "Lap"))
time.sleep(1)
print("READY", desk.device.path, lap.device.path, flush=True)
end = time.monotonic() + 45
down = 0
while time.monotonic() < end:
    down ^= 1
    for pad, button, x in ((desk, e.BTN_SOUTH, 20000), (lap, e.BTN_EAST, -20000)):
        pad.write(e.EV_KEY, button, down); pad.write(e.EV_ABS, e.ABS_X, x if down else 0); pad.syn()
    time.sleep(.25)
PY
# What the host's controllers do, until both have gone.
cat > "$S/watch.py" <<'PY'
import select, sys, time
import evdev
end, seen, open_ = time.monotonic() + 45, {}, {}
while time.monotonic() < end:
    for path in evdev.list_devices():
        if path in open_: continue
        try: d = evdev.InputDevice(path)
        except OSError: continue
        if d.name.startswith("Streetlight gamepad "):
            open_[path] = d; print("PAD", d.name[-1], "plugged", flush=True)
        else: d.close()
    if not open_: time.sleep(.05); continue
    for d in select.select(list(open_.values()), [], [], .1)[0]:
        try:
            for ev in d.read():
                what = ("A" if ev.code == evdev.ecodes.BTN_SOUTH else "B" if ev.code == evdev.ecodes.BTN_EAST else None) if ev.type == evdev.ecodes.EV_KEY else \
                    ("right" if ev.value > 9000 else "left" if ev.value < -9000 else None) if ev.type == evdev.ecodes.EV_ABS and ev.code == evdev.ecodes.ABS_X else None
                if what and (d.name, what) not in seen: seen[(d.name, what)] = True; print("PAD", d.name[-1], what, flush=True)
        except OSError:
            del open_[d.path]; print("PAD", d.name[-1], "unplugged", flush=True)
PY
python3 "$S/watch.py" > "$S/watch.log" 2>&1 & WP=$!
python3 "$S/pads.py" > "$S/pads.log" 2>&1 & PP=$!
for _ in {1..50}; do grep -q READY "$S/pads.log" && break; kill -0 "$PP" || { cat "$S/pads.log"; exit 1; }; sleep .1; done
read -r _ desk_pad lap_pad < "$S/pads.log"
PAD=$desk_pad viewer Desk --decode-only --allow-asks --seconds 24 > "$S/desk.log" 2>&1 & AP=$!
sleep 4
PAD=$lap_pad viewer Lap --decode-only --watch --ask-to-play-at 4 --seconds 12 > "$S/lap.log" 2>&1 & BP=$!
wait "$BP" || true; BP=
echo "PAD - Lap has left" >> "$S/watch.log"
wait "$AP" || true; AP=
sleep 1
python3 - "$S" <<'PY'
import sys
S = sys.argv[1]
def log(name): return open(f"{S}/{name}.log").read().splitlines()
ok = True
def check(cond, what):
    global ok
    print(("ok   " if cond else "FAIL ") + what)
    ok = ok and bool(cond)
w = [l.split(" ", 2)[1:] for l in log("watch") if l.startswith("PAD ")]
print("     " + "; ".join(" ".join(x) for x in w))
at = lambda slot, what: next((i for i, x in enumerate(w) if x == [slot, what]), None)
left = at("-", "Lap has left")
check(at("0", "A") is not None and at("0", "right") is not None, "Desk's controller is the PC's first: A, and its stick to the right")
check(at("1", "B") is not None and at("1", "left") is not None, "Lap's is the second: B, and its stick to the left")
check(at("0", "B") is None and at("1", "A") is None, "neither shows the other's buttons")
check(any("asked to play" in l for l in log("lap")) and any("(you)" in l for l in log("lap") if l.startswith("playing")), "Lap asked, and plays")
check(any("allowing" in l and "to play" in l for l in log("desk")), "Desk let it")
gone = [i for i, x in enumerate(w) if x[1] == "unplugged"]
check(at("1", "unplugged") is not None and at("0", "unplugged") is not None and at("1", "unplugged") < at("0", "unplugged"),
      "Lap's controller goes with Lap, and Desk's stays until Desk leaves")
print("PASS" if ok else "FAIL")
sys.exit(0 if ok else 1)
PY

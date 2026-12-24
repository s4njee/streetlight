#!/usr/bin/env bash
# A viewer's DualSense through `streetlight-host serve` to a game (GAME-4). A stand-in controller
# (the host's own uhid DualSense, from examples/fake_dualsense.rs) plays the viewer's: held at A
# and up, left stick half right, turning at 1 rad/s about y, 40% charged. The Linux viewer reads it
# through hidraw and streams vkcube in a headless gamescope. SDL 3, whose DualSense driver reads
# hidraw as Steam Input does, then checks the host's controller:
# - it is a DualSense, with the gyro, accelerometer, buttons, stick and charge the viewer's has
# - a light bar and rumble SDL sets on it, as a game would, reach the viewer's controller
# All of it runs in a hidden KWin with a network of its own, so it can run beside an installed host.
# Nothing reaches the desktop: keyboard and mouse aren't sent, and the touchpads aren't used.
# Needs write access to /dev/uhid (packaging/60-streetlight-uinput.rules), SDL 3, gamescope,
# vkcube and release builds of the host, the viewer and the example:
#   cargo build --release -p streetlight-host -p streetlight-client
#   cargo build --release -p streetlight-host --example fake_dualsense
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ -z ${SL_PADS_STAGE:-} ]]; then
    N=$(mktemp -d /tmp/sld.XXXX)
    S=$(mktemp -d /tmp/streetlight-dualsense.XXXXXXXX)
    trap 'rm -rf "$N"' EXIT
    mkdir -m700 "$N/run" "$N/config"
    echo "Artifacts: $S"
        env -u DISPLAY -u WAYLAND_DISPLAY -u PULSE_SERVER SL_PADS_STAGE=sealed SL_S="$S" XDG_RUNTIME_DIR="$N/run" \
        PIPEWIRE_RUNTIME_DIR="/run/user/$(id -u)" XDG_CONFIG_HOME="$N/config" timeout 180 unshare -rnm "$0" > "$S/kwin.log" 2>&1 || true
    cat "$S/result.log" 2>/dev/null || tail -20 "$S/kwin.log"
    grep -q '^PASS' "$S/result.log"
    exit
fi
if [[ $SL_PADS_STAGE == sealed ]]; then
    mount -t tmpfs -o mode=1777 tmpfs /tmp/.X11-unix
    SL_PADS_STAGE=inside QT_QPA_PLATFORM=wayland KWIN_WAYLAND_NO_PERMISSION_CHECKS=1 \
        dbus-run-session -- kwin_wayland --virtual --socket sl-pads --width 1280 --height 720 \
        --no-kactivities --no-lockscreen --exit-with-session "$PWD/scripts/dualsense.sh"
    exit
fi
S=$SL_S
exec > "$S/result.log" 2> "$S/script.log"
ip link set lo up
export XDG_CONFIG_HOME="$S/config" RUST_LOG=${RUST_LOG:-info} NO_COLOR=1
mkdir -p "$XDG_CONFIG_HOME/streetlight"
cat > "$XDG_CONFIG_HOME/streetlight/settings.json" <<JSON
{"game_keepalive_secs": 0, "apps": [
  {"id": "gs", "name": "Cube in gamescope", "command": "exec vkcube", "compositor": "gamescope"}]}
JSON
HP= FP= CP=
games() { pgrep -f '^gamescope |^vkcube' | sort || true; }
before=$(games)
cleanup() {
    for p in $CP $FP $HP; do kill "$p" 2>/dev/null || true; wait "$p" 2>/dev/null || true; done
    for p in $(comm -13 <(echo "$before") <(games) | grep . || true); do kill "$p" 2>/dev/null || true; done
}
trap cleanup EXIT
fail() { echo "FAIL: $*"; echo "Artifacts: $S"; exit 1; }
ok() { echo "ok   $*"; }
[[ -w /dev/uhid ]] || fail "no write access to /dev/uhid: install packaging/60-streetlight-uinput.rules"
cc scripts/sdl-pads.c -o "$S/sdl-pads" $(pkg-config --cflags --libs sdl3) || fail "build scripts/sdl-pads.c"

rm -f "$XDG_RUNTIME_DIR/streetlight/token"
timeout 170 ./target/release/streetlight-host serve >> "$S/host.log" 2>&1 & HP=$!
for _ in {1..150}; do [[ -f "$XDG_RUNTIME_DIR/streetlight/token" ]] && break; sleep .1; done
TOKEN=$(cat "$XDG_RUNTIME_DIR/streetlight/token")
V=(./target/release/streetlight-client 127.0.0.1 --no-audio)
timeout 40 "${V[@]}" --no-input --dump "$S/pair.hevc" --seconds 2 --size 1280x720 > "$S/pair.log" 2>&1 & CP=$!
for _ in {1..100}; do
    pin=$(sed -n 's/.*Pairing PIN: \([0-9]\{4\}\).*/\1/p' "$S/pair.log" | head -1)
    if [[ -n $pin ]] && ./target/release/streetlight-host pair "$pin" --control | grep -q 'PIN accepted'; then break; fi
    sleep .1
done
wait "$CP" || fail "pairing"; CP=
curl -sf -H "X-Streetlight-Token: $TOKEN" http://127.0.0.1:47990/api/status | python3 -c '
import json, sys, urllib.request
dev = json.load(sys.stdin)["clients"][0]
urllib.request.urlopen(urllib.request.Request("http://127.0.0.1:47990/api/clients/" + dev["fingerprint"], method="PUT",
    data=json.dumps({**dev["permissions"], "apps": True, "gamepad": True}).encode(),
    headers={"content-type": "application/json", "x-streetlight-token": sys.argv[1]}))' "$TOKEN"

./target/release/examples/fake_dualsense 60 > "$S/fake.log" 2>&1 & FP=$!
for _ in {1..50}; do grep -q '^READY' "$S/fake.log" && break; sleep .1; done
grep -q '^READY /dev/hidraw' "$S/fake.log" || fail "the stand-in controller: $(tail -2 "$S/fake.log")"
ok "the stand-in controller is $(sed -n 's/^READY //p' "$S/fake.log")"

# Controllers only: the viewer sends no keyboard or mouse without a window.
timeout 60 "${V[@]}" --app gs --size 1280x720 --decode-only --seconds 40 > "$S/viewer.log" 2>&1 & CP=$!
for _ in {1..150}; do grep -q 'gamepad 0 is a DualSense' "$S/host.log" && break; sleep .1; done
grep -qE 'gamepad 0 is a DualSense \([3-9] devices\)' "$S/host.log" || fail "the host made no DualSense: $(grep -i gamepad "$S/host.log" | tail -2)"
grep -q 'gamepad 0 is a DualSense on /dev/hidraw' "$S/viewer.log" || fail "the viewer didn't read the controller through hidraw"
ok "the viewer reads the controller through hidraw, and the host made a DualSense for it"

host=$(pgrep -P "$HP" -f 'streetlight-host serve' | head -1)
serial=$(printf '02-53-%02x-%02x-00-00' $(( (host >> 8) & 255 )) $(( host & 255 )))
"$S/sdl-pads" 8 "$serial" > "$S/sdl.log" 2>&1 || fail "SDL: $(tail -2 "$S/sdl.log")"
python3 - "$S/sdl.log" "$serial" <<'PY' || fail "what SDL read"
import re, sys
lines = [l for l in open(sys.argv[1]) if l.startswith("PAD " + sys.argv[2])]
if not lines: sys.exit(f"SDL never saw the host's controller {sys.argv[2]}")
l = lines[-1]
print("     SDL:", l.strip())
f = lambda k: [float(v) for v in re.search(k + r"=([-\d.,]+)", l).group(1).split(",")]
i = lambda k: int(re.search(k + r"=(-?\d+)", l).group(1))
checks = {
    "a DualSense (SDL type 6)": '"' in l and l.split('" ')[1].split()[0] == "6",
    "gyro 0,1,0 rad/s": all(abs(a - b) < 0.03 for a, b in zip(f("gyro"), [0, 1, 0])),
    "accelerometer 1 g up": all(abs(a - b) < 0.05 for a, b in zip(f("accel"), [0, 9.80665, 0])),
    "A and up held": i("south") == 1 and i("up") == 1,
    "left stick half right": abs(i("lx") - 16384) < 400,
    "40% charged": 35 <= i("battery") <= 50,
}
for name, good in checks.items(): print(("ok  " if good else "FAIL"), name)
sys.exit(0 if all(checks.values()) else 1)
PY
for _ in {1..40}; do grep -q '^LIGHT 255 0 64' "$S/fake.log" && break; sleep .1; done
grep -q '^LIGHT 255 0 64' "$S/fake.log" || fail "the light bar SDL set never reached the viewer's controller: $(grep LIGHT "$S/fake.log" | tail -2)"
ok "the light bar SDL set reached the viewer's controller"
grep -q '^MOTORS 192 64' "$S/fake.log" || fail "the rumble SDL started never reached the viewer's controller: $(grep MOTORS "$S/fake.log" | tail -2)"
ok "the rumble SDL started reached the viewer's controller"
for _ in {1..30}; do [[ $(grep '^MOTORS' "$S/fake.log" | tail -1) == "MOTORS 0 0" ]] && break; sleep .1; done
[[ $(grep '^MOTORS' "$S/fake.log" | tail -1) == "MOTORS 0 0" ]] || fail "the motors never stopped"
ok "and stopped when SDL's three seconds were up"
kill "$CP" 2>/dev/null || true; wait "$CP" 2>/dev/null || true; CP=
# A hidden KWin takes no input devices, and has no service to keep the PC awake.
if grep -E ' (WARN|ERROR) streetlight' "$S/host.log" | grep -v 'connection lost\|did not discover input device\|may go to sleep during the stream'; then fail "host warnings"; fi
echo "PASS: a viewer's DualSense reaches games with its gyro, and their light bar and rumble come back"

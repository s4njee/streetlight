#!/usr/bin/env bash
# What a still desktop costs (VIDEO-5), and the stream's health (UX-3), against `streetlight-host
# serve`. All of it runs in a hidden KWin with a D-Bus and a PipeWire of its own, in a private
# network namespace, so the real desktop isn't touched. Takes about 40 seconds. Needs kwin_wayland,
# PipeWire, WirePlumber, a GPU, and release builds of the host and the viewer.
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ -z ${SL_STILL_STAGE:-} ]]; then
    N=$(mktemp -d /tmp/sls.XXXX)
    S=$(mktemp -d /tmp/streetlight-still.XXXXXXXX)
    trap 'rm -rf "$N"' EXIT
    mkdir -m700 "$N/run" "$N/config"
    echo "Artifacts: $S"
    export SL_STILL_STAGE=sealed SL_S="$S"
    env -u DISPLAY -u WAYLAND_DISPLAY -u PULSE_SERVER XDG_RUNTIME_DIR="$N/run" PIPEWIRE_RUNTIME_DIR="$N/run" \
        XDG_CONFIG_HOME="$N/config" XDG_STATE_HOME="$N/state" timeout 100 unshare -rnm "$0" > "$S/kwin.log" 2>&1 || true
    cat "$S/result.log" 2>/dev/null || tail -20 "$S/kwin.log"
    grep -qx PASS "$S/result.log"
    exit
fi
if [[ $SL_STILL_STAGE == sealed ]]; then
    mount -t tmpfs none /dev/snd
    export DBUS_SESSION_BUS_ADDRESS=unix:path=/nonexistent
    pipewire > "$SL_S/pipewire.log" 2>&1 & PW=$!
    WP=
    trap 'kill $PW $WP 2>/dev/null || true' EXIT
    for _ in {1..50}; do [[ -S "$XDG_RUNTIME_DIR/pipewire-0" ]] && break; sleep .1; done
    wireplumber > "$SL_S/wireplumber.log" 2>&1 & WP=$!
    env -u DBUS_SESSION_BUS_ADDRESS SL_STILL_STAGE=inside QT_QPA_PLATFORM=wayland KWIN_WAYLAND_NO_PERMISSION_CHECKS=1 \
        dbus-run-session -- kwin_wayland --virtual --socket sl-still --width 1280 --height 720 \
        --no-kactivities --no-lockscreen --exit-with-session "$PWD/scripts/still-desk.sh"
    exit
fi

S=$SL_S
exec > "$S/result.log" 2> "$S/script.log"
ip link set lo up
export RUST_LOG=info NO_COLOR=1
HP= VP=
trap 'kill $VP $HP 2>/dev/null || true' EXIT
XDG_CONFIG_HOME="$S/config" timeout 90 ./target/release/streetlight-host serve > "$S/host.log" 2>&1 & HP=$!
for _ in {1..100}; do [[ -f "$XDG_RUNTIME_DIR/streetlight/token" ]] && break; sleep .1; done
viewer() { # log, seconds
    env XDG_CONFIG_HOME="$S/viewer" SL_CLIENT_NAME=Still timeout 45 ./target/release/streetlight-client 127.0.0.1 \
        --no-input --no-audio --dump /dev/null --size 1280x720 --fps 60 --seconds "$2" --report json > "$S/$1.log" 2>&1 & VP=$!
}
viewer pair 1
for _ in {1..100}; do
    pin=$(sed -n 's/.*Pairing PIN: \([0-9]\{4\}\).*/\1/p' "$S/pair.log" | head -1)
    if [[ -n $pin ]] && ./target/release/streetlight-host pair "$pin" --control | grep -q 'PIN accepted'; then break; fi
    sleep .1
done
wait "$VP" || true
viewer still 24
wait "$VP" || { echo "FAIL the stream"; tail -3 "$S/still.log"; exit 1; }
VP=
grep -o 'using .*' "$S/host.log" | head -1
python3 - "$S/still.log" <<'PY' && echo PASS
import json, sys
reports = [json.loads(line) for line in open(sys.argv[1]) if line.startswith("{")]
last = reports[-1]
at = lambda i: reports[i]["frames"]
early, late = at(4), at(-1) - at(-11)
print(f"{len(reports)} reports: {early} frames in the first 5 s, {late} in the last 10 s, {last['mbps']:.2f} Mbit/s, health {last['health']}")
assert last["frames_lost"] == 0, "lost frames"
assert late <= 13, "a still desktop still sends more than about one frame a second"
assert late >= 8, "too few to tell a still desktop from a dead stream"
assert last["health"]["problem"] is None, last["health"]
PY

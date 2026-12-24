#!/usr/bin/env bash
# The pointer viewers draw over a gamescope stream (GAME-7, gamescope G5), against
# `streetlight-host serve` with vkcube in a headless gamescope: nothing shows on the desktop, and
# the mouse goes only to gamescope. A probe viewer moves the mouse and checks where the host says
# to draw the pointer, that it goes after 3 s at rest, and that neither counts as a game taking the
# mouse. Runs itself in private network and mount namespaces, so it can run beside an installed host.
# Needs a KDE Wayland session, gamescope, vkcube and release builds:
#   cargo build --release -p streetlight-host
#   cargo build --release -p streetlight-client-core --example pointer_probe
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ -z ${SL_IN_NETNS:-} ]]; then
    run=${XDG_RUNTIME_DIR:-/run/user/$(id -u)}
    display=${WAYLAND_DISPLAY:-wayland-0}
    [[ $display == /* ]] || display="$run/$display"
    export SL_IN_NETNS=1 SL_RUN="$run" SL_DISPLAY="$display"
    exec timeout 120 unshare -rnm "$0" "$@"
fi
ip link set lo up
mount -t tmpfs -o mode=1777 tmpfs /tmp/.X11-unix
S=$(mktemp -d /tmp/streetlight-pointer.XXXXXXXX)
export XDG_CONFIG_HOME="$S/config" WAYLAND_DISPLAY="$SL_DISPLAY" PIPEWIRE_RUNTIME_DIR="$SL_RUN"
export XDG_RUNTIME_DIR="$S/runtime" RUST_LOG=${RUST_LOG:-info} NO_COLOR=1
mkdir -m700 "$XDG_RUNTIME_DIR"
mkdir -p "$XDG_CONFIG_HOME/streetlight"
cat > "$XDG_CONFIG_HOME/streetlight/settings.json" <<JSON
{"game_keepalive_secs": 0, "apps": [
  {"id": "gs", "name": "Cube in gamescope", "command": "exec vkcube", "compositor": "gamescope"}]}
JSON
HP= CP=
games() { pgrep -f '^gamescope |^vkcube' | sort || true; }
before=$(games)
cleanup() {
    for p in $CP $HP; do kill "$p" 2>/dev/null || true; wait "$p" 2>/dev/null || true; done
    for p in $(comm -13 <(echo "$before") <(games) | grep . || true); do kill "$p" 2>/dev/null || true; done
}
trap cleanup EXIT
fail() { echo "FAIL: $*"; echo "Artifacts: $S"; exit 1; }
echo "Artifacts: $S"
timeout 110 ./target/release/streetlight-host serve >> "$S/host.log" 2>&1 & HP=$!
for _ in {1..150}; do [[ -f "$XDG_RUNTIME_DIR/streetlight/token" ]] && break; sleep .1; done
TOKEN=$(cat "$XDG_RUNTIME_DIR/streetlight/token")
P=(./target/release/examples/pointer_probe 127.0.0.1 "$S/viewer" gs)
timeout 30 "${P[@]}" > "$S/pair.log" 2>&1 & CP=$!
for _ in {1..100}; do
    pin=$(sed -n 's/^Pairing PIN: \([0-9]\{4\}\)$/\1/p' "$S/pair.log" | head -1)
    if [[ -n $pin ]] && ./target/release/streetlight-host pair "$pin" --control | grep -q 'PIN accepted'; then break; fi
    sleep .1
done
wait "$CP" || fail "pairing: $(tail -2 "$S/pair.log")"; CP=
curl -sf -H "X-Streetlight-Token: $TOKEN" http://127.0.0.1:47990/api/status | python3 -c '
import json, sys, urllib.request
dev = json.load(sys.stdin)["clients"][0]
urllib.request.urlopen(urllib.request.Request("http://127.0.0.1:47990/api/clients/" + dev["fingerprint"], method="PUT",
    data=json.dumps({**dev["permissions"], "apps": True, "control": True}).encode(),
    headers={"content-type": "application/json", "x-streetlight-token": sys.argv[1]}))' "$TOKEN"
timeout 60 "${P[@]}" 2>&1 | tee "$S/probe.log" & CP=$!
wait "$CP" || true; CP=
grep -q '^PASS$' "$S/probe.log" || fail "the probe: $(grep -v '^ok' "$S/probe.log" | tail -3)"
grep -q 'keyboard, mouse and touch go to gamescope' "$S/host.log" || fail "the mouse never went to gamescope"
echo "PASS"

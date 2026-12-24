#!/usr/bin/env bash
# Games outlive their stream (GAME-2), against `streetlight-host serve` with one gamescope app,
# vkcube, in a headless gamescope: nothing shows on the desktop and no real game starts.
# - a viewer killed mid-stream (a dropout) leaves the game running, reported as kept
# - starting it again resumes the same gamescope, at the size it was started at
# - Quit on the host page ends it, and a kept game nobody comes back for quits on time
# Runs itself in private network and mount namespaces, so it can run beside an installed host.
# Needs a KDE Wayland session, gamescope, vkcube and release builds of the host and viewer.
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ -z ${SL_IN_NETNS:-} ]]; then
    run=${XDG_RUNTIME_DIR:-/run/user/$(id -u)}
    display=${WAYLAND_DISPLAY:-wayland-0}
    [[ $display == /* ]] || display="$run/$display"
    export SL_IN_NETNS=1 SL_RUN="$run" SL_DISPLAY="$display"
    exec timeout 240 unshare -rnm "$0" "$@"
fi
ip link set lo up
# gamescope's Xwayland wants an X socket directory owned by us: give it a private one.
mount -t tmpfs -o mode=1777 tmpfs /tmp/.X11-unix
S=$(mktemp -d /tmp/streetlight-games.XXXXXXXX)
export XDG_CONFIG_HOME="$S/config" WAYLAND_DISPLAY="$SL_DISPLAY" PIPEWIRE_RUNTIME_DIR="$SL_RUN"
export XDG_RUNTIME_DIR="$S/runtime" RUST_LOG=info NO_COLOR=1
mkdir -m700 "$XDG_RUNTIME_DIR"
mkdir -p "$XDG_CONFIG_HOME/streetlight"
KEEP=12
cat > "$XDG_CONFIG_HOME/streetlight/settings.json" <<JSON
{"game_keepalive_secs": $KEEP, "apps": [
  {"id": "desktop", "name": "Desktop", "command": null},
  {"id": "cube", "name": "Cube", "command": "exec vkcube", "compositor": "gamescope"}]}
JSON
HP= CP=
before=$(pgrep -f '^gamescope ' | sort || true)
ours() { comm -13 <(echo "$before") <(pgrep -f '^gamescope ' | sort || true) | grep . || true; }
cleanup() {
    for p in "$CP" "$HP"; do [[ -n $p ]] && { kill "$p" 2>/dev/null || true; wait "$p" 2>/dev/null || true; }; done
    # Only gamescopes this test started.
    for p in $(ours); do kill "$p" 2>/dev/null || true; done
}
trap cleanup EXIT
fail() { echo "FAIL $*"; tail -20 "$S/host.log"; exit 1; }
ok() { echo "ok   $*"; }
echo "Artifacts: $S"
timeout 220 ./target/release/streetlight-host serve > "$S/host.log" 2>&1 & HP=$!
for _ in {1..150}; do [[ -f "$XDG_RUNTIME_DIR/streetlight/token" ]] && break; kill -0 "$HP" || { cat "$S/host.log"; exit 1; }; sleep .1; done
TOKEN=$(cat "$XDG_RUNTIME_DIR/streetlight/token")
api() { curl -sf -H "X-Streetlight-Token: $TOKEN" -H 'content-type: application/json' "$@"; }
status() { api http://127.0.0.1:47990/api/status; }
kept() { status | python3 -c 'import json,sys; k=json.load(sys.stdin)["status"]["kept_game"]; print(k["id"] if k else "")'; }
streaming() { status | python3 -c 'import json,sys; print(json.load(sys.stdin)["status"]["streaming"])'; }
viewer=(./target/release/streetlight-client 127.0.0.1 --windowed --no-input --no-audio)
timeout 40 ./target/release/streetlight-client 127.0.0.1 --windowed --no-input --no-audio --dump "$S/pair.hevc" --seconds 2 --size 1280x720 > "$S/pair.log" 2>&1 & CP=$!
for _ in {1..100}; do
    pin=$(sed -n 's/.*Pairing PIN: \([0-9]\{4\}\).*/\1/p' "$S/pair.log" | head -1)
    if [[ -n $pin ]] && ./target/release/streetlight-host pair "$pin" --control | grep -q 'PIN accepted'; then break; fi
    kill -0 "$CP"; sleep .1
done
wait "$CP"; CP=
status | python3 -c '
import json, sys, urllib.request
dev = json.load(sys.stdin)["clients"][0]
req = urllib.request.Request("http://127.0.0.1:47990/api/clients/" + dev["fingerprint"], method="PUT",
    data=json.dumps({**dev["permissions"], "apps": True}).encode(),
    headers={"content-type": "application/json", "x-streetlight-token": sys.argv[1]})
urllib.request.urlopen(req)' "$TOKEN"

# 1. A dropout: the viewer is killed mid-stream and never says goodbye.
timeout 60 "${viewer[@]}" --app cube --size 1280x720 --dump "$S/first.hevc" --seconds 40 > "$S/first.log" 2>&1 & CP=$!
for _ in {1..150}; do [[ $(streaming) == True ]] && break; sleep .1; done
[[ $(streaming) == True ]] || fail "the game stream did not start"
sleep 3
game=$(ours)
[[ -n $game ]] || fail "no gamescope of ours is running"
kill -9 "$CP"; wait "$CP" 2>/dev/null || true; CP=
for _ in {1..300}; do [[ $(streaming) == False ]] && break; sleep .1; done
[[ $(streaming) == False ]] || fail "the host never noticed the viewer was gone"
[[ $(kept) == cube ]] || fail "the game was not kept after the dropout"
[[ $(ours) == "$game" ]] || fail "gamescope did not survive the dropout"
ok "a dropped viewer leaves the game running and kept"

# 2. Coming back, even asking for another size, resumes the same gamescope at its own size.
timeout 30 "${viewer[@]}" --app cube --size 1920x1080 --dump "$S/second.hevc" --seconds 3 > "$S/second.log" 2>&1 || fail "the resume failed: $(tail -3 "$S/second.log")"
grep -q 'resuming the kept game' "$S/host.log" || fail "the host did not resume"
[[ $(ours) == "$game" ]] || fail "resuming started a new gamescope"
grep 'capture started' "$S/host.log" | tail -1 | grep -q 'width: 1280, height: 720' || fail "the resumed stream is not at the game's size"
[[ -s $S/second.hevc ]] || fail "no video after resuming"
ok "the same game resumes, at 1280x720"
[[ $(kept) == cube ]] || fail "the game was not kept after a normal stop"

# 3. Quit on the host page.
api -X POST -d '{"id":"cube"}' http://127.0.0.1:47990/api/game/quit || fail "quit failed"
for _ in {1..50}; do [[ -z $(ours) ]] && break; sleep .1; done
[[ -z $(ours) ]] || fail "gamescope still runs after Quit"
[[ -z $(kept) ]] || fail "the host still reports the game after Quit"
ok "Quit ends the game"

# 4. Nobody comes back: it quits after the keep time.
timeout 30 "${viewer[@]}" --app cube --size 1280x720 --dump "$S/third.hevc" --seconds 2 > "$S/third.log" 2>&1 || fail "the third start failed"
[[ $(kept) == cube && -n $(ours) ]] || fail "the game was not kept"
sleep $((KEEP + 2))
[[ -z $(ours) && -z $(kept) ]] || fail "the kept game outlived its keep time"
grep -q 'nobody came back' "$S/host.log" || fail "no expiry in the log"
ok "an unclaimed game quits after ${KEEP} s"
# The host's own warnings: gamescope's and the GPU driver's are theirs.

# 5. The host stopping takes its games with it, kept or not.
timeout 30 "${viewer[@]}" --app cube --size 1280x720 --dump "$S/fourth.hevc" --seconds 2 > "$S/fourth.log" 2>&1 || fail "the fourth start failed"
[[ $(kept) == cube && -n $(ours) ]] || fail "the game was not kept"
kill -TERM "$HP"; wait "$HP" 2>/dev/null || true; HP=
for _ in {1..50}; do [[ -z $(ours) ]] && break; sleep .1; done
[[ -z $(ours) ]] || fail "gamescope outlived the host"
ok "stopping the host quits a kept game"
if grep -E '^[0-9T:.-]+Z +(WARN|ERROR) ' "$S/host.log"; then fail "the host logged warnings"; fi
echo "PASS: games outlive their stream and resume"

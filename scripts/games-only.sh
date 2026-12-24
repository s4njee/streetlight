#!/usr/bin/env bash
# `streetlight-host serve --games` with no desktop at all: no Wayland, no X and no session bus, only
# PipeWire and the GPU (HOST-3, HOST-5). A viewer streams vkcube, and is refused a desktop. Takes
# about 15 seconds. Needs what hidden-desktop.sh needs, gamescope, vkcube and release builds.
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ -z ${SL_HIDDEN:-} ]]; then exec ./scripts/hidden-desktop.sh --seconds 100 ./scripts/games-only.sh; fi
S=$(mktemp -d /tmp/streetlight-games-only.XXXXXXXX)
# gamescope's Xwayland wants an X socket directory owned by us: give it a private one.
mount -t tmpfs -o mode=1777 tmpfs /tmp/.X11-unix
unset WAYLAND_DISPLAY DISPLAY XDG_CURRENT_DESKTOP XDG_SESSION_TYPE
export DBUS_SESSION_BUS_ADDRESS=unix:path=/nonexistent XDG_CONFIG_HOME="$S/config" RUST_LOG=info NO_COLOR=1
mkdir -p "$XDG_CONFIG_HOME/streetlight"
cat > "$XDG_CONFIG_HOME/streetlight/settings.json" <<'JSON'
{"game_keepalive_secs": 0, "apps": [
  {"id": "desktop", "name": "Desktop", "command": null},
  {"id": "calc", "name": "Calculator", "command": "exec kcalc"},
  {"id": "cube", "name": "Cube", "command": "exec vkcube", "compositor": "gamescope"}]}
JSON
HP= CP=
trap 'for p in $CP $HP; do kill $p 2>/dev/null || true; wait $p 2>/dev/null || true; done' EXIT
fail() { echo "FAIL $*"; tail -20 "$S/host.log"; exit 1; }
echo "Artifacts: $S"
timeout 90 ./target/release/streetlight-host serve --games > "$S/host.log" 2>&1 & HP=$!
for _ in {1..150}; do [[ -f "$XDG_RUNTIME_DIR/streetlight/token" ]] && break; kill -0 "$HP" || fail "the host did not start"; sleep .1; done
TOKEN=$(cat "$XDG_RUNTIME_DIR/streetlight/token")
api() { curl -sf -H "X-Streetlight-Token: $TOKEN" -H 'content-type: application/json' "$@"; }
link=$(api http://127.0.0.1:47990/api/invite -d '{"control": true}' | python3 -c 'import json, re, sys; print(re.sub("&a=[^&]*", "", json.load(sys.stdin)["link"]) + "&a=127.0.0.1:47800")')
viewer=(timeout 30 ./target/release/streetlight-client --no-input --no-audio --size 1280x720)
"${viewer[@]}" "$link" --dump "$S/desk.hevc" --seconds 2 > "$S/desk.log" 2>&1 && fail "it streamed a desktop"
grep -qi 'games only' "$S/desk.log" || fail "the refusal doesn't say why: $(tail -3 "$S/desk.log")"
echo "ok   it starts without a desktop, pairs, and says that it has none"
api http://127.0.0.1:47990/api/status | python3 -c '
import json, sys, urllib.request
dev = json.load(sys.stdin)["clients"][0]
req = urllib.request.Request("http://127.0.0.1:47990/api/clients/" + dev["fingerprint"], method="PUT",
    data=json.dumps({**dev["permissions"], "apps": True}).encode(),
    headers={"content-type": "application/json", "x-streetlight-token": sys.argv[1]})
urllib.request.urlopen(req)' "$TOKEN"
"${viewer[@]}" 127.0.0.1 --app calc --dump "$S/calc.hevc" --seconds 2 > "$S/calc.log" 2>&1 && fail "it started a desktop app"
echo "ok   an app for the desktop doesn't start"
"${viewer[@]}" 127.0.0.1 --app cube --dump "$S/cube.hevc" --seconds 5 --report json > "$S/cube.log" 2>&1 || fail "no game: $(tail -5 "$S/cube.log")"
frames=$(ffprobe -v error -count_packets -show_entries stream=nb_read_packets -of csv=p=0 "$S/cube.hevc" | head -1 | tr -dc 0-9)
[[ ${frames:-0} -gt 150 ]] || fail "only ${frames:-0} frames of the game"
echo "ok   a game streams: $frames frames in 5 seconds"
echo PASS

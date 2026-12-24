#!/usr/bin/env bash
# What a still desktop costs (VIDEO-5), and the stream's health (UX-3), against `streetlight-host
# serve` on a hidden desktop. Takes about 40 seconds. Needs what hidden-desktop.sh needs, and release
# builds of the host and the viewer.
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ -z ${SL_HIDDEN:-} ]]; then exec ./scripts/hidden-desktop.sh --seconds 100 ./scripts/still-desk.sh; fi
S=$(mktemp -d /tmp/streetlight-still.XXXXXXXX)
echo "Artifacts: $S"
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

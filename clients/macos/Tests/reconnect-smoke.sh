#!/usr/bin/env bash
# Native GUI reconnect test on loopback only. Does not capture real displays or send input.
set -euo pipefail
cd "$(dirname "$0")/.."
checks="${1:-$PWD/build/viewer-checks}"
lab=$(mktemp -d "${TMPDIR:-/tmp}/streetlight-reconnect.XXXXXX")
pin=$(jot -r 1 1000 9999)
pids=()
cleanup() { if ((${#pids[@]})); then kill "${pids[@]}" 2>/dev/null || true; fi; }
trap cleanup EXIT
wait_for() {
    local pattern=$1 log=$2 max=$3 pid=$4
    for ((i=0; i<max; i++)); do
        if grep -Fq "$pattern" "$log"; then return 0; fi
        if ! kill -0 "$pid" 2>/dev/null; then break; fi
        sleep 0.1
    done
    printf 'Missing %s in %s\n' "$pattern" "$log" >&2
    return 1
}
STREETLIGHT_TEST_PIN="$pin" "$checks" --host-fixture 48990 48991 "$lab/host" > "$lab/host.log" 2>&1 &
server=$!; pids+=("$server")
wait_for 'ready control=' "$lab/host.log" 60 "$server"
STREETLIGHT_DATA_DIR="$lab/viewer" STREETLIGHT_TEST_PIN="$pin" "$checks" --lan 127.0.0.1:48990 > "$lab/pair.log" 2>&1
python3 Tests/control-drop.py 48992 48990 "$lab/drop" > "$lab/proxy.log" 2>&1 &
pids+=("$!")
sleep .3
STREETLIGHT_DATA_DIR="$lab/viewer" "$checks" --gui-reconnect-smoke 127.0.0.1:48992 > "$lab/viewer.log" 2>&1 &
viewer=$!; pids+=("$viewer")
wait_for 'READY FOR CONTROL-PATH DROP' "$lab/viewer.log" 125 "$viewer"
touch "$lab/drop"
wait_for 'DROP OBSERVED' "$lab/viewer.log" 140 "$viewer"
mv "$lab/drop" "$lab/drop-observed"
wait "$viewer"
cat "$lab/viewer.log"
printf 'Reconnect evidence: %s\n' "$lab"

#!/usr/bin/env bash
# Reconnect without losing your place (DESK-1), against `streetlight-host serve` on a KWin virtual
# monitor that no real screen shows.
# - a viewer that drops out (killed, so the host sees a timeout rather than a close) and comes back
#   20 s later at the same size gets the same monitor, with the window it left there
# - a viewer that doesn't come back: its monitor goes when the grace time ends
# - a viewer that comes back at another refresh rate gets a new monitor, and the kept one goes (one
#   back at another size gets the kept one resized: scripts/resize-desk.sh)
# The window is mpv showing magenta, full screen on the stream's monitor, killed before that monitor
# can go so it never lands on a real screen. Runs itself in private network and mount namespaces,
# so it can run beside an installed host. Needs a KDE Wayland session with kscreen-doctor, mpv,
# ffmpeg and release builds of the host and viewer.
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ -z ${SL_IN_NETNS:-} ]]; then
    run=${XDG_RUNTIME_DIR:-/run/user/$(id -u)}
    display=${WAYLAND_DISPLAY:-wayland-0}
    [[ $display == /* ]] || display="$run/$display"
    export SL_IN_NETNS=1 SL_RUN="$run" SL_DISPLAY="$display"
    exec timeout 400 unshare -rnm "$0" "$@"
fi
ip link set lo up
S=$(mktemp -d /tmp/streetlight-desk.XXXXXXXX)
export XDG_CONFIG_HOME="$S/config" WAYLAND_DISPLAY="$SL_DISPLAY" PIPEWIRE_RUNTIME_DIR="$SL_RUN"
export XDG_RUNTIME_DIR="$S/runtime" RUST_LOG=${RUST_LOG:-info} NO_COLOR=1
mkdir -m700 "$XDG_RUNTIME_DIR"
mkdir -p "$XDG_CONFIG_HOME/streetlight"
GRACE=30
cat > "$XDG_CONFIG_HOME/streetlight/settings.json" <<JSON
{"reconnect_grace_secs": $GRACE, "apps": [{"id": "desktop", "name": "Desktop", "command": null}]}
JSON
HP= MP= CP=
cleanup() {
    # mpv first, while its monitor is still there.
    [[ -n $MP ]] && { kill "$MP" 2>/dev/null || true; wait "$MP" 2>/dev/null || true; }
    [[ -n $CP ]] && { kill -9 "$CP" 2>/dev/null || true; wait "$CP" 2>/dev/null || true; }
    [[ -n $HP ]] && { kill "$HP" 2>/dev/null || true; wait "$HP" 2>/dev/null || true; }
}
trap cleanup EXIT
fail() { echo "FAIL: $*"; echo "Artifacts: $S"; exit 1; }
echo "Artifacts: $S"

timeout 380 ./target/release/streetlight-host serve > "$S/host.log" 2>&1 & HP=$!
for _ in {1..150}; do [[ -f "$XDG_RUNTIME_DIR/streetlight/token" ]] && break; sleep .1; done
V=(./target/release/streetlight-client 127.0.0.1 --windowed --no-input --no-audio --fps 60)
timeout 40 "${V[@]}" --dump "$S/pair.hevc" --seconds 2 --size 1280x720 > "$S/pair.log" 2>&1 & CP=$!
for _ in {1..100}; do
    pin=$(sed -n 's/.*Pairing PIN: \([0-9]\{4\}\).*/\1/p' "$S/pair.log" | head -1)
    if [[ -n $pin ]] && ./target/release/streetlight-host pair "$pin" --control | grep -q 'PIN accepted'; then break; fi
    sleep .1
done
wait "$CP" || fail "pairing"; CP=

output() {
    python3 -c 'import json,urllib.request; s=json.load(urllib.request.urlopen("http://127.0.0.1:47990/api/status"))["status"]; print(s["output_name"] or "" if s["streaming"] else "")'
}
monitor_exists() { kscreen-doctor -o 2>/dev/null | sed 's/\x1b\[[0-9;]*m//g' | grep -q "Virtual-$1 "; }
monitor_gone() { ! monitor_exists "$1"; }
kept_at_least() { [[ $(grep -c "keeping its monitors and windows" "$S/host.log" || true) -ge $1 ]]; }
await() { # await <what> <seconds> <command...>
    local what=$1 tries=$(( $2 * 10 )); shift 2
    for _ in $(seq "$tries"); do "$@" && return 0; sleep .1; done
    fail "$what"
}
logged() { grep -q "$1" "$S/host.log"; }
# The viewer, streaming at `size` into `dump` until killed or done after `seconds`.
view() { timeout $(( $3 + 20 )) "${V[@]}" --size "$1" --dump "$2" --seconds "$3" > "$2.log" 2>&1 & CP=$!; }
streaming() { [[ -n "$(output)" ]]; }
# Kills the viewer itself (not `timeout`), as a network that goes away would leave it: no goodbye.
drop_out() {
    local viewer; viewer=$(pgrep -P "$CP" -f streetlight-client | head -1)
    kill -9 "${viewer:-$CP}"; wait "$CP" 2>/dev/null || true; CP=
}
# Whether frames `from` to `to` of `dump` (Python slice indices: negative from the end) are all
# magenta: "yes" or "no". The dump has no timestamps, so frames go by count.
magenta() {
    ffmpeg -v error -i "$1" -vf scale=32:18 -fps_mode passthrough -f rawvideo -pix_fmt rgb24 - 2>/dev/null |
        python3 -c '
import sys
size = 32 * 18 * 3
data = sys.stdin.buffer.read()
frames = [data[i:i + size] for i in range(0, len(data) - size + 1, size)][int(sys.argv[1]):int(sys.argv[2])]
def pink(frame):
    px = [frame[i:i + 3] for i in range(0, len(frame), 3)]
    return sum(1 for r, g, b in px if r > 200 and g < 60 and b > 200) > 0.9 * len(px)
print("yes" if len(frames) >= 10 and all(pink(f) for f in frames) else "no")' "$2" "$3"
}

echo "== a 20 s dropout, back at the same size"
view 1280x720 "$S/before.hevc" 120
await "the first stream" 15 streaming
first=$(output)
timeout 200 mpv --focus-on=never --really-quiet --no-audio --fs --fs-screen-name="$first" --screen-name="$first" \
    'av://lavfi:color=c=0xff00ff:size=1280x720:rate=30' > "$S/mpv.log" 2>&1 & MP=$!
sleep 4
drop_out
gone_at=$(date +%s)
[[ $(magenta "$S/before.hevc" -30 -1) == yes ]] || fail "the window never showed on the stream's monitor"
echo "ok   the window is on the stream's monitor ($first)"
await "the host keeping the monitor" 12 logged "keeping its monitors and windows"
monitor_exists "$first" || fail "the monitor went with the stream"
echo "ok   the host saw the dropout and kept the monitor"
sleep $(( 20 - ($(date +%s) - gone_at) ))
view 1280x720 "$S/after.hevc" 6
await "the stream after the dropout" 15 streaming
[[ $(output) == "$first" ]] || fail "a new monitor ($(output)) instead of the kept one ($first)"
logged "the viewer is back" || fail "the host didn't say it gave the monitor back"
sleep 3
[[ $(magenta "$S/after.hevc" 10 40) == yes ]] || fail "the window wasn't on the monitor after the dropout"
echo "ok   back after $(( $(date +%s) - gone_at - 3 )) s to the same monitor, with the window still on it"
kill "$MP"; wait "$MP" 2>/dev/null || true; MP=
wait "$CP" || fail "the stream after the dropout"; CP=
await "the monitor gone after a stream that ended" 5 monitor_gone "$first"
echo "ok   a stream that ends normally takes its monitor with it"

echo "== a viewer that doesn't come back"
view 1280x720 "$S/lost.hevc" 120
await "the stream" 15 streaming
lost=$(output)
sleep 2
drop_out
await "the host keeping the monitor" 12 kept_at_least 2
monitor_exists "$lost" || fail "the monitor went with the stream"
sleep $(( GRACE - 3 ))
monitor_exists "$lost" || fail "the monitor went before the grace time"
await "the monitor let go after $GRACE s" 15 logged "its viewer did not come back"
await "the monitor gone" 5 monitor_gone "$lost"
echo "ok   kept for $GRACE s, then gone"

echo "== back at another refresh rate"
view 1280x720 "$S/sixty.hevc" 120
await "the stream" 15 streaming
sixty=$(output)
sleep 2
drop_out
await "the host keeping the monitor" 12 kept_at_least 3
timeout 30 "${V[@]}" --fps 30 --size 1280x720 --dump "$S/thirty.hevc" --seconds 4 > "$S/thirty.hevc.log" 2>&1 & CP=$!
await "the 30 fps stream" 15 streaming
[[ $(output) != "$sixty" ]] || fail "the kept monitor was reused at another refresh rate"
monitor_exists "$sixty" && fail "the kept monitor stayed beside the new one"
wait "$CP" || fail "the 30 fps stream"; CP=
echo "ok   another refresh rate gets a new monitor, and the kept one goes"

if grep -E ' (WARN|ERROR) streetlight' "$S/host.log" | grep -v 'connection lost\|timed out'; then fail "host warnings"; fi
echo "PASS: kept through a 20 s dropout, let go after $GRACE s or for another refresh rate"

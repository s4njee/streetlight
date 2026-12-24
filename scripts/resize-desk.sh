#!/usr/bin/env bash
# Resize the desktop with the window (DESK-2), against `streetlight-host serve` on a KWin virtual
# monitor that no real screen shows.
# - a stream asks for 1920x1080, then 720x1280 (a tablet turned), then its first 1280x720: the same
#   monitor each time, with the window on it filling it, and one custom mode at most in KWin
# - a viewer that drops out and comes back at another size gets its kept monitor, resized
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
    exec timeout 300 unshare -rnm "$0" "$@"
fi
ip link set lo up
S=$(mktemp -d /tmp/streetlight-resize.XXXXXXXX)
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

timeout 280 ./target/release/streetlight-host serve > "$S/host.log" 2>&1 & HP=$!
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

# The sizes of the frames of `dump` in order, one "WxH" a line, with how many: "N WxH".
frame_sizes() {
    ffmpeg -v info -i "$1" -vf showinfo -f null - 2>&1 | sed -n 's/.* s:\([0-9]*x[0-9]*\) .*/\1/p' | uniq -c | awk '{print $1, $2}'
}
modes_on() { python3 - "$1" <<'PY'
import subprocess, re, sys
out = re.sub(r"\x1b\[[0-9;]*m", "", subprocess.run(["kscreen-doctor", "-o"], capture_output=True, text=True).stdout)
block = out.split("Virtual-" + sys.argv[1] + " ", 1)[1].split("Output:", 1)[0]
custom = block.split("Custom modes:", 1)[1].split("Geometry", 1)[0]
size = re.search(r"Geometry: \S+ (\d+x\d+)", block)
print(len(re.findall(r"^\s+\d+:", custom, re.M)), size and size.group(1))
PY
}
saved_modes() {
    python3 -c '
import json, os
d = json.load(open(os.path.expanduser("~/.config/kwinoutputconfig.json")))
print(sum(len(o.get("customModes") or []) for sec in d if sec.get("name") == "outputs" for o in sec["data"]
          if o.get("connectorName", "").startswith("Virtual-streetlight")))'
}
[[ $(saved_modes) -eq 0 ]] || fail "KWin already has custom modes saved for virtual monitors"

echo "== a window resized, then a tablet turned, then back"
timeout 60 "${V[@]}" --size 1280x720 --dump "$S/resize.hevc" --seconds 16 \
    --resize 1920x1080@4 --resize 720x1280@8 --resize 1280x720@12 > "$S/resize.log" 2>&1 & CP=$!
await "the stream" 15 streaming
first=$(output)
timeout 100 mpv --focus-on=never --really-quiet --no-audio --keepaspect=no --fs --fs-screen-name="$first" --screen-name="$first" \
    'av://lavfi:color=c=0xff00ff:size=640x360:rate=30' > "$S/mpv.log" 2>&1 & MP=$!
resized() { grep -q "^resized: $1@" "$S/resize.log"; }
await "1920x1080" 10 resized 1920x1080
[[ $(output) == "$first" ]] || fail "a new monitor ($(output)) instead of resizing $first"
read -r custom size < <(modes_on "$first")
[[ $size == 1920x1080 && $custom -eq 1 ]] || fail "after 1920x1080 the monitor is $size with $custom custom modes"
echo "ok   1920x1080: the same monitor, one custom mode"
await "720x1280" 10 resized 720x1280
read -r custom size < <(modes_on "$first")
[[ $size == 720x1280 && $custom -eq 1 ]] || fail "after 720x1280 the monitor is $size with $custom custom modes"
echo "ok   720x1280: turned, and the old mode gone"
await "1280x720" 10 resized 1280x720
read -r custom size < <(modes_on "$first")
[[ $size == 1280x720 && $custom -eq 0 ]] || fail "back at 1280x720 the monitor is $size with $custom custom modes"
echo "ok   1280x720: its own mode again, no custom ones"
sleep 1
kill "$MP"; wait "$MP" 2>/dev/null || true; MP=
wait "$CP" || fail "the resized stream: $(tail -3 "$S/resize.log")"; CP=
grep -q "stopped:" "$S/resize.log" && fail "the stream stopped: $(grep stopped: "$S/resize.log")"
frame_sizes "$S/resize.hevc" > "$S/sizes.txt"
python3 - "$S/sizes.txt" <<'PY' || fail "frame sizes: $(tr '\n' ' ' < "$S/sizes.txt")"
import sys
runs = [line.split() for line in open(sys.argv[1])]
sizes = [size for _, size in runs]
assert sizes == ["1280x720", "1920x1080", "720x1280", "1280x720"], sizes
assert all(int(n) >= 20 for n, _ in runs), runs
PY
echo "ok   the picture came at each size in turn: $(awk '{printf "%s %s frames, ", $2, $1}' "$S/sizes.txt")"
# mpv went full screen at 1280x720; KWin keeps a full-screen window fitted to its monitor. The
# middle of each size: mpv starts after the first frames and is closed before the last.
for run in 1 2 3 4; do
    from=$(awk -v run=$run 'NR < run {s += $1} NR == run {s += int($1 / 2) - 10} END {print s}' "$S/sizes.txt")
    [[ $(magenta "$S/resize.hevc" "$from" "$(( from + 20 ))") == yes ]] ||
        fail "the window wasn't filling the monitor at the end of $(sed -n "${run}p" "$S/sizes.txt")"
done
echo "ok   the window stayed on the monitor and filled it at every size"
await "the monitor gone" 5 monitor_gone "$first"

echo "== back from a dropout at another size"
view 1280x720 "$S/before.hevc" 120
await "the stream" 15 streaming
lost=$(output)
sleep 2
drop_out
await "the host keeping the monitor" 12 logged "keeping its monitors and windows"
view 720x1280 "$S/after.hevc" 5
await "the stream after the dropout" 15 streaming
[[ $(output) == "$lost" ]] || fail "a new monitor ($(output)) instead of the kept one, resized"
logged "the viewer is back" || fail "the host didn't give the kept monitor back"
read -r custom size < <(modes_on "$lost")
[[ $size == 720x1280 ]] || fail "the kept monitor is $size"
wait "$CP" || fail "the stream after the dropout"; CP=
grep -q '^stream: 720x1280@' "$S/after.hevc.log" || fail "the stream after the dropout: $(grep stream: "$S/after.hevc.log")"
echo "ok   the kept monitor, turned to 720x1280"
await "the monitor gone" 5 monitor_gone "$lost"

[[ $(saved_modes) -eq 0 ]] || fail "KWin still has $(saved_modes) custom mode(s) saved for virtual monitors"
echo "ok   KWin's saved settings for virtual monitors hold no custom modes"
if grep -E ' (WARN|ERROR) streetlight' "$S/host.log" | grep -v 'connection lost\|timed out'; then fail "host warnings"; fi
echo "PASS: one monitor resized in place, windows and all, and after a dropout"

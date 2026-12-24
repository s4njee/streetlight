#!/usr/bin/env bash
# A monitor of the host's for each of the viewer's (DESK-7), against `streetlight-host serve`.
# First without a window: the viewer asks for two layouts of monitors, the host makes them, and mpv
# paints each a colour of its own; the viewer decodes Sharp text to RGB and reads each monitor's
# tile of the frame. Then the real viewer, in a hidden KWin of two outputs, opens a window full
# screen on each. Runs itself in a private network namespace beside an installed host, and the
# viewers send no input. It saves no picture. Needs a KDE Wayland session with mpv and
# kscreen-doctor, and release builds of the host and the viewer.
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ -z ${SL_IN_NETNS:-} ]]; then
    run=${XDG_RUNTIME_DIR:-/run/user/$(id -u)}
    display=${WAYLAND_DISPLAY:-wayland-0}
    [[ $display == /* ]] || display="$run/$display"
    export SL_IN_NETNS=1 SL_RUN="$run" SL_DISPLAY="$display"
    timeout 300 unshare -rn "$0" "$@"
    exit
fi
ip link set lo up
S=$(mktemp -d /tmp/streetlight-monitors.XXXXXXXX)
# A short path: a Wayland socket's path must fit in 108 bytes.
N=$(mktemp -d /tmp/slm.XXXX)
export WAYLAND_DISPLAY="$SL_DISPLAY" PIPEWIRE_RUNTIME_DIR="$SL_RUN"
export XDG_CONFIG_HOME="$S/config" XDG_RUNTIME_DIR="$S/runtime" RUST_LOG=info NO_COLOR=1
mkdir -m700 "$XDG_RUNTIME_DIR" "$N/run" "$N/config"
HP= VP= M0= M1= CP=
cleanup() {
    for p in "$CP" "$M0" "$M1" "$VP" "$HP"; do [[ -n $p ]] && { kill "$p" 2>/dev/null || true; wait "$p" 2>/dev/null || true; }; done
    rm -rf "$N"
}
trap cleanup EXIT
echo "Artifacts: $S"
timeout 280 ./target/release/streetlight-host serve > "$S/host.log" 2>&1 & HP=$!
for _ in {1..150}; do [[ -f "$XDG_RUNTIME_DIR/streetlight/token" ]] && break; kill -0 "$HP" || { cat "$S/host.log"; exit 1; }; sleep .1; done

viewer() {
    env XDG_CONFIG_HOME="$S/viewer" SL_CLIENT_NAME=Desk timeout 60 ./target/release/streetlight-client 127.0.0.1 \
        --no-input --no-audio "$@"
}
viewer --dump /dev/null --seconds 2 --size 1280x720 > "$S/pair.log" 2>&1 & VP=$!
for _ in {1..100}; do
    pin=$(sed -n 's/.*Pairing PIN: \([0-9]\{4\}\).*/\1/p' "$S/pair.log" | head -1)
    if [[ -n $pin ]] && ./target/release/streetlight-host pair "$pin" --control | grep -q 'PIN accepted'; then break; fi
    kill -0 "$VP"; sleep .1
done
wait "$VP"; VP=

# The host's monitors for this stream, in order: Virtual-streetlight-<epoch>-<index>
monitors() {
    timeout 10 kscreen-doctor -j 2>>"$S/kscreen.log" | python3 -c '
import json, re, sys
outputs = json.load(sys.stdin)["outputs"]
print([(o["name"], o.get("enabled")) for o in outputs], file=open(sys.argv[1], "a"))
names = [o["name"] for o in outputs if o.get("enabled", True) and re.fullmatch(r"Virtual-streetlight-[0-9a-f]+-\d+", o["name"])]
print(" ".join(sorted(names, key=lambda n: int(n.rsplit("-", 1)[1]))))' "$S/outputs.log"
}
paint() { # output, colour
    timeout 40 mpv --focus-on=never --really-quiet --no-audio --keepaspect=no --fs --fs-screen-name="$1" --screen-name="$1" \
        "av://lavfi:color=c=$2:s=640x360:r=30" > /dev/null 2>&1 &
}
scene() { # name, layout
    viewer --layout "$2" --codec sharp --fps 30 --decode-only --report json --seconds 12 > "$S/$1.log" 2>&1 & VP=$!
    local names=""
    for _ in {1..100}; do names=$(monitors); [[ $(wc -w <<< "$names") -ge 2 ]] && break; sleep .1; done
    echo "$names" > "$S/$1-monitors.txt"
    read -r first second _ <<< "$names"
    paint "$first" 0xd02020; M0=$!
    paint "$second" 0x2040e0; M1=$!
    wait "$VP" || true; VP=
    kill "$M0" "$M1" 2>/dev/null || true; wait "$M0" "$M1" 2>/dev/null || true; M0= M1=
    sleep 2
}
scene side "1280x720+0+0,1280x720+1280+0"
scene lower "1280x720+0+0,1024x768+1280+120"

# The real viewer in a hidden KWin of two outputs side by side: a window on each.
cat > "$N/viewer.sh" <<SH
#!/usr/bin/env bash
export XDG_CONFIG_HOME="$S/viewer" SL_CLIENT_NAME=Desk RUST_LOG=info NO_COLOR=1
exec timeout 40 "$PWD/target/release/streetlight-client" 127.0.0.1 --monitors --no-input --no-audio --fps 30 --seconds 12 > "$S/windows.log" 2>&1
SH
chmod +x "$N/viewer.sh"
env -u DISPLAY -u WAYLAND_DISPLAY XDG_RUNTIME_DIR="$N/run" XDG_CONFIG_HOME="$N/config" QT_QPA_PLATFORM=wayland \
    timeout 60 dbus-run-session -- kwin_wayland --virtual --socket sl-monitors --output-count 2 --width 1280 --height 720 --no-lockscreen \
    --no-global-shortcuts --no-kactivities --exit-with-session "$N/viewer.sh" > "$S/kwin.log" 2>&1 & CP=$!
names=""
for _ in {1..150}; do names=$(monitors); [[ $(wc -w <<< "$names") -ge 2 ]] && break; sleep .1; done
echo "$names" > "$S/windows-monitors.txt"
read -r first second _ <<< "$names"
if [[ -n ${second:-} ]]; then
    for screen in "$first" "$second"; do
        timeout 40 mpv --focus-on=never --really-quiet --no-audio --keepaspect=no --fs --fs-screen-name="$screen" --screen-name="$screen" \
            "av://lavfi:testsrc2=size=1280x720:rate=30,scroll=v=0.003" > /dev/null 2>&1 &
        if [[ -z $M0 ]]; then M0=$!; else M1=$!; fi
    done
fi
wait "$CP" || true; CP=
kill $M0 $M1 2>/dev/null || true; wait $M0 $M1 2>/dev/null || true; M0= M1=

python3 - "$S" <<'PY'
import json, sys
S = sys.argv[1]
def log(name): return open(f"{S}/{name}.log").read().splitlines()
ok = True
def check(cond, what):
    global ok
    print(("ok   " if cond else "FAIL ") + what)
    ok = ok and cond
def near(colour, want):
    rgb = [int(colour[i:i + 2], 16) for i in (1, 3, 5)]
    return all(abs(a - b) <= 24 for a, b in zip(rgb, want))
RED, BLUE = (0xd0, 0x20, 0x20), (0x20, 0x40, 0xe0)
for scene, size, tiles in (("side", "2560x720", "1280x720+0+0 1280x720+1280+0"), ("lower", "2304x888", "1280x720+0+0 1024x768+1280+120")):
    lines = log(scene)
    stream = next((l for l in lines if l.startswith("stream: ")), "")
    check(stream.startswith(f"stream: {size}@"), f"{scene}: one frame of both monitors: {stream.removeprefix('stream: ') or 'none'}")
    check(f"tiles: {tiles}" in lines, f"{scene}: each monitor's tile: {tiles}")
    names = open(f"{S}/{scene}-monitors.txt").read().split()
    check(len(names) == 2, f"{scene}: the host made two monitors ({' '.join(names)})")
    colours = [l.split()[1:] for l in lines if l.startswith("tiles: #")]
    late = colours[len(colours) // 2:]
    check(bool(late) and all(len(c) == 2 and near(c[0], RED) and near(c[1], BLUE) for c in late),
          f"{scene}: each tile shows its own monitor: {' '.join(late[-1]) if late else 'no frames'}")
    reports = [json.loads(l) for l in lines if l.startswith("{")]
    check(bool(reports) and reports[-1]["frames_decoded"] > 0 and reports[-1]["decode_errors"] == 0,
          f"{scene}: {reports[-1]['frames_decoded'] if reports else 0} frames decoded, {reports[-1]['decode_errors'] if reports else '?'} errors")
lines = log("windows")
stream = next((l for l in lines if l.startswith("stream: ")), "")
check(stream.startswith("stream: 2560x720@"), f"windows: the viewer's two outputs as one frame: {stream.removeprefix('stream: ') or 'none'}")
windows = next((l for l in lines if l.startswith("windows: ")), "")
check(windows.count("1280x720+") == 2 and "+1280+0" in windows, f"windows: a window on each output: {windows.removeprefix('windows: ') or 'none'}")
opened = [l for l in lines if "a window for the host's monitor" in l]
check(len(opened) == 1, "windows: one more window opened, beside the main one")
fps = [float(l.split()[1]) for l in lines if l.startswith("fps ")]
check(len(fps) >= 6 and sum(fps[3:]) / len(fps[3:]) > 20, f"windows: frames shown, {sum(fps[3:]) / max(len(fps[3:]), 1):.1f} a second")
check(len(open(f"{S}/windows-monitors.txt").read().split()) == 2, "windows: the host made a monitor for each output")
print("PASS" if ok else "FAIL")
sys.exit(0 if ok else 1)
PY

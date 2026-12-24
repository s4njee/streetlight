#!/usr/bin/env bash
# Sharp text (DESK-5) against `streetlight-host serve`: the CLI viewer asks for H.264 4:4:4 at three
# sizes and decodes it on the CPU, while mpv scrolls a test picture full screen on the stream's own
# virtual monitor so every frame changes. Reports the frame rate the host gives each size, frames
# decoded, decode errors and the host's CPU use. Then the windowed viewer, in a nested KWin of its
# own, shows Sharp text, with GTK converting its 4:4:4 planes where GTK is 4.20 or newer. Runs itself in a private network namespace beside
# an installed host, and the viewer sends no input. It saves no picture. Needs a KDE Wayland session
# with mpv, and release builds of the host and the viewer.
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ -z ${SL_IN_NETNS:-} ]]; then
    run=${XDG_RUNTIME_DIR:-/run/user/$(id -u)}
    display=${WAYLAND_DISPLAY:-wayland-0}
    [[ $display == /* ]] || display="$run/$display"
    export SL_IN_NETNS=1 SL_RUN="$run" SL_DISPLAY="$display"
    timeout 200 unshare -rn "$0" "$@"
    exit
fi
ip link set lo up
S=$(mktemp -d /tmp/streetlight-sharp.XXXXXXXX)
export XDG_CONFIG_HOME="$S/config" WAYLAND_DISPLAY="$SL_DISPLAY" PIPEWIRE_RUNTIME_DIR="$SL_RUN"
export XDG_RUNTIME_DIR="$S/runtime" RUST_LOG=info NO_COLOR=1
mkdir -m700 "$XDG_RUNTIME_DIR"
# A short path: a Wayland socket's path must fit in 108 bytes.
N=$(mktemp -d /tmp/sl-view.XXXXXX)
mkdir -m700 "$N/run" "$N/config"
export SL_VIEWER_DISPLAY="$N/run/sl-viewer"
HP= CP= MP=
cleanup() {
    # mpv first, while its monitor is still there.
    for p in "$MP" "$CP" "$HP"; do [[ -n $p ]] && { kill "$p" 2>/dev/null || true; wait "$p" 2>/dev/null || true; }; done
    rm -rf "$N"
}
trap cleanup EXIT
echo "Artifacts: $S"
timeout 170 ./target/release/streetlight-host serve > "$S/host.log" 2>&1 & HP=$!
for _ in {1..150}; do [[ -f "$XDG_RUNTIME_DIR/streetlight/token" ]] && break; kill -0 "$HP" || { cat "$S/host.log"; exit 1; }; sleep .1; done
# Pair with a short stream, then grant chat and the clipboard.
timeout 40 ./target/release/streetlight-client 127.0.0.1 --windowed --no-input --no-audio --dump "$S/video.hevc" --seconds 2 --size 1280x720 --fps 30 > "$S/pair.log" 2>&1 & CP=$!
for _ in {1..100}; do
    pin=$(sed -n 's/.*Pairing PIN: \([0-9]\{4\}\).*/\1/p' "$S/pair.log" | head -1)
    if [[ -n $pin ]] && ./target/release/streetlight-host pair "$pin" --control | grep -q 'PIN accepted'; then break; fi
    kill -0 "$CP"; sleep .1
done
wait "$CP"; CP=
cat > "$S/api.py" <<'PY'
import json, sys, time, urllib.request
token = open(sys.argv[1]).read().strip()
def call(method, path, body=None):
    req = urllib.request.Request("http://127.0.0.1:47990" + path, method=method, data=None if body is None else json.dumps(body).encode(),
        headers={"content-type": "application/json", "x-streetlight-token": token})
    with urllib.request.urlopen(req) as r: raw = r.read(); return json.loads(raw) if raw else None
PY
python3 - "$XDG_RUNTIME_DIR/streetlight/token" <<PY
exec(open("$S/api.py").read())
dev = call("GET", "/api/status")["clients"][0]
call("PUT", "/api/clients/" + dev["fingerprint"], {**dev["permissions"], "view": True})
PY
host=$(pgrep -P "$HP")
output() {
    python3 -c 'import json,urllib.request; s=json.load(urllib.request.urlopen("http://127.0.0.1:47990/api/status"))["status"]; print(s["output_name"] or "" if s["streaming"] else "")'
}
status=0
for want in 1920x1080@60 2560x1440@60 3840x2160@60; do
    size=${want%@*} fps=${want#*@}
    timeout 40 ./target/release/streetlight-client 127.0.0.1 --codec sharp --decode-only --seconds 16 --report json \
        --size "$size" --fps "$fps" --no-input --no-audio > "$S/sharp-$size.log" 2>&1 & CP=$!
    for _ in {1..100}; do [[ -n $(output) ]] && break; sleep .1; done
    screen=$(output)
    timeout 30 mpv --focus-on=never --really-quiet --no-audio --keepaspect=no --fs --fs-screen-name="$screen" --screen-name="$screen" \
        "av://lavfi:testsrc2=size=$size:rate=60,scroll=v=0.003" > "$S/mpv-$size.log" 2>&1 & MP=$!
    sleep 4
    ticks0=$(awk '{print $14+$15}' "/proc/$host/stat")
    sleep 10
    ticks1=$(awk '{print $14+$15}' "/proc/$host/stat")
    # mpv goes before the stream ends and takes its monitor away.
    kill "$MP"; wait "$MP" 2>/dev/null || true; MP=
    wait "$CP" || true; CP=
    python3 - "$S/sharp-$size.log" "$size" "$fps" "$(( ticks1 - ticks0 ))" "$(getconf CLK_TCK)" <<'PY' || status=1
import json, sys
log, size, fps, ticks, hz = sys.argv[1], sys.argv[2], int(sys.argv[3]), int(sys.argv[4]), int(sys.argv[5])
lines = open(log).read().splitlines()
stream = next((l for l in lines if l.startswith("stream: ")), None)
reports = [json.loads(l) for l in lines if l.startswith("{")]
if not stream or not reports:
    print(f"FAIL {size}: no stream\n" + "\n".join(lines[-8:])); sys.exit(1)
last = reports[-1]
shape = stream.split()[1]
w, rest = shape.split("x"); h, got = rest.split("@")
w, h, got = int(w), int(h), int(got)
codec = stream.split()[2]
rate = [r["fps"] for r in reports[5:14]] or [0]
ok = codec == "H264444" and last["frames_decoded"] > 0 and last["decode_errors"] == 0 and w * h * got <= 3840 * 2160 * 30
print(("ok   " if ok else "FAIL ") + f"asked {size}@{fps}, got {shape} {codec}: {last['frames_decoded']} frames decoded, "
      f"{last['decode_errors']} errors, {sum(rate)/len(rate):.1f} fps received, decode {last['decode_ms']:.2f} ms, "
      f"{last['mbps']:.1f} Mbit/s, host CPU {ticks / hz / 10:.2f} cores")
sys.exit(0 if ok else 1)
PY
done

# The window: decoded, then drawn.
cat > "$N/viewer.sh" <<SH
#!/usr/bin/env bash
export XDG_CONFIG_HOME="$S/config" RUST_LOG=info NO_COLOR=1
exec timeout 40 "$PWD/target/release/streetlight-client" 127.0.0.1 --windowed --codec sharp --size 1280x720 --fps 60 \
    --seconds 14 --report json --no-input --no-audio > "$S/window.log" 2>&1
SH
chmod +x "$N/viewer.sh"
env -u DISPLAY -u WAYLAND_DISPLAY XDG_RUNTIME_DIR="$N/run" XDG_CONFIG_HOME="$N/config" QT_QPA_PLATFORM=wayland \
    timeout 60 dbus-run-session -- kwin_wayland --virtual --socket sl-viewer --width 1280 --height 800 --no-lockscreen \
    --no-global-shortcuts --no-kactivities --exit-with-session "$N/viewer.sh" > "$S/kwin.log" 2>&1 & CP=$!
for _ in {1..150}; do [[ -n $(output) ]] && break; sleep .1; done
screen=$(output)
if [[ -n $screen ]]; then
    timeout 30 mpv --focus-on=never --really-quiet --no-audio --keepaspect=no --fs --fs-screen-name="$screen" --screen-name="$screen" \
        "av://lavfi:testsrc2=size=1280x720:rate=60,scroll=v=0.003" > "$S/mpv-window.log" 2>&1 & MP=$!
    sleep 10
    kill "$MP"; wait "$MP" 2>/dev/null || true; MP=
fi
wait "$CP" || true; CP=
python3 - "$S/window.log" <<'PY' || status=1
import json, sys
lines = open(sys.argv[1]).read().splitlines()
stream = next((l for l in lines if l.startswith("stream: ")), "")
reports = [json.loads(l) for l in lines if l.startswith("{")]
how = next((l.split("decoder: ", 1)[1] for l in lines if "decoder: " in l), "no decoder")
last = reports[-1] if reports else {}
ok = " H264444 " in stream and last.get("frames_presented", 0) > 0 and last.get("decode_errors", 1) == 0
print(("ok   " if ok else "FAIL ") + f"window: {stream[8:] or 'no stream'}, {last.get('frames_presented', 0)} frames shown, "
      f"{last.get('decode_errors', '?')} errors; {how}")
if not ok: print("\n".join(lines[-10:]))
sys.exit(0 if ok else 1)
PY
[[ $status == 0 ]] && echo "PASS: Sharp text at three sizes within the host's limit, and in a window" || { echo FAIL; exit 1; }

#!/usr/bin/env bash
# Session recording (DESK-15), against `streetlight-host serve`. The viewer saves the stream while
# mpv scrolls a test picture on the stream's own monitor: HEVC, Sharp text (H.264 4:4:4), and a
# stream that changes size part way, which goes on in a second file. Then the windowed viewer, in
# a hidden KWin, records too. ffprobe and ffmpeg read each file back. The host asks for a desktop
# notification while a viewer records: on a private bus here, as D-Bus refuses a connection from
# inside the namespace, so nothing shows on the desktop and dbus-monitor sees the calls. Runs
# itself in a private network namespace beside an installed host; the viewers send no input. Needs
# a KDE Wayland session with mpv, ffmpeg and dbus-daemon, and release builds of the host and viewer.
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
S=$(mktemp -d /tmp/streetlight-record.XXXXXXXX)
N=$(mktemp -d /tmp/slr.XXXX)
export WAYLAND_DISPLAY="$SL_DISPLAY" PIPEWIRE_RUNTIME_DIR="$SL_RUN"
export XDG_CONFIG_HOME="$S/config" XDG_RUNTIME_DIR="$S/runtime" RUST_LOG=info NO_COLOR=1
mkdir -m700 "$XDG_RUNTIME_DIR" "$N/run" "$N/config"
HP= VP= MP= CP= DP= BP=
cleanup() {
    for p in "$CP" "$MP" "$VP" "$DP" "$HP" "$BP"; do [[ -n $p ]] && { kill "$p" 2>/dev/null || true; wait "$p" 2>/dev/null || true; }; done
    rm -rf "$N"
}
trap cleanup EXIT
echo "Artifacts: $S"
timeout 290 dbus-daemon --session --nofork --nopidfile --address="unix:path=$N/bus" > /dev/null 2>&1 & BP=$!
for _ in {1..50}; do [[ -S $N/bus ]] && break; sleep .1; done
export DBUS_SESSION_BUS_ADDRESS="unix:path=$N/bus"
timeout 280 dbus-monitor --session "type='method_call',interface='org.freedesktop.Notifications',member='Notify'" > "$S/notify.log" 2>&1 & DP=$!
timeout 280 ./target/release/streetlight-host serve > "$S/host.log" 2>&1 & HP=$!
for _ in {1..150}; do [[ -f "$XDG_RUNTIME_DIR/streetlight/token" ]] && break; kill -0 "$HP" || { cat "$S/host.log"; exit 1; }; sleep .1; done

viewer() {
    env XDG_CONFIG_HOME="$S/viewer" SL_CLIENT_NAME=Desk timeout 60 ./target/release/streetlight-client 127.0.0.1 --no-input "$@"
}
viewer --dump /dev/null --seconds 2 --size 1280x720 > "$S/pair.log" 2>&1 & VP=$!
for _ in {1..100}; do
    pin=$(sed -n 's/.*Pairing PIN: \([0-9]\{4\}\).*/\1/p' "$S/pair.log" | head -1)
    if [[ -n $pin ]] && ./target/release/streetlight-host pair "$pin" --control | grep -q 'PIN accepted'; then break; fi
    kill -0 "$VP"; sleep .1
done
wait "$VP"; VP=
token=$(cat "$XDG_RUNTIME_DIR/streetlight/token")
api() { # method path [body]
    python3 - "$token" "$@" <<'PY'
import json, sys, urllib.request
token, method, path = sys.argv[1:4]
body = sys.argv[4].encode() if len(sys.argv) > 4 else None
req = urllib.request.Request("http://127.0.0.1:47990" + path, method=method, data=body,
    headers={"content-type": "application/json", "x-streetlight-token": token})
print(urllib.request.urlopen(req).read().decode())
PY
}
# The device may hear the stream: the recording has its sound.
api GET /api/status | python3 -c 'import json,sys; d=json.load(sys.stdin)["clients"][0]; print(json.dumps([d["fingerprint"], {**d["permissions"], "view": True, "audio": True}]))' > "$S/grant.json"
api PUT "/api/clients/$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))[0])' "$S/grant.json")" \
    "$(python3 -c 'import json,sys; print(json.dumps(json.load(open(sys.argv[1]))[1]))' "$S/grant.json")" > /dev/null

output() { api GET /api/status | python3 -c 'import json,sys; s=json.load(sys.stdin)["status"]; print(s["output_name"] or "" if s["streaming"] else "")'; }
scroll() { # output, size
    timeout 40 mpv --focus-on=never --really-quiet --no-audio --keepaspect=no --fs --fs-screen-name="$1" --screen-name="$1" \
        "av://lavfi:testsrc2=size=$2:rate=30,scroll=v=0.003" > /dev/null 2>&1 &
    MP=$!
}
scene() { # name, viewer arguments…
    local name=$1; shift
    viewer --decode-only --report json --fps 30 --seconds 10 --record "$S/$name.mkv" "$@" > "$S/$name.log" 2>&1 & VP=$!
    local screen=""
    for _ in {1..100}; do screen=$(output); [[ -n $screen ]] && break; sleep .1; done
    scroll "$screen" 1280x720
    sleep 5
    api GET /api/status > "$S/$name-status.json"
    wait "$VP" || true; VP=
    kill "$MP" 2>/dev/null || true; wait "$MP" 2>/dev/null || true; MP=
    sleep 2
}
scene hevc --codec hevc --size 1280x720
scene sharp --codec sharp --size 1280x720
scene resize --codec hevc --size 1280x720 --resize 1024x768@5

# The windowed viewer, in a hidden KWin, records from the start until its time is up.
cat > "$N/viewer.sh" <<SH
#!/usr/bin/env bash
export XDG_CONFIG_HOME="$S/viewer" SL_CLIENT_NAME=Desk RUST_LOG=info NO_COLOR=1
exec timeout 40 "$PWD/target/release/streetlight-client" 127.0.0.1 --windowed --no-input --no-audio --codec hevc --size 1280x720 --fps 30 \
    --seconds 10 --record "$S/window.mkv" > "$S/window.log" 2>&1
SH
chmod +x "$N/viewer.sh"
env -u DISPLAY -u WAYLAND_DISPLAY -u DBUS_SESSION_BUS_ADDRESS XDG_RUNTIME_DIR="$N/run" XDG_CONFIG_HOME="$N/config" QT_QPA_PLATFORM=wayland \
    timeout 60 dbus-run-session -- kwin_wayland --virtual --socket sl-record --width 1280 --height 720 --no-lockscreen \
    --no-global-shortcuts --no-kactivities --exit-with-session "$N/viewer.sh" > "$S/kwin.log" 2>&1 & CP=$!
screen=""
for _ in {1..150}; do screen=$(output); [[ -n $screen ]] && break; sleep .1; done
[[ -n $screen ]] && scroll "$screen" 1280x720
wait "$CP" || true; CP=
[[ -n $MP ]] && { kill "$MP" 2>/dev/null || true; wait "$MP" 2>/dev/null || true; MP=; }
sleep 2

for f in "$S"/*.mkv; do
    ffprobe -v error -count_packets -show_entries stream=codec_type,codec_name,width,height,pix_fmt,channels,sample_rate,nb_read_packets \
        -show_entries format=format_name,duration -of json "$f" > "${f%.mkv}.probe.json" 2> "${f%.mkv}.probe.err" || true
    ffmpeg -nostdin -v error -i "$f" -f null - > /dev/null 2> "${f%.mkv}.decode.err" || echo "ffmpeg failed" >> "${f%.mkv}.decode.err"
done

python3 - "$S" <<'PY'
import glob, json, os, sys
S = sys.argv[1]
ok = True
def check(cond, what):
    global ok
    print(("ok   " if cond else "FAIL ") + what)
    ok = ok and cond
def probe(name):
    path = f"{S}/{name}.probe.json"
    return json.load(open(path)) if os.path.exists(path) and os.path.getsize(path) else {}
def recorded(log):
    lines = open(f"{S}/{log}.log").read().splitlines()
    line = next((l for l in lines if l.startswith("recorded: ")), None)
    return json.loads(line.removeprefix("recorded: ")) if line else None
def media(name, codec, size, pix, audio=True):
    p = probe(name)
    streams = {s["codec_type"]: s for s in p.get("streams", [])}
    v, a = streams.get("video", {}), streams.get("audio")
    duration = float(p.get("format", {}).get("duration", 0))
    frames = int(v.get("nb_read_packets", 0))
    errors = open(f"{S}/{name}.decode.err").read().strip()
    check(p.get("format", {}).get("format_name", "").startswith("matroska") and v.get("codec_name") == codec
          and f"{v.get('width')}x{v.get('height')}" == size and v.get("pix_fmt") == pix,
          f"{name}: Matroska, {v.get('codec_name')} {v.get('width')}x{v.get('height')} {v.get('pix_fmt')}")
    check(duration > 3 and frames >= duration * 20, f"{name}: {duration:.1f} s, {frames} frames")
    if audio:
        check(a is not None and a.get("codec_name") == "opus" and a.get("channels") == 2 and a.get("sample_rate") == "48000"
              and int(a.get("nb_read_packets", 0)) >= duration * 150,
              f"{name}: sound {a and a.get('codec_name')} {a and a.get('channels')} channels, {a and a.get('nb_read_packets')} packets")
    check(not errors, f"{name}: ffmpeg decodes every frame" + (f": {errors.splitlines()[0]}" if errors else ""))
    return duration

for name, codec, pix in (("hevc", "hevc", "yuv420p"), ("sharp", "h264", "yuv444p")):
    done = recorded(name)
    check(done is not None and done["error"] is None and len(done["files"]) == 1, f"{name}: the viewer says {done and done['files']}")
    duration = media(name, codec, "1280x720", pix)
    check(done is not None and abs(done["seconds"] - duration) < 0.5, f"{name}: the viewer counted {done and round(done['seconds'], 1)} s")
    status = json.load(open(f"{S}/{name}-status.json"))["status"]
    check(status.get("recording") == ["Desk"], f"{name}: the host's status shows who records: {status.get('recording')}")

done = recorded("resize")
check(done is not None and [os.path.basename(f) for f in done["files"]] == ["resize.mkv", "resize (2).mkv"],
      f"resize: a file for each size: {done and [os.path.basename(f) for f in done['files']]}")
first = media("resize", "hevc", "1280x720", "yuv420p")
second = media("resize (2)", "hevc", "1024x768", "yuv420p")

window = open(f"{S}/window.log").read().splitlines()
check(any(l.startswith("recording: ") for l in window), "window: the windowed viewer records from the start")
done = recorded("window")
check(done is not None and len(done["files"]) == 1, f"window: it says where it saved: {done and done['files']}")
media("window", "hevc", "1280x720", "yuv420p", audio=False)

host = open(f"{S}/host.log").read()
check(host.count("recording") >= 8 and "on=true" in host and "on=false" in host, "host: each recording's start and stop logged")
notes = open(f"{S}/notify.log").read()
check(notes.count('string "Desk is recording"') >= 4 and notes.count('string "Desk stopped recording"') >= 4,
      f"host: a notification for each start and stop ({notes.count('Desk is recording')} and {notes.count('Desk stopped recording')})")
print("PASS" if ok else "FAIL")
sys.exit(0 if ok else 1)
PY
status=$?
rm -f "$S"/*.mkv
exit $status

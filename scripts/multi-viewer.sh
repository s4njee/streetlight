#!/usr/bin/env bash
# More than one viewer (DESK-6) against `streetlight-host serve`: two headless viewers on this
# computer, each its own paired device. In the first run, Desk streams and lets anyone who asks in,
# Lap asks to watch, then asks for control and gets it, and Desk leaves as a watcher. In the
# second, Desk leaves while in control and the stream goes on for Lap. Both decode every frame they
# get on the CPU; mpv scrolls a test picture on the stream's own monitor so every frame changes.
# Runs itself in a private network namespace beside an installed host, and the viewers send no
# input. It saves no picture. Needs a KDE Wayland session with mpv, and release builds of the host
# and the viewer.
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
S=$(mktemp -d /tmp/streetlight-viewers.XXXXXXXX)
export WAYLAND_DISPLAY="$SL_DISPLAY" PIPEWIRE_RUNTIME_DIR="$SL_RUN"
export XDG_CONFIG_HOME="$S/config" XDG_RUNTIME_DIR="$S/runtime" RUST_LOG=info NO_COLOR=1
mkdir -m700 "$XDG_RUNTIME_DIR"
HP= AP= BP= MP= WP=
cleanup() {
    for p in "$WP" "$MP" "$AP" "$BP" "$HP"; do [[ -n $p ]] && { kill "$p" 2>/dev/null || true; wait "$p" 2>/dev/null || true; }; done
}
trap cleanup EXIT
echo "Artifacts: $S"
timeout 280 ./target/release/streetlight-host serve > "$S/host.log" 2>&1 & HP=$!
for _ in {1..150}; do [[ -f "$XDG_RUNTIME_DIR/streetlight/token" ]] && break; kill -0 "$HP" || { cat "$S/host.log"; exit 1; }; sleep .1; done

# Each viewer is its own device: its own identity, and its own name in the room.
viewer() {
    local who=$1; shift
    env XDG_CONFIG_HOME="$S/$who" SL_CLIENT_NAME="$who" timeout 60 ./target/release/streetlight-client 127.0.0.1 \
        --no-input --no-audio --size 1280x720 --fps 30 "$@"
}
pair() {
    viewer "$1" --dump /dev/null --seconds 2 > "$S/pair-$1.log" 2>&1 & local p=$!
    for _ in {1..100}; do
        pin=$(sed -n 's/.*Pairing PIN: \([0-9]\{4\}\).*/\1/p' "$S/pair-$1.log" | head -1)
        if [[ -n $pin ]] && ./target/release/streetlight-host pair "$pin" --control | grep -q 'PIN accepted'; then break; fi
        kill -0 "$p"; sleep .1
    done
    wait "$p"
}
pair Desk
sleep 6 # one pairing per address every five seconds
pair Lap
cat > "$S/api.py" <<'PY'
import json, sys, time, urllib.request
token = open(sys.argv[1]).read().strip()
def call(method, path, body=None):
    req = urllib.request.Request("http://127.0.0.1:47990" + path, method=method, data=None if body is None else json.dumps(body).encode(),
        headers={"content-type": "application/json", "x-streetlight-token": token})
    with urllib.request.urlopen(req) as r: raw = r.read(); return json.loads(raw) if raw else None
PY
# Both may view and control.
python3 - "$XDG_RUNTIME_DIR/streetlight/token" <<PY
exec(open("$S/api.py").read())
for dev in call("GET", "/api/status")["clients"]:
    call("PUT", "/api/clients/" + dev["fingerprint"], {**dev["permissions"], "view": True, "control": True})
PY
status() {
    python3 -c 'import json,urllib.request; s=json.load(urllib.request.urlopen("http://127.0.0.1:47990/api/status"))["status"]; print(json.dumps({k: s.get(k) for k in ("streaming","client","watchers","output_name")}))'
}
output() { status | python3 -c 'import json,sys; s=json.load(sys.stdin); print(s["output_name"] or "" if s["streaming"] else "")'; }

scene() { # name, Desk's seconds, Lap's arguments
    local name=$1 desk=$2; shift 2
    viewer Desk --decode-only --report json --allow-asks --seconds "$desk" > "$S/$name-desk.log" 2>&1 & AP=$!
    for _ in {1..100}; do [[ -n $(output) ]] && break; sleep .1; done
    local screen; screen=$(output)
    timeout 60 mpv --focus-on=never --really-quiet --no-audio --keepaspect=no --fs --fs-screen-name="$screen" --screen-name="$screen" \
        "av://lavfi:testsrc2=size=1280x720:rate=30,scroll=v=0.003" > "$S/$name-mpv.log" 2>&1 & MP=$!
    sleep 2
    viewer Lap --decode-only --report json --watch "$@" > "$S/$name-lap.log" 2>&1 & BP=$!
    ( while kill -0 "$BP" 2>/dev/null; do echo "$(date +%s.%N) $(status)"; sleep .5; done ) > "$S/$name-status.log" 2>&1 & WP=$!
    wait "$AP" || true; AP=
    wait "$BP" || true; BP=
    kill "$WP" 2>/dev/null || true; wait "$WP" 2>/dev/null || true; WP=
    kill "$MP" 2>/dev/null || true; wait "$MP" 2>/dev/null || true; MP=
    sleep 1
}
scene handoff 22 --seconds 24 --ask-control-at 6
scene leaves 12 --seconds 22

python3 - "$S" <<'PY'
import json, sys
S = sys.argv[1]
def log(name): return open(f"{S}/{name}.log").read().splitlines()
def reports(lines): return [json.loads(l) for l in lines if l.startswith("{")]
def statuses(name): return [json.loads(l.split(" ", 1)[1]) for l in log(name + "-status") if " {" in l]
ok = True
def check(cond, what):
    global ok
    print(("ok   " if cond else "FAIL ") + what)
    ok = ok and cond
for scene in ("handoff", "leaves"):
    desk, lap = log(scene + "-desk"), log(scene + "-lap")
    d, l = reports(desk), reports(lap)
    stream = next((x for x in lap if x.startswith("stream: ")), "")
    check(bool(stream) and bool(l) and l[-1]["frames_decoded"] > 0 and l[-1]["decode_errors"] == 0,
          f"{scene}: Lap watches: {stream.removeprefix('stream: ')}, {l[-1]['frames_decoded'] if l else 0} frames decoded, "
          f"{l[-1]['decode_errors'] if l else '?'} errors, {sum(r['fps'] for r in l[4:10]) / max(len(l[4:10]), 1):.1f} fps")
    check(any("allowing Lap to watch" in x for x in desk), f"{scene}: Desk let Lap in")
    check(bool(d) and d[-1]["decode_errors"] == 0 and d[-1]["frames_decoded"] > 0,
          f"{scene}: Desk decoded {d[-1]['frames_decoded'] if d else 0} frames meanwhile")
    seen = statuses(scene)
    check(any(s["client"] == "Desk" and s["watchers"] == ["Lap"] for s in seen), f"{scene}: the host had Desk in control and Lap watching")
    # After Desk is gone, Lap is in control of a stream that goes on, and still gets frames.
    after = [s for s in seen if s["streaming"] and s["client"] == "Lap" and not s["watchers"]]
    check(len(after) >= 4, f"{scene}: the stream went on with Lap in control ({len(after)} samples)")
    tail = [r["frames_decoded"] for r in l[-5:]]
    check(len(tail) == 5 and tail[-1] > tail[0], f"{scene}: Lap still decoding at the end ({tail[0]} -> {tail[-1] if tail else 0})")
handoff = log("handoff-lap")
check(any("asked for control" in x for x in handoff) and any("Lap (control) (you)" in x for x in handoff), "handoff: Lap asked for control and got it")
check(any("allowing Lap to take control" in x for x in log("handoff-desk")), "handoff: Desk agreed")
check(any(x.startswith("viewers: ") and "Desk (control)" in x and "Lap (you)" in x for x in log("leaves-lap"))
      and any("Lap (control) (you)" in x and "Desk" not in x for x in log("leaves-lap")), "leaves: Lap got control when Desk left")
print("PASS" if ok else "FAIL")
sys.exit(0 if ok else 1)
PY

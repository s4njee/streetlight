#!/usr/bin/env bash
# A viewer's microphone on the PC (GAME-10), against `streetlight-host serve` in a hidden KWin with
# a PipeWire and WirePlumber of its own and no sound card, so nothing here is heard or recorded. A
# virtual source that plays a tone stands in for the viewer's microphone and, before the stream, for
# the PC's own. Checks:
# - a device the host's page doesn't allow gets no microphone
# - an allowed one's tone is what a program that records from the PC's default input gets
# - taking the grant away turns it off at the viewer too, and the PC's own input is the default again
# Needs KWin and release builds of the host and the viewer.
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ -z ${SL_MIC_STAGE:-} ]]; then
    N=$(mktemp -d /tmp/slm.XXXX)
    S=$(mktemp -d /tmp/streetlight-microphone.XXXXXXXX)
    trap 'rm -rf "$N"' EXIT
    mkdir -m700 "$N/run" "$N/state"; mkdir -p "$N/config/wireplumber/wireplumber.conf.d"
    cat > "$N/config/wireplumber/wireplumber.conf.d/sealed.conf" <<'CONF'
wireplumber.profiles = {
  sealed = {
    inherits = [ main, mixin.stateless ]
    hardware.audio = disabled
    hardware.bluetooth = disabled
    hardware.video-capture = disabled
  }
}
CONF
    echo "Artifacts: $S"
    env -u DISPLAY -u WAYLAND_DISPLAY -u PULSE_SERVER SL_MIC_STAGE=sealed SL_S="$S" XDG_RUNTIME_DIR="$N/run" PIPEWIRE_RUNTIME_DIR="$N/run" \
        XDG_CONFIG_HOME="$N/config" XDG_STATE_HOME="$N/state" timeout 100 unshare -rnm dbus-run-session -- "$0" > "$S/kwin.log" 2>&1 || true
    cat "$S/result.log" 2>/dev/null || tail -20 "$S/kwin.log"
    grep -qx PASS "$S/result.log"
    exit
fi
S=$SL_S
if [[ $SL_MIC_STAGE == sealed ]]; then
    mount -t tmpfs none /dev/snd
    pids=()
    trap 'for p in "${pids[@]}"; do kill "$p" 2>/dev/null || true; done' EXIT
    pipewire > "$S/pipewire.log" 2>&1 & pids+=($!)
    for _ in {1..50}; do [[ -S $XDG_RUNTIME_DIR/pipewire-0 ]] && break; sleep .1; done
    wireplumber -p sealed > "$S/wireplumber.log" 2>&1 & pids+=($!)
    SL_MIC_STAGE=inside QT_QPA_PLATFORM=wayland KWIN_WAYLAND_NO_PERMISSION_CHECKS=1 \
        kwin_wayland --virtual --socket sl-mic --width 1280 --height 720 --no-kactivities --no-lockscreen \
        --exit-with-session "$PWD/scripts/microphone-desk.sh"
    exit
fi
exec > "$S/result.log" 2> "$S/script.log"
ip link set lo up
export RUST_LOG=info NO_COLOR=1
pids=()
trap 'for p in "${pids[@]}"; do kill "$p" 2>/dev/null || true; done' EXIT
ok=1
check() { if [[ $1 == "$2" ]]; then echo "ok   $3"; else echo "FAIL $3: got '$1', not '$2'"; ok=0; fi; }
default_input() { pw-metadata -n default 0 default.audio.source 2>/dev/null | sed -n "s/.*value:'{\"name\":\"\([^\"]*\)\"}'.*/\1/p"; }
settle() { local now; for _ in {1..40}; do now=$(default_input); [[ $now == "$1" ]] && break; sleep .1; done; echo "$now"; }

hears() { # the tone is in a recording, without gaps
    if python3 - "$1" <<'PY'
import math, struct, sys
data = open(sys.argv[1], "rb").read()
pcm = [v for (v,) in struct.iter_unpack("<f", data[: len(data) // 4 * 4])][48000:]
def level(hz):
    a = sum(v * math.cos(2 * math.pi * hz * i / 48000) for i, v in enumerate(pcm)); b = sum(v * math.sin(2 * math.pi * hz * i / 48000) for i, v in enumerate(pcm))
    return 2 * math.hypot(a, b) / max(len(pcm), 1)
quiet = sum(all(abs(v) < 0.001 for v in pcm[i:i + 240]) for i in range(0, len(pcm) - 240, 240))
print(f"     {len(pcm) / 48000:.1f} s, 440 Hz at {level(440):.2f}, 700 Hz at {level(700):.3f}, {quiet} silent gaps of 5 ms")
sys.exit(not (len(pcm) > 48000 and level(440) > 0.3 and level(700) < 0.02 and quiet < 8))
PY
    then echo "ok   $2"; else echo "FAIL $2"; ok=0; fi
}
record() { timeout "$2" pw-record -a --target "$1" --format f32 --rate 48000 --channels 1 "$3" > /dev/null 2>&1 || true; }

python3 -c '
import math, struct, sys
sys.stdout.buffer.write(b"".join(struct.pack("<f", 0.5 * math.sin(2 * math.pi * 440 * i / 48000)) for i in range(48000 * 80)))' > "$S/tone.raw"
pw-cat -p -a --target 0 -P '{ media.class = Audio/Source node.name = pc-input }' --format f32 --rate 48000 --channels 1 --channel-map MONO "$S/tone.raw" 2> "$S/tone.log" & pids+=($!)
check "$(settle pc-input)" pc-input "the PC has an input of its own"
record pc-input 3 "$S/stand-in.raw"
hears "$S/stand-in.raw" "it plays the tone"

XDG_CONFIG_HOME="$S/config" ./target/release/streetlight-host serve > "$S/host.log" 2>&1 & pids+=($!)
for _ in {1..150}; do [[ -f $XDG_RUNTIME_DIR/streetlight/token ]] && break; sleep .1; done
viewer() { # its microphone is the PC's own, whatever the default is
    env XDG_CONFIG_HOME="$S/viewer" SL_CLIENT_NAME=Desk PIPEWIRE_ALSA='{ target.object = "pc-input" node.dont-reconnect = true }' \
        timeout 40 ./target/release/streetlight-client 127.0.0.1 --no-input --no-audio --size 1280x720 --fps 30 --decode-only "$@"
}
viewer --seconds 2 > "$S/pair.log" 2>&1 & pairing=$!
for _ in {1..100}; do
    pin=$(sed -n 's/.*Pairing PIN: \([0-9]\{4\}\).*/\1/p' "$S/pair.log" | head -1)
    if [[ -n $pin ]] && ./target/release/streetlight-host pair "$pin" --control | grep -q 'PIN accepted'; then break; fi
    sleep .1
done
wait "$pairing" || true
api() { # allow, or not, the device's microphone; prints whose is on
    python3 - "$(cat "$XDG_RUNTIME_DIR/streetlight/token")" "${1:-}" <<'PY'
import json, sys, urllib.request
token, allow = sys.argv[1:]
def call(path, method="GET", body=None):
    request = urllib.request.Request("http://127.0.0.1:47990/api/" + path, method=method, data=body and json.dumps(body).encode(),
        headers={"content-type": "application/json", "x-streetlight-token": token})
    return urllib.request.urlopen(request).read()
status = json.loads(call("status"))
if allow:
    device = status["clients"][0]
    call("clients/" + device["fingerprint"], "PUT", {**device["permissions"], "microphone": allow == "yes"})
else: print(status["status"]["microphone"])
PY
}
viewer --seconds 2 --microphone > "$S/refused.log" 2>&1 || true
check "$(sed -n 's/^microphone: //p' "$S/refused.log")" "this device's microphone isn't allowed; allow it on the host's page" "off until the host allows it"
check "$(default_input)" pc-input "and the PC's input is untouched"

api yes
viewer --seconds 14 --microphone > "$S/viewer.log" 2>&1 & streaming=$!
check "$(settle streetlight-microphone)" streetlight-microphone "the viewer's microphone is the PC's default input"
check "$(api)" Desk "the host's page names the viewer"
sleep 1
record auto 4 "$S/heard.raw"
hears "$S/heard.raw" "a program that records hears the viewer's tone"
api no
check "$(settle pc-input)" pc-input "without the grant, the PC's own input is the default again"
for _ in {1..20}; do grep -qx 'microphone: off' "$S/viewer.log" && break; sleep .1; done
check "$(sed -n 's/^microphone: //p' "$S/viewer.log" | tr '\n' ' ')" "on off " "and the viewer stopped"
kill -INT "$streaming" 2>/dev/null || true; wait "$streaming" || true
[[ $ok == 1 ]] && echo PASS || echo FAIL

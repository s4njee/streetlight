#!/usr/bin/env bash
# GAME-9: the host's temporary surround sink, against a sealed PipeWire and WirePlumber.
#
# A private PipeWire and WirePlumber run in their own user and mount namespace, with an empty
# /dev/snd, WirePlumber's hardware monitors off, its state in memory and a dead D-Bus address,
# so neither the sound card nor this desktop's sound is touched. A stereo null sink stands in
# for the PC's HDMI output. For 7.1 and 5.1 the script checks that the host's capture makes a
# sink with those speakers the default, that a game's last channel reaches only that channel,
# that the PC's sink still plays it (downmixed), and that the PC's default comes back after.
# For stereo it checks that nothing changes. Last, it checks the speaker each channel of a 7.1
# cpal stream reaches through PipeWire's ALSA plugin, the order the Linux viewer plays in.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"

if [[ "${1:-}" != inner ]]; then
    cargo build -q --manifest-path "$ROOT/Cargo.toml" -p streetlight-host --example surround_probe 2>/dev/null
    cargo build -q --manifest-path "$ROOT/Cargo.toml" -p streetlight-client --example channel_probe 2>/dev/null
    WORK="$(mktemp -d /tmp/slsurround.XXXX)"   # short: PipeWire's socket path has a 108-byte limit
    trap 'rm -rf "$WORK"' EXIT
    timeout 120 unshare -rm env WORK="$WORK" ROOT="$ROOT" bash "$0" inner
    exit
fi

mount -t tmpfs none /dev/snd
mkdir -p "$WORK/run" "$WORK/state" "$WORK/config/wireplumber/wireplumber.conf.d"
cat > "$WORK/config/wireplumber/wireplumber.conf.d/sealed.conf" <<'CONF'
wireplumber.profiles = {
  sealed = {
    inherits = [ main, mixin.stateless ]
    hardware.audio = disabled
    hardware.bluetooth = disabled
    hardware.video-capture = disabled
  }
}
CONF
export XDG_RUNTIME_DIR="$WORK/run" PIPEWIRE_RUNTIME_DIR="$WORK/run" XDG_CONFIG_HOME="$WORK/config" \
    XDG_STATE_HOME="$WORK/state" DBUS_SESSION_BUS_ADDRESS=unix:path=/nonexistent RUST_LOG=warn
unset WAYLAND_DISPLAY DISPLAY PULSE_SERVER
PROBE="$ROOT/target/debug/examples/surround_probe"
pids=()
cleanup() { for pid in "${pids[@]}"; do kill "$pid" 2>/dev/null || true; done; wait 2>/dev/null || true; }
trap cleanup EXIT
fail() { echo "FAIL: $*"; exit 1; }

pipewire > "$WORK/pipewire.log" 2>&1 & pids+=($!)
for _ in $(seq 50); do [[ -S "$WORK/run/pipewire-0" ]] && break; sleep 0.1; done
wireplumber -p sealed > "$WORK/wireplumber.log" 2>&1 & pids+=($!)
pw-cli create-node adapter '{ factory.name = support.null-audio-sink node.name = pc-hdmi
    node.description = "PC HDMI" media.class = Audio/Sink audio.position = [ FL FR ] object.linger = true }' > /dev/null

metadata() { pw-metadata -n default 0 "$1" 2>/dev/null | sed -n "s/.*key:'$1' value:'\\([^']*\\)'.*/\\1/p"; }
await() { # await <what> <command...>: up to 3 s
    local what=$1; shift
    for _ in $(seq 30); do "$@" && return 0; sleep 0.1; done
    fail "$what"
}
default_is() { [[ "$(metadata default.audio.sink)" == "{\"name\":\"$1\"}" ]]; }
sink_exists() { pw-cli ls Node 2>/dev/null | grep -q "node.name = \"$1\""; }
no_sink() { ! sink_exists streetlight-surround; }
await "the PC's sink is the default" default_is pc-hdmi

# A tone on the last channel only, as a game playing into the default would.
tone() { python3 -c '
import struct, math, sys
channels = int(sys.argv[1])
frames = [0.0] * channels
out = bytearray()
for i in range(48000 * 2):
    frames[-1] = 0.5 * math.sin(2 * math.pi * 440 * i / 48000)
    out += struct.pack("<%df" % channels, *frames)
sys.stdout.buffer.write(out)' "$1"; }

run() { # run <channels> <channel map>
    local channels=$1 map=$2 log="$WORK/probe$1.log"
    "$PROBE" "$channels" 4 > "$log" 2>&1 & local probe=$!
    await "$channels-channel capture started" grep -q READY "$log"
    await "the $channels-channel sink is the default" default_is streetlight-surround
    pw-record -a --target pc-hdmi -P '{ stream.capture.sink = true }' --format f32 --channels 2 "$WORK/pc$channels.raw" \
        > /dev/null 2>&1 & local recorder=$!
    sleep 0.3
    tone "$channels" | pw-cat -p -a --format f32 --rate 48000 --channels "$channels" --channel-map "$map" -
    kill "$recorder"; wait "$recorder" 2>/dev/null || true
    wait "$probe" || fail "probe: $(cat "$log")"
    grep -q STOPPED "$log" || fail "probe did not stop: $(cat "$log")"
    local peaks; peaks="$(sed -n 's/^PEAKS //p' "$log")"
    python3 - "$WORK/pc$channels.raw" $peaks <<'PY' || fail "$channels channels: $peaks"
import struct, sys
pc = open(sys.argv[1], "rb").read()
pc_peak = max((abs(v) for (v,) in struct.iter_unpack("<f", pc[: len(pc) // 4 * 4])), default=0)
peaks = [float(p) for p in sys.argv[2:]]
print(f"  stream channels {peaks}, the PC's own sink {pc_peak:.3f}")
assert peaks[-1] > 0.3 and all(p < 0.02 for p in peaks[:-1]), "only the last channel"
assert pc_peak > 0.05, "the PC still plays it"
PY
    await "the PC's sink is the default again" default_is pc-hdmi
    await "the $channels-channel sink is gone" no_sink
}

echo "7.1, nothing chosen in the PC's sound settings:"
run 8 FL,FR,FC,LFE,RL,RR,SL,SR
[[ -z "$(metadata default.configured.audio.sink)" ]] || fail "a default chosen for the PC: $(metadata default.configured.audio.sink)"

echo "5.1, the PC's sink chosen in its sound settings:"
pw-metadata -n default 0 default.configured.audio.sink '{"name":"pc-hdmi"}' Spa:String:JSON > /dev/null
run 6 FL,FR,FC,LFE,RL,RR
[[ "$(metadata default.configured.audio.sink)" == '{"name":"pc-hdmi"}' ]] || fail "the PC's choice was not given back"

echo "stereo, private (DESK-9): the viewer hears it, the PC doesn't:"
"$PROBE" 2 4 private > "$WORK/private.log" 2>&1 & probe=$!
await "private capture started" grep -q READY "$WORK/private.log"
await "the private sink is the default" default_is streetlight-surround
pw-record -a --target pc-hdmi -P '{ stream.capture.sink = true }' --format f32 --channels 2 "$WORK/private.raw" \
    > /dev/null 2>&1 & recorder=$!
sleep 0.3
tone 2 | pw-cat -p -a --format f32 --rate 48000 --channels 2 --channel-map FL,FR -
kill "$recorder"; wait "$recorder" 2>/dev/null || true
wait "$probe" || fail "private probe: $(cat "$WORK/private.log")"
python3 - "$WORK/private.raw" $(sed -n 's/^PEAKS //p' "$WORK/private.log") <<'PY' || fail "private sound: $(cat "$WORK/private.log")"
import struct, sys
pc = open(sys.argv[1], "rb").read()
pc_peak = max((abs(v) for (v,) in struct.iter_unpack("<f", pc[: len(pc) // 4 * 4])), default=0)
print(f"  stream channels {sys.argv[2:]}, the PC's own sink {pc_peak:.3f} over {len(pc) // 8} frames")
assert float(sys.argv[3]) > 0.3 and pc_peak == 0
PY
await "the PC's sink is the default again" default_is pc-hdmi
await "the private sink is gone" no_sink

echo "a host killed while it kept the sound private:"
"$PROBE" 2 20 private > "$WORK/killed.log" 2>&1 & probe=$!
await "private capture started" grep -q READY "$WORK/killed.log"
await "the private sink is the default" default_is streetlight-surround
kill -KILL "$probe"; wait "$probe" 2>/dev/null || true
await "the sink went with it, and the PC plays again" default_is pc-hdmi
[[ "$(metadata default.configured.audio.sink)" == *streetlight-surround* ]] || fail "the kill left nothing to give back"
"$PROBE" 2 1 recover > "$WORK/recover.log" 2>&1 || fail "recover: $(cat "$WORK/recover.log")"
[[ "$(metadata default.configured.audio.sink)" == '{"name":"pc-hdmi"}' ]] || fail "the next host did not give the PC's choice back"

echo "stereo:"
"$PROBE" 2 1 > "$WORK/probe2.log" 2>&1 & probe=$!
await "stereo capture started" grep -q READY "$WORK/probe2.log"
sink_exists streetlight-surround && fail "a sink for a stereo stream"
default_is pc-hdmi || fail "the default changed for a stereo stream"
wait "$probe"

echo "the Linux viewer's channel order, through PipeWire's ALSA plugin:"
pw-cli create-node adapter '{ factory.name = support.null-audio-sink node.name = avr
    media.class = Audio/Sink audio.position = [ FL FR FC LFE RL RR SL SR ] object.linger = true }' > /dev/null
await "the receiver appeared" sink_exists avr
pw-metadata -n default 0 default.configured.audio.sink '{"name":"avr"}' Spa:String:JSON > /dev/null
await "the receiver is the default" default_is avr
landed=()
for slot in 0 1 2 3 4 5 6 7; do
    pw-record -a --target avr -P '{ stream.capture.sink = true }' --format f32 --channels 8 \
        --channel-map FL,FR,FC,LFE,RL,RR,SL,SR "$WORK/avr.raw" > /dev/null 2>&1 & recorder=$!
    sleep 0.3
    timeout 10 "$ROOT/target/debug/examples/channel_probe" 8 "$slot"
    kill "$recorder"; wait "$recorder" 2>/dev/null || true
    landed+=("$(python3 - "$WORK/avr.raw" <<'PY'
import struct, sys
data = open(sys.argv[1], "rb").read()
peaks = [0.0] * 8
for i, (v,) in enumerate(struct.iter_unpack("<f", data[: len(data) // 32 * 32])):
    peaks[i % 8] = max(peaks[i % 8], abs(v))
print(["FL", "FR", "FC", "LFE", "RL", "RR", "SL", "SR"][peaks.index(max(peaks))] if max(peaks) > 0.1 else "none")
PY
)")
done
echo "  ALSA channels 0-7 play on: ${landed[*]}"
[[ "${landed[*]}" == "FL FR RL RR FC LFE SL SR" ]] || fail "the viewer's ALSA order changed"
echo "PASS: 7.1 and 5.1 sinks made, played, captured and taken away; private sound kept from the PC, and its default given back after a crash; stereo left alone; ALSA's order as expected"

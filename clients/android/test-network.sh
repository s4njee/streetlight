#!/usr/bin/env bash
# Test media recovery, a QUIC reconnect, or Android lifecycle on an isolated relay.
set -euo pipefail
if (( $# < 2 || $# > 3 )) || [[ ${3:-media} != media && ${3:-media} != control && ${3:-media} != lifecycle ]]; then
    printf 'Usage: %s TABLET_SERIAL WORKSTATION_LAN_IPV4 [media|control|lifecycle]\n' "$0" >&2
    exit 2
fi
serial=$1
host=$2
mode=${3:-media}
control_port=48782
relay_port=48783
repo=$(cd "$(dirname "$0")/../.." && pwd)
build=$repo/clients/android/app/build
if [[ -n ${STREETLIGHT_ANDROID_BUILD_DIR:-} ]]; then
    build=$STREETLIGHT_ANDROID_BUILD_DIR/app
fi
scratch=$(mktemp -d "${TMPDIR:-/tmp}/streetlight-network.XXXXXXXX")
printf 'Evidence directory: %s\n' "$scratch"
cd "$repo"
cargo build --locked -p streetlight-client-android-jni --example android_bridge_lab
target=${CARGO_TARGET_DIR:-"$repo/target"}
ffmpeg -v error -f lavfi -i testsrc2=size=1280x720:rate=30 -frames:v 1 -c:v libx264 -threads 2 \
    -preset ultrafast -tune zerolatency -x264-params repeat-headers=1 -f h264 "$scratch/pattern.h264"
ffmpeg -v error -f lavfi -i testsrc2=size=1280x720:rate=30 -frames:v 90 \
    -c:v libx265 -preset ultrafast -tune zerolatency -profile:v main -pix_fmt yuv420p -b:v 5M \
    -x265-params 'repeat-headers=1:aud=1:keyint=30:min-keyint=30:scenecut=0:open-gop=0:bframes=0:pools=2:frame-threads=2:log-level=error' \
    -f hevc "$scratch/720.hevc"
fixture_bind="$host:$control_port"
media_env=("STREETLIGHT_ANDROID_TEST_MEDIA_ANNOUNCE=$relay_port")
proxy_args=()
variant=impaired
if [[ $mode == control ]]; then
    fixture_bind=127.0.0.1:48785
    media_env=()
    proxy_args+=(--control-outage)
    variant=reconnect
elif [[ $mode == lifecycle ]]; then
    variant=lifecycle
fi
if [[ ${STREETLIGHT_ANDROID_SKIP_INSTALL:-0} != 1 ]]; then
    timeout 40s adb -s "$serial" install --no-streaming -r "$build"/outputs/apk/debug/app-debug.apk
    timeout 40s adb -s "$serial" install --no-streaming -r "$build"/outputs/apk/androidTest/debug/app-debug-androidTest.apk
fi
env "${media_env[@]}" STREETLIGHT_ANDROID_TEST_AVC="$scratch/pattern.h264" \
    STREETLIGHT_ANDROID_TEST_HEVC="$scratch/720.hevc" \
    STREETLIGHT_ANDROID_TEST_PIN_FILE="$scratch/approve" \
    STREETLIGHT_ANDROID_TEST_STOP_FILE="$scratch/stop" \
    "$target/debug/examples/android_bridge_lab" "$fixture_bind" "$scratch" >"$scratch/host.log" 2>&1 &
fixture=$!
proxy=
logger=
reader=
trap 'for pid in "$fixture" "$proxy" "$reader" "$logger"; do if [[ -n "$pid" ]]; then kill "$pid" 2>/dev/null || true; fi; done' EXIT
for _ in {1..40}; do
    media_port=$(sed -nE 's/^Android bridge test fixture on .* media UDP ([0-9]+)$/\1/p' "$scratch/host.log" | head -n1)
    if [[ -n "$media_port" ]]; then break; fi
    kill -0 "$fixture"
    sleep .1
done
test -n "$media_port"
if [[ $mode == control ]]; then
    relay_port=$control_port
    media_port=${fixture_bind##*:}
fi
python3 clients/android/tools/fixture-media.py "$host" "$relay_port" "$media_port" "$scratch/arm" "${proxy_args[@]}" >"$scratch/relay.log" 2>&1 &
proxy=$!
for _ in {1..20}; do
    if grep -q '^Media relay ready$' "$scratch/relay.log"; then break; fi
    kill -0 "$proxy"
    sleep .1
done
grep -q '^Media relay ready$' "$scratch/relay.log"

tag=${scratch##*/}
mkfifo "$scratch/log.pipe"
adb -s "$serial" logcat -T 1 -v brief -s StreetlightCodec:I >"$scratch/log.pipe" &
logger=$!
(
    collecting=false
    while IFS= read -r line; do
        if [[ $line =~ FIXTURE_PAIR_PIN[[:space:]]+${tag}[[:space:]]+([0-9]{4}) ]]; then
            printf '%s\n' "${BASH_REMATCH[1]}" >"$scratch/approve.new"
            mv "$scratch/approve.new" "$scratch/approve"
            collecting=true
        elif [[ $line =~ FIXTURE_FAULT_NOW[[:space:]]+${tag}$ ]]; then
            touch "$scratch/arm"
        elif [[ $line =~ FIXTURE_STOP_NOW[[:space:]]+${tag}$ ]]; then
            touch "$scratch/stop"
        elif [[ $collecting == true && $line == *StreetlightCodec* ]]; then
            printf '%s\n' "$line" | tee -a "$scratch/metrics.log"
        fi
    done <"$scratch/log.pipe"
) &
reader=$!
timeout 55s adb -s "$serial" shell am instrument -w -r -e class dev.streetlight.android.CodecPlaybackTest \
    -e videoFixtureHost "$host:$control_port" -e fixtureRunTag "$tag" -e videoFixtureVariant "$variant" \
    dev.streetlight.android.debug.test/androidx.test.runner.AndroidJUnitRunner | tee "$scratch/tablet.txt"
grep -q '^OK (2 tests)' "$scratch/tablet.txt"
if [[ $mode == media ]]; then
    grep -q 'LOSS_RESULT lost_total=' "$scratch/metrics.log"
    grep -Eq '^Media fault complete dropped=[1-9][0-9]* reordered_pairs=[1-9][0-9]*$' "$scratch/relay.log"
elif [[ $mode == control ]]; then
    grep -q 'RECONNECT_RESULT elapsed_ms=' "$scratch/metrics.log"
    grep -Eq '^Control fault complete dropped=[1-9][0-9]*$' "$scratch/relay.log"
else
    grep -q 'FULLSCREEN_RESULT controls_reachable=true view_only_after_exit=true' "$scratch/metrics.log"
    grep -q 'ROTATION_RESULT orientation=' "$scratch/metrics.log"
    grep -q 'BACKGROUND_RESULT resumed_generation=' "$scratch/metrics.log"
    grep -q 'HOST_STOP_RESULT phase=Idle' "$scratch/metrics.log"
    grep -q '^Fixture explicitly stopped the shared session$' "$scratch/host.log"
fi
cat "$scratch/relay.log"

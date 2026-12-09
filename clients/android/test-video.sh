#!/usr/bin/env bash
# Run an Android hardware-decoder test against a looping synthetic pattern.
set -euo pipefail

if (( $# < 3 || $# > 5 )) || [[ $3 != positive && $3 != broken ]]; then
    printf 'Usage: %s TABLET_SERIAL WORKSTATION_LAN_IPV4 positive|broken [SECONDS] [MIN_FPS]\n' "$0" >&2
    exit 2
fi
serial=$1
endpoint=$2:48780
variant=$3
seconds=${4:-12}
min_fps=${5:-55}
if [[ ! $seconds =~ ^[0-9]{1,4}$ ]] || ((10#$seconds < 3 || 10#$seconds > 1800)); then
    printf 'SECONDS must be between 3 and 1800.\n' >&2
    exit 2
fi
repo=$(cd "$(dirname "$0")/../.." && pwd)
build=$repo/clients/android/app/build
if [[ -n ${STREETLIGHT_ANDROID_BUILD_DIR:-} ]]; then
    build=$STREETLIGHT_ANDROID_BUILD_DIR/app
fi
scratch=$(mktemp -d "${TMPDIR:-/tmp}/streetlight-video.XXXXXXXX")
printf 'Evidence directory: %s\n' "$scratch"
cd "$repo"
cargo build --locked -p streetlight-client-android-jni --example android_bridge_lab
target=${CARGO_TARGET_DIR:-"$repo/target"}
ffmpeg -v error -f lavfi -i testsrc2=size=1280x720:rate=30 -frames:v 1 -c:v libx264 -threads 2 \
    -preset ultrafast -tune zerolatency -x264-params repeat-headers=1 -f h264 "$scratch/pattern.h264"

encode_hevc() {
    local size=$1 rate=$2 bitrate=$3 dest=$4
    ffmpeg -v error -f lavfi -i "testsrc2=size=$size:rate=$rate" -frames:v "$((rate * 3))" \
        -c:v libx265 -preset ultrafast -tune zerolatency -profile:v main -pix_fmt yuv420p -b:v "$bitrate" \
        -x265-params "repeat-headers=1:aud=1:keyint=$rate:min-keyint=$rate:scenecut=0:open-gop=0:bframes=0:pools=2:frame-threads=2:log-level=error" \
        -f hevc "$dest"
}

if [[ $variant == positive ]]; then
    encode_hevc 1280x720 30 5M "$scratch/720.hevc"
    encode_hevc 1920x1080 60 8M "$scratch/1080.hevc"
    codec_env=("STREETLIGHT_ANDROID_TEST_HEVC=$scratch/720.hevc" "STREETLIGHT_ANDROID_TEST_HEVC_1080=$scratch/1080.hevc")
else
    codec_env=("STREETLIGHT_ANDROID_TEST_BROKEN_HEVC=1")
fi

adb -s "$serial" install -r "$build"/outputs/apk/debug/app-debug.apk
adb -s "$serial" install -r "$build"/outputs/apk/androidTest/debug/app-debug-androidTest.apk
env "${codec_env[@]}" STREETLIGHT_ANDROID_TEST_AVC="$scratch/pattern.h264" \
    STREETLIGHT_ANDROID_TEST_PIN_FILE="$scratch/approve" \
    "$target/debug/examples/android_bridge_lab" "$endpoint" "$scratch" >"$scratch/host.log" 2>&1 &
fixture=$!
reader=
logger=
trap 'for pid in "$fixture" "$reader" "$logger"; do if [[ -n "$pid" ]]; then kill "$pid" 2>/dev/null || true; fi; done' EXIT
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
        elif [[ $collecting == true && $line == *StreetlightCodec* ]]; then
            printf '%s\n' "$line" | tee -a "$scratch/metrics.log"
        fi
    done <"$scratch/log.pipe"
) &
reader=$!
for _ in {1..20}; do
    if grep -q '^Android bridge test fixture' "$scratch/host.log"; then break; fi
    kill -0 "$fixture"
    sleep .1
done
timeout "$((10#$seconds + 80))s" adb -s "$serial" shell am instrument -w -r -e class dev.streetlight.android.CodecPlaybackTest \
    -e videoFixtureHost "$endpoint" -e fixtureRunTag "$tag" -e videoFixtureVariant "$variant" \
    -e videoSeconds "$seconds" -e videoMinFps "$min_fps" \
    dev.streetlight.android.debug.test/androidx.test.runner.AndroidJUnitRunner | tee "$scratch/tablet.txt"
grep -q '^OK (2 tests)' "$scratch/tablet.txt"
grep -q '^Fixture video H264 1280x720@30$' "$scratch/host.log"
grep -q '^Fixture video Hevc 1280x720@30$' "$scratch/host.log"
if [[ $variant == broken ]]; then
    test "$(grep -c '^Fixture video H264 1280x720@30$' "$scratch/host.log")" = 2
    grep -q 'FALLBACK bad_generation=' "$scratch/metrics.log"
else
    grep -q 'HEVC_720' "$scratch/metrics.log"
    if grep -q 'SMOOTH_UNSUPPORTED' "$scratch/metrics.log"; then
        printf 'The tablet did not advertise 1080p60 for the shared codecs. Only 720p was tested.\n'
    else
        grep -q '^Fixture video Hevc 1920x1080@60$' "$scratch/host.log"
        grep -q 'SMOOTH_RESULT seconds=' "$scratch/metrics.log"
    fi
fi
if grep -q '^Fixture received' "$scratch/host.log"; then
    printf 'A view-only video test sent input. See the fixture log.\n' >&2
    exit 1
fi

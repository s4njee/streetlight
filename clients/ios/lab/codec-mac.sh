#!/usr/bin/env bash
# Simulator only. Each run uses a synthetic loopback host and scratch trust.
set -euo pipefail
if [[ $# != 3 ]]; then printf 'Usage: %s SIMULATOR_UDID FRESH_LOOPBACK_PORT {healthy|broken|main10}\n' "$0" >&2; exit 2; fi
sim=$1
port=$2
mode=$3
xcrun simctl list devices | grep -F "($sim) (Booted)" >/dev/null
[[ $port =~ ^[0-9]{4,5}$ ]] && (( port > 1023 && port < 65536 ))
case $mode in healthy|broken|main10) ;; *) exit 2 ;; esac
root=$(cd "$(dirname "$0")/../../.." && pwd)
lab=$(mktemp -d "${TMPDIR:-/tmp}/sl-ios-codec.XXXXXXXX")
printf 'Codec test logs: %s\n' "$lab"

cd "$root"
target=${CARGO_TARGET_DIR:-$root/target}
cargo build --locked -p streetlight-client-android-jni --example android_bridge_lab
ffmpeg -v error -f lavfi -i testsrc2=size=1280x720:rate=30 -frames:v 1 -c:v libx264 \
    -threads 2 -preset ultrafast -tune zerolatency -x264-params repeat-headers=1 -f h264 "$lab/pattern.h264"
if [[ $mode == broken ]]; then
    fixture=STREETLIGHT_ANDROID_TEST_BROKEN_HEVC=1
else
    profile=main
    pixels=yuv420p
    if [[ $mode == main10 ]]; then profile=main10; pixels=yuv420p10le; fi
    ffmpeg -v error -f lavfi -i testsrc2=size=1280x720:rate=30 -frames:v 60 -c:v libx265 \
        -preset ultrafast -profile:v "$profile" -pix_fmt "$pixels" \
        -x265-params 'aud=1:repeat-headers=1:keyint=30:min-keyint=30:scenecut=0:bframes=0:pools=1:frame-threads=1:log-level=error' \
        -f hevc "$lab/pattern.hevc"
    fixture="STREETLIGHT_ANDROID_TEST_HEVC=$lab/pattern.hevc"
fi
env "$fixture" STREETLIGHT_ANDROID_TEST_PIN_FILE="$lab/approve" STREETLIGHT_ANDROID_TEST_AVC="$lab/pattern.h264" \
    "$target/debug/examples/android_bridge_lab" "127.0.0.1:$port" "$lab" >"$lab/host.log" 2>&1 &
server=$!
test_pid=
runner=
clear_pin() { if [[ -n "$runner" ]]; then rm -f "$runner/tmp/streetlight-approve"; fi; }
trap 'kill "$server" 2>/dev/null || true; wait "$server" 2>/dev/null || true; if [[ -n "$test_pid" ]]; then kill "$test_pid" 2>/dev/null || true; fi; clear_pin; rm -f "$lab/approve" "$lab/approve.tmp"' EXIT
for _ in {1..40}; do
    if grep -q 'Android bridge test fixture' "$lab/host.log"; then break; fi
    kill -0 "$server"
    sleep .25
done
grep -q 'Android bridge test fixture' "$lab/host.log"

cd "$root/clients/ios"
./build-rust.sh
xcodegen generate
get_runner() { xcrun simctl get_app_container "$sim" dev.streetlight.StreetlightUITests.xctrunner data 2>/dev/null || true; }
runner=$(get_runner)
clear_pin
TEST_RUNNER_STREETLIGHT_TEST_HOST="127.0.0.1:$port" TEST_RUNNER_STREETLIGHT_TEST_HEVC="$mode" \
    xcodebuild -project Streetlight.xcodeproj -scheme Streetlight -destination "id=$sim" \
    -derivedDataPath "${STREETLIGHT_IOS_DERIVED_DATA:-build/codec}" -parallel-testing-enabled NO \
    -only-testing:StreetlightUITests/ViewerSmoke/testFixtureHEVCStartsOrFallsBackToH264 \
    CODE_SIGNING_ALLOWED=NO test >"$lab/xcode.log" 2>&1 &
test_pid=$!
while kill -0 "$test_pid" 2>/dev/null; do
    runner=$(get_runner)
    if [[ -n "$runner" && -s "$runner/tmp/streetlight-approve" ]]; then
        cp "$runner/tmp/streetlight-approve" "$lab/approve.tmp"
        clear_pin
        mv "$lab/approve.tmp" "$lab/approve"
    fi
    sleep .25
done
if ! wait "$test_pid"; then tail -70 "$lab/xcode.log"; exit 1; fi
test_pid=
diff -u <(printf '%s\n' 'Fixture video H264 1280x720@30' 'Fixture video Hevc 1280x720@30' 'Fixture video H264 1280x720@30') \
    <(grep -F 'Fixture video ' "$lab/host.log")
if grep -Fq 'Fixture received' "$lab/host.log"; then exit 1; fi
grep -E 'Test Case .* passed|TEST SUCCEEDED' "$lab/xcode.log"

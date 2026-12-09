#!/usr/bin/env bash
# Run against a booted disposable simulator and a synthetic loopback host.
set -euo pipefail
if [[ $# != 2 ]]; then printf 'Usage: %s SIMULATOR_UDID FRESH_LOOPBACK_PORT\n' "$0" >&2; exit 2; fi
sim=$1
port=$2
xcrun simctl list devices | grep -F "($sim) (Booted)" >/dev/null
[[ $port =~ ^[0-9]{4,5}$ ]] && (( port > 1023 && port < 65536 ))
root=$(cd "$(dirname "$0")/../../.." && pwd)
lab=$(mktemp -d "${TMPDIR:-/tmp}/sl-ios-input.XXXXXXXX")
printf 'Display and input test logs: %s\n' "$lab"
clipboard=${STREETLIGHT_TEST_CLIPBOARD:-0}
env_clipboard=()
test_case=testFixtureSelectsDisplaysAndChangesBitrateLive
if [[ $clipboard == 1 ]]; then
    test_case=testFixtureClipboardRequiresExplicitActions
    desktop_text=$'Fixture clipboard\nこんにちは 🌍\n'
    env_clipboard=(STREETLIGHT_ANDROID_TEST_CLIPBOARD=1 "STREETLIGHT_TEST_EXPECT_CLIPBOARD=$desktop_text" "STREETLIGHT_ANDROID_TEST_CLIPBOARD_REVOKE=$lab/revoke")
fi
cd "$root"
target=${CARGO_TARGET_DIR:-$root/target}
cargo build --locked -p streetlight-client-android-jni --example android_bridge_lab
ffmpeg -v error -f lavfi -i testsrc2=size=1280x720:rate=30 -frames:v 1 -c:v libx264 \
    -threads 2 -preset ultrafast -tune zerolatency -x264-params repeat-headers=1 -f h264 "$lab/pattern.h264"
env ${env_clipboard[@]+"${env_clipboard[@]}"} STREETLIGHT_ANDROID_TEST_PIN_FILE="$lab/approve" STREETLIGHT_ANDROID_TEST_AVC="$lab/pattern.h264" \
    "$target/debug/examples/android_bridge_lab" "127.0.0.1:$port" "$lab" >"$lab/host.log" 2>&1 &
server=$!
test_pid=
runner=
clear_markers() {
    if [[ -n "$runner" ]]; then rm -f "$runner"/tmp/streetlight-approve "$runner"/tmp/streetlight-clipboard-{copied,checked,sent,revoked}; fi
}
trap 'kill "$server" 2>/dev/null || true; wait "$server" 2>/dev/null || true; if [[ -n "$test_pid" ]]; then kill "$test_pid" 2>/dev/null || true; fi; clear_markers; rm -f "$lab/approve" "$lab/approve.tmp"' EXIT
for _ in {1..40}; do
    if grep -q 'Android bridge test fixture' "$lab/host.log"; then break; fi
    kill -0 "$server"
    sleep .25
done
grep -q 'Android bridge test fixture' "$lab/host.log"
cd "$root/clients/ios"
./build-rust.sh
xcodegen generate
runner=$(xcrun simctl get_app_container "$sim" dev.streetlight.StreetlightUITests.xctrunner data 2>/dev/null || true)
clear_markers
TEST_RUNNER_STREETLIGHT_TEST_HOST="127.0.0.1:$port" TEST_RUNNER_STREETLIGHT_TEST_DISPLAYS=1 \
    TEST_RUNNER_STREETLIGHT_TEST_CONTROL=1 TEST_RUNNER_STREETLIGHT_TEST_TOUCH=1 TEST_RUNNER_STREETLIGHT_TEST_ROTATION=1 \
    TEST_RUNNER_STREETLIGHT_TEST_CLIPBOARD="$clipboard" \
    xcodebuild -project Streetlight.xcodeproj -scheme Streetlight -destination "id=$sim" \
    -derivedDataPath "${STREETLIGHT_IOS_DERIVED_DATA:-build/displays-input}" -parallel-testing-enabled NO \
    -only-testing:StreetlightTests -only-testing:"StreetlightUITests/ViewerSmoke/$test_case" \
    CODE_SIGNING_ALLOWED=NO test >"$lab/xcode.log" 2>&1 &
test_pid=$!
while kill -0 "$test_pid" 2>/dev/null; do
    runner=$(xcrun simctl get_app_container "$sim" dev.streetlight.StreetlightUITests.xctrunner data 2>/dev/null || true)
    if [[ -n "$runner" && -s "$runner/tmp/streetlight-approve" ]]; then
        cp "$runner/tmp/streetlight-approve" "$lab/approve.tmp"
        rm "$runner/tmp/streetlight-approve"
        mv "$lab/approve.tmp" "$lab/approve"
    fi
    if [[ $clipboard == 1 && -n "$runner" && -f "$runner/tmp/streetlight-clipboard-copied" ]]; then
        rm "$runner/tmp/streetlight-clipboard-copied"
        if [[ $(xcrun simctl pbpaste "$sim") != "${desktop_text%$'\n'}" ]]; then
            printf 'The simulator did not receive the fixture text.\n' >&2
            exit 1
        fi
        touch "$runner/tmp/streetlight-clipboard-checked"
    fi
    if [[ $clipboard == 1 && -n "$runner" && -f "$runner/tmp/streetlight-clipboard-sent" ]]; then
        rm "$runner/tmp/streetlight-clipboard-sent"
        touch "$lab/revoke"
        for _ in {1..30}; do
            if grep -q 'Fixture clipboard revoked' "$lab/host.log"; then break; fi
            sleep .1
        done
        grep -q 'Fixture clipboard revoked' "$lab/host.log"
        touch "$runner/tmp/streetlight-clipboard-revoked"
    fi
    sleep .25
done
if ! wait "$test_pid"; then tail -70 "$lab/xcode.log"; exit 1; fi
test_pid=
if [[ $clipboard == 1 ]]; then
    diff -u <(printf '%s\n' 'Fixture clipboard read' 'Fixture clipboard write' 'Fixture clipboard revoked') \
        <(grep -F 'Fixture clipboard ' "$lab/host.log")
    if grep -Fq 'Fixture received' "$lab/host.log"; then exit 1; fi
    grep -E 'Test Case .* passed|TEST SUCCEEDED' "$lab/xcode.log"
    exit 0
fi
grep -Fq 'Fixture bitrate 2500' "$lab/host.log"
grep -Fq 'Fixture display All' "$lab/host.log"
# The exact sequence also checks that none of the view-only taps reached the host.
diff -u <(printf '%s\n' \
    'Fixture received Key { code: 1, down: true }' \
    'Fixture received Key { code: 1, down: false }' \
    'Fixture received Key { code: 42, down: true }' \
    'Fixture received Key { code: 42, down: false }' \
    'Fixture received Touch { id: 0, phase: Down }' \
    'Fixture received Touch { id: 0, phase: Up }') \
    <(grep -F 'Fixture received' "$lab/host.log" | sed -E 's/, x: [0-9]+, y: [0-9]+//')
grep -E 'Test Case .* passed|TEST SUCCEEDED' "$lab/xcode.log"

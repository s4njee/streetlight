#!/usr/bin/env bash
# Simulator only. Exercises host-approved and denied temporary guest chat.
set -euo pipefail
if [[ $# != 3 ]]; then printf 'Usage: %s SIMULATOR_UDID FRESH_LOOPBACK_PORT {guest-chat|guest-no-chat}\n' "$0" >&2; exit 2; fi
sim=$1
port=$2
mode=$3
xcrun simctl list devices | grep -F "($sim) (Booted)" >/dev/null
[[ $port =~ ^[0-9]{4,5}$ ]] && (( port > 1023 && port < 65536 ))
case $mode in guest-chat|guest-no-chat) ;; *) exit 2 ;; esac
root=$(cd "$(dirname "$0")/../../.." && pwd)
lab=$(mktemp -d "${TMPDIR:-/tmp}/sl-ios-chat.XXXXXXXX")
printf 'Guest chat test logs: %s\n' "$lab"
cd "$root"
target=${CARGO_TARGET_DIR:-$root/target}
cargo build --locked -p streetlight-client-android-jni --example android_bridge_lab
ffmpeg -v error -f lavfi -i testsrc2=size=1280x720:rate=30 -frames:v 1 -c:v libx264 \
    -threads 2 -preset ultrafast -tune zerolatency -x264-params repeat-headers=1 -f h264 "$lab/pattern.h264"
STREETLIGHT_ANDROID_TEST_CHAT=1 STREETLIGHT_ANDROID_TEST_CHAT_REVOKE="$lab/revoke" \
    STREETLIGHT_ANDROID_TEST_PIN_FILE="$lab/approve" STREETLIGHT_ANDROID_TEST_AVC="$lab/pattern.h264" \
    "$target/debug/examples/android_bridge_lab" "127.0.0.1:$port" "$lab" >"$lab/host.log" 2>&1 &
server=$!
test_pid=
runner=
clear_markers() {
    if [[ -n "$runner" ]]; then rm -f "$runner"/tmp/streetlight-{approve,chat-revoke}; fi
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
get_runner() { xcrun simctl get_app_container "$sim" dev.streetlight.StreetlightUITests.xctrunner data 2>/dev/null || true; }
runner=$(get_runner)
clear_markers
TEST_RUNNER_STREETLIGHT_TEST_HOST="127.0.0.1:$port" TEST_RUNNER_STREETLIGHT_TEST_CHAT="$mode" \
    xcodebuild -project Streetlight.xcodeproj -scheme Streetlight -destination "id=$sim" \
    -derivedDataPath "${STREETLIGHT_IOS_DERIVED_DATA:-build/chat}" -parallel-testing-enabled NO \
    -only-testing:StreetlightUITests/ViewerSmoke/testTemporaryGuestChatFollowsTheSeparateGrant \
    CODE_SIGNING_ALLOWED=NO test >"$lab/xcode.log" 2>&1 &
test_pid=$!
while kill -0 "$test_pid" 2>/dev/null; do
    runner=$(get_runner)
    if [[ -n "$runner" && -s "$runner/tmp/streetlight-approve" ]]; then
        cp "$runner/tmp/streetlight-approve" "$lab/approve.tmp"
        rm "$runner/tmp/streetlight-approve"
        mv "$lab/approve.tmp" "$lab/approve"
    fi
    if [[ -n "$runner" && -f "$runner/tmp/streetlight-chat-revoke" ]]; then
        rm "$runner/tmp/streetlight-chat-revoke"
        touch "$lab/revoke"
    fi
    sleep .25
done
if ! wait "$test_pid"; then tail -70 "$lab/xcode.log"; exit 1; fi
test_pid=
if [[ $mode == guest-chat ]]; then
    [[ $(grep -cF 'Fixture guest or viewer posted a message' "$lab/host.log") == 1 ]]
    grep -qF 'Fixture chat revoked' "$lab/host.log"
else
    if grep -qF 'Fixture guest or viewer posted a message' "$lab/host.log"; then exit 1; fi
fi
if grep -Fq 'Fixture received' "$lab/host.log"; then exit 1; fi
grep -E 'Test Case .* passed|TEST SUCCEEDED' "$lab/xcode.log"

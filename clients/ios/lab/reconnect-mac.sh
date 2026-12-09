#!/usr/bin/env bash
# Run on a Mac against an already booted disposable simulator. Only the
# loopback test fixture's control traffic is interrupted.
set -euo pipefail
if [[ $# != 1 ]]; then printf 'Usage: %s DISPOSABLE_SIMULATOR_UDID\n' "$0" >&2; exit 2; fi
sim=$1
ios=$(cd "$(dirname "$0")/.." && pwd)
mac=$(cd "$ios/../macos" && pwd)
checks=$mac/build/viewer-checks
if [[ ! -x "$checks" ]]; then printf 'Build the Mac fixture with clients/macos/build.sh --checks first.\n' >&2; exit 2; fi
cd "$ios"
./build-rust.sh
xcodegen generate
lab=$(mktemp -d "${TMPDIR:-/tmp}/sl-ios-reconnect.XXXXXXXX")
printf 'Reconnect test logs: %s\n' "$lab"
pids=()
clear_markers() {
    if [[ -n ${runner:-} ]]; then
        rm -f "$runner/tmp/streetlight-approve" "$runner/tmp/streetlight-drop-ready" "$runner/tmp/streetlight-drop-observed"
    fi
}
cleanup() {
    if (( ${#pids[@]} )); then kill "${pids[@]}" 2>/dev/null || true; fi
    clear_markers
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
runner=$(xcrun simctl get_app_container "$sim" dev.streetlight.StreetlightUITests.xctrunner data 2>/dev/null || true)
clear_markers
mkdir "$lab/trust"
mkfifo "$lab/approval"
exec 9<>"$lab/approval"
# XCTest can spend up to a minute waiting for each simulator animation to idle.
STREETLIGHT_FIXTURE_SECONDS=600 "$checks" --host-fixture 48990 48991 "$lab/trust" <&9 >"$lab/host.log" 2>&1 &
server=$!
pids+=("$server")
python3 "$mac/Tests/control-drop.py" 48992 48990 "$lab/drop" >"$lab/proxy.log" 2>&1 &
relay=$!
pids+=("$relay")
for _ in {1..40}; do
    if grep -q 'ready control=' "$lab/host.log"; then break; fi
    kill -0 "$server"
    sleep 0.25
done
grep -q 'ready control=' "$lab/host.log"
kill -0 "$relay"
test_case=testFixturePairAndPinnedReconnect
if [[ ${STREETLIGHT_TEST_AUDIO:-0} == 1 ]]; then
    test_case=testFixtureStartsMutedAndAudioDoesNotInterruptVideo
fi
TEST_RUNNER_STREETLIGHT_TEST_HOST=127.0.0.1:48992 TEST_RUNNER_STREETLIGHT_TEST_CONTROL_DROP=1 \
TEST_RUNNER_STREETLIGHT_TEST_AUDIO="${STREETLIGHT_TEST_AUDIO:-0}" \
xcodebuild -project Streetlight.xcodeproj -scheme Streetlight -destination "id=$sim" \
    -derivedDataPath "${STREETLIGHT_IOS_DERIVED_DATA:-$ios/build/reconnect}" -parallel-testing-enabled NO \
    -only-testing:"StreetlightUITests/ViewerSmoke/$test_case" \
    CODE_SIGNING_ALLOWED=NO test >"$lab/xcode.log" 2>&1 &
test_pid=$!
pids+=("$test_pid")
while kill -0 "$test_pid" 2>/dev/null; do
    runner=$(xcrun simctl get_app_container "$sim" dev.streetlight.StreetlightUITests.xctrunner data 2>/dev/null || true)
    if [[ -n "$runner" ]]; then
        if [[ -s "$runner/tmp/streetlight-approve" ]]; then
            { cat "$runner/tmp/streetlight-approve"; printf '\n'; } >&9
            rm "$runner/tmp/streetlight-approve"
        fi
        if [[ -f "$runner/tmp/streetlight-drop-ready" ]]; then
            touch "$lab/drop"
            rm "$runner/tmp/streetlight-drop-ready"
        fi
        if [[ -f "$runner/tmp/streetlight-drop-observed" ]]; then
            rm -f "$lab/drop" "$runner/tmp/streetlight-drop-observed"
            touch "$lab/drop-observed"
        fi
    fi
    sleep 0.25
done
if ! wait "$test_pid"; then tail -70 "$lab/xcode.log"; exit 1; fi
if [[ $test_case == testFixturePairAndPinnedReconnect ]]; then test -e "$lab/drop-observed"; fi
grep -E 'Test Case .* passed|TEST SUCCEEDED' "$lab/xcode.log"

#!/usr/bin/env bash
# Exercise the largest text category on a booted, disposable simulator.
set -euo pipefail
if [[ $# != 2 ]]; then
    printf 'Usage: %s SIMULATOR_UDID LOOPBACK_CONTROL_PORT\n' "$0" >&2
    exit 2
fi
sim=$1
port=$2
[[ $port =~ ^[0-9]{4,5}$ ]] && (( 10#$port > 1023 && 10#$port < 65535 ))
xcrun simctl list devices booted | grep -F "($sim) (Booted)" >/dev/null
ios=$(cd "$(dirname "$0")/.." && pwd)
checks=${STREETLIGHT_MAC_ACCESSIBILITY_FIXTURE:-$ios/../macos/build/viewer-checks}
if [[ ! -x $checks || ! -d $ios/StreetlightCore.xcframework ]]; then
    printf 'Build the iOS XCFramework and the macOS viewer-checks fixture first.\n' >&2
    exit 2
fi
lab=$(mktemp -d "${TMPDIR:-/tmp}/sl-ios-a11y.XXXXXXXX")
printf 'Accessibility test logs: %s\n' "$lab"
old_size=$(xcrun simctl ui "$sim" content_size)
case "$old_size" in unknown|unsupported|"") exit 2 ;; esac
runner=
server=
test_pid=
get_runner() { xcrun simctl get_app_container "$sim" dev.streetlight.StreetlightUITests.xctrunner data 2>/dev/null || true; }
cleanup() {
    if [[ -n $server ]]; then kill "$server" 2>/dev/null || true; fi
    if [[ -n $test_pid ]]; then kill "$test_pid" 2>/dev/null || true; fi
    if [[ -n $runner ]]; then rm -f "$runner/tmp/streetlight-approve"; fi
    xcrun simctl ui "$sim" content_size "$old_size"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
runner=$(get_runner)
if [[ -n $runner ]]; then rm -f "$runner/tmp/streetlight-approve"; fi
xcrun simctl ui "$sim" content_size accessibility-extra-extra-extra-large
[[ $(xcrun simctl ui "$sim" content_size) == accessibility-extra-extra-extra-large ]]
mkdir "$lab/trust"
mkfifo "$lab/approval"
exec 9<>"$lab/approval"
STREETLIGHT_FIXTURE_SECONDS=360 "$checks" --host-fixture "$port" "$((10#$port + 1))" "$lab/trust" <&9 >"$lab/host.log" 2>&1 &
server=$!
for _ in {1..40}; do
    if grep -q 'ready control=' "$lab/host.log"; then break; fi
    kill -0 "$server"
    sleep .25
done
grep -q 'ready control=' "$lab/host.log"
cd "$ios"
xcodegen generate
TEST_RUNNER_STREETLIGHT_TEST_HOST="127.0.0.1:$port" TEST_RUNNER_STREETLIGHT_TEST_ACCESSIBILITY_TEXT=1 \
    TEST_RUNNER_STREETLIGHT_TEST_ACCESSIBILITY_AUDIT=1 \
    xcodebuild -project Streetlight.xcodeproj -scheme Streetlight -destination "id=$sim" \
    -derivedDataPath "${STREETLIGHT_IOS_DERIVED_DATA:-build/a11y}" -parallel-testing-enabled NO \
    -test-timeouts-enabled YES -default-test-execution-time-allowance 180 \
    -only-testing:StreetlightUITests/ViewerSmoke/testHostPickerAccessibilityAudit \
    -only-testing:StreetlightUITests/ViewerSmoke/testHostPickerRemainsUsableInLandscape \
    -only-testing:StreetlightUITests/ViewerSmoke/testManualPickerAndMalformedAddress \
    -only-testing:StreetlightUITests/ViewerSmoke/testSessionControlsAtAccessibilityTextSize \
    CODE_SIGNING_ALLOWED=NO test >"$lab/xcode.log" 2>&1 &
test_pid=$!
while kill -0 "$test_pid" 2>/dev/null; do
    runner=$(get_runner)
    if [[ -n $runner && -s "$runner/tmp/streetlight-approve" ]]; then
        { cat "$runner/tmp/streetlight-approve"; printf '\n'; } >&9
        rm "$runner/tmp/streetlight-approve"
    fi
    sleep .25
done
if ! wait "$test_pid"; then tail -85 "$lab/xcode.log"; exit 1; fi
test_pid=
grep -E 'Test Case .* passed|TEST SUCCEEDED' "$lab/xcode.log"

#!/usr/bin/env bash
# Replaces Streetlight only on a booted disposable iPad simulator.
set -euo pipefail
if [[ $# != 3 ]]; then
    printf 'Usage: %s DISPOSABLE_IPAD_SIMULATOR_UDID LEGACY_SIMULATOR_APP LOOPBACK_CONTROL_PORT\n' "$0" >&2
    exit 2
fi
sim=$1
legacy=$(cd "$(dirname "$2")" && pwd)/$(basename "$2")
port=$3
[[ $port =~ ^[0-9]{4,5}$ ]] && (( 10#$port > 1023 && 10#$port < 65535 ))
xcrun simctl list devices booted | grep -F "($sim) (Booted)" >/dev/null
ios=$(cd "$(dirname "$0")/.." && pwd)
checks=${STREETLIGHT_MAC_UPGRADE_FIXTURE:-$ios/../macos/build/viewer-checks}
derived=${STREETLIGHT_IOS_DERIVED_DATA:-$ios/build/upgrade}
native="$derived/Build/Products/Debug-iphonesimulator/Streetlight.app"
bundle=dev.streetlight.client
runner_bundle=dev.streetlight.StreetlightUITests.xctrunner
info() { /usr/libexec/PlistBuddy -c "Print :$2" "$1/Info.plist"; }
if [[ ! -x $checks || ! -d $ios/StreetlightCore.xcframework ||
      $(info "$legacy" CFBundleIdentifier) != "$bundle" ||
      $(info "$legacy" DTPlatformName) != iphonesimulator ]]; then
    printf 'Prepare the simulator-only legacy app, iOS XCFramework, and Mac viewer-checks fixture.\n' >&2
    exit 2
fi
lab=$(mktemp -d "${TMPDIR:-/tmp}/sl-ios-upgrade.XXXXXXXX")
printf 'Upgrade test logs: %s\n' "$lab"
runner=
server=
test_pid=
state=initial
approvals=0
marker() { printf '%s/streetlight-upgrade-%s' "$runner" "$1"; }
get_runner() { xcrun simctl get_app_container "$sim" "$runner_bundle" data 2>/dev/null || true; }
app_data() { xcrun simctl get_app_container "$sim" "$bundle" data; }
trust() { printf '%s/Library/Application Support/streetlight' "$(app_data)"; }
digest() { shasum -a 256 < "$1" | cut -d ' ' -f 1; }
clear_markers() {
    if [[ -n $runner ]]; then
        rm -f "$runner"/streetlight-upgrade-{legacy,native,retained,reset,reinstall,ready} "$runner/streetlight-approve"
    fi
}
cleanup() {
    if [[ -n $server ]]; then kill "$server" 2>/dev/null || true; fi
    if [[ -n $test_pid ]]; then kill "$test_pid" 2>/dev/null || true; fi
    clear_markers
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
cd "$ios"
xcodegen generate
build=(xcodebuild -project Streetlight.xcodeproj -scheme Streetlight -destination "id=$sim"
       -derivedDataPath "$derived" -parallel-testing-enabled NO CODE_SIGNING_ALLOWED=NO)
if ! "${build[@]}" build-for-testing >"$lab/build.log" 2>&1; then tail -60 "$lab/build.log"; exit 1; fi
[[ $(info "$native" CFBundleIdentifier) == "$bundle" &&
   $(info "$native" DTPlatformName) == iphonesimulator && ! "$native" -ef "$legacy" ]]
runner=$(get_runner)
if [[ -n $runner ]]; then runner="$runner/tmp"; fi
clear_markers
mkdir "$lab/trust"
mkfifo "$lab/approval"
exec 9<>"$lab/approval"
STREETLIGHT_FIXTURE_SECONDS=300 "$checks" --host-fixture "$port" "$((10#$port + 1))" "$lab/trust" <&9 >"$lab/host.log" 2>&1 &
server=$!
for _ in {1..40}; do
    if grep -q 'ready control=' "$lab/host.log"; then break; fi
    kill -0 "$server"
    sleep .25
done
grep -q 'ready control=' "$lab/host.log"
TEST_RUNNER_STREETLIGHT_TEST_HOST="127.0.0.1:$port" TEST_RUNNER_STREETLIGHT_TEST_UPGRADE=1 \
    "${build[@]}" -test-timeouts-enabled YES -default-test-execution-time-allowance 180 \
    -only-testing:StreetlightUITests/ViewerSmoke/testFixtureLegacyUpgradeRetainsTrustAndResetRemovesIt \
    test-without-building >"$lab/xcode.log" 2>&1 &
test_pid=$!
while kill -0 "$test_pid" 2>/dev/null; do
    runner=$(get_runner)
    if [[ -z $runner ]]; then sleep .25; continue; fi
    runner="$runner/tmp"
    if [[ -s "$runner/streetlight-approve" ]]; then
        { cat "$runner/streetlight-approve"; printf '\n'; } >&9
        rm "$runner/streetlight-approve"
        approvals=$((approvals + 1))
    fi
    stage=
    if [[ -f $(marker legacy) && $state == initial ]]; then
        xcrun simctl uninstall "$sim" "$bundle"
        xcrun simctl install "$sim" "$legacy"
        [[ ! -e $(trust)/hosts.json ]]
        xcrun simctl launch "$sim" "$bundle" >/dev/null
        stage=legacy
    elif [[ -f $(marker native) && $state == legacy ]]; then
        previous=$(trust)
        pinned=$(python3 - "$previous/hosts.json" <<'PY'
import json, sys
with open(sys.argv[1]) as src:
    (host,) = json.load(src)["hosts"]
assert set(host) == {"fingerprint", "name", "last_addr"}, "Expected a legacy saved-host record"
print(host["fingerprint"])
PY
)
        original_cert=$(digest "$previous/client.crt.der")
        original_key=$(digest "$previous/client.key.der")
        xcrun simctl install "$sim" "$native"
        [[ $(digest "$(trust)/client.crt.der") == "$original_cert" ]]
        [[ $(digest "$(trust)/client.key.der") == "$original_key" ]]
        stage=native
    elif [[ -f $(marker retained) && $state == native ]]; then
        current=$(trust)
        [[ $(digest "$current/client.crt.der") == "$original_cert" ]]
        [[ $(digest "$current/client.key.der") == "$original_key" ]]
        python3 - "$current/hosts.json" "$pinned" <<'PY'
import json, sys
with open(sys.argv[1]) as src:
    (host,) = json.load(src)["hosts"]
assert host["fingerprint"] == sys.argv[2] and host["last_used"] > 0
PY
        stage=retained
    elif [[ -f $(marker reset) && $state == retained ]]; then
        current=$(trust)
        [[ ! -e "$current/hosts.json" && ! -e "$current/client.key.der" && ! -e "$current/client.crt.der" ]]
        stage=reset
    elif [[ -f $(marker reinstall) && $state == reset ]]; then
        current=$(trust)
        [[ -f "$current/hosts.json" && $(digest "$current/client.crt.der") != "$original_cert" ]]
        xcrun simctl uninstall "$sim" "$bundle"
        [[ ! -e "$current/hosts.json" && ! -e "$current/client.key.der" ]]
        xcrun simctl install "$sim" "$native"
        [[ ! -e $(trust)/hosts.json && ! -e $(trust)/client.crt.der ]]
        stage=reinstall
    fi
    if [[ -n $stage ]]; then
        state=$stage
        rm "$(marker "$stage")"
        touch "$(marker ready)"
        printf 'Verified %s checkpoint\n' "$stage"
    fi
    sleep .25
done
if ! wait "$test_pid"; then tail -90 "$lab/xcode.log"; exit 1; fi
test_pid=
[[ $state == reinstall && $approvals == 2 ]]
grep -E 'Test Case .* passed|TEST SUCCEEDED' "$lab/xcode.log"

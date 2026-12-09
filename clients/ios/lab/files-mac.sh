#!/usr/bin/env bash
# Disposable simulator only. The host uses test directories under one scratch root.
set -euo pipefail
if [[ $# != 3 ]]; then printf 'Usage: %s SIMULATOR_UDID FRESH_LOOPBACK_PORT {roundtrip|revoke|cancel}\n' "$0" >&2; exit 2; fi
sim=$1
port=$2
mode=$3
xcrun simctl list devices | grep -F "($sim) (Booted)" >/dev/null
[[ $port =~ ^[0-9]{4,5}$ ]] && (( port > 1023 && port < 65536 ))
case $mode in roundtrip|revoke|cancel) ;; *) exit 2 ;; esac
root=$(cd "$(dirname "$0")/../../.." && pwd)
lab=$(mktemp -d "${TMPDIR:-/tmp}/sl-ios-files.XXXXXXXX")
printf 'File exchange logs: %s\n' "$lab"
cd "$root"
target=${CARGO_TARGET_DIR:-$root/target}
native=${STREETLIGHT_TEST_NATIVE_MAC_FILES:-0}
mkdir -p "$lab/file-offer/files/empty" "$lab/viewer-source/nested/empty"
dd if=/dev/urandom of="$lab/file-offer/files/host.bin" bs=1024 count=161 2>/dev/null
printf 'Desktop sibling\n' > "$lab/file-offer/notes.txt"
dd if=/dev/urandom of="$lab/viewer-source/nested/viewer.bin" bs=1024 count=147 2>/dev/null
printf 'Viewer sibling\n' > "$lab/viewer-source/notes.txt"
if [[ $native == 1 ]]; then
    checks=${STREETLIGHT_MAC_FILES_FIXTURE:-$root/clients/macos/build/viewer-checks}
    if [[ ! -x $checks ]]; then printf 'Build the Mac host fixture with clients/macos/build.sh --checks.\n' >&2; exit 2; fi
    if [[ $mode == revoke ]]; then
        dd if=/dev/zero of="$lab/file-offer/files/host.bin" bs=1048576 count=32 2>/dev/null
    fi
    mkfifo "$lab/approval"
    exec 9<>"$lab/approval"
    "$checks" --host-files-fixture "$port" "$((10#$port + 1))" "$lab" "$mode" <&9 >"$lab/host.log" 2>&1 &
    ready_pattern='ready control='
else
    cargo build --locked -p streetlight-client-android-jni --example android_bridge_lab
    ffmpeg -v error -f lavfi -i testsrc2=size=1280x720:rate=30 -frames:v 1 -c:v libx264 \
        -threads 2 -preset ultrafast -tune zerolatency -x264-params repeat-headers=1 -f h264 "$lab/pattern.h264"
    STREETLIGHT_TEST_FILES="$mode" STREETLIGHT_ANDROID_TEST_PIN_FILE="$lab/approve" STREETLIGHT_ANDROID_TEST_AVC="$lab/pattern.h264" \
        "$target/debug/examples/android_bridge_lab" "127.0.0.1:$port" "$lab" >"$lab/host.log" 2>&1 &
    ready_pattern='Android bridge test fixture'
fi
server=$!
test_pid=
runner=
app_tmp=
clear_markers() { if [[ -n "$runner" ]]; then rm -f "$runner"/tmp/streetlight-{approve,files-setup,files-ready,files-grant,files-granted}; fi; }
trap 'kill "$server" 2>/dev/null || true; wait "$server" 2>/dev/null || true; if [[ -n "$test_pid" ]]; then kill "$test_pid" 2>/dev/null || true; fi; clear_markers; rm -f "$lab/approve" "$lab/approve.tmp"' EXIT
for _ in {1..40}; do
    if grep -q "$ready_pattern" "$lab/host.log"; then break; fi
    kill -0 "$server"
    sleep .25
done
grep -q "$ready_pattern" "$lab/host.log"
cd "$root/clients/ios"
./build-rust.sh
xcodegen generate
get_runner() { xcrun simctl get_app_container "$sim" dev.streetlight.StreetlightUITests.xctrunner data 2>/dev/null || true; }
runner=$(get_runner)
clear_markers
TEST_RUNNER_STREETLIGHT_TEST_HOST="127.0.0.1:$port" TEST_RUNNER_STREETLIGHT_TEST_FILES="$mode" \
    TEST_RUNNER_STREETLIGHT_TEST_NATIVE_MAC_FILES="$native" \
    xcodebuild -project Streetlight.xcodeproj -scheme Streetlight -destination "id=$sim" \
    -derivedDataPath "${STREETLIGHT_IOS_DERIVED_DATA:-build/files}" -parallel-testing-enabled NO \
    -test-timeouts-enabled YES -default-test-execution-time-allowance 180 \
    -only-testing:StreetlightUITests/ViewerSmoke/testFixtureFileTransferUsesScopedStaging \
    CODE_SIGNING_ALLOWED=NO test >"$lab/xcode.log" 2>&1 &
test_pid=$!
while kill -0 "$test_pid" 2>/dev/null; do
    runner=$(get_runner)
    if [[ -n "$runner" && -s "$runner/tmp/streetlight-approve" ]]; then
        if [[ $native == 1 ]]; then
            { cat "$runner/tmp/streetlight-approve"; printf '\n'; } >&9
        else
            cp "$runner/tmp/streetlight-approve" "$lab/approve.tmp"
            mv "$lab/approve.tmp" "$lab/approve"
        fi
        rm "$runner/tmp/streetlight-approve"
    fi
    if [[ $native == 1 && -n "$runner" && -f "$runner/tmp/streetlight-files-grant" ]] && grep -qF 'Fixture file policy saved' "$lab/host.log"; then
        rm "$runner/tmp/streetlight-files-grant"
        touch "$runner/tmp/streetlight-files-granted"
    fi
    if [[ -n "$runner" && -f "$runner/tmp/streetlight-files-setup" ]]; then
        rm "$runner/tmp/streetlight-files-setup"
        app_tmp=$(xcrun simctl get_app_container "$sim" dev.streetlight.client data)/tmp
        rm -rf "${app_tmp:?}/streetlight-lab-send" "$app_tmp/streetlight-lab-save"
        cp -R "$lab/viewer-source" "$app_tmp/streetlight-lab-send"
        mkdir -p "$app_tmp/streetlight-lab-save/file-offer"
        printf 'Keep original\n' > "$app_tmp/streetlight-lab-save/file-offer/original"
        touch "$runner/tmp/streetlight-files-ready"
    fi
    sleep .25
done
if ! wait "$test_pid"; then tail -85 "$lab/xcode.log"; exit 1; fi
test_pid=
test -n "$app_tmp"
test -z "$(find "$app_tmp" -maxdepth 1 -name 'streetlight-file-*' -print -quit)"
if grep -Fq 'Fixture received' "$lab/host.log"; then exit 1; fi
[[ $(grep -cF 'Fixture video H264 1280x720@30' "$lab/host.log") == $((1 + native)) ]]
case $mode in
    roundtrip)
        diff -r "$lab/viewer-source" "$lab/upload"
        diff -r "$lab/file-offer" "$app_tmp/streetlight-lab-save/Copy of file-offer"
        [[ $(cat "$app_tmp/streetlight-lab-save/file-offer/original") == 'Keep original' ]]
        if [[ $native != 1 ]]; then [[ $(grep -cF 'Fixture file download chunk' "$lab/host.log") -ge 3 ]]; fi
        grep -qF 'Fixture file complete ToHost' "$lab/host.log"
        grep -qF 'Fixture file complete ToViewer' "$lab/host.log"
        ;;
    revoke)
        if [[ $native != 1 ]]; then grep -qF 'Fixture file download chunk 65536' "$lab/host.log"; fi
        grep -qF 'Fixture file grant revoked during read' "$lab/host.log"
        if grep -qF 'Fixture file complete ToViewer' "$lab/host.log"; then exit 1; fi
        ;;
    cancel)
        grep -qF 'Fixture file transfer cancelled' "$lab/host.log"
        test ! -e "$lab/upload"
        ;;
esac
grep -E 'Test Case .* passed|TEST SUCCEEDED' "$lab/xcode.log"

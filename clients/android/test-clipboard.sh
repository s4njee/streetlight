#!/usr/bin/env bash
# Exercise grants against an in-memory host clipboard. The optional UI test
# touches the actual Android clipboard only on a disposable emulator.
set -euo pipefail
if (( $# < 2 || $# > 3 )) || [[ ${3:-wire} != wire && ${3:-wire} != ui ]]; then
    printf 'Usage: %s DEVICE_SERIAL WORKSTATION_LAN_IPV4 [wire|ui]\n' "$0" >&2
    exit 2
fi
serial=$1
host=$2
mode=${3:-wire}
if [[ $mode == ui ]]; then [[ $serial =~ ^emulator-[0-9]+$ ]]; fi
repo=$(cd "$(dirname "$0")/../.." && pwd)
build=$repo/clients/android/app/build
if [[ -n ${STREETLIGHT_ANDROID_BUILD_DIR:-} ]]; then
    build=$STREETLIGHT_ANDROID_BUILD_DIR/app
fi
scratch=$(mktemp -d "${TMPDIR:-/tmp}/streetlight-clipboard-wire.XXXXXXXX")
printf 'Evidence directory: %s\n' "$scratch"
cd "$repo"
cargo build --locked -p streetlight-client-android-jni --example android_bridge_lab
target=${CARGO_TARGET_DIR:-"$repo/target"}
timeout 40s adb -s "$serial" install --no-streaming -r "$build"/outputs/apk/debug/app-debug.apk
timeout 40s adb -s "$serial" install --no-streaming -r "$build"/outputs/apk/androidTest/debug/app-debug-androidTest.apk
endpoint=$host:48788
fixture_env=(STREETLIGHT_ANDROID_TEST_PIN=7624 "STREETLIGHT_ANDROID_TEST_CLIPBOARD_REVOKE=$scratch/revoke")
test_class=ClipboardTest
expected_tests=2
if [[ $mode == ui ]]; then
    ffmpeg -v error -f lavfi -i testsrc2=size=1280x720:rate=30 -frames:v 1 -c:v libx264 -threads 2 \
        -preset ultrafast -tune zerolatency -x264-params repeat-headers=1 -f h264 "$scratch/pattern.h264"
    fixture_env=("STREETLIGHT_ANDROID_TEST_PIN_FILE=$scratch/approve" "STREETLIGHT_ANDROID_TEST_AVC=$scratch/pattern.h264")
    test_class=ClipboardUiTest
    expected_tests=1
fi
env "${fixture_env[@]}" STREETLIGHT_ANDROID_TEST_CLIPBOARD=1 \
    "$target/debug/examples/android_bridge_lab" "$endpoint" "$scratch" >"$scratch/host.log" 2>&1 &
fixture=$!
logger=
reader=
trap 'for pid in "$fixture" "$reader" "$logger"; do if [[ -n "$pid" ]]; then kill "$pid" 2>/dev/null || true; fi; done' EXIT
for _ in {1..20}; do
    if grep -q '^Android bridge test fixture' "$scratch/host.log"; then break; fi
    kill -0 "$fixture"
    sleep .1
done
grep -q '^Android bridge test fixture' "$scratch/host.log"
tag=${scratch##*/}
mkfifo "$scratch/log.pipe"
adb -s "$serial" logcat -T 1 -v brief -s StreetlightClipboard:I >"$scratch/log.pipe" &
logger=$!
(
    while IFS= read -r line; do
        if [[ $line =~ FIXTURE_CLIPBOARD_REVOKE[[:space:]]+${tag}$ ]]; then
            touch "$scratch/revoke"
            break
        elif [[ $line =~ CLIPBOARD_UI_PIN[[:space:]]+${tag}[[:space:]]+([0-9]{4}) ]]; then
            printf '%s\n' "${BASH_REMATCH[1]}" >"$scratch/approve.new"
            mv "$scratch/approve.new" "$scratch/approve"
            break
        fi
    done <"$scratch/log.pipe"
) &
reader=$!
timeout 60s adb -s "$serial" shell am instrument -w -r -e class "dev.streetlight.android.$test_class" \
    -e clipboardFixture "$endpoint" -e fixtureRunTag "$tag" -e clipboardPin 7624 \
    dev.streetlight.android.debug.test/androidx.test.runner.AndroidJUnitRunner | tee "$scratch/tablet.txt"
if [[ $expected_tests == 1 ]]; then
    grep -q '^OK (1 test)' "$scratch/tablet.txt"
    grep -q '^INSTRUMENTATION_STATUS_CODE: 0$' "$scratch/tablet.txt"
else
    grep -q '^OK (2 tests)' "$scratch/tablet.txt"
    grep -q '^Fixture clipboard revoked$' "$scratch/host.log"
fi
test "$(grep -c '^Fixture clipboard read$' "$scratch/host.log")" = 2
test "$(grep -c '^Fixture clipboard write$' "$scratch/host.log")" = 1
cat "$scratch/host.log"

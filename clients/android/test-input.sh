#!/usr/bin/env bash
# Validate the physical Android viewer against a packet logger, not a desktop.
set -euo pipefail

if (( $# != 2 )); then
    printf 'Usage: %s TABLET_SERIAL WORKSTATION_LAN_IPV4\n' "$0" >&2
    exit 2
fi
serial=$1
endpoint=$2:48778
repo=$(cd "$(dirname "$0")/../.." && pwd)
build=${STREETLIGHT_ANDROID_BUILD_DIR:-"$repo/clients/android"}/app
if [[ -z ${STREETLIGHT_ANDROID_BUILD_DIR:-} ]]; then
    build=$build/build
fi
scratch=$(mktemp -d "${TMPDIR:-/tmp}/streetlight-input.XXXXXXXX")
printf 'Evidence directory: %s\n' "$scratch"
cd "$repo"
cargo build --locked -p streetlight-client-android-jni --example android_bridge_lab
target=${CARGO_TARGET_DIR:-"$repo/target"}
ffmpeg -v error -f lavfi -i testsrc2=size=1280x720:rate=30 -frames:v 1 -c:v libx264 -threads 2 \
    -preset ultrafast -tune zerolatency -x264-params repeat-headers=1 -f h264 "$scratch/pattern.h264"

adb -s "$serial" install -r "$build"/outputs/apk/debug/app-debug.apk
adb -s "$serial" install -r "$build"/outputs/apk/androidTest/debug/app-debug-androidTest.apk
STREETLIGHT_ANDROID_TEST_AVC="$scratch/pattern.h264" \
    STREETLIGHT_ANDROID_TEST_PIN_FILE="$scratch/approve" \
    "$target/debug/examples/android_bridge_lab" "$endpoint" "$scratch" >"$scratch/host.log" 2>&1 &
fixture=$!
reader=
logger=
trap 'for pid in "$fixture" "$reader" "$logger"; do if [[ -n "$pid" ]]; then kill "$pid" 2>/dev/null || true; fi; done' EXIT
tag=${scratch##*/}
mkfifo "$scratch/log.pipe"
adb -s "$serial" logcat -T 1 -v brief -s StreetlightInput:I >"$scratch/log.pipe" &
logger=$!
(
    while IFS= read -r line; do
        if [[ $line =~ FIXTURE_PAIR_PIN[[:space:]]+${tag}[[:space:]]+([0-9]{4}) ]]; then
            printf '%s\n' "${BASH_REMATCH[1]}" >"$scratch/approve.new"
            mv "$scratch/approve.new" "$scratch/approve"
            break
        fi
    done <"$scratch/log.pipe"
) &
reader=$!
for _ in {1..20}; do
    if grep -q '^Android bridge test fixture' "$scratch/host.log"; then break; fi
    kill -0 "$fixture"
    sleep .1
done
timeout 45s adb -s "$serial" shell am instrument -w -r -e class dev.streetlight.android.InputViewportTest \
    -e syntheticInputHost "$endpoint" -e fixtureRunTag "$tag" \
    dev.streetlight.android.debug.test/androidx.test.runner.AndroidJUnitRunner | tee "$scratch/tablet.txt"
grep -q '^OK (2 tests)' "$scratch/tablet.txt"
cat "$scratch/host.log"

# Exclude positions, whose exact values depend on the device's window size.
# Require exactly one right-click and two left presses (tap and drag). Extra
# input from the view-only tap, after blur or into the all-display gap fails.
sed -n 's/^Fixture received //p' "$scratch/host.log" | sed -E '/^MouseAbs \{/d; s/^(Touch \{ id: [0-9]+, phase: [A-Za-z]+),.*/\1/; s/^Scroll .*/Scroll/' >"$scratch/events.txt"
diff -u - "$scratch/events.txt" <<'EVENTS'
MouseButton { button: Left, down: true }
MouseButton { button: Left, down: false }
MouseButton { button: Right, down: true }
MouseButton { button: Right, down: false }
Scroll
Key { code: 29, down: true }
Key { code: 46, down: true }
Key { code: 46, down: false }
Key { code: 29, down: false }
MouseButton { button: Left, down: true }
MouseButton { button: Left, down: false }
Key { code: 35, down: true }
Key { code: 35, down: false }
Key { code: 23, down: true }
Key { code: 23, down: false }
Key { code: 42, down: true }
Key { code: 2, down: true }
Key { code: 2, down: false }
Key { code: 42, down: false }
Key { code: 14, down: true }
Key { code: 14, down: false }
Key { code: 28, down: true }
Key { code: 28, down: false }
Key { code: 42, down: true }
Key { code: 42, down: false }
Touch { id: 0, phase: Down
Touch { id: 0, phase: Up
EVENTS
grep -q '^Fixture display All$' "$scratch/host.log"

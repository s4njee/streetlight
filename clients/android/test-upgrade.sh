#!/usr/bin/env bash
# Installs and uninstalls the debug app on an explicitly selected disposable AVD.
set -euo pipefail
if (( $# != 4 )) || [[ ! $1 =~ ^emulator-[0-9]+$ ]]; then
    printf 'Usage: %s DISPOSABLE_EMULATOR_SERIAL OLD_DEBUG_APK NEW_DEBUG_APK NEW_TEST_APK\n' "$0" >&2
    exit 2
fi
serial=$1
old=$2
new=$3
test_apk=$4
[[ $(adb -s "$serial" shell getprop ro.kernel.qemu | tr -d '\r') == 1 ]]
for apk in "$old" "$new" "$test_apk"; do [[ -f "$apk" ]]; done
repo=$(cd "$(dirname "$0")/../.." && pwd)
scratch=$(mktemp -d "${TMPDIR:-/tmp}/streetlight-upgrade.XXXXXXXX")
printf 'Evidence directory: %s\n' "$scratch"
cd "$repo"
cargo build --locked -p streetlight-client-android-jni --example android_bridge_lab
target=${CARGO_TARGET_DIR:-"$repo/target"}
STREETLIGHT_ANDROID_TEST_PIN=7624 "$target/debug/examples/android_bridge_lab" 127.0.0.1:48784 "$scratch" >"$scratch/host.log" 2>&1 &
fixture=$!
trap 'kill "$fixture" 2>/dev/null || true' EXIT
for _ in {1..20}; do
    if grep -q '^Android bridge test fixture' "$scratch/host.log"; then break; fi
    kill -0 "$fixture"
    sleep .1
done
grep -q '^Android bridge test fixture' "$scratch/host.log"

run_stage() {
    local stage=$1
    timeout 25s adb -s "$serial" shell am instrument -w -r -e class dev.streetlight.android.UpgradePersistenceTest \
        -e upgradeFixture 10.0.2.2:48784 -e upgradePin 7624 -e upgradeStage "$stage" \
        dev.streetlight.android.debug.test/androidx.test.runner.AndroidJUnitRunner | tee "$scratch/$stage.txt"
    grep -q '^OK (1 test)' "$scratch/$stage.txt"
    grep -q '^INSTRUMENTATION_STATUS_CODE: 0$' "$scratch/$stage.txt"
}
adb -s "$serial" install -r "$old"
adb -s "$serial" install -r "$test_apk"
run_stage seed
adb -s "$serial" install -r "$new"
run_stage verify
adb -s "$serial" uninstall dev.streetlight.android.debug
adb -s "$serial" install "$new"
adb -s "$serial" install -r "$test_apk"
run_stage fresh

#!/usr/bin/env bash
# Sign the arm64 release APK for direct distribution. Never use the debug key.
set -euo pipefail
if (( $# != 2 )); then
    printf 'Usage: %s UNSIGNED_RELEASE_APK SIGNED_OUTPUT_APK\n' "$0" >&2
    exit 2
fi
: "${ANDROID_HOME:?Set ANDROID_HOME to the Android SDK}"
: "${STREETLIGHT_ANDROID_KEYSTORE:?Set the external beta keystore path}"
: "${STREETLIGHT_ANDROID_KEY_ALIAS:?Set the beta key alias}"
: "${STREETLIGHT_ANDROID_STORE_PASSWORD:?Set the keystore password in the environment}"
: "${STREETLIGHT_ANDROID_KEY_PASSWORD:?Set the key password in the environment}"
tools=$ANDROID_HOME/build-tools/36.0.0
unsigned=$1
output=$2
[[ -f "$unsigned" && ! -e "$output" && -r "$STREETLIGHT_ANDROID_KEYSTORE" ]]
metadata=$("$tools/aapt2" dump badging "$unsigned")
if [[ $metadata != "package: name='dev.streetlight.android'"* ||
      $metadata == *"application-debuggable"* ||
      $metadata != *"native-code: 'arm64-v8a'"* || $metadata == *"'x86_64'"* ]]; then
    printf 'Use the non-debuggable dev.streetlight.android arm64 release APK.\n' >&2
    exit 1
fi
if "$tools/apksigner" verify "$unsigned" >/dev/null 2>&1; then
    printf 'The input APK is already signed. Use a fresh unsigned release APK.\n' >&2
    exit 1
fi
work=$(mktemp -d "${TMPDIR:-/tmp}/streetlight-sign.XXXXXXXX")
cleanup() {
    if [[ -f "$work/aligned.apk" ]]; then unlink "$work/aligned.apk"; fi
    if [[ -f "$work/check.apk" ]]; then unlink "$work/check.apk"; fi
    if [[ -f "$work/check.apk.idsig" ]]; then unlink "$work/check.apk.idsig"; fi
    rmdir "$work"
}
trap cleanup EXIT
"$tools/zipalign" -P 16 4 "$unsigned" "$work/aligned.apk"
"$tools/apksigner" sign --ks "$STREETLIGHT_ANDROID_KEYSTORE" --ks-key-alias "$STREETLIGHT_ANDROID_KEY_ALIAS" \
    --ks-pass env:STREETLIGHT_ANDROID_STORE_PASSWORD --key-pass env:STREETLIGHT_ANDROID_KEY_PASSWORD \
    --out "$work/check.apk" "$work/aligned.apk"
"$tools/apksigner" verify --print-certs "$work/check.apk"
"$tools/zipalign" -c -P 16 4 "$work/check.apk"
install -m 0644 "$work/check.apk" "$output"

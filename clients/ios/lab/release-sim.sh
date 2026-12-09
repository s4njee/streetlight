#!/usr/bin/env bash
# Build and inspect an unsigned Release app. Optional IDs are booted simulators, never devices.
set -euo pipefail
ios=$(cd "$(dirname "$0")/.." && pwd)
derived=${STREETLIGHT_IOS_DERIVED_DATA:-"$ios/build/release-sim"}
case "$derived" in /*) ;; *) derived="$ios/$derived" ;; esac
bundle=dev.streetlight.client
if [[ ! -d "$ios/StreetlightCore.xcframework" ]]; then
    printf 'Build the StreetlightCore XCFramework first.\n' >&2
    exit 2
fi
if (( $# )); then
    booted=$(xcrun simctl list devices booted)
    for sim in "$@"; do
        if [[ ! "$sim" =~ ^[[:xdigit:]-]{36}$ ]] || ! grep -F "($sim) (Booted)" <<<"$booted" >/dev/null; then
            printf 'Provide only booted simulator UUIDs.\n' >&2
            exit 2
        fi
    done
fi
cd "$ios"
xcodegen generate
xcode=(xcodebuild -project Streetlight.xcodeproj -scheme Streetlight -configuration Release
    -destination 'generic/platform=iOS Simulator' -derivedDataPath "$derived" \
    CODE_SIGNING_ALLOWED=NO)
"${xcode[@]}" build
app="$derived/Build/Products/Release-iphonesimulator/Streetlight.app"
python3 - "$app" "$ios/Streetlight/PrivacyInfo.xcprivacy" "$bundle" "${xcode[@]}" <<'PY'
import json
from pathlib import Path
import plistlib
import re
import subprocess
import sys

app, manifest_source = map(Path, sys.argv[1:3])
def check(condition, detail):
    if not condition:
        raise SystemExit(f"Release bundle check failed: {detail}")

def plist(path):
    with path.open("rb") as handle:
        return plistlib.load(handle)

info = plist(app / "Info.plist")
settings = json.loads(subprocess.check_output([*sys.argv[4:], "-showBuildSettings", "-json"]))
settings, = (item["buildSettings"] for item in settings if item["target"] == "Streetlight")
check(info.get("CFBundleIdentifier") == sys.argv[3], "unexpected app ID")
check(info.get("CFBundleShortVersionString") == settings["MARKETING_VERSION"], "marketing version differs from build settings")
check(info.get("CFBundleVersion") == settings["CURRENT_PROJECT_VERSION"], "build number differs from build settings")
check(info.get("DTPlatformName") == "iphonesimulator", "not a simulator package")
check(info.get("MinimumOSVersion") == "17.0", "deployment target is not the planned baseline")
check(set(info.get("UIDeviceFamily", ())) == {1, 2}, "must support iPhone and iPad")
check(info.get("NSLocalNetworkUsageDescription"), "missing local network purpose")
check("_streetlight._udp" in info.get("NSBonjourServices", ()), "missing Bonjour service")
check(info.get("UILaunchScreen", {}).get("UIColorName") == "LaunchBackground", "missing launch screen")
check(info.get("CFBundleIcons", {}).get("CFBundlePrimaryIcon", {}).get("CFBundleIconName") == "AppIcon",
      "compiled primary app icon is missing")
check((app / "Assets.car").is_file(), "compiled asset catalog is missing")
check(plist(app / "PrivacyInfo.xcprivacy") == plist(manifest_source), "privacy manifest differs from source")
binary = app / info["CFBundleExecutable"]
build = subprocess.check_output(["xcrun", "vtool", "-show-build", str(binary)], text=True)
check(re.search(r"\bplatform IOSSIMULATOR\b", build), "not a native Apple simulator executable")
print(f"Verified Release {info['CFBundleShortVersionString']} build {info['CFBundleVersion']} for {sys.argv[3]}")
PY
printf '%s\n' "$app"
for sim in "$@"; do
    xcrun simctl terminate "$sim" "$bundle" 2>/dev/null || true
    xcrun simctl install "$sim" "$app"
    xcrun simctl launch "$sim" "$bundle"
done

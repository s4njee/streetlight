#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")"
mac_dir=$PWD
root=$(cd ../.. && pwd)
case "$(uname -m)" in
    arm64) arch=arm64; rust_target=aarch64-apple-darwin ;;
    x86_64) arch=x86_64; rust_target=x86_64-apple-darwin ;;
    *) echo 'Build on an Apple silicon or Intel Mac.' >&2; exit 1 ;;
esac
if [[ $(uname -s) != Darwin ]]; then echo 'The macOS SDK is required.' >&2; exit 1; fi
export MACOSX_DEPLOYMENT_TARGET=14.0
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$root/target}"
app_dir="${STREETLIGHT_MAC_BUILD_DIR:-$mac_dir/build}"
if [[ $app_dir != /* ]]; then app_dir="$mac_dir/$app_dir"; fi
app="$app_dir/Streetlight.app"
mkdir -p "$app/Contents/MacOS"
cp Info.plist "$app/Contents/Info.plist"
cargo build --manifest-path "$root/Cargo.toml" --locked -p streetlight-client-core --release --target "$rust_target"
cargo build --manifest-path "$root/Cargo.toml" --locked -p streetlight-host-core --features desktop-ffi --release --target "$rust_target"
libs=("$CARGO_TARGET_DIR/$rust_target/release/libstreetlight_client_core.a"
      "$CARGO_TARGET_DIR/$rust_target/release/libstreetlight_host_core.a")
xcrun --sdk macosx swiftc -O -swift-version 5 -target "$arch-apple-macosx14.0" \
    -I "$root/clients/ios/include" -I Include "$root/clients/apple/RemoteDisplays.swift" "$root/clients/apple/AppLauncher.swift" "$root/clients/apple/GameSettings.swift" "$root/clients/apple/FramePacing.swift" "$root/clients/apple/HostPointer.swift" \
    "$root/clients/apple/ControllerInput.swift" "$root/clients/apple/SpeakerLayout.swift" "$root/clients/apple/RichClipboard.swift" "$root/clients/apple/FileJobs.swift" "$root/clients/apple/FullChroma.swift" "$root/clients/apple/ViewerRoom.swift" "$root/clients/apple/Recording.swift" "$root/clients/apple/ViewerMicrophone.swift" "$root/clients/apple/PrivacyScreen.swift" "$root/clients/apple/NetworkTest.swift" "$root/clients/apple/StreamHealth.swift" "$root/clients/apple/PairingLink.swift" Sources/*.swift "${libs[@]}" \
    -framework Security -framework SystemConfiguration -lresolv -lc++ \
    -o "$app/Contents/MacOS/Streetlight"
codesign --force --sign - "$app"
codesign --verify --strict "$app"
printf '%s\n' "$app"
if [[ ${1:-} == --checks ]]; then
    xcrun --sdk macosx swiftc -g -swift-version 5 -target "$arch-apple-macosx14.0" -D STREETLIGHT_VIEWER_CHECKS \
        -I "$root/clients/ios/include" -I Include "$root/clients/apple/RemoteDisplays.swift" "$root/clients/apple/AppLauncher.swift" "$root/clients/apple/GameSettings.swift" "$root/clients/apple/FramePacing.swift" "$root/clients/apple/HostPointer.swift" \
        "$root/clients/apple/ControllerInput.swift" "$root/clients/apple/SpeakerLayout.swift" "$root/clients/apple/RichClipboard.swift" "$root/clients/apple/FileJobs.swift" "$root/clients/apple/FullChroma.swift" "$root/clients/apple/ViewerRoom.swift" "$root/clients/apple/Recording.swift" "$root/clients/apple/ViewerMicrophone.swift" "$root/clients/apple/PrivacyScreen.swift" "$root/clients/apple/NetworkTest.swift" "$root/clients/apple/StreamHealth.swift" "$root/clients/apple/PairingLink.swift" Sources/*.swift Tests/ViewerChecks.swift "${libs[@]}" \
        -framework Security -framework SystemConfiguration -lresolv -lc++ -o "$app_dir/viewer-checks"
    "$app_dir/viewer-checks"
fi

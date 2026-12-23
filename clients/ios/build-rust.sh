#!/usr/bin/env bash
# Builds crates/client-core for iOS and packages StreetlightCore.xcframework.
# Run on macOS with Xcode + rustup:  rustup target add aarch64-apple-ios aarch64-apple-ios-sim
set -euo pipefail
cd "$(dirname "$0")"
ROOT=$(cd ../.. && pwd)
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT/target}"
export IPHONEOS_DEPLOYMENT_TARGET=17.0
case "${*:-}" in
  "") targets=(aarch64-apple-ios aarch64-apple-ios-sim) ;;
  --simulator-only) targets=(aarch64-apple-ios-sim) ;;
  *) printf 'Usage: %s [--simulator-only]\n' "$0" >&2; exit 2 ;;
esac
libraries=()
for t in "${targets[@]}"; do
  cargo build --locked --manifest-path "$ROOT/Cargo.toml" -p streetlight-client-core --release --target "$t"
  libraries+=(-library "$CARGO_TARGET_DIR/$t/release/libstreetlight_client_core.a" -headers include)
done
rm -rf StreetlightCore.xcframework
xcodebuild -create-xcframework "${libraries[@]}" -output StreetlightCore.xcframework
echo "built clients/ios/StreetlightCore.xcframework"

#!/usr/bin/env bash
set -euo pipefail
sdk=${1:?usage: build-native.sh ANDROID_SDK CARGO_TARGET_DIR JNI_LIBS_DIR}
target_dir=${2:?missing Cargo target directory}
jni_libs=${3:?missing JNI output directory}
include_emulator=${4:-false}
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(cd "$here/../.." && pwd)"
case "$(uname -s)/$(uname -m)" in
  Linux/x86_64) host=linux-x86_64 ;;
  Darwin/arm64|Darwin/x86_64) host=darwin-x86_64 ;;
  *) echo "Unsupported NDK development host" >&2; exit 1 ;;
esac
bin="$sdk/ndk/28.2.13676358/toolchains/llvm/prebuilt/$host/bin"
linker="$bin/aarch64-linux-android29-clang"
if [[ ! -x "$linker" ]]; then
  echo "Install Android NDK 28.2.13676358 in $sdk" >&2
  exit 1
fi
cd "$here"
export CARGO_TARGET_DIR="$target_dir"
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$linker"
export CC_aarch64_linux_android="$linker"
export ANDROID_NDK_HOME="$sdk/ndk/28.2.13676358"
export ANDROID_PLATFORM=android-29
export AR_aarch64_linux_android="$bin/llvm-ar"
cargo build --locked --manifest-path "$root/Cargo.toml" -p streetlight-client-android-jni \
  --release --target aarch64-linux-android
mkdir -p "$jni_libs/arm64-v8a"
cp "$target_dir/aarch64-linux-android/release/libstreetlight_android.so" "$jni_libs/arm64-v8a/"

if [[ "$include_emulator" == true ]]; then
  linker="$bin/x86_64-linux-android29-clang"
  export CARGO_TARGET_X86_64_LINUX_ANDROID_LINKER="$linker"
  export CC_x86_64_linux_android="$linker"
  export AR_x86_64_linux_android="$bin/llvm-ar"
  cargo build --locked --manifest-path "$root/Cargo.toml" -p streetlight-client-android-jni \
    --release --target x86_64-linux-android
  mkdir -p "$jni_libs/x86_64"
  cp "$target_dir/x86_64-linux-android/release/libstreetlight_android.so" "$jni_libs/x86_64/"
elif [[ -f "$jni_libs/x86_64/libstreetlight_android.so" ]]; then
  unlink "$jni_libs/x86_64/libstreetlight_android.so"
fi

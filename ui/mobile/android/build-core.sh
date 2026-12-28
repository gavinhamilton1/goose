#!/bin/bash
# Builds the Rust core for Android, and its Kotlin bindings.
# Usage: build-core.sh <debug|release> <NDK folder> <Kotlin output> <library output>
set -euo pipefail

folder="$1"
ndk="$2"
kotlin="$3"
libraries="$4"
repo="$(cd "$(dirname "$0")/../../.." && pwd)"
target=aarch64-linux-android
api=31
case "$folder" in
  debug) profile=dev ;;
  release) profile=release ;;
  *) echo "unknown build type $folder" >&2; exit 1 ;;
esac

tools=("$ndk"/toolchains/llvm/prebuilt/*/bin)
clang="${tools[0]}/$target$api-clang"

cd "$repo"
export PATH="$repo/bin:$PATH"
rustup target add "$target" 2>/dev/null
env CC_aarch64_linux_android="$clang" \
  AR_aarch64_linux_android="${tools[0]}/llvm-ar" \
  CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$clang" \
  ANDROID_NDK_ROOT="$ndk" \
  cargo rustc -p goose-mobile --lib --crate-type cdylib --target "$target" --profile "$profile" -- \
  -C link-arg=-Wl,-z,max-page-size=16384 # Android 15 phones may use 16 KB pages.
cargo build -p goose-mobile --lib

mkdir -p "$libraries/arm64-v8a"
cp "target/$target/$folder/libgoose_mobile.so" "$libraries/arm64-v8a/"
case "$(uname)" in
  Darwin) library=libgoose_mobile.dylib ;;
  *) library=libgoose_mobile.so ;;
esac
cargo run -q -p goose-mobile --features bindgen --bin goose-mobile-bindgen -- \
  generate --library "target/debug/$library" --config crates/goose-mobile/uniffi.toml --language kotlin --no-format --out-dir "$kotlin"

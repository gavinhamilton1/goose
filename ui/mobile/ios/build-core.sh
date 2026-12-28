#!/bin/bash
# Builds the Rust core for the platform Xcode is building, and its Swift bindings.
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
repo="$(cd "$here/../../.." && pwd)"
platform="${PLATFORM_NAME:-iphonesimulator}"
case "$platform" in
  iphoneos) target=aarch64-apple-ios ;;
  iphonesimulator) target=aarch64-apple-ios-sim ;;
  *) echo "error: unsupported platform $platform" >&2; exit 1 ;;
esac
profile=dev
folder=debug
if [ "${CONFIGURATION:-Debug}" = Release ]; then
  profile=release
  folder=release
fi

cd "$repo"
# Xcode's variables point at the iPhone SDK, which breaks tools that run on the Mac.
run() {
  env -i HOME="$HOME" USER="${USER:-}" PATH="$repo/bin:/usr/bin:/bin:/usr/sbin:/sbin" \
    IPHONEOS_DEPLOYMENT_TARGET="${IPHONEOS_DEPLOYMENT_TARGET:-17.0}" "$@"
}

run rustup target add "$target" 2>/dev/null
run cargo rustc -p goose-mobile --lib --crate-type staticlib --target "$target" --profile "$profile"
run cargo build -p goose-mobile --lib
bindings="$repo/target/gosling-swift"
run cargo run -q -p goose-mobile --features bindgen --bin goose-mobile-bindgen -- \
  generate --library target/debug/libgoose_mobile.dylib --language swift --no-format --out-dir "$bindings"

# Copying only what changed keeps Xcode's incremental builds quick.
mkdir -p "$here/Generated/$platform"
rsync -c "$bindings"/goose_mobile* "$here/Generated/"
rsync "$repo/target/$target/$folder/libgoose_mobile.a" "$here/Generated/$platform/"

#!/usr/bin/env bash
# Build the Rust core for the iPhone and the Simulator, wrap it as an
# xcframework, and generate its Swift bindings. Xcode's build runs this
# (project.yml's pre-build script); run it by hand after changing the core.
#
#   ios/build-core.sh            release (what the app ships)
#   ios/build-core.sh --debug    faster, for working on the core
#
# Out: ios/build/ShelbiCore.xcframework and ios/Generated/ShelbiCore.swift.
# Local only: iOS never builds on GitHub Actions.
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
MOBILE="$(cd "$HERE/.." && pwd)"
PROFILE=release
FLAG=--release
if [[ "${1:-}" == "--debug" || "${CONFIGURATION:-}" == "Debug" && "${SHELBI_CORE_RELEASE:-0}" != "1" ]]; then
  PROFILE=debug
  FLAG=
fi
# Xcode's build exports its own SDK and toolchain settings, which would
# point cargo's C builds (aws-lc) at the wrong SDK. Start clean.
unset SDKROOT IPHONEOS_DEPLOYMENT_TARGET MACOSX_DEPLOYMENT_TARGET TARGET_DEVICE_PLATFORM_NAME
export IPHONEOS_DEPLOYMENT_TARGET=18.0
export CARGO_INCREMENTAL=0
# Xcode runs scripts with a bare PATH.
export PATH="$HOME/.cargo/bin:/opt/homebrew/bin:/usr/local/bin:$PATH"

cd "$MOBILE"
for target in aarch64-apple-ios aarch64-apple-ios-sim; do
  cargo build -p shelbi-mobile-core --lib $FLAG --target "$target"
done

LIB=libshelbi_mobile_core.a
OUT="$HERE/build"
GEN="$HERE/Generated"
rm -rf "$OUT/bindings" "$OUT/ShelbiCore.xcframework"
mkdir -p "$OUT/bindings" "$GEN"
cargo run -q -p uniffi-bindgen -- generate \
  --library "target/aarch64-apple-ios-sim/$PROFILE/$LIB" \
  --language swift --out-dir "$OUT/bindings"
# The headers and a module map for the C half; the Swift half goes in the app.
mkdir -p "$OUT/bindings/include"
mv "$OUT/bindings/shelbi_mobile_coreFFI.h" "$OUT/bindings/include/"
mv "$OUT/bindings/shelbi_mobile_coreFFI.modulemap" "$OUT/bindings/include/module.modulemap"
cp "$OUT/bindings/shelbi_mobile_core.swift" "$GEN/ShelbiCore.swift"

xcodebuild -create-xcframework \
  -library "target/aarch64-apple-ios/$PROFILE/$LIB" -headers "$OUT/bindings/include" \
  -library "target/aarch64-apple-ios-sim/$PROFILE/$LIB" -headers "$OUT/bindings/include" \
  -output "$OUT/ShelbiCore.xcframework" >/dev/null
echo "ShelbiCore.xcframework ($PROFILE) and Generated/ShelbiCore.swift are ready."

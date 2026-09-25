#!/usr/bin/env bash
# Builds platform/ios/LevelCore.xcframework from crates/level-ffi (macOS with Xcode only).
#   PROFILE=release (default) | dev
set -euo pipefail
cd "$(dirname "$0")/.."

PROFILE="${PROFILE:-release}"
DIR="$PROFILE"; [ "$PROFILE" = "dev" ] && DIR="debug"
export IPHONEOS_DEPLOYMENT_TARGET=17.0

TARGETS=(aarch64-apple-ios aarch64-apple-ios-sim)
rustup target add "${TARGETS[@]}"
for t in "${TARGETS[@]}"; do
  cargo build -p level-ffi --profile "$PROFILE" --target "$t"
done

HEADERS="$(mktemp -d)"
cp crates/level-ffi/include/level.h "$HEADERS/"
# Static libraries don't carry Rust's link directives, so the module map names the system frameworks.
cat > "$HEADERS/module.modulemap" <<'MAP'
module LevelCore {
    header "level.h"
    link "level"
    link framework "Metal"
    link framework "QuartzCore"
    link framework "CoreGraphics"
    link framework "CoreFoundation"
    link framework "Foundation"
    link framework "UIKit"
    export *
}
MAP

OUT=platform/ios/LevelCore.xcframework
rm -rf "$OUT"
xcodebuild -create-xcframework \
  -library "target/aarch64-apple-ios/$DIR/liblevel.a" -headers "$HEADERS" \
  -library "target/aarch64-apple-ios-sim/$DIR/liblevel.a" -headers "$HEADERS" \
  -output "$OUT"
echo "Built $OUT"

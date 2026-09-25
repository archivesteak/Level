#!/usr/bin/env bash
# Local verification (CI only builds iOS). Runs everything else:
#   format, clippy (host + Android), unit and render tests, the C header check, and the Android SDK + demo build.
#   ./scripts/check.sh            everything
#   ./scripts/check.sh --no-android   skip the Gradle build
set -euo pipefail
cd "$(dirname "$0")/.."

NDK="${ANDROID_NDK_HOME:-}"
[ -d "$NDK" ] || NDK="${ANDROID_HOME:-D:/Android/Sdk}/ndk/30.0.16248370"
export ANDROID_NDK_HOME="$NDK"

step() { printf '\n== %s\n' "$*"; }

step "rustfmt"
cargo fmt --all --check
step "clippy (host)"
cargo clippy --workspace --all-targets --locked -- -D warnings
step "clippy (optional features)"
cargo clippy -p level-text -p level --all-targets --features level-text/svg,level/svg --locked -- -D warnings
step "clippy (Android)"
cargo ndk -t arm64-v8a -P 24 clippy -p level-ffi --locked -- -D warnings
step "tests (unit + render)"
cargo test --workspace --locked
step "tests (optional features)"
cargo test -p level-text --features svg --locked --test icon
cargo test -p level --features svg --locked --lib
cargo test -p level-ffi --features svg --locked
step "C header is up to date"
./scripts/gen_header.sh 2>/dev/null
git diff --exit-code crates/level-ffi/include/level.h

if [ "${1:-}" != "--no-android" ]; then
  step "Android SDK + demo"
  (cd platform/android && ./gradlew :demo:assembleDebug :level:lintDebug --console=plain -q)
fi
printf '\nAll checks passed.\n'

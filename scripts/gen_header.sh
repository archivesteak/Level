#!/usr/bin/env bash
# Regenerates crates/level-ffi/include/level.h from the Rust sources with cbindgen 0.29.4.
set -euo pipefail
cd "$(dirname "$0")/.."
cbindgen --config crates/level-ffi/cbindgen.toml --crate level-ffi --output crates/level-ffi/include/level.h crates/level-ffi

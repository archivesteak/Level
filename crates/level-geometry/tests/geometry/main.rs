//! Tests of level-geometry: shapes and invariants, coverage checked with a CPU rasteriser, real fixture tiles, and
//! proptest robustness.

#[path = "../support/mod.rs"]
mod support;

mod fill;
mod fixtures;
mod line;
mod props;

//! Fixture loading shared by the integration tests.

#![allow(dead_code)]

use std::io::Read;
use std::path::{Path, PathBuf};

/// The OpenMapTiles fixtures directory.
pub fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/openmaptiles")
}

/// Gunzips `bytes`.
pub fn gunzip(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    flate2::read::GzDecoder::new(bytes).read_to_end(&mut out).expect("valid gzip");
    out
}

/// Every fixture tile as `("z/x/y", raw protobuf bytes)`, sorted by name.
pub fn fixtures() -> Vec<(String, Vec<u8>)> {
    let mut tiles = Vec::new();
    for z in read_dir(&fixtures_dir()) {
        for x in read_dir(&z) {
            for y in read_dir(&x) {
                let name = y.file_name().unwrap().to_str().unwrap();
                let Some(y_name) = name.strip_suffix(".pbf.gz") else { continue };
                let id = format!("{}/{}/{y_name}", file_name(&z), file_name(&x));
                tiles.push((id, gunzip(&std::fs::read(&y).unwrap())));
            }
        }
    }
    tiles.sort();
    assert!(tiles.len() >= 20, "fixtures missing: found {}", tiles.len());
    tiles
}

/// One fixture tile, e.g. `tile("14/2608/5860")`.
pub fn tile(id: &str) -> Vec<u8> {
    gunzip(&std::fs::read(fixtures_dir().join(format!("{id}.pbf.gz"))).unwrap())
}

/// The densest fixture: downtown Portland at z14.
pub const DENSEST: &str = "14/2608/5860";

fn read_dir(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    entries.map(|e| e.unwrap().path()).collect()
}

fn file_name(path: &Path) -> &str {
    path.file_name().unwrap().to_str().unwrap()
}

//! A minimal MVT reader for tests and benchmarks: layers, geometry types and geometry commands only.
//!
//! Adapted from the research prototype. It is test support, not the engine's decoder (that is `level-mvt`), but it
//! is still bounds-checked throughout, so a corrupt fixture fails with an error instead of a panic.

use std::io::Read;
use std::path::{Path, PathBuf};

/// The input is not a valid vector tile.
#[derive(Debug)]
pub struct DecodeError;

fn varint(buf: &[u8], pos: &mut usize) -> Result<u64, DecodeError> {
    let mut result = 0u64;
    let mut shift = 0;
    loop {
        let b = *buf.get(*pos).ok_or(DecodeError)?;
        *pos += 1;
        result |= u64::from(b & 0x7f) << shift;
        if b < 0x80 {
            return Ok(result);
        }
        shift += 7;
        if shift >= 64 {
            return Err(DecodeError);
        }
    }
}

fn bytes<'a>(buf: &'a [u8], pos: &mut usize) -> Result<&'a [u8], DecodeError> {
    let len = usize::try_from(varint(buf, pos)?).map_err(|_| DecodeError)?;
    let end = pos.checked_add(len).ok_or(DecodeError)?;
    let s = buf.get(*pos..end).ok_or(DecodeError)?;
    *pos = end;
    Ok(s)
}

fn skip(buf: &[u8], pos: &mut usize, wire: u64) -> Result<(), DecodeError> {
    match wire {
        0 => {
            varint(buf, pos)?;
        }
        1 => *pos += 8,
        2 => {
            bytes(buf, pos)?;
        }
        5 => *pos += 4,
        _ => return Err(DecodeError),
    }
    if *pos > buf.len() { Err(DecodeError) } else { Ok(()) }
}

/// MVT geometry type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GeomType {
    Point,
    LineString,
    Polygon,
    Unknown,
}

/// One feature: its type and its raw command stream.
pub struct Feature<'a> {
    pub geom_type: GeomType,
    pub geometry: &'a [u8],
}

/// One layer.
pub struct Layer<'a> {
    pub name: &'a str,
    pub features: Vec<Feature<'a>>,
}

fn decode_feature(buf: &[u8]) -> Result<Feature<'_>, DecodeError> {
    let mut f = Feature { geom_type: GeomType::Unknown, geometry: &[] };
    let mut pos = 0;
    while pos < buf.len() {
        match varint(buf, &mut pos)? {
            0x18 => {
                f.geom_type = match varint(buf, &mut pos)? {
                    1 => GeomType::Point,
                    2 => GeomType::LineString,
                    3 => GeomType::Polygon,
                    _ => GeomType::Unknown,
                }
            }
            0x22 => f.geometry = bytes(buf, &mut pos)?,
            k => skip(buf, &mut pos, k & 7)?,
        }
    }
    Ok(f)
}

fn decode_layer(buf: &[u8]) -> Result<Layer<'_>, DecodeError> {
    let mut layer = Layer { name: "", features: Vec::new() };
    let mut pos = 0;
    while pos < buf.len() {
        match varint(buf, &mut pos)? {
            0x0a => layer.name = std::str::from_utf8(bytes(buf, &mut pos)?).map_err(|_| DecodeError)?,
            0x12 => layer.features.push(decode_feature(bytes(buf, &mut pos)?)?),
            k => skip(buf, &mut pos, k & 7)?,
        }
    }
    Ok(layer)
}

/// Decodes the layers of a tile.
pub fn decode_tile(buf: &[u8]) -> Result<Vec<Layer<'_>>, DecodeError> {
    let mut layers = Vec::new();
    let mut pos = 0;
    while pos < buf.len() {
        match varint(buf, &mut pos)? {
            0x1a => layers.push(decode_layer(bytes(buf, &mut pos)?)?),
            k => skip(buf, &mut pos, k & 7)?,
        }
    }
    Ok(layers)
}

/// Decoded geometry: points, and the end offset of each part (ring or line) in `pts`.
#[derive(Default)]
pub struct Geometry {
    pub pts: Vec<[i32; 2]>,
    pub ends: Vec<usize>,
}

impl Geometry {
    /// The parts (rings or lines), in order.
    pub fn parts(&self) -> impl Iterator<Item = &[[i32; 2]]> {
        let starts = std::iter::once(0).chain(self.ends.iter().copied());
        starts.zip(self.ends.iter().copied()).map(|(s, e)| &self.pts[s..e])
    }
}

fn zigzag(v: u64) -> i32 {
    // Truncation to 32 bits is how MVT defines parameter integers.
    ((v >> 1) as i32) ^ -((v & 1) as i32)
}

/// Decodes a command stream. Polygon rings come out without their closing point (ClosePath is implicit).
pub fn decode_geometry(g: &[u8]) -> Result<Geometry, DecodeError> {
    let mut out = Geometry::default();
    let mut pos = 0;
    let (mut x, mut y) = (0i32, 0i32);
    let mut open = false;
    while pos < g.len() {
        let cmd = varint(g, &mut pos)?;
        let (id, count) = (cmd & 7, cmd >> 3);
        match id {
            1 | 2 => {
                if id == 1 && open {
                    out.ends.push(out.pts.len());
                }
                open = true;
                for _ in 0..count {
                    x = x.wrapping_add(zigzag(varint(g, &mut pos)?));
                    y = y.wrapping_add(zigzag(varint(g, &mut pos)?));
                    out.pts.push([x, y]);
                }
            }
            7 => {
                out.ends.push(out.pts.len());
                open = false;
            }
            _ => return Err(DecodeError),
        }
    }
    if open {
        out.ends.push(out.pts.len());
    }
    Ok(out)
}

/// The z14 fixture tiles (gzip-compressed), sorted by path.
pub fn fixture_tiles() -> Vec<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/openmaptiles/14");
    let mut tiles = Vec::new();
    for column in std::fs::read_dir(&root).expect("fixtures/openmaptiles/14 exists") {
        let column = column.expect("readable fixture directory").path();
        for tile in std::fs::read_dir(column).expect("readable fixture directory") {
            let tile = tile.expect("readable fixture").path();
            if tile.to_string_lossy().ends_with(".pbf.gz") {
                tiles.push(tile);
            }
        }
    }
    tiles.sort();
    assert!(!tiles.is_empty(), "no fixture tiles under {}", root.display());
    tiles
}

/// Reads and gunzips a fixture tile.
pub fn read_tile(path: &Path) -> Vec<u8> {
    let gz = std::fs::read(path).expect("readable fixture");
    let mut out = Vec::new();
    flate2::read::GzDecoder::new(&gz[..]).read_to_end(&mut out).expect("valid gzip");
    out
}

/// The geometry of one tile, as the tessellators take it.
#[derive(Default)]
pub struct TileGeometry {
    /// Polygon features: each is its list of rings in MVT order (exteriors followed by their holes).
    pub polygons: Vec<Vec<Vec<[i32; 2]>>>,
    /// Line features split into parts, excluding label layers (`*_name`), which are not stroked.
    pub lines: Vec<Vec<[i32; 2]>>,
}

impl TileGeometry {
    /// Decodes a tile.
    pub fn decode(tile: &[u8]) -> Self {
        let mut out = Self::default();
        for layer in decode_tile(tile).expect("valid fixture tile") {
            for f in &layer.features {
                match f.geom_type {
                    GeomType::Polygon => {
                        let g = decode_geometry(f.geometry).expect("valid geometry");
                        out.polygons.push(g.parts().map(<[_]>::to_vec).collect());
                    }
                    GeomType::LineString if !layer.name.ends_with("_name") => {
                        let g = decode_geometry(f.geometry).expect("valid geometry");
                        out.lines.extend(g.parts().map(<[_]>::to_vec));
                    }
                    _ => {}
                }
            }
        }
        out
    }

    /// Loads and decodes a fixture tile.
    pub fn load(path: &Path) -> Self {
        Self::decode(&read_tile(path))
    }

    /// Total vertices in polygons and lines.
    pub fn vertex_count(&self) -> usize {
        let p: usize = self.polygons.iter().flatten().map(Vec::len).sum();
        let l: usize = self.lines.iter().map(Vec::len).sum();
        p + l
    }
}

/// The densest fixture tile (the most data): downtown Portland, 14/2608/5860, the tile the plan's budgets were
/// measured on. Used by the benchmarks and the heaviest tests.
pub fn densest_tile() -> (PathBuf, TileGeometry) {
    let (path, data) = fixture_tiles()
        .into_iter()
        .map(|p| {
            let data = read_tile(&p);
            (p, data)
        })
        .max_by_key(|(_, data)| data.len())
        .expect("at least one fixture tile");
    let geometry = TileGeometry::decode(&data);
    (path, geometry)
}

//! Writing tiles: an MVT 2.1 encoder, the counterpart of the decoder.
//!
//! A [`LayerWriter`] collects features and their properties; a [`TileWriter`] joins layers into a tile. Keys and
//! values are deduplicated as they are added, so each distinct key or value is stored once per layer.
//!
//! Geometry is given in tile units with absolute coordinates; the writer turns it into the delta-encoded command
//! stream and makes it valid:
//!
//! - repeated consecutive points are written once (MVT forbids zero-length LineTo steps), and lines left with fewer
//!   than two points are skipped;
//! - rings may be given open or closed (a closing point equal to the first is dropped, since ClosePath closes them),
//!   and rings left with fewer than three points or with zero area are skipped;
//! - rings are wound as MVT requires, whatever order their points come in: **exterior rings clockwise** in tile
//!   coordinates (y pointing down, a positive shoelace area) and **holes anticlockwise** (a negative one). A ring given
//!   the other way round keeps its first point and has the rest reversed.
//!
//! ```
//! use level_mvt::{GeomType, LayerWriter, Tile, TileWriter, Value};
//!
//! let mut layer = LayerWriter::new("roads");
//! let mut road = layer.feature(GeomType::LineString);
//! road.set_id(7);
//! road.property("class", Value::String("primary"));
//! road.line(&[[0, 0], [100, 50], [200, 50]]);
//! road.finish();
//! let mut tile = TileWriter::new();
//! tile.push_layer(&layer);
//! let bytes = tile.finish();
//!
//! let tile = Tile::parse(&bytes)?;
//! let roads = tile.layer("roads")?.expect("the layer");
//! let road = roads.features().next().expect("one feature")?;
//! assert_eq!(road.id(), Some(7));
//! assert_eq!(road.property("class"), Some(Value::String("primary")));
//! # Ok::<(), level_mvt::Error>(())
//! ```

use std::collections::HashMap;

use crate::layer::DEFAULT_EXTENT;
use crate::{GeomType, Value};

const MOVE_TO: u32 = 1;
const LINE_TO: u32 = 2;
const CLOSE_PATH: u32 = 7;
/// The largest command count a command integer holds (29 bits).
const MAX_COUNT: usize = (1 << 29) - 1;

/// Appends `v` as a base-128 varint.
#[inline]
pub(crate) fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

/// The number of bytes `v` takes as a varint.
#[inline]
const fn varint_len(v: u64) -> usize {
    // 1 byte per 7 significant bits, and at least one byte.
    (70 - (v | 1).leading_zeros() as usize) / 7
}

/// Zigzag-encodes a 32-bit integer, so small negative numbers take few varint bytes.
#[inline(always)]
pub(crate) const fn encode_zigzag32(v: i32) -> u32 {
    ((v << 1) ^ (v >> 31)) as u32
}

/// Zigzag-encodes a 64-bit integer.
#[inline(always)]
const fn encode_zigzag64(v: i64) -> u64 {
    ((v << 1) ^ (v >> 63)) as u64
}

/// A command integer: a command id and how many times it repeats.
#[inline(always)]
const fn command(id: u32, count: usize) -> u32 {
    // `count` is at most MAX_COUNT, so it fits in the 29 bits above the id.
    id | ((count as u32) << 3)
}

/// Appends a length-delimited field: its tag, the payload's length and the payload.
fn put_bytes_field(out: &mut Vec<u8>, tag: u8, payload: &[u8]) {
    out.push(tag);
    put_varint(out, payload.len() as u64);
    out.extend_from_slice(payload);
}

/// Appends a packed repeated `uint32` field.
fn put_packed_field(out: &mut Vec<u8>, tag: u8, values: &[u32]) {
    out.push(tag);
    put_varint(out, values.iter().map(|&v| varint_len(u64::from(v)) as u64).sum());
    for &v in values {
        put_varint(out, u64::from(v));
    }
}

/// A non-string value, as its layer's value table deduplicates it. Floats compare by their bits, so `-0.0` and `0.0`
/// (and differently encoded NaNs) stay distinct, and every value round-trips exactly.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Scalar {
    Float(u32),
    Double(u64),
    Int(i64),
    UInt(u64),
    SInt(i64),
    Bool(bool),
}

/// Builds one layer of a tile: its features, and the key and value tables they share.
///
/// Add features with [`feature`](Self::feature), then append the layer to a [`TileWriter`]. A writer can be reused for
/// the next tile with [`clear`](Self::clear), keeping its allocations.
#[derive(Debug, Clone)]
pub struct LayerWriter {
    name: String,
    extent: u32,
    /// Encoded `features` fields: tag, length and message of each.
    features: Vec<u8>,
    feature_count: usize,
    /// Encoded `keys` fields.
    keys: Vec<u8>,
    key_index: HashMap<String, u32>,
    /// Encoded `values` fields.
    values: Vec<u8>,
    value_count: u32,
    strings: HashMap<String, u32>,
    scalars: HashMap<Scalar, u32>,
    /// Scratch space for the feature being written.
    scratch: Scratch,
}

/// The parts of the feature being written, kept between features for their allocations.
#[derive(Debug, Clone, Default)]
struct Scratch {
    tags: Vec<u32>,
    geometry: Vec<u32>,
    points: Vec<[i32; 2]>,
    message: Vec<u8>,
}

impl LayerWriter {
    /// An empty layer called `name` (which may be empty), with the default extent of 4096.
    pub fn new(name: &str) -> Self {
        Self {
            name: name.to_owned(),
            extent: DEFAULT_EXTENT,
            features: Vec::new(),
            feature_count: 0,
            keys: Vec::new(),
            key_index: HashMap::new(),
            values: Vec::new(),
            value_count: 0,
            strings: HashMap::new(),
            scalars: HashMap::new(),
            scratch: Scratch::default(),
        }
    }

    /// Sets the extent: the size of the tile in tile units. MVT forbids 0, so 0 is written as 1.
    #[must_use]
    pub fn with_extent(mut self, extent: u32) -> Self {
        self.extent = extent.max(1);
        self
    }

    /// The layer name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The extent.
    pub fn extent(&self) -> u32 {
        self.extent
    }

    /// The number of features written.
    pub fn feature_count(&self) -> usize {
        self.feature_count
    }

    /// Whether no feature has been written.
    pub fn is_empty(&self) -> bool {
        self.feature_count == 0
    }

    /// The number of distinct keys.
    pub fn key_count(&self) -> usize {
        self.key_index.len()
    }

    /// The number of distinct values.
    pub fn value_count(&self) -> usize {
        self.value_count as usize
    }

    /// Removes every feature, key and value, and renames the layer, keeping the allocations.
    pub fn clear(&mut self, name: &str) {
        self.name.clear();
        self.name.push_str(name);
        self.features.clear();
        self.feature_count = 0;
        self.keys.clear();
        self.key_index.clear();
        self.values.clear();
        self.value_count = 0;
        self.strings.clear();
        self.scalars.clear();
    }

    /// The index of `key` in the key table, added if it's new.
    pub fn key(&mut self, key: &str) -> u32 {
        if let Some(&index) = self.key_index.get(key) {
            return index;
        }
        let index = self.key_index.len() as u32;
        put_bytes_field(&mut self.keys, 0x1a, key.as_bytes());
        self.key_index.insert(key.to_owned(), index);
        index
    }

    /// The index of `value` in the value table, added if it's new. Values are equal when they have the same type and
    /// the same contents (floats: the same bits); `Int(1)` and `UInt(1)` are two entries.
    pub fn value(&mut self, value: Value<'_>) -> u32 {
        let scalar = match value {
            Value::String(s) => {
                if let Some(&index) = self.strings.get(s) {
                    return index;
                }
                let index = self.push_value(0x0a, |out| {
                    put_varint(out, s.len() as u64);
                    out.extend_from_slice(s.as_bytes());
                });
                self.strings.insert(s.to_owned(), index);
                return index;
            }
            Value::Float(v) => Scalar::Float(v.to_bits()),
            Value::Double(v) => Scalar::Double(v.to_bits()),
            Value::Int(v) => Scalar::Int(v),
            Value::UInt(v) => Scalar::UInt(v),
            Value::SInt(v) => Scalar::SInt(v),
            Value::Bool(v) => Scalar::Bool(v),
        };
        if let Some(&index) = self.scalars.get(&scalar) {
            return index;
        }
        let index = match scalar {
            Scalar::Float(bits) => self.push_value(0x15, |out| out.extend_from_slice(&bits.to_le_bytes())),
            Scalar::Double(bits) => self.push_value(0x19, |out| out.extend_from_slice(&bits.to_le_bytes())),
            // int64 is a plain two's-complement varint (ten bytes when negative).
            Scalar::Int(v) => self.push_value(0x20, |out| put_varint(out, v as u64)),
            Scalar::UInt(v) => self.push_value(0x28, |out| put_varint(out, v)),
            Scalar::SInt(v) => self.push_value(0x30, |out| put_varint(out, encode_zigzag64(v))),
            Scalar::Bool(v) => self.push_value(0x38, |out| out.push(u8::from(v))),
        };
        self.scalars.insert(scalar, index);
        index
    }

    /// Appends a `Value` message holding one field with tag `tag` and a payload written by `payload`.
    fn push_value(&mut self, tag: u8, payload: impl FnOnce(&mut Vec<u8>)) -> u32 {
        let message = &mut self.scratch.message;
        message.clear();
        message.push(tag);
        payload(message);
        put_bytes_field(&mut self.values, 0x22, message);
        self.value_count += 1;
        self.value_count - 1
    }

    /// Starts a feature of type `kind`. It is written by [`FeatureWriter::finish`]; dropping it instead discards it
    /// (keys and values it added stay in the tables).
    pub fn feature(&mut self, kind: GeomType) -> FeatureWriter<'_> {
        self.scratch.tags.clear();
        self.scratch.geometry.clear();
        FeatureWriter { layer: self, kind, id: None, cursor: [0, 0] }
    }

    /// The layer message's length.
    fn encoded_len(&self) -> usize {
        let name = 1 + varint_len(self.name.len() as u64) + self.name.len();
        let extent = 1 + varint_len(u64::from(self.extent));
        // The version field: tag 15 and the value 2.
        let version = 2;
        name + self.features.len() + self.keys.len() + self.values.len() + extent + version
    }

    /// Appends the layer message.
    fn encode(&self, out: &mut Vec<u8>) {
        out.reserve(self.encoded_len());
        put_bytes_field(out, 0x0a, self.name.as_bytes());
        out.extend_from_slice(&self.features);
        out.extend_from_slice(&self.keys);
        out.extend_from_slice(&self.values);
        out.push(0x28);
        put_varint(out, u64::from(self.extent));
        out.extend_from_slice(&[0x78, 2]);
    }
}

/// One feature being written, returned by [`LayerWriter::feature`].
///
/// Give it an id, properties and geometry in any order, then [`finish`](Self::finish) it. The geometry calls must
/// suit the feature's type: [`points`](Self::points) for points, [`line`](Self::line) for line strings,
/// [`ring`](Self::ring) for polygons (each exterior ring followed by its holes). Coordinates are absolute, in tile
/// units; they wrap around on `i32` overflow, as the decoder's do.
#[must_use = "a feature is only written by `finish`"]
#[derive(Debug)]
pub struct FeatureWriter<'l> {
    layer: &'l mut LayerWriter,
    kind: GeomType,
    id: Option<u64>,
    /// The position the command stream has reached.
    cursor: [i32; 2],
}

impl FeatureWriter<'_> {
    /// Sets the feature id.
    pub fn set_id(&mut self, id: u64) {
        self.id = Some(id);
    }

    /// Adds a property. If the feature already has `key`, the decoder reads the first one.
    pub fn property(&mut self, key: &str, value: Value<'_>) {
        let key = self.layer.key(key);
        let value = self.layer.value(value);
        self.tag(key, value);
    }

    /// Adds a property by its indices in the layer's tables (from [`LayerWriter::key`] and [`LayerWriter::value`]).
    pub fn tag(&mut self, key: u32, value: u32) {
        self.layer.scratch.tags.extend_from_slice(&[key, value]);
    }

    /// Whether any geometry has been written.
    pub fn has_geometry(&self) -> bool {
        !self.layer.scratch.geometry.is_empty()
    }

    /// Appends the command `id` repeated for each of `points`, moving the cursor through them.
    fn commands(&mut self, id: u32, points: &[[i32; 2]]) {
        let geometry = &mut self.layer.scratch.geometry;
        for chunk in points.chunks(MAX_COUNT) {
            geometry.push(command(id, chunk.len()));
            for &[x, y] in chunk {
                geometry.push(encode_zigzag32(x.wrapping_sub(self.cursor[0])));
                geometry.push(encode_zigzag32(y.wrapping_sub(self.cursor[1])));
                self.cursor = [x, y];
            }
        }
    }

    /// Adds points to a Point feature (several make a multi-point).
    pub fn points(&mut self, points: &[[i32; 2]]) {
        debug_assert_eq!(self.kind, GeomType::Point, "points() needs a Point feature");
        if !points.is_empty() {
            self.commands(MOVE_TO, points);
        }
    }

    /// Adds a line string to a LineString feature. Repeated consecutive points are written once. Returns whether the
    /// line was written: it needs two distinct points.
    pub fn line(&mut self, points: &[[i32; 2]]) -> bool {
        debug_assert_eq!(self.kind, GeomType::LineString, "line() needs a LineString feature");
        let mut line = std::mem::take(&mut self.layer.scratch.points);
        dedup_into(points, &mut line);
        let written = line.len() >= 2;
        if written {
            self.commands(MOVE_TO, &line[..1]);
            self.commands(LINE_TO, &line[1..]);
        }
        self.layer.scratch.points = line;
        written
    }

    /// Adds a ring to a Polygon feature: an exterior ring, which starts a polygon, or a hole of the polygon the last
    /// exterior ring started. The ring may be open or closed and wound either way; it is written with the winding its
    /// role needs. Returns whether it was written: it needs three distinct points and a non-zero area.
    pub fn ring(&mut self, points: &[[i32; 2]], exterior: bool) -> bool {
        debug_assert_eq!(self.kind, GeomType::Polygon, "ring() needs a Polygon feature");
        let mut ring = std::mem::take(&mut self.layer.scratch.points);
        dedup_into(points, &mut ring);
        if ring.len() > 1 && ring.first() == ring.last() {
            ring.pop();
        }
        let area = doubled_area(&ring);
        let written = ring.len() >= 3 && area != 0;
        if written {
            // Exterior rings have a positive area (clockwise with y down), holes a negative one.
            if (area > 0) != exterior {
                ring[1..].reverse();
            }
            self.commands(MOVE_TO, &ring[..1]);
            self.commands(LINE_TO, &ring[1..]);
            self.layer.scratch.geometry.push(command(CLOSE_PATH, 1));
        }
        self.layer.scratch.points = ring;
        written
    }

    /// Writes the feature into its layer.
    pub fn finish(self) {
        let layer = self.layer;
        let Scratch { tags, geometry, message, .. } = &mut layer.scratch;
        message.clear();
        if let Some(id) = self.id {
            message.push(0x08);
            put_varint(message, id);
        }
        if !tags.is_empty() {
            put_packed_field(message, 0x12, tags);
        }
        let kind = match self.kind {
            GeomType::Unknown => 0,
            GeomType::Point => 1,
            GeomType::LineString => 2,
            GeomType::Polygon => 3,
        };
        if kind != 0 {
            message.extend_from_slice(&[0x18, kind]);
        }
        if !geometry.is_empty() {
            put_packed_field(message, 0x22, geometry);
        }
        put_bytes_field(&mut layer.features, 0x12, message);
        layer.feature_count += 1;
    }
}

/// Copies `points` into `out` without repeated consecutive points.
fn dedup_into(points: &[[i32; 2]], out: &mut Vec<[i32; 2]>) {
    out.clear();
    for &p in points {
        if out.last() != Some(&p) {
            out.push(p);
        }
    }
}

/// Twice the signed area of the closed ring through `ring` (the shoelace formula), exactly: positive when the ring
/// turns clockwise with y pointing down.
fn doubled_area(ring: &[[i32; 2]]) -> i128 {
    let mut area = 0i128;
    for (i, &[x0, y0]) in ring.iter().enumerate() {
        let [x1, y1] = ring[(i + 1) % ring.len()];
        area += i128::from(x0) * i128::from(y1) - i128::from(x1) * i128::from(y0);
    }
    area
}

/// Joins layers into a tile.
///
/// ```
/// use level_mvt::{LayerWriter, Tile, TileWriter};
/// let mut tile = TileWriter::new();
/// tile.push_layer(&LayerWriter::new("water"));
/// tile.push_layer(&LayerWriter::new("roads").with_extent(512));
/// let bytes = tile.finish();
/// let tile = Tile::parse(&bytes)?;
/// assert_eq!(tile.layer_names().collect::<Vec<_>>(), ["water", "roads"]);
/// # Ok::<(), level_mvt::Error>(())
/// ```
#[derive(Debug, Clone, Default)]
pub struct TileWriter {
    bytes: Vec<u8>,
}

impl TileWriter {
    /// An empty tile.
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends a copy of `layer`. MVT requires layer names to be unique within a tile; the writer doesn't check.
    pub fn push_layer(&mut self, layer: &LayerWriter) {
        self.bytes.push(0x1a);
        put_varint(&mut self.bytes, layer.encoded_len() as u64);
        let start = self.bytes.len();
        layer.encode(&mut self.bytes);
        debug_assert_eq!(self.bytes.len() - start, layer.encoded_len());
    }

    /// The tile's size so far, in bytes.
    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    /// Whether no layer has been added.
    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    /// The tile's protobuf bytes (not gzipped).
    pub fn finish(self) -> Vec<u8> {
        self.bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Geometry, Tile};

    fn one_layer(layer: &LayerWriter) -> Vec<u8> {
        let mut tile = TileWriter::new();
        tile.push_layer(layer);
        tile.finish()
    }

    /// The geometry of the only feature of the only layer.
    fn geometry_of(layer: &LayerWriter) -> Geometry {
        let bytes = one_layer(layer);
        let tile = Tile::parse(&bytes).unwrap();
        let layer = tile.layers().next().unwrap().unwrap();
        let mut geometry = Geometry::new();
        layer.features().next().unwrap().unwrap().geometry(&mut geometry).unwrap();
        geometry
    }

    #[test]
    fn varints() {
        for v in [0, 1, 127, 128, 16_383, 16_384, u64::from(u32::MAX), u64::MAX >> 1, u64::MAX] {
            let mut out = Vec::new();
            put_varint(&mut out, v);
            assert_eq!(out.len(), varint_len(v), "{v}");
        }
        assert_eq!(varint_len(u64::MAX), 10);
        for v in [0, 1, -1, 2, -2, i32::MAX, i32::MIN] {
            assert_eq!(crate::reader::zigzag32(encode_zigzag32(v)), v);
        }
        for v in [0, 1, -1, i64::MAX, i64::MIN] {
            assert_eq!(crate::reader::zigzag64(encode_zigzag64(v)), v);
        }
        assert_eq!(encode_zigzag32(-1), 1);
        assert_eq!(encode_zigzag32(1), 2);
    }

    #[test]
    fn empty_layer_and_empty_name() {
        let bytes = one_layer(&LayerWriter::new(""));
        let tile = Tile::parse(&bytes).unwrap();
        assert_eq!(tile.layer_names().collect::<Vec<_>>(), [""]);
        let layer = tile.layer("").unwrap().unwrap();
        assert_eq!((layer.version(), layer.extent(), layer.feature_count()), (2, 4096, 0));
        assert!(TileWriter::new().is_empty());
        assert_eq!(LayerWriter::new("x").with_extent(0).extent(), 1);
    }

    #[test]
    fn keys_and_values_are_deduplicated() {
        let mut layer = LayerWriter::new("t").with_extent(512);
        for i in 0..3u64 {
            let mut f = layer.feature(GeomType::Point);
            f.set_id(i);
            f.property("class", Value::String("primary"));
            f.property("rank", Value::UInt(i % 2));
            f.property("ok", Value::Bool(true));
            f.points(&[[1, 2]]);
            f.finish();
        }
        assert_eq!((layer.feature_count(), layer.key_count(), layer.value_count()), (3, 3, 4));
        // The same number in another encoding is another value.
        assert_ne!(layer.value(Value::Int(1)), layer.value(Value::UInt(1)));
        assert_ne!(layer.value(Value::Double(0.0)), layer.value(Value::Double(-0.0)));
        assert_eq!(layer.value(Value::String("primary")), 0);
        let bytes = one_layer(&layer);
        let tile = Tile::parse(&bytes).unwrap();
        let decoded = tile.layer("t").unwrap().unwrap();
        assert_eq!(decoded.extent(), 512);
        assert_eq!(decoded.keys(), ["class", "rank", "ok"]);
        let ids: Vec<_> = decoded.features().map(|f| f.unwrap().id()).collect();
        assert_eq!(ids, [Some(0), Some(1), Some(2)]);
        let second = decoded.features().nth(1).unwrap().unwrap();
        assert_eq!(second.property("rank"), Some(Value::UInt(1)));
        assert_eq!(second.property("ok"), Some(Value::Bool(true)));
    }

    #[test]
    fn every_value_type_round_trips() {
        let values = [
            Value::String(""),
            Value::String("Café 東京 🗺"),
            Value::Float(1.5),
            Value::Float(f32::NEG_INFINITY),
            Value::Double(-2.25),
            Value::Double(f64::MAX),
            Value::Int(-1),
            Value::Int(i64::MIN),
            Value::UInt(u64::MAX),
            Value::SInt(-300),
            Value::SInt(i64::MAX),
            Value::Bool(false),
        ];
        let mut layer = LayerWriter::new("values");
        let mut f = layer.feature(GeomType::Point);
        for (i, &value) in values.iter().enumerate() {
            f.property(&format!("k{i}"), value);
        }
        f.points(&[[0, 0]]);
        f.finish();
        let bytes = one_layer(&layer);
        let tile = Tile::parse(&bytes).unwrap();
        let decoded = tile.layer("values").unwrap().unwrap();
        let feature = decoded.features().next().unwrap().unwrap();
        let got: Vec<Value<'_>> = feature.properties().map(|(_, v)| v).collect();
        assert_eq!(got, values);
        // NaN survives with its bits.
        let mut layer = LayerWriter::new("nan");
        let index = layer.value(Value::Double(f64::NAN));
        assert_eq!(index, layer.value(Value::Double(f64::NAN)));
        let bytes = one_layer(&layer);
        let tile = Tile::parse(&bytes).unwrap();
        let value = tile.layer("nan").unwrap().unwrap().value(0);
        assert!(matches!(value, Some(Value::Double(v)) if v.is_nan()));
    }

    #[test]
    fn points_lines_and_multi_geometries() {
        let mut layer = LayerWriter::new("g");
        let mut f = layer.feature(GeomType::Point);
        f.points(&[[5, 5], [-3, 4000], [5, 5]]);
        assert!(f.has_geometry());
        f.finish();
        let g = geometry_of(&layer);
        assert_eq!(g.kind(), GeomType::Point);
        assert_eq!(g.points(), &[[5, 5], [-3, 4000], [5, 5]]);

        let mut layer = LayerWriter::new("g");
        let mut f = layer.feature(GeomType::LineString);
        assert!(f.line(&[[0, 0], [0, 0], [10, 0], [10, 0], [10, -7]]));
        assert!(!f.line(&[[3, 3], [3, 3]]), "one distinct point is no line");
        assert!(!f.line(&[]));
        assert!(f.line(&[[100, 100], [200, 300]]));
        f.finish();
        let g = geometry_of(&layer);
        assert_eq!(g.lines().collect::<Vec<_>>(), [&[[0, 0], [10, 0], [10, -7]][..], &[[100, 100], [200, 300]]]);
    }

    #[test]
    fn rings_get_the_winding_their_role_needs() {
        // Clockwise on screen (y down): positive area.
        let square_cw = [[0, 0], [100, 0], [100, 100], [0, 100]];
        let hole_cw = [[25, 25], [75, 25], [75, 75], [25, 75], [25, 25]];
        let mut layer = LayerWriter::new("g");
        let mut f = layer.feature(GeomType::Polygon);
        assert!(f.ring(&square_cw, true));
        assert!(f.ring(&hole_cw, false), "a closed, clockwise hole is reversed");
        // A second polygon given anticlockwise, and a degenerate ring.
        let mut other: Vec<[i32; 2]> = [[200, 0], [300, 0], [300, 100], [200, 100]].to_vec();
        other.reverse();
        assert!(f.ring(&other, true));
        assert!(!f.ring(&[[0, 0], [5, 5], [10, 10]], false), "zero area");
        assert!(!f.ring(&[[0, 0], [5, 5], [0, 0]], true), "two distinct points");
        f.finish();
        let g = geometry_of(&layer);
        let polygons: Vec<_> = g.polygons().collect();
        assert_eq!(polygons.len(), 2);
        assert_eq!(polygons[0].exterior(), square_cw);
        let hole: Vec<_> = polygons[0].holes().collect();
        assert_eq!(hole, [&[[25, 25], [25, 75], [75, 75], [75, 25]][..]], "first point kept, the rest reversed");
        assert_eq!(polygons[1].exterior(), [[200, 100], [200, 0], [300, 0], [300, 100]]);
        assert_eq!(polygons[1].holes().count(), 0);
        assert_eq!(doubled_area(&square_cw), 20_000);
    }

    #[test]
    fn extreme_coordinates_wrap_like_the_decoder() {
        let mut layer = LayerWriter::new("g");
        let mut f = layer.feature(GeomType::LineString);
        assert!(f.line(&[[i32::MIN, i32::MAX], [i32::MAX, i32::MIN], [0, 0]]));
        f.finish();
        let g = geometry_of(&layer);
        assert_eq!(g.points(), &[[i32::MIN, i32::MAX], [i32::MAX, i32::MIN], [0, 0]]);
    }

    #[test]
    fn discarded_features_leave_no_trace_but_their_tables() {
        let mut layer = LayerWriter::new("g");
        {
            let mut f = layer.feature(GeomType::Point);
            f.property("dropped", Value::Bool(true));
            f.points(&[[1, 1]]);
        }
        let mut f = layer.feature(GeomType::Point);
        f.points(&[[2, 2]]);
        f.finish();
        assert_eq!(layer.feature_count(), 1);
        let bytes = one_layer(&layer);
        let tile = Tile::parse(&bytes).unwrap();
        let decoded = tile.layer("g").unwrap().unwrap();
        let feature = decoded.features().next().unwrap().unwrap();
        assert_eq!(feature.properties().count(), 0);
        assert_eq!(decoded.keys(), ["dropped"]);
    }

    #[test]
    fn features_without_geometry_or_type() {
        let mut layer = LayerWriter::new("g");
        layer.feature(GeomType::Unknown).finish();
        let mut f = layer.feature(GeomType::Polygon);
        f.set_id(0);
        f.finish();
        let bytes = one_layer(&layer);
        let tile = Tile::parse(&bytes).unwrap();
        let decoded = tile.layer("g").unwrap().unwrap();
        let features: Vec<_> = decoded.features().map(|f| f.map(|f| (f.id(), f.geom_type()))).collect();
        assert_eq!(features, [Ok((None, GeomType::Unknown)), Ok((Some(0), GeomType::Polygon))]);
    }

    #[test]
    fn clear_reuses_the_writer() {
        let mut layer = LayerWriter::new("a");
        let mut f = layer.feature(GeomType::Point);
        f.property("k", Value::String("v"));
        f.points(&[[1, 1]]);
        f.finish();
        layer.clear("b");
        assert!(layer.is_empty());
        assert_eq!((layer.name(), layer.key_count(), layer.value_count()), ("b", 0, 0));
        let mut f = layer.feature(GeomType::Point);
        f.property("x", Value::Int(3));
        f.points(&[[4, 4]]);
        f.finish();
        let mut tile = TileWriter::new();
        tile.push_layer(&layer);
        assert!(!tile.is_empty());
        let bytes = tile.finish();
        let tile = Tile::parse(&bytes).unwrap();
        let decoded = tile.layer("b").unwrap().unwrap();
        assert_eq!(decoded.keys(), ["x"]);
        assert_eq!(decoded.value(0), Some(Value::Int(3)));
        assert!(matches!(tile.layer("a"), Ok(None)));
    }
}

//! Level's zero-copy Mapbox Vector Tile (MVT 2.1) decoder, and an encoder.
//!
//! The decoder reads only what it is asked for:
//!
//! 1. [`Tile::parse`] walks the top-level message and records each layer's name and bytes. Nothing else is decoded.
//! 2. [`Tile::layer`] parses one layer: its key and value tables, extent and feature count.
//! 3. [`Layer::features`] decodes features one at a time. Properties are looked up in the packed tags on demand, and
//!    [`Feature::geometry`] decodes the command stream into a reusable [`Geometry`].
//!
//! Strings borrow from the tile bytes, and nothing allocates per feature. The decoder is schema-agnostic; it is
//! tuned on OpenMapTiles tiles.
//!
//! # Robustness
//!
//! Every read is bounds-checked, and malformed input of any kind gives an [`Error`], never a panic. Work is linear in
//! the input size, whatever counts and lengths the input claims. Unknown fields are skipped following the protobuf
//! wire rules. Errors are scoped: a malformed feature fails only that feature, and a property whose tag or value is
//! malformed reads as absent.
//!
//! # Example
//!
//! ```
//! use level_mvt::{Geometry, Tile};
//!
//! # fn main() -> Result<(), level_mvt::Error> {
//! # let bytes: &[u8] = &[];
//! let tile = Tile::parse(bytes)?;
//! if let Some(layer) = tile.layer("transportation")? {
//!     let class = layer.key_index("class");
//!     let mut geometry = Geometry::new();
//!     for feature in layer.features() {
//!         let Ok(feature) = feature else { continue }; // Skip malformed features.
//!         let class = class.and_then(|k| feature.property_by_index(k)).and_then(|v| v.as_str());
//!         if class == Some("motorway") {
//!             feature.geometry(&mut geometry)?;
//!             for line in geometry.lines() {
//!                 // `line` is a `&[[i32; 2]]` in tile units.
//! #               let _ = line;
//!             }
//!         }
//!     }
//! }
//! # Ok(())
//! # }
//! ```
//!
//! # Deviations from protobuf
//!
//! - A layer's first `name` field wins, so that [`Tile::parse`] can stop reading at it.
//! - The packed `tags` and `geometry` fields must each appear once (as every encoder writes them): if one appears
//!   more than once, the last occurrence is used instead of the concatenation. Their unpacked encoding, which MVT
//!   forbids, is ignored like an unknown field.
//!
//! # Writing tiles
//!
//! [`LayerWriter`] and [`TileWriter`] encode tiles, with deduplicated key and value tables and the winding MVT
//! requires; the decoder reads them back exactly. Level uses them for tiles it makes itself, such as tiled GeoJSON.

mod error;
mod feature;
mod geometry;
mod layer;
mod reader;
#[cfg(test)]
mod testutil;
mod tile;
mod value;
mod writer;

pub use error::{Error, GeometryError};
pub use feature::{Feature, Properties};
pub use geometry::{GeomType, Geometry, Parts, Polygon, Polygons};
pub use layer::{DEFAULT_EXTENT, Features, Layer};
pub use tile::{Layers, Tile};
pub use value::Value;
pub use writer::{FeatureWriter, LayerWriter, TileWriter};

/// The result type of this crate.
pub type Result<T, E = Error> = core::result::Result<T, E>;

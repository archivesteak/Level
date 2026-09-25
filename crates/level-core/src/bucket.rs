//! Building a tile's GPU-ready geometry ("buckets") from its MVT bytes, for the style layers that draw it.
//!
//! Runs on a worker. Each source layer the style uses is decoded once, however many style layers read it; source
//! layers the style doesn't use are never decoded. All geometry is normalised to [`EXTENT`] tile units.

use std::fmt;
use std::ops::Range;
use std::sync::Arc;

use level_geometry::{FillBuffers, FillTessellator};
use level_mvt::{Feature, GeomType, Geometry, Tile};

/// The tile extent all bucket geometry uses (MVT's default). Layers with another extent are rescaled.
pub const EXTENT: u32 = 4096;

/// Decides whether a feature belongs to a layer.
pub type FeatureFilter = Arc<dyn Fn(&Feature<'_, '_>) -> bool + Send + Sync>;

/// A fill layer to build.
#[derive(Clone)]
pub struct FillSpec {
    /// The style layer's index (draw order).
    pub layer: u32,
    /// The MVT layer it reads.
    pub source_layer: String,
    /// Which features it draws; `None` draws every polygon.
    pub filter: Option<FeatureFilter>,
}

impl fmt::Debug for FillSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FillSpec")
            .field("layer", &self.layer)
            .field("source_layer", &self.source_layer)
            .field("filter", &self.filter.is_some())
            .finish()
    }
}

/// What to build for the tiles of one source.
#[derive(Clone, Debug, Default)]
pub struct BuildSpec {
    /// Fill layers, in any order.
    pub fills: Vec<FillSpec>,
}

impl BuildSpec {
    /// Whether nothing would be built.
    pub fn is_empty(&self) -> bool {
        self.fills.is_empty()
    }
}

/// One style layer's part of a tile's buffers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayerRange {
    /// The style layer's index.
    pub layer: u32,
    /// Its range of the tile's index buffer.
    pub indices: Range<u32>,
}

/// A tile's built geometry: one fill buffer shared by all its fill layers, and each layer's index range.
#[derive(Clone, Debug, Default)]
pub struct TileBuckets {
    /// Fill vertices and indices.
    pub fill: FillBuffers,
    /// Fill layers with triangles, sorted by layer index.
    pub fill_layers: Vec<LayerRange>,
    /// Features that failed to decode or tessellate (skipped, not fatal).
    pub skipped_features: u32,
}

impl TileBuckets {
    /// Bytes of vertex and index data.
    pub fn bytes(&self) -> usize {
        self.fill.vertex_bytes().len() + self.fill.index_bytes().len()
    }

    /// Whether there is nothing to draw.
    pub fn is_empty(&self) -> bool {
        self.fill.is_empty()
    }
}

/// Why a tile couldn't be built at all.
#[derive(Debug, thiserror::Error)]
pub enum BuildError {
    /// The tile's framing is broken.
    #[error("malformed tile: {0}")]
    Tile(#[from] level_mvt::Error),
}

/// Reusable scratch memory for building tiles. Keep one per worker thread.
#[derive(Debug, Default)]
pub struct Builder {
    fill: FillTessellator,
    geometry: Geometry,
    scaled: Vec<[i32; 2]>,
    rings: Vec<Range<usize>>,
}

impl Builder {
    /// Creates a builder.
    pub fn new() -> Self {
        Self::default()
    }

    /// Builds the buckets `spec` asks for from a tile's (inflated) MVT bytes.
    ///
    /// # Errors
    /// Only when the tile as a whole can't be read. Bad layers and features are skipped (and counted).
    pub fn build(&mut self, spec: &BuildSpec, bytes: &[u8]) -> Result<TileBuckets, BuildError> {
        let tile = Tile::parse(bytes)?;
        let mut out = TileBuckets::default();

        // Layers sorted by source layer, so each source layer is decoded once.
        let mut fills: Vec<&FillSpec> = spec.fills.iter().collect();
        fills.sort_by(|a, b| a.source_layer.cmp(&b.source_layer).then(a.layer.cmp(&b.layer)));
        let mut i = 0;
        while i < fills.len() {
            let name = &fills[i].source_layer;
            let group_end = i + fills[i..].iter().take_while(|f| &f.source_layer == name).count();
            let group = &fills[i..group_end];
            i = group_end;
            let layer = match tile.layer(name) {
                Ok(Some(layer)) => layer,
                Ok(None) => continue,
                Err(e) => {
                    log::debug!("skipping malformed layer {name}: {e}");
                    out.skipped_features += 1;
                    continue;
                }
            };
            let scale = f64::from(EXTENT) / f64::from(layer.extent());
            for fill in group {
                let start = out.fill.indices.len() as u32;
                for feature in layer.features() {
                    let Ok(feature) = feature else {
                        out.skipped_features += 1;
                        continue;
                    };
                    if feature.geom_type() != GeomType::Polygon || fill.filter.as_ref().is_some_and(|f| !f(&feature)) {
                        continue;
                    }
                    if !self.add_polygon(&feature, scale, &mut out.fill) {
                        out.skipped_features += 1;
                    }
                }
                let end = out.fill.indices.len() as u32;
                if end > start {
                    out.fill_layers.push(LayerRange { layer: fill.layer, indices: start..end });
                }
            }
        }
        out.fill_layers.sort_by_key(|range| range.layer);
        Ok(out)
    }

    /// Tessellates one polygon feature into `out`. Returns `false` if it had to be skipped.
    fn add_polygon(&mut self, feature: &Feature<'_, '_>, scale: f64, out: &mut FillBuffers) -> bool {
        if feature.geometry(&mut self.geometry).is_err() {
            return false;
        }
        let mut ok = true;
        for polygon in self.geometry.polygons() {
            let result =
                if (scale - 1.0).abs() < f64::EPSILON {
                    let rings: smallvec::SmallVec<[&[[i32; 2]]; 4]> = polygon.rings().collect();
                    self.fill.tessellate(&rings, out)
                } else {
                    // Rescale into the shared extent, then tessellate from the scaled copy.
                    self.scaled.clear();
                    self.rings.clear();
                    for ring in polygon.rings() {
                        let start = self.scaled.len();
                        self.scaled.extend(ring.iter().map(|&[x, y]| {
                            [(f64::from(x) * scale).round() as i32, (f64::from(y) * scale).round() as i32]
                        }));
                        self.rings.push(start..self.scaled.len());
                    }
                    let rings: smallvec::SmallVec<[&[[i32; 2]]; 4]> =
                        self.rings.iter().map(|r| &self.scaled[r.clone()]).collect();
                    self.fill.tessellate(&rings, out)
                };
            ok &= result.is_ok();
        }
        ok
    }
}

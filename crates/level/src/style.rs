//! The runtime form of a style: what a map draws, from which sources. Level Style documents compile into this, and
//! the built-in styles are defined with it.

use std::fmt;
use std::sync::Arc;

use level_core::bucket::{BuildSpec, FeatureFilter, FillSpec};

/// A style: background, sources and layers, bottom to top.
#[derive(Clone, Debug, Default)]
pub struct MapStyle {
    /// The colour behind everything (gamma-space sRGB, straight alpha, 0–1).
    pub background: [f32; 4],
    /// Where data comes from.
    pub sources: Vec<SourceSpec>,
    /// What's drawn, bottom to top.
    pub layers: Vec<LayerSpec>,
}

/// A tile source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceSpec {
    /// The id layers refer to it by. Also names its folder in the tile cache.
    pub id: String,
    /// Where its tiles are.
    pub tiles: TileSource,
}

/// Where a vector source's tiles are.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TileSource {
    /// A TileJSON document naming the tile URLs and zoom range (refreshed daily; the cached copy is used offline).
    TileJson {
        /// The TileJSON URL.
        url: String,
    },
    /// A URL template with `{z}`, `{x}` and `{y}`.
    Template {
        /// The template.
        url: String,
        /// The lowest zoom with tiles.
        min_zoom: u8,
        /// The highest zoom with tiles; the map over-zooms beyond it.
        max_zoom: u8,
    },
}

/// One style layer.
#[derive(Clone, Debug)]
pub struct LayerSpec {
    /// Its id.
    pub id: String,
    /// Hidden below this zoom.
    pub min_zoom: f32,
    /// Hidden at and above this zoom.
    pub max_zoom: f32,
    /// What it draws.
    pub kind: LayerKind,
}

/// What a layer draws.
#[derive(Clone)]
pub enum LayerKind {
    /// Polygons from a source layer, in a solid colour.
    Fill {
        /// The source id.
        source: String,
        /// The MVT layer name.
        source_layer: String,
        /// Gamma-space sRGB with straight alpha, 0–1.
        color: [f32; 4],
        /// Which features to draw; `None` draws all polygons.
        filter: Option<FeatureFilter>,
    },
}

impl fmt::Debug for LayerKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LayerKind::Fill { source, source_layer, color, filter } => f
                .debug_struct("Fill")
                .field("source", source)
                .field("source_layer", source_layer)
                .field("color", color)
                .field("filter", &filter.is_some())
                .finish(),
        }
    }
}

/// A style prepared for drawing: sources by index, and what to build for each.
#[derive(Debug)]
pub(crate) struct CompiledStyle {
    pub background: [f32; 4],
    pub sources: Vec<CompiledSource>,
    pub layers: Vec<CompiledLayer>,
}

#[derive(Debug)]
pub(crate) struct CompiledSource {
    pub spec: SourceSpec,
    /// What workers build for this source's tiles.
    pub build: Arc<BuildSpec>,
}

#[derive(Debug)]
pub(crate) struct CompiledLayer {
    /// The layer's index in the style (what tile builds label their ranges with).
    pub index: u32,
    pub min_zoom: f32,
    pub max_zoom: f32,
    pub draw: LayerDraw,
}

#[derive(Debug)]
pub(crate) enum LayerDraw {
    Fill { source: usize, color: [f32; 4] },
}

impl CompiledStyle {
    /// Compiles `style`. Layers naming an unknown source are dropped (with a warning).
    pub fn compile(style: &MapStyle) -> Self {
        let mut builds: Vec<BuildSpec> = vec![BuildSpec::default(); style.sources.len()];
        let mut layers = Vec::with_capacity(style.layers.len());
        for (index, layer) in style.layers.iter().enumerate() {
            match &layer.kind {
                LayerKind::Fill { source, source_layer, color, filter } => {
                    let Some(source_index) = style.sources.iter().position(|s| &s.id == source) else {
                        log::warn!("layer {}: unknown source {source}", layer.id);
                        continue;
                    };
                    builds[source_index].fills.push(FillSpec {
                        layer: index as u32,
                        source_layer: source_layer.clone(),
                        filter: filter.clone(),
                    });
                    layers.push(CompiledLayer {
                        index: index as u32,
                        min_zoom: layer.min_zoom,
                        max_zoom: layer.max_zoom,
                        draw: LayerDraw::Fill { source: source_index, color: *color },
                    });
                }
            }
        }
        let sources = style
            .sources
            .iter()
            .zip(builds)
            .map(|(spec, build)| CompiledSource { spec: spec.clone(), build: Arc::new(build) })
            .collect();
        Self { background: style.background, sources, layers }
    }
}

/// `0xRRGGBB` as an opaque colour.
const fn hex(rgb: u32) -> [f32; 4] {
    [((rgb >> 16) & 0xFF) as f32 / 255.0, ((rgb >> 8) & 0xFF) as f32 / 255.0, (rgb & 0xFF) as f32 / 255.0, 1.0]
}

fn class_in(classes: &'static [&'static str]) -> FeatureFilter {
    Arc::new(move |feature| {
        feature.property("class").and_then(|v| v.as_str()).is_some_and(|class| classes.contains(&class))
    })
}

impl MapStyle {
    /// Level Light: a quiet, neutral base map for the OpenMapTiles schema, from OpenFreeMap.
    ///
    /// This is the minimal built-in style (background and fills); it grows with the style system.
    pub fn light() -> Self {
        let fill =
            |id: &str, source_layer: &str, color: [f32; 4], filter: Option<FeatureFilter>, min_zoom: f32| LayerSpec {
                id: id.into(),
                min_zoom,
                max_zoom: 24.0,
                kind: LayerKind::Fill {
                    source: "openmaptiles".into(),
                    source_layer: source_layer.into(),
                    color,
                    filter,
                },
            };
        MapStyle {
            background: hex(0xF3F3F3),
            sources: vec![SourceSpec {
                id: "openmaptiles".into(),
                tiles: TileSource::TileJson { url: "https://tiles.openfreemap.org/planet".into() },
            }],
            layers: vec![
                fill(
                    "landcover-green",
                    "landcover",
                    hex(0xE7ECE5),
                    Some(class_in(&["wood", "grass", "farmland"])),
                    0.0,
                ),
                fill("landuse-residential", "landuse", hex(0xEEEEEE), Some(class_in(&["residential", "suburb"])), 6.0),
                fill("park", "park", hex(0xE2E9E0), None, 6.0),
                fill("water", "water", hex(0xCDD1D6), None, 0.0),
                fill("building", "building", hex(0xE3E3E3), None, 13.0),
            ],
        }
    }
}

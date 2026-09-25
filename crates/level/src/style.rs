//! Styles: Level Style documents (`docs/STYLE.md`), and how the runtime prepares one for building tiles and drawing.
//!
//! A style is split by evaluation class (`docs/STYLE.md` §10): paint that varies per feature is built into the tiles'
//! vertices (see `level_core::bucket`), and everything else is evaluated once per frame into uniforms here
//! ([`CompiledStyle::uniforms`]), with the palette of the current theme, or a blend of two during a theme switch.

use std::sync::{Arc, OnceLock};

use level_core::bucket::{BuildSpec, FillFeaturePaint, LayerBuild, LayerBuildKind, LineFeaturePaint};
use level_geometry::{LineCap as GeoCap, LineJoin as GeoJoin, LineStyle};
use level_style::{
    Color, Diagnostic, EvalContext, LayerKind, LineCap, LineJoin, Palette, Property, PropertyType, Source, Style,
    StyleError, TileSource as StyleTiles,
};

/// A parsed and validated Level Style document, and the theme to show it in. Cheap to clone.
#[derive(Clone, Debug)]
pub struct MapStyle {
    document: Arc<Style>,
    theme: Option<String>,
}

impl MapStyle {
    /// Parses a Level Style document (JSONC). Every problem is reported at once in the error.
    ///
    /// # Errors
    /// When the document has errors; warnings alone don't fail (see [`warnings`](Self::warnings)).
    pub fn from_jsonc(text: &str) -> Result<Self, StyleError> {
        Ok(Self { document: Arc::new(Style::from_jsonc(text)?), theme: None })
    }

    /// Level Light: a quiet, neutral base map for OpenFreeMap's OpenMapTiles data.
    pub fn light() -> Self {
        static LIGHT: OnceLock<MapStyle> = OnceLock::new();
        LIGHT
            .get_or_init(|| {
                MapStyle::from_jsonc(include_str!("../../../styles/level-light.jsonc"))
                    .unwrap_or_else(|e| panic!("the built-in Level Light style is invalid:\n{e}"))
            })
            .clone()
    }

    /// Level Dark: Level Light in its `dark` theme.
    pub fn dark() -> Self {
        Self::light().with_theme(Some("dark"))
    }

    /// This style shown in `theme` (`None`: the base palette). Unknown themes show the base palette.
    #[must_use]
    pub fn with_theme(mut self, theme: Option<&str>) -> Self {
        self.theme = theme.map(str::to_owned);
        self
    }

    /// The theme it's shown in.
    pub fn theme(&self) -> Option<&str> {
        self.theme.as_deref()
    }

    /// The document.
    pub fn document(&self) -> &Style {
        &self.document
    }

    /// Warnings from parsing (unknown keys and the like).
    pub fn warnings(&self) -> &[Diagnostic] {
        self.document.warnings()
    }
}

/// Where a vector source's tiles are.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SourceTiles {
    /// A TileJSON document names them (refreshed daily; the cached copy is used offline).
    TileJson(String),
    /// URL templates, used in turn by tile position.
    Templates(Vec<String>),
}

/// A vector source, ready for loading.
#[derive(Debug)]
pub(crate) struct CompiledSource {
    /// The id layers use; also names its folder in the tile cache.
    pub id: String,
    pub tiles: SourceTiles,
    /// Overrides of the TileJSON's zoom range.
    pub min_zoom: Option<u8>,
    pub max_zoom: Option<u8>,
    /// What workers build for this source's tiles.
    pub build: Arc<BuildSpec>,
    /// Some per-feature paint depends on zoom: over-zoomed tiles are rebuilt per zoom level.
    pub samples_zoom: bool,
    /// The tiles bake palette colours in (see [`BuildSpec::bakes_palette`]): theme switches rebuild them.
    pub bakes_palette: bool,
}

/// How a style layer is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DrawKind {
    Background,
    /// `per_feature`: the mesh format with per-feature paint. `outline`: the outline's `per_feature`, if drawn.
    Fill {
        source: usize,
        per_feature: bool,
        outline: Option<bool>,
    },
    Line {
        source: usize,
        per_feature: bool,
    },
}

/// A style layer the runtime draws.
#[derive(Clone, Debug)]
pub(crate) struct CompiledLayer {
    /// The layer's index in the document (what tile builds label their ranges with).
    pub index: u32,
    pub min_zoom: f64,
    pub max_zoom: f64,
    pub draw: DrawKind,
}

/// A style prepared for drawing.
#[derive(Debug)]
pub(crate) struct CompiledStyle {
    pub style: MapStyle,
    /// The palette of the style's theme.
    pub palette: Arc<Palette>,
    pub sources: Vec<CompiledSource>,
    /// Drawn layers, bottom to top.
    pub layers: Vec<CompiledLayer>,
}

/// Whether a property is built per feature.
fn per_feature<T: PropertyType>(property: &Property<T>) -> bool {
    property.class().depends_on_feature()
}

/// The property, if it's built per feature.
fn feature_part<T: PropertyType>(property: &Property<T>) -> Option<Property<T>> {
    per_feature(property).then(|| property.clone())
}

impl CompiledStyle {
    /// Prepares `style`. Layers of types the runtime doesn't draw yet (symbols, circles) and GeoJSON sources are
    /// skipped with a log message.
    pub fn compile(style: &MapStyle) -> Self {
        let document = style.document();
        let palette = Arc::new(document.palette(style.theme()));
        let mut source_ids: Vec<&str> = Vec::new();
        let mut sources: Vec<CompiledSource> = Vec::new();
        for (id, source) in document.sources() {
            match source {
                Source::Vector(vector) => {
                    source_ids.push(id);
                    sources.push(CompiledSource {
                        id: id.clone(),
                        tiles: match &vector.tiles {
                            StyleTiles::TileJson(url) => SourceTiles::TileJson(url.clone()),
                            StyleTiles::Templates(urls) => SourceTiles::Templates(urls.clone()),
                        },
                        min_zoom: vector.minzoom,
                        max_zoom: vector.maxzoom,
                        build: Arc::default(),
                        samples_zoom: false,
                        bakes_palette: false,
                    });
                }
                other => log::info!("source {id}: {} sources aren't drawn yet", other.type_name()),
            }
        }

        let mut builds: Vec<Vec<LayerBuild>> = sources.iter().map(|_| Vec::new()).collect();
        let mut layers = Vec::new();
        for (index, layer) in document.layers().iter().enumerate() {
            if !layer.visible {
                continue;
            }
            let index = index as u32;
            let source = layer.source.as_deref().and_then(|s| source_ids.iter().position(|id| *id == s));
            let draw = match (&layer.kind, source) {
                (LayerKind::Background(_), _) => DrawKind::Background,
                (LayerKind::Fill(fill), Some(source)) => {
                    let paint = &fill.paint;
                    let fill_paint =
                        FillFeaturePaint { color: feature_part(&paint.color), opacity: feature_part(&paint.opacity) };
                    let outline = paint.outline_color.as_ref().map(|color| LineFeaturePaint {
                        color: feature_part(color),
                        opacity: feature_part(&paint.opacity),
                        width: feature_part(&paint.outline_width),
                        ..LineFeaturePaint::default()
                    });
                    let draw = DrawKind::Fill {
                        source,
                        per_feature: !fill_paint.is_empty(),
                        outline: outline.as_ref().map(|o| !o.is_empty()),
                    };
                    builds[source].push(LayerBuild {
                        layer: index,
                        source_layer: layer.source_layer.clone().unwrap_or_default(),
                        filter: layer.filter.clone(),
                        min_zoom: layer.minzoom,
                        max_zoom: layer.maxzoom,
                        kind: LayerBuildKind::Fill { paint: fill_paint, outline },
                    });
                    draw
                }
                (LayerKind::Line(line), Some(source)) => {
                    let paint = &line.paint;
                    let line_paint = LineFeaturePaint {
                        color: feature_part(&paint.color),
                        opacity: feature_part(&paint.opacity),
                        width: feature_part(&paint.width),
                        offset: feature_part(&paint.offset),
                        blur: feature_part(&paint.blur),
                    };
                    let layout = &line.layout;
                    let style = LineStyle::new(
                        match layout.join {
                            LineJoin::Miter => GeoJoin::Miter,
                            LineJoin::Bevel => GeoJoin::Bevel,
                            LineJoin::Round => GeoJoin::Round,
                        },
                        match layout.cap {
                            LineCap::Butt => GeoCap::Butt,
                            LineCap::Square => GeoCap::Square,
                            LineCap::Round => GeoCap::Round,
                        },
                    )
                    .with_miter_limit(layout.miter_limit as f32);
                    let draw = DrawKind::Line { source, per_feature: !line_paint.is_empty() };
                    builds[source].push(LayerBuild {
                        layer: index,
                        source_layer: layer.source_layer.clone().unwrap_or_default(),
                        filter: layer.filter.clone(),
                        min_zoom: layer.minzoom,
                        max_zoom: layer.maxzoom,
                        kind: LayerBuildKind::Line { style, paint: line_paint },
                    });
                    draw
                }
                (LayerKind::Fill(_) | LayerKind::Line(_), None) => {
                    log::info!("layer {}: its source isn't drawn yet", layer.id);
                    continue;
                }
                (LayerKind::Symbol(_) | LayerKind::Circle(_), _) => {
                    log::debug!("layer {}: symbol and circle layers aren't drawn yet", layer.id);
                    continue;
                }
            };
            layers.push(CompiledLayer { index, min_zoom: layer.minzoom, max_zoom: layer.maxzoom, draw });
        }
        for (source, layers) in sources.iter_mut().zip(builds) {
            let build = BuildSpec { layers, palette: palette.clone() };
            source.samples_zoom = build.samples_zoom();
            source.bakes_palette = build.bakes_palette();
            source.build = Arc::new(build);
        }
        Self { style: style.clone(), palette, sources, layers }
    }

    /// The per-frame values of layer `layer` at `zoom`, with `palette`. `eval_zoom` is the evaluation zoom of the
    /// layer's tiles in view (for the blend factors of per-feature paint).
    pub fn uniforms(&self, layer: &CompiledLayer, zoom: f64, eval_zoom: f64, palette: &Palette) -> LayerUniforms {
        let Some(style_layer) = self.style.document().layers().get(layer.index as usize) else {
            return LayerUniforms::Background([0.0; 4]);
        };
        let eval = Eval { cx: EvalContext::new(palette).with_zoom(zoom), zoom, eval_zoom };
        match &style_layer.kind {
            LayerKind::Background(background) => {
                let color = eval.value(&background.paint.color);
                let opacity = eval.value(&background.paint.opacity);
                LayerUniforms::Background(straight(color, opacity))
            }
            LayerKind::Fill(fill) => {
                let paint = &fill.paint;
                let fill_uniforms = FillUniforms {
                    color: eval.color(&paint.color),
                    opacity: eval.number(&paint.opacity) as f32,
                    t: eval.t(&paint.color).max(eval.t(&paint.opacity)),
                };
                let outline = paint.outline_color.as_ref().map(|color| LineUniforms {
                    color: eval.color(color),
                    opacity: eval.number(&paint.opacity) as f32,
                    width: eval.number(&paint.outline_width) as f32,
                    offset: 0.0,
                    blur: 0.0,
                    t: [eval.t(color).max(eval.t(&paint.opacity)), eval.t(&paint.outline_width), 0.0, 0.0],
                    dash: None,
                });
                LayerUniforms::Fill { fill: fill_uniforms, outline }
            }
            LayerKind::Line(line) => {
                let paint = &line.paint;
                let dash = paint.dasharray.as_ref().map(|dasharray| {
                    let values = eval.value(dasharray);
                    let mut lengths = [0.0f32; 8];
                    for (slot, value) in lengths.iter_mut().zip(&values) {
                        *slot = value.max(0.0) as f32;
                    }
                    Dash { lengths, count: values.len().min(8) as u8 }
                });
                LayerUniforms::Line(LineUniforms {
                    color: eval.color(&paint.color),
                    opacity: eval.number(&paint.opacity) as f32,
                    width: eval.number_or(&paint.width, 1.0) as f32,
                    offset: eval.number_or(&paint.offset, 0.0) as f32,
                    blur: eval.number_or(&paint.blur, 0.0) as f32,
                    t: [
                        eval.t(&paint.color).max(eval.t(&paint.opacity)),
                        eval.t(&paint.width),
                        eval.t(&paint.offset),
                        eval.t(&paint.blur),
                    ],
                    dash: dash.filter(|d| d.count > 0 && d.lengths.iter().any(|&l| l > 0.0)),
                })
            }
            LayerKind::Symbol(_) | LayerKind::Circle(_) => LayerUniforms::Background([0.0; 4]),
        }
    }
}

/// Per-frame evaluation of one layer's properties.
struct Eval<'a> {
    cx: EvalContext<'a>,
    zoom: f64,
    eval_zoom: f64,
}

impl Eval<'_> {
    fn value<T: PropertyType>(&self, property: &Property<T>) -> T {
        property.eval(&self.cx)
    }

    /// A per-frame colour, or white when it's built per feature (the vertices carry it).
    fn color(&self, property: &Property<Color>) -> [f32; 4] {
        if per_feature(property) { [1.0; 4] } else { property.eval(&self.cx).to_array() }
    }

    /// A per-frame number, or 1 when it's built per feature (multiplied with the vertex value).
    fn number(&self, property: &Property<f64>) -> f64 {
        self.number_or(property, 1.0)
    }

    /// A per-frame number, or `neutral` when it's built per feature.
    fn number_or(&self, property: &Property<f64>, neutral: f64) -> f64 {
        if per_feature(property) { neutral } else { property.eval(&self.cx) }
    }

    /// The blend factor between a per-feature property's two zoom samples.
    fn t<T: PropertyType>(&self, property: &Property<T>) -> f32 {
        let class = property.class();
        if class.depends_on_feature() && class.depends_on_zoom() {
            property.zoom_stops(self.eval_zoom, self.eval_zoom + 1.0).factor(self.zoom)
        } else {
            0.0
        }
    }
}

/// Colour with opacity folded into alpha (straight alpha).
fn straight(color: Color, opacity: f64) -> [f32; 4] {
    let [r, g, b, a] = color.to_array();
    [r, g, b, a * opacity.clamp(0.0, 1.0) as f32]
}

/// A dash pattern in line widths: dash, gap, dash… (`count` of `lengths` used; odd counts repeat).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Dash {
    pub lengths: [f32; 8],
    pub count: u8,
}

/// Per-frame fill values. `color` and `opacity` multiply the vertex values of per-feature meshes (neutral when the
/// property is per feature); `t` blends those vertices' two zoom samples.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct FillUniforms {
    pub color: [f32; 4],
    pub opacity: f32,
    pub t: f32,
}

/// Per-frame line values (see `level_geometry::vertex` for how they combine with per-feature vertices). `t` blends
/// [colour and opacity, width, offset, blur].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct LineUniforms {
    pub color: [f32; 4],
    pub opacity: f32,
    pub width: f32,
    pub offset: f32,
    pub blur: f32,
    pub t: [f32; 4],
    pub dash: Option<Dash>,
}

/// A layer's per-frame values.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum LayerUniforms {
    /// Straight-alpha colour with the opacity folded in.
    Background([f32; 4]),
    Fill {
        fill: FillUniforms,
        outline: Option<LineUniforms>,
    },
    Line(LineUniforms),
}

#[cfg(test)]
mod tests {
    use super::*;

    const STYLE: &str = r##"{
      "version": 1,
      "sources": {
        "base": { "type": "vector", "tiles": ["https://t/{z}/{x}/{y}.pbf"], "maxzoom": 14 },
        "points": { "type": "geojson", "data": { "type": "FeatureCollection", "features": [] } }
      },
      "colors": { "land": "#f3f3f3", "water": "#cdd1d6", "road": "#ffffff" },
      "themes": { "dark": { "land": "#111111", "water": "#1a1d21", "road": "#262626" } },
      "layers": [
        { "id": "land", "type": "background", "color": "@land", "opacity": "interpolate(linear, zoom, 0 => 0.5, 10 => 1)" },
        { "id": "water", "type": "fill", "source": "base", "source_layer": "water", "color": "@water",
          "outline_color": "#000000", "outline_width": "interpolate(linear, zoom, 10 => 1, 20 => 3)" },
        { "id": "landuse", "type": "fill", "source": "base", "source_layer": "landuse",
          "color": "class == 'park' ? #00ff00 : @land" },
        { "id": "roads", "type": "line", "source": "base", "source_layer": "transportation", "color": "@road",
          "width": "interpolate(linear, zoom, 12 => class == 'primary' ? 2 : 1, 16 => class == 'primary' ? 8 : 4)",
          "dasharray": [2, 1], "join": "round", "cap": "round" },
        { "id": "hidden", "type": "line", "source": "base", "source_layer": "x", "visible": false },
        { "id": "pins", "type": "circle", "source": "points" }
      ]
    }"##;

    fn compiled() -> CompiledStyle {
        CompiledStyle::compile(&MapStyle::from_jsonc(STYLE).unwrap())
    }

    #[test]
    fn splits_paint_by_evaluation_class() {
        let c = compiled();
        assert_eq!(c.sources.len(), 1, "GeoJSON isn't drawn yet");
        assert_eq!(c.sources[0].tiles, SourceTiles::Templates(vec!["https://t/{z}/{x}/{y}.pbf".into()]));
        assert!(c.sources[0].samples_zoom, "road widths depend on zoom and class");
        assert!(!c.sources[0].bakes_palette, "landuse picks @land per feature: kept as a token");
        let draws: Vec<DrawKind> = c.layers.iter().map(|l| l.draw).collect();
        assert_eq!(
            draws,
            [
                DrawKind::Background,
                DrawKind::Fill { source: 0, per_feature: false, outline: Some(false) },
                DrawKind::Fill { source: 0, per_feature: true, outline: None },
                DrawKind::Line { source: 0, per_feature: true },
            ],
            "hidden and circle layers are skipped"
        );
        let build = &c.sources[0].build;
        assert_eq!(build.layers.len(), 3);
        let LayerBuildKind::Line { style, paint } = &build.layers[2].kind else { panic!() };
        assert_eq!((style.join, style.cap), (GeoJoin::Round, GeoCap::Round));
        assert!(paint.width.is_some() && paint.color.is_none(), "only the width is per feature");
    }

    #[test]
    fn per_frame_values() {
        let c = compiled();
        let palette = c.palette.clone();
        let at = |i: usize, zoom: f64| c.uniforms(&c.layers[i], zoom, zoom.floor(), &palette);

        let LayerUniforms::Background(land) = at(0, 5.0) else { panic!() };
        assert!((land[3] - 0.75).abs() < 1e-6 && (land[0] - 243.0 / 255.0).abs() < 1e-6);

        let LayerUniforms::Fill { fill, outline: Some(outline) } = at(1, 15.0) else { panic!() };
        assert_eq!(fill.color, Color::from_rgba8(0xcd, 0xd1, 0xd6, 255).to_array());
        assert!((outline.width - 2.0).abs() < 1e-6);

        // Per-feature colour: white uniform, the vertices carry it.
        let LayerUniforms::Fill { fill, .. } = at(2, 15.0) else { panic!() };
        assert_eq!((fill.color, fill.t), ([1.0; 4], 0.0));

        // Per-feature width with zoom: uniform width 1; the vertices hold the curve's stops around [14, 15] (12 and
        // 16), blended at (14.25 − 12) / 4.
        let LayerUniforms::Line(road) = at(3, 14.25) else { panic!() };
        assert_eq!(road.width, 1.0);
        assert!((road.t[1] - 0.5625).abs() < 1e-6, "{:?}", road.t);
        assert_eq!(road.dash.map(|d| (d.count, d.lengths[0], d.lengths[1])), Some((2, 2.0, 1.0)));
        assert_eq!(road.color, [1.0; 4]);
    }

    #[test]
    fn themes_swap_the_palette() {
        let dark = CompiledStyle::compile(&MapStyle::from_jsonc(STYLE).unwrap().with_theme(Some("dark")));
        let LayerUniforms::Background(land) = dark.uniforms(&dark.layers[0], 12.0, 12.0, &dark.palette) else {
            panic!()
        };
        assert_eq!(land, Color::from_rgba8(0x11, 0x11, 0x11, 255).to_array());
        // Mid-switch: half way between the palettes.
        let light = compiled();
        let mid = Palette::lerp(&light.palette, &dark.palette, 0.5);
        let LayerUniforms::Background(land) = light.uniforms(&light.layers[0], 12.0, 12.0, &mid) else { panic!() };
        let expected = Color::from_rgba8(0xf3, 0xf3, 0xf3, 255).lerp(Color::from_rgba8(0x11, 0x11, 0x11, 255), 0.5);
        assert_eq!(land, expected.to_array());
    }

    #[test]
    fn built_in_styles_parse() {
        let light = MapStyle::light();
        assert!(light.warnings().is_empty(), "{:?}", light.warnings());
        let compiled = CompiledStyle::compile(&light);
        assert!(!compiled.sources.is_empty() && compiled.layers.len() > 20);
        assert!(compiled.sources.iter().all(|s| !s.bakes_palette), "Level Light's theme switches never rebuild tiles");
        assert_eq!(MapStyle::dark().theme(), Some("dark"));
        assert!(light.document().themes().contains_key("dark"));
    }
}

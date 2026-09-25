//! Level Style: the style model, the JSONC parser, the expression language and the JSON Schema.
//!
//! The format is specified in `docs/STYLE.md`; this crate implements it exactly.
//!
//! - [`Style::from_jsonc`] loads a document, reporting every problem at once with its JSON path, line, column and a
//!   hint ([`StyleError`]).
//! - A [`Style`] holds sources, fonts, the palette and its themes, and [`Layer`]s. Each layer's [`LayerKind`] has
//!   typed paint and layout groups whose fields are [`Property`] values: constants, or compiled [`Expression`]s.
//! - Everything evaluates against an [`EvalContext`]: the zoom, the feature (any [`FeatureAccess`]), its state
//!   ([`StateAccess`]), the [`Palette`] of the active theme and the map language. Evaluation never fails: a property
//!   falls back to its default, and a filter excludes the feature.
//! - [`Style::set_layer_property`] and the other edits change a loaded style and return the [`StyleChange`] that tells
//!   the renderer how little it must redo.
//! - [`json_schema_string`] generates `styles/level-style.schema.json`, for editor autocomplete.
//!
//! ```
//! use level_style::{EvalContext, GeometryType, LayerKind, SimpleFeature, Style};
//!
//! let style = Style::from_jsonc(r##"{
//!   "version": 1,
//!   "sources": { "base": { "type": "vector", "tilejson": "https://example.com/tiles.json" } },
//!   "colors": { "road": "#ffffff", "accent": "#e8590c" },
//!   "themes": { "dark": { "road": "#3a3a3a" } },
//!   "layers": [{
//!     "id": "roads", "type": "line", "source": "base", "source_layer": "transportation",
//!     "filter": "class in ['primary', 'secondary'] && brunnel != 'tunnel'", // JSONC: comments are fine
//!     "color": "state.hover ? @accent : @road",
//!     "width": "interpolate(exp(1.5), zoom, 10 => 1, 18 => 12)",
//!   }]
//! }"##)?;
//!
//! let palette = style.palette(Some("dark"));
//! let road = SimpleFeature::new(GeometryType::Line).with("class", "primary");
//! let cx = EvalContext::new(&palette).with_zoom(14.0).with_feature(&road);
//!
//! let layer = style.layer("roads").expect("the layer exists");
//! assert!(layer.matches(&cx));
//! let LayerKind::Line(line) = &layer.kind else { panic!("a line layer") };
//! assert_eq!(line.paint.color.eval(&cx).to_string(), "#3a3a3a");
//! assert!((line.paint.width.eval(&cx) - 2.81).abs() < 0.01);
//! # Ok::<(), level_style::StyleError>(())
//! ```

#![warn(missing_docs)]

mod color;
mod context;
mod diag;
mod edit;
mod expr;
mod layers;
mod model;
mod palette;
mod parse;
mod property;
mod reader;
mod schema;
mod spec;
mod suggest;
mod value;

pub use color::{Color, ColorParseError};
pub use context::EvalContext;
pub use diag::{Diagnostic, DiagnosticKind, Severity, StyleError};
pub use edit::{Rebuild, StyleChange};
pub use expr::{Curve, EvalClass, Expression, ItemType, PaletteColor, PaletteUse, Type, ZoomStops};
pub use layers::{
    Anchor, BackgroundLayer, BackgroundPaint, CircleLayer, CircleLayout, CirclePaint, FillLayer, FillLayout, FillPaint,
    LayerKind, LayerType, LineCap, LineJoin, LineLayer, LineLayout, LinePaint, RotationAlignment, Shadow, SymbolLayer,
    SymbolLayout, SymbolPaint, SymbolPlacement, TextBackground, TextJustify, TextTransform,
};
pub use model::{
    Accessibility, ClusterOp, ClusterProperty, FeatureKeys, GeoJsonData, GeoJsonSource, Layer, Source, Style,
    TileSource, VectorSource,
};
pub use palette::Palette;
pub use property::{Keyword, Property, PropertyType};
pub use schema::{deserialize_with_mirror, json_schema, json_schema_string};
pub use spec::{PropertyKind, PropertySpec};
pub use value::{FeatureAccess, GeometryType, SimpleFeature, StateAccess, Value};

//! Feature state in tiles (`docs/STYLE.md` §12).
//!
//! Paint that reads `state` is computed per feature when a tile is built, with each feature's state of the moment,
//! like paint that reads feature data. The tile lists where those features' vertices are ([`StateFeature`]), so when a
//! feature's state changes the runtime works out its paint again ([`LayerBuild::feature_paint`]) and rewrites just
//! those vertices ([`FeaturePaint::write`]): no tile is rebuilt, and the change can fade ([`FeaturePaint::lerp`]).
//! Labels keep their per-feature values on the CPU, and are worked out again the same way
//! ([`SymbolBuild::feature_values`](crate::symbol::SymbolBuild::feature_values)).

use std::collections::BTreeMap;
use std::ops::Range;

use bytemuck::Pod;
use level_geometry::vertex::{CirclePaintVertex, FillPaintVertex, LinePaintVertex};
use level_mvt::Tile;
use level_style::{FeatureAccess, Palette, PaletteColor, StateAccess, Value};
use rustc_hash::FxHashMap;

use crate::bucket::{
    CircleSamplers, LayerBuild, LayerBuildKind, LineSamplers, MeshKind, MvtFeature, Part, Sampler, VertexColors, colors,
};
use crate::symbol::SymbolFeatureValues;

/// One feature's state: its keys and their values.
pub type FeatureState = BTreeMap<String, Value<'static>>;

/// The state of a source's features, by feature id (for GeoJSON, [`feature_key`](crate::geojson::feature_key) of the
/// feature's id).
pub type StateTable = FxHashMap<u64, FeatureState>;

/// Where a feature of a layer whose paint reads feature state is in a tile's paint buffers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StateFeature {
    /// The style layer, as [`LayerRange::layer`](crate::bucket::LayerRange::layer) names it.
    pub layer: u32,
    /// Which part of the layer.
    pub part: Part,
    /// The buffers its vertices are in.
    pub kind: MeshKind,
    /// The feature's id.
    pub key: u64,
    /// Its position in its tile layer ([`with_tile_feature`]).
    pub feature: u32,
    /// Its vertices in the `kind` buffer.
    pub vertices: Range<u32>,
}

/// One feature's paint in one layer part: the paint fields of its vertices. Their geometry fields mean nothing here.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FeaturePaint {
    /// A fill's colours.
    Fill(FillPaintVertex),
    /// A line's (or an outline's) colours, width, offset and blur.
    Line(LinePaintVertex),
    /// A circle's paint.
    Circle(CirclePaintVertex),
}

impl FeaturePaint {
    /// The paint of the vertex of `kind` at the start of `vertex` (its geometry fields left at their defaults, so
    /// paint compares equal whatever vertex it was read from). `None` for a format without per-feature paint, or too
    /// few bytes.
    pub fn read(kind: MeshKind, vertex: &[u8]) -> Option<FeaturePaint> {
        fn first<V: Pod>(bytes: &[u8]) -> Option<V> {
            bytes.get(..size_of::<V>()).map(bytemuck::pod_read_unaligned)
        }
        match kind {
            MeshKind::FillPaint => {
                first(vertex).map(|v: FillPaintVertex| FeaturePaint::Fill(FillPaintVertex { pos: [0, 0], ..v }))
            }
            MeshKind::LinePaint => first(vertex)
                .map(|v: LinePaintVertex| FeaturePaint::Line(LinePaintVertex { line: Default::default(), ..v })),
            MeshKind::CirclePaint => first(vertex).map(|v: CirclePaintVertex| {
                FeaturePaint::Circle(CirclePaintVertex { circle: Default::default(), ..v })
            }),
            MeshKind::Fill | MeshKind::Line | MeshKind::Circle => None,
        }
    }

    /// Puts this paint into every vertex of `vertices` (the bytes of vertices of its format), keeping their geometry.
    pub fn write(&self, vertices: &mut [u8]) {
        fn each<V: Pod>(vertices: &mut [u8], f: impl Fn(V) -> V) {
            for chunk in vertices.chunks_exact_mut(size_of::<V>()) {
                let vertex = f(bytemuck::pod_read_unaligned(chunk));
                chunk.copy_from_slice(bytemuck::bytes_of(&vertex));
            }
        }
        match *self {
            FeaturePaint::Fill(p) => each(vertices, |v: FillPaintVertex| FillPaintVertex { pos: v.pos, ..p }),
            FeaturePaint::Line(p) => each(vertices, |v: LinePaintVertex| LinePaintVertex { line: v.line, ..p }),
            FeaturePaint::Circle(p) => {
                each(vertices, |v: CirclePaintVertex| CirclePaintVertex { circle: v.circle, ..p });
            }
        }
    }

    /// The paint `t` (0–1) of the way from this to `to`. Numbers and colours blend at each zoom stop; a colour that
    /// changes palette slot switches halfway (it can't blend with a colour of the moment). Paint of another kind is
    /// just `to`.
    #[must_use]
    pub fn lerp(&self, to: &FeaturePaint, t: f32) -> FeaturePaint {
        let t = t.clamp(0.0, 1.0);
        match (self, to) {
            (FeaturePaint::Fill(a), FeaturePaint::Fill(b)) => {
                let (color, token) = mix_colors((a.color, a.token), (b.color, b.token), t);
                FeaturePaint::Fill(FillPaintVertex { color, token, ..*b })
            }
            (FeaturePaint::Line(a), FeaturePaint::Line(b)) => {
                let (color, token) = mix_colors((a.color, a.token), (b.color, b.token), t);
                FeaturePaint::Line(LinePaintVertex {
                    color,
                    token,
                    width: mix_unsigned(a.width, b.width, t),
                    offset: mix_signed(a.offset, b.offset, t),
                    blur: mix_unsigned(a.blur, b.blur, t),
                    ..*b
                })
            }
            (FeaturePaint::Circle(a), FeaturePaint::Circle(b)) => {
                let (color, token) = mix_colors((a.color, a.token), (b.color, b.token), t);
                let (stroke_color, stroke_token) =
                    mix_colors((a.stroke_color, a.stroke_token), (b.stroke_color, b.stroke_token), t);
                let (shadow_color, shadow_token) =
                    mix_colors((a.shadow_color, a.shadow_token), (b.shadow_color, b.shadow_token), t);
                FeaturePaint::Circle(CirclePaintVertex {
                    color,
                    token,
                    stroke_color,
                    stroke_token,
                    shadow_color,
                    shadow_token,
                    radius: mix_unsigned(a.radius, b.radius, t),
                    stroke_width: mix_unsigned(a.stroke_width, b.stroke_width, t),
                    blur: mix_unsigned(a.blur, b.blur, t),
                    shadow_blur: mix_unsigned(a.shadow_blur, b.shadow_blur, t),
                    shadow_offset: [0, 1].map(|i| mix_signed(a.shadow_offset[i], b.shadow_offset[i], t)),
                    ..*b
                })
            }
            _ => *to,
        }
    }
}

fn mix(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn mix_unsigned(a: [u16; 2], b: [u16; 2], t: f32) -> [u16; 2] {
    [0, 1].map(|i| mix(f32::from(a[i]), f32::from(b[i]), t).round() as u16)
}

fn mix_signed(a: [i16; 2], b: [i16; 2], t: f32) -> [i16; 2] {
    [0, 1].map(|i| mix(f32::from(a[i]), f32::from(b[i]), t).round() as i16)
}

/// Colours (sRGB bytes, straight alpha) and the palette slot each multiplies, at both zoom stops: blended per channel
/// where the slot stays the same, switched halfway where it changes.
fn mix_colors(a: ([[u8; 4]; 2], [u16; 2]), b: ([[u8; 4]; 2], [u16; 2]), t: f32) -> ([[u8; 4]; 2], [u16; 2]) {
    let mut out = b;
    for stop in 0..2 {
        if a.1[stop] == b.1[stop] {
            out.0[stop] = [0, 1, 2, 3].map(|c| mix(f32::from(a.0[stop][c]), f32::from(b.0[stop][c]), t).round() as u8);
        } else if t < 0.5 {
            out.0[stop] = a.0[stop];
            out.1[stop] = a.1[stop];
        }
    }
    out
}

impl LayerBuild {
    /// The paint of `feature` with `state` in this layer's `part`, as a tile built at evaluation zoom `zoom` stores it
    /// in its vertices (see [`Builder::build_with_states`](crate::bucket::Builder::build_with_states)). `None` when
    /// the part has no per-feature paint.
    pub fn feature_paint(
        &self,
        part: Part,
        feature: &dyn FeatureAccess,
        state: Option<&dyn StateAccess>,
        zoom: f64,
        palette: &Palette,
    ) -> Option<FeaturePaint> {
        match (&self.kind, part) {
            (LayerBuildKind::Fill { paint, .. }, Part::Fill) if !paint.is_empty() => {
                let color = paint.color.as_ref().map(|p| Sampler::new(p, zoom));
                let opacity = paint.opacity.as_ref().map(|p| Sampler::new(p, zoom));
                let VertexColors { color, token } = colors(color.as_ref(), opacity.as_ref(), palette, feature, state);
                Some(FeaturePaint::Fill(FillPaintVertex { pos: [0, 0], color, token }))
            }
            (LayerBuildKind::Fill { outline: Some(outline), .. }, Part::Outline) if !outline.is_empty() => {
                Some(FeaturePaint::Line(LineSamplers::new(outline, zoom).vertex(palette, feature, state)))
            }
            (LayerBuildKind::Line { paint, .. }, Part::Line) if !paint.is_empty() => {
                Some(FeaturePaint::Line(LineSamplers::new(paint, zoom).vertex(palette, feature, state)))
            }
            (LayerBuildKind::Circle { paint, .. }, Part::Circle) if !paint.is_empty() => {
                Some(FeaturePaint::Circle(CircleSamplers::new(paint, zoom).vertex(palette, feature, state)))
            }
            _ => None,
        }
    }
}

/// Runs `f` with feature `index` of tile layer `source_layer` in the MVT `bytes` (a tile's data), as expressions see
/// it. `None` if there's no such feature.
pub fn with_tile_feature<R>(
    bytes: &[u8],
    source_layer: &str,
    index: u32,
    f: impl FnOnce(&dyn FeatureAccess) -> R,
) -> Option<R> {
    let mut out = None;
    let mut f = Some(f);
    with_tile_features(bytes, source_layer, &[index], |_, feature| out = f.take().map(|f| f(feature)));
    out
}

/// Runs `f` with each feature of tile layer `source_layer` in the MVT `bytes` whose position is in `indices` (sorted,
/// without repeats), in one pass over the layer. Positions with no feature, or one that can't be read, are skipped.
pub fn with_tile_features(
    bytes: &[u8],
    source_layer: &str,
    indices: &[u32],
    mut f: impl FnMut(u32, &dyn FeatureAccess),
) {
    let Some(&last) = indices.last() else { return };
    let Ok(tile) = Tile::parse(bytes) else { return };
    let Ok(Some(layer)) = tile.layer(source_layer) else { return };
    let mut wanted = indices.iter().copied().peekable();
    for (index, feature) in (0u32..=last).zip(layer.features()) {
        if wanted.next_if_eq(&index).is_none() {
            continue;
        }
        if let Ok(feature) = feature {
            f(index, &MvtFeature { feature: &feature, keys: &[] });
        }
    }
}

impl SymbolFeatureValues {
    /// The values `t` (0–1) of the way from these to `to`, as [`FeaturePaint::lerp`] blends paint: numbers and colours
    /// blend, and a colour that changes palette slot (or a value only one side has) switches halfway.
    #[must_use]
    pub fn lerp(&self, to: &SymbolFeatureValues, t: f32) -> SymbolFeatureValues {
        let t = t.clamp(0.0, 1.0);
        fn halfway<T>(a: T, b: T, t: f32) -> T {
            if t < 0.5 { a } else { b }
        }
        let numbers = |a: Option<[f32; 2]>, b: Option<[f32; 2]>| match (a, b) {
            (Some(a), Some(b)) => Some([mix(a[0], b[0], t), mix(a[1], b[1], t)]),
            (a, b) => halfway(a, b, t),
        };
        let colors = |a: Option<[PaletteColor; 2]>, b: Option<[PaletteColor; 2]>| match (a, b) {
            (Some(a), Some(b)) => Some([0, 1].map(|i| match (a[i], b[i]) {
                (PaletteColor::Color(x), PaletteColor::Color(y)) => PaletteColor::Color(x.lerp(y, t)),
                (x, y) if x == y => x,
                (x, y) => halfway(x, y, t),
            })),
            (a, b) => halfway(a, b, t),
        };
        let offsets = |a: Option<[[f32; 2]; 2]>, b: Option<[[f32; 2]; 2]>| match (a, b) {
            (Some(a), Some(b)) => Some([0, 1].map(|i| [mix(a[i][0], b[i][0], t), mix(a[i][1], b[i][1], t)])),
            (a, b) => halfway(a, b, t),
        };
        SymbolFeatureValues {
            // Sizes and padding are layout: state can't change them.
            text_size: to.text_size,
            padding: to.padding,
            background_padding: to.background_padding,
            text_color: colors(self.text_color, to.text_color),
            text_opacity: numbers(self.text_opacity, to.text_opacity),
            halo_color: colors(self.halo_color, to.halo_color),
            halo_width: numbers(self.halo_width, to.halo_width),
            halo_blur: numbers(self.halo_blur, to.halo_blur),
            background_color: colors(self.background_color, to.background_color),
            background_radius: numbers(self.background_radius, to.background_radius),
            shadow_color: colors(self.shadow_color, to.shadow_color),
            shadow_blur: numbers(self.shadow_blur, to.shadow_blur),
            shadow_offset: offsets(self.shadow_offset, to.shadow_offset),
            icon_size: to.icon_size,
            icon_color: colors(self.icon_color, to.icon_color),
            icon_opacity: numbers(self.icon_opacity, to.icon_opacity),
        }
    }
}

#[cfg(test)]
mod tests;

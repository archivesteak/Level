//! Vertex formats of layers whose paint varies per feature, shared by the tile builder (which writes them) and the
//! renderer (which reads them).
//!
//! A paint property is either the same for every feature (constant or zoom-dependent: a per-frame uniform) or
//! computed per feature when a tile is built. Per-feature values are stored in the vertices at two zoom stops,
//! `lower` and `upper`, and blended per frame by the property's factor `t` (see `docs/STYLE.md` §10). A layer with
//! any per-feature paint uses the `*PaintVertex` format for all its features; the others use the plain formats.
//!
//! The vertex values combine with the per-frame uniforms so that one format serves every mix of classes:
//!
//! | Property | Shader value |
//! |---|---|
//! | colour | `mix(color[0] × palette[token[0]], color[1] × palette[token[1]], t) × uniform colour` (per channel, straight alpha) |
//! | opacity | folded into the vertex colour's alpha, then `× uniform opacity` |
//! | width | `mix(width[0], width[1], t) / 16 × uniform width` |
//! | offset | `mix(offset[0], offset[1], t) / 16 + uniform offset` |
//! | blur | `mix(blur[0], blur[1], t) / 16 + uniform blur` |
//!
//! Circles ([`CirclePaintVertex`]) combine the same way: their three colours like colours (fill and stroke opacity
//! folded into the fill and stroke colours), radius and stroke width like widths, and shadow blur and offset like
//! blurs and offsets. Their blur, a fraction of the radius, adds too: `mix(blur[0], blur[1], t) / 65535 + uniform
//! blur` ([`FRACTION_SCALE`]).
//!
//! So a per-feature property stores its value in the vertex and leaves the uniform neutral (white, 1 or 0), and a
//! per-frame property stores the neutral value in the vertex. Colours are gamma-space sRGB with straight alpha, as
//! in the style. Widths, offsets and blurs are dp in 1/16 steps ([`DP_SCALE`]).
//!
//! **Palette tokens.** A per-feature colour that picks a palette token (`class == 'park' ? @park : @land`) isn't
//! baked into the tile: the vertex stores the token's slot and a white colour (with the opacity in its alpha), and the
//! shader multiplies it with the token's colour from a per-frame palette table. Theme switches then cross-fade those
//! colours like any other, without rebuilding tiles. Slot 0 is white (no token); slot `n` is the palette's token
//! `n − 1` (tokens in name order), up to [`MAX_PALETTE_TOKENS`].

use bytemuck::{Pod, Zeroable};

use crate::LineVertex;

/// Fixed-point scale of dp values in vertices: 16 steps per dp, so `u16` reaches 4095 dp and `i16` ±2047 dp.
pub const DP_SCALE: f32 = 16.0;

/// Fixed-point scale of fractions (0–1) in vertices: `u16::MAX` is 1.
pub const FRACTION_SCALE: f32 = 65535.0;

/// Palette tokens a vertex can refer to. The renderer's palette table has one more entry: slot 0, white.
pub const MAX_PALETTE_TOKENS: usize = 255;

/// A fill vertex of a layer with per-feature paint: 16 bytes.
///
/// | Bytes | Field | Vertex format |
/// |---|---|---|
/// | 0–3 | [`pos`](Self::pos) | `Sint16x2` |
/// | 4–7 | [`color`](Self::color)`[0]` | `Unorm8x4` |
/// | 8–11 | [`color`](Self::color)`[1]` | `Unorm8x4` |
/// | 12–15 | [`token`](Self::token) | `Uint16x2` |
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct FillPaintVertex {
    /// Position in tile units.
    pub pos: [i16; 2],
    /// Colour × opacity at the lower and upper zoom stop: sRGB, straight alpha.
    pub color: [[u8; 4]; 2],
    /// The palette slot each colour multiplies (0: none).
    pub token: [u16; 2],
}

const _: () = assert!(size_of::<FillPaintVertex>() == 16);

/// A line vertex of a layer with per-feature paint: 36 bytes.
///
/// | Bytes | Field | Vertex format |
/// |---|---|---|
/// | 0–11 | [`line`](Self::line) | as [`LineVertex`] |
/// | 12–15 | [`color`](Self::color)`[0]` | `Unorm8x4` |
/// | 16–19 | [`color`](Self::color)`[1]` | `Unorm8x4` |
/// | 20–23 | [`width`](Self::width) | `Uint16x2` |
/// | 24–27 | [`offset`](Self::offset) | `Sint16x2` |
/// | 28–31 | [`blur`](Self::blur) | `Uint16x2` |
/// | 32–35 | [`token`](Self::token) | `Uint16x2` |
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub struct LinePaintVertex {
    /// The geometry.
    pub line: LineVertex,
    /// Colour × opacity at the lower and upper zoom stop: sRGB, straight alpha.
    pub color: [[u8; 4]; 2],
    /// Width in 1/16 dp at the two stops; 16 (1.0) when the width is per frame.
    pub width: [u16; 2],
    /// Offset in 1/16 dp at the two stops; 0 when the offset is per frame.
    pub offset: [i16; 2],
    /// Blur in 1/16 dp at the two stops; 0 when the blur is per frame.
    pub blur: [u16; 2],
    /// The palette slot each colour multiplies (0: none).
    pub token: [u16; 2],
}

const _: () = assert!(size_of::<LinePaintVertex>() == 36);

/// A corner of a circle's quad: 8 bytes. A circle is four of them around its centre ([`CircleVertex::quad`]), drawn
/// as two triangles; the shader moves each corner out on screen (circles stay round and keep their size in dp
/// whatever the map's rotation and pitch).
///
/// | Bytes | Field | Vertex format |
/// |---|---|---|
/// | 0–3 | [`pos`](Self::pos) | `Sint16x2` |
/// | 4–7 | [`corner`](Self::corner), [`reserved`](Self::reserved) | `Sint8x4` |
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct CircleVertex {
    /// The circle's centre in tile units (the same for its four corners).
    pub pos: [i16; 2],
    /// Which corner of the quad: −1 or 1 on each axis, x right and y down on screen.
    pub corner: [i8; 2],
    /// Unused (0): room for a per-feature slot, such as feature state's.
    pub reserved: [u8; 2],
}

const _: () = assert!(size_of::<CircleVertex>() == 8);

impl CircleVertex {
    /// The corners of a circle's quad in the order its indices ([`QUAD_INDICES`](Self::QUAD_INDICES)) expect:
    /// top left, top right, bottom left, bottom right.
    pub const CORNERS: [[i8; 2]; 4] = [[-1, -1], [1, -1], [-1, 1], [1, 1]];

    /// The two triangles of a quad of four vertices (relative to its first), each with positive signed area in
    /// screen coordinates (y down), as `lib.rs` describes for all triangles.
    pub const QUAD_INDICES: [u32; 6] = [0, 1, 2, 2, 1, 3];

    /// The four corners of a circle centred on `pos`.
    #[must_use]
    pub fn quad(pos: [i16; 2]) -> [CircleVertex; 4] {
        Self::CORNERS.map(|corner| CircleVertex { pos, corner, reserved: [0; 2] })
    }
}

/// A circle vertex of a layer with per-feature paint: 68 bytes.
///
/// | Bytes | Field | Vertex format |
/// |---|---|---|
/// | 0–7 | [`circle`](Self::circle) | as [`CircleVertex`] |
/// | 8–11 | [`color`](Self::color)`[0]` | `Unorm8x4` |
/// | 12–15 | [`color`](Self::color)`[1]` | `Unorm8x4` |
/// | 16–19 | [`stroke_color`](Self::stroke_color)`[0]` | `Unorm8x4` |
/// | 20–23 | [`stroke_color`](Self::stroke_color)`[1]` | `Unorm8x4` |
/// | 24–27 | [`shadow_color`](Self::shadow_color)`[0]` | `Unorm8x4` |
/// | 28–31 | [`shadow_color`](Self::shadow_color)`[1]` | `Unorm8x4` |
/// | 32–39 | [`token`](Self::token), [`stroke_token`](Self::stroke_token) | `Uint16x4` |
/// | 40–43 | [`shadow_token`](Self::shadow_token) | `Uint16x2` |
/// | 44–51 | [`radius`](Self::radius), [`stroke_width`](Self::stroke_width) | `Uint16x4` |
/// | 52–59 | [`blur`](Self::blur), [`shadow_blur`](Self::shadow_blur) | `Uint16x4` |
/// | 60–67 | [`shadow_offset`](Self::shadow_offset) | `Sint16x4` |
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct CirclePaintVertex {
    /// The geometry.
    pub circle: CircleVertex,
    /// Fill colour × opacity at the lower and upper zoom stop: sRGB, straight alpha.
    pub color: [[u8; 4]; 2],
    /// Stroke colour × stroke opacity at the two stops.
    pub stroke_color: [[u8; 4]; 2],
    /// Shadow colour at the two stops.
    pub shadow_color: [[u8; 4]; 2],
    /// The palette slot each fill colour multiplies (0: none).
    pub token: [u16; 2],
    /// The palette slot each stroke colour multiplies.
    pub stroke_token: [u16; 2],
    /// The palette slot each shadow colour multiplies.
    pub shadow_token: [u16; 2],
    /// Radius in 1/16 dp at the two stops; 16 (1.0) when the radius is per frame.
    pub radius: [u16; 2],
    /// Stroke width in 1/16 dp at the two stops; 16 (1.0) when the stroke width is per frame.
    pub stroke_width: [u16; 2],
    /// Blur (a fraction of the radius) in 1/65535 at the two stops; 0 when the blur is per frame.
    pub blur: [u16; 2],
    /// Shadow blur in 1/16 dp at the two stops; 0 when it is per frame.
    pub shadow_blur: [u16; 2],
    /// Shadow offset `[x, y]` in 1/16 dp (y down) at the two stops; 0 when it is per frame.
    pub shadow_offset: [[i16; 2]; 2],
}

const _: () = assert!(size_of::<CirclePaintVertex>() == 68);

/// A dp value as a vertex `u16` (clamped to 0–4095.9 dp; NaN is 0).
#[must_use]
pub fn dp_u16(dp: f64) -> u16 {
    (dp * f64::from(DP_SCALE)).round().clamp(0.0, f64::from(u16::MAX)) as u16
}

/// A dp value as a vertex `i16` (clamped to ±2047.9 dp; NaN is 0).
#[must_use]
pub fn dp_i16(dp: f64) -> i16 {
    (dp * f64::from(DP_SCALE)).round().clamp(f64::from(i16::MIN), f64::from(i16::MAX)) as i16
}

/// A fraction (0–1) as a vertex `u16` (clamped; NaN is 0).
#[must_use]
pub fn fraction_u16(fraction: f64) -> u16 {
    (fraction.clamp(0.0, 1.0) * f64::from(FRACTION_SCALE)).round() as u16
}

/// The vertex slot of palette token `index` (in name order), or `None` past [`MAX_PALETTE_TOKENS`].
#[must_use]
pub fn palette_slot(index: usize) -> Option<u16> {
    (index < MAX_PALETTE_TOKENS).then(|| index as u16 + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dp_fixed_point() {
        assert_eq!(dp_u16(1.0), 16);
        assert_eq!(dp_u16(2.53), 40);
        assert_eq!(dp_u16(-3.0), 0);
        assert_eq!(dp_u16(1e9), u16::MAX);
        assert_eq!(dp_u16(f64::NAN), 0);
        assert_eq!(dp_i16(-1.5), -24);
        assert_eq!(dp_i16(-1e9), i16::MIN);
        assert_eq!(dp_i16(f64::NAN), 0);
    }

    #[test]
    fn fraction_fixed_point() {
        assert_eq!(fraction_u16(0.0), 0);
        assert_eq!(fraction_u16(0.5), 32768);
        assert_eq!(fraction_u16(1.0), u16::MAX);
        assert_eq!(fraction_u16(2.0), u16::MAX);
        assert_eq!(fraction_u16(-1.0), 0);
        assert_eq!(fraction_u16(f64::NAN), 0);
    }

    #[test]
    fn circle_quads_wind_like_every_triangle() {
        let quad = CircleVertex::quad([7, -3]);
        assert!(quad.iter().all(|v| v.pos == [7, -3] && v.reserved == [0, 0]));
        // Each triangle has positive signed area in screen coordinates (y down): clockwise on screen.
        for triangle in CircleVertex::QUAD_INDICES.chunks_exact(3) {
            let [a, b, c] = [0, 1, 2].map(|i| quad[triangle[i] as usize].corner.map(i32::from));
            assert!((b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]) > 0, "{triangle:?}");
        }
        // Together they cover the quad: every corner is used.
        let mut used = CircleVertex::QUAD_INDICES.to_vec();
        used.sort_unstable();
        used.dedup();
        assert_eq!(used, [0, 1, 2, 3]);
    }

    #[test]
    fn palette_slots() {
        assert_eq!(palette_slot(0), Some(1));
        assert_eq!(palette_slot(MAX_PALETTE_TOKENS - 1), Some(MAX_PALETTE_TOKENS as u16));
        assert_eq!(palette_slot(MAX_PALETTE_TOKENS), None);
    }
}

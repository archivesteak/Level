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
    fn palette_slots() {
        assert_eq!(palette_slot(0), Some(1));
        assert_eq!(palette_slot(MAX_PALETTE_TOKENS - 1), Some(MAX_PALETTE_TOKENS as u16));
        assert_eq!(palette_slot(MAX_PALETTE_TOKENS), None);
    }
}

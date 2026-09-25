//! sRGB colours.

use std::fmt;
use std::str::FromStr;

/// An sRGB colour with straight (not premultiplied) alpha. Every channel is in `0.0..=1.0`.
///
/// Level blends colours in sRGB (gamma) space, channel by channel, to match design tools: see [`Color::lerp`].
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Color {
    /// Red, 0–1.
    pub r: f32,
    /// Green, 0–1.
    pub g: f32,
    /// Blue, 0–1.
    pub b: f32,
    /// Alpha (opacity), 0–1.
    pub a: f32,
}

/// Why a string isn't a valid colour. Returned by [`Color::parse`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ColorParseError {
    /// A `#` colour without 3, 4, 6 or 8 hex digits.
    #[error("a hex colour needs 3, 4, 6 or 8 hex digits")]
    Hex,
    /// A malformed `rgb()`, `rgba()`, `hsl()` or `hsla()` colour.
    #[error("malformed colour function")]
    Function,
    /// Not a colour syntax Level knows.
    #[error("not a colour: expected #hex, rgb(), rgba(), hsl() or hsla()")]
    Syntax,
}

impl Color {
    /// Opaque black.
    pub const BLACK: Color = Color::new(0.0, 0.0, 0.0, 1.0);
    /// Opaque white.
    pub const WHITE: Color = Color::new(1.0, 1.0, 1.0, 1.0);
    /// Fully transparent black.
    pub const TRANSPARENT: Color = Color::new(0.0, 0.0, 0.0, 0.0);

    /// A colour from straight-alpha sRGB channels in `0.0..=1.0`.
    pub const fn new(r: f32, g: f32, b: f32, a: f32) -> Color {
        Color { r, g, b, a }
    }

    /// A colour from 8-bit sRGB channels.
    pub fn from_rgba8(r: u8, g: u8, b: u8, a: u8) -> Color {
        Color::new(f32::from(r) / 255.0, f32::from(g) / 255.0, f32::from(b) / 255.0, f32::from(a) / 255.0)
    }

    /// A colour from channels in `0..=255` (alpha in `0..=1`), clamped. Non-finite channels become 0.
    pub fn from_rgb255(r: f64, g: f64, b: f64, a: f64) -> Color {
        Color::new(unit(r / 255.0), unit(g / 255.0), unit(b / 255.0), unit(a))
    }

    /// A colour from hue (degrees), saturation and lightness (`0..=1`) and alpha, clamped.
    pub fn from_hsla(hue: f64, saturation: f64, lightness: f64, alpha: f64) -> Color {
        let h = if hue.is_finite() { hue.rem_euclid(360.0) / 60.0 } else { 0.0 };
        let s = f64::from(unit(saturation));
        let l = f64::from(unit(lightness));
        let chroma = (1.0 - (2.0 * l - 1.0).abs()) * s;
        let x = chroma * (1.0 - (h % 2.0 - 1.0).abs());
        let (r, g, b) = match h {
            h if h < 1.0 => (chroma, x, 0.0),
            h if h < 2.0 => (x, chroma, 0.0),
            h if h < 3.0 => (0.0, chroma, x),
            h if h < 4.0 => (0.0, x, chroma),
            h if h < 5.0 => (x, 0.0, chroma),
            _ => (chroma, 0.0, x),
        };
        let m = l - chroma / 2.0;
        Color::new(unit(r + m), unit(g + m), unit(b + m), unit(alpha))
    }

    /// Parses a colour string: `#rgb`, `#rgba`, `#rrggbb`, `#rrggbbaa`, or `rgb()`, `rgba()`, `hsl()` and `hsla()`
    /// with comma- or space-separated arguments (CSS syntax, including percentages and `/ alpha`).
    ///
    /// This is how colour strings from feature data are converted. It never allocates.
    ///
    /// ```
    /// use level_style::Color;
    /// assert_eq!(Color::parse("#ff8800").unwrap(), Color::from_rgba8(255, 136, 0, 255));
    /// assert_eq!(Color::parse("rgb(255 136 0 / 50%)").unwrap(), Color::parse("rgba(255, 136, 0, 0.5)").unwrap());
    /// assert!(Color::parse("red").is_err());
    /// ```
    ///
    /// # Errors
    ///
    /// A [`ColorParseError`] when `text` isn't in one of these syntaxes, or a component is malformed.
    pub fn parse(text: &str) -> Result<Color, ColorParseError> {
        let text = text.trim();
        if let Some(hex) = text.strip_prefix('#') {
            return Color::from_hex_digits(hex).ok_or(ColorParseError::Hex);
        }
        let open = text.find('(').ok_or(ColorParseError::Syntax)?;
        let name = &text[..open];
        let body = text[open + 1..].strip_suffix(')').ok_or(ColorParseError::Function)?;
        let kind = if name.eq_ignore_ascii_case("rgb") || name.eq_ignore_ascii_case("rgba") {
            FunctionKind::Rgb
        } else if name.eq_ignore_ascii_case("hsl") || name.eq_ignore_ascii_case("hsla") {
            FunctionKind::Hsl
        } else {
            return Err(ColorParseError::Syntax);
        };
        parse_function(kind, body).ok_or(ColorParseError::Function)
    }

    /// Parses the hex digits of a `#` colour (without the `#`): 3, 4, 6 or 8 digits, case-insensitive.
    pub fn from_hex_digits(digits: &str) -> Option<Color> {
        let bytes = digits.as_bytes();
        let nibble = |i: usize| -> Option<u8> { (bytes[i] as char).to_digit(16).and_then(|d| u8::try_from(d).ok()) };
        let byte = |i: usize| -> Option<u8> { Some(nibble(i)? * 16 + nibble(i + 1)?) };
        match bytes.len() {
            3 | 4 => {
                let short = |i: usize| nibble(i).map(|n| n * 17);
                let a = if bytes.len() == 4 { short(3)? } else { 255 };
                Some(Color::from_rgba8(short(0)?, short(1)?, short(2)?, a))
            }
            6 | 8 => {
                let a = if bytes.len() == 8 { byte(6)? } else { 255 };
                Some(Color::from_rgba8(byte(0)?, byte(2)?, byte(4)?, a))
            }
            _ => None,
        }
    }

    /// Blends from `self` (at `t = 0`) to `other` (at `t = 1`), channel by channel in sRGB space, without
    /// premultiplying. `t` is not clamped.
    pub fn lerp(self, other: Color, t: f32) -> Color {
        let mix = |a: f32, b: f32| a + (b - a) * t;
        Color::new(mix(self.r, other.r), mix(self.g, other.g), mix(self.b, other.b), mix(self.a, other.a))
    }

    /// The same colour with its alpha replaced.
    pub fn with_alpha(self, a: f32) -> Color {
        Color { a, ..self }
    }

    /// `[r, g, b, a]` with straight alpha.
    pub fn to_array(self) -> [f32; 4] {
        [self.r, self.g, self.b, self.a]
    }

    /// `[r·a, g·a, b·a, a]`: premultiplied alpha, as blending on the GPU expects.
    pub fn to_premultiplied_array(self) -> [f32; 4] {
        [self.r * self.a, self.g * self.a, self.b * self.a, self.a]
    }

    /// 8-bit channels, rounded and clamped.
    pub fn to_rgba8(self) -> [u8; 4] {
        // The value is clamped to 0..=255 first, so the cast can't truncate.
        let q = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        [q(self.r), q(self.g), q(self.b), q(self.a)]
    }
}

impl FromStr for Color {
    type Err = ColorParseError;

    fn from_str(s: &str) -> Result<Color, ColorParseError> {
        Color::parse(s)
    }
}

/// Formats as `#rrggbb`, or `#rrggbbaa` when not opaque.
impl fmt::Display for Color {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [r, g, b, a] = self.to_rgba8();
        if a == 255 { write!(f, "#{r:02x}{g:02x}{b:02x}") } else { write!(f, "#{r:02x}{g:02x}{b:02x}{a:02x}") }
    }
}

/// Clamps to `0..=1`, mapping NaN to 0.
fn unit(v: f64) -> f32 {
    if v.is_nan() { 0.0 } else { v.clamp(0.0, 1.0) as f32 }
}

#[derive(Clone, Copy)]
enum FunctionKind {
    Rgb,
    Hsl,
}

/// Parses the inside of `rgb(…)` / `hsl(…)`: 3 or 4 components separated by commas, or by spaces with an optional
/// `/ alpha`.
fn parse_function(kind: FunctionKind, body: &str) -> Option<Color> {
    let mut parts: [&str; 4] = [""; 4];
    let mut count = 0;
    if body.contains(',') {
        for part in body.split(',') {
            *parts.get_mut(count)? = part.trim();
            count += 1;
        }
    } else {
        let (main, alpha) = match body.split_once('/') {
            Some((main, alpha)) => (main, Some(alpha.trim())),
            None => (body, None),
        };
        for part in main.split_whitespace() {
            *parts.get_mut(count)? = part;
            count += 1;
        }
        if let Some(alpha) = alpha {
            if count != 3 {
                return None;
            }
            parts[3] = alpha;
            count = 4;
        }
    }
    if count != 3 && count != 4 {
        return None;
    }
    let component = |text: &str, percent_scale: f64| -> Option<f64> {
        let (number, scale) = match text.strip_suffix('%') {
            Some(number) => (number, percent_scale),
            None => (text, 1.0),
        };
        let value: f64 = number.trim().parse().ok()?;
        value.is_finite().then_some(value * scale)
    };
    let alpha = if count == 4 { component(parts[3], 0.01)? } else { 1.0 };
    Some(match kind {
        FunctionKind::Rgb => Color::from_rgb255(
            component(parts[0], 2.55)?,
            component(parts[1], 2.55)?,
            component(parts[2], 2.55)?,
            alpha,
        ),
        FunctionKind::Hsl => {
            // The hue is in degrees, optionally written with a `deg` unit; a percentage makes no sense there.
            let hue_text = parts[0].strip_suffix("deg").unwrap_or(parts[0]);
            if hue_text.ends_with('%') {
                return None;
            }
            let hue = component(hue_text, 1.0)?;
            Color::from_hsla(hue, component(parts[1], 1.0)? / 100.0, component(parts[2], 1.0)? / 100.0, alpha)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: Color, b: Color) -> bool {
        a.to_array().iter().zip(b.to_array()).all(|(x, y)| (x - y).abs() < 1e-4)
    }

    #[test]
    fn hex_forms() {
        assert_eq!(Color::parse("#f80").unwrap(), Color::from_rgba8(255, 136, 0, 255));
        assert_eq!(Color::parse("#F808").unwrap(), Color::from_rgba8(255, 136, 0, 136));
        assert_eq!(Color::parse("#ff8800").unwrap(), Color::from_rgba8(255, 136, 0, 255));
        assert_eq!(Color::parse("#FF880080").unwrap(), Color::from_rgba8(255, 136, 0, 128));
        for bad in ["#", "#12", "#12345", "#1234567", "#123456789", "#ggg", "#ßß"] {
            assert_eq!(Color::parse(bad), Err(ColorParseError::Hex), "{bad}");
        }
    }

    #[test]
    fn functions() {
        let orange = Color::from_rgba8(255, 136, 0, 255);
        assert_eq!(Color::parse("rgb(255, 136, 0)").unwrap(), orange);
        assert_eq!(Color::parse("RGB(255 136 0)").unwrap(), orange);
        assert!(close(Color::parse("rgb(100%, 53.333333%, 0%)").unwrap(), orange));
        assert!(close(Color::parse("rgba(255, 136, 0, 0.5)").unwrap(), orange.with_alpha(0.5)));
        assert!(close(Color::parse("rgb(255 136 0 / 50%)").unwrap(), orange.with_alpha(0.5)));
        assert!(close(Color::parse("hsl(210, 50%, 40%)").unwrap(), Color::from_rgba8(0x33, 0x66, 0x99, 255)));
        assert!(close(
            Color::parse("hsla(210 50 40 / 0.25)").unwrap(),
            Color::from_rgba8(0x33, 0x66, 0x99, 255).with_alpha(0.25)
        ));
        assert!(close(Color::parse("rgb(300, -5, 0)").unwrap(), Color::new(1.0, 0.0, 0.0, 1.0)));
        for bad in
            ["rgb(1, 2)", "rgb(1, 2, 3, 4, 5)", "rgb(a, b, c)", "hsl(10%, 1, 1)", "rgb(1 2 3", "cmyk(1,2,3)", "red", ""]
        {
            assert!(Color::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn hsl_hues() {
        let cases = [
            (0.0, Color::new(1.0, 0.0, 0.0, 1.0)),
            (60.0, Color::new(1.0, 1.0, 0.0, 1.0)),
            (120.0, Color::new(0.0, 1.0, 0.0, 1.0)),
            (180.0, Color::new(0.0, 1.0, 1.0, 1.0)),
            (240.0, Color::new(0.0, 0.0, 1.0, 1.0)),
            (300.0, Color::new(1.0, 0.0, 1.0, 1.0)),
            (-60.0, Color::new(1.0, 0.0, 1.0, 1.0)),
            (720.0, Color::new(1.0, 0.0, 0.0, 1.0)),
        ];
        for (hue, expected) in cases {
            assert!(close(Color::from_hsla(hue, 1.0, 0.5, 1.0), expected), "{hue}");
        }
        assert!(close(Color::from_hsla(f64::NAN, 0.0, 1.0, 1.0), Color::WHITE));
    }

    #[test]
    fn lerp_display_premultiply() {
        let mid = Color::BLACK.lerp(Color::WHITE, 0.5);
        assert_eq!(mid, Color::new(0.5, 0.5, 0.5, 1.0));
        assert_eq!(mid.to_string(), "#808080");
        assert_eq!(Color::from_rgba8(255, 136, 0, 128).to_string(), "#ff880080");
        assert_eq!(Color::new(1.0, 0.5, 0.0, 0.5).to_premultiplied_array(), [0.5, 0.25, 0.0, 0.5]);
        assert_eq!("#abc".parse::<Color>().unwrap().to_string(), "#aabbcc");
    }
}

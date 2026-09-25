//! Property values.

use crate::reader::{Reader, zigzag64};

/// A property value from a layer's value table.
///
/// Strings borrow from the tile bytes. The variants mirror the MVT `Value` message; `Int`, `UInt` and `SInt` differ
/// only in how the encoder stored them, so use [`Value::as_f64`] to compare numbers regardless of encoding.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Value<'a> {
    /// `string_value`.
    String(&'a str),
    /// `float_value`.
    Float(f32),
    /// `double_value`.
    Double(f64),
    /// `int_value` (a plain varint).
    Int(i64),
    /// `uint_value`.
    UInt(u64),
    /// `sint_value` (zigzag-encoded).
    SInt(i64),
    /// `bool_value`.
    Bool(bool),
}

impl<'a> Value<'a> {
    /// The string, if this is a [`Value::String`].
    #[inline]
    pub const fn as_str(&self) -> Option<&'a str> {
        match *self {
            Self::String(s) => Some(s),
            _ => None,
        }
    }

    /// The value as `f64`, if it is a number of any encoding.
    ///
    /// Integers beyond ±2^53 are rounded to the nearest `f64`. Booleans and strings give `None`.
    #[inline]
    pub const fn as_f64(&self) -> Option<f64> {
        match *self {
            Self::Float(v) => Some(v as f64),
            Self::Double(v) => Some(v),
            Self::Int(v) | Self::SInt(v) => Some(v as f64),
            Self::UInt(v) => Some(v as f64),
            Self::String(_) | Self::Bool(_) => None,
        }
    }

    /// The boolean, if this is a [`Value::Bool`].
    #[inline]
    pub const fn as_bool(&self) -> Option<bool> {
        match *self {
            Self::Bool(b) => Some(b),
            _ => None,
        }
    }

    /// Decodes a `Value` message.
    ///
    /// Returns `None` if the message is malformed (truncated, invalid UTF-8) or sets no known field. If it sets
    /// several (which MVT forbids), the last one wins, as in protobuf. Unknown fields, such as extensions, are
    /// skipped.
    pub(crate) fn decode(bytes: &'a [u8]) -> Option<Self> {
        let mut r = Reader::new(bytes);
        let mut value = None;
        while !r.is_empty() {
            value = Some(match r.varint().ok()? {
                0x0a => Self::String(core::str::from_utf8(r.bytes().ok()?).ok()?),
                0x15 => Self::Float(f32::from_le_bytes(r.fixed().ok()?)),
                0x19 => Self::Double(f64::from_le_bytes(r.fixed().ok()?)),
                // int64 is a plain two's-complement varint.
                0x20 => Self::Int(r.varint().ok()? as i64),
                0x28 => Self::UInt(r.varint().ok()?),
                0x30 => Self::SInt(zigzag64(r.varint().ok()?)),
                0x38 => Self::Bool(r.varint().ok()? != 0),
                tag => {
                    r.skip_field(tag).ok()?;
                    continue;
                }
            });
        }
        value
    }
}

impl<'a> From<&'a str> for Value<'a> {
    #[inline]
    fn from(s: &'a str) -> Self {
        Self::String(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_every_type() {
        assert_eq!(Value::decode(&[0x0a, 2, b'h', b'i']), Some(Value::String("hi")));
        assert_eq!(Value::decode(&[0x0a, 0]), Some(Value::String("")));
        let f = 1.5f32.to_le_bytes();
        assert_eq!(Value::decode(&[0x15, f[0], f[1], f[2], f[3]]), Some(Value::Float(1.5)));
        let mut d = vec![0x19];
        d.extend((-2.25f64).to_le_bytes());
        assert_eq!(Value::decode(&d), Some(Value::Double(-2.25)));
        assert_eq!(Value::decode(&[0x20, 0x96, 0x01]), Some(Value::Int(150)));
        let minus_one = [0x20, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x01];
        assert_eq!(Value::decode(&minus_one), Some(Value::Int(-1)));
        assert_eq!(Value::decode(&[0x28, 0x05]), Some(Value::UInt(5)));
        assert_eq!(Value::decode(&[0x30, 0x03]), Some(Value::SInt(-2)));
        assert_eq!(Value::decode(&[0x38, 0x01]), Some(Value::Bool(true)));
        assert_eq!(Value::decode(&[0x38, 0x00]), Some(Value::Bool(false)));
    }

    #[test]
    fn malformed_values_are_none() {
        assert_eq!(Value::decode(&[]), None, "no field");
        assert_eq!(Value::decode(&[0x0a, 2, 0xff, 0xfe]), None, "invalid UTF-8");
        assert_eq!(Value::decode(&[0x0a, 5, b'a']), None, "truncated string");
        assert_eq!(Value::decode(&[0x15, 0, 0]), None, "truncated float");
        assert_eq!(Value::decode(&[0x19, 0, 0, 0, 0]), None, "truncated double");
        assert_eq!(Value::decode(&[0x28]), None, "missing varint");
        assert_eq!(Value::decode(&[0x0e]), None, "bad wire type");
        assert_eq!(Value::decode(&[0x40, 0x01]), None, "only an unknown field");
    }

    #[test]
    fn unknown_fields_are_skipped_and_last_wins() {
        // Extension field 8 before and after a bool.
        assert_eq!(Value::decode(&[0x40, 0x07, 0x38, 0x01, 0x42, 0x01, 0x00]), Some(Value::Bool(true)));
        assert_eq!(Value::decode(&[0x28, 0x05, 0x38, 0x01]), Some(Value::Bool(true)));
    }

    #[test]
    fn helpers() {
        assert_eq!(Value::String("a").as_str(), Some("a"));
        assert_eq!(Value::Int(1).as_str(), None);
        assert_eq!(Value::Float(0.5).as_f64(), Some(0.5));
        assert_eq!(Value::Double(0.25).as_f64(), Some(0.25));
        assert_eq!(Value::Int(-3).as_f64(), Some(-3.0));
        assert_eq!(Value::SInt(-4).as_f64(), Some(-4.0));
        assert_eq!(Value::UInt(7).as_f64(), Some(7.0));
        assert_eq!(Value::Bool(true).as_f64(), None);
        assert_eq!(Value::String("1").as_f64(), None);
        assert_eq!(Value::Bool(false).as_bool(), Some(false));
        assert_eq!(Value::UInt(1).as_bool(), None);
        assert_eq!(Value::from("x"), Value::String("x"));
    }
}

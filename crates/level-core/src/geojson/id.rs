//! Feature ids, and the 64-bit keys that tiles and feature state use for them.

use std::fmt;

/// A GeoJSON feature's id: its `id` member, or the `promote_id` property (`docs/STYLE.md` §3.2).
///
/// Ids are normalised as they are made, so equal JSON numbers give equal ids: a whole number from 0 to 2^64 − 1 is
/// always [`Unsigned`](Self::Unsigned) (`5` and `5.0` alike), and any other number is [`Number`](Self::Number).
#[derive(Clone, Debug, PartialEq)]
pub enum FeatureId {
    /// A whole number from 0 to 2^64 − 1.
    Unsigned(u64),
    /// Any other finite number: negative, fractional or beyond 2^64.
    Number(f64),
    /// A string.
    String(String),
}

impl FeatureId {
    /// The id a JSON value makes: a number or a string. Other values (and non-finite numbers) make none.
    pub fn from_json(value: &serde_json::Value) -> Option<FeatureId> {
        match value {
            serde_json::Value::Number(n) => match n.as_u64() {
                Some(n) => Some(FeatureId::Unsigned(n)),
                None => n.as_f64().and_then(FeatureId::from_f64),
            },
            serde_json::Value::String(s) => Some(FeatureId::String(s.clone())),
            _ => None,
        }
    }

    /// The id a number makes, normalised (see the type's docs). `None` for NaN and infinities.
    pub fn from_f64(n: f64) -> Option<FeatureId> {
        if !n.is_finite() {
            return None;
        }
        // 2^64 itself is the first whole number that doesn't fit.
        if n == n.trunc() && (0.0..18_446_744_073_709_551_616.0).contains(&n) {
            // Whole and in range, so the cast is exact (and -0.0 becomes 0).
            Some(FeatureId::Unsigned(n as u64))
        } else {
            Some(FeatureId::Number(n))
        }
    }

    /// The id as JSON.
    pub fn to_json(&self) -> serde_json::Value {
        match self {
            FeatureId::Unsigned(n) => serde_json::Value::from(*n),
            FeatureId::Number(n) => serde_json::Value::from(*n),
            FeatureId::String(s) => serde_json::Value::from(s.as_str()),
        }
    }
}

impl From<u64> for FeatureId {
    fn from(n: u64) -> Self {
        FeatureId::Unsigned(n)
    }
}

impl From<&str> for FeatureId {
    fn from(s: &str) -> Self {
        FeatureId::String(s.to_owned())
    }
}

impl From<String> for FeatureId {
    fn from(s: String) -> Self {
        FeatureId::String(s)
    }
}

impl fmt::Display for FeatureId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FeatureId::Unsigned(n) => write!(f, "{n}"),
            FeatureId::Number(n) => write!(f, "{n}"),
            FeatureId::String(s) => f.write_str(s),
        }
    }
}

/// The 64-bit key of a feature id: the id tiles carry (MVT feature ids are `u64`), and what feature state is keyed by.
///
/// The key is the same on every platform, in every run and in every version of Level:
///
/// - [`FeatureId::Unsigned`] ids are their own key;
/// - any other id is hashed: 64-bit FNV-1a over a type byte and the id's bytes (`'s'` and the UTF-8 of a string, or
///   `'n'` and the eight little-endian bytes of a number's IEEE 754 bits), mixed with the splitmix64 finaliser, and
///   with bit 63 set. So a hashed id never shares a key with a whole-number id below 2^63.
///
/// ```
/// use level_core::geojson::{FeatureId, feature_key};
/// assert_eq!(feature_key(&FeatureId::Unsigned(42)), 42);
/// let key = feature_key(&FeatureId::from("incident-17"));
/// assert!(key >= 1 << 63);
/// assert_eq!(key, feature_key(&FeatureId::String("incident-17".into())));
/// ```
pub fn feature_key(id: &FeatureId) -> u64 {
    match id {
        FeatureId::Unsigned(n) => *n,
        FeatureId::Number(n) => hashed(b'n', &n.to_bits().to_le_bytes()),
        FeatureId::String(s) => hashed(b's', s.as_bytes()),
    }
}

/// FNV-1a of `tag` and `bytes`, mixed, with bit 63 set.
fn hashed(tag: u8, bytes: &[u8]) -> u64 {
    const OFFSET: u64 = 0xCBF2_9CE4_8422_2325;
    const PRIME: u64 = 0x0100_0000_01B3;
    let mut hash = (OFFSET ^ u64::from(tag)).wrapping_mul(PRIME);
    for &byte in bytes {
        hash = (hash ^ u64::from(byte)).wrapping_mul(PRIME);
    }
    // The splitmix64 finaliser: every input bit affects every output bit.
    hash = (hash ^ (hash >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    hash = (hash ^ (hash >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    hash ^= hash >> 31;
    hash | (1 << 63)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn json_ids_are_normalised() {
        let id = |v: serde_json::Value| FeatureId::from_json(&v);
        assert_eq!(id(json!(5)), Some(FeatureId::Unsigned(5)));
        assert_eq!(id(json!(5.0)), Some(FeatureId::Unsigned(5)));
        assert_eq!(id(json!(-0.0)), Some(FeatureId::Unsigned(0)));
        assert_eq!(id(json!(u64::MAX)), Some(FeatureId::Unsigned(u64::MAX)));
        assert_eq!(id(json!(-3)), Some(FeatureId::Number(-3.0)));
        assert_eq!(id(json!(2.5)), Some(FeatureId::Number(2.5)));
        assert_eq!(id(json!(1e30)), Some(FeatureId::Number(1e30)));
        assert_eq!(id(json!("a")), Some(FeatureId::String("a".into())));
        assert_eq!(id(json!(null)), None);
        assert_eq!(id(json!(true)), None);
        assert_eq!(id(json!([1])), None);
        assert_eq!(FeatureId::from_f64(f64::NAN), None);
        assert_eq!(FeatureId::from_f64(f64::INFINITY), None);
        assert_eq!(FeatureId::from_f64(18_446_744_073_709_551_616.0), Some(FeatureId::Number(1.8446744073709552e19)));
        for id in [FeatureId::Unsigned(7), FeatureId::Number(-1.5), FeatureId::from("x")] {
            assert_eq!(FeatureId::from_json(&id.to_json()), Some(id.clone()));
        }
        assert_eq!(FeatureId::from("id").to_string(), "id");
        assert_eq!(FeatureId::Number(-2.5).to_string(), "-2.5");
    }

    #[test]
    fn keys_are_stable() {
        // Pinned: these must never change, since feature state and hosts rely on them. (Cross-checked with an
        // independent implementation of the documented algorithm.)
        assert_eq!(feature_key(&FeatureId::Unsigned(0)), 0);
        assert_eq!(feature_key(&FeatureId::Unsigned(u64::MAX)), u64::MAX);
        assert_eq!(feature_key(&FeatureId::from("")), 0xBDF1_8D39_90FB_6460);
        assert_eq!(feature_key(&FeatureId::from("incident-17")), 0xAD00_2DFF_D095_7E64);
        assert_eq!(feature_key(&FeatureId::Number(-1.0)), 0xE914_CF51_8494_900D);
        assert_eq!(feature_key(&FeatureId::Number(0.5)), 0x8075_CD6B_5F20_BC13);
    }

    #[test]
    fn hashed_keys_spread_and_keep_types_apart() {
        let mut keys = std::collections::HashSet::new();
        for i in 0..10_000 {
            let key = feature_key(&FeatureId::String(format!("feature-{i}")));
            assert!(key >= 1 << 63);
            assert!(keys.insert(key), "collision at {i}");
        }
        // "1" the string and 1.5 the number never collide by construction of the type byte; nor do 1 and "1".
        assert_ne!(feature_key(&FeatureId::from("1")), feature_key(&FeatureId::Unsigned(1)));
        assert_ne!(feature_key(&FeatureId::Number(-1.0)), feature_key(&FeatureId::from("-1")));
    }
}

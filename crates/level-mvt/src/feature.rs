//! Features and their properties.

use core::iter::FusedIterator;

use crate::reader::Reader;
use crate::{GeomType, Geometry, Layer, Result, Value};

/// One feature of a [`Layer`]: an id, a geometry type, packed property tags and an undecoded geometry.
///
/// A `Feature` is a few borrowed slices, cheap to copy. It borrows the layer (`'l`) for its key and value tables, and
/// the tile bytes (`'a`) for everything else; property values borrow only the tile bytes, so they may outlive the
/// layer.
///
/// Property lookups scan the packed tags without allocating. Tags that are malformed (a truncated varint, an odd
/// count) or that point past the key or value table are skipped, as are values that failed to decode; a lookup then
/// behaves as if the property were absent.
#[derive(Debug, Clone, Copy)]
pub struct Feature<'l, 'a> {
    layer: &'l Layer<'a>,
    id: Option<u64>,
    geom_type: GeomType,
    tags: &'a [u8],
    geometry: &'a [u8],
}

impl<'l, 'a> Feature<'l, 'a> {
    /// Decodes a `Feature` message of `layer`.
    ///
    /// Singular fields that appear more than once keep their last value, as in protobuf. That includes the packed
    /// `tags` and `geometry` fields, which MVT encoders never split.
    #[inline]
    pub(crate) fn parse(layer: &'l Layer<'a>, bytes: &'a [u8]) -> Result<Self> {
        let mut feature = Self { layer, id: None, geom_type: GeomType::Unknown, tags: &[], geometry: &[] };
        let mut r = Reader::new(bytes);
        while !r.is_empty() {
            match r.varint()? {
                0x08 => feature.id = Some(r.varint_wide()?),
                0x12 => feature.tags = r.bytes()?,
                0x18 => feature.geom_type = GeomType::from_raw(r.varint()?),
                0x22 => feature.geometry = r.bytes()?,
                tag => r.skip_field(tag)?,
            }
        }
        Ok(feature)
    }

    /// The feature id, if the encoder wrote one. An explicit id of 0 is `Some(0)`.
    #[inline]
    pub const fn id(&self) -> Option<u64> {
        self.id
    }

    /// The geometry type.
    #[inline]
    pub const fn geom_type(&self) -> GeomType {
        self.geom_type
    }

    /// The layer this feature belongs to.
    #[inline]
    pub const fn layer(&self) -> &'l Layer<'a> {
        self.layer
    }

    /// The value of the property whose key has index `key_idx` in the layer's key table (see
    /// [`Layer::key_index`]). If the feature has the key more than once, the first occurrence wins.
    #[inline]
    pub fn property_by_index(&self, key_idx: u32) -> Option<Value<'a>> {
        // A tag naming a key past the table is malformed, even if its value is fine.
        self.layer.key(key_idx)?;
        let key_idx = u64::from(key_idx);
        let mut tags = Reader::new(self.tags);
        while !tags.is_empty() {
            let key = tags.varint().ok()?;
            let value = tags.varint().ok()?;
            if key == key_idx {
                return self.layer.value(u32::try_from(value).ok()?);
            }
        }
        None
    }

    /// The value of the property named `key`.
    ///
    /// This searches the layer's key table on every call. To look the same key up in many features, resolve it once
    /// with [`Layer::key_index`] and use [`property_by_index`](Self::property_by_index).
    #[inline]
    pub fn property(&self, key: &str) -> Option<Value<'a>> {
        self.property_by_index(self.layer.key_index(key)?)
    }

    /// Iterates the properties as `(key, value)` pairs, in tag order.
    #[inline]
    pub fn properties(&self) -> Properties<'l, 'a> {
        Properties { layer: self.layer, tags: Reader::new(self.tags) }
    }

    /// Decodes the geometry into `out`, replacing its contents but keeping its capacity.
    ///
    /// See [`Geometry`] for the layout, ring grouping and the malformations that are repaired rather than rejected.
    /// Features of [`GeomType::Unknown`] decode to an empty geometry.
    ///
    /// # Errors
    ///
    /// Fails if the command stream is malformed: [`Error::Geometry`](crate::Error::Geometry) for a command sequence
    /// the rules reject, [`Error::UnexpectedEof`](crate::Error::UnexpectedEof) for missing parameters, or
    /// [`Error::VarintOverflow`](crate::Error::VarintOverflow). `out` is then left empty.
    #[inline]
    pub fn geometry(&self, out: &mut Geometry) -> Result<()> {
        out.decode(self.geometry, self.geom_type)
    }
}

/// An iterator over a feature's properties, returned by [`Feature::properties`].
///
/// It skips tags that point past the key or value table and values that failed to decode, and stops at the first
/// truncated or overlong tag varint.
#[derive(Debug, Clone)]
pub struct Properties<'l, 'a> {
    layer: &'l Layer<'a>,
    tags: Reader<'a>,
}

impl<'a> Iterator for Properties<'_, 'a> {
    type Item = (&'a str, Value<'a>);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        while !self.tags.is_empty() {
            let (Ok(key), Ok(value)) = (self.tags.varint(), self.tags.varint()) else {
                self.tags = Reader::default();
                return None;
            };
            let key = u32::try_from(key).ok().and_then(|k| self.layer.key(k));
            let value = u32::try_from(value).ok().and_then(|v| self.layer.value(v));
            if let (Some(key), Some(value)) = (key, value) {
                return Some((key, value));
            }
        }
        None
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        // Each pair takes at least two bytes.
        (0, Some(self.tags.len() / 2))
    }
}

impl FusedIterator for Properties<'_, '_> {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{Msg, feature, layer, put_varint, string_value};

    /// A layer with keys `class`, `name`, `rank` and values `"primary"`, `"Main St"`, `3`, and a broken value.
    fn table() -> Msg {
        layer("t")
            .bytes(3, b"class")
            .bytes(3, b"name")
            .bytes(3, b"rank")
            .msg(4, string_value("primary"))
            .msg(4, string_value("Main St"))
            .msg(4, Msg::new().varint(6, 6))
            .msg(4, Msg::new().bytes(1, &[0xff]))
    }

    fn with_feature(feature: Msg) -> Vec<u8> {
        table().msg(2, feature).0
    }

    fn props<'a>(layer: &Layer<'a>) -> Vec<(&'a str, Value<'a>)> {
        layer.features().next().unwrap().unwrap().properties().collect()
    }

    #[test]
    fn fields() {
        let bytes = with_feature(feature(3, &[], &[]).varint(1, 42));
        let layer = Layer::parse(&bytes).unwrap();
        let f = layer.features().next().unwrap().unwrap();
        assert_eq!(f.id(), Some(42));
        assert_eq!(f.geom_type(), GeomType::Polygon);
        assert_eq!(f.layer().name(), "t");

        let bytes = with_feature(Msg::new());
        let layer = Layer::parse(&bytes).unwrap();
        let f = layer.features().next().unwrap().unwrap();
        assert_eq!(f.id(), None);
        assert_eq!(f.geom_type(), GeomType::Unknown);
        assert_eq!(f.properties().count(), 0);
        let mut g = Geometry::new();
        f.geometry(&mut g).unwrap();
        assert!(g.is_empty());

        let bytes = with_feature(feature(9, &[], &[]).varint(1, 0));
        let layer = Layer::parse(&bytes).unwrap();
        let f = layer.features().next().unwrap().unwrap();
        assert_eq!((f.id(), f.geom_type()), (Some(0), GeomType::Unknown));
    }

    #[test]
    fn property_lookups() {
        let bytes = with_feature(feature(2, &[0, 0, 1, 1, 2, 2], &[]));
        let layer = Layer::parse(&bytes).unwrap();
        let f = layer.features().next().unwrap().unwrap();
        assert_eq!(f.property_by_index(0), Some(Value::String("primary")));
        assert_eq!(f.property_by_index(1), Some(Value::String("Main St")));
        assert_eq!(f.property_by_index(2), Some(Value::SInt(3)));
        assert_eq!(f.property_by_index(3), None);
        assert_eq!(f.property("name").and_then(|v| v.as_str()), Some("Main St"));
        assert_eq!(f.property("rank").and_then(|v| v.as_f64()), Some(3.0));
        assert_eq!(f.property("missing"), None);
        assert_eq!(
            props(&layer),
            vec![("class", Value::String("primary")), ("name", Value::String("Main St")), ("rank", Value::SInt(3)),]
        );
    }

    #[test]
    fn first_duplicate_wins() {
        let bytes = with_feature(feature(2, &[0, 1, 0, 0], &[]));
        let layer = Layer::parse(&bytes).unwrap();
        let f = layer.features().next().unwrap().unwrap();
        assert_eq!(f.property("class"), Some(Value::String("Main St")));
        assert_eq!(f.properties().count(), 2);
    }

    #[test]
    fn bad_tags_are_skipped() {
        // Key 9 and value 9 are out of range, value 3 failed to decode, and the last key has no value.
        let bytes = with_feature(feature(2, &[9, 0, 0, 9, 1, 3, 2, 2, 1], &[]));
        let layer = Layer::parse(&bytes).unwrap();
        let f = layer.features().next().unwrap().unwrap();
        assert_eq!(f.property("class"), None);
        assert_eq!(f.property("name"), None);
        assert_eq!(f.property("rank"), Some(Value::SInt(3)));
        assert_eq!(f.property_by_index(9), None);
        assert_eq!(props(&layer), vec![("rank", Value::SInt(3))]);
    }

    #[test]
    fn malformed_tag_varints_end_the_scan() {
        // Pair (2, 2), then a truncated varint.
        let bytes = with_feature(Msg::new().bytes(2, &[2, 2, 0x80]));
        let layer = Layer::parse(&bytes).unwrap();
        let f = layer.features().next().unwrap().unwrap();
        assert_eq!(f.property("rank"), Some(Value::SInt(3)));
        assert_eq!(f.property("class"), None);
        let mut properties = f.properties();
        assert_eq!(properties.next(), Some(("rank", Value::SInt(3))));
        assert_eq!(properties.next(), None);
        assert_eq!(properties.next(), None);

        // Indices wider than 32 bits never alias a small one.
        let mut tags = Vec::new();
        put_varint(&mut tags, 1 << 32);
        put_varint(&mut tags, 0);
        put_varint(&mut tags, 1);
        put_varint(&mut tags, (1 << 32) | 1);
        let bytes = with_feature(Msg::new().bytes(2, &tags));
        let layer = Layer::parse(&bytes).unwrap();
        let f = layer.features().next().unwrap().unwrap();
        assert_eq!(f.property_by_index(0), None);
        assert_eq!(f.property_by_index(1), None);
        assert_eq!(f.properties().count(), 0);
    }

    #[test]
    fn geometry() {
        let bytes = with_feature(feature(2, &[], &[9, 4, 4, 10, 2, 2]));
        let layer = Layer::parse(&bytes).unwrap();
        let f = layer.features().next().unwrap().unwrap();
        let mut g = Geometry::new();
        f.geometry(&mut g).unwrap();
        assert_eq!(g.kind(), GeomType::LineString);
        assert_eq!(g.points(), &[[2, 2], [3, 3]]);
    }

    #[test]
    fn last_singular_field_wins() {
        let bytes = with_feature(feature(1, &[0, 0], &[9, 2, 2]).varint(3, 2).packed(2, &[1, 1]).packed(4, &[9, 4, 4]));
        let layer = Layer::parse(&bytes).unwrap();
        let f = layer.features().next().unwrap().unwrap();
        assert_eq!(f.geom_type(), GeomType::LineString);
        assert_eq!(f.properties().collect::<Vec<_>>(), vec![("name", Value::String("Main St"))]);
    }
}

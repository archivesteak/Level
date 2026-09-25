//! Layers: key and value tables and feature iteration.

use core::iter::FusedIterator;
use core::ops::Range;

use crate::reader::Reader;
use crate::{Error, Feature, Result, Value};

/// The extent a layer has when its `extent` field is missing.
pub const DEFAULT_EXTENT: u32 = 4096;

/// One layer of a tile, with its key and value tables decoded.
///
/// Parsing a layer walks its top-level fields once: it validates their framing, decodes the key and value tables
/// and counts the features, but decodes no feature. [`features`](Self::features) then decodes features one at a time
/// as it is iterated.
///
/// Keys must be valid UTF-8, or the layer fails to parse. Values are decoded when the layer is parsed, so property
/// lookups are a table index; a value that fails to decode (truncated, invalid UTF-8, or with no known field) reads
/// as absent.
#[derive(Debug, Clone)]
pub struct Layer<'a> {
    name: &'a str,
    version: u32,
    extent: u32,
    /// The part of the layer message from the first feature to the end of the last one.
    features: &'a [u8],
    feature_count: usize,
    keys: Vec<&'a str>,
    values: Vec<Option<Value<'a>>>,
}

impl<'a> Layer<'a> {
    /// Parses a `Layer` message.
    ///
    /// If the message has several `name` fields, the first wins (so the name matches the one
    /// [`Tile::parse`](crate::Tile::parse) records); for `version` and `extent` the last wins, as in protobuf.
    ///
    /// # Errors
    ///
    /// Fails if the layer's framing is malformed (truncated fields, invalid tags or varints), a key or the name is
    /// not UTF-8, the name is missing, or the extent is 0.
    pub fn parse(bytes: &'a [u8]) -> Result<Self> {
        let mut name = None;
        let mut version = 1;
        let mut extent = DEFAULT_EXTENT;
        let mut keys = Vec::new();
        let mut values = ValueTable::default();
        let mut feature_count = 0;
        // Byte range of the features, as offsets into `bytes`.
        let (mut first, mut last) = (None, 0);
        let mut r = Reader::new(bytes);
        while !r.is_empty() {
            let field_start = bytes.len() - r.len();
            match r.varint()? {
                0x0a => {
                    let raw = r.bytes()?;
                    if name.is_none() {
                        name = Some(core::str::from_utf8(raw).map_err(|_| Error::InvalidUtf8)?);
                    }
                }
                0x12 => {
                    r.bytes()?;
                    feature_count += 1;
                    first.get_or_insert(field_start);
                    last = bytes.len() - r.len();
                }
                0x1a => keys.push(core::str::from_utf8(r.bytes()?).map_err(|_| Error::InvalidUtf8)?),
                0x22 => {
                    let raw = r.bytes()?;
                    values.push(bytes, field_start..bytes.len() - r.len(), raw);
                }
                // uint32 fields: higher bits are dropped, as in protobuf.
                0x28 => extent = r.varint()? as u32,
                0x78 => version = r.varint()? as u32,
                tag => r.skip_field(tag)?,
            }
        }
        let name = name.ok_or(Error::MissingLayerName)?;
        if extent == 0 {
            return Err(Error::InvalidExtent);
        }
        let features = first.and_then(|first| bytes.get(first..last)).unwrap_or_default();
        Ok(Self { name, version, extent, features, feature_count, keys, values: values.finish(bytes) })
    }

    /// The layer name.
    #[inline]
    pub const fn name(&self) -> &'a str {
        self.name
    }

    /// The MVT version: 2 for current tiles, 1 if the field is missing. Other values are passed through.
    #[inline]
    pub const fn version(&self) -> u32 {
        self.version
    }

    /// The size of the tile in tile units: coordinates `0..extent` lie inside the tile. [`DEFAULT_EXTENT`] (4096)
    /// if the field is missing; never 0.
    #[inline]
    pub const fn extent(&self) -> u32 {
        self.extent
    }

    /// The number of features.
    #[inline]
    pub const fn feature_count(&self) -> usize {
        self.feature_count
    }

    /// The key table, in index order.
    #[inline]
    pub fn keys(&self) -> &[&'a str] {
        &self.keys
    }

    /// The key with index `idx`.
    #[inline]
    pub fn key(&self, idx: u32) -> Option<&'a str> {
        self.keys.get(idx as usize).copied()
    }

    /// The index of `key` in the key table, for [`Feature::property_by_index`]. Resolve the keys a style uses once
    /// per layer, then look them up in each feature by index.
    ///
    /// This is a linear search; if the table repeats a key, the first index is returned.
    #[inline]
    pub fn key_index(&self, key: &str) -> Option<u32> {
        // The table is never longer than the tile, so the index fits in u32 for any tile below 4 GiB.
        self.keys.iter().position(|&k| k == key).and_then(|i| u32::try_from(i).ok())
    }

    /// The number of entries in the value table, including values that failed to decode.
    #[inline]
    pub fn value_count(&self) -> usize {
        self.values.len()
    }

    /// The value with index `idx`, or `None` if the index is out of range or the value failed to decode.
    #[inline]
    pub fn value(&self, idx: u32) -> Option<Value<'a>> {
        self.values.get(idx as usize).copied().flatten()
    }

    /// Iterates the features in order, decoding each one as it goes.
    ///
    /// A feature whose own fields are malformed yields an error, and iteration continues with the next one. The
    /// iterator yields exactly [`feature_count`](Self::feature_count) items.
    #[inline]
    pub fn features(&self) -> Features<'_, 'a> {
        Features { layer: self, reader: Reader::new(self.features), remaining: self.feature_count }
    }
}

/// Builds a layer's value table.
///
/// Most values are short strings, and validating each as UTF-8 separately costs more than decoding the rest of the
/// table. So consecutive short string values are collected into a run and validated with one call: their framing
/// bytes (a tag and a one-byte length, twice) are ASCII, so the run is valid UTF-8 exactly when every string in it
/// is, and each string is then cut out of the validated run by `str::get` in constant time. If the run is not
/// valid, its strings are validated one by one.
#[derive(Default)]
struct ValueTable<'a> {
    values: Vec<Option<Value<'a>>>,
    /// The pending run of short strings: its byte range in the layer, and the index of its first value.
    run: Option<(Range<usize>, usize)>,
}

impl<'a> ValueTable<'a> {
    /// Adds the value field that spans `field` in `layer`, with payload `raw`.
    #[inline]
    fn push(&mut self, layer: &'a [u8], field: Range<usize>, raw: &'a [u8]) {
        // A string field alone, with one-byte tags and lengths: 0x22, n + 2, 0x0a, n, then n bytes.
        let short_string = field.len() == raw.len() + 2
            && matches!(raw, [0x0a, len, string @ ..] if *len < 0x80 && usize::from(*len) == string.len());
        if !short_string {
            self.flush(layer);
            self.values.push(Value::decode(raw));
            return;
        }
        match &mut self.run {
            Some((run, _)) if run.end == field.start => run.end = field.end,
            _ => {
                self.flush(layer);
                self.run = Some((field, self.values.len()));
            }
        }
        // Filled in by `flush`.
        self.values.push(None);
    }

    /// Decodes the pending run of strings.
    fn flush(&mut self, layer: &'a [u8]) {
        let Some((run, first)) = self.run.take() else { return };
        let run = layer.get(run).unwrap_or_default();
        let text = core::str::from_utf8(run).ok();
        let mut pos = 0;
        for slot in self.values.get_mut(first..).unwrap_or_default() {
            let Some(&len) = run.get(pos + 3) else { break };
            let string = pos + 4..pos + 4 + usize::from(len);
            let s = match text {
                Some(text) => text.get(string.clone()),
                None => run.get(string.clone()).and_then(|s| core::str::from_utf8(s).ok()),
            };
            *slot = s.map(Value::String);
            pos = string.end;
        }
    }

    fn finish(mut self, layer: &'a [u8]) -> Vec<Option<Value<'a>>> {
        self.flush(layer);
        self.values
    }
}

/// An iterator over a layer's features, returned by [`Layer::features`].
#[derive(Debug, Clone)]
pub struct Features<'l, 'a> {
    layer: &'l Layer<'a>,
    reader: Reader<'a>,
    remaining: usize,
}

impl<'l, 'a> Features<'l, 'a> {
    /// Stops the iteration and returns `error`.
    #[cold]
    fn fail(&mut self, error: Error) -> Result<Feature<'l, 'a>> {
        self.remaining = 0;
        Err(error)
    }
}

impl<'l, 'a> Iterator for Features<'l, 'a> {
    type Item = Result<Feature<'l, 'a>>;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 {
            return None;
        }
        // The framing was validated by `Layer::parse`, so the errors below cannot happen; they only keep this total.
        loop {
            let tag = match self.reader.varint() {
                Ok(tag) => tag,
                Err(e) => return Some(self.fail(e)),
            };
            if tag == 0x12 {
                let bytes = match self.reader.bytes() {
                    Ok(bytes) => bytes,
                    Err(e) => return Some(self.fail(e)),
                };
                self.remaining -= 1;
                return Some(Feature::parse(self.layer, bytes));
            }
            if let Err(e) = self.reader.skip_field(tag) {
                return Some(self.fail(e));
            }
        }
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}

impl ExactSizeIterator for Features<'_, '_> {}

impl FusedIterator for Features<'_, '_> {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::GeomType;
    use crate::testutil::{Msg, feature, layer, string_value};

    #[test]
    fn defaults() {
        let bytes = Msg::new().bytes(1, b"water").0;
        let layer = Layer::parse(&bytes).unwrap();
        assert_eq!(layer.name(), "water");
        assert_eq!(layer.version(), 1);
        assert_eq!(layer.extent(), DEFAULT_EXTENT);
        assert_eq!(layer.feature_count(), 0);
        assert_eq!(layer.features().len(), 0);
        assert!(layer.features().next().is_none());
        assert!(layer.keys().is_empty());
        assert_eq!(layer.value_count(), 0);
        assert_eq!(layer.value(0), None);
        assert_eq!(layer.key(0), None);
        assert_eq!(layer.key_index("class"), None);
    }

    #[test]
    fn header_fields() {
        let bytes = layer("roads").varint(5, 512).0;
        let layer = Layer::parse(&bytes).unwrap();
        assert_eq!((layer.version(), layer.extent()), (2, 512));
        // Fields in any order, repeated singular fields: the last wins, except the name.
        let bytes = Msg::new().varint(5, 1).varint(15, 3).bytes(1, b"a").varint(5, 8192).bytes(1, b"b").0;
        let layer = Layer::parse(&bytes).unwrap();
        assert_eq!((layer.name(), layer.version(), layer.extent()), ("a", 3, 8192));
    }

    #[test]
    fn tables() {
        let bytes = layer("t")
            .bytes(3, b"class")
            .bytes(3, b"name")
            .msg(4, string_value("primary"))
            .msg(4, Msg::new().varint(5, 7))
            .msg(4, Msg::new().bytes(1, &[0xff])) // Invalid UTF-8.
            .msg(4, Msg::new()) // No field.
            .0;
        let layer = Layer::parse(&bytes).unwrap();
        assert_eq!(layer.keys(), &["class", "name"]);
        assert_eq!(layer.key(1), Some("name"));
        assert_eq!(layer.key(2), None);
        assert_eq!(layer.key_index("name"), Some(1));
        assert_eq!(layer.key_index("nam"), None);
        assert_eq!(layer.value_count(), 4);
        assert_eq!(layer.value(0), Some(Value::String("primary")));
        assert_eq!(layer.value(1), Some(Value::UInt(7)));
        assert_eq!(layer.value(2), None);
        assert_eq!(layer.value(3), None);
        assert_eq!(layer.value(4), None);
        assert_eq!(layer.value(u32::MAX), None);
    }

    fn values_of(bytes: &[u8]) -> Vec<Option<Value<'_>>> {
        let layer = Layer::parse(bytes).unwrap();
        (0..layer.value_count() as u32).map(|i| layer.value(i)).collect()
    }

    #[test]
    fn string_runs() {
        use Value::String as S;
        let long = "x".repeat(200);
        let bytes = layer("t")
            .msg(4, string_value("Café"))
            .msg(4, string_value("東京"))
            .msg(4, Msg::new().bytes(1, &[b'a', 0xff, b'b'])) // Invalid, in the middle of a run.
            .msg(4, string_value("🗺"))
            .msg(4, Msg::new().varint(5, 300)) // A number ends the run.
            .msg(4, string_value(""))
            .bytes(3, b"key") // So does any other field.
            .msg(4, string_value("after key"))
            .msg(4, string_value(&long)) // Too long for a run.
            .msg(4, string_value("tail"))
            .0;
        assert_eq!(
            values_of(&bytes),
            vec![
                Some(S("Café")),
                Some(S("東京")),
                None,
                Some(S("🗺")),
                Some(Value::UInt(300)),
                Some(S("")),
                Some(S("after key")),
                Some(S(&long)),
                Some(S("tail")),
            ]
        );
    }

    #[test]
    fn string_runs_split_characters() {
        // "東" is E6 9D B1. Split across two values, the run is invalid, and so is each half.
        let bytes = layer("t")
            .msg(4, Msg::new().bytes(1, &[0xe6, 0x9d]))
            .msg(4, Msg::new().bytes(1, &[0xb1]))
            .msg(4, string_value("ok"))
            .0;
        assert_eq!(values_of(&bytes), vec![None, None, Some(Value::String("ok"))]);
    }

    #[test]
    fn string_values_off_the_fast_path() {
        // A two-byte length prefix and a two-byte tag, which are not ASCII, and a string with an extra field.
        let bytes = layer("t")
            .msg(4, string_value("a"))
            .raw(&[0x22, 0x83, 0x00, 0x0a, 0x01, b'b'])
            .msg(4, string_value("c"))
            .raw(&[0xa2, 0x00, 0x03, 0x0a, 0x01, b'd'])
            .msg(4, string_value("e").varint(8, 1))
            .msg(4, Msg::new().raw(&[0x0a, 0x81, 0x00, b'f'])) // Two-byte string length.
            .0;
        let s = Value::String;
        assert_eq!(
            values_of(&bytes),
            vec![Some(s("a")), Some(s("b")), Some(s("c")), Some(s("d")), Some(s("e")), Some(s("f"))]
        );
    }

    #[test]
    fn duplicate_keys_resolve_to_the_first() {
        let bytes = layer("t").bytes(3, b"k").bytes(3, b"k").0;
        assert_eq!(Layer::parse(&bytes).unwrap().key_index("k"), Some(0));
    }

    #[test]
    fn errors() {
        assert_eq!(Layer::parse(&[]).unwrap_err(), Error::MissingLayerName);
        assert_eq!(Layer::parse(&Msg::new().varint(5, 4096).0).unwrap_err(), Error::MissingLayerName);
        assert_eq!(Layer::parse(&Msg::new().bytes(1, &[0xc3]).0).unwrap_err(), Error::InvalidUtf8);
        assert_eq!(Layer::parse(&layer("t").bytes(3, &[0xff]).0).unwrap_err(), Error::InvalidUtf8);
        assert_eq!(Layer::parse(&layer("t").varint(5, 0).0).unwrap_err(), Error::InvalidExtent);
        // 2^32 truncates to 0.
        assert_eq!(Layer::parse(&layer("t").varint(5, 1 << 32).0).unwrap_err(), Error::InvalidExtent);
        assert_eq!(Layer::parse(&layer("t").raw(&[0x12, 5, 0]).0).unwrap_err(), Error::UnexpectedEof);
        assert_eq!(Layer::parse(&layer("t").raw(&[0x00]).0).unwrap_err(), Error::InvalidTag);
        assert_eq!(Layer::parse(&layer("t").raw(&[0x28]).0).unwrap_err(), Error::UnexpectedEof);
        assert_eq!(Layer::parse(&layer("t").raw(&[0x0e]).0).unwrap_err(), Error::InvalidTag);
    }

    #[test]
    fn unknown_fields_are_skipped() {
        let bytes = layer("t")
            .varint(16, 99) // extension
            .raw(&[0x81, 0x01, 1, 2, 3, 4, 5, 6, 7, 8]) // field 16, fixed64
            .raw(&[0x8b, 0x01, 0x08, 0x01, 0x8c, 0x01]) // field 17, a group
            .raw(&[0x35, 1, 2, 3, 4]) // field 6, fixed32
            .msg(2, feature(1, &[], &[9, 2, 2]))
            .0;
        let layer = Layer::parse(&bytes).unwrap();
        assert_eq!(layer.feature_count(), 1);
        assert!(layer.features().next().unwrap().is_ok());
    }

    #[test]
    fn features_interleaved_with_tables() {
        let bytes = layer("t")
            .msg(2, feature(1, &[], &[9, 2, 2]).varint(1, 10))
            .bytes(3, b"k")
            .msg(4, string_value("v"))
            .msg(2, feature(2, &[0, 0], &[9, 2, 2, 10, 4, 4]).varint(1, 11))
            .varint(5, 4096)
            .0;
        let layer = Layer::parse(&bytes).unwrap();
        assert_eq!(layer.feature_count(), 2);
        let mut features = layer.features();
        assert_eq!(features.len(), 2);
        let first = features.next().unwrap().unwrap();
        assert_eq!((first.id(), first.geom_type()), (Some(10), GeomType::Point));
        assert_eq!(features.len(), 1);
        let second = features.next().unwrap().unwrap();
        assert_eq!((second.id(), second.geom_type()), (Some(11), GeomType::LineString));
        assert_eq!(second.property("k"), Some(Value::String("v")));
        assert!(features.next().is_none());
        assert!(features.next().is_none());
    }

    #[test]
    fn a_malformed_feature_fails_alone() {
        let bytes = layer("t")
            .msg(2, feature(1, &[], &[9, 2, 2]))
            .msg(2, Msg::new().raw(&[0x0f])) // Invalid wire type.
            .msg(2, Msg::new().raw(&[0x22, 9])) // Truncated geometry.
            .msg(2, feature(1, &[], &[9, 4, 4]))
            .0;
        let layer = Layer::parse(&bytes).unwrap();
        let results: Vec<_> = layer.features().map(|f| f.map(|f| f.geom_type())).collect();
        assert_eq!(
            results,
            vec![Ok(GeomType::Point), Err(Error::InvalidTag), Err(Error::UnexpectedEof), Ok(GeomType::Point)]
        );
    }

    #[test]
    fn features_outlive_nothing_but_the_layer() {
        // Values borrow the tile bytes, not the layer.
        let bytes = layer("t").bytes(3, b"k").msg(4, string_value("v")).msg(2, feature(1, &[0, 0], &[])).0;
        let value = {
            let layer = Layer::parse(&bytes).unwrap();
            layer.features().next().unwrap().unwrap().property_by_index(0)
        };
        assert_eq!(value, Some(Value::String("v")));
    }
}

//! The top-level tile message.

use core::iter::FusedIterator;
use core::slice;

use crate::reader::Reader;
use crate::{Error, Layer, Result};

/// A vector tile: the list of its layers, each still undecoded.
///
/// [`parse`](Self::parse) only walks the top-level message and reads each layer's name, so a layer the style never
/// asks for costs almost nothing. [`layer`](Self::layer) and [`layers`](Self::layers) decode a layer's tables on
/// demand.
#[derive(Debug, Clone, Default)]
pub struct Tile<'a> {
    layers: Vec<RawLayer<'a>>,
}

/// A layer found by [`Tile::parse`]: its name and its undecoded message.
#[derive(Debug, Clone, Copy)]
struct RawLayer<'a> {
    name: &'a str,
    bytes: &'a [u8],
}

impl<'a> Tile<'a> {
    /// Scans a tile's protobuf bytes (already gunzipped), recording each layer's name and bytes. No feature is
    /// decoded. Unknown fields, such as extensions, are skipped.
    ///
    /// # Errors
    ///
    /// Fails if the top-level framing is malformed (truncated fields, invalid tags or varints), or a layer's framing
    /// is malformed before its name, or a layer has no UTF-8 name.
    pub fn parse(bytes: &'a [u8]) -> Result<Self> {
        let mut layers = Vec::new();
        let mut r = Reader::new(bytes);
        while !r.is_empty() {
            match r.varint()? {
                0x1a => {
                    let bytes = r.bytes()?;
                    layers.push(RawLayer { name: layer_name(bytes)?, bytes });
                }
                tag => r.skip_field(tag)?,
            }
        }
        Ok(Self { layers })
    }

    /// The number of layers.
    #[inline]
    pub fn len(&self) -> usize {
        self.layers.len()
    }

    /// Whether the tile has no layers.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.layers.is_empty()
    }

    /// The layer names, in tile order.
    #[inline]
    pub fn layer_names(&self) -> impl ExactSizeIterator<Item = &'a str> + DoubleEndedIterator + '_ {
        self.layers.iter().map(|layer| layer.name)
    }

    /// Parses and iterates every layer, in tile order.
    #[inline]
    pub fn layers(&self) -> Layers<'_, 'a> {
        Layers { layers: self.layers.iter() }
    }

    /// Parses the layer named `name`, if the tile has one. If several layers share the name (which MVT forbids),
    /// the first is returned.
    ///
    /// Every call parses the layer again, so keep the [`Layer`] while you need it.
    ///
    /// # Errors
    ///
    /// Fails if the layer exists but is malformed; see [`Layer::parse`].
    #[inline]
    pub fn layer(&self, name: &str) -> Result<Option<Layer<'a>>> {
        self.layers.iter().find(|layer| layer.name == name).map(|layer| Layer::parse(layer.bytes)).transpose()
    }
}

/// Finds a layer's name: its first `name` field.
fn layer_name(bytes: &[u8]) -> Result<&str> {
    let mut r = Reader::new(bytes);
    while !r.is_empty() {
        match r.varint()? {
            0x0a => return core::str::from_utf8(r.bytes()?).map_err(|_| Error::InvalidUtf8),
            tag => r.skip_field(tag)?,
        }
    }
    Err(Error::MissingLayerName)
}

/// An iterator that parses each layer of a [`Tile`], returned by [`Tile::layers`].
#[derive(Debug, Clone)]
pub struct Layers<'t, 'a> {
    layers: slice::Iter<'t, RawLayer<'a>>,
}

impl<'a> Iterator for Layers<'_, 'a> {
    type Item = Result<Layer<'a>>;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        self.layers.next().map(|layer| Layer::parse(layer.bytes))
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.layers.size_hint()
    }
}

impl DoubleEndedIterator for Layers<'_, '_> {
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        self.layers.next_back().map(|layer| Layer::parse(layer.bytes))
    }
}

impl ExactSizeIterator for Layers<'_, '_> {}

impl FusedIterator for Layers<'_, '_> {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{Msg, feature, layer};

    #[test]
    fn empty_tile() {
        let tile = Tile::parse(&[]).unwrap();
        assert!(tile.is_empty());
        assert_eq!(tile.len(), 0);
        assert_eq!(tile.layers().len(), 0);
        assert!(matches!(tile.layer("water"), Ok(None)));
    }

    #[test]
    fn layers_by_name_and_order() {
        let bytes = Msg::new()
            .msg(3, layer("water").varint(5, 8192))
            .msg(3, layer("roads").msg(2, feature(2, &[], &[9, 0, 0, 10, 2, 2])))
            .msg(3, Msg::new().bytes(1, b"empty"))
            .0;
        let tile = Tile::parse(&bytes).unwrap();
        assert_eq!(tile.len(), 3);
        assert_eq!(tile.layer_names().collect::<Vec<_>>(), ["water", "roads", "empty"]);
        assert_eq!(tile.layer_names().next_back(), Some("empty"));
        let names: Vec<_> = tile.layers().map(|l| l.unwrap().name()).collect();
        assert_eq!(names, ["water", "roads", "empty"]);
        assert_eq!(tile.layers().next_back().map(|l| l.unwrap().name()), Some("empty"));
        let roads = tile.layer("roads").unwrap().unwrap();
        assert_eq!(roads.feature_count(), 1);
        assert_eq!(tile.layer("water").unwrap().unwrap().extent(), 8192);
        let empty = tile.layer("empty").unwrap().unwrap();
        assert_eq!((empty.version(), empty.feature_count()), (1, 0));
        assert!(matches!(tile.layer("poi"), Ok(None)));
    }

    #[test]
    fn name_is_read_wherever_it_is() {
        let late_name = Msg::new().msg(2, feature(1, &[], &[9, 2, 2])).varint(5, 4096).bytes(1, b"late");
        let bytes = Msg::new().msg(3, late_name).0;
        let tile = Tile::parse(&bytes).unwrap();
        assert_eq!(tile.layer_names().next(), Some("late"));
        assert_eq!(tile.layer("late").unwrap().unwrap().feature_count(), 1);
    }

    #[test]
    fn duplicate_layer_names_resolve_to_the_first() {
        let bytes = Msg::new().msg(3, layer("a").varint(5, 1)).msg(3, layer("a").varint(5, 2)).0;
        let tile = Tile::parse(&bytes).unwrap();
        assert_eq!(tile.len(), 2);
        assert_eq!(tile.layer("a").unwrap().unwrap().extent(), 1);
    }

    #[test]
    fn unknown_fields_are_skipped() {
        let bytes = Msg::new()
            .varint(1, 5)
            .msg(3, layer("a"))
            .bytes(16, b"extension")
            .raw(&[0x0b, 0x10, 0x01, 0x0c]) // field 1, a group
            .raw(&[0x3d, 0, 0, 0, 0]) // field 7, fixed32
            .raw(&[0x41, 0, 0, 0, 0, 0, 0, 0, 0]) // field 8, fixed64
            .msg(3, layer("b"))
            .0;
        let tile = Tile::parse(&bytes).unwrap();
        assert_eq!(tile.layer_names().collect::<Vec<_>>(), ["a", "b"]);
    }

    #[test]
    fn malformed_framing() {
        let parse = |bytes: &[u8]| Tile::parse(bytes).map(|t| t.len());
        assert_eq!(parse(&[0x1a]), Err(Error::UnexpectedEof), "missing length");
        assert_eq!(parse(&[0x1a, 0x05, 0x0a]), Err(Error::UnexpectedEof), "length past the end");
        assert_eq!(parse(&[0x1a, 0xff, 0xff, 0xff, 0xff, 0x0f]), Err(Error::UnexpectedEof), "absurd length");
        assert_eq!(parse(&[0x00]), Err(Error::InvalidTag), "field 0");
        assert_eq!(parse(&[0x1f]), Err(Error::InvalidTag), "wire type 7");
        assert_eq!(parse(&[0x1c]), Err(Error::InvalidTag), "stray end group");
        assert_eq!(parse(&[0x1a, 0x00]), Err(Error::MissingLayerName), "empty layer");
        assert_eq!(parse(&[0x1a, 0x02, 0x0a, 0x05]), Err(Error::UnexpectedEof), "truncated name");
        assert_eq!(parse(&[0x1a, 0x03, 0x0a, 0x01, 0xff]), Err(Error::InvalidUtf8), "invalid name");
        assert_eq!(parse(&[0x1a, 0x02, 0x00, 0x00]), Err(Error::InvalidTag), "bad tag before the name");
        let eleven = [0x08, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x01];
        assert_eq!(parse(&eleven), Err(Error::VarintOverflow), "overlong varint");
    }

    #[test]
    fn malformed_layer_fails_on_access() {
        // Framed well enough to find the name, but broken after it.
        let broken = layer("broken").raw(&[0x12, 0x09]);
        let bytes = Msg::new().msg(3, broken).msg(3, layer("fine")).0;
        let tile = Tile::parse(&bytes).unwrap();
        assert_eq!(tile.layer("broken").unwrap_err(), Error::UnexpectedEof);
        let results: Vec<_> = tile.layers().map(|l| l.map(|l| l.name())).collect();
        assert_eq!(results, [Err(Error::UnexpectedEof), Ok("fine")]);
    }

    #[test]
    fn types_are_send_and_sync() {
        fn check<T: Send + Sync>() {}
        check::<Tile<'_>>();
        check::<Layer<'_>>();
        check::<crate::Feature<'_, '_>>();
        check::<crate::Geometry>();
        check::<crate::Value<'_>>();
        check::<Error>();
    }
}

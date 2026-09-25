//! Protobuf wire-format primitives: a bounds-checked, allocation-free cursor over a byte slice.
//!
//! Every read checks its bounds and reports [`Error`] instead of panicking. Unknown fields are skipped following the
//! protobuf wire rules, including the deprecated group wire types.

use crate::{Error, Result};

/// The largest valid protobuf field number, 2^29 − 1.
const MAX_FIELD_NUMBER: u64 = (1 << 29) - 1;

/// How deeply nested unknown groups may be before [`Reader::skip_field`] gives up.
const MAX_GROUP_DEPTH: usize = 32;

/// A cursor over the unread part of a protobuf message.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Reader<'a> {
    buf: &'a [u8],
}

impl<'a> Reader<'a> {
    /// Starts reading `buf` from its first byte.
    #[inline]
    pub(crate) const fn new(buf: &'a [u8]) -> Self {
        Self { buf }
    }

    /// Whether every byte has been read.
    #[inline]
    pub(crate) const fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    /// The number of unread bytes.
    #[inline]
    pub(crate) const fn len(&self) -> usize {
        self.buf.len()
    }

    /// Reads a base-128 varint of up to 10 bytes.
    #[inline(always)]
    pub(crate) fn varint(&mut self) -> Result<u64> {
        // Nearly every varint in a tile is one or two bytes: tags, indices, lengths and geometry deltas.
        if let [b0, rest @ ..] = self.buf {
            if *b0 < 0x80 {
                self.buf = rest;
                return Ok(u64::from(*b0));
            }
            if let [b1, rest @ ..] = rest
                && *b1 < 0x80
            {
                self.buf = rest;
                return Ok(u64::from(*b0 & 0x7f) | (u64::from(*b1) << 7));
            }
        }
        // The slow path takes the slice by value, so that the reader itself can stay in registers.
        let (value, len) = varint_slow(self.buf)?;
        self.buf = self.buf.get(len..).unwrap_or_default();
        Ok(value)
    }

    /// Reads a varint that is likely to be long, such as a feature id, without a function call.
    #[inline(always)]
    pub(crate) fn varint_wide(&mut self) -> Result<u64> {
        match varint_window(self.buf) {
            Some((value, len)) => {
                self.buf = self.buf.get(len..).unwrap_or_default();
                Ok(value)
            }
            None => self.varint(),
        }
    }

    /// Reads a length-delimited field's payload.
    #[inline]
    pub(crate) fn bytes(&mut self) -> Result<&'a [u8]> {
        let len = self.varint()?;
        let (head, rest) =
            usize::try_from(len).ok().and_then(|len| self.buf.split_at_checked(len)).ok_or(Error::UnexpectedEof)?;
        self.buf = rest;
        Ok(head)
    }

    /// Reads a little-endian fixed-width field of `N` bytes.
    #[inline]
    pub(crate) fn fixed<const N: usize>(&mut self) -> Result<[u8; N]> {
        let (head, rest) = self.buf.split_first_chunk::<N>().ok_or(Error::UnexpectedEof)?;
        self.buf = rest;
        Ok(*head)
    }

    /// Skips `n` bytes.
    #[inline]
    fn advance(&mut self, n: usize) -> Result<()> {
        self.buf = self.buf.get(n..).ok_or(Error::UnexpectedEof)?;
        Ok(())
    }

    /// Skips the value of a field whose tag has just been read.
    pub(crate) fn skip_field(&mut self, tag: u64) -> Result<()> {
        let field = field_number(tag)?;
        match tag & 7 {
            0 => self.varint().map(drop),
            1 => self.advance(8),
            2 => self.bytes().map(drop),
            3 => self.skip_group(field),
            5 => self.advance(4),
            // 4 is an end-group tag with no open group; 6 and 7 are not defined.
            _ => Err(Error::InvalidTag),
        }
    }

    /// Skips the rest of a group whose start tag had field number `field`, including nested groups.
    #[cold]
    fn skip_group(&mut self, field: u32) -> Result<()> {
        let mut open = [0u32; MAX_GROUP_DEPTH];
        open[0] = field;
        let mut depth = 1;
        loop {
            let tag = self.varint()?;
            match tag & 7 {
                3 => {
                    let nested = field_number(tag)?;
                    *open.get_mut(depth).ok_or(Error::NestingTooDeep)? = nested;
                    depth += 1;
                }
                4 => {
                    depth -= 1;
                    if open.get(depth).copied() != Some(field_number(tag)?) {
                        return Err(Error::InvalidTag);
                    }
                    if depth == 0 {
                        return Ok(());
                    }
                }
                _ => self.skip_field(tag)?,
            }
        }
    }
}

/// Decodes a varint of up to 8 bytes (56 bits) from the first 8 bytes of `buf` without a loop: finds the first byte
/// with a clear high bit, then packs the 7-bit groups together. Returns the value and its length, or `None` if
/// fewer than 8 bytes remain or the varint is longer.
#[inline(always)]
fn varint_window(buf: &[u8]) -> Option<(u64, usize)> {
    let word = u64::from_le_bytes(*buf.first_chunk::<8>()?);
    let ends = !word & 0x8080_8080_8080_8080;
    if ends == 0 {
        return None;
    }
    // The varint's length in bits: 8, 16, … 64.
    let bits = ends.trailing_zeros() + 1;
    let mut v = if bits == 64 { word } else { word & ((1 << bits) - 1) } & 0x7f7f_7f7f_7f7f_7f7f;
    v = ((v & 0x7f00_7f00_7f00_7f00) >> 1) | (v & 0x007f_007f_007f_007f);
    v = ((v & 0x3fff_0000_3fff_0000) >> 2) | (v & 0x0000_3fff_0000_3fff);
    v = ((v & 0x0fff_ffff_0000_0000) >> 4) | (v & 0x0000_0000_0fff_ffff);
    Some((v, bits as usize / 8))
}

/// Decodes the varint at the start of `buf`, returning it and its length: the general case of [`Reader::varint`].
#[inline(never)]
fn varint_slow(buf: &[u8]) -> Result<(u64, usize)> {
    if let Some(varint) = varint_window(buf) {
        return Ok(varint);
    }
    let mut value = 0u64;
    for (i, &byte) in buf.iter().take(10).enumerate() {
        value |= u64::from(byte & 0x7f) << (7 * i);
        if byte < 0x80 {
            // The tenth byte may only carry bit 63.
            if i == 9 && byte > 1 {
                return Err(Error::VarintOverflow);
            }
            return Ok((value, i + 1));
        }
    }
    Err(if buf.len() >= 10 { Error::VarintOverflow } else { Error::UnexpectedEof })
}

/// Extracts and validates the field number of a tag.
#[inline]
fn field_number(tag: u64) -> Result<u32> {
    let field = tag >> 3;
    if field == 0 || field > MAX_FIELD_NUMBER {
        return Err(Error::InvalidTag);
    }
    // In range: at most 2^29 - 1.
    Ok(field as u32)
}

/// Decodes a zigzag-encoded 32-bit integer.
#[inline(always)]
pub(crate) const fn zigzag32(n: u32) -> i32 {
    ((n >> 1) as i32) ^ -((n & 1) as i32)
}

/// Decodes a zigzag-encoded 64-bit integer.
#[inline(always)]
pub(crate) const fn zigzag64(n: u64) -> i64 {
    ((n >> 1) as i64) ^ -((n & 1) as i64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read_varint(bytes: &[u8]) -> (Result<u64>, usize) {
        let mut r = Reader::new(bytes);
        let v = r.varint();
        (v, r.len())
    }

    #[test]
    fn varints() {
        assert_eq!(read_varint(&[0x00]), (Ok(0), 0));
        assert_eq!(read_varint(&[0x7f, 0xaa]), (Ok(127), 1));
        assert_eq!(read_varint(&[0x80, 0x01]), (Ok(128), 0));
        assert_eq!(read_varint(&[0xac, 0x02, 0x05]), (Ok(300), 1));
        // Redundant (non-minimal) encodings are accepted, as protobuf does.
        assert_eq!(read_varint(&[0x80, 0x80, 0x00]), (Ok(0), 0));
        assert_eq!(read_varint(&[0xff, 0xff, 0xff, 0xff, 0x0f]), (Ok(u64::from(u32::MAX)), 0));
        let max = [0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x01];
        assert_eq!(read_varint(&max), (Ok(u64::MAX), 0));
    }

    #[test]
    fn varint_round_trips_on_every_path() {
        let mut values = vec![0, 1, u64::MAX, u64::MAX - 1];
        for bits in 1..64 {
            values.extend([(1u64 << bits) - 1, 1 << bits, (1 << bits) + 1]);
        }
        for &value in &values {
            let mut encoded = Vec::new();
            crate::testutil::put_varint(&mut encoded, value);
            // Trailing bytes decide between the windowed and the byte-by-byte decoder.
            for padding in 0..12 {
                let mut bytes = encoded.clone();
                bytes.extend(std::iter::repeat_n(0xff, padding));
                let mut r = Reader::new(&bytes);
                assert_eq!(r.varint(), Ok(value), "{value} + {padding}");
                assert_eq!(r.len(), padding);
                let mut r = Reader::new(&bytes);
                assert_eq!(r.varint_wide(), Ok(value), "{value} + {padding}");
                assert_eq!(r.len(), padding);
            }
        }
    }

    #[test]
    fn varint_errors_on_every_path() {
        // An unterminated varint followed by nothing, whatever its length.
        for len in 1..=9 {
            let bytes = vec![0x80; len];
            assert_eq!(Reader::new(&bytes).varint(), Err(Error::UnexpectedEof), "{len}");
            assert_eq!(Reader::new(&bytes).varint_wide(), Err(Error::UnexpectedEof), "{len}");
        }
        for len in 10..=16 {
            let bytes = vec![0x80; len];
            assert_eq!(Reader::new(&bytes).varint(), Err(Error::VarintOverflow), "{len}");
            assert_eq!(Reader::new(&bytes).varint_wide(), Err(Error::VarintOverflow), "{len}");
        }
    }

    #[test]
    fn varint_errors() {
        assert_eq!(read_varint(&[]).0, Err(Error::UnexpectedEof));
        assert_eq!(read_varint(&[0x80]).0, Err(Error::UnexpectedEof));
        assert_eq!(read_varint(&[0xff; 9]).0, Err(Error::UnexpectedEof));
        // Eleven bytes, or a tenth byte carrying more than bit 63.
        assert_eq!(read_varint(&[0xff; 11]).0, Err(Error::VarintOverflow));
        assert_eq!(read_varint(&[0xff; 10]).0, Err(Error::VarintOverflow));
        let overflow = [0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x02];
        assert_eq!(read_varint(&overflow).0, Err(Error::VarintOverflow));
    }

    #[test]
    fn length_delimited() {
        let mut r = Reader::new(&[3, b'a', b'b', b'c', 9]);
        assert_eq!(r.bytes(), Ok(&b"abc"[..]));
        assert_eq!(r.len(), 1);
        // Length past the end, and absurd lengths.
        assert_eq!(Reader::new(&[4, 1, 2, 3]).bytes(), Err(Error::UnexpectedEof));
        let huge = [0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x7f];
        assert_eq!(Reader::new(&huge).bytes(), Err(Error::UnexpectedEof));
    }

    #[test]
    fn fixed_width() {
        let mut r = Reader::new(&[1, 2, 3, 4, 5]);
        assert_eq!(r.fixed::<4>(), Ok([1, 2, 3, 4]));
        assert_eq!(r.fixed::<4>(), Err(Error::UnexpectedEof));
    }

    #[test]
    fn skips_every_wire_type() {
        let msg = [
            0x08, 0x96, 0x01, // field 1 varint
            0x11, 1, 2, 3, 4, 5, 6, 7, 8, // field 2 fixed64
            0x1a, 2, 0xaa, 0xbb, // field 3 bytes
            0x25, 1, 2, 3, 4,    // field 4 fixed32
            0x2b, // field 5 start group
            0x08, 0x01, // .. field 1 varint
            0x33, 0x34, // .. field 6 empty nested group
            0x2c, // field 5 end group
        ];
        let mut r = Reader::new(&msg);
        while !r.is_empty() {
            let tag = r.varint().unwrap();
            r.skip_field(tag).unwrap();
        }
    }

    #[test]
    fn rejects_bad_tags() {
        let skip = |bytes: &[u8]| {
            let mut r = Reader::new(bytes);
            let tag = r.varint()?;
            r.skip_field(tag)
        };
        assert_eq!(skip(&[0x00, 0x00]), Err(Error::InvalidTag), "field number 0");
        assert_eq!(skip(&[0x0e]), Err(Error::InvalidTag), "wire type 6");
        assert_eq!(skip(&[0x0f]), Err(Error::InvalidTag), "wire type 7");
        assert_eq!(skip(&[0x0c]), Err(Error::InvalidTag), "end group without start");
        assert_eq!(skip(&[0x0b, 0x14]), Err(Error::InvalidTag), "end group for another field");
        assert_eq!(skip(&[0x0b, 0x08]), Err(Error::UnexpectedEof), "unterminated group");
        assert_eq!(skip(&[0x80, 0x80, 0x80, 0x80, 0x20]), Err(Error::InvalidTag), "field number 2^29");
        assert_eq!(skip(&[0x09, 1, 2, 3]), Err(Error::UnexpectedEof), "short fixed64");
        assert_eq!(skip(&[0x0d, 1, 2, 3]), Err(Error::UnexpectedEof), "short fixed32");
        let mut deep = vec![0x0b; 40];
        deep.extend([0x0c; 40]);
        assert_eq!(skip(&deep), Err(Error::NestingTooDeep));
        let mut ok = vec![0x0b; 32];
        ok.extend([0x0c; 32]);
        assert_eq!(skip(&ok), Ok(()));
    }

    #[test]
    fn zigzag_extremes() {
        assert_eq!(zigzag32(0), 0);
        assert_eq!(zigzag32(1), -1);
        assert_eq!(zigzag32(2), 1);
        assert_eq!(zigzag32(u32::MAX - 1), i32::MAX);
        assert_eq!(zigzag32(u32::MAX), i32::MIN);
        assert_eq!(zigzag64(u64::MAX - 1), i64::MAX);
        assert_eq!(zigzag64(u64::MAX), i64::MIN);
    }
}

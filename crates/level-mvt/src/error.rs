//! Decoding errors.

/// Why a tile, layer, feature or geometry could not be decoded.
///
/// Every variant describes malformed input; the decoder never panics on bad bytes. The type is `Copy` and two bytes
/// wide, so returning it from hot loops costs nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The data ended in the middle of a field: a truncated varint, a length prefix that points past the end of its
    /// message, or a missing geometry parameter.
    #[error("unexpected end of data")]
    UnexpectedEof,
    /// A varint is longer than 10 bytes or does not fit in 64 bits.
    #[error("varint overflows 64 bits")]
    VarintOverflow,
    /// A protobuf field tag is invalid: field number 0 or above 2^29 − 1, wire type 6 or 7, or an end-group tag
    /// that does not close the open group.
    #[error("invalid protobuf field tag")]
    InvalidTag,
    /// Unknown groups (deprecated protobuf wire types 3 and 4) are nested more than 32 deep.
    #[error("protobuf groups nested too deeply")]
    NestingTooDeep,
    /// A layer name or key is not valid UTF-8.
    #[error("string is not valid UTF-8")]
    InvalidUtf8,
    /// A layer has no `name` field.
    #[error("layer has no name")]
    MissingLayerName,
    /// A layer's `extent` is 0.
    #[error("layer extent is 0")]
    InvalidExtent,
    /// A feature's geometry command stream is malformed.
    #[error("invalid geometry: {0}")]
    Geometry(#[from] GeometryError),
}

/// Why a geometry command stream could not be decoded.
///
/// See [`Geometry`](crate::Geometry) for the rules the decoder applies, and which malformations it repairs instead of
/// rejecting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
#[non_exhaustive]
pub enum GeometryError {
    /// A command id other than MoveTo (1), LineTo (2) or ClosePath (7).
    #[error("unknown command id {0}")]
    UnknownCommand(u8),
    /// A LineTo with no line or ring to extend: at the start of the stream, or right after a ClosePath.
    #[error("LineTo without a preceding MoveTo")]
    LineToWithoutMoveTo,
    /// A ClosePath with no line or ring to close: at the start of the stream, or right after another ClosePath.
    #[error("ClosePath without a preceding MoveTo")]
    ClosePathWithoutMoveTo,
    /// A LineTo or ClosePath in a Point geometry, which may only contain MoveTo commands.
    #[error("LineTo or ClosePath in a Point geometry")]
    PathInPointGeometry,
    /// The geometry field is 4 GiB or larger.
    #[error("geometry is too large")]
    TooLarge,
}

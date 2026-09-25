//! A tiny protobuf and MVT writer for building test inputs by hand.

/// Appends `v` as a varint.
pub(crate) fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

/// A protobuf message under construction.
#[derive(Debug, Clone, Default)]
pub(crate) struct Msg(pub(crate) Vec<u8>);

impl Msg {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// A varint field.
    pub(crate) fn varint(mut self, field: u32, v: u64) -> Self {
        put_varint(&mut self.0, u64::from(field) << 3);
        put_varint(&mut self.0, v);
        self
    }

    /// A length-delimited field.
    pub(crate) fn bytes(mut self, field: u32, bytes: &[u8]) -> Self {
        put_varint(&mut self.0, (u64::from(field) << 3) | 2);
        put_varint(&mut self.0, bytes.len() as u64);
        self.0.extend_from_slice(bytes);
        self
    }

    /// An embedded message field.
    pub(crate) fn msg(self, field: u32, msg: Msg) -> Self {
        self.bytes(field, &msg.0)
    }

    /// A packed repeated varint field.
    pub(crate) fn packed(self, field: u32, values: &[u32]) -> Self {
        self.bytes(field, &pack(values))
    }

    /// Raw bytes, appended as they are.
    pub(crate) fn raw(mut self, bytes: &[u8]) -> Self {
        self.0.extend_from_slice(bytes);
        self
    }
}

/// Packs varints.
pub(crate) fn pack(values: &[u32]) -> Vec<u8> {
    let mut out = Vec::new();
    for &v in values {
        put_varint(&mut out, u64::from(v));
    }
    out
}

/// A layer message named `name`, version 2, with no other fields yet.
pub(crate) fn layer(name: &str) -> Msg {
    Msg::new().bytes(1, name.as_bytes()).varint(15, 2)
}

/// A feature message.
pub(crate) fn feature(geom_type: u64, tags: &[u32], geometry: &[u32]) -> Msg {
    Msg::new().packed(2, tags).varint(3, geom_type).packed(4, geometry)
}

/// A string `Value` message.
pub(crate) fn string_value(s: &str) -> Msg {
    Msg::new().bytes(1, s.as_bytes())
}

/// Zigzag-encodes a geometry parameter.
pub(crate) const fn zz(v: i32) -> u32 {
    ((v << 1) ^ (v >> 31)) as u32
}

/// A command integer.
pub(crate) const fn cmd(id: u32, count: u32) -> u32 {
    id | (count << 3)
}

/// A geometry command with absolute coordinates, for [`encode`].
pub(crate) enum C<'p> {
    /// MoveTo each point, as one command.
    M(&'p [[i32; 2]]),
    /// LineTo each point, as one command.
    L(&'p [[i32; 2]]),
    /// ClosePath.
    Z,
    /// A raw integer, written as it is.
    Raw(u32),
}

/// Encodes commands with absolute coordinates into a command stream, tracking the cursor.
pub(crate) fn encode(commands: &[C<'_>]) -> Vec<u32> {
    let mut out = Vec::new();
    let mut cursor = [0i32; 2];
    for command in commands {
        let (id, points) = match command {
            C::M(points) => (1, *points),
            C::L(points) => (2, *points),
            C::Z => {
                out.push(cmd(7, 1));
                continue;
            }
            C::Raw(v) => {
                out.push(*v);
                continue;
            }
        };
        out.push(cmd(id, points.len() as u32));
        for p in points {
            out.push(zz(p[0].wrapping_sub(cursor[0])));
            out.push(zz(p[1].wrapping_sub(cursor[1])));
            cursor = *p;
        }
    }
    out
}

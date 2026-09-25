//! Width-independent line extrusion for line layers.
//!
//! See the [crate documentation](crate) for the geometry model and the shader contract.

use std::ops::Range;

use bytemuck::{Pod, Zeroable};

use crate::clip;

/// Length of a unit vector in [`LineVertex::extrude`].
pub const EXTRUDE_SCALE: f32 = 63.0;

/// The largest miter limit that [`LineVertex::extrude`] can represent: 127 / 63, just over 2.
///
/// [`LineStyle::miter_limit`] is clamped to it.
pub const MAX_MITER_LIMIT: f32 = 127.0 / EXTRUDE_SCALE;

/// One vertex of line geometry: 12 bytes, laid out for direct upload.
///
/// | Bytes | Field | Vertex format |
/// |---|---|---|
/// | 0–3 | [`pos`](Self::pos) | `Sint16x2` |
/// | 4–5 | [`extrude`](Self::extrude) | `Sint8x2` |
/// | 6 | [`side`](Self::side) | `Sint8` |
/// | 7 | [`flags`](Self::flags) | `Uint8` |
/// | 8–11 | [`dist`](Self::dist) | `Float32` |
///
/// Bytes 4–7 can also be fetched as one `Sint8x4` attribute (extrude x, extrude y, side, flags): flags only use the
/// low bits, so they read the same signed or unsigned.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub struct LineVertex {
    /// The point on the line's centre this vertex is anchored to, in tile units.
    pub pos: [i16; 2],
    /// Direction from [`pos`](Self::pos) to the vertex's final position, scaled so that a unit vector has length
    /// [`EXTRUDE_SCALE`] (63). The shader multiplies it by `half_width / 63`.
    ///
    /// Vertices on a segment's edges hold its unit normal. Miter tips are longer, up to the miter limit × 63; square
    /// caps hold normal ± tangent (√2 × 63); centre vertices hold zero.
    pub extrude: [i8; 2],
    /// `+1` or `-1` on the outline of the line, `0` at centre vertices (the hub of a round join or cap, and the
    /// corner of a miter or bevel join). Interpolated across a triangle, `|side| × half_width` is the distance from
    /// the centreline, which the fragment shader uses for antialiasing.
    ///
    /// On segments `+1` marks the side of the normal `(-dy, dx)`, which is the right-hand side of the direction of
    /// travel on screen (y down). Fans use one sign for their whole rim, so the interpolated value never crosses
    /// zero along the outline.
    pub side: i8,
    /// What the vertex belongs to: a combination of [`FLAG_JOIN`](Self::FLAG_JOIN),
    /// [`FLAG_CAP`](Self::FLAG_CAP) and [`FLAG_ROUND`](Self::FLAG_ROUND), or 0 for a plain segment vertex.
    pub flags: u8,
    /// Distance along the line from its start to [`pos`](Self::pos), in tile units, for dash patterns. Cap and
    /// join vertices carry the distance of the point they surround.
    pub dist: f32,
}

const _: () = assert!(size_of::<LineVertex>() == 12);

impl LineVertex {
    /// The vertex belongs to a join between two segments.
    pub const FLAG_JOIN: u8 = 1;
    /// The vertex belongs to a line cap.
    pub const FLAG_CAP: u8 = 2;
    /// The vertex belongs to a round join or cap (a triangle fan).
    pub const FLAG_ROUND: u8 = 4;
    /// Size of one vertex in bytes: the vertex buffer stride.
    pub const SIZE: usize = size_of::<Self>();
}

/// How two segments of a line meet.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LineJoin {
    /// The outer edges are extended until they meet, unless that point is further than
    /// [`LineStyle::miter_limit`] half-widths from the joint; then the join is a [`Bevel`](Self::Bevel).
    #[default]
    Miter,
    /// The outer corners are connected by a straight edge.
    Bevel,
    /// The outer corners are connected by a circular arc, drawn as a triangle fan in steps of at most π/8.
    Round,
}

/// How an open line ends.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LineCap {
    /// The line stops exactly at its endpoints.
    #[default]
    Butt,
    /// The line extends half its width past its endpoints, with square corners.
    Square,
    /// The line ends in a half circle around each endpoint, drawn as a triangle fan in steps of π/8.
    Round,
}

/// Join, cap and miter limit of a line.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LineStyle {
    /// How segments meet.
    pub join: LineJoin,
    /// How open lines end. Closed rings have no caps.
    pub cap: LineCap,
    /// The longest miter allowed, in half-widths from the joint: a miter join that would reach further becomes a
    /// bevel. Default 2, which turns turns sharper than 120° into bevels.
    ///
    /// Values above [`MAX_MITER_LIMIT`] act as that maximum, values below 1 bevel every join, and NaN acts as 0.
    pub miter_limit: f32,
}

impl LineStyle {
    /// The default [`miter_limit`](Self::miter_limit).
    pub const DEFAULT_MITER_LIMIT: f32 = 2.0;

    /// A style with the given join and cap and the default miter limit.
    #[must_use]
    pub const fn new(join: LineJoin, cap: LineCap) -> Self {
        Self { join, cap, miter_limit: Self::DEFAULT_MITER_LIMIT }
    }

    /// This style with a different [`miter_limit`](Self::miter_limit).
    #[must_use]
    pub const fn with_miter_limit(mut self, miter_limit: f32) -> Self {
        self.miter_limit = miter_limit;
        self
    }

    /// The miter limit the tessellator applies: [`miter_limit`](Self::miter_limit) clamped to
    /// `0..=`[`MAX_MITER_LIMIT`], with NaN as 0.
    #[must_use]
    pub fn effective_miter_limit(&self) -> f32 {
        if self.miter_limit.is_nan() { 0.0 } else { self.miter_limit.clamp(0.0, MAX_MITER_LIMIT) }
    }
}

impl Default for LineStyle {
    /// Miter joins, butt caps and a miter limit of 2.
    fn default() -> Self {
        Self::new(LineJoin::Miter, LineCap::Butt)
    }
}

/// Vertex and index data for lines, ready to upload to the GPU.
///
/// Many lines (a whole tile, or one layer of it) share one pair of buffers. Indices are absolute positions in
/// [`vertices`](Self::vertices), because the renderer always draws with base vertex 0: GLES 3.0 cannot offset
/// indices.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LineBuffers {
    /// Vertices; see [`LineVertex`] for the layout.
    pub vertices: Vec<LineVertex>,
    /// Triangle list: three indices into [`vertices`](Self::vertices) per triangle. Upload as `Uint32`.
    pub indices: Vec<u32>,
}

impl LineBuffers {
    /// Creates empty buffers.
    #[must_use]
    pub const fn new() -> Self {
        Self { vertices: Vec::new(), indices: Vec::new() }
    }

    /// Removes all vertices and indices, keeping the allocations for reuse.
    pub fn clear(&mut self) {
        self.vertices.clear();
        self.indices.clear();
    }

    /// Whether the buffers contain no triangles.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.indices.is_empty()
    }

    /// The vertex data as bytes, for a GPU upload.
    #[must_use]
    pub fn vertex_bytes(&self) -> &[u8] {
        bytemuck::cast_slice(&self.vertices)
    }

    /// The index data as bytes, for a GPU upload.
    #[must_use]
    pub fn index_bytes(&self) -> &[u8] {
        bytemuck::cast_slice(&self.indices)
    }
}

/// Builds width-independent line geometry into [`LineBuffers`].
///
/// Keep one per worker thread and reuse it. Lines whose coordinates fit in `i16` are processed without any scratch
/// memory; the tessellator only keeps a buffer for clipping lines that go beyond that range.
///
/// See the [crate documentation](crate) for the geometry model and the shader contract.
#[derive(Clone, Debug, Default)]
pub struct LineTessellator {
    run: Vec<[i32; 2]>,
}

impl LineTessellator {
    /// Creates a tessellator.
    #[must_use]
    pub const fn new() -> Self {
        Self { run: Vec::new() }
    }

    /// Extrudes one line and appends it to `out`. Returns the range of vertices appended.
    ///
    /// `points` are in tile units. With `closed`, the line is a ring (a polygon outline): its last point connects
    /// back to its first, which gets a join instead of caps. A ring may or may not repeat its first point at the end.
    ///
    /// Consecutive duplicate points are skipped and runs of collinear points are merged into one segment. A line
    /// with fewer than two distinct points appends nothing, whatever its cap: a degenerate line is usually a
    /// generalisation artefact, and drawing it as a dot would add noise to the map.
    ///
    /// Coordinates beyond the `i16` range are clipped to it; each piece that remains gets its own caps (far outside
    /// any tile), and distances stay those along the original line.
    ///
    /// If `out` is too full to take the line with `u32` indices, nothing is appended.
    pub fn tessellate(
        &mut self,
        points: &[[i32; 2]],
        closed: bool,
        style: &LineStyle,
        out: &mut LineBuffers,
    ) -> Range<u32> {
        let start = out.vertices.len();
        if start > INDEX_LIMIT {
            return u32::MAX..u32::MAX;
        }
        let params = Params::new(style);
        if clip::all_fit(points) {
            stroke(points, closed, &params, 0.0, out);
        } else {
            clip::clip_polyline(points, closed, &mut self.run, |run, dist| stroke(run, false, &params, dist, out));
        }
        // `stroke` never grows the buffer past INDEX_LIMIT.
        start as u32..out.vertices.len() as u32
    }
}

/// Vertex count at which `u32` indices run out.
const INDEX_LIMIT: usize = u32::MAX as usize;

/// cos and sin of π/8, the angle between successive rim vertices of a round join or cap.
const STEP_COS: f32 = 0.923_879_5;
const STEP_SIN: f32 = 0.382_683_43;
/// A fan stops adding rim vertices once the remaining angle is at most π/8 + 0.01: the slack keeps float noise from
/// adding a sliver step next to the last vertex.
const FAN_STOP_COS: f32 = 0.920_006_6;
/// A half turn needs 7 intermediate rim vertices.
const MAX_FAN_STEPS: usize = 7;

/// Upper bound on the vertices one line of `n` points can produce: per point a segment (4) and a round join
/// (centre and up to 7 rim vertices), plus two round caps and the duplicate of a closing join.
fn max_vertices(n: usize) -> usize {
    n.saturating_mul(12).saturating_add(24)
}

/// A [`LineStyle`] resolved for the inner loop.
struct Params {
    join: LineJoin,
    cap: LineCap,
    /// Smallest `1 + cos(turn)` that still gets a miter. The miter reaches `sqrt(2 / (1 + cos(turn)))` half-widths
    /// from the joint, so this is `2 / limit²`.
    miter_min: f32,
}

impl Params {
    fn new(style: &LineStyle) -> Self {
        let limit = style.effective_miter_limit();
        let miter_min = if limit > 0.0 { 2.0 / (limit * limit) } else { f32::INFINITY };
        Self { join: style.join, cap: style.cap, miter_min }
    }
}

/// An emitted segment.
#[derive(Clone, Copy)]
struct Segment {
    /// End minus start, exact.
    d: [i32; 2],
    /// Unit direction.
    t: [f32; 2],
    /// Quantised unit normal `(-t.y, t.x)`.
    e: [i8; 2],
    /// Index of the `+normal` vertex of the pair at the segment's start (for the first segment) or end (for the
    /// last one). The `-normal` vertex follows it.
    idx: u32,
}

impl Segment {
    #[inline]
    fn normal(&self) -> [f32; 2] {
        [-self.t[1], self.t[0]]
    }
}

/// Extrudes a line whose coordinates all fit in `i16`, starting at distance `dist`.
fn stroke(points: &[[i32; 2]], closed: bool, params: &Params, dist: f64, out: &mut LineBuffers) {
    let Some((&first, rest)) = points.split_first() else { return };
    if out.vertices.len().saturating_add(max_vertices(points.len())) > INDEX_LIMIT {
        return;
    }
    let mut s = Stroker { out, params, closed, dist, first: None, prev: None, end: [0; 2] };
    // The segment being built runs from `a` to `b`; it grows while points continue in the same direction.
    let mut a = first;
    let mut b: Option<[i32; 2]> = None;
    let closing = if closed { Some(first) } else { None };
    for &q in rest.iter().chain(closing.iter()) {
        let Some(end) = b else {
            if q != a {
                b = Some(q);
            }
            continue;
        };
        if q == end {
            continue;
        }
        let d1 = [end[0] - a[0], end[1] - a[1]];
        let d2 = [q[0] - end[0], q[1] - end[1]];
        if cross(d1, d2) == 0 && dot(d1, d2) > 0 {
            b = Some(q);
        } else {
            s.segment(a, end);
            a = end;
            b = Some(q);
        }
    }
    if let Some(end) = b {
        s.segment(a, end);
    }
    s.finish(first);
}

/// Exact cross product of two integer vectors whose components fit in 17 bits.
#[inline]
fn cross(u: [i32; 2], v: [i32; 2]) -> i64 {
    i64::from(u[0]) * i64::from(v[1]) - i64::from(u[1]) * i64::from(v[0])
}

/// Exact dot product of two integer vectors whose components fit in 17 bits.
#[inline]
fn dot(u: [i32; 2], v: [i32; 2]) -> i64 {
    i64::from(u[0]) * i64::from(v[0]) + i64::from(u[1]) * i64::from(v[1])
}

/// Rounds one extrusion component to the nearest step of 1/63.
#[inline]
fn quantize1(x: f32) -> i8 {
    let r = (x * EXTRUDE_SCALE).clamp(-127.0, 127.0);
    // `as` truncates, so adding ±0.5 rounds half away from zero. This avoids `round`, which is a library call on
    // x86-64 without SSE4.1.
    (r + 0.5f32.copysign(r)) as i8
}

/// Rounds an extrusion to the nearest representable vector.
#[inline]
fn quantize(v: [f32; 2]) -> [i8; 2] {
    [quantize1(v[0]), quantize1(v[1])]
}

/// Rounds an extrusion towards zero, so it never gets longer.
#[inline]
fn quantize_inward(v: [f32; 2]) -> [i8; 2] {
    [(v[0] * EXTRUDE_SCALE).clamp(-127.0, 127.0) as i8, (v[1] * EXTRUDE_SCALE).clamp(-127.0, 127.0) as i8]
}

/// Cross product of two extrusions.
#[inline]
fn cross8(u: [i8; 2], v: [i8; 2]) -> i32 {
    i32::from(u[0]) * i32::from(v[1]) - i32::from(u[1]) * i32::from(v[0])
}

#[inline]
fn neg(e: [i8; 2]) -> [i8; 2] {
    // Components of a quantised unit vector lie within ±63, so this cannot overflow.
    [-e[0], -e[1]]
}

/// Converts a point that is known to fit.
#[inline]
fn to_i16(p: [i32; 2]) -> [i16; 2] {
    [p[0] as i16, p[1] as i16]
}

/// The shared centre vertex of a join or cap fan, and the attributes of the rim vertices around it.
struct Hub {
    centre: u32,
    pos: [i16; 2],
    side: i8,
    flags: u8,
    dist: f32,
}

/// A vertex on the rim of a fan: its unit direction from the hub and its index.
#[derive(Clone, Copy)]
struct RimVertex {
    dir: [f32; 2],
    idx: u32,
}

/// Which way a joint turns, with the indices of the two segments' vertices on the outer side of the turn.
#[derive(Clone, Copy)]
struct Turn {
    /// The line turns towards `+normal`, so the outer side is `-normal`.
    left: bool,
    prev_outer: u32,
    next_outer: u32,
}

/// Emits the geometry of one line (or one clipped piece of it).
struct Stroker<'a> {
    out: &'a mut LineBuffers,
    params: &'a Params,
    closed: bool,
    /// Distance along the line at the end of the last segment.
    dist: f64,
    /// The first segment, with the index of its start pair.
    first: Option<Segment>,
    /// The last segment, with the index of its end pair.
    prev: Option<Segment>,
    /// End point of the last segment.
    end: [i16; 2],
}

impl Stroker<'_> {
    #[inline]
    fn push(&mut self, pos: [i16; 2], extrude: [i8; 2], side: i8, flags: u8, dist: f32) -> u32 {
        let idx = self.out.vertices.len() as u32;
        self.out.vertices.push(LineVertex { pos, extrude, side, flags, dist });
        idx
    }

    /// Pushes the `+e` / `-e` pair of a segment end and returns the index of the first.
    #[inline]
    fn push_pair(&mut self, pos: [i16; 2], e: [i8; 2], dist: f32) -> u32 {
        let idx = self.out.vertices.len() as u32;
        self.out.vertices.extend_from_slice(&[
            LineVertex { pos, extrude: e, side: 1, flags: 0, dist },
            LineVertex { pos, extrude: neg(e), side: -1, flags: 0, dist },
        ]);
        idx
    }

    /// Adds the triangle `centre, a, b` of a join or cap, whose vertices all sit at the same point, so its
    /// orientation is that of the two extrusions. It is wound to have positive area, or skipped if it has none.
    #[inline]
    fn hub_triangle(&mut self, centre: u32, a: u32, b: u32) {
        let c = cross8(self.out.vertices[a as usize].extrude, self.out.vertices[b as usize].extrude);
        if c > 0 {
            self.out.indices.extend_from_slice(&[centre, a, b]);
        } else if c < 0 {
            self.out.indices.extend_from_slice(&[centre, b, a]);
        }
    }

    /// Adds a triangle fan around `hub` from the rim vertex `from` to the rim vertex `to`, turning counterclockwise
    /// in tile coordinates if `ccw`, in steps of π/8.
    fn fan(&mut self, hub: &Hub, from: RimVertex, to: RimVertex, ccw: bool) {
        let sin = if ccw { STEP_SIN } else { -STEP_SIN };
        let mut rim = [LineVertex::default(); MAX_FAN_STEPS];
        let mut count = 0;
        let mut d = from.dir;
        while count < MAX_FAN_STEPS && d[0] * to.dir[0] + d[1] * to.dir[1] < FAN_STOP_COS {
            d = [d[0] * STEP_COS - d[1] * sin, d[0] * sin + d[1] * STEP_COS];
            rim[count] =
                LineVertex { pos: hub.pos, extrude: quantize(d), side: hub.side, flags: hub.flags, dist: hub.dist };
            count += 1;
        }
        let first = self.out.vertices.len() as u32;
        self.out.vertices.extend_from_slice(&rim[..count]);
        // Rim vertices a full step (π/8) apart wind the way the fan turns, whatever the rounding: their extrusions'
        // cross product is about 1500 against a rounding error below 100. Only the last step, which can be tiny, is
        // checked.
        let mut prev = from.idx;
        for idx in first..first + count as u32 {
            let triangle = if ccw { [hub.centre, prev, idx] } else { [hub.centre, idx, prev] };
            self.out.indices.extend_from_slice(&triangle);
            prev = idx;
        }
        self.hub_triangle(hub.centre, prev, to.idx);
    }

    /// Emits the segment `a`–`b` (distinct points), with the join to the previous segment or the start cap.
    fn segment(&mut self, a: [i32; 2], b: [i32; 2]) {
        let d = [b[0] - a[0], b[1] - a[1]];
        let (dx, dy) = (f64::from(d[0]), f64::from(d[1]));
        let len = (dx * dx + dy * dy).sqrt();
        let t = [(dx / len) as f32, (dy / len) as f32];
        let e = quantize([-t[1], t[0]]);
        let (pa, pb) = (to_i16(a), to_i16(b));
        let dist_a = self.dist as f32;
        self.dist += len;
        let dist_b = self.dist as f32;
        let seg = Segment { d, t, e, idx: 0 };

        let start = match self.prev {
            // Same quantised normal: the end pair of the previous segment is exactly this segment's start pair.
            Some(prev) if prev.e == e => prev.idx,
            Some(prev) => {
                let idx = self.push_pair(pa, e, dist_a);
                let next = Segment { idx, ..seg };
                if let Some(left) = turns_left(&prev, &next) {
                    let (prev_outer, next_outer) = if left { (prev.idx + 1, idx + 1) } else { (prev.idx, idx) };
                    self.join(pa, dist_a, &prev, &next, Turn { left, prev_outer, next_outer });
                }
                idx
            }
            None => {
                let idx = self.start_cap(pa, &seg, dist_a);
                self.first = Some(Segment { idx, ..seg });
                idx
            }
        };
        let end = self.push_pair(pb, e, dist_b);
        self.out.indices.extend_from_slice(&[start, start + 1, end, start + 1, end + 1, end]);
        self.prev = Some(Segment { idx: end, ..seg });
        self.end = pb;
    }

    /// Pushes the start pair of the first segment, shaped by the start cap, and returns its index.
    fn start_cap(&mut self, pos: [i16; 2], seg: &Segment, dist: f32) -> u32 {
        let cap = if self.closed { LineCap::Butt } else { self.params.cap };
        match cap {
            LineCap::Butt => self.push_pair(pos, seg.e, dist),
            LineCap::Square => {
                let ([nx, ny], [tx, ty]) = (seg.normal(), seg.t);
                let flags = LineVertex::FLAG_CAP;
                let idx = self.push(pos, quantize([nx - tx, ny - ty]), 1, flags, dist);
                self.push(pos, quantize([-nx - tx, -ny - ty]), -1, flags, dist);
                idx
            }
            LineCap::Round => {
                let idx = self.push_pair(pos, seg.e, dist);
                self.round_cap(pos, seg, idx, true, dist);
                idx
            }
        }
    }

    /// A half-circle fan around `pos` from the `+normal` vertex `plus` to the `-normal` side, around the back of
    /// the line (`start`) or its front.
    fn round_cap(&mut self, pos: [i16; 2], seg: &Segment, plus: u32, start: bool, dist: f32) {
        let flags = LineVertex::FLAG_CAP | LineVertex::FLAG_ROUND;
        // The rim keeps side +1 throughout, so the far corner needs its own copy of the `-normal` vertex.
        let centre = self.out.vertices.len() as u32;
        let minus = centre + 1;
        self.out.vertices.extend_from_slice(&[
            LineVertex { pos, extrude: [0, 0], side: 0, flags, dist },
            LineVertex { pos, extrude: neg(seg.e), side: 1, flags, dist },
        ]);
        let n = seg.normal();
        let hub = Hub { centre, pos, side: 1, flags, dist };
        // Turning counterclockwise, the normal swings to the back (-t): n = (-t.y, t.x) rotated by +90° is -t.
        let (from, to) = (RimVertex { dir: n, idx: plus }, RimVertex { dir: [-n[0], -n[1]], idx: minus });
        self.fan(&hub, from, to, start);
    }

    /// Emits the join at `pos` between `prev` and `next`.
    fn join(&mut self, pos: [i16; 2], dist: f32, prev: &Segment, next: &Segment, turn: Turn) {
        let Turn { left, prev_outer, next_outer } = turn;
        // Turning towards +normal (`left`) puts the outside of the turn on the -normal side.
        let side: i8 = if left { -1 } else { 1 };
        let sign = f32::from(side);
        let (n1, n2) = (prev.normal(), next.normal());
        let o1 = [n1[0] * sign, n1[1] * sign];
        let o2 = [n2[0] * sign, n2[1] * sign];
        let flags = LineVertex::FLAG_JOIN;
        match self.params.join {
            LineJoin::Round => {
                let flags = flags | LineVertex::FLAG_ROUND;
                let centre = self.push(pos, [0, 0], 0, flags, dist);
                let hub = Hub { centre, pos, side, flags, dist };
                self.fan(&hub, RimVertex { dir: o1, idx: prev_outer }, RimVertex { dir: o2, idx: next_outer }, left);
            }
            LineJoin::Miter | LineJoin::Bevel => {
                let miter = self.miters(prev, next);
                if !miter && cross8(prev.e, next.e) == 0 {
                    // A bevel straight back on itself (a hairpin) has no area.
                    return;
                }
                let centre = self.push(pos, [0, 0], 0, flags, dist);
                if miter {
                    let one_plus_cos = 1.0 + (prev.t[0] * next.t[0] + prev.t[1] * next.t[1]);
                    // The outer edges meet at (o1 + o2) / (1 + cos(turn)) half-widths from the joint.
                    let k = 1.0 / one_plus_cos;
                    let tip = quantize_inward([(o1[0] + o2[0]) * k, (o1[1] + o2[1]) * k]);
                    let tip = self.push(pos, tip, side, flags, dist);
                    self.hub_triangle(centre, prev_outer, tip);
                    self.hub_triangle(centre, tip, next_outer);
                } else {
                    self.hub_triangle(centre, prev_outer, next_outer);
                }
            }
        }
    }

    /// Whether the join between `prev` and `next` is a miter: a miter join within the limit.
    #[inline]
    fn miters(&self, prev: &Segment, next: &Segment) -> bool {
        let one_plus_cos = 1.0 + (prev.t[0] * next.t[0] + prev.t[1] * next.t[1]);
        self.params.join == LineJoin::Miter && one_plus_cos >= self.params.miter_min
    }

    /// Finishes the line: the end cap, or the join at the start of a closed ring.
    fn finish(&mut self, start: [i32; 2]) {
        let (Some(first), Some(last)) = (self.first, self.prev) else { return };
        let dist = self.dist as f32;
        if self.closed {
            let flat =
                self.params.join != LineJoin::Round && !self.miters(&last, &first) && cross8(last.e, first.e) == 0;
            if last.e == first.e || flat {
                return;
            }
            let Some(left) = turns_left(&last, &first) else { return };
            // The first segment starts at distance 0 while the ring closes at its full length. The join gets its own
            // copy of the first segment's outer vertex so that the whole join carries the closing distance.
            let pos = to_i16(start);
            let (e, side, prev_outer) = if left { (neg(first.e), -1, last.idx + 1) } else { (first.e, 1, last.idx) };
            let triangles = self.out.indices.len();
            let next_outer = self.push(pos, e, side, LineVertex::FLAG_JOIN, dist);
            self.join(pos, dist, &last, &first, Turn { left, prev_outer, next_outer });
            // The copy goes unused when the last step of the join has no area after rounding (the tip or the last rim
            // vertex lands on it). Then it is removed again; only the join's own vertices come after it.
            let join = &mut self.out.indices[triangles..];
            if !join.contains(&next_outer) {
                self.out.vertices.remove(next_outer as usize);
                join.iter_mut().filter(|i| **i > next_outer).for_each(|i| *i -= 1);
            }
            return;
        }
        match self.params.cap {
            LineCap::Butt => {}
            LineCap::Square => {
                let ([nx, ny], [tx, ty]) = (last.normal(), last.t);
                let i = last.idx as usize;
                for (v, extrude) in self.out.vertices[i..i + 2]
                    .iter_mut()
                    .zip([quantize([nx + tx, ny + ty]), quantize([-nx + tx, -ny + ty])])
                {
                    v.extrude = extrude;
                    v.flags |= LineVertex::FLAG_CAP;
                }
            }
            LineCap::Round => self.round_cap(self.end, &last, last.idx, false, dist),
        }
    }
}

/// Which way the line turns from `prev` to `next`: `Some(true)` towards `+normal`, `Some(false)` towards
/// `-normal` or straight back (a hairpin), `None` if it goes straight on. Exact.
#[inline]
fn turns_left(prev: &Segment, next: &Segment) -> Option<bool> {
    let c = cross(prev.d, next.d);
    if c == 0 && dot(prev.d, next.d) > 0 { None } else { Some(c > 0) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quantize_rounds_to_nearest_and_saturates() {
        assert_eq!(quantize1(1.0), 63);
        assert_eq!(quantize1(-1.0), -63);
        assert_eq!(quantize1(0.0), 0);
        assert_eq!(quantize1(0.5 / 63.0 + 1e-4), 1);
        assert_eq!(quantize1(0.49 / 63.0), 0);
        assert_eq!(quantize1(-0.51 / 63.0), -1);
        assert_eq!(quantize1(MAX_MITER_LIMIT), 127);
        assert_eq!(quantize1(100.0), 127);
        assert_eq!(quantize1(-100.0), -127);
        assert_eq!(quantize1(f32::NAN), 0);
        assert_eq!(quantize_inward([1.999, -1.999]), [125, -125]);
    }

    #[test]
    fn effective_miter_limit_is_clamped() {
        let s = LineStyle::default();
        assert_eq!(s.effective_miter_limit(), 2.0);
        assert_eq!(s.with_miter_limit(10.0).effective_miter_limit(), MAX_MITER_LIMIT);
        assert_eq!(s.with_miter_limit(-1.0).effective_miter_limit(), 0.0);
        assert_eq!(s.with_miter_limit(f32::NAN).effective_miter_limit(), 0.0);
        assert_eq!(s.with_miter_limit(f32::INFINITY).effective_miter_limit(), MAX_MITER_LIMIT);
    }

    #[test]
    fn fan_constants_match_pi_over_8() {
        let a = std::f32::consts::PI / 8.0;
        assert!((STEP_COS - a.cos()).abs() < 1e-7);
        assert!((STEP_SIN - a.sin()).abs() < 1e-7);
        assert!((FAN_STOP_COS - (a + 0.01).cos()).abs() < 1e-5);
    }

    #[test]
    fn max_vertices_saturates() {
        assert_eq!(max_vertices(usize::MAX), usize::MAX);
        assert_eq!(max_vertices(2), 48);
    }
}

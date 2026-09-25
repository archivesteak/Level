//! A reference model of a stroked line, independent of the tessellator, and a check that compares tessellated line
//! geometry against it by rasterising both.
//!
//! The reference shape of a line is the union of:
//! - a rectangle per segment (half-width `hw` on both sides), extended by `hw` at the ends of an open line with
//!   square caps;
//! - a half-disk behind each end of an open line with round caps (as in SVG);
//! - a join shape at each interior point (and the first point of a ring), on the outer side of the turn: the pie
//!   wedge for round joins, the triangle across the outer corners for bevel joins, and the kite out to the miter
//!   tip for miter joins within the limit (as SVG defines them).

use std::f64::consts::PI;

use level_geometry::{LineBuffers, LineCap, LineJoin, LineStyle};

use super::raster::Grid;

type P = [f64; 2];

fn sub(a: P, b: P) -> P {
    [a[0] - b[0], a[1] - b[1]]
}
fn add(a: P, b: P) -> P {
    [a[0] + b[0], a[1] + b[1]]
}
fn mul(a: P, k: f64) -> P {
    [a[0] * k, a[1] * k]
}
fn dot(a: P, b: P) -> f64 {
    a[0] * b[0] + a[1] * b[1]
}
fn cross(a: P, b: P) -> f64 {
    a[0] * b[1] - a[1] * b[0]
}
fn len(a: P) -> f64 {
    dot(a, a).sqrt()
}

/// Distance from `p` to the segment `a`–`b`.
pub fn seg_dist(p: P, a: P, b: P) -> f64 {
    let d = sub(b, a);
    let l2 = dot(d, d);
    let t = if l2 > 0.0 { (dot(sub(p, a), d) / l2).clamp(0.0, 1.0) } else { 0.0 };
    len(sub(p, add(a, mul(d, t))))
}

#[derive(Clone, Debug)]
enum Shape {
    /// Points whose coordinate along `t` from `a` is in `[lo, hi]` and whose distance from the line is at most `hw`.
    Rect { a: P, t: P, lo: f64, hi: f64, hw: f64 },
    /// The half of the disk around `c` on the side `d` points to (a unit vector): a round cap.
    HalfDisk { c: P, r: f64, d: P },
    /// A convex polygon.
    Convex(Vec<P>),
}

impl Shape {
    fn distance(&self, p: P) -> f64 {
        match self {
            Shape::Rect { a, t, lo, hi, hw } => {
                let q = sub(p, *a);
                let (u, v) = (dot(q, *t), cross(*t, q));
                let du = (lo - u).max(u - hi).max(0.0);
                let dv = (v.abs() - hw).max(0.0);
                (du * du + dv * dv).sqrt()
            }
            Shape::HalfDisk { c, r, d } => {
                let q = sub(p, *c);
                if dot(q, *d) >= 0.0 {
                    (len(q) - r).max(0.0)
                } else {
                    // Behind the flat side: the distance to the diameter.
                    let n = mul([-d[1], d[0]], *r);
                    seg_dist(p, sub(*c, n), add(*c, n))
                }
            }
            Shape::Convex(pts) => {
                let n = pts.len();
                let area: f64 = (0..n).map(|i| cross(pts[i], pts[(i + 1) % n])).sum();
                if area.abs() < 1e-9 {
                    // Degenerate: its distance is that of its outline.
                    return (0..n).map(|i| seg_dist(p, pts[i], pts[(i + 1) % n])).fold(f64::INFINITY, f64::min);
                }
                let inside = (0..n).all(|i| cross(sub(pts[(i + 1) % n], pts[i]), sub(p, pts[i])) * area >= 0.0);
                if inside {
                    0.0
                } else {
                    (0..n).map(|i| seg_dist(p, pts[i], pts[(i + 1) % n])).fold(f64::INFINITY, f64::min)
                }
            }
        }
    }

    /// How far inside the shape `p` is: the distance to its boundary, or a negative value outside.
    fn depth(&self, p: P) -> f64 {
        match self {
            Shape::Rect { a, t, lo, hi, hw } => {
                let q = sub(p, *a);
                let (u, v) = (dot(q, *t), cross(*t, q));
                (u - lo).min(hi - u).min(hw - v.abs())
            }
            Shape::HalfDisk { c, r, d } => {
                let q = sub(p, *c);
                (r - len(q)).min(dot(q, *d))
            }
            Shape::Convex(pts) => {
                let n = pts.len();
                let area: f64 = (0..n).map(|i| cross(pts[i], pts[(i + 1) % n])).sum();
                if area.abs() < 1e-9 {
                    return -1.0;
                }
                (0..n)
                    .map(|i| {
                        let (a, b) = (pts[i], pts[(i + 1) % n]);
                        let e = sub(b, a);
                        let l = len(e);
                        if l == 0.0 { f64::INFINITY } else { cross(e, sub(p, a)) * area.signum() / l }
                    })
                    .fold(f64::INFINITY, f64::min)
            }
        }
    }

    /// Two triangles covering the shape grown by at least `margin`.
    fn cover(&self, margin: f64) -> [[P; 3]; 2] {
        let quad = match self {
            Shape::Rect { a, t, lo, hi, hw } => {
                let n = [-t[1], t[0]];
                let (p0, p1) = (add(*a, mul(*t, lo - margin)), add(*a, mul(*t, hi + margin)));
                let w = hw + margin;
                [add(p0, mul(n, w)), add(p1, mul(n, w)), sub(p1, mul(n, w)), sub(p0, mul(n, w))]
            }
            _ => {
                let b = self.bbox();
                let (x0, y0, x1, y1) = (b[0] - margin, b[1] - margin, b[2] + margin, b[3] + margin);
                [[x0, y0], [x1, y0], [x1, y1], [x0, y1]]
            }
        };
        [[quad[0], quad[1], quad[2]], [quad[0], quad[2], quad[3]]]
    }

    fn bbox(&self) -> [f64; 4] {
        let pts: Vec<P> = match self {
            Shape::Rect { a, t, lo, hi, hw } => {
                let n = [-t[1], t[0]];
                let (p0, p1) = (add(*a, mul(*t, *lo)), add(*a, mul(*t, *hi)));
                vec![add(p0, mul(n, *hw)), sub(p0, mul(n, *hw)), add(p1, mul(n, *hw)), sub(p1, mul(n, *hw))]
            }
            Shape::HalfDisk { c, r, .. } => vec![sub(*c, [*r, *r]), add(*c, [*r, *r])],
            Shape::Convex(pts) => pts.clone(),
        };
        let mut b = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
        for p in pts {
            b = [b[0].min(p[0]), b[1].min(p[1]), b[2].max(p[0]), b[3].max(p[1])];
        }
        b
    }
}

/// Shapes with a bucket grid for fast "is `p` within `r` of any shape" queries.
struct ShapeIndex {
    shapes: Vec<Shape>,
    origin: P,
    cell: f64,
    w: usize,
    h: usize,
    buckets: Vec<Vec<u32>>,
}

impl ShapeIndex {
    fn new(shapes: Vec<Shape>, cell: f64) -> Self {
        let mut b = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
        for s in &shapes {
            let sb = s.bbox();
            b = [b[0].min(sb[0]), b[1].min(sb[1]), b[2].max(sb[2]), b[3].max(sb[3])];
        }
        if shapes.is_empty() {
            b = [0.0, 0.0, 0.0, 0.0];
        }
        let w = ((b[2] - b[0]) / cell).floor() as usize + 1;
        let h = ((b[3] - b[1]) / cell).floor() as usize + 1;
        let mut index = Self { shapes, origin: [b[0], b[1]], cell, w, h, buckets: vec![Vec::new(); w * h] };
        for (k, s) in index.shapes.iter().enumerate() {
            let sb = s.bbox();
            let (i0, j0) = index.cell_of([sb[0], sb[1]]);
            let (i1, j1) = index.cell_of([sb[2], sb[3]]);
            for j in j0..=j1 {
                for i in i0..=i1 {
                    index.buckets[j * w + i].push(k as u32);
                }
            }
        }
        index
    }

    fn cell_of(&self, p: P) -> (usize, usize) {
        let i = ((p[0] - self.origin[0]) / self.cell).floor().clamp(0.0, (self.w - 1) as f64) as usize;
        let j = ((p[1] - self.origin[1]) / self.cell).floor().clamp(0.0, (self.h - 1) as f64) as usize;
        (i, j)
    }

    /// Calls `f` with every shape within `r` of `p` until it returns `true`; returns whether it did.
    fn any_near(&self, p: P, r: f64, mut f: impl FnMut(usize) -> bool) -> bool {
        let (i0, j0) = self.cell_of(sub(p, [r, r]));
        let (i1, j1) = self.cell_of(add(p, [r, r]));
        for j in j0..=j1 {
            for i in i0..=i1 {
                for &k in &self.buckets[j * self.w + i] {
                    if self.shapes[k as usize].distance(p) <= r && f(k as usize) {
                        return true;
                    }
                }
            }
        }
        false
    }

    /// Whether some shape is within `r` of `p` (`r = 0`: contains `p`).
    fn near(&self, p: P, r: f64) -> bool {
        let (i0, j0) = self.cell_of(sub(p, [r, r]));
        let (i1, j1) = self.cell_of(add(p, [r, r]));
        for j in j0..=j1 {
            for i in i0..=i1 {
                for &k in &self.buckets[j * self.w + i] {
                    if self.shapes[k as usize].distance(p) <= r {
                        return true;
                    }
                }
            }
        }
        false
    }
}

/// The reference shape of one stroked line.
pub struct Reference {
    stroke: ShapeIndex,
    /// Pieces that are meant to join seamlessly: each segment on its own, the two segments at a joint with their
    /// join, and each cap with its segment. Indices into `stroke.shapes`.
    groups: Vec<Vec<usize>>,
    /// For each group, the seams where its pieces are glued together: the end edges of its segments at the joint or
    /// cap.
    seams: Vec<Vec<(P, P)>>,
    /// For each shape, the groups it belongs to.
    shape_groups: Vec<Vec<usize>>,
    centre: ShapeIndex,
    /// Bounding box of the stroke: min x, min y, max x, max y.
    pub bbox: [f64; 4],
    /// Farthest any point of the stroke can be from the centreline, in half-widths.
    pub reach: f64,
}

impl Reference {
    /// Builds the reference for `points` stroked with `style` at half-width `hw`, following the tessellator's
    /// documented rules for degenerate input: duplicate points are skipped, and a line with fewer than two distinct
    /// points is empty.
    pub fn new(points: &[[i32; 2]], closed: bool, style: &LineStyle, hw: f64) -> Self {
        let mut pts: Vec<[i32; 2]> = Vec::with_capacity(points.len());
        for &p in points {
            if pts.last() != Some(&p) {
                pts.push(p);
            }
        }
        if closed {
            while pts.len() >= 2 && pts.last() == pts.first() {
                pts.pop();
            }
        }
        let fp: Vec<P> = pts.iter().map(|p| [f64::from(p[0]), f64::from(p[1])]).collect();
        let n = fp.len();
        let mut shapes = Vec::new();
        let mut centre = Vec::new();
        let limit = f64::from(style.effective_miter_limit());
        let mut reach: f64 = 1.0;
        let mut groups: Vec<Vec<usize>> = Vec::new();
        let mut seams: Vec<Vec<(P, P)>> = Vec::new();
        // The edge across the line at `c`, perpendicular to the unit direction `t`.
        let edge = |c: P, t: P| {
            let n = mul([-t[1], t[0]], hw);
            (sub(c, n), add(c, n))
        };
        let unit = |a: P, b: P| mul(sub(b, a), 1.0 / len(sub(b, a)));
        if n >= 2 {
            let segs = if closed { n } else { n - 1 };
            let cap = if closed { LineCap::Butt } else { style.cap };
            for s in 0..segs {
                let (a, b) = (fp[s], fp[(s + 1) % n]);
                let l = len(sub(b, a));
                let t = mul(sub(b, a), 1.0 / l);
                let lo = if s == 0 && cap == LineCap::Square { -hw } else { 0.0 };
                let hi = if s == segs - 1 && cap == LineCap::Square { l + hw } else { l };
                groups.push(vec![shapes.len()]);
                seams.push(Vec::new());
                shapes.push(Shape::Rect { a, t, lo, hi, hw });
                centre.push(Shape::Rect { a, t, lo: 0.0, hi: l, hw: 0.0 });
            }
            match cap {
                // Round caps are half-disks (as in SVG), not full disks: the difference shows when the end segment
                // is shorter than the half-width.
                LineCap::Round => {
                    let back = sub(fp[0], fp[1]);
                    let front = sub(fp[n - 1], fp[n - 2]);
                    groups.push(vec![shapes.len(), 0]);
                    seams.push(vec![edge(fp[0], unit(fp[0], fp[1]))]);
                    shapes.push(Shape::HalfDisk { c: fp[0], r: hw, d: mul(back, 1.0 / len(back)) });
                    groups.push(vec![shapes.len(), segs - 1]);
                    seams.push(vec![edge(fp[n - 1], unit(fp[n - 2], fp[n - 1]))]);
                    shapes.push(Shape::HalfDisk { c: fp[n - 1], r: hw, d: mul(front, 1.0 / len(front)) });
                }
                LineCap::Square => reach = reach.max(std::f64::consts::SQRT_2),
                LineCap::Butt => {}
            }
            let joints: Vec<usize> = if closed { (0..n).collect() } else { (1..n - 1).collect() };
            for i in joints {
                // The segments before and after the joint, and (if it turns) its join, pushed next.
                let mut group = vec![(i + segs - 1) % segs, i % segs];
                if i % segs == (i + segs - 1) % segs {
                    group.pop();
                }
                let join = shapes.len();
                let (p0, p1, p2) = (pts[(i + n - 1) % n], pts[i], pts[(i + 1) % n]);
                let (d1, d2) = ([p1[0] - p0[0], p1[1] - p0[1]], [p2[0] - p1[0], p2[1] - p1[1]]);
                let c = i64::from(d1[0]) * i64::from(d2[1]) - i64::from(d1[1]) * i64::from(d2[0]);
                let dt = i64::from(d1[0]) * i64::from(d2[0]) + i64::from(d1[1]) * i64::from(d2[1]);
                let (before, at, after) = (fp[(i + n - 1) % n], fp[i], fp[(i + 1) % n]);
                seams.push(vec![edge(at, unit(before, at)), edge(at, unit(at, after))]);
                if c == 0 && dt > 0 {
                    groups.push(group); // straight on: nothing to join
                    continue;
                }
                group.push(join);
                groups.push(group);
                let c1 = fp[i];
                let t1 = mul(sub(c1, fp[(i + n - 1) % n]), 1.0 / len(sub(c1, fp[(i + n - 1) % n])));
                let t2 = mul(sub(fp[(i + 1) % n], c1), 1.0 / len(sub(fp[(i + 1) % n], c1)));
                let s = if c > 0 { -1.0 } else { 1.0 };
                let (o1, o2) = (mul([-t1[1], t1[0]], s), mul([-t2[1], t2[0]], s));
                let one_plus_cos = 1.0 + dot(t1, t2);
                let miter = style.join == LineJoin::Miter && limit > 0.0 && one_plus_cos >= 2.0 / (limit * limit);
                match style.join {
                    // The pie wedge on the outer side of the turn (as in SVG), drawn finely: a full disk would
                    // differ where it pokes out past a nearby butt end.
                    LineJoin::Round => {
                        let theta = cross(o1, o2).abs().atan2(dot(o1, o2));
                        let sign = if c > 0 { 1.0 } else { -1.0 };
                        let m = (theta / (PI / 64.0)).ceil().max(1.0) as usize;
                        let mut wedge = vec![c1];
                        for k in 0..=m {
                            let a = sign * theta * k as f64 / m as f64;
                            let d = [o1[0] * a.cos() - o1[1] * a.sin(), o1[0] * a.sin() + o1[1] * a.cos()];
                            wedge.push(add(c1, mul(d, hw)));
                        }
                        shapes.push(Shape::Convex(wedge));
                    }
                    _ if miter => {
                        let tip = mul(add(o1, o2), 1.0 / one_plus_cos);
                        reach = reach.max(len(tip));
                        shapes.push(Shape::Convex(vec![
                            c1,
                            add(c1, mul(o1, hw)),
                            add(c1, mul(tip, hw)),
                            add(c1, mul(o2, hw)),
                        ]));
                    }
                    _ => shapes.push(Shape::Convex(vec![c1, add(c1, mul(o1, hw)), add(c1, mul(o2, hw))])),
                }
            }
        }
        let cell = (4.0 * hw).max(1.0);
        let stroke = ShapeIndex::new(shapes, cell);
        let bbox = if stroke.shapes.is_empty() {
            [0.0; 4]
        } else {
            let mut b = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
            for s in &stroke.shapes {
                let sb = s.bbox();
                b = [b[0].min(sb[0]), b[1].min(sb[1]), b[2].max(sb[2]), b[3].max(sb[3])];
            }
            b
        };
        let mut shape_groups = vec![Vec::new(); stroke.shapes.len()];
        for (g, members) in groups.iter().enumerate() {
            for &k in members {
                shape_groups[k].push(g);
            }
        }
        Self { stroke, groups, seams, shape_groups, centre: ShapeIndex::new(centre, cell), bbox, reach }
    }

    /// Whether the reference stroke has no area.
    pub fn is_empty(&self) -> bool {
        self.stroke.shapes.is_empty()
    }

    /// Whether `p` is in the stroke.
    pub fn contains(&self, p: P) -> bool {
        self.stroke.near(p, 0.0)
    }

    /// Whether `p` is within `r` of the stroke.
    pub fn near(&self, p: P, r: f64) -> bool {
        self.stroke.near(p, r)
    }

    /// Whether the disk of radius `r` around `p` is inside the stroke, as far as the tessellation is held to it.
    ///
    /// Either one piece of the stroke contains the whole disk (exactly), or the disk lies across a seam where pieces
    /// are glued together (the end edges of segments at a joint or cap) and inside those pieces (sampled at 16 points
    /// on its rim), which catches cracks between neighbouring pieces. Places where unrelated parts of a line merely
    /// touch or nearly touch are not held to it: there the union can have a hairline gap of its own, or the
    /// tessellation the hairline its documented approximations allow (round fans stay within 2% of the half-width
    /// inside the arc, extrusions within 1/63).
    pub fn deep_inside(&self, p: P, r: f64) -> bool {
        let shapes = &self.stroke.shapes;
        self.stroke.any_near(p, 0.0, |k| {
            shapes[k].depth(p) >= r
                || self.shape_groups[k].iter().any(|&g| {
                    self.seams[g].iter().any(|&(a, b)| seg_dist(p, a, b) <= r)
                        && (0..16).all(|j| {
                            let angle = f64::from(j) * PI / 8.0;
                            let q = [p[0] + r * angle.cos(), p[1] + r * angle.sin()];
                            self.groups[g].iter().any(|&m| shapes[m].distance(q) <= 0.0)
                        })
                })
        })
    }

    /// Whether `p` is within `r` of the centreline.
    pub fn near_centreline(&self, p: P, r: f64) -> bool {
        self.centre.near(p, r)
    }
}

/// Final positions of line vertices under the shader contract at half-width `hw` (tile units).
pub fn extruded(buffers: &LineBuffers, hw: f64) -> Vec<P> {
    buffers
        .vertices
        .iter()
        .map(|v| {
            let k = hw / 63.0;
            [f64::from(v.pos[0]) + f64::from(v.extrude[0]) * k, f64::from(v.pos[1]) + f64::from(v.extrude[1]) * k]
        })
        .collect()
}

/// Result of comparing rasterised line geometry with its reference.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LineReport {
    /// Samples in the reference (at depth `tol`) that no triangle covers: gaps.
    pub missing: usize,
    /// Covered samples further than `tol` from the reference: spikes or overshoot.
    pub stray: usize,
    /// Covered samples further than the reach (miter limit, or √2 for square caps) plus `tol` from the centreline.
    pub far: usize,
    /// Vertices further than the reach plus `tol` from the centreline.
    pub far_vertices: usize,
    /// Covered samples.
    pub covered: usize,
    /// Covered area in square tile units.
    pub area: f64,
}

impl LineReport {
    /// Whether the geometry matches its reference.
    pub fn is_clean(&self) -> bool {
        self.missing == 0 && self.stray == 0 && self.far == 0 && self.far_vertices == 0
    }
}

/// Rasterises the triangles `indices` of `buffers` at half-width `hw` on a grid with `step` spacing and compares the
/// coverage with the reference stroke of `points`. `tol` absorbs the quantisation of extrusions (1/63 of `hw`) and
/// the polygonal approximation of round fans (under 2% of `hw`).
#[allow(clippy::too_many_arguments)]
pub fn check_line(
    points: &[[i32; 2]],
    closed: bool,
    style: &LineStyle,
    buffers: &LineBuffers,
    indices: &[u32],
    hw: f64,
    step: f64,
    tol: f64,
) -> LineReport {
    let reference = Reference::new(points, closed, style, hw);
    let pos = extruded(buffers, hw);
    let mut report = LineReport::default();
    let reach = reference.reach * hw + tol;
    let mut used: Vec<u32> = indices.to_vec();
    used.sort_unstable();
    used.dedup();
    for &i in &used {
        if !reference.near_centreline(pos[i as usize], reach) {
            report.far_vertices += 1;
        }
    }
    if reference.is_empty() {
        report.covered = indices.len() / 3;
        return report;
    }
    let m = 2.0 * reach;
    let b = reference.bbox;
    let grid = Grid::covering([b[0] - m, b[1] - m], [b[2] + m, b[3] + m], step);
    let mut cells = vec![0u8; grid.w * grid.h];
    for t in indices.chunks_exact(3) {
        grid.fill_triangle([pos[t[0] as usize], pos[t[1] as usize], pos[t[2] as usize]], &mut cells);
    }
    // Only samples near the reference can be missing, so the rest of the grid needs no distance queries.
    let mut candidates = vec![0u8; grid.w * grid.h];
    for shape in &reference.stroke.shapes {
        for tri in shape.cover(tol + step) {
            grid.fill_triangle(tri, &mut candidates);
        }
    }
    for j in 0..grid.h {
        for i in 0..grid.w {
            let covered = cells[j * grid.w + i] > 0;
            if !covered && candidates[j * grid.w + i] == 0 {
                continue;
            }
            let p = grid.sample(i, j);
            if covered {
                report.covered += 1;
                if !reference.near(p, tol) {
                    report.stray += 1;
                }
                if !reference.near_centreline(p, reach) {
                    report.far += 1;
                }
            } else if reference.deep_inside(p, tol) {
                report.missing += 1;
            }
        }
    }
    report.area = report.covered as f64 * grid.cell_area();
    report
}

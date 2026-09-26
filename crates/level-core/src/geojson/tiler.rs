//! The tile tree for lines and polygons: tiles cut from their parents, as they are asked for.
//!
//! The root tile (zoom 0) holds every shape, with copies of those near the antimeridian in the neighbouring world
//! copies, so they show in the buffer of the tiles on the other side. A tile is **split** into its four children by
//! clipping its shapes to each child's area plus the buffer, first in x, then in y (see [`clip`]). When the index is
//! built, tiles with many points are split down to [`INDEX_MAX_ZOOM`]; deeper tiles are split on demand, from the
//! nearest tile above them that still has its shapes, so a view only ever pays for the tiles on its way down.
//!
//! A tile keeps its full-resolution shapes (its **source**) until it is split, and its **output** (the shapes
//! simplified for its zoom, in tile units) once it has been asked for or split. So memory stays near the data's size
//! plus what the tiles shown so far need, as the children's sources replace their parent's.
//!
//! Requests can come from many threads at once. The tree is behind a lock that is only held to look nodes up and store
//! them: clipping and simplifying happen outside it, and when two threads cut the same tile, the first result is kept
//! (they are the same).

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use rustc_hash::FxHashMap as HashMap;

use super::clip::{Shape, clip};
use super::simplify::Pt;
use super::{TILE_DP, TileTransform};

/// Tiles are split when the index is built down to this zoom...
const INDEX_MAX_ZOOM: u8 = 5;
/// ...while they have more points than this.
const INDEX_MAX_POINTS: usize = 100_000;
/// A shape is copied into at most this many world copies around the first one.
const MAX_WORLD_COPIES: i64 = 4;

/// One line or ring of a tile's output: where its points end in [`TileGeometry::points`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct OutPart {
    pub end: u32,
    /// For rings: an exterior ring, which starts a polygon.
    pub exterior: bool,
}

/// One shape of a tile's output: where its parts end in [`TileGeometry::parts`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct OutShape {
    pub feature: u32,
    pub polygon: bool,
    pub parts_end: u32,
}

/// A tile's lines and polygons, simplified for its zoom, in tile units (the tile spans `0..EXTENT`, plus the buffer).
/// Rings are closed.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct TileGeometry {
    pub points: Vec<[i32; 2]>,
    pub parts: Vec<OutPart>,
    pub shapes: Vec<OutShape>,
}

impl TileGeometry {
    /// Shape `i`'s parts: each part's points, and whether a ring is exterior.
    pub fn parts(&self, i: usize) -> impl Iterator<Item = (&[[i32; 2]], bool)> {
        let part_start = i.checked_sub(1).map_or(0, |prev| self.shapes[prev].parts_end as usize);
        let parts = &self.parts[part_start..self.shapes[i].parts_end as usize];
        let mut point_start = part_start.checked_sub(1).map_or(0, |prev| self.parts[prev].end as usize);
        parts.iter().map(move |part| {
            let points = &self.points[point_start..part.end as usize];
            point_start = part.end as usize;
            (points, part.exterior)
        })
    }
}

#[derive(Debug)]
struct Node {
    /// The shapes clipped to the tile and its buffer, at full resolution; dropped once the tile is split.
    source: Option<Arc<[Shape]>>,
    /// The simplified output, once computed.
    output: Option<Arc<TileGeometry>>,
}

/// The tile tree (see the module docs).
#[derive(Debug)]
pub(crate) struct Tiler {
    max_zoom: u8,
    /// The simplification tolerance, in dp.
    tolerance: f64,
    /// The buffer, as a fraction of a tile.
    buffer: f64,
    /// Everything's bounding box, world copies included: tiles outside it are empty.
    bbox: [f64; 4],
    nodes: Mutex<HashMap<u64, Node>>,
}

/// A node's key.
fn key(z: u8, x: u32, y: u32) -> u64 {
    (u64::from(z) << 58) | (u64::from(x) << 29) | u64::from(y)
}

/// The four children of tile `z/x/y` that have shapes, each with its id.
type Children = Vec<((u8, u32, u32), Arc<[Shape]>)>;

impl Tiler {
    /// Builds the tree for `shapes` (each in the first world copy, see `parse`), tiled up to `max_zoom` with
    /// `tolerance` and `buffer` dp.
    pub fn new(shapes: &[Shape], max_zoom: u8, tolerance: f64, buffer: f64) -> Self {
        let buffer = buffer / TILE_DP;
        // The root tile with its buffer spans -buffer..1 + buffer in x: each shape, and its copies one world to the
        // west and east where they reach into it.
        let mut root = Vec::with_capacity(shapes.len());
        for shape in shapes {
            let first = (-buffer - shape.bbox[2]).ceil() as i64;
            let last = ((1.0 + buffer - shape.bbox[0]).floor() as i64).min(first + MAX_WORLD_COPIES);
            for copy in first..=last {
                let moved = if copy == 0 { shape.clone() } else { shape.translated(copy as f64) };
                clip(std::slice::from_ref(&moved), -buffer, 1.0 + buffer, 0, &mut root);
            }
        }
        let bbox = root.iter().fold([f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY], |b, s| {
            [b[0].min(s.bbox[0]), b[1].min(s.bbox[1]), b[2].max(s.bbox[2]), b[3].max(s.bbox[3])]
        });
        let tiler = Tiler { max_zoom, tolerance, buffer, bbox, nodes: Mutex::new(HashMap::default()) };
        if !root.is_empty() {
            tiler.index(root.into());
        }
        tiler
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<u64, Node>> {
        // Tiling never panics while holding the lock, but a poisoned map is still consistent.
        self.nodes.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Splits the root down while tiles are big (see [`INDEX_MAX_POINTS`]).
    fn index(&self, root: Arc<[Shape]>) {
        let mut nodes = self.lock();
        let mut stack = vec![((0u8, 0u32, 0u32), root)];
        while let Some(((z, x, y), shapes)) = stack.pop() {
            let points: usize = shapes.iter().map(Shape::point_count).sum();
            if z < INDEX_MAX_ZOOM.min(self.max_zoom) && points > INDEX_MAX_POINTS {
                let output = Arc::new(self.output(&shapes, z, x, y));
                nodes.insert(key(z, x, y), Node { source: None, output: Some(output) });
                stack.extend(self.split(&shapes, z, x, y));
            } else {
                nodes.insert(key(z, x, y), Node { source: Some(shapes), output: None });
            }
        }
    }

    /// The number of tiles in the tree, for tests.
    #[cfg(test)]
    pub fn node_count(&self) -> usize {
        self.lock().len()
    }

    /// Tile `z/x/y`'s lines and polygons, or `None` when it has none.
    pub fn tile(&self, z: u8, x: u32, y: u32) -> Option<Arc<TileGeometry>> {
        if z > self.max_zoom || x >> z != 0 || y >> z != 0 || !self.reaches(z, x, y) {
            return None;
        }
        loop {
            // What the tree has: the tile, or the nearest tile above it that can still be split.
            let found = {
                let nodes = self.lock();
                match nodes.get(&key(z, x, y)) {
                    Some(Node { output: Some(output), .. }) => {
                        return (!output.shapes.is_empty()).then(|| output.clone());
                    }
                    Some(Node { source, .. }) => Found::Source(source.clone()?),
                    None => (1..=z)
                        .find_map(|dz| {
                            let (az, ax, ay) = (z - dz, x >> dz, y >> dz);
                            nodes.get(&key(az, ax, ay)).map(|node| (az, ax, ay, node.source.clone()))
                        })
                        .map_or(Found::Nothing, |(az, ax, ay, source)| match source {
                            Some(source) => Found::Ancestor(az, ax, ay, source),
                            // Split, and the child on the way here had nothing.
                            None => Found::Nothing,
                        }),
                }
            };
            match found {
                Found::Nothing => return None,
                Found::Source(source) => {
                    let output = Arc::new(self.output(&source, z, x, y));
                    let mut nodes = self.lock();
                    let node = nodes.get_mut(&key(z, x, y))?;
                    let output = node.output.get_or_insert(output).clone();
                    return (!output.shapes.is_empty()).then_some(output);
                }
                Found::Ancestor(az, ax, ay, source) => self.drill(az, ax, ay, source, z, x, y),
            }
        }
    }

    /// Whether tile `z/x/y` with its buffer reaches the data's bounding box.
    fn reaches(&self, z: u8, x: u32, y: u32) -> bool {
        let size = 1.0 / f64::from(z).exp2();
        let k = self.buffer * size;
        let (x0, y0) = (f64::from(x) * size, f64::from(y) * size);
        x0 - k <= self.bbox[2]
            && x0 + size + k >= self.bbox[0]
            && y0 - k <= self.bbox[3]
            && y0 + size + k >= self.bbox[1]
    }

    /// Splits the tree from tile `az/ax/ay` (whose shapes are `source`) down towards tile `z/x/y`, and stores the
    /// tiles made on the way.
    #[allow(clippy::too_many_arguments)]
    fn drill(&self, az: u8, ax: u32, ay: u32, source: Arc<[Shape]>, z: u8, x: u32, y: u32) {
        // Each split: the tile's key, its output, and its children.
        let mut splits: Vec<(u64, Arc<TileGeometry>, Children)> = Vec::new();
        let (mut cz, mut cx, mut cy, mut shapes) = (az, ax, ay, source);
        while cz < z {
            let output = Arc::new(self.output(&shapes, cz, cx, cy));
            let children = self.split(&shapes, cz, cx, cy);
            let down = z - cz - 1;
            let next = (cz + 1, x >> down, y >> down);
            let child = children.iter().find(|(id, _)| *id == next).map(|(_, shapes)| shapes.clone());
            splits.push((key(cz, cx, cy), output, children));
            let Some(child) = child else { break };
            (cz, cx, cy, shapes) = (next.0, next.1, next.2, child);
        }
        let mut nodes = self.lock();
        for (parent, output, children) in splits {
            // Another thread may have split this tile meanwhile: its children, the same as these, are in place.
            let Some(node) = nodes.get_mut(&parent).filter(|node| node.source.is_some()) else { continue };
            node.source = None;
            node.output.get_or_insert(output);
            for ((z, x, y), shapes) in children {
                nodes.entry(key(z, x, y)).or_insert(Node { source: Some(shapes), output: None });
            }
        }
    }

    /// The children of tile `z/x/y` whose areas (with their buffers) have some of `shapes`.
    fn split(&self, shapes: &[Shape], z: u8, x: u32, y: u32) -> Children {
        let size = 1.0 / f64::from(z + 1).exp2();
        let k = self.buffer * size;
        let (x0, y0) = (f64::from(2 * x) * size, f64::from(2 * y) * size);
        let mut children = Vec::with_capacity(4);
        let mut column = Vec::new();
        for dx in 0..2 {
            column.clear();
            let left = x0 + f64::from(dx) * size;
            clip(shapes, left - k, left + size + k, 0, &mut column);
            for dy in 0..2 {
                let top = y0 + f64::from(dy) * size;
                let mut child = Vec::new();
                clip(&column, top - k, top + size + k, 1, &mut child);
                if !child.is_empty() {
                    children.push(((z + 1, 2 * x + dx, 2 * y + dy), child.into()));
                }
            }
        }
        children
    }

    /// Simplifies and transforms `shapes` for tile `z/x/y`. The deepest zoom isn't simplified (over-zoomed views
    /// show all of it); above it, parts smaller than the tolerance are dropped, with the holes of dropped exterior
    /// rings.
    fn output(&self, shapes: &[Shape], z: u8, x: u32, y: u32) -> TileGeometry {
        let scale = f64::from(z).exp2();
        let tolerance = if z >= self.max_zoom { 0.0 } else { self.tolerance / (TILE_DP * scale) };
        let sq = tolerance * tolerance;
        let transform = TileTransform::new(z, x, y);
        let transform = |p: &Pt| transform.apply(p.x, p.y);
        let mut out = TileGeometry::default();
        for shape in shapes {
            let parts_start = out.parts.len();
            let mut exterior_kept = false;
            for part in shape.parts.iter() {
                if shape.polygon && !part.exterior && !exterior_kept {
                    continue;
                }
                let small = tolerance > 0.0 && if shape.polygon { part.size < sq } else { part.size < tolerance };
                let start = out.points.len();
                if !small {
                    let last = part.points.len().saturating_sub(1);
                    for (i, p) in part.points.iter().enumerate() {
                        if tolerance == 0.0 || p.importance > sq || i == 0 || i == last {
                            let q = transform(p);
                            if out.points.len() == start || out.points.last() != Some(&q) {
                                out.points.push(q);
                            }
                        }
                    }
                }
                let kept = out.points.len() - start >= if shape.polygon { 4 } else { 2 };
                if part.exterior {
                    exterior_kept = kept;
                }
                if kept {
                    out.parts.push(OutPart { end: out.points.len() as u32, exterior: part.exterior });
                } else {
                    out.points.truncate(start);
                }
            }
            if out.parts.len() > parts_start {
                out.shapes.push(OutShape {
                    feature: shape.feature,
                    polygon: shape.polygon,
                    parts_end: out.parts.len() as u32,
                });
            }
        }
        out
    }
}

/// What a lookup in the tree found.
enum Found {
    /// Neither the tile nor a tile above it has shapes: it's empty.
    Nothing,
    /// The tile, not yet simplified: its source.
    Source(Arc<[Shape]>),
    /// The nearest tile above it that can be split, and its source.
    Ancestor(u8, u32, u32, Arc<[Shape]>),
}

#[cfg(test)]
mod tests {
    use super::super::clip::Part;
    use super::*;

    fn square(x0: f64, y0: f64, size: f64) -> Shape {
        let pts = [[x0, y0], [x0 + size, y0], [x0 + size, y0 + size], [x0, y0 + size], [x0, y0]];
        let points = pts.iter().map(|&[x, y]| Pt { x, y, importance: f64::INFINITY }).collect();
        Shape::new(0, true, vec![Part { points, size: size * size, exterior: true }])
    }

    #[test]
    fn tiles_are_cut_on_demand_and_share_borders() {
        // A square around the middle of the world: all four z1 tiles have a quarter of it.
        let tiler = Tiler::new(&[square(0.25, 0.25, 0.5)], 14, 0.375, 64.0);
        assert_eq!(tiler.node_count(), 1, "only the root until asked");
        let nw = tiler.tile(1, 0, 0).unwrap();
        let se = tiler.tile(1, 1, 1).unwrap();
        assert_eq!(tiler.node_count(), 5, "the root was split into its four children");
        // In tile units: the NW quarter spans 2048..4096 plus the buffer (64 dp = 512 units).
        let (xs, ys): (Vec<i32>, Vec<i32>) = nw.points.iter().map(|&[x, y]| (x, y)).unzip();
        assert_eq!((xs.iter().min(), xs.iter().max()), (Some(&2048), Some(&4608)));
        assert_eq!((ys.iter().min(), ys.iter().max()), (Some(&2048), Some(&4608)));
        let (xs, _): (Vec<i32>, Vec<i32>) = se.points.iter().map(|&[x, y]| (x, y)).unzip();
        assert_eq!((xs.iter().min(), xs.iter().max()), (Some(&-512), Some(&2048)));
        // A deep tile inside the square is cut straight from its nearest ancestor.
        let deep = tiler.tile(10, 400, 400).unwrap();
        assert_eq!(deep.shapes.len(), 1);
        let (xs, _): (Vec<i32>, Vec<i32>) = deep.points.iter().map(|&[x, y]| (x, y)).unzip();
        assert_eq!((xs.iter().min(), xs.iter().max()), (Some(&-512), Some(&4608)), "the whole tile and its buffer");
        // Tiles outside the data, past the maximum zoom or off the grid are empty.
        assert!(tiler.tile(3, 0, 0).is_none());
        assert!(tiler.tile(15, 0, 0).is_none());
        assert!(tiler.tile(1, 2, 0).is_none());
        let again = tiler.tile(1, 0, 0).unwrap();
        assert!(Arc::ptr_eq(&nw, &again), "outputs are kept");
    }

    #[test]
    fn shapes_near_the_antimeridian_show_in_the_neighbouring_world() {
        // A thin square just west of the antimeridian (x close to 1).
        let tiler = Tiler::new(&[square(0.999, 0.4, 0.0005)], 14, 0.0, 128.0);
        let west = tiler.tile(1, 0, 0).unwrap();
        let x_max = west.points.iter().map(|p| p[0]).max().unwrap();
        assert!(x_max < 0, "in tile 1/0/0's western buffer: {:?}", west.points);
        let east = tiler.tile(1, 1, 0).unwrap();
        assert!(east.points.iter().all(|p| p[0] > 4000 && p[0] <= 4096));
    }

    #[test]
    fn small_parts_are_dropped_until_the_deepest_zoom() {
        // A square 1/2^14 of the world wide: smaller than the tolerance squared at z2 and z3 (3.4e-8 and 8.4e-9, in
        // projected units), and 4 tile units wide at the maximum zoom, z4, which isn't simplified.
        let tiny = square(0.5, 0.5, 1.0 / f64::from(1 << 14));
        let tiler = Tiler::new(&[tiny], 4, 0.375, 64.0);
        assert!(tiler.tile(2, 2, 2).is_none(), "dropped when simplified");
        assert!(tiler.tile(3, 4, 4).is_none());
        let deepest = tiler.tile(4, 8, 8).unwrap();
        assert_eq!(deepest.points, [[0, 0], [4, 0], [4, 4], [0, 4], [0, 0]]);
    }

    #[test]
    fn iterating_the_output() {
        let tiler = Tiler::new(&[square(0.1, 0.1, 0.2), square(0.6, 0.6, 0.1)], 14, 0.0, 0.0);
        let root = tiler.tile(0, 0, 0).unwrap();
        assert_eq!(root.shapes.len(), 2);
        let parts = |i: usize| root.parts(i).map(|(p, e)| (p.to_vec(), e)).collect::<Vec<_>>();
        assert_eq!(parts(0), [(vec![[410, 410], [1229, 410], [1229, 1229], [410, 1229], [410, 410]], true)]);
        assert_eq!(parts(1), [(vec![[2458, 2458], [2867, 2458], [2867, 2867], [2458, 2867], [2458, 2458]], true)]);
    }

    #[test]
    fn many_threads_cut_the_same_tiles() {
        let shapes: Vec<Shape> =
            (0..50).map(|i| square(0.3 + f64::from(i) * 0.001, 0.3 + f64::from(i) * 0.002, 0.01)).collect();
        let tiler = Arc::new(Tiler::new(&shapes, 14, 0.375, 64.0));
        let serial = Tiler::new(&shapes, 14, 0.375, 64.0);
        let wanted: Vec<(u8, u32, u32)> =
            (0..=10u8).map(|z| (z, (0.31 * f64::from(z).exp2()) as u32, (0.33 * f64::from(z).exp2()) as u32)).collect();
        let threads: Vec<_> = (0..4)
            .map(|_| {
                let tiler = tiler.clone();
                let wanted = wanted.clone();
                std::thread::spawn(move || {
                    wanted.iter().rev().map(|&(z, x, y)| tiler.tile(z, x, y)).collect::<Vec<_>>()
                })
            })
            .collect();
        for thread in threads {
            let tiles = thread.join().unwrap();
            for (tile, &(z, x, y)) in tiles.iter().zip(wanted.iter().rev()) {
                assert_eq!(tile.as_deref(), serial.tile(z, x, y).as_deref(), "{z}/{x}/{y}");
            }
        }
    }
}

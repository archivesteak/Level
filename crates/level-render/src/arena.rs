//! Where tile geometry lives on the GPU: a few large vertex and index buffers ("pages") shared by every tile, so a
//! frame draws tile after tile with bare draw calls and no buffer or bind-group changes in between.
//!
//! Each [`MeshKind`] (a vertex format) has its own pages, so a page's vertex buffer has one stride and binds to the
//! pipelines of that kind.
//!
//! Getting a tile onto the GPU takes two steps:
//!
//! 1. **Prepare** ([`GeometryAllocator::prepare`], on a worker): reserve space in a page and rebase the tile's
//!    indices to it, in place (GLES 3.0 can't offset indices at draw time). This is the CPU work, done off the GPU
//!    thread.
//! 2. **Upload** ([`GeometryArena::upload`], on the GPU thread): copy the prepared bytes into the page.
//!
//! The space is freed when the [`TileMesh`] (or a [`PreparedMesh`] that never got uploaded) is dropped.

use std::fmt;
use std::ops::Range;
use std::sync::Arc;

use bytemuck::Pod;
use level_geometry::LineVertex;
use level_geometry::vertex::{CirclePaintVertex, CircleVertex, FillPaintVertex, LinePaintVertex};
use parking_lot::Mutex;

use crate::context::GpuContext;

/// Vertex bytes per page: 1 MiB, whatever the kind (so 256 Ki fill vertices, or 29 Ki paint-line vertices). Every kind
/// in use needs pages of its own, and the room tiles leave in them is memory spent, so pages stay small: a few MB
/// all told when the map holds little. A tile bigger than a page gets a page of its own size.
const PAGE_VERTEX_BYTES: u32 = 1 << 20;

/// What a mesh's vertices are: this decides their stride, their pages and the pipelines that draw them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum MeshKind {
    /// Fill positions, `[i16; 2]` in tile units: 4 bytes. Paint comes from the layer's uniforms.
    Fill,
    /// Fills with per-feature paint: [`FillPaintVertex`], 16 bytes.
    FillPaint,
    /// Lines: [`LineVertex`], 12 bytes. Paint comes from the layer's uniforms.
    Line,
    /// Lines with per-feature paint: [`LinePaintVertex`], 36 bytes.
    LinePaint,
    /// Circles: [`CircleVertex`], 8 bytes. Paint comes from the layer's uniforms.
    Circle,
    /// Circles with per-feature paint: [`CirclePaintVertex`], 68 bytes.
    CirclePaint,
}

impl MeshKind {
    /// Every kind.
    pub const ALL: [MeshKind; 6] = [
        MeshKind::Fill,
        MeshKind::FillPaint,
        MeshKind::Line,
        MeshKind::LinePaint,
        MeshKind::Circle,
        MeshKind::CirclePaint,
    ];

    /// Bytes per vertex: the vertex buffer stride.
    pub const fn vertex_bytes(self) -> u32 {
        match self {
            MeshKind::Fill => size_of::<[i16; 2]>() as u32,
            MeshKind::FillPaint => size_of::<FillPaintVertex>() as u32,
            MeshKind::Line => size_of::<LineVertex>() as u32,
            MeshKind::LinePaint => size_of::<LinePaintVertex>() as u32,
            MeshKind::Circle => size_of::<CircleVertex>() as u32,
            MeshKind::CirclePaint => size_of::<CirclePaintVertex>() as u32,
        }
    }

    /// Whether fill layers draw it.
    pub const fn is_fill(self) -> bool {
        matches!(self, MeshKind::Fill | MeshKind::FillPaint)
    }

    /// Whether line layers (and fill outlines) draw it.
    pub const fn is_line(self) -> bool {
        matches!(self, MeshKind::Line | MeshKind::LinePaint)
    }

    /// Whether circle layers draw it.
    pub const fn is_circle(self) -> bool {
        matches!(self, MeshKind::Circle | MeshKind::CirclePaint)
    }

    /// Vertices in a page of this kind.
    const fn page_vertices(self) -> u32 {
        PAGE_VERTEX_BYTES / self.vertex_bytes()
    }

    /// Indices in a page of this kind: as many per vertex as its meshes use, so a page's vertex and index room run
    /// out together. Fills use about 2.8 per vertex (triangulated polygons); lines about 2.15 (a quad per segment,
    /// and fans at round joins and caps), both measured on OpenFreeMap tiles over Seattle and Portland; circles are
    /// quads (1.5). Pages get 3, 2.25 and 1.5.
    const fn page_indices(self) -> u32 {
        let quarters = match self {
            MeshKind::Fill | MeshKind::FillPaint => 12,
            MeshKind::Line | MeshKind::LinePaint => 9,
            MeshKind::Circle | MeshKind::CirclePaint => 6,
        };
        self.page_vertices() / 4 * quarters
    }
}

/// First-fit allocator over `0..capacity`, with free ranges kept sorted and coalesced.
#[derive(Debug)]
struct Ranges {
    free: Vec<Range<u32>>,
}

impl Ranges {
    fn new(capacity: u32) -> Self {
        // One free range covering everything.
        let whole: Range<u32> = 0..capacity;
        Self { free: Vec::from([whole]) }
    }

    /// Takes `len` from the smallest free range that holds it (the first of those), so big ranges stay whole for
    /// big meshes.
    fn alloc(&mut self, len: u32) -> Option<Range<u32>> {
        let (i, _) =
            self.free.iter().enumerate().filter(|(_, r)| r.len() as u32 >= len).min_by_key(|(_, r)| r.len())?;
        let start = self.free[i].start;
        self.free[i].start += len;
        if self.free[i].is_empty() {
            self.free.remove(i);
        }
        Some(start..start + len)
    }

    fn free(&mut self, range: Range<u32>) {
        if range.is_empty() {
            return;
        }
        let i = self.free.partition_point(|r| r.start < range.start);
        self.free.insert(i, range);
        // Merge with the next, then the previous neighbour.
        if i + 1 < self.free.len() && self.free[i].end == self.free[i + 1].start {
            self.free[i].end = self.free[i + 1].end;
            self.free.remove(i + 1);
        }
        if i > 0 && self.free[i - 1].end == self.free[i].start {
            self.free[i - 1].end = self.free[i].end;
            self.free.remove(i);
        }
    }

    fn is_unused(&self, capacity: u32) -> bool {
        self.free.len() == 1 && self.free[0] == (0..capacity)
    }

    fn fits(&self, len: u32) -> bool {
        self.free.iter().any(|r| r.len() as u32 >= len)
    }

    fn free_len(&self) -> u64 {
        self.free.iter().map(|r| r.len() as u64).sum()
    }
}

#[derive(Debug)]
struct Page {
    kind: MeshKind,
    vertex_capacity: u32,
    index_capacity: u32,
    vertices: Ranges,
    indices: Ranges,
}

impl Page {
    fn free_bytes(&self) -> u64 {
        self.vertices.free_len() * u64::from(self.kind.vertex_bytes()) + self.indices.free_len() * 4
    }
}

#[derive(Debug, Default)]
struct State {
    /// Pages of every kind; a page's number is its index here.
    pages: Vec<Page>,
    used_bytes: u64,
}

/// Reserves space for tile geometry. Cheap to clone; safe to use from any thread.
#[derive(Clone, Default)]
pub struct GeometryAllocator(Arc<Mutex<State>>);

impl fmt::Debug for GeometryAllocator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = self.0.lock();
        f.debug_struct("GeometryAllocator")
            .field("pages", &state.pages.len())
            .field("used_bytes", &state.used_bytes)
            .finish()
    }
}

/// A reservation in one page. Freed on drop.
struct Allocation {
    state: Arc<Mutex<State>>,
    kind: MeshKind,
    page: u32,
    vertices: Range<u32>,
    indices: Range<u32>,
}

impl Allocation {
    fn bytes(&self) -> u64 {
        bytes(self.kind, &self.vertices, &self.indices)
    }
}

impl Drop for Allocation {
    fn drop(&mut self) {
        let bytes = self.bytes();
        let mut state = self.state.lock();
        state.used_bytes -= bytes;
        let page = &mut state.pages[self.page as usize];
        page.vertices.free(self.vertices.clone());
        page.indices.free(self.indices.clone());
    }
}

fn bytes(kind: MeshKind, vertices: &Range<u32>, indices: &Range<u32>) -> u64 {
    vertices.len() as u64 * u64::from(kind.vertex_bytes()) + indices.len() as u64 * 4
}

/// Vertex data waiting for upload, whatever its element type, so preparing a mesh never copies it.
trait VertexData: Send + Sync {
    fn bytes(&self) -> &[u8];
}

impl<V: Pod + Send + Sync> VertexData for Vec<V> {
    fn bytes(&self) -> &[u8] {
        bytemuck::cast_slice(self)
    }
}

/// A tile's geometry with space reserved and indices rebased, waiting for [`GeometryArena::upload`].
pub struct PreparedMesh {
    allocation: Allocation,
    vertices: Box<dyn VertexData>,
    indices: Vec<u32>,
}

impl fmt::Debug for PreparedMesh {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PreparedMesh")
            .field("kind", &self.allocation.kind)
            .field("page", &self.allocation.page)
            .field("vertices", &self.allocation.vertices.len())
            .field("indices", &self.indices.len())
            .finish()
    }
}

impl PreparedMesh {
    /// What its vertices are.
    pub fn kind(&self) -> MeshKind {
        self.allocation.kind
    }

    /// Bytes it will take on the GPU.
    pub fn bytes(&self) -> u64 {
        self.allocation.bytes()
    }
}

impl GeometryAllocator {
    /// An allocator with no pages yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// Bytes of geometry currently reserved.
    pub fn used_bytes(&self) -> u64 {
        self.0.lock().used_bytes
    }

    /// Reserves space for a tile's geometry of `kind` and rebases `indices` (relative to `vertices`) to the page, in
    /// place.
    ///
    /// `vertices` are the vertex bytes in `kind`'s format: a `Vec<u8>`, or a `Vec` of the vertex type itself
    /// (`[i16; 2]`, [`FillPaintVertex`], [`LineVertex`], [`LinePaintVertex`], [`CircleVertex`] or
    /// [`CirclePaintVertex`]), which is kept as it is until the upload, without a copy.
    ///
    /// `None` when there are no triangles, when the vertex data isn't a whole number of `kind`'s vertices, or when
    /// the tile has more than `u32::MAX` vertices or indices. Out-of-range indices (a bug upstream) are clamped to
    /// the tile's own vertices, never another tile's.
    pub fn prepare<V: Pod + Send + Sync>(
        &self,
        kind: MeshKind,
        vertices: Vec<V>,
        mut indices: Vec<u32>,
    ) -> Option<PreparedMesh> {
        let stride = kind.vertex_bytes() as usize;
        let vertex_bytes = vertices.len().checked_mul(size_of::<V>())?;
        if vertex_bytes == 0 || indices.is_empty() || !vertex_bytes.is_multiple_of(stride) {
            return None;
        }
        let vertex_count = u32::try_from(vertex_bytes / stride).ok()?;
        let index_count = u32::try_from(indices.len()).ok()?;
        let allocation = self.reserve(kind, vertex_count, index_count);
        let (base, last) = (allocation.vertices.start, vertex_count - 1);
        for index in &mut indices {
            *index = base + (*index).min(last);
        }
        Some(PreparedMesh { allocation, vertices: Box::new(vertices), indices })
    }

    /// [`prepare`](Self::prepare) for [`MeshKind::Fill`].
    pub fn prepare_fill(&self, vertices: Vec<[i16; 2]>, indices: Vec<u32>) -> Option<PreparedMesh> {
        self.prepare(MeshKind::Fill, vertices, indices)
    }

    /// Finds room in a page of `kind`, or adds a page.
    ///
    /// The fullest page with room takes it: new meshes fill the gaps evicted ones left, and the emptiest pages are
    /// left to drain, so they give their buffers back. (Taking the first page with room spread meshes over every
    /// page: a third of the room in the pages went unused, at the tile cache's limit.)
    fn reserve(&self, kind: MeshKind, vertex_count: u32, index_count: u32) -> Allocation {
        let mut state = self.0.lock();
        let fullest = state
            .pages
            .iter()
            .enumerate()
            .filter(|(_, page)| page.kind == kind && page.vertices.fits(vertex_count) && page.indices.fits(index_count))
            .min_by_key(|(_, page)| page.free_bytes())
            .map(|(i, _)| i);
        let found = fullest.and_then(|i| {
            let page = &mut state.pages[i];
            Some((i, page.vertices.alloc(vertex_count)?, page.indices.alloc(index_count)?))
        });
        let (page, vertices, indices) = match found {
            Some(found) => found,
            None => {
                // A new page, at least as big as this tile.
                let vertex_capacity = kind.page_vertices().max(vertex_count);
                let index_capacity = kind.page_indices().max(index_count);
                let mut page = Page {
                    kind,
                    vertex_capacity,
                    index_capacity,
                    vertices: Ranges::new(vertex_capacity),
                    indices: Ranges::new(index_capacity),
                };
                let vertices = page.vertices.alloc(vertex_count).expect("fits a new page");
                let indices = page.indices.alloc(index_count).expect("fits a new page");
                state.pages.push(page);
                (state.pages.len() - 1, vertices, indices)
            }
        };
        state.used_bytes += bytes(kind, &vertices, &indices);
        Allocation { state: self.0.clone(), kind, page: page as u32, vertices, indices }
    }
}

/// A tile's geometry on the GPU. Dropping it frees the space.
pub struct TileMesh {
    allocation: Allocation,
}

impl fmt::Debug for TileMesh {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TileMesh")
            .field("kind", &self.allocation.kind)
            .field("page", &self.allocation.page)
            .field("indices", &self.allocation.indices)
            .finish()
    }
}

impl TileMesh {
    /// What its vertices are.
    pub fn kind(&self) -> MeshKind {
        self.allocation.kind
    }

    /// The page its geometry is in.
    pub fn page(&self) -> u32 {
        self.allocation.page
    }

    /// Where its indices start in the page. Index ranges from the tile's build are relative to this.
    pub fn first_index(&self) -> u32 {
        self.allocation.indices.start
    }

    /// Its number of indices.
    pub fn index_count(&self) -> u32 {
        self.allocation.indices.len() as u32
    }

    /// GPU memory it uses, in bytes.
    pub fn bytes(&self) -> u64 {
        self.allocation.bytes()
    }
}

#[derive(Debug)]
pub(crate) struct PageBuffers {
    pub vertices: wgpu::Buffer,
    pub indices: wgpu::Buffer,
}

/// The GPU side of the pages. Lives on the GPU thread; one per device, shared by every map.
#[derive(Debug)]
pub struct GeometryArena {
    allocator: GeometryAllocator,
    pages: Vec<Option<PageBuffers>>,
}

impl GeometryArena {
    /// The arena holding `allocator`'s reservations.
    pub fn new(allocator: GeometryAllocator) -> Self {
        Self { allocator, pages: Vec::new() }
    }

    /// The allocator workers prepare meshes with.
    pub fn allocator(&self) -> &GeometryAllocator {
        &self.allocator
    }

    /// Copies a prepared mesh into its page, creating the page's buffers on first use.
    pub fn upload(&mut self, ctx: &GpuContext, mesh: PreparedMesh) -> TileMesh {
        let page = mesh.allocation.page as usize;
        let stride = u64::from(mesh.allocation.kind.vertex_bytes());
        if self.pages.len() <= page {
            self.pages.resize_with(page + 1, || None);
        }
        let buffers = self.pages[page].get_or_insert_with(|| {
            let (vertex_capacity, index_capacity) = {
                let state = self.allocator.0.lock();
                (state.pages[page].vertex_capacity, state.pages[page].index_capacity)
            };
            let buffer = |label, size, usage| {
                ctx.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some(label),
                    size,
                    usage: usage | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                })
            };
            PageBuffers {
                vertices: buffer(
                    "level tile vertices",
                    u64::from(vertex_capacity) * stride,
                    wgpu::BufferUsages::VERTEX,
                ),
                indices: buffer("level tile indices", u64::from(index_capacity) * 4, wgpu::BufferUsages::INDEX),
            }
        });
        let a = &mesh.allocation;
        // Every stride is a multiple of 4, as buffer writes require.
        ctx.queue.write_buffer(&buffers.vertices, u64::from(a.vertices.start) * stride, mesh.vertices.bytes());
        ctx.queue.write_buffer(&buffers.indices, u64::from(a.indices.start) * 4, bytemuck::cast_slice(&mesh.indices));
        TileMesh { allocation: mesh.allocation }
    }

    /// Overwrites some of an uploaded mesh's vertices, from its vertex `first` on, with `bytes` (whole vertices of its
    /// format): feature state changes repaint features in place this way. Writes past the mesh are ignored.
    pub fn write_vertices(&self, ctx: &GpuContext, mesh: &TileMesh, first: u32, bytes: &[u8]) {
        let a = &mesh.allocation;
        let stride = a.kind.vertex_bytes() as usize;
        let count = bytes.len() / stride;
        let fits = (first as usize).checked_add(count).is_some_and(|end| end <= a.vertices.len());
        let Some(Some(buffers)) = self.pages.get(a.page as usize) else { return };
        if !fits || !bytes.len().is_multiple_of(stride) || bytes.is_empty() {
            return;
        }
        // Every stride is a multiple of 4, as buffer writes require.
        let offset = (u64::from(a.vertices.start) + u64::from(first)) * stride as u64;
        ctx.queue.write_buffer(&buffers.vertices, offset, bytes);
    }

    /// Releases the buffers of pages left empty (once their tiles are freed), but for `spare` pages of each kind,
    /// kept for the tiles that load next. Each page holds several MB.
    pub fn trim(&mut self, spare: usize) {
        let state = self.allocator.0.lock();
        let mut kept = [0; MeshKind::ALL.len()];
        for (page, buffers) in state.pages.iter().zip(&mut self.pages) {
            let empty = page.vertices.is_unused(page.vertex_capacity) && page.indices.is_unused(page.index_capacity);
            if buffers.is_none() || !empty {
                continue;
            }
            let kept = &mut kept[MeshKind::ALL.iter().position(|&k| k == page.kind).unwrap_or(0)];
            if *kept < spare {
                *kept += 1;
            } else {
                *buffers = None;
            }
        }
    }

    /// Bytes of the GPU buffers the pages hold: at least the geometry in them, at most a page per kind more (and the
    /// spare pages [`trim`](Self::trim) keeps).
    pub fn gpu_bytes(&self) -> u64 {
        let state = self.allocator.0.lock();
        state
            .pages
            .iter()
            .zip(&self.pages)
            .filter(|(_, buffers)| buffers.is_some())
            .map(|(page, _)| {
                u64::from(page.vertex_capacity) * u64::from(page.kind.vertex_bytes())
                    + u64::from(page.index_capacity) * 4
            })
            .sum()
    }

    pub(crate) fn page(&self, page: u32) -> Option<&PageBuffers> {
        self.pages.get(page as usize)?.as_ref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_allocate_and_coalesce() {
        let mut r = Ranges::new(100);
        let a = r.alloc(30).unwrap();
        let b = r.alloc(30).unwrap();
        let c = r.alloc(40).unwrap();
        assert_eq!((a.clone(), b.clone(), c.clone()), (0..30, 30..60, 60..100));
        assert!(r.alloc(1).is_none());
        r.free(b);
        assert!(r.alloc(31).is_none());
        r.free(a);
        assert_eq!(r.alloc(60), Some(0..60));
        r.free(0..60);
        r.free(c);
        assert!(r.is_unused(100));
    }

    #[test]
    fn prepare_rebases_indices_and_frees_on_drop() {
        let allocator = GeometryAllocator::new();
        let first = allocator.prepare_fill(vec![[0, 0], [1, 0], [0, 1]], vec![0, 1, 2]).unwrap();
        let second = allocator.prepare_fill(vec![[5, 5], [6, 5], [5, 6], [6, 6]], vec![0, 1, 2, 2, 1, 9]).unwrap();
        assert_eq!(second.allocation.vertices.start, 3);
        // Rebased, and the out-of-range 9 clamped to the tile's last vertex.
        assert_eq!(second.indices, [3, 4, 5, 5, 4, 6]);
        assert_eq!(allocator.used_bytes(), 7 * 4 + 9 * 4);
        drop(first);
        drop(second);
        assert_eq!(allocator.used_bytes(), 0);
        assert!(allocator.prepare_fill(Vec::new(), Vec::new()).is_none());
    }

    #[test]
    fn freed_space_is_reused() {
        let allocator = GeometryAllocator::new();
        let a = allocator.prepare_fill(vec![[0, 0]; 3], vec![0, 1, 2]).unwrap();
        let b = allocator.prepare_fill(vec![[0, 0]; 3], vec![0, 1, 2]).unwrap();
        drop(a);
        let c = allocator.prepare_fill(vec![[0, 0]; 3], vec![0, 1, 2]).unwrap();
        assert_eq!(c.allocation.vertices, 0..3);
        assert_eq!(b.allocation.page, c.allocation.page);
    }

    #[test]
    fn big_tiles_get_their_own_page() {
        let allocator = GeometryAllocator::new();
        let big = vec![[0i16, 0]; MeshKind::Fill.page_vertices() as usize + 10];
        let mesh = allocator.prepare_fill(big, vec![0, 1, 2]).unwrap();
        let small = allocator.prepare_fill(vec![[0, 0]; 3], vec![0, 1, 2]).unwrap();
        assert_eq!(mesh.allocation.page, 0);
        assert_eq!(small.allocation.page, 1, "the oversized page is full");
    }

    #[test]
    fn meshes_go_to_the_fullest_page_with_room() {
        let allocator = GeometryAllocator::new();
        let page = MeshKind::Fill.page_vertices() as usize;
        let fills = |n: usize| allocator.prepare_fill(vec![[0, 0]; n], vec![0, 1, 2]).unwrap();
        // Page 0 a little over half full; page 1 nine tenths (the second mesh didn't fit beside the first).
        let half = fills(page / 2 + 1);
        let most = fills(page * 9 / 10);
        assert_eq!([half.allocation.page, most.allocation.page], [0, 1]);
        // Both have room for a small mesh: the fuller takes it, and page 0 is left to empty out.
        let small = fills(100);
        assert_eq!(small.allocation.page, 1);
        // In a page, the smallest gap that holds it: with gaps of 10 and 3 vertices, a mesh of 3 takes the 3, and the
        // 10 stays whole.
        let gaps = GeometryAllocator::new();
        let fills = |n: usize| gaps.prepare_fill(vec![[0, 0]; n], vec![0, 1, 2]).unwrap();
        let [a, _b, _c, d, _e] = [10, 3, 10, 3, 10].map(fills);
        assert_eq!(d.allocation.vertices, 23..26);
        drop((a, d));
        assert_eq!(fills(3).allocation.vertices, 23..26);
        assert_eq!(fills(10).allocation.vertices, 0..10);
    }

    #[test]
    fn strides_match_the_vertex_formats() {
        assert_eq!(MeshKind::ALL.map(MeshKind::vertex_bytes), [4, 16, 12, 36, 8, 68]);
        // Each kind is drawn by exactly one kind of layer.
        for kind in MeshKind::ALL {
            assert_eq!(u8::from(kind.is_fill()) + u8::from(kind.is_line()) + u8::from(kind.is_circle()), 1, "{kind:?}");
        }
        // A page of fills: 256 Ki vertices (1 MiB) and 768 Ki indices (3 MiB).
        assert_eq!(MeshKind::Fill.page_vertices(), 1 << 18);
        assert_eq!(MeshKind::Fill.page_indices(), 3 << 18);
        for kind in MeshKind::ALL {
            assert!(kind.vertex_bytes().is_multiple_of(4), "buffer writes need 4-byte multiples");
            assert!(kind.page_vertices() * kind.vertex_bytes() <= PAGE_VERTEX_BYTES);
        }
    }

    #[test]
    fn each_kind_has_its_own_pages() {
        let allocator = GeometryAllocator::new();
        let line = |n: usize| vec![LineVertex::default(); n];
        let fill = allocator.prepare_fill(vec![[0, 0]; 3], vec![0, 1, 2]).unwrap();
        let a = allocator.prepare(MeshKind::Line, line(4), vec![0, 1, 2, 2, 1, 3]).unwrap();
        let b = allocator.prepare(MeshKind::Line, line(3), vec![0, 1, 2]).unwrap();
        let paint = allocator.prepare(MeshKind::LinePaint, vec![LinePaintVertex::default(); 3], vec![0, 1, 2]).unwrap();
        assert_eq!(
            [fill.kind(), a.kind(), b.kind(), paint.kind()],
            [MeshKind::Fill, MeshKind::Line, MeshKind::Line, MeshKind::LinePaint]
        );
        // Lines share a page of their own, after the fill page; paint lines get another.
        assert_eq!([fill.allocation.page, a.allocation.page, b.allocation.page, paint.allocation.page], [0, 1, 1, 2]);
        // Indices are rebased within the line page, which starts empty.
        assert_eq!(b.indices, [4, 5, 6]);
        assert_eq!(allocator.used_bytes(), (3 * 4 + 3 * 4) + (7 * 12 + 9 * 4) + (3 * 36 + 3 * 4));
        drop((fill, a, b, paint));
        assert_eq!(allocator.used_bytes(), 0);
    }

    #[test]
    fn vertices_can_come_as_bytes() {
        let allocator = GeometryAllocator::new();
        let vertices = [
            LineVertex { pos: [1, 2], extrude: [0, 63], side: 1, flags: 0, dist: 0.0 },
            LineVertex { pos: [1, 2], extrude: [0, -63], side: -1, flags: 0, dist: 0.0 },
            LineVertex { pos: [9, 2], extrude: [0, 63], side: 1, flags: 0, dist: 8.0 },
            LineVertex { pos: [9, 2], extrude: [0, -63], side: -1, flags: 0, dist: 8.0 },
        ];
        let bytes: Vec<u8> = bytemuck::cast_slice(&vertices).to_vec();
        let from_bytes = allocator.prepare(MeshKind::Line, bytes.clone(), vec![0, 1, 2, 2, 1, 3]).unwrap();
        let typed = allocator.prepare(MeshKind::Line, vertices.to_vec(), vec![0, 1, 2, 2, 1, 3]).unwrap();
        assert_eq!(from_bytes.vertices.bytes(), typed.vertices.bytes());
        assert_eq!(from_bytes.allocation.vertices.len(), 4);
        // Not a whole number of vertices of the kind (48 bytes are 1⅓ paint-line vertices): refused rather than drawn
        // from misaligned data.
        assert!(allocator.prepare(MeshKind::Line, bytes[..47].to_vec(), vec![0, 1, 2]).is_none());
        assert!(allocator.prepare(MeshKind::LinePaint, bytes, vec![0, 1, 2]).is_none());
        assert!(allocator.prepare(MeshKind::Line, Vec::<u8>::new(), vec![0, 1, 2]).is_none());
        assert!(allocator.prepare(MeshKind::Line, vertices.to_vec(), Vec::new()).is_none());
    }

    #[test]
    fn big_meshes_of_wide_kinds_get_their_own_page() {
        let allocator = GeometryAllocator::new();
        let capacity = MeshKind::LinePaint.page_vertices() as usize;
        // 1 MiB of 36-byte vertices.
        assert_eq!(capacity, (1 << 20) / 36);
        let full = allocator.prepare(MeshKind::LinePaint, vec![LinePaintVertex::default(); capacity], vec![0]).unwrap();
        let big =
            allocator.prepare(MeshKind::LinePaint, vec![LinePaintVertex::default(); capacity + 1], vec![0]).unwrap();
        let small = allocator.prepare(MeshKind::LinePaint, vec![LinePaintVertex::default(); 1], vec![0]).unwrap();
        assert_eq!([full.allocation.page, big.allocation.page, small.allocation.page], [0, 1, 2]);
        assert_eq!(allocator.0.lock().pages[1].vertex_capacity, capacity as u32 + 1);
    }
}

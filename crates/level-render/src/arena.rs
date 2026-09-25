//! Where tile geometry lives on the GPU: a few large vertex and index buffers ("pages") shared by every tile, so a
//! frame draws tile after tile with bare draw calls and no buffer or bind-group changes in between.
//!
//! Getting a tile onto the GPU takes two steps:
//!
//! 1. **Prepare** ([`GeometryAllocator::prepare_fill`], on a worker): reserve space in a page and rebase the tile's
//!    indices to it, in place (GLES 3.0 can't offset indices at draw time). This is the CPU work, done off the GPU
//!    thread.
//! 2. **Upload** ([`GeometryArena::upload`], on the GPU thread): copy the prepared bytes into the page.
//!
//! The space is freed when the [`TileMesh`] (or a [`PreparedMesh`] that never got uploaded) is dropped.

use std::fmt;
use std::ops::Range;
use std::sync::Arc;

use parking_lot::Mutex;

use crate::context::GpuContext;

/// Vertices per page: 4 MiB of `i16 × 2` positions.
const PAGE_VERTICES: u32 = 1 << 20;
/// Indices per page: 8 MiB of `u32`.
const PAGE_INDICES: u32 = 1 << 21;
/// Bytes per fill vertex.
const VERTEX_BYTES: u64 = 4;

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

    fn alloc(&mut self, len: u32) -> Option<Range<u32>> {
        let i = self.free.iter().position(|r| r.len() as u32 >= len)?;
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
}

#[derive(Debug)]
struct Page {
    vertex_capacity: u32,
    index_capacity: u32,
    vertices: Ranges,
    indices: Ranges,
}

#[derive(Debug, Default)]
struct State {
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
    page: u32,
    vertices: Range<u32>,
    indices: Range<u32>,
}

impl Drop for Allocation {
    fn drop(&mut self) {
        let mut state = self.state.lock();
        state.used_bytes -= bytes(&self.vertices, &self.indices);
        let page = &mut state.pages[self.page as usize];
        page.vertices.free(self.vertices.clone());
        page.indices.free(self.indices.clone());
    }
}

fn bytes(vertices: &Range<u32>, indices: &Range<u32>) -> u64 {
    vertices.len() as u64 * VERTEX_BYTES + indices.len() as u64 * 4
}

/// A tile's geometry with space reserved and indices rebased, waiting for [`GeometryArena::upload`].
pub struct PreparedMesh {
    allocation: Allocation,
    vertices: Vec<[i16; 2]>,
    indices: Vec<u32>,
}

impl fmt::Debug for PreparedMesh {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PreparedMesh")
            .field("page", &self.allocation.page)
            .field("vertices", &self.vertices.len())
            .field("indices", &self.indices.len())
            .finish()
    }
}

impl PreparedMesh {
    /// Bytes it will take on the GPU.
    pub fn bytes(&self) -> u64 {
        bytes(&self.allocation.vertices, &self.allocation.indices)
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

    /// Reserves space for a tile's fill geometry and rebases `indices` (relative to `vertices`) to the page, in
    /// place. `None` when there are no triangles or the tile has more than `u32::MAX` vertices or indices.
    pub fn prepare_fill(&self, vertices: Vec<[i16; 2]>, mut indices: Vec<u32>) -> Option<PreparedMesh> {
        if vertices.is_empty() || indices.is_empty() {
            return None;
        }
        let vertex_count = u32::try_from(vertices.len()).ok()?;
        let index_count = u32::try_from(indices.len()).ok()?;
        let allocation = {
            let mut state = self.0.lock();
            let found = state.pages.iter_mut().enumerate().find_map(|(i, page)| {
                let vertices = page.vertices.alloc(vertex_count)?;
                match page.indices.alloc(index_count) {
                    Some(indices) => Some((i, vertices, indices)),
                    None => {
                        page.vertices.free(vertices);
                        None
                    }
                }
            });
            let (page, vertex_range, index_range) = match found {
                Some(found) => found,
                None => {
                    // A new page, at least as big as this tile.
                    let vertex_capacity = PAGE_VERTICES.max(vertex_count);
                    let index_capacity = PAGE_INDICES.max(index_count);
                    let mut page = Page {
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
            state.used_bytes += bytes(&vertex_range, &index_range);
            Allocation { state: self.0.clone(), page: page as u32, vertices: vertex_range, indices: index_range }
        };
        // Out-of-range indices (a bug upstream) are clamped to the tile's own vertices, never another tile's.
        let (base, last) = (allocation.vertices.start, vertex_count - 1);
        for index in &mut indices {
            *index = base + (*index).min(last);
        }
        Some(PreparedMesh { allocation, vertices, indices })
    }
}

/// A tile's geometry on the GPU. Dropping it frees the space.
pub struct TileMesh {
    allocation: Allocation,
}

impl fmt::Debug for TileMesh {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TileMesh")
            .field("page", &self.allocation.page)
            .field("indices", &self.allocation.indices)
            .finish()
    }
}

impl TileMesh {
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
        bytes(&self.allocation.vertices, &self.allocation.indices)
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
                    u64::from(vertex_capacity) * VERTEX_BYTES,
                    wgpu::BufferUsages::VERTEX,
                ),
                indices: buffer("level tile indices", u64::from(index_capacity) * 4, wgpu::BufferUsages::INDEX),
            }
        });
        let a = &mesh.allocation;
        ctx.queue.write_buffer(
            &buffers.vertices,
            u64::from(a.vertices.start) * VERTEX_BYTES,
            bytemuck::cast_slice(&mesh.vertices),
        );
        ctx.queue.write_buffer(&buffers.indices, u64::from(a.indices.start) * 4, bytemuck::cast_slice(&mesh.indices));
        TileMesh { allocation: mesh.allocation }
    }

    /// Releases the buffers of pages that are empty (after tiles were evicted).
    pub fn trim(&mut self) {
        let state = self.allocator.0.lock();
        for (page, buffers) in state.pages.iter().zip(&mut self.pages) {
            if page.vertices.is_unused(page.vertex_capacity) && page.indices.is_unused(page.index_capacity) {
                *buffers = None;
            }
        }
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
        let big = vec![[0i16, 0]; PAGE_VERTICES as usize + 10];
        let mesh = allocator.prepare_fill(big, vec![0, 1, 2]).unwrap();
        let small = allocator.prepare_fill(vec![[0, 0]; 3], vec![0, 1, 2]).unwrap();
        assert_eq!(mesh.allocation.page, 0);
        assert_eq!(small.allocation.page, 1, "the oversized page is full");
    }
}

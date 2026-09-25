//! Level's wgpu renderer: GPU context, render targets, tile geometry storage, pipelines, WGSL shaders, atlases and
//! snapshots.

pub mod arena;
pub mod context;
pub mod map;
pub mod target;

pub use arena::{GeometryAllocator, GeometryArena, PreparedMesh, TileMesh};
pub use context::{BackendChoice, COLOR_FORMAT, DEPTH_FORMAT, GpuCaps, GpuContext, GpuError, GpuOptions};
pub use map::{Frame, FrameTile, LayerDraw, MAX_FRAME_TILES, MapRenderer, Pipelines, TILE_EXTENT, TileDraw};
pub use target::{Acquired, FrameViews, Image, OffscreenTarget, SurfaceFrame, SurfaceTarget};

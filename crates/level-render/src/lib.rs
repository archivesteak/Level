//! Level's wgpu renderer: GPU context, render targets, tile geometry storage, pipelines, WGSL shaders, atlases and
//! snapshots.

pub mod arena;
pub mod context;
pub mod denylist;
pub mod map;
mod pipeline_cache;
pub mod puck;
pub mod symbols;
pub mod target;

pub use arena::{GeometryAllocator, GeometryArena, MeshKind, PreparedMesh, TileMesh};
pub use context::{
    BackendChoice, COLOR_FORMAT, DEPTH_FORMAT, FirstInstance, GpuCaps, GpuContext, GpuError, GpuOptions, TileIndex,
};
pub use map::{
    CirclePaint, CircleShadow, Dash, FillPaint, Frame, FrameTile, LayerDraw, LinePaint, MAX_FRAME_TILES,
    MAX_PALETTE_COLORS, MapRenderer, Pipelines, TILE_EXTENT, TileDraw,
};
pub use pipeline_cache::PipelineCacheSave;
pub use puck::{PuckPart, PuckShape};
pub use symbols::{
    AtlasPage, BoxInstance, PageWrite, PageWriteError, QuadBatch, QuadInstance, SymbolAtlases, SymbolCut, SymbolFrame,
};
pub use target::{Acquired, FrameViews, Image, OffscreenTarget, SurfaceFrame, SurfaceTarget, TextureTarget};

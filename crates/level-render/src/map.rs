//! Drawing a map frame (docs/PLAN.md §4.9).
//!
//! The runtime describes a frame as plain data ([`Frame`]) and [`MapRenderer`] encodes it into one render pass:
//!
//! 1. **Clip prepass**: one instanced draw writes each tile's clip depth over its square. Within a clip group
//!    (one source), finer tiles are nearer, so where a fallback tile and a finer tile overlap, the finer one wins.
//! 2. **Layers**, bottom to top. Each tile's part of a layer is one bare draw: its index range in the shared
//!    [`GeometryArena`], with the tile's index in the frame as the instance index. The shader reads the tile's
//!    placement and clip depth from the frame's tile table and draws with depth test `Equal`, so a tile's geometry
//!    (which overhangs its square by the MVT buffer) lands only where that tile won the prepass.
//!
//! Nothing changes between a layer's draws but the index range: no buffers, bind groups or stencil references. This
//! is what keeps encoding cheap (measured in `examples/draw_bench.rs`).
//!
//! **Clip depth.** Tile `i` of a group (coarsest first, from 1) gets the Depth16Unorm step `CLIP_BASE − i`, placed a
//! quarter step above the step value. Whether the GPU rounds or truncates when converting to 16 bits, and whatever
//! rounding the perspective divide adds when pitched, the stored value is that step exactly, so `Equal` is exact.

use std::num::NonZeroU64;
use std::ops::Range;
use std::sync::Arc;

use bytemuck::{Pod, Zeroable};

use crate::arena::{GeometryArena, TileMesh};
use crate::context::{DEPTH_FORMAT, GpuContext};
use crate::target::FrameViews;

/// Tile geometry is in tile units with this extent (MVT's default). Other extents are rescaled at build time.
pub const TILE_EXTENT: u32 = 4096;

/// At most this many tiles per frame: the size of the shader's tile table (16 KiB, the GLES 3.0 uniform limit).
pub const MAX_FRAME_TILES: usize = 1024;

/// The depth step of clip id 0; clip id `i` uses `CLIP_BASE - i`, so finer tiles (higher ids) are nearer.
const CLIP_BASE: u32 = 2048;

/// The clip depth for clip id `id` (1-based).
fn clip_depth(id: u32) -> f32 {
    ((CLIP_BASE - id) as f32 + 0.25) / 65535.0
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
struct Globals {
    world: [[f32; 4]; 4],
    pixel_ratio: f32,
    _pad: [f32; 3],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
struct FillPaint {
    color: [f32; 4],
}

/// Tile table: one `vec4` per frame tile (origin xy, px per unit, clip depth).
const TABLE_BYTES: u64 = (MAX_FRAME_TILES * 16) as u64;

const FILL_VERTEX_LAYOUT: wgpu::VertexBufferLayout<'static> = wgpu::VertexBufferLayout {
    array_stride: 4,
    step_mode: wgpu::VertexStepMode::Vertex,
    attributes: &[wgpu::VertexAttribute { format: wgpu::VertexFormat::Sint16x2, offset: 0, shader_location: 0 }],
};

/// Pipelines and layouts for one colour format. Shared by every map drawing to that format.
#[derive(Debug)]
pub struct Pipelines {
    format: wgpu::TextureFormat,
    frame_layout: wgpu::BindGroupLayout,
    paint_layout: wgpu::BindGroupLayout,
    clip: wgpu::RenderPipeline,
    clear_depth: wgpu::RenderPipeline,
    fill: wgpu::RenderPipeline,
}

fn uniform_entry(binding: u32, size: u64, dynamic: bool) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: dynamic,
            min_binding_size: NonZeroU64::new(size),
        },
        count: None,
    }
}

fn depth(write: bool, compare: wgpu::CompareFunction) -> wgpu::DepthStencilState {
    wgpu::DepthStencilState {
        format: DEPTH_FORMAT,
        depth_write_enabled: Some(write),
        depth_compare: Some(compare),
        stencil: wgpu::StencilState::default(),
        bias: wgpu::DepthBiasState::default(),
    }
}

impl Pipelines {
    /// Creates the pipelines for render targets of `format` (a non-sRGB 8-bit format).
    pub fn new(ctx: &GpuContext, format: wgpu::TextureFormat) -> Self {
        let device = &ctx.device;
        let shader = device.create_shader_module(wgpu::include_wgsl!("shaders/tile.wgsl"));
        let frame_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("level frame"),
            entries: &[uniform_entry(0, size_of::<Globals>() as u64, false), uniform_entry(1, TABLE_BYTES, false)],
        });
        let paint_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("level fill paint"),
            entries: &[uniform_entry(0, size_of::<FillPaint>() as u64, true)],
        });
        // One layout for every pipeline, so bind groups stay bound across pipeline switches.
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("level map"),
            bind_group_layouts: &[Some(&frame_layout), Some(&paint_layout)],
            immediate_size: 0,
        });
        let multisample =
            wgpu::MultisampleState { count: ctx.caps.sample_count, mask: !0, alpha_to_coverage_enabled: false };
        let no_color = [Some(wgpu::ColorTargetState { format, blend: None, write_mask: wgpu::ColorWrites::empty() })];
        let pipeline = |label, vs, fs, buffers: &[Option<wgpu::VertexBufferLayout>], depth_state, targets| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some(vs),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    buffers,
                },
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: Some(depth_state),
                multisample,
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some(fs),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    targets,
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        // The nearest (finest) tile's depth stays.
        let clip =
            pipeline("level clip", "vs_clip", "fs_none", &[], depth(true, wgpu::CompareFunction::Less), &no_color[..]);
        let clear_depth = pipeline(
            "level clear depth",
            "vs_clear",
            "fs_none",
            &[],
            depth(true, wgpu::CompareFunction::Always),
            &no_color[..],
        );
        let fill_target = [Some(wgpu::ColorTargetState {
            format,
            blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
            write_mask: wgpu::ColorWrites::ALL,
        })];
        let fill = pipeline(
            "level fill",
            "vs_fill",
            "fs_fill",
            &[Some(FILL_VERTEX_LAYOUT)],
            depth(false, wgpu::CompareFunction::Equal),
            &fill_target[..],
        );
        Self { format, frame_layout, paint_layout, clip, clear_depth, fill }
    }

    /// The colour format these pipelines draw to.
    pub fn format(&self) -> wgpu::TextureFormat {
        self.format
    }
}

/// One tile in a frame.
#[derive(Clone, Copy, Debug)]
pub struct FrameTile<'a> {
    /// Where the tile's origin is, in world px relative to the camera centre (`Transform::tile_offset`).
    pub offset: [f32; 2],
    /// Logical px per tile unit at the camera zoom (`Transform::pixels_per_tile_unit`).
    pub px_per_unit: f32,
    /// The tile's geometry, if it has any.
    pub mesh: Option<&'a TileMesh>,
}

/// A range of one tile's indices to draw.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TileDraw {
    /// Index into [`Frame::tiles`].
    pub tile: u32,
    /// The range, relative to the start of the tile's mesh (as the tile build returns it).
    pub indices: Range<u32>,
}

/// One style layer's draws in a frame.
#[derive(Clone, Debug, PartialEq)]
pub enum LayerDraw {
    /// A fill layer: solid colour, clipped per tile.
    Fill {
        /// The clip group (index into [`Frame::groups`]) its tiles belong to.
        group: u32,
        /// Gamma-space colour with straight (not premultiplied) alpha, 0–1.
        color: [f32; 4],
        /// The parts of tiles to fill.
        draws: Vec<TileDraw>,
    },
}

/// Everything needed to draw one frame of a map.
#[derive(Clone, Debug)]
pub struct Frame<'a> {
    /// Background colour (gamma space, straight alpha).
    pub clear: [f32; 4],
    /// Physical px per logical px.
    pub pixel_ratio: f32,
    /// World px relative to the camera centre → clip space (`Transform::world_matrix`).
    pub world: [[f32; 4]; 4],
    /// The tiles, at most [`MAX_FRAME_TILES`] (extra tiles are ignored).
    pub tiles: &'a [FrameTile<'a>],
    /// Clip groups: ranges of `tiles` clipped together, one per source. Within a group, tiles go coarsest first:
    /// where tiles overlap, the later one wins. The depth buffer is rebuilt whenever the next layer draws from
    /// another group.
    pub groups: &'a [Range<u32>],
    /// The style's layers, bottom to top.
    pub layers: &'a [LayerDraw],
}

/// Per-map drawing state: the frame's uniforms and the scratch lists draws are sorted in.
///
/// Each map owns one, so maps can be encoded back to back before a single submit.
#[derive(Debug)]
pub struct MapRenderer {
    pipelines: Arc<Pipelines>,
    globals: wgpu::Buffer,
    table: wgpu::Buffer,
    frame_group: wgpu::BindGroup,
    paint: Option<(wgpu::Buffer, wgpu::BindGroup)>,
    paint_stride: u64,
    table_staging: Vec<[f32; 4]>,
    paint_staging: Vec<u8>,
    /// This layer's draws: (page, first index, end index, frame tile).
    draws: Vec<(u32, u32, u32, u32)>,
}

impl MapRenderer {
    /// Creates a renderer drawing with `pipelines`.
    pub fn new(ctx: &GpuContext, pipelines: Arc<Pipelines>) -> Self {
        let buffer = |label, size| {
            ctx.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        };
        let globals = buffer("level globals", size_of::<Globals>() as u64);
        let table = buffer("level tile table", TABLE_BYTES);
        let frame_group = ctx.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("level frame"),
            layout: &pipelines.frame_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: globals.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: table.as_entire_binding() },
            ],
        });
        Self {
            pipelines,
            globals,
            table,
            frame_group,
            paint: None,
            paint_stride: u64::from(ctx.caps.uniform_offset_alignment.max(16)),
            table_staging: Vec::new(),
            paint_staging: Vec::new(),
            draws: Vec::new(),
        }
    }

    /// The pipelines in use (their format must match the target's).
    pub fn pipelines(&self) -> &Arc<Pipelines> {
        &self.pipelines
    }

    /// Makes sure the paint buffer holds `bytes`, growing it geometrically.
    fn ensure_paint(&mut self, ctx: &GpuContext, bytes: u64) {
        let needed = bytes.max(self.paint_stride);
        if self.paint.as_ref().is_some_and(|(buffer, _)| buffer.size() >= needed) {
            return;
        }
        let buffer = ctx.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("level layer paint"),
            size: needed.next_power_of_two().max(4096),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let group = ctx.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("level layer paint"),
            layout: &self.pipelines.paint_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: &buffer,
                    offset: 0,
                    size: NonZeroU64::new(size_of::<FillPaint>() as u64),
                }),
            }],
        });
        self.paint = Some((buffer, group));
    }

    /// Writes the frame's uniforms: globals, the tile table and each layer's paint.
    fn write_uniforms(&mut self, ctx: &GpuContext, frame: &Frame, groups: &[Range<u32>], tile_count: u32) {
        self.table_staging.clear();
        self.table_staging
            .extend(frame.tiles[..tile_count as usize].iter().map(|t| [t.offset[0], t.offset[1], t.px_per_unit, 1.0]));
        for group in groups {
            for (i, tile) in group.clone().enumerate() {
                self.table_staging[tile as usize][3] = clip_depth(i as u32 + 1);
            }
        }
        let globals = Globals { world: frame.world, pixel_ratio: frame.pixel_ratio, _pad: [0.0; 3] };
        ctx.queue.write_buffer(&self.globals, 0, bytemuck::bytes_of(&globals));
        if !self.table_staging.is_empty() {
            ctx.queue.write_buffer(&self.table, 0, bytemuck::cast_slice(&self.table_staging));
        }

        self.paint_staging.clear();
        for layer in frame.layers {
            match layer {
                LayerDraw::Fill { color: [r, g, b, a], .. } => {
                    let paint = FillPaint { color: [r * a, g * a, b * a, *a] };
                    self.paint_staging.extend_from_slice(bytemuck::bytes_of(&paint));
                }
            }
            self.paint_staging.resize(self.paint_staging.len().next_multiple_of(self.paint_stride as usize), 0);
        }
        self.ensure_paint(ctx, self.paint_staging.len() as u64);
        if !self.paint_staging.is_empty() {
            let (buffer, _) = self.paint.as_ref().expect("ensured above");
            ctx.queue.write_buffer(buffer, 0, &self.paint_staging);
        }
    }

    /// Encodes `frame` into one render pass on `views`, drawing geometry from `arena`. Submit `encoder` before
    /// encoding this map's next frame.
    pub fn render(
        &mut self,
        ctx: &GpuContext,
        arena: &GeometryArena,
        encoder: &mut wgpu::CommandEncoder,
        views: &FrameViews,
        frame: &Frame,
    ) {
        let tile_count = frame.tiles.len().min(MAX_FRAME_TILES) as u32;
        let groups: Vec<Range<u32>> = frame
            .groups
            .iter()
            .map(|g| {
                let start = g.start.min(tile_count);
                start..g.end.clamp(start, tile_count)
            })
            .collect();
        self.write_uniforms(ctx, frame, &groups, tile_count);

        let Self { pipelines, frame_group, paint, paint_stride, draws: scratch, .. } = self;
        let (_, paint_group) = paint.as_ref().expect("ensured by write_uniforms");
        let [r, g, b, a] = frame.clear.map(f64::from);
        let mut pass = views.begin_pass(encoder, wgpu::Color { r: r * a, g: g * a, b: b * a, a });
        pass.set_bind_group(0, &*frame_group, &[]);
        pass.set_bind_group(1, paint_group, &[0]);
        let mut clipped_group: Option<u32> = None;
        let mut bound_page: Option<u32> = None;

        for (layer_index, layer) in frame.layers.iter().enumerate() {
            match layer {
                LayerDraw::Fill { group, draws, .. } => {
                    let Some(tiles) = groups.get(*group as usize) else { continue };
                    // This layer's draws, in page order so buffers change as rarely as possible.
                    scratch.clear();
                    for draw in draws {
                        if !tiles.contains(&draw.tile) {
                            continue;
                        }
                        let Some(mesh) = frame.tiles[draw.tile as usize].mesh else { continue };
                        let end = draw.indices.end.min(mesh.index_count());
                        if draw.indices.start >= end {
                            continue;
                        }
                        let first = mesh.first_index() + draw.indices.start;
                        scratch.push((mesh.page(), first, first + (end - draw.indices.start), draw.tile));
                    }
                    if scratch.is_empty() {
                        continue;
                    }
                    scratch.sort_unstable_by_key(|&(page, first, ..)| (page, first));

                    if clipped_group != Some(*group) {
                        if clipped_group.is_some() {
                            pass.set_pipeline(&pipelines.clear_depth);
                            pass.draw(0..3, 0..1);
                        }
                        pass.set_pipeline(&pipelines.clip);
                        pass.draw(0..6, tiles.clone());
                        clipped_group = Some(*group);
                    }
                    pass.set_pipeline(&pipelines.fill);
                    pass.set_bind_group(1, paint_group, &[(layer_index as u64 * *paint_stride) as u32]);
                    for &(page, first, end, tile) in scratch.iter() {
                        if bound_page != Some(page) {
                            let Some(buffers) = arena.page(page) else { continue };
                            pass.set_vertex_buffer(0, buffers.vertices.slice(..));
                            pass.set_index_buffer(buffers.indices.slice(..), wgpu::IndexFormat::Uint32);
                            bound_page = Some(page);
                        }
                        pass.draw_indexed(first..end, 0, tile..tile + 1);
                    }
                }
            }
        }
    }
}

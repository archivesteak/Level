//! Drawing a map frame (docs/PLAN.md §4.9).
//!
//! The runtime describes a frame as plain data ([`Frame`]) and [`MapRenderer`] encodes it into one render pass:
//!
//! 1. **Clip prepass**: one instanced draw writes each tile's clip depth over its square. Within a clip group
//!    (one source), finer tiles are nearer, so where a fallback tile and a finer tile overlap, the finer one wins.
//! 2. **Layers**, bottom to top. A background covers the target. A fill or line layer draws each tile's part as one
//!    bare draw: an index range of one of the tile's meshes in the shared [`GeometryArena`], with the tile's index in
//!    the frame telling the shader where the tile is. The shader reads the tile's placement and clip depth from the
//!    frame's tile table and draws with depth test `Equal`, so a tile's geometry (which overhangs its square by the
//!    MVT buffer) lands only where that tile won the prepass. A circle layer draws the same way, but unclipped (see
//!    **Circles** below).
//! 3. **Symbols** ([`Frame::symbols`]): text background boxes, glyphs and icons, in screen space, unclipped (see
//!    [`symbols`](crate::symbols)): the labels, then the location puck ([`puck`](crate::puck)), then the app's icon
//!    markers, over everything. Where a style has layers of other kinds above symbol layers, the labels below them are
//!    drawn between the layers instead, before the first layer above them ([`SymbolFrame::cuts`]), so those layers
//!    cover them as the style orders it.
//!
//! Between a layer's draws nothing changes but the index range (and the page's buffers when the page changes): no
//! bind groups or stencil references. This is what keeps encoding cheap (measured in `examples/draw_bench.rs`).
//!
//! **Tile index.** A draw passes its tile as `first_instance` where the device honours it ([`TileIndex`]). Where it
//! doesn't (Metal before Apple3, the iOS simulator, GLES 3.0), each draw sets the tile as an immediate, or as a
//! dynamic offset into a table of tile numbers, and draws instance 0.
//!
//! **Clip depth.** Tile `i` of a group (coarsest first, from 1) gets the Depth16Unorm step `CLIP_BASE − i`, placed a
//! quarter step above the step value. Whether the GPU rounds or truncates when converting to 16 bits, and whatever
//! rounding the perspective divide adds when pitched, the stored value is that step exactly, so `Equal` is exact.
//!
//! **Paint.** Each layer's paint ([`FillPaint`], [`LinePaint`], [`CirclePaint`]) is one uniform block at a dynamic
//! offset. Meshes of the plain kinds ([`MeshKind::Fill`], [`MeshKind::Line`], [`MeshKind::Circle`]) take everything
//! from it; the paint kinds carry per-feature values at two zoom stops that combine with it as `level_geometry::vertex`
//! describes, blended by the paint's `t`. Per-feature colours may name palette tokens, whose colours come from the
//! frame's [`Frame::palette`].
//!
//! **Circles** are quads that the shader turns to face the screen around each circle's centre, sized in dp: they stay
//! round and the same size on screen at any bearing and pitch. Everything about their look is analytic, in the
//! fragment shader (`shaders/circles.wgsl`): the antialiased edge, the stroke outside the radius, the blur, and a
//! Gaussian drop shadow under each circle in the same draw. They aren't clipped to their tile, so a circle near a
//! tile's edge is whole; to draw each once, tiles hold only the circles centred in their own extent, and where tiles of
//! a clip group overlap (fallbacks while loading), a circle is dropped in the vertex shader when a tile later in the
//! group covers its centre: the same tile wins as in the clip prepass. That test loops over the rest of the group per
//! vertex, which costs the GPU a few operations per tile, and the CPU nothing per circle.
//!
//! **Translucent lines.** Line geometry overlaps itself on the inside of turns (see `level_geometry`), and a layer's
//! lines may cross, so a translucent line drawn in one pass would blend twice there. A translucent line layer blends
//! once per pixel instead (per tile and layer: every pixel belongs to one tile), in two passes over the same draws.
//! The map is opaque, so the target's alpha is 1 everywhere between layers, and it holds a per-pixel note while the
//! layer draws:
//!
//! 1. Alpha only, blend `min`: each pixel keeps 1 − the highest alpha any of the layer's fragments has there.
//! 2. Colour × (1 − destination alpha) + destination × destination alpha, and alpha back to 1, which turns every
//!    later fragment of the layer on that pixel into a no-op.
//!
//! The depth and stencil buffers can't do this as well:
//!
//! - Depth can't at all. Clipping needs `Equal` against the tile's value, a test with two sides, and a "drawn" marker
//!   needs the test to fail once the fragment's own value is written. One compare function can't do both: for any
//!   assignment of per-tile values, a tile's overhanging geometry passes on some other tile's pixels.
//! - A stencil needs a combined depth-stencil format, and `Depth24PlusStencil8` is float depth on Apple GPUs (and on
//!   some Vulkan drivers), where pitched clip depths aren't exact, so `Equal` would leave holes. Marking in the
//!   stencil also keeps the *first* fragment, whose antialiased edge can hide a more opaque fragment of the same layer:
//!   a faint seam inside every turn. The alpha note keeps the highest coverage, needs no format change and no clears,
//!   and works on GLES 3.0.
//!
//! It costs a second pipeline and the same bare draws again, for translucent line layers only: a layer drawn with
//! partial alpha (colour alpha × opacity below 1), blur, a width under one physical px at the camera centre, or
//! per-feature paint (whose opacity isn't known here). Opaque line layers draw in one pass: where they overlap
//! themselves they blend the same colour over itself, which only shows at a sub-pixel corner. Targets with less than
//! 8 bits of alpha have no room for the note and draw every line layer in one pass.
//!
//! **Line offsets** move each outline vertex along its extrusion (the segment normal, or the miter at a miter tip),
//! so segments and outward joins are exact. Join hubs have no extrusion and stay on the joint; their fragments get
//! their distance from the offset line, so the part of the join fan between the joint and the offset line is not
//! drawn. Square caps recover the segment normal from their extrusion. Two approximations remain, both invisible for
//! offsets under half the width: round caps shrink to a half disc of radius (half width − |offset|) around the
//! original endpoint (vanishing into a butt end as the offset grows), and where the offset points to the inside of a
//! turn the segments overshoot the offset line's joint by about (|offset| − half width) · tan(turn / 2), because
//! segment vertices don't know the turn. Exact round caps and inner joins would need the geometry to carry each
//! vertex's segment normal (for example the fan step in spare flag bits).

use std::num::NonZeroU64;
use std::ops::Range;
use std::sync::Arc;

use bytemuck::{Pod, Zeroable};
use wgpu::util::DeviceExt;

use crate::arena::{GeometryArena, MeshKind, TileMesh};
use crate::context::{DEPTH_FORMAT, GpuContext, TileIndex};
use crate::symbols::{SymbolFrame, SymbolPipelines, SymbolRenderer};
use crate::target::FrameViews;

/// Tile geometry is in tile units with this extent (MVT's default). Other extents are rescaled at build time.
pub const TILE_EXTENT: u32 = 4096;

/// At most this many tiles per frame: the size of the shader's tile table (16 KiB, the GLES 3.0 uniform limit).
pub const MAX_FRAME_TILES: usize = 1024;

/// At most this many colours in [`Frame::palette`]: the palette token slots 1–255 (slot 0 is white).
pub const MAX_PALETTE_COLORS: usize = level_geometry::vertex::MAX_PALETTE_TOKENS;

/// The depth step of clip id 0; clip id `i` uses `CLIP_BASE - i`, so finer tiles (higher ids) are nearer.
const CLIP_BASE: u32 = 2048;

/// The clip depth for clip id `id` (1-based).
fn clip_depth(id: u32) -> f32 {
    ((CLIP_BASE - id) as f32 + 0.25) / 65535.0
}

/// The shaders' `Globals` (`shaders/frame.wgsl`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
struct Globals {
    world: [[f32; 4]; 4],
    pixel_ratio: f32,
    _pad: f32,
    /// 2 / the target's size in physical px.
    px_to_clip: [f32; 2],
}

/// One layer's paint: the shader's `Paint`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
struct PaintUniform {
    /// The colour × opacity, premultiplied.
    premul: [f32; 4],
    /// The colour, straight alpha.
    color: [f32; 4],
    /// Zoom-stop blend factors: colour, width, offset, blur.
    t: [f32; 4],
    /// Width, offset and blur in dp, and the opacity.
    line: [f32; 4],
    /// Dashes as (start, end) pairs, two per row.
    dash: [[f32; 4]; 4],
    /// Dash count, period, duty cycle, and 1 for round dash ends.
    dash_info: [f32; 4],
}

impl PaintUniform {
    fn background(color: [f32; 4]) -> Self {
        Self { premul: premultiply(color, 1.0), ..Self::default() }
    }

    fn fill(paint: &FillPaint) -> Self {
        Self {
            premul: premultiply(paint.color, paint.opacity),
            color: paint.color,
            t: [paint.t, 0.0, 0.0, 0.0],
            line: [0.0, 0.0, 0.0, paint.opacity],
            ..Self::default()
        }
    }

    fn line(paint: &LinePaint) -> Self {
        let (dash, dash_info) = dash_uniform(paint.dash.as_ref());
        Self {
            premul: premultiply(paint.color, paint.opacity),
            color: paint.color,
            t: paint.t,
            line: [paint.width, paint.offset, paint.blur, paint.opacity],
            dash,
            dash_info,
        }
    }
}

/// One circle layer's paint: the circle shader's `CirclePaint`. It is written where other layers write their
/// [`PaintUniform`], so it must fit in one.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
struct CircleUniform {
    /// Fill colour × opacity, straight alpha.
    color: [f32; 4],
    /// Stroke colour × stroke opacity.
    stroke_color: [f32; 4],
    /// Shadow colour (transparent without a shadow).
    shadow_color: [f32; 4],
    /// Radius and stroke width in dp, blur, shadow blur in dp.
    size: [f32; 4],
    /// Shadow offset in dp, then padding.
    shadow_offset: [f32; 4],
    /// Blend factors: fill colour, radius, stroke width, blur, stroke colour, shadow colour, shadow blur, shadow offset.
    t: [f32; 8],
    /// The end of the layer's clip group in the tile table, then padding.
    group: [u32; 4],
}

const _: () = assert!(size_of::<CircleUniform>() <= size_of::<PaintUniform>());

impl CircleUniform {
    fn new(paint: &CirclePaint, group_end: u32) -> Self {
        let with = |[r, g, b, a]: [f32; 4], opacity: f32| [r, g, b, a * opacity.clamp(0.0, 1.0)];
        let shadow = paint.shadow.unwrap_or(CircleShadow { color: [0.0; 4], blur: 0.0, offset: [0.0; 2] });
        Self {
            color: with(paint.color, paint.opacity),
            stroke_color: with(paint.stroke_color, paint.stroke_opacity),
            shadow_color: shadow.color,
            size: [paint.radius, paint.stroke_width, paint.blur, shadow.blur],
            shadow_offset: [shadow.offset[0], shadow.offset[1], 0.0, 0.0],
            t: paint.t,
            group: [group_end, 0, 0, 0],
        }
    }
}

fn premultiply([r, g, b, a]: [f32; 4], opacity: f32) -> [f32; 4] {
    let a = a * opacity;
    [r * a, g * a, b * a, a]
}

/// A dash pattern as the shader wants it: each dash's (start, end) within one period, two per row, and
/// `[dashes, period, share of the period that is dashes, round]`. No pattern, or one without length, is a solid line.
/// Round dashes reach half a width past both ends, which adds a width per dash to the share (at most all of it).
fn dash_uniform(dash: Option<&Dash>) -> ([[f32; 4]; 4], [f32; 4]) {
    const SOLID: ([[f32; 4]; 4], [f32; 4]) = ([[0.0; 4]; 4], [0.0; 4]);
    let Some(dash) = dash else { return SOLID };
    let lengths = &dash.lengths[..usize::from(dash.count).min(dash.lengths.len())];
    // An odd list repeats, so that dashes and gaps alternate: at most 7 × 2 entries, so at most 7 dashes.
    let entries = if lengths.len() % 2 == 1 { 2 * lengths.len() } else { lengths.len() };
    let mut out = [[0.0; 4]; 4];
    let (mut at, mut on, mut dashes) = (0.0f32, 0.0f32, 0usize);
    for i in 0..entries {
        let length = lengths[i % lengths.len()];
        let length = if length.is_finite() { length.max(0.0) } else { 0.0 };
        if i % 2 == 0 {
            let slot = &mut out[dashes / 2][(dashes % 2) * 2..][..2];
            slot.copy_from_slice(&[at, at + length]);
            dashes += 1;
            on += length;
        }
        at += length;
    }
    if !(at > 0.0 && at.is_finite()) {
        return SOLID;
    }
    if dash.round {
        return (out, [dashes as f32, at, ((on + dashes as f32) / at).min(1.0), 1.0]);
    }
    (out, [dashes as f32, at, on / at, 0.0])
}

/// Tile table: one `vec4` per frame tile (origin xy, px per unit, clip depth).
const TABLE_BYTES: u64 = (MAX_FRAME_TILES * 16) as u64;
/// Palette table: white, then the frame's palette colours.
const PALETTE_SLOTS: usize = MAX_PALETTE_COLORS + 1;
const PALETTE_BYTES: u64 = (PALETTE_SLOTS * 16) as u64;
const WHITE: [f32; 4] = [1.0; 4];

const FILL_ATTRIBUTES: [wgpu::VertexAttribute; 1] = wgpu::vertex_attr_array![0 => Sint16x2];
/// `FillPaintVertex`: position, colour at each zoom stop, palette tokens.
const FILL_PAINT_ATTRIBUTES: [wgpu::VertexAttribute; 4] =
    wgpu::vertex_attr_array![0 => Sint16x2, 1 => Unorm8x4, 2 => Unorm8x4, 3 => Uint16x2];
/// `LineVertex`: position, extrusion + side + flags, distance.
const LINE_ATTRIBUTES: [wgpu::VertexAttribute; 3] = wgpu::vertex_attr_array![0 => Sint16x2, 1 => Sint8x4, 2 => Float32];
/// `LinePaintVertex`: a `LineVertex`, colours, width, offset, blur, palette tokens.
const LINE_PAINT_ATTRIBUTES: [wgpu::VertexAttribute; 9] = wgpu::vertex_attr_array![
    0 => Sint16x2, 1 => Sint8x4, 2 => Float32, 3 => Unorm8x4, 4 => Unorm8x4, 5 => Uint16x2, 6 => Sint16x2,
    7 => Uint16x2, 8 => Uint16x2
];
/// `CircleVertex`: centre, corner + reserved.
const CIRCLE_ATTRIBUTES: [wgpu::VertexAttribute; 2] = wgpu::vertex_attr_array![0 => Sint16x2, 1 => Sint8x4];
/// `CirclePaintVertex`: a `CircleVertex`, fill, stroke and shadow colours at each zoom stop, fill and stroke tokens,
/// shadow tokens, radius and stroke width, blur and shadow blur, shadow offsets.
const CIRCLE_PAINT_ATTRIBUTES: [wgpu::VertexAttribute; 13] = wgpu::vertex_attr_array![
    0 => Sint16x2, 1 => Sint8x4, 2 => Unorm8x4, 3 => Unorm8x4, 4 => Unorm8x4, 5 => Unorm8x4, 6 => Unorm8x4,
    7 => Unorm8x4, 8 => Uint16x4, 9 => Uint16x2, 10 => Uint16x4, 11 => Uint16x4, 12 => Sint16x4
];

fn vertex_layout(kind: MeshKind) -> wgpu::VertexBufferLayout<'static> {
    let attributes: &'static [wgpu::VertexAttribute] = match kind {
        MeshKind::Fill => &FILL_ATTRIBUTES,
        MeshKind::FillPaint => &FILL_PAINT_ATTRIBUTES,
        MeshKind::Line => &LINE_ATTRIBUTES,
        MeshKind::LinePaint => &LINE_PAINT_ATTRIBUTES,
        MeshKind::Circle => &CIRCLE_ATTRIBUTES,
        MeshKind::CirclePaint => &CIRCLE_PAINT_ATTRIBUTES,
    };
    wgpu::VertexBufferLayout {
        array_stride: u64::from(kind.vertex_bytes()),
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes,
    }
}

/// The WGSL that tells the shader its tile: `tile_index(instance_index)` for the device's [`TileIndex`].
fn tile_index_wgsl(tile_index: TileIndex) -> &'static str {
    match tile_index {
        TileIndex::FirstInstance => "fn tile_index(instance: u32) -> u32 { return instance; }\n",
        TileIndex::Immediate => concat!(
            "struct TileBase { index: u32 }\n",
            "var<immediate> tile_base: TileBase;\n",
            "fn tile_index(instance: u32) -> u32 { return tile_base.index + instance; }\n",
        ),
        TileIndex::UniformOffset => concat!(
            "@group(2) @binding(0) var<uniform> tile_base: vec4<u32>;\n",
            "fn tile_index(instance: u32) -> u32 { return tile_base.x + instance; }\n",
        ),
    }
}

/// The WGSL of a layer shader module: `tile_index` for the device, what every layer shader shares
/// (`shaders/frame.wgsl`), then `layers` (`shaders/tile.wgsl` or `shaders/circles.wgsl`).
fn shader_source(tile_index: TileIndex, layers: &str) -> String {
    [tile_index_wgsl(tile_index), include_str!("shaders/frame.wgsl"), layers].concat()
}

/// A pipeline's colour output: how it blends and which channels it writes.
#[derive(Clone, Copy)]
struct Output {
    blend: Option<wgpu::BlendState>,
    write: wgpu::ColorWrites,
}

impl Output {
    /// Depth only.
    const NONE: Self = Self { blend: None, write: wgpu::ColorWrites::empty() };
    /// Premultiplied colour over the target.
    const OVER: Self =
        Self { blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING), write: wgpu::ColorWrites::ALL };
    /// Translucent lines, pass 1: the lowest `1 − alpha` into the target's alpha.
    const MARK: Self = Self {
        blend: Some(wgpu::BlendState {
            color: wgpu::BlendComponent::REPLACE,
            alpha: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::One,
                dst_factor: wgpu::BlendFactor::One,
                operation: wgpu::BlendOperation::Min,
            },
        }),
        write: wgpu::ColorWrites::ALPHA,
    };
    /// Translucent lines, pass 2: colour weighted by the note in the target's alpha, which goes back to 1.
    const ONCE: Self = Self {
        blend: Some(wgpu::BlendState {
            color: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::OneMinusDstAlpha,
                dst_factor: wgpu::BlendFactor::DstAlpha,
                operation: wgpu::BlendOperation::Add,
            },
            alpha: wgpu::BlendComponent::REPLACE,
        }),
        write: wgpu::ColorWrites::ALL,
    };
}

/// Builds the pipelines that share one layout and shader module.
#[derive(Clone, Copy)]
struct PipelineBuilder<'a> {
    device: &'a wgpu::Device,
    cache: Option<&'a wgpu::PipelineCache>,
    layout: &'a wgpu::PipelineLayout,
    shader: &'a wgpu::ShaderModule,
    format: wgpu::TextureFormat,
    multisample: wgpu::MultisampleState,
}

impl PipelineBuilder<'_> {
    fn build(
        &self,
        label: &str,
        (vs, fs): (&str, &str),
        vertices: Option<MeshKind>,
        depth: wgpu::DepthStencilState,
        output: Output,
    ) -> wgpu::RenderPipeline {
        let buffers = [vertices.map(vertex_layout)];
        let buffers = if vertices.is_some() { &buffers[..] } else { &[] };
        self.device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some(label),
            layout: Some(self.layout),
            vertex: wgpu::VertexState {
                module: self.shader,
                entry_point: Some(vs),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers,
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: Some(depth),
            multisample: self.multisample,
            fragment: Some(wgpu::FragmentState {
                module: self.shader,
                entry_point: Some(fs),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: self.format,
                    blend: output.blend,
                    write_mask: output.write,
                })],
            }),
            multiview_mask: None,
            cache: self.cache,
        })
    }
}

/// The table of tile numbers draws point into with a dynamic offset ([`TileIndex::UniformOffset`]): slot `i` holds
/// `i`.
#[derive(Debug)]
struct TileBases {
    group: wgpu::BindGroup,
    stride: u32,
    _buffer: wgpu::Buffer,
}

/// Pipelines and layouts for one colour format. Shared by every map drawing to that format.
#[derive(Debug)]
pub struct Pipelines {
    format: wgpu::TextureFormat,
    tile_index: TileIndex,
    frame_layout: wgpu::BindGroupLayout,
    paint_layout: wgpu::BindGroupLayout,
    bases: Option<TileBases>,
    /// Whether the target has the alpha bits translucent lines keep their note in.
    blend_once: bool,
    clip: wgpu::RenderPipeline,
    clear_depth: wgpu::RenderPipeline,
    background: wgpu::RenderPipeline,
    fill: wgpu::RenderPipeline,
    fill_paint: wgpu::RenderPipeline,
    /// Opaque lines, per line kind ([`line_kind`]).
    line: [wgpu::RenderPipeline; 2],
    /// Translucent lines, pass 1.
    line_mark: [wgpu::RenderPipeline; 2],
    /// Translucent lines, pass 2.
    line_once: [wgpu::RenderPipeline; 2],
    /// Circles, per circle kind ([`circle_kind`]).
    circle: [wgpu::RenderPipeline; 2],
    /// Boxes, glyphs and icons.
    symbols: SymbolPipelines,
}

/// Index of a line kind in the line pipeline arrays.
fn line_kind(kind: MeshKind) -> usize {
    usize::from(kind == MeshKind::LinePaint)
}

/// Index of a circle kind in the circle pipeline array.
fn circle_kind(kind: MeshKind) -> usize {
    usize::from(kind == MeshKind::CirclePaint)
}

pub(crate) fn uniform_entry(binding: u32, size: u64, dynamic: bool) -> wgpu::BindGroupLayoutEntry {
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

/// Whether `format` has at least 8 bits of alpha.
fn has_alpha_8(format: wgpu::TextureFormat) -> bool {
    use wgpu::TextureFormat as F;
    matches!(
        format,
        F::Rgba8Unorm
            | F::Rgba8UnormSrgb
            | F::Bgra8Unorm
            | F::Bgra8UnormSrgb
            | F::Rgba16Unorm
            | F::Rgba16Float
            | F::Rgba32Float
    )
}

impl Pipelines {
    /// Creates the pipelines for render targets of `format` (a non-sRGB 8-bit format).
    pub fn new(ctx: &GpuContext, format: wgpu::TextureFormat) -> Self {
        let device = &ctx.device;
        let tile_index = ctx.caps.tile_index;
        let module = |label, layers| {
            device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some(label),
                source: wgpu::ShaderSource::Wgsl(shader_source(tile_index, layers).into()),
            })
        };
        let shader = module("level tile", include_str!("shaders/tile.wgsl"));
        let circle_shader = module("level circles", include_str!("shaders/circles.wgsl"));
        let frame_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("level frame"),
            entries: &[
                uniform_entry(0, size_of::<Globals>() as u64, false),
                uniform_entry(1, TABLE_BYTES, false),
                uniform_entry(2, PALETTE_BYTES, false),
            ],
        });
        let paint_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("level layer paint"),
            entries: &[uniform_entry(0, size_of::<PaintUniform>() as u64, true)],
        });
        let bases = (tile_index == TileIndex::UniformOffset).then(|| {
            let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("level tile bases"),
                entries: &[uniform_entry(0, 16, true)],
            });
            let stride = ctx.caps.uniform_offset_alignment.max(16);
            let mut contents = vec![0u8; MAX_FRAME_TILES * stride as usize];
            for (tile, slot) in contents.chunks_exact_mut(stride as usize).enumerate() {
                slot[..4].copy_from_slice(&(tile as u32).to_ne_bytes());
            }
            let buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("level tile bases"),
                contents: &contents,
                usage: wgpu::BufferUsages::UNIFORM,
            });
            let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("level tile bases"),
                layout: &layout,
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: &buffer,
                        offset: 0,
                        size: NonZeroU64::new(16),
                    }),
                }],
            });
            (layout, TileBases { group, stride, _buffer: buffer })
        });
        // One layout for every pipeline, so bind groups stay bound across pipeline switches.
        let mut group_layouts = vec![Some(&frame_layout), Some(&paint_layout)];
        if let Some((layout, _)) = &bases {
            group_layouts.push(Some(layout));
        }
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("level map"),
            bind_group_layouts: &group_layouts,
            immediate_size: if tile_index == TileIndex::Immediate { 4 } else { 0 },
        });
        let builder = PipelineBuilder {
            device,
            cache: ctx.pipeline_cache(),
            layout: &layout,
            shader: &shader,
            format,
            multisample: wgpu::MultisampleState {
                count: ctx.caps.sample_count,
                mask: !0,
                alpha_to_coverage_enabled: false,
            },
        };
        use wgpu::CompareFunction::{Always, Equal, Less};
        let clipped = depth(false, Equal);
        let line = |label: &str, kind: MeshKind, fs: &str, output: Output| {
            builder.build(label, (entry_line(kind), fs), Some(kind), clipped.clone(), output)
        };
        let line_kinds = [MeshKind::Line, MeshKind::LinePaint];
        // Circles: unclipped (whole even across tile edges), over what's below them in layer order.
        let circles = PipelineBuilder { shader: &circle_shader, ..builder };
        let circle = |kind: MeshKind, vs: &str| {
            circles.build("level circle", (vs, "fs_circle"), Some(kind), depth(false, Always), Output::OVER)
        };
        Self {
            format,
            tile_index,
            blend_once: has_alpha_8(format),
            // The nearest (finest) tile's depth stays.
            clip: builder.build("level clip", ("vs_clip", "fs_none"), None, depth(true, Less), Output::NONE),
            clear_depth: builder.build(
                "level clear depth",
                ("vs_clear", "fs_none"),
                None,
                depth(true, Always),
                Output::NONE,
            ),
            background: builder.build(
                "level background",
                ("vs_clear", "fs_paint"),
                None,
                depth(false, Always),
                Output::OVER,
            ),
            fill: builder.build(
                "level fill",
                ("vs_fill", "fs_paint"),
                Some(MeshKind::Fill),
                clipped.clone(),
                Output::OVER,
            ),
            fill_paint: builder.build(
                "level fill paint",
                ("vs_fill_paint", "fs_color"),
                Some(MeshKind::FillPaint),
                clipped.clone(),
                Output::OVER,
            ),
            line: line_kinds.map(|kind| line("level line", kind, "fs_line", Output::OVER)),
            line_mark: line_kinds.map(|kind| line("level line mark", kind, "fs_line_mark", Output::MARK)),
            line_once: line_kinds.map(|kind| line("level line once", kind, "fs_line_color", Output::ONCE)),
            circle: [circle(MeshKind::Circle, "vs_circle"), circle(MeshKind::CirclePaint, "vs_circle_paint")],
            symbols: SymbolPipelines::new(ctx, format),
            frame_layout,
            paint_layout,
            bases: bases.map(|(_, bases)| bases),
        }
    }

    /// The colour format these pipelines draw to.
    pub fn format(&self) -> wgpu::TextureFormat {
        self.format
    }

    /// How their draws pass the tile to the shader.
    pub fn tile_index(&self) -> TileIndex {
        self.tile_index
    }
}

/// The vertex shader for a line kind.
fn entry_line(kind: MeshKind) -> &'static str {
    if kind == MeshKind::LinePaint { "vs_line_paint" } else { "vs_line" }
}

/// One tile in a frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FrameTile {
    /// Where the tile's origin is, in world px relative to the camera centre (`Transform::tile_offset`).
    pub offset: [f32; 2],
    /// Logical px per tile unit at the camera zoom (`Transform::pixels_per_tile_unit`).
    pub px_per_unit: f32,
}

/// A range of one tile's mesh to draw.
#[derive(Clone, Debug)]
pub struct TileDraw<'a> {
    /// Index into [`Frame::tiles`].
    pub tile: u32,
    /// The mesh; its [`kind`](TileMesh::kind) picks the pipeline. A fill layer draws [`MeshKind::Fill`] and
    /// [`MeshKind::FillPaint`] meshes, a line layer [`MeshKind::Line`] and [`MeshKind::LinePaint`] ones, a circle layer
    /// [`MeshKind::Circle`] and [`MeshKind::CirclePaint`] ones; draws of other kinds are skipped.
    pub mesh: &'a TileMesh,
    /// The range, relative to the start of the mesh (as the tile build returns it).
    pub indices: Range<u32>,
}

/// A fill layer's paint in one frame. Per-feature values in [`MeshKind::FillPaint`] meshes combine with it: colours
/// multiply per channel, and the opacity multiplies.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FillPaint {
    /// Gamma-space sRGB with straight (not premultiplied) alpha, 0–1.
    pub color: [f32; 4],
    /// 0–1.
    pub opacity: f32,
    /// Blend factor between per-feature colours' lower (0) and upper (1) zoom stop.
    pub t: f32,
}

impl FillPaint {
    /// `color` at full opacity.
    pub const fn solid(color: [f32; 4]) -> Self {
        Self { color, opacity: 1.0, t: 0.0 }
    }

    fn is_visible(&self) -> bool {
        self.color[3] * self.opacity > 0.0
    }
}

impl Default for FillPaint {
    /// Black at full opacity, as in the style.
    fn default() -> Self {
        Self::solid([0.0, 0.0, 0.0, 1.0])
    }
}

/// A dash pattern.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Dash {
    /// Dash, gap, dash… lengths in line widths, ≥ 0. Only the first [`count`](Self::count) are used.
    pub lengths: [f32; 8],
    /// How many of [`lengths`](Self::lengths) the pattern has, 1–8 (0 draws a solid line). An odd list repeats so that
    /// dashes and gaps alternate: `[3]` is 3 on, 3 off; `[2, 1, 3]` is 2 on, 1 off, 3 on, 2 off, 1 on, 3 off.
    pub count: u8,
    /// Round dash ends, for lines with round caps: each dash reaches half the line's width past both of its ends,
    /// rounded, so zero-length dashes are dots (`[0, 2]` is a dotted line).
    pub round: bool,
}

impl Dash {
    /// The pattern of `lengths` (the first 8), with square-cut ends.
    pub fn new(lengths: &[f32]) -> Self {
        let count = lengths.len().min(8);
        let mut dash = Self { lengths: [0.0; 8], count: count as u8, round: false };
        dash.lengths[..count].copy_from_slice(&lengths[..count]);
        dash
    }

    /// This pattern with round dash ends.
    #[must_use]
    pub const fn rounded(mut self) -> Self {
        self.round = true;
        self
    }
}

/// A line layer's paint in one frame. Per-feature values in [`MeshKind::LinePaint`] meshes combine with it: colours
/// and opacities multiply, widths multiply, offsets and blurs add.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LinePaint {
    /// Gamma-space sRGB with straight (not premultiplied) alpha, 0–1.
    pub color: [f32; 4],
    /// 0–1.
    pub opacity: f32,
    /// Width in dp. Lines under one physical px are drawn one px wide with their alpha scaled by the width.
    pub width: f32,
    /// Sideways offset in dp, positive to the right of the line's direction.
    pub offset: f32,
    /// Blur in dp: widens the antialiasing ramp inwards.
    pub blur: f32,
    /// Blend factors between per-feature values' lower (0) and upper (1) zoom stop, per property: colour (with
    /// opacity), width, offset, blur.
    pub t: [f32; 4],
    /// The dash pattern, if dashed.
    pub dash: Option<Dash>,
}

impl LinePaint {
    /// A solid line of `color` and `width` dp.
    pub const fn solid(color: [f32; 4], width: f32) -> Self {
        Self { color, opacity: 1.0, width, offset: 0.0, blur: 0.0, t: [0.0; 4], dash: None }
    }

    fn is_visible(&self) -> bool {
        self.color[3] * self.opacity > 0.0 && self.width > 0.0
    }

    /// Whether the layer may draw partial alpha beyond its antialiased edges, so it must blend once per pixel.
    fn is_translucent(&self, pixel_ratio: f32) -> bool {
        self.color[3] * self.opacity < 1.0 || self.blur > 0.0 || self.width * pixel_ratio < 1.0
    }
}

impl Default for LinePaint {
    /// A black line 1 dp wide, as in the style.
    fn default() -> Self {
        Self::solid([0.0, 0.0, 0.0, 1.0], 1.0)
    }
}

/// A circle layer's drop shadow in one frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CircleShadow {
    /// Gamma-space sRGB with straight alpha, 0–1.
    pub color: [f32; 4],
    /// Blur in dp: a Gaussian of σ = blur / 2, as CSS box shadows.
    pub blur: f32,
    /// Where the shadow is relative to its circle, in dp on screen (y down, not turned with the map).
    pub offset: [f32; 2],
}

impl Default for CircleShadow {
    /// The style's default shadow: 25% black, blurred by 4 dp, 1 dp down.
    fn default() -> Self {
        Self { color: [0.0, 0.0, 0.0, 0.25], blur: 4.0, offset: [0.0, 1.0] }
    }
}

/// A circle layer's paint in one frame. Per-feature values in [`MeshKind::CirclePaint`] meshes combine with it: colours
/// and opacities multiply, radius and stroke width multiply, blurs and the shadow offset add.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CirclePaint {
    /// The radius in dp.
    pub radius: f32,
    /// Fill colour: gamma-space sRGB with straight alpha, 0–1.
    pub color: [f32; 4],
    /// Fill opacity, 0–1.
    pub opacity: f32,
    /// Stroke width in dp, outside the radius.
    pub stroke_width: f32,
    /// Stroke colour.
    pub stroke_color: [f32; 4],
    /// Stroke opacity, 0–1.
    pub stroke_opacity: f32,
    /// How far the edge fades inwards, as a fraction of the outer radius (to the stroke's outer edge), 0–1.
    pub blur: f32,
    /// A drop shadow under each circle, if any.
    pub shadow: Option<CircleShadow>,
    /// Blend factors between per-feature values' lower (0) and upper (1) zoom stop, per property: fill colour (with
    /// opacity), radius, stroke width, blur, stroke colour (with stroke opacity), shadow colour, shadow blur, shadow
    /// offset.
    pub t: [f32; 8],
}

impl CirclePaint {
    /// A circle of `radius` dp filled with `color`, without stroke, blur or shadow.
    pub const fn solid(color: [f32; 4], radius: f32) -> Self {
        Self {
            radius,
            color,
            opacity: 1.0,
            stroke_width: 0.0,
            stroke_color: [0.0, 0.0, 0.0, 1.0],
            stroke_opacity: 1.0,
            blur: 0.0,
            shadow: None,
            t: [0.0; 8],
        }
    }
}

impl CirclePaint {
    fn is_visible(&self) -> bool {
        let alpha = |[.., a]: [f32; 4], opacity: f32| a * opacity > 0.0;
        self.radius + self.stroke_width > 0.0
            && (alpha(self.color, self.opacity)
                || (self.stroke_width > 0.0 && alpha(self.stroke_color, self.stroke_opacity))
                || self.shadow.is_some_and(|shadow| alpha(shadow.color, 1.0)))
    }
}

impl Default for CirclePaint {
    /// A black circle 5 dp in radius, as in the style.
    fn default() -> Self {
        Self::solid([0.0, 0.0, 0.0, 1.0], 5.0)
    }
}

/// One style layer's draws in a frame.
#[derive(Clone, Debug)]
pub enum LayerDraw<'a> {
    /// Covers the whole target, unclipped.
    Background {
        /// Gamma-space sRGB with straight alpha, 0–1, the opacity folded into the alpha.
        color: [f32; 4],
    },
    /// Filled polygons, clipped per tile.
    Fill {
        /// The clip group (index into [`Frame::groups`]) its tiles belong to.
        group: u32,
        /// The paint.
        paint: FillPaint,
        /// The parts of tiles to fill.
        draws: Vec<TileDraw<'a>>,
    },
    /// Stroked lines, clipped per tile. Translucent ones blend once per pixel.
    Line {
        /// The clip group (index into [`Frame::groups`]) its tiles belong to.
        group: u32,
        /// The paint.
        paint: LinePaint,
        /// The parts of tiles to stroke.
        draws: Vec<TileDraw<'a>>,
    },
    /// Circles facing the screen, not clipped per tile. A tile's circle is dropped where a tile later in the clip group
    /// covers its centre (that tile draws it).
    Circle {
        /// The clip group (index into [`Frame::groups`]) its tiles belong to.
        group: u32,
        /// The paint.
        paint: CirclePaint,
        /// The circles of tiles to draw.
        draws: Vec<TileDraw<'a>>,
    },
}

/// Everything needed to draw one frame of a map.
#[derive(Clone, Debug)]
pub struct Frame<'a> {
    /// The colour the target is cleared to (gamma space, straight alpha).
    pub clear: [f32; 4],
    /// Physical px per logical px.
    pub pixel_ratio: f32,
    /// World px relative to the camera centre → clip space (`Transform::world_matrix`).
    pub world: [[f32; 4]; 4],
    /// The palette's token colours (gamma-space sRGB, straight alpha), in token order: per-feature colours refer to
    /// token `n` as palette slot `n + 1`. At most [`MAX_PALETTE_COLORS`]; missing tokens are white.
    pub palette: &'a [[f32; 4]],
    /// The tiles, at most [`MAX_FRAME_TILES`] (extra tiles are ignored).
    pub tiles: &'a [FrameTile],
    /// Clip groups: ranges of `tiles` clipped together, one per source. Within a group, tiles go coarsest first:
    /// where tiles overlap, the later one wins. The depth buffer is rebuilt whenever the next layer draws from
    /// another group.
    pub groups: &'a [Range<u32>],
    /// The style's layers, bottom to top.
    pub layers: &'a [LayerDraw<'a>],
    /// Text, icons, text backgrounds and the location puck, drawn over every layer, unclipped. `None` draws none.
    pub symbols: Option<SymbolFrame<'a>>,
}

/// One draw of a layer, as sorted for encoding.
#[derive(Clone, Copy, Debug)]
struct DrawItem {
    kind: MeshKind,
    page: u32,
    first: u32,
    end: u32,
    tile: u32,
}

/// Collects a layer's valid draws of the mesh kinds it draws (`draws_kind`) into `items`, sorted by kind and page so
/// pipelines and buffers change as rarely as possible.
fn collect(items: &mut Vec<DrawItem>, tiles: &Range<u32>, draws: &[TileDraw], draws_kind: fn(MeshKind) -> bool) {
    items.clear();
    for draw in draws {
        let mesh = draw.mesh;
        if !draws_kind(mesh.kind()) || !tiles.contains(&draw.tile) {
            continue;
        }
        let end = draw.indices.end.min(mesh.index_count());
        if draw.indices.start >= end {
            continue;
        }
        let first = mesh.first_index() + draw.indices.start;
        items.push(DrawItem {
            kind: mesh.kind(),
            page: mesh.page(),
            first,
            end: first + (end - draw.indices.start),
            tile: draw.tile,
        });
    }
    items.sort_unstable_by_key(|d| (d.kind, d.page, d.first));
}

/// How draws tell the shader their tile ([`TileIndex`]).
enum Indexing<'p> {
    FirstInstance,
    Immediate,
    UniformOffset(&'p TileBases),
}

impl<'p> Indexing<'p> {
    fn new(pipelines: &'p Pipelines) -> Self {
        match (pipelines.tile_index, &pipelines.bases) {
            (TileIndex::FirstInstance, _) => Indexing::FirstInstance,
            (TileIndex::Immediate, _) => Indexing::Immediate,
            (TileIndex::UniformOffset, Some(bases)) => Indexing::UniformOffset(bases),
            (TileIndex::UniformOffset, None) => unreachable!("tile bases are created for uniform offsets"),
        }
    }

    /// Binds what every pipeline's layout needs before the first draw: the table of tile bases, for uniform offsets.
    /// (Immediates can only be set once a pipeline is, and every draw that reads them sets them.)
    fn begin(&self, pass: &mut wgpu::RenderPass<'_>) {
        if let Indexing::UniformOffset(_) = self {
            self.set_base(pass, 0);
        }
    }

    /// Sets the tile base: what `tile_index` adds to the instance index.
    #[inline]
    fn set_base(&self, pass: &mut wgpu::RenderPass<'_>, base: u32) {
        match self {
            Indexing::FirstInstance => {}
            Indexing::Immediate => pass.set_immediates(0, bytemuck::bytes_of(&base)),
            Indexing::UniformOffset(bases) => pass.set_bind_group(2, &bases.group, &[base * bases.stride]),
        }
    }

    /// Draws `indices` of frame tile `tile`.
    #[inline]
    fn draw_tile(&self, pass: &mut wgpu::RenderPass<'_>, indices: Range<u32>, tile: u32) {
        if let Indexing::FirstInstance = self {
            pass.draw_indexed(indices, 0, tile..tile + 1);
        } else {
            self.set_base(pass, tile);
            pass.draw_indexed(indices, 0, 0..1);
        }
    }

    /// Draws `vertices` once per frame tile in `tiles` (the clip prepass).
    fn draw_tiles(&self, pass: &mut wgpu::RenderPass<'_>, vertices: Range<u32>, tiles: Range<u32>) {
        if let Indexing::FirstInstance = self {
            pass.draw(vertices, tiles);
        } else {
            self.set_base(pass, tiles.start);
            pass.draw(vertices, 0..tiles.len() as u32);
        }
    }
}

/// Encodes a layer's sorted draws, switching pipelines where the mesh kind changes and buffers where the page does.
fn draw_items<'p>(
    pass: &mut wgpu::RenderPass<'_>,
    arena: &GeometryArena,
    indexing: &Indexing,
    items: &[DrawItem],
    bound_page: &mut Option<u32>,
    pipeline: impl Fn(MeshKind) -> &'p wgpu::RenderPipeline,
) {
    let mut kind = None;
    for item in items {
        if kind != Some(item.kind) {
            pass.set_pipeline(pipeline(item.kind));
            kind = Some(item.kind);
        }
        if *bound_page != Some(item.page) {
            let Some(buffers) = arena.page(item.page) else { continue };
            pass.set_vertex_buffer(0, buffers.vertices.slice(..));
            pass.set_index_buffer(buffers.indices.slice(..), wgpu::IndexFormat::Uint32);
            *bound_page = Some(item.page);
        }
        indexing.draw_tile(pass, item.first..item.end, item.tile);
    }
}

/// Per-map drawing state: the frame's uniforms and the scratch lists draws are sorted in.
///
/// Each map owns one, so maps can be encoded back to back before a single submit.
#[derive(Debug)]
pub struct MapRenderer {
    pipelines: Arc<Pipelines>,
    globals: wgpu::Buffer,
    table: wgpu::Buffer,
    palette: wgpu::Buffer,
    frame_group: wgpu::BindGroup,
    paint: Option<(wgpu::Buffer, wgpu::BindGroup)>,
    paint_stride: u64,
    table_staging: Vec<[f32; 4]>,
    /// What the palette buffer holds: white, the last frame's palette, white.
    palette_staging: Vec<[f32; 4]>,
    /// How many colours of `palette_staging` (after slot 0) came from the last frame's palette.
    palette_len: usize,
    paint_staging: Vec<u8>,
    /// This layer's draws.
    draws: Vec<DrawItem>,
    /// The frame's symbol instances and uniforms.
    symbols: SymbolRenderer,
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
        let palette_staging = vec![WHITE; PALETTE_SLOTS];
        let palette = ctx.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("level palette"),
            contents: bytemuck::cast_slice(&palette_staging),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });
        let frame_group = ctx.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("level frame"),
            layout: &pipelines.frame_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: globals.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: table.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: palette.as_entire_binding() },
            ],
        });
        let alignment = u64::from(ctx.caps.uniform_offset_alignment.max(16));
        let symbols = SymbolRenderer::new(ctx, &pipelines.symbols);
        Self {
            pipelines,
            globals,
            table,
            palette,
            frame_group,
            paint: None,
            paint_stride: (size_of::<PaintUniform>() as u64).next_multiple_of(alignment),
            table_staging: Vec::new(),
            palette_staging,
            palette_len: 0,
            paint_staging: Vec::new(),
            draws: Vec::new(),
            symbols,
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
                    size: NonZeroU64::new(size_of::<PaintUniform>() as u64),
                }),
            }],
        });
        self.paint = Some((buffer, group));
    }

    /// Writes the frame's uniforms for a target of `size` physical px: globals, the tile table, the palette (when it
    /// changed) and each layer's paint.
    fn write_uniforms(
        &mut self,
        ctx: &GpuContext,
        frame: &Frame,
        groups: &[Range<u32>],
        tile_count: u32,
        size: (u32, u32),
    ) {
        self.table_staging.clear();
        self.table_staging
            .extend(frame.tiles[..tile_count as usize].iter().map(|t| [t.offset[0], t.offset[1], t.px_per_unit, 1.0]));
        for group in groups {
            for (i, tile) in group.clone().enumerate() {
                self.table_staging[tile as usize][3] = clip_depth(i as u32 + 1);
            }
        }
        let px_to_clip = [2.0 / size.0.max(1) as f32, 2.0 / size.1.max(1) as f32];
        let globals = Globals { world: frame.world, pixel_ratio: frame.pixel_ratio, _pad: 0.0, px_to_clip };
        ctx.queue.write_buffer(&self.globals, 0, bytemuck::bytes_of(&globals));
        if !self.table_staging.is_empty() {
            ctx.queue.write_buffer(&self.table, 0, bytemuck::cast_slice(&self.table_staging));
        }

        // The palette only changes with the theme.
        let colors = &frame.palette[..frame.palette.len().min(MAX_PALETTE_COLORS)];
        if colors.len() != self.palette_len || self.palette_staging[1..=colors.len()] != *colors {
            self.palette_staging.truncate(1);
            self.palette_staging.extend_from_slice(colors);
            self.palette_staging.resize(PALETTE_SLOTS, WHITE);
            self.palette_len = colors.len();
            ctx.queue.write_buffer(&self.palette, 0, bytemuck::cast_slice(&self.palette_staging));
        }

        self.paint_staging.clear();
        for layer in frame.layers {
            let paint = match layer {
                LayerDraw::Background { color } => PaintUniform::background(*color),
                LayerDraw::Fill { paint, .. } => PaintUniform::fill(paint),
                LayerDraw::Line { paint, .. } => PaintUniform::line(paint),
                LayerDraw::Circle { paint, group, .. } => {
                    // The binding is a `PaintUniform` long; the rest of it stays zero.
                    let group_end = groups.get(*group as usize).map_or(0, |g| g.end);
                    let circle = CircleUniform::new(paint, group_end);
                    let mut uniform = PaintUniform::default();
                    bytemuck::bytes_of_mut(&mut uniform)[..size_of::<CircleUniform>()]
                        .copy_from_slice(bytemuck::bytes_of(&circle));
                    uniform
                }
            };
            self.paint_staging.extend_from_slice(bytemuck::bytes_of(&paint));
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
        self.write_uniforms(ctx, frame, &groups, tile_count, views.size);
        self.symbols.prepare(ctx, frame.symbols.as_ref(), frame.pixel_ratio);

        let Self { pipelines, frame_group, paint, paint_stride, draws: items, symbols, .. } = self;
        let pipelines: &Pipelines = pipelines;
        let (_, paint_group) = paint.as_ref().expect("ensured by write_uniforms");
        let [r, g, b, a] = frame.clear.map(f64::from);
        let mut pass = views.begin_pass(encoder, wgpu::Color { r: r * a, g: g * a, b: b * a, a });
        pass.set_bind_group(0, &*frame_group, &[]);
        pass.set_bind_group(1, paint_group, &[0]);
        let indexing = Indexing::new(pipelines);
        indexing.begin(&mut pass);
        let mut clipped_group: Option<u32> = None;
        let mut bound_page: Option<u32> = None;
        let mut next_cut = 0;

        for (layer_index, layer) in frame.layers.iter().enumerate() {
            // Labels below this layer, where the style puts it above symbol layers.
            if let Some(frame_symbols) = &frame.symbols
                && symbols.draw_cuts(&mut pass, &pipelines.symbols, frame_symbols.atlases, layer_index, &mut next_cut)
            {
                // They bound their own groups and instances. The clip depth is untouched: symbols neither test nor
                // write it.
                pass.set_bind_group(0, &*frame_group, &[]);
                pass.set_bind_group(1, paint_group, &[0]);
                indexing.begin(&mut pass);
                bound_page = None;
            }
            let paint_offset = (layer_index as u64 * *paint_stride) as u32;
            let (group, draws, kinds): (u32, _, fn(MeshKind) -> bool) = match layer {
                LayerDraw::Background { color } => {
                    if color[3] > 0.0 {
                        pass.set_pipeline(&pipelines.background);
                        pass.set_bind_group(1, paint_group, &[paint_offset]);
                        pass.draw(0..3, 0..1);
                    }
                    continue;
                }
                LayerDraw::Fill { group, paint, draws } if paint.is_visible() => (*group, draws, MeshKind::is_fill),
                LayerDraw::Line { group, paint, draws } if paint.is_visible() => (*group, draws, MeshKind::is_line),
                LayerDraw::Circle { group, paint, draws } if paint.is_visible() => (*group, draws, MeshKind::is_circle),
                LayerDraw::Fill { .. } | LayerDraw::Line { .. } | LayerDraw::Circle { .. } => continue,
            };
            let Some(tiles) = groups.get(group as usize) else { continue };
            collect(items, tiles, draws, kinds);
            if items.is_empty() {
                continue;
            }

            if let LayerDraw::Circle { .. } = layer {
                // Unclipped: no prepass needed. Circles of neighbouring tiles overlap (and shadow each other), so they
                // draw in the frame's tile order, not the order tiles happen to sit in the arena's pages (which
                // depends on when they arrived): the picture is the same however tiles load.
                items.sort_unstable_by_key(|d| (d.tile, d.kind, d.first));
                pass.set_bind_group(1, paint_group, &[paint_offset]);
                let circle = &pipelines.circle;
                draw_items(&mut pass, arena, &indexing, items, &mut bound_page, |k| &circle[circle_kind(k)]);
                continue;
            }
            if clipped_group != Some(group) {
                if clipped_group.is_some() {
                    pass.set_pipeline(&pipelines.clear_depth);
                    pass.draw(0..3, 0..1);
                }
                pass.set_pipeline(&pipelines.clip);
                indexing.draw_tiles(&mut pass, 0..6, tiles.clone());
                clipped_group = Some(group);
            }
            pass.set_bind_group(1, paint_group, &[paint_offset]);
            match layer {
                LayerDraw::Line { paint, .. }
                    if pipelines.blend_once
                        && (paint.is_translucent(frame.pixel_ratio)
                            || items.last().is_some_and(|d| d.kind == MeshKind::LinePaint)) =>
                {
                    let (mark, once) = (&pipelines.line_mark, &pipelines.line_once);
                    draw_items(&mut pass, arena, &indexing, items, &mut bound_page, |k| &mark[line_kind(k)]);
                    draw_items(&mut pass, arena, &indexing, items, &mut bound_page, |k| &once[line_kind(k)]);
                }
                LayerDraw::Line { .. } => {
                    let line = &pipelines.line;
                    draw_items(&mut pass, arena, &indexing, items, &mut bound_page, |k| &line[line_kind(k)]);
                }
                _ => {
                    let pick =
                        |k: MeshKind| if k == MeshKind::FillPaint { &pipelines.fill_paint } else { &pipelines.fill };
                    draw_items(&mut pass, arena, &indexing, items, &mut bound_page, pick);
                }
            }
        }

        if let Some(frame_symbols) = &frame.symbols {
            symbols.draw(&mut pass, &pipelines.symbols, frame_symbols.atlases, next_cut);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vertex_layouts_cover_their_strides() {
        for kind in MeshKind::ALL {
            let layout = vertex_layout(kind);
            let last = layout.attributes.last().expect("attributes");
            assert_eq!(last.offset + last.format.size(), layout.array_stride, "{kind:?}");
        }
    }

    #[test]
    fn shader_translates_to_glsl_es_300() {
        // GLES 3.0 devices have no base instance: they pass tiles with immediates (where wgpu offers them, which
        // enables the capability) or uniform offsets. Tiles: 12 entry points; circles: plain and per-feature vertex
        // shaders and the fragment shader.
        use naga::valid::Capabilities;
        for (tile_index, capabilities) in
            [(TileIndex::Immediate, Capabilities::IMMEDIATES), (TileIndex::UniformOffset, Capabilities::empty())]
        {
            for (layers, expected) in
                [(include_str!("shaders/tile.wgsl"), 12), (include_str!("shaders/circles.wgsl"), 3)]
            {
                let source = shader_source(tile_index, layers);
                let entry_points = crate::symbols::translate_to_gles(&source, capabilities);
                assert!(entry_points.as_ref().is_ok_and(|&n| n == expected), "{tile_index:?}: {entry_points:?}");
            }
        }
    }

    #[test]
    fn paint_uniform_matches_the_shader() {
        // premul, color, t, line, dash[4], dash_info: 9 vec4s.
        assert_eq!(size_of::<PaintUniform>(), 9 * 16);
        // color, stroke_color, shadow_color, size, shadow_offset, t[2], group: 8 vec4s.
        assert_eq!(size_of::<CircleUniform>(), 8 * 16);
        // world, then pixel_ratio at 64 and px_to_clip at 72 (a vec2 is 8-byte aligned).
        assert_eq!(size_of::<Globals>(), 80);
        assert_eq!(std::mem::offset_of!(Globals, px_to_clip), 72);
    }

    #[test]
    fn circle_uniforms_fold_opacity_and_find_the_group() {
        let paint = CirclePaint {
            color: [1.0, 0.0, 0.0, 0.5],
            opacity: 0.5,
            stroke_width: 2.0,
            stroke_opacity: 2.0,
            shadow: Some(CircleShadow::default()),
            ..CirclePaint::solid([0.0; 4], 6.0)
        };
        let uniform = CircleUniform::new(&paint, 7);
        assert_eq!(uniform.color, [1.0, 0.0, 0.0, 0.25]);
        assert_eq!(uniform.stroke_color, [0.0, 0.0, 0.0, 1.0], "opacities are clamped to 0–1");
        assert_eq!(uniform.shadow_color, [0.0, 0.0, 0.0, 0.25]);
        assert_eq!(uniform.size, [6.0, 2.0, 0.0, 4.0]);
        assert_eq!(uniform.shadow_offset[..2], [0.0, 1.0]);
        assert_eq!(uniform.group[0], 7);
        // Without a shadow, the shader sees a transparent one.
        let plain = CircleUniform::new(&CirclePaint::default(), 0);
        assert_eq!((plain.shadow_color[3], plain.size[3]), (0.0, 0.0));
    }

    #[test]
    fn circle_visibility() {
        let circle = CirclePaint::solid([0.0, 0.0, 0.0, 1.0], 4.0);
        assert!(circle.is_visible());
        assert!(!CirclePaint { radius: 0.0, ..circle }.is_visible());
        // A stroke alone shows, around a radius of 0 too.
        let ring = CirclePaint { opacity: 0.0, stroke_width: 2.0, ..circle };
        assert!(ring.is_visible() && CirclePaint { radius: 0.0, ..ring }.is_visible());
        assert!(!CirclePaint { stroke_opacity: 0.0, ..ring }.is_visible());
        // So does a shadow alone.
        let shadow = CirclePaint { opacity: 0.0, shadow: Some(CircleShadow::default()), ..circle };
        assert!(shadow.is_visible());
        assert!(
            !CirclePaint { shadow: Some(CircleShadow { color: [0.0; 4], ..CircleShadow::default() }), ..shadow }
                .is_visible()
        );
    }

    #[test]
    fn dash_patterns() {
        let (dashes, info) = dash_uniform(Some(&Dash::new(&[2.0, 1.0])));
        assert_eq!(info, [1.0, 3.0, 2.0 / 3.0, 0.0]);
        assert_eq!(dashes[0][..2], [0.0, 2.0]);

        // Odd lists repeat: [2, 1, 3] is 2 on, 1 off, 3 on, 2 off, 1 on, 3 off.
        let (dashes, info) = dash_uniform(Some(&Dash::new(&[2.0, 1.0, 3.0])));
        assert_eq!(info, [3.0, 12.0, 6.0 / 12.0, 0.0]);
        assert_eq!(dashes[0], [0.0, 2.0, 3.0, 6.0]);
        assert_eq!(dashes[1][..2], [8.0, 9.0]);

        // The longest odd list: 7 × 2 entries, 7 dashes.
        let (dashes, info) = dash_uniform(Some(&Dash::new(&[1.0; 7])));
        assert_eq!(info[..2], [7.0, 14.0]);
        assert_eq!(dashes[3][..2], [12.0, 13.0]);

        // No pattern, no length, or nothing usable: solid.
        for dash in [None, Some(Dash::new(&[])), Some(Dash::new(&[0.0, 0.0])), Some(Dash::new(&[f32::NAN]))] {
            assert_eq!(dash_uniform(dash.as_ref()).1[0], 0.0, "{dash:?}");
        }
        // Zero-length dashes with gaps: dashes of no length (drawn as nothing), not solid.
        assert_eq!(dash_uniform(Some(&Dash::new(&[0.0, 2.0]))).1, [1.0, 2.0, 0.0, 0.0]);
        // Negative and infinite lengths count as 0; counts past 8 are ignored.
        assert_eq!(dash_uniform(Some(&Dash::new(&[-1.0, 2.0, f32::INFINITY, 1.0]))).1, [2.0, 3.0, 0.0, 0.0]);
        let long = Dash { lengths: [1.0; 8], count: 200, round: false };
        assert_eq!(dash_uniform(Some(&long)).1[..2], [4.0, 8.0]);

        // Round ends: zero-length dashes are dots a width long, so [0, 2] inks half the line; longer dashes are capped
        // at all of it.
        assert_eq!(dash_uniform(Some(&Dash::new(&[0.0, 2.0]).rounded())).1, [1.0, 2.0, 0.5, 1.0]);
        assert_eq!(dash_uniform(Some(&Dash::new(&[2.0, 0.5]).rounded())).1, [1.0, 2.5, 1.0, 1.0]);
        // Still nothing to draw without a period.
        assert_eq!(dash_uniform(Some(&Dash::new(&[0.0, 0.0]).rounded())).1[0], 0.0);
    }

    #[test]
    fn line_translucency() {
        let line = LinePaint::solid([0.0, 0.0, 0.0, 1.0], 2.0);
        assert!(!line.is_translucent(1.0));
        assert!(LinePaint { opacity: 0.5, ..line }.is_translucent(1.0));
        assert!(LinePaint { color: [0.0, 0.0, 0.0, 0.9], ..line }.is_translucent(1.0));
        assert!(LinePaint { blur: 1.0, ..line }.is_translucent(1.0));
        // Thinner than a physical px: faded.
        assert!(LinePaint { width: 0.4, ..line }.is_translucent(2.0));
        assert!(!LinePaint { width: 0.5, ..line }.is_translucent(2.0));
        assert!(!LinePaint { width: 0.0, ..line }.is_visible());
        assert!(!LinePaint { opacity: 0.0, ..line }.is_visible());
    }

    #[test]
    fn eight_bit_alpha() {
        assert!(has_alpha_8(wgpu::TextureFormat::Rgba8Unorm));
        assert!(has_alpha_8(wgpu::TextureFormat::Bgra8Unorm));
        assert!(!has_alpha_8(wgpu::TextureFormat::Rgb10a2Unorm));
    }
}

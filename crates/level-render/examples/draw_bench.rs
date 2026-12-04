//! Measures what it costs to encode a map frame, for the production renderer and for alternative ways to issue the
//! draws (docs/PLAN.md §4.9):
//!
//! - **renderer**: `MapRenderer` as shipped: shared geometry pages, one bare draw per tile per layer, the tile passed
//!   as the instance index, depth clipping.
//! - **concatenated**: one draw per layer across all tiles, with each layer's indices of all tiles stored
//!   contiguously and a tile slot in every vertex (needs the indices re-copied when the visible tiles change).
//! - **indirect**: one `multi_draw_indexed_indirect` per layer, one entry per tile.
//! - **loop**: bare draws per tile per layer, like the renderer, in a minimal hand-written form.
//!
//! (The first design, one draw per tile per layer with its own buffers, bind group offset and stencil reference,
//! measured 0.5–2.6 ms here, against 0.12–0.46 ms for these.)
//!
//! A second table measures the renderer by layer kind (fills, opaque lines, translucent lines, which draw twice) for
//! each way of passing the tile to the shader (`TileIndex`): `first_instance`, and the per-draw immediates and uniform
//! offsets that devices without base instances use.
//!
//! A third measures symbols: glyph quads with halos in batches across atlas pages, and text background boxes, with
//! their instances written every frame (as placement and fades change them).
//!
//! Geometry is kept small so the numbers show the CPU cost of encoding and submitting, which is what differs.
//!
//! Run: `cargo run --release -p level-render --example draw_bench [-- --backend vulkan|gles|dx12|metal]`.
//! On Android, build it with cargo ndk, `adb push` it and run it from `adb shell`.

// `[0..n]` is one clip group spanning n tiles, not a list of numbers.
#![allow(clippy::single_range_in_vec_init)]

use std::num::NonZeroU64;
use std::ops::Range;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytemuck::{Pod, Zeroable};
use level_geometry::{LineJoin, LineStyle, LineTessellator, LineVertex};
use level_render::{
    AtlasPage, BackendChoice, BoxInstance, COLOR_FORMAT, FillPaint, FirstInstance, Frame, FrameTile, GeometryAllocator,
    GeometryArena, GpuContext, GpuOptions, LayerDraw, LinePaint, MapRenderer, MeshKind, OffscreenTarget, PageWrite,
    Pipelines, QuadBatch, QuadInstance, SymbolAtlases, SymbolFrame, TILE_EXTENT, TileDraw, TileMesh,
};
use wgpu::util::DeviceExt;

const WIDTH: u32 = 1080;
const HEIGHT: u32 = 2400;
/// Triangles per tile per layer: enough to be real draws, small enough that the GPU isn't the bottleneck.
const TRIANGLES: u32 = 48;
const WARMUP: usize = 30;
const FRAMES: usize = 300;
const MAX_SLOTS: usize = 64;
const DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth16Unorm;

/// (tiles, layers with data)
const SCENARIOS: [(u32, u32); 4] = [(16, 30), (24, 30), (24, 60), (40, 60)];

fn main() {
    let backend = match std::env::args().skip_while(|a| a != "--backend").nth(1).as_deref() {
        Some("vulkan") => BackendChoice::Vulkan,
        Some("gles") => BackendChoice::Gles,
        Some("dx12") => BackendChoice::Dx12,
        Some("metal") => BackendChoice::Metal,
        _ => BackendChoice::Auto,
    };
    let ctx = GpuContext::new(&GpuOptions { backend, ..Default::default() }).expect("GPU");
    println!(
        "{} on {:?}, {}x MSAA, {WIDTH}x{HEIGHT}, {TRIANGLES} triangles per tile-layer, median of {FRAMES} frames",
        ctx.info.name, ctx.info.backend, ctx.caps.sample_count
    );
    let cell = |(cpu, total): (Duration, Duration)| format!("{:>6.3} / {:>6.3}", ms(cpu), ms(total));
    let indirect = ctx.adapter.get_downlevel_capabilities().flags.contains(wgpu::DownlevelFlags::INDIRECT_EXECUTION);
    println!("encode / frame, ms (CPU to submit / until the GPU is done), fills:");
    println!(
        "{:>5} {:>6} | {:>15} | {:>15} | {:>15} | {:>15}",
        "tiles", "layers", "renderer", "concatenated", "indirect", "loop"
    );
    for (tiles, layers) in SCENARIOS {
        let scene = Scene::new(tiles, layers);
        let production = Production::new(&ctx, &scene);
        let batched = Batched::new(&ctx, &scene);
        let a = measure(&ctx, |encoder| production.encode(&ctx, encoder, &scene, Layers::Fills));
        let b = measure(&ctx, |encoder| batched.encode(&ctx, encoder, &scene, Mode::Concatenated));
        let c = indirect.then(|| measure(&ctx, |encoder| batched.encode(&ctx, encoder, &scene, Mode::Indirect)));
        let d = measure(&ctx, |encoder| batched.encode(&ctx, encoder, &scene, Mode::Loop));
        println!(
            "{tiles:>5} {layers:>6} | {} | {} | {:>15} | {}",
            cell(a),
            cell(b),
            c.map_or_else(|| "unsupported".to_owned(), cell),
            cell(d)
        );
    }
    println!(
        "renderer and loop: {0}×{1} bare draws + 1. concatenated: {1}+1 draws. indirect: {1} multi-draws of {0}.",
        "tiles", "layers"
    );
    drop(ctx);

    println!("\nrenderer by layer kind and tile index, ms (CPU to submit / until the GPU is done):");
    println!(
        "{:>13} {:>5} {:>6} | {:>15} | {:>15} | {:>17}",
        "tile index", "tiles", "layers", "fills", "lines", "translucent lines"
    );
    for first_instance in [FirstInstance::Auto, FirstInstance::Emulate, FirstInstance::EmulateWithUniformOffsets] {
        let ctx = GpuContext::new(&GpuOptions { backend, first_instance, ..Default::default() }).expect("GPU");
        let mode = format!("{:?}", ctx.caps.tile_index);
        for (tiles, layers) in SCENARIOS {
            let scene = Scene::new(tiles, layers);
            let production = Production::new(&ctx, &scene);
            let [fills, lines, translucent] = [Layers::Fills, Layers::Lines, Layers::TranslucentLines]
                .map(|kind| measure(&ctx, |encoder| production.encode(&ctx, encoder, &scene, kind)));
            println!(
                "{mode:>13} {tiles:>5} {layers:>6} | {} | {} | {:>17}",
                cell(fills),
                cell(lines),
                cell(translucent)
            );
        }
    }
    println!("translucent lines draw each tile-layer twice (see map.rs).");

    println!("\nsymbols, ms (CPU to submit / until the GPU is done):");
    println!("{:>6} {:>7} {:>5} | {:>15}", "glyphs", "batches", "boxes", "symbols");
    let ctx = GpuContext::new(&GpuOptions { backend, ..Default::default() }).expect("GPU");
    for (glyphs, batches, boxes) in SYMBOL_SCENARIOS {
        let symbols = Symbols::new(&ctx, glyphs, batches, boxes);
        println!(
            "{glyphs:>6} {batches:>7} {boxes:>5} | {}",
            cell(measure(&ctx, |encoder| symbols.encode(&ctx, encoder)))
        );
    }
    println!("each batch is one draw of its fills and, on SDF pages, one of its halos (see symbols.rs).");
}

/// (glyphs, batches, boxes): a quiet street view, a dense downtown, and far past what placement lets through.
const SYMBOL_SCENARIOS: [(u32, u32, u32); 3] = [(500, 8, 10), (2000, 24, 40), (8000, 64, 150)];
/// Glyph pages the batches cycle through, 1024² like level_text's default.
const SYMBOL_PAGES: u16 = 4;

/// A frame of nothing but symbols: glyph quads (a 32 × 36 texel region of each page, rotated and haloed like line
/// labels) spread over the target in batches cycling through the pages, and boxes.
struct Symbols {
    target: OffscreenTarget,
    renderer: std::cell::RefCell<MapRenderer>,
    arena: GeometryArena,
    atlases: SymbolAtlases,
    quads: Vec<QuadInstance>,
    batches: Vec<QuadBatch>,
    boxes: Vec<BoxInstance>,
}

impl Symbols {
    fn new(ctx: &GpuContext, glyphs: u32, batches: u32, boxes: u32) -> Self {
        let target = OffscreenTarget::new(ctx, WIDTH, HEIGHT);
        let pipelines = Arc::new(Pipelines::new(ctx, target.format()));
        let mut atlases = SymbolAtlases::new(ctx);
        let glyph = [191u8; 32 * 36];
        for page in 0..SYMBOL_PAGES {
            let write = PageWrite {
                page: AtlasPage::Glyph(page),
                page_size: 1024,
                x: 0,
                y: 0,
                width: 32,
                height: 36,
                data: &glyph,
            };
            atlases.write(ctx, &write).expect("atlas page");
        }
        let per_batch = glyphs.div_ceil(batches);
        let quads = (0..glyphs)
            .map(|i| QuadInstance {
                center: [(i * 37 % WIDTH) as f32, (i * 53 % HEIGHT) as f32],
                rect: [0, 0, 32, 36],
                angle: QuadInstance::encode_angle(i as f32 * 0.1),
                scale: QuadInstance::encode_scale(0.5),
                color: [30, 30, 30, 255],
                halo: [255, 255, 255, 255],
                halo_width: 12,
                ..QuadInstance::default()
            })
            .collect();
        let batches = (0..batches)
            .map(|b| QuadBatch {
                atlas: AtlasPage::Glyph((b % u32::from(SYMBOL_PAGES)) as u16),
                instances: (b * per_batch).min(glyphs)..((b + 1) * per_batch).min(glyphs),
            })
            .collect();
        let boxes = (0..boxes)
            .map(|i| BoxInstance {
                center: [(i * 97 % WIDTH) as f32, (i * 71 % HEIGHT) as f32],
                half_size: [30.0, 10.0],
                radius: 10.0,
                color: [43, 108, 176, 255],
                shadow_color: [0, 0, 0, 51],
                shadow_offset: [0.0, 1.0],
                shadow_blur: 3.0,
                ..BoxInstance::default()
            })
            .collect();
        let renderer = std::cell::RefCell::new(MapRenderer::new(ctx, pipelines));
        Self { target, renderer, arena: GeometryArena::new(GeometryAllocator::new()), atlases, quads, batches, boxes }
    }

    fn encode(&self, ctx: &GpuContext, encoder: &mut wgpu::CommandEncoder) {
        let (sx, sy) = (2.0 / WIDTH as f32, 2.0 / HEIGHT as f32);
        let frame = Frame {
            clear: [0.95, 0.95, 0.95, 1.0],
            pixel_ratio: 1.0,
            world: [[sx, 0.0, 0.0, 0.0], [0.0, -sy, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [-1.0, 1.0, 0.0, 1.0]],
            palette: &[],
            tiles: &[],
            groups: &[],
            layers: &[],
            symbols: Some(SymbolFrame {
                atlases: &self.atlases,
                viewport: [WIDTH as f32, HEIGHT as f32],
                boxes: &self.boxes,
                quads: &self.quads,
                batches: &self.batches,
                below_puck: self.batches.len(),
                cuts: &[],
                puck: &[],
            }),
        };
        self.renderer.borrow_mut().render(ctx, &self.arena, encoder, &self.target.views(), &frame);
    }
}

/// How the batched renderer issues each layer.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// One draw over the layer's indices of every tile, stored contiguously (needs re-copying when tiles change).
    Concatenated,
    /// One `multi_draw_indexed_indirect` per layer, one entry per tile; tiles stay where they were uploaded.
    Indirect,
    /// One bare `draw_indexed` per tile per layer (the fallback without indirect draws, e.g. GLES 3.0).
    Loop,
}

/// What the production renderer draws.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Layers {
    Fills,
    /// Opaque lines, one pass.
    Lines,
    /// Half-transparent lines, which blend once per pixel in two passes.
    TranslucentLines,
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1e3
}

/// Median CPU time to encode and submit a frame, and median time until the GPU has finished it.
fn measure(ctx: &GpuContext, mut encode: impl FnMut(&mut wgpu::CommandEncoder)) -> (Duration, Duration) {
    let mut cpu = Vec::with_capacity(FRAMES);
    let mut total = Vec::with_capacity(FRAMES);
    for i in 0..WARMUP + FRAMES {
        let start = Instant::now();
        let mut encoder = ctx.device.create_command_encoder(&Default::default());
        encode(&mut encoder);
        ctx.queue.submit([encoder.finish()]);
        let submitted = start.elapsed();
        ctx.device.poll(wgpu::PollType::wait_indefinitely()).expect("GPU finished");
        if i >= WARMUP {
            cpu.push(submitted);
            total.push(start.elapsed());
        }
    }
    cpu.sort();
    total.sort();
    (cpu[FRAMES / 2], total[FRAMES / 2])
}

/// A grid of tiles over the target, each with `layers` layers of small triangles, and as many layers of short lines.
struct Scene {
    tiles: u32,
    layers: u32,
    matrices: Vec<[[f32; 4]; 4]>,
    /// Per tile: vertices of all its layers (layer-major).
    vertices: Vec<Vec<[i16; 2]>>,
    /// Per tile: line geometry of all its layers.
    lines: Vec<TileLines>,
}

/// One tile's line geometry: all its layers in one buffer, and each layer's index range.
struct TileLines {
    vertices: Vec<LineVertex>,
    indices: Vec<u32>,
    layers: Vec<Range<u32>>,
}

impl Scene {
    fn new(tiles: u32, layers: u32) -> Self {
        let columns = (tiles as f32).sqrt().ceil() as u32;
        let rows = tiles.div_ceil(columns);
        let e = TILE_EXTENT as f32;
        let matrices = (0..tiles)
            .map(|t| {
                let (cx, cy) = ((t % columns) as f32, (t / columns) as f32);
                let (w, h) = (2.0 / columns as f32, 2.0 / rows as f32);
                let (x0, y1) = (-1.0 + cx * w, 1.0 - cy * h);
                [[w / e, 0.0, 0.0, 0.0], [0.0, -h / e, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [x0, y1, 0.5, 1.0]]
            })
            .collect();
        let mut seed = 0x9E37_79B9_7F4A_7C15_u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % 4000) as i16 + 48
        };
        let vertices = (0..tiles)
            .map(|_| {
                (0..layers * TRIANGLES)
                    .flat_map(|_| {
                        let (x, y) = (next(), next());
                        [[x, y], [x + 40, y], [x, y + 40]]
                    })
                    .collect()
            })
            .collect();
        // Lines: per layer, zigzags with round joins adding up to about as many triangles as the fills.
        let mut tessellator = LineTessellator::new();
        let style = LineStyle::new(LineJoin::Round, level_geometry::LineCap::Butt);
        let lines = (0..tiles)
            .map(|_| {
                let mut buffers = level_geometry::LineBuffers::new();
                let layers = (0..layers)
                    .map(|_| {
                        let start = buffers.indices.len() as u32;
                        while buffers.indices.len() as u32 - start < TRIANGLES * 3 {
                            let (x, y) = (i32::from(next()), i32::from(next()));
                            let zigzag = [[x, y], [x + 60, y + 40], [x + 120, y], [x + 180, y + 40]];
                            tessellator.tessellate(&zigzag, false, &style, &mut buffers);
                        }
                        start..buffers.indices.len() as u32
                    })
                    .collect();
                TileLines { vertices: buffers.vertices, indices: buffers.indices, layers }
            })
            .collect();
        Self { tiles, layers, matrices, vertices, lines }
    }

    fn layer_indices(&self, layer: u32) -> Range<u32> {
        let per_layer = TRIANGLES * 3;
        layer * per_layer..(layer + 1) * per_layer
    }
}

/// The production renderer ([`MapRenderer`]): shared geometry pages, bare draws per tile, depth clipping.
struct Production {
    target: OffscreenTarget,
    renderer: std::cell::RefCell<MapRenderer>,
    arena: GeometryArena,
    fills: Vec<TileMesh>,
    lines: Vec<TileMesh>,
}

impl Production {
    fn new(ctx: &GpuContext, scene: &Scene) -> Self {
        let target = OffscreenTarget::new(ctx, WIDTH, HEIGHT);
        let pipelines = Arc::new(Pipelines::new(ctx, target.format()));
        let mut arena = GeometryArena::new(GeometryAllocator::new());
        let fills = scene
            .vertices
            .iter()
            .map(|v| {
                let indices: Vec<u32> = (0..v.len() as u32).collect();
                let prepared = arena.allocator().prepare_fill(v.clone(), indices).expect("triangles");
                arena.upload(ctx, prepared)
            })
            .collect();
        let lines = scene
            .lines
            .iter()
            .map(|lines| {
                let (vertices, indices) = (lines.vertices.clone(), lines.indices.clone());
                let prepared = arena.allocator().prepare(MeshKind::Line, vertices, indices).expect("triangles");
                arena.upload(ctx, prepared)
            })
            .collect();
        Self { target, renderer: std::cell::RefCell::new(MapRenderer::new(ctx, pipelines)), arena, fills, lines }
    }

    fn encode(&self, ctx: &GpuContext, encoder: &mut wgpu::CommandEncoder, scene: &Scene, kind: Layers) {
        // The same grid as the other variants, in world px = physical px.
        let columns = (scene.tiles as f32).sqrt().ceil() as u32;
        let rows = scene.tiles.div_ceil(columns);
        let side = (WIDTH as f32 / columns as f32).min(HEIGHT as f32 / rows as f32);
        let tiles: Vec<FrameTile> = (0..scene.tiles)
            .map(|t| FrameTile {
                offset: [(t % columns) as f32 * side, (t / columns) as f32 * side],
                px_per_unit: side / TILE_EXTENT as f32,
            })
            .collect();
        let color = |l: u32| [0.2 + l as f32 * 0.01, 0.3, 0.4, 1.0];
        let layers: Vec<LayerDraw> = (0..scene.layers)
            .map(|l| match kind {
                Layers::Fills => LayerDraw::Fill {
                    group: 0,
                    paint: FillPaint::solid(color(l)),
                    draws: (0..scene.tiles)
                        .map(|t| TileDraw { tile: t, mesh: &self.fills[t as usize], indices: scene.layer_indices(l) })
                        .collect(),
                },
                Layers::Lines | Layers::TranslucentLines => LayerDraw::Line {
                    group: 0,
                    paint: LinePaint {
                        opacity: if kind == Layers::Lines { 1.0 } else { 0.5 },
                        ..LinePaint::solid(color(l), 2.0)
                    },
                    draws: (0..scene.tiles)
                        .map(|t| TileDraw {
                            tile: t,
                            mesh: &self.lines[t as usize],
                            indices: scene.lines[t as usize].layers[l as usize].clone(),
                        })
                        .collect(),
                },
            })
            .collect();
        let (sx, sy) = (2.0 / WIDTH as f32, 2.0 / HEIGHT as f32);
        let groups = [0..scene.tiles];
        let frame = Frame {
            clear: [0.95, 0.95, 0.95, 1.0],
            pixel_ratio: 1.0,
            world: [[sx, 0.0, 0.0, 0.0], [0.0, -sy, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [-1.0, 1.0, 0.0, 1.0]],
            palette: &[],
            tiles: &tiles,
            groups: &groups,
            layers: &layers,
            symbols: None,
        };
        self.renderer.borrow_mut().render(ctx, &self.arena, encoder, &self.target.views(), &frame);
    }
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct TileTable {
    matrices: [[[f32; 4]; 4]; MAX_SLOTS],
    depth: [[f32; 4]; MAX_SLOTS / 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Vertex {
    pos: [i16; 2],
    slot: [u16; 2],
}

const BATCHED_WGSL: &str = r"
struct Tiles { matrices: array<mat4x4<f32>, 64>, depth: array<vec4<f32>, 16> };
struct Paint { color: vec4<f32> };
@group(0) @binding(0) var<uniform> tiles: Tiles;
@group(1) @binding(0) var<uniform> paint: Paint;

fn place(slot: u32, pos: vec2<f32>) -> vec4<f32> {
    let p = tiles.matrices[slot] * vec4<f32>(pos, 0.0, 1.0);
    // The clip id as depth, at the centre of a Depth16Unorm step so rounding can never change it.
    return vec4<f32>(p.xy, tiles.depth[slot / 4u][slot % 4u] * p.w, p.w);
}

@vertex fn vs_layer(@location(0) pos: vec2<i32>, @location(1) slot: vec2<u32>) -> @builtin(position) vec4<f32> {
    return place(slot.x, vec2<f32>(pos));
}

@vertex fn vs_clip(@builtin(vertex_index) v: u32, @builtin(instance_index) slot: u32) -> @builtin(position) vec4<f32> {
    let e = 4096.0;
    var corners = array<vec2<f32>, 6>(vec2(0.0, 0.0), vec2(e, 0.0), vec2(0.0, e), vec2(0.0, e), vec2(e, 0.0), vec2(e, e));
    return place(slot, corners[v]);
}

@fragment fn fs_layer() -> @location(0) vec4<f32> { return paint.color; }
@fragment fn fs_clip() -> @location(0) vec4<f32> { return vec4<f32>(0.0); }
";

struct Batched {
    color: wgpu::TextureView,
    resolve: Option<wgpu::TextureView>,
    depth: wgpu::TextureView,
    clip: wgpu::RenderPipeline,
    layer: wgpu::RenderPipeline,
    table: wgpu::Buffer,
    table_group: wgpu::BindGroup,
    paint: wgpu::Buffer,
    paint_group: wgpu::BindGroup,
    paint_stride: u64,
    vertices: wgpu::Buffer,
    /// Layer-major: each layer's indices of all tiles, contiguous.
    indices: wgpu::Buffer,
    /// Tile-major, as uploaded: each tile's indices of all its layers.
    tile_indices: wgpu::Buffer,
    /// Indirect draw arguments, layer-major: one entry per tile for each layer. Rewritten every frame.
    args: wgpu::Buffer,
    /// Where each tile's indices start in `tile_indices`.
    tile_starts: Vec<u32>,
}

impl Batched {
    fn new(ctx: &GpuContext, scene: &Scene) -> Self {
        let device = &ctx.device;
        let samples = ctx.caps.sample_count;
        let texture = |format, samples, usage| {
            device
                .create_texture(&wgpu::TextureDescriptor {
                    label: None,
                    size: wgpu::Extent3d { width: WIDTH, height: HEIGHT, depth_or_array_layers: 1 },
                    mip_level_count: 1,
                    sample_count: samples,
                    dimension: wgpu::TextureDimension::D2,
                    format,
                    usage,
                    view_formats: &[],
                })
                .create_view(&Default::default())
        };
        let attachment = wgpu::TextureUsages::RENDER_ATTACHMENT;
        let color = texture(COLOR_FORMAT, samples, attachment);
        let resolve = (samples > 1).then(|| texture(COLOR_FORMAT, 1, attachment | wgpu::TextureUsages::COPY_SRC));
        let depth = texture(DEPTH_FORMAT, samples, attachment);

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("batched"),
            source: wgpu::ShaderSource::Wgsl(BATCHED_WGSL.into()),
        });
        let uniform_layout = |size: usize| {
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: None,
                entries: &[wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: size == 16,
                        min_binding_size: NonZeroU64::new(size as u64),
                    },
                    count: None,
                }],
            })
        };
        let table_layout = uniform_layout(size_of::<TileTable>());
        let paint_layout = uniform_layout(16);
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[Some(&table_layout), Some(&paint_layout)],
            immediate_size: 0,
        });
        let multisample = wgpu::MultisampleState { count: samples, ..Default::default() };
        let pipeline = |vs: &str, fs: &str, buffers: &[Option<wgpu::VertexBufferLayout>], write: bool, compare| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: None,
                layout: Some(&layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some(vs),
                    compilation_options: Default::default(),
                    buffers,
                },
                primitive: Default::default(),
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: DEPTH_FORMAT,
                    depth_write_enabled: Some(write),
                    depth_compare: Some(compare),
                    stencil: Default::default(),
                    bias: Default::default(),
                }),
                multisample,
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some(fs),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: COLOR_FORMAT,
                        blend: write
                            .then_some(wgpu::BlendState::REPLACE)
                            .or(Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING)),
                        write_mask: if write { wgpu::ColorWrites::empty() } else { wgpu::ColorWrites::ALL },
                    })],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let vertex_layout = wgpu::VertexBufferLayout {
            array_stride: size_of::<Vertex>() as u64,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &wgpu::vertex_attr_array![0 => Sint16x2, 1 => Uint16x2],
        };
        let clip = pipeline("vs_clip", "fs_clip", &[], true, wgpu::CompareFunction::Less);
        let layer = pipeline("vs_layer", "fs_layer", &[Some(vertex_layout)], false, wgpu::CompareFunction::Equal);

        let table = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: size_of::<TileTable>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let paint_stride = u64::from(ctx.caps.uniform_offset_alignment.max(16));
        let paint = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: paint_stride * u64::from(scene.layers),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let group = |layout, buffer: &wgpu::Buffer, size| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: None,
                layout,
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer,
                        offset: 0,
                        size: NonZeroU64::new(size),
                    }),
                }],
            })
        };
        let table_group = group(&table_layout, &table, size_of::<TileTable>() as u64);
        let paint_group = group(&paint_layout, &paint, 16);

        // One shared buffer; indices grouped by layer so each layer is one contiguous range over all tiles.
        let mut vertices = Vec::new();
        let mut bases = Vec::new();
        for (t, tile) in scene.vertices.iter().enumerate() {
            bases.push(vertices.len() as u32);
            vertices.extend(tile.iter().map(|&pos| Vertex { pos, slot: [t as u16, 0] }));
        }
        let mut indices = Vec::new();
        for l in 0..scene.layers {
            for &base in &bases {
                indices.extend(scene.layer_indices(l).map(|i| base + i));
            }
        }
        let vertices = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: None,
            contents: bytemuck::cast_slice(&vertices),
            usage: wgpu::BufferUsages::VERTEX,
        });
        let indices = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: None,
            contents: bytemuck::cast_slice(&indices),
            usage: wgpu::BufferUsages::INDEX,
        });
        let mut tile_indices = Vec::new();
        let mut tile_starts = Vec::new();
        for &base in &bases {
            tile_starts.push(tile_indices.len() as u32);
            tile_indices.extend((0..scene.layers * TRIANGLES * 3).map(|i| base + i));
        }
        let tile_indices = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: None,
            contents: bytemuck::cast_slice(&tile_indices),
            usage: wgpu::BufferUsages::INDEX,
        });
        let args = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: u64::from(scene.layers * scene.tiles) * size_of::<wgpu::util::DrawIndexedIndirectArgs>() as u64,
            usage: wgpu::BufferUsages::INDIRECT | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Self {
            color,
            resolve,
            depth,
            clip,
            layer,
            table,
            table_group,
            paint,
            paint_group,
            paint_stride,
            vertices,
            indices,
            tile_indices,
            args,
            tile_starts,
        }
    }

    fn encode(&self, ctx: &GpuContext, encoder: &mut wgpu::CommandEncoder, scene: &Scene, mode: Mode) {
        // Per frame: the tile table and the layers' paint, like the per-tile renderer's uniforms.
        let mut table = TileTable::zeroed();
        for (slot, matrix) in scene.matrices.iter().enumerate() {
            table.matrices[slot] = *matrix;
            table.depth[slot / 4][slot % 4] = (f32::from(60_000 - slot as u16) + 0.5) / 65_535.0;
        }
        ctx.queue.write_buffer(&self.table, 0, bytemuck::bytes_of(&table));
        let mut paint = vec![0u8; (self.paint_stride * u64::from(scene.layers)) as usize];
        for l in 0..scene.layers as usize {
            let color = [0.2 + l as f32 * 0.01, 0.3, 0.4, 1.0];
            let at = l * self.paint_stride as usize;
            paint[at..at + 16].copy_from_slice(bytemuck::bytes_of(&color));
        }
        ctx.queue.write_buffer(&self.paint, 0, &paint);
        let per_tile_layer = TRIANGLES * 3;
        if mode == Mode::Indirect {
            // Per frame, like a real renderer whose visible tiles change: one entry per tile per layer.
            let args: Vec<u8> = (0..scene.layers)
                .flat_map(|l| {
                    self.tile_starts.iter().flat_map(move |&start| {
                        wgpu::util::DrawIndexedIndirectArgs {
                            index_count: per_tile_layer,
                            instance_count: 1,
                            first_index: start + l * per_tile_layer,
                            base_vertex: 0,
                            first_instance: 0,
                        }
                        .as_bytes()
                        .to_vec()
                    })
                })
                .collect();
            ctx.queue.write_buffer(&self.args, 0, &args);
        }

        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: None,
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &self.color,
                depth_slice: None,
                resolve_target: self.resolve.as_ref(),
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::WHITE),
                    store: if self.resolve.is_some() { wgpu::StoreOp::Discard } else { wgpu::StoreOp::Store },
                },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &self.depth,
                depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(1.0), store: wgpu::StoreOp::Discard }),
                stencil_ops: None,
            }),
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_bind_group(0, &self.table_group, &[]);
        pass.set_bind_group(1, &self.paint_group, &[0]);
        pass.set_pipeline(&self.clip);
        pass.draw(0..6, 0..scene.tiles);
        pass.set_pipeline(&self.layer);
        pass.set_vertex_buffer(0, self.vertices.slice(..));
        let indices = if mode == Mode::Concatenated { &self.indices } else { &self.tile_indices };
        pass.set_index_buffer(indices.slice(..), wgpu::IndexFormat::Uint32);
        let args_size = size_of::<wgpu::util::DrawIndexedIndirectArgs>() as u64;
        for l in 0..scene.layers {
            pass.set_bind_group(1, &self.paint_group, &[(u64::from(l) * self.paint_stride) as u32]);
            match mode {
                Mode::Concatenated => {
                    let per_layer = scene.tiles * per_tile_layer;
                    pass.draw_indexed(l * per_layer..(l + 1) * per_layer, 0, 0..1);
                }
                Mode::Indirect => {
                    let offset = u64::from(l * scene.tiles) * args_size;
                    pass.multi_draw_indexed_indirect(&self.args, offset, scene.tiles);
                }
                Mode::Loop => {
                    for &start in &self.tile_starts {
                        let first = start + l * per_tile_layer;
                        pass.draw_indexed(first..first + per_tile_layer, 0, 0..1);
                    }
                }
            }
        }
    }
}

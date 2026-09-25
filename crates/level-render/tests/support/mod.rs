//! What the render tests share: a software GPU for each way draws can pass their tile to the shader, meshes, frames,
//! and analytic pixel checks.
//!
//! Every scene is drawn once per [`FirstInstance`] mode (bare draws with `first_instance`, per-draw immediates,
//! per-draw uniform offsets), and the images must agree to the byte: the fallbacks devices without base instances
//! use are tested by every test.
//!
//! Each test file uses a different part of this module.
#![allow(dead_code)]

use std::path::PathBuf;

use bytemuck::Pod;
use level_geometry::{LineBuffers, LineStyle, LineTessellator, LineVertex};
use level_render::{
    FirstInstance, Frame, FrameTile, GeometryAllocator, GeometryArena, GpuContext, GpuOptions, Image, LayerDraw,
    MapRenderer, MeshKind, OffscreenTarget, Pipelines, TileDraw, TileIndex, TileMesh,
};

pub const WHITE: [f32; 4] = [1.0, 1.0, 1.0, 1.0];
pub const BLACK: [f32; 4] = [0.0, 0.0, 0.0, 1.0];

/// Tile units per px for a tile placed with [`tile`]: a 256 px tile at the target's origin.
pub const UNITS: f32 = 16.0;

/// A software GPU and its geometry.
pub struct Gpu {
    pub ctx: GpuContext,
    pub arena: GeometryArena,
}

impl Gpu {
    pub fn new(first_instance: FirstInstance) -> Self {
        let options = GpuOptions { force_software: true, first_instance, ..Default::default() };
        let ctx = GpuContext::new(&options).expect("WARP");
        Self { ctx, arena: GeometryArena::new(GeometryAllocator::new()) }
    }

    pub fn mesh<V: Pod + Send + Sync>(&mut self, kind: MeshKind, vertices: Vec<V>, indices: Vec<u32>) -> TileMesh {
        let prepared = self.arena.allocator().prepare(kind, vertices, indices).expect("triangles");
        self.arena.upload(&self.ctx, prepared)
    }

    pub fn fill(&mut self, vertices: &[[i16; 2]], indices: &[u32]) -> TileMesh {
        self.mesh(MeshKind::Fill, vertices.to_vec(), indices.to_vec())
    }

    pub fn lines(&mut self, lines: &Lines) -> TileMesh {
        self.mesh(MeshKind::Line, lines.buffers.vertices.clone(), lines.buffers.indices.clone())
    }

    /// Draws `frame` into a new `width` × `height` target and reads it back.
    pub fn render(&self, frame: &Frame, width: u32, height: u32) -> Image {
        self.render_frames(std::slice::from_ref(frame), width, height).remove(0)
    }

    /// Draws `frames` one after another with one renderer and target (as a map does), reading back each.
    pub fn render_frames(&self, frames: &[Frame], width: u32, height: u32) -> Vec<Image> {
        let target = OffscreenTarget::new(&self.ctx, width, height);
        let pipelines = std::sync::Arc::new(Pipelines::new(&self.ctx, target.format()));
        let mut renderer = MapRenderer::new(&self.ctx, pipelines);
        frames
            .iter()
            .map(|frame| {
                let mut encoder = self.ctx.device.create_command_encoder(&Default::default());
                renderer.render(&self.ctx, &self.arena, &mut encoder, &target.views(), frame);
                self.ctx.queue.submit([encoder.finish()]);
                target.read(&self.ctx).expect("read back")
            })
            .collect()
    }
}

/// The ways of passing tiles to the shader, as the tests request them.
pub const MODES: [FirstInstance; 3] =
    [FirstInstance::Auto, FirstInstance::Emulate, FirstInstance::EmulateWithUniformOffsets];

/// Draws a scene with every [`MODES`] mode, checks they agree, saves the image as `name` and returns it.
pub fn render(name: &str, scene: impl Fn(&mut Gpu) -> Image) -> Image {
    render_all(name, |gpu| vec![scene(gpu)]).remove(0)
}

/// [`render`] for scenes of several frames: saves them as `name-0`, `name-1`…
pub fn render_all(name: &str, scene: impl Fn(&mut Gpu) -> Vec<Image>) -> Vec<Image> {
    let mut runs: Vec<(TileIndex, Vec<Image>)> = MODES
        .iter()
        .map(|&mode| {
            let mut gpu = Gpu::new(mode);
            (gpu.ctx.caps.tile_index, scene(&mut gpu))
        })
        .collect();
    let (first_mode, first) = &runs[0];
    let label = |i: usize| if first.len() == 1 { name.to_owned() } else { format!("{name}-{i}") };
    for (i, image) in first.iter().enumerate() {
        save(&label(i), image);
    }
    for (mode, images) in &runs[1..] {
        for (i, (image, expected)) in images.iter().zip(first).enumerate() {
            if image.rgba != expected.rgba {
                save(&format!("{}-{mode:?}", label(i)), image);
                let differ = image.rgba.chunks_exact(4).zip(expected.rgba.chunks_exact(4)).filter(|(a, b)| a != b);
                panic!("{}: {mode:?} draws {} pixels differently from {first_mode:?}", label(i), differ.count());
            }
        }
    }
    runs.swap_remove(0).1
}

/// Saves `image` as `name`.png under Cargo's test temp folder, to look at.
pub fn save(name: &str, image: &Image) {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("level-render");
    std::fs::create_dir_all(&dir).expect("output folder");
    let file = std::fs::File::create(dir.join(format!("{name}.png"))).expect("output file");
    let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), image.width, image.height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.write_header().and_then(|mut w| w.write_image_data(&image.rgba)).expect("write PNG");
}

/// World px → clip for a `width` × `height` target, world px = target px with the origin at the top left, and `w`
/// growing by `perspective` per px of y (0: none).
pub fn world(width: u32, height: u32, perspective: f32) -> [[f32; 4]; 4] {
    let (sx, sy) = (2.0 / width as f32, 2.0 / height as f32);
    [[sx, 0.0, 0.0, 0.0], [0.0, -sy, 0.0, perspective], [0.0, 0.0, 1.0, 0.0], [-1.0, 1.0, 0.0, 1.0]]
}

/// A tile covering the square from (`x`, `y`) with side `size` px.
pub fn tile(x: f32, y: f32, size: f32) -> FrameTile {
    FrameTile { offset: [x, y], px_per_unit: size / level_render::TILE_EXTENT as f32 }
}

/// The tile [`UNITS`] refers to: 256 px at the origin.
pub fn unit_tile() -> FrameTile {
    tile(0.0, 0.0, level_render::TILE_EXTENT as f32 / UNITS)
}

/// All of `mesh`, in frame tile `tile`.
pub fn all(mesh: &TileMesh, tile: u32) -> TileDraw<'_> {
    TileDraw { tile, mesh, indices: 0..mesh.index_count() }
}

/// A frame of `layers` over one tile ([`unit_tile`]) on a white `width` × `height` target.
pub fn frame<'a>(tiles: &'a [FrameTile], layers: &'a [LayerDraw<'a>], width: u32, height: u32) -> Frame<'a> {
    Frame {
        clear: WHITE,
        pixel_ratio: 1.0,
        world: world(width, height, 0.0),
        palette: &[],
        tiles,
        groups: std::slice::from_ref(&ALL_TILES),
        layers,
        symbols: None,
    }
}

/// One clip group over up to 1024 tiles (the renderer clamps it to the frame's tiles).
pub static ALL_TILES: std::ops::Range<u32> = 0..1024;

/// Line geometry, with points in px of a tile of `units_per_px` ([`unit_tile`] by default).
pub struct Lines {
    pub buffers: LineBuffers,
    tessellator: LineTessellator,
    units_per_px: f32,
}

impl Lines {
    pub fn new() -> Self {
        Self::with_scale(UNITS)
    }

    /// For a tile with `units_per_px` tile units per px.
    pub fn with_scale(units_per_px: f32) -> Self {
        Self { buffers: LineBuffers::new(), tessellator: LineTessellator::new(), units_per_px }
    }

    pub fn add(mut self, points: &[[f32; 2]], closed: bool, style: LineStyle) -> Self {
        let units: Vec<[i32; 2]> = points.iter().map(|p| p.map(|c| (c * self.units_per_px).round() as i32)).collect();
        self.tessellator.tessellate(&units, closed, &style, &mut self.buffers);
        self
    }

    pub fn vertices(&self) -> &[LineVertex] {
        &self.buffers.vertices
    }
}

impl Default for Lines {
    fn default() -> Self {
        Self::new()
    }
}

pub fn pixel(image: &Image, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * image.width + x) * 4) as usize;
    image.rgba[i..i + 4].try_into().unwrap()
}

/// How much black covers the pixel, drawn over white: 1 − red.
pub fn ink(image: &Image, x: u32, y: u32) -> f32 {
    1.0 - f32::from(pixel(image, x, y)[0]) / 255.0
}

/// Whether a pixel matches a colour to within `tolerance` / 255 per channel.
pub fn near(actual: [u8; 4], expected: [f32; 4], tolerance: f32) -> bool {
    actual.iter().zip(expected).all(|(&a, e)| (f32::from(a) - e * 255.0).abs() <= tolerance)
}

#[track_caller]
pub fn assert_color(image: &Image, x: u32, y: u32, expected: [f32; 4]) {
    let actual = pixel(image, x, y);
    assert!(near(actual, expected, 1.0), "pixel ({x}, {y}) is {actual:?}, expected {:?}", expected.map(|c| c * 255.0));
}

/// Checks a drawn shape against its signed distance `sd` (px, negative inside) at every pixel centre: pixels more than
/// `margin` inside must be `inside`, those more than `margin` outside must be `outside` (within `tolerance` / 255),
/// and the band between is not checked. Panics listing the first mismatches, and returns how many pixels were
/// checked inside and outside.
#[track_caller]
pub fn assert_shape(
    image: &Image,
    sd: impl Fn([f32; 2]) -> f32,
    margin: f32,
    inside: [f32; 4],
    outside: [f32; 4],
    tolerance: f32,
) -> (usize, usize) {
    let (mut checked_in, mut checked_out) = (0, 0);
    let mut wrong = Vec::new();
    for y in 0..image.height {
        for x in 0..image.width {
            let d = sd([x as f32 + 0.5, y as f32 + 0.5]);
            let expected = if d < -margin {
                checked_in += 1;
                inside
            } else if d > margin {
                checked_out += 1;
                outside
            } else {
                continue;
            };
            let actual = pixel(image, x, y);
            if !near(actual, expected, tolerance) {
                wrong.push((x, y, d, actual));
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "{} pixels wrong (x, y, signed distance, colour), first {:?}",
        wrong.len(),
        &wrong[..wrong.len().min(6)]
    );
    (checked_in, checked_out)
}

fn sub(a: [f32; 2], b: [f32; 2]) -> [f32; 2] {
    [a[0] - b[0], a[1] - b[1]]
}

fn length(v: [f32; 2]) -> f32 {
    v[0].hypot(v[1])
}

/// Signed distance to the box from `min` to `max`.
pub fn sd_box(p: [f32; 2], min: [f32; 2], max: [f32; 2]) -> f32 {
    let dx = (min[0] - p[0]).max(p[0] - max[0]);
    let dy = (min[1] - p[1]).max(p[1] - max[1]);
    if dx <= 0.0 && dy <= 0.0 { dx.max(dy) } else { dx.max(0.0).hypot(dy.max(0.0)) }
}

/// Signed distance to the rectangle a segment from `a` to `b` sweeps with half width `half` (a butt-capped stroke),
/// extended by `extend` past each end (square caps: `half`).
pub fn sd_stroke(p: [f32; 2], a: [f32; 2], b: [f32; 2], half: f32, extend: f32) -> f32 {
    let d = sub(b, a);
    let len = length(d);
    let t = [d[0] / len, d[1] / len];
    let q = sub(p, a);
    let along = q[0] * t[0] + q[1] * t[1];
    let across = -q[0] * t[1] + q[1] * t[0];
    sd_box([along, across], [-extend, -half], [len + extend, half])
}

/// Distance from `p` to the segment from `a` to `b` (a point when they're equal).
pub fn distance_to_segment(p: [f32; 2], a: [f32; 2], b: [f32; 2]) -> f32 {
    let d = sub(b, a);
    let q = sub(p, a);
    let length2 = d[0] * d[0] + d[1] * d[1];
    let t = if length2 > 0.0 { ((q[0] * d[0] + q[1] * d[1]) / length2).clamp(0.0, 1.0) } else { 0.0 };
    length([q[0] - t * d[0], q[1] - t * d[1]])
}

/// Signed distance to a disc.
pub fn sd_disc(p: [f32; 2], centre: [f32; 2], radius: f32) -> f32 {
    length(sub(p, centre)) - radius
}

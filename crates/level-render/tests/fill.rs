//! Fill layers and per-tile clipping, rendered on the software adapter (WARP).
//!
//! The world matrix maps world px straight to the 64 × 64 target (world px = target px, origin top-left), so a tile
//! is placed by its top-left corner and its size in px.

// `groups: &[0..n]` is one clip group spanning n tiles, not a list of numbers.
#![allow(clippy::single_range_in_vec_init)]

use std::sync::Arc;

use level_render::{
    Frame, FrameTile, GeometryAllocator, GeometryArena, GpuContext, GpuOptions, Image, LayerDraw, MapRenderer,
    OffscreenTarget, Pipelines, TILE_EXTENT, TileDraw, TileMesh,
};

const SIZE: u32 = 64;
const BACKGROUND: [f32; 4] = [0.95, 0.95, 0.95, 1.0];
const RED: [f32; 4] = [0.9, 0.1, 0.1, 1.0];
const BLUE: [f32; 4] = [0.1, 0.2, 0.9, 1.0];
const GREEN: [f32; 4] = [0.1, 0.7, 0.2, 1.0];
const E: i16 = TILE_EXTENT as i16;

/// World px → clip for the 64 × 64 target, with `w` growing by `perspective` per px of y (0: none).
fn world(perspective: f32) -> [[f32; 4]; 4] {
    let s = 2.0 / SIZE as f32;
    [[s, 0.0, 0.0, 0.0], [0.0, -s, 0.0, perspective], [0.0, 0.0, 1.0, 0.0], [-1.0, 1.0, 0.0, 1.0]]
}

struct Gpu {
    ctx: GpuContext,
    arena: GeometryArena,
}

impl Gpu {
    fn new() -> Self {
        let ctx = GpuContext::new(&GpuOptions { force_software: true, ..Default::default() }).expect("WARP");
        Self { ctx, arena: GeometryArena::new(GeometryAllocator::new()) }
    }

    fn mesh(&mut self, vertices: &[[i16; 2]], indices: &[u32]) -> TileMesh {
        let prepared = self.arena.allocator().prepare_fill(vertices.to_vec(), indices.to_vec()).expect("triangles");
        self.arena.upload(&self.ctx, prepared)
    }

    fn render(&self, frame: &Frame) -> Image {
        let target = OffscreenTarget::new(&self.ctx, SIZE, SIZE);
        let pipelines = Arc::new(Pipelines::new(&self.ctx, target.format()));
        let mut renderer = MapRenderer::new(&self.ctx, pipelines);
        let mut encoder = self.ctx.device.create_command_encoder(&Default::default());
        renderer.render(&self.ctx, &self.arena, &mut encoder, &target.views(), frame);
        self.ctx.queue.submit([encoder.finish()]);
        target.read(&self.ctx).expect("read back")
    }
}

/// A tile covering the square from (`x`, `y`) with side `size` px.
fn tile(x: f32, y: f32, size: f32, mesh: Option<&TileMesh>) -> FrameTile<'_> {
    FrameTile { offset: [x, y], px_per_unit: size / TILE_EXTENT as f32, mesh }
}

fn square() -> ([[i16; 2]; 4], [u32; 6]) {
    ([[0, 0], [E, 0], [0, E], [E, E]], [0, 1, 2, 2, 1, 3])
}

/// A quad reaching a whole tile past every edge (tile buffers overhang like this, less far).
fn overhang() -> ([[i16; 2]; 4], [u32; 6]) {
    ([[-E, -E], [2 * E, -E], [-E, 2 * E], [2 * E, 2 * E]], [0, 1, 2, 2, 1, 3])
}

fn fill(group: u32, color: [f32; 4], draws: &[(u32, u32)]) -> LayerDraw {
    LayerDraw::Fill {
        group,
        color,
        draws: draws.iter().map(|&(tile, count)| TileDraw { tile, indices: 0..count }).collect(),
    }
}

fn frame<'a>(tiles: &'a [FrameTile<'a>], groups: &'a [std::ops::Range<u32>], layers: &'a [LayerDraw]) -> Frame<'a> {
    Frame { clear: BACKGROUND, pixel_ratio: 1.0, world: world(0.0), tiles, groups, layers }
}

fn pixel(image: &Image, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * image.width + x) * 4) as usize;
    image.rgba[i..i + 4].try_into().unwrap()
}

/// Whether a pixel matches a colour to within 1/255 per channel (GPUs may round x.5 either way).
fn is_color(actual: [u8; 4], expected: [f32; 4]) -> bool {
    actual.iter().zip(expected).all(|(&a, e)| (f32::from(a) - e * 255.0).abs() <= 1.0)
}

#[track_caller]
fn assert_color(image: &Image, x: u32, y: u32, expected: [f32; 4]) {
    let actual = pixel(image, x, y);
    assert!(is_color(actual, expected), "pixel ({x}, {y}) is {actual:?}, expected {:?}", expected.map(|c| c * 255.0));
}

#[test]
fn finer_tiles_win_over_fallback_tiles() {
    let mut gpu = Gpu::new();
    let (v, i) = square();
    let full = gpu.mesh(&v, &i);
    // A finer tile over the top-left quarter, filled only above its diagonal.
    let half = gpu.mesh(&[[0, 0], [E, 0], [0, E]], &[0, 1, 2]);
    let tiles = [tile(0.0, 0.0, 64.0, Some(&full)), tile(0.0, 0.0, 32.0, Some(&half))];
    let layers = [fill(0, RED, &[(0, 6)]), fill(0, BLUE, &[(1, 3)])];
    let image = gpu.render(&frame(&tiles, &[0..2], &layers));
    // Inside the fine tile, above its diagonal: its own fill.
    assert_color(&image, 4, 4, BLUE);
    // Inside the fine tile, below its diagonal: the fallback tile must not show through.
    assert_color(&image, 28, 28, BACKGROUND);
    // Outside the fine tile: the fallback tile.
    assert_color(&image, 48, 48, RED);
    assert_color(&image, 48, 8, RED);
    assert_color(&image, 8, 48, RED);
}

#[test]
fn translucent_fills_blend_in_gamma_space() {
    let mut gpu = Gpu::new();
    let (v, i) = square();
    let full = gpu.mesh(&v, &i);
    let tiles = [tile(0.0, 0.0, 64.0, Some(&full))];
    let layers = [fill(0, [0.0, 0.0, 0.0, 0.5], &[(0, 6)])];
    let image = gpu.render(&Frame { clear: [1.0; 4], ..frame(&tiles, &[0..1], &layers) });
    // 50% black over white is 50% grey in stored (gamma-space) values: 127 or 128, not the linear-blend 188.
    let [r, g, b, a] = pixel(&image, 32, 32);
    assert!((127..=128).contains(&r) && r == g && g == b, "{r} {g} {b}");
    assert_eq!(a, 255);
}

#[test]
fn geometry_overhanging_its_tile_is_clipped() {
    let mut gpu = Gpu::new();
    let (v, i) = overhang();
    let big = gpu.mesh(&v, &i);
    let tiles = [tile(0.0, 0.0, 32.0, Some(&big))];
    let image = gpu.render(&frame(&tiles, &[0..1], &[fill(0, GREEN, &[(0, 6)])]));
    assert_color(&image, 16, 16, GREEN);
    assert_color(&image, 48, 16, BACKGROUND);
    assert_color(&image, 16, 48, BACKGROUND);
    assert_color(&image, 48, 48, BACKGROUND);
}

#[test]
fn switching_clip_groups_rebuilds_the_clip() {
    let mut gpu = Gpu::new();
    let (v, i) = square();
    let full = gpu.mesh(&v, &i);
    let (v, i) = overhang();
    let big = gpu.mesh(&v, &i);
    let tiles = [
        // Group 0: one tile over everything.
        tile(0.0, 0.0, 64.0, Some(&full)),
        // Group 1: tiles over the bottom-left and top-left quarters, so its prepass leaves clip ids 1 and 2 and
        // cleared depth in different places.
        tile(0.0, 32.0, 32.0, None),
        tile(0.0, 0.0, 32.0, Some(&big)),
    ];
    let layers = [fill(0, RED, &[(0, 6)]), fill(1, BLUE, &[(2, 6)]), fill(0, GREEN, &[(0, 6)])];
    let image = gpu.render(&frame(&tiles, &[0..1, 1..3], &layers));
    // Group 0's clip is back everywhere, so its last layer covers the whole target.
    for (x, y) in [(8, 8), (56, 8), (8, 56), (56, 56)] {
        assert_color(&image, x, y, GREEN);
    }
}

#[test]
fn a_second_group_is_clipped_to_its_own_tiles() {
    let mut gpu = Gpu::new();
    let (v, i) = square();
    let full = gpu.mesh(&v, &i);
    let (v, i) = overhang();
    let big = gpu.mesh(&v, &i);
    let tiles = [tile(0.0, 0.0, 64.0, Some(&full)), tile(0.0, 0.0, 32.0, Some(&big))];
    let layers = [fill(0, RED, &[(0, 6)]), fill(1, BLUE, &[(1, 6)])];
    let image = gpu.render(&frame(&tiles, &[0..1, 1..2], &layers));
    assert_color(&image, 16, 16, BLUE);
    assert_color(&image, 48, 16, RED);
    assert_color(&image, 16, 48, RED);
    assert_color(&image, 48, 48, RED);
}

#[test]
fn one_mesh_can_be_drawn_in_several_places() {
    let mut gpu = Gpu::new();
    let (v, i) = square();
    let full = gpu.mesh(&v, &i);
    // The same tile twice (world copies at low zoom).
    let tiles = [tile(0.0, 0.0, 32.0, Some(&full)), tile(32.0, 32.0, 32.0, Some(&full))];
    let image = gpu.render(&frame(&tiles, &[0..2], &[fill(0, BLUE, &[(0, 6), (1, 6)])]));
    assert_color(&image, 16, 16, BLUE);
    assert_color(&image, 48, 48, BLUE);
    assert_color(&image, 48, 16, BACKGROUND);
    assert_color(&image, 16, 48, BACKGROUND);
}

/// Under perspective (as when pitched) the clip depth goes through a divide by a varying `w`; the depth `Equal` test
/// must still pass everywhere inside a tile, and neighbouring tiles must meet without cracks.
#[test]
fn perspective_leaves_no_holes_or_cracks() {
    let mut gpu = Gpu::new();
    let (v, i) = overhang();
    let big = gpu.mesh(&v, &i);
    // A 4 × 4 grid of 16 px tiles, all filled, under strong perspective.
    let tiles: Vec<FrameTile> =
        (0..16).map(|n| tile((n % 4) as f32 * 16.0, (n / 4) as f32 * 16.0, 16.0, Some(&big))).collect();
    let draws: Vec<(u32, u32)> = (0..16).map(|n| (n, 6)).collect();
    let layers = [fill(0, BLUE, &draws)];
    let image = gpu.render(&Frame { world: world(0.02), ..frame(&tiles, &[0..16], &layers) });
    // With w = 1 + 0.02·y the grid shrinks towards the centre of the view, more so further down. Everything it
    // covers must be filled: invert the projection per row and check every pixel at least 1 px inside the grid.
    let s = 2.0 / SIZE as f32;
    let mut holes = Vec::new();
    for sy in 0..SIZE {
        // Screen row → NDC y → world y: ndc = (1 − s·y) / (1 + 0.02·y).
        let ndc_y = 1.0 - (sy as f32 + 0.5) * s;
        let y_world = (1.0 - ndc_y) / (s + 0.02 * ndc_y);
        if !(1.0..63.0).contains(&y_world) {
            continue;
        }
        // World x from 0 to 64 lands on screen x from 32·(1 − 1/w) to 32·(1 + 1/w).
        let half = 32.0 / (1.0 + 0.02 * y_world);
        for sx in 0..SIZE {
            let x = sx as f32 + 0.5;
            if (x - 32.0).abs() < half - 1.0 && !is_color(pixel(&image, sx, sy), BLUE) {
                holes.push((sx, sy));
            }
        }
    }
    assert!(holes.is_empty(), "{} unfilled pixels, first {:?}", holes.len(), &holes[..holes.len().min(8)]);
    // And the check really looked: most of the target is inside the grid.
    let filled = (0..SIZE * SIZE).filter(|n| is_color(pixel(&image, n % SIZE, n / SIZE), BLUE)).count();
    assert!(filled > 1500, "only {filled} pixels filled");
}

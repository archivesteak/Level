//! Fill and background layers and per-tile clipping, rendered on the software adapter (WARP).
//!
//! The world matrix maps world px straight to the 64 × 64 target (world px = target px, origin top-left), so a tile
//! is placed by its top-left corner and its size in px.

// `groups: &[0..n]` is one clip group spanning n tiles, not a list of numbers.
#![allow(clippy::single_range_in_vec_init)]

mod support;

use level_geometry::vertex::FillPaintVertex;
use level_render::{FillPaint, Frame, FrameTile, LayerDraw, MeshKind, TILE_EXTENT, TileDraw, TileIndex};
use support::{Gpu, MODES, assert_color, pixel, render, tile, world};

const SIZE: u32 = 64;
const BACKGROUND: [f32; 4] = [0.95, 0.95, 0.95, 1.0];
const RED: [f32; 4] = [0.9, 0.1, 0.1, 1.0];
const BLUE: [f32; 4] = [0.1, 0.2, 0.9, 1.0];
const GREEN: [f32; 4] = [0.1, 0.7, 0.2, 1.0];
const E: i16 = TILE_EXTENT as i16;

fn square() -> ([[i16; 2]; 4], [u32; 6]) {
    ([[0, 0], [E, 0], [0, E], [E, E]], [0, 1, 2, 2, 1, 3])
}

/// A quad reaching a whole tile past every edge (tile buffers overhang like this, less far).
fn overhang() -> ([[i16; 2]; 4], [u32; 6]) {
    ([[-E, -E], [2 * E, -E], [-E, 2 * E], [2 * E, 2 * E]], [0, 1, 2, 2, 1, 3])
}

fn fill<'a>(group: u32, color: [f32; 4], draws: &[(u32, &'a level_render::TileMesh)]) -> LayerDraw<'a> {
    LayerDraw::Fill {
        group,
        paint: FillPaint::solid(color),
        draws: draws.iter().map(|&(tile, mesh)| support::all(mesh, tile)).collect(),
    }
}

fn frame<'a>(tiles: &'a [FrameTile], groups: &'a [std::ops::Range<u32>], layers: &'a [LayerDraw<'a>]) -> Frame<'a> {
    Frame {
        clear: BACKGROUND,
        pixel_ratio: 1.0,
        world: world(SIZE, SIZE, 0.0),
        palette: &[],
        tiles,
        groups,
        layers,
        symbols: None,
    }
}

#[test]
fn every_way_of_passing_tiles_is_exercised() {
    let modes = MODES.map(|mode| Gpu::new(mode).ctx.caps.tile_index);
    assert_eq!(modes, [TileIndex::FirstInstance, TileIndex::Immediate, TileIndex::UniformOffset]);
}

#[test]
fn finer_tiles_win_over_fallback_tiles() {
    let image = render("fill-finer-tiles-win", |gpu| {
        let (v, i) = square();
        let full = gpu.fill(&v, &i);
        // A finer tile over the top-left quarter, filled only above its diagonal.
        let half = gpu.fill(&[[0, 0], [E, 0], [0, E]], &[0, 1, 2]);
        let tiles = [tile(0.0, 0.0, 64.0), tile(0.0, 0.0, 32.0)];
        let layers = [fill(0, RED, &[(0, &full)]), fill(0, BLUE, &[(1, &half)])];
        gpu.render(&frame(&tiles, &[0..2], &layers), SIZE, SIZE)
    });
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
    let image = render("fill-translucent", |gpu| {
        let (v, i) = square();
        let full = gpu.fill(&v, &i);
        let tiles = [tile(0.0, 0.0, 64.0)];
        let layers = [fill(0, [0.0, 0.0, 0.0, 0.5], &[(0, &full)])];
        gpu.render(&Frame { clear: [1.0; 4], ..frame(&tiles, &[0..1], &layers) }, SIZE, SIZE)
    });
    // 50% black over white is 50% grey in stored (gamma-space) values: 127 or 128, not the linear-blend 188.
    let [r, g, b, a] = pixel(&image, 32, 32);
    assert!((127..=128).contains(&r) && r == g && g == b, "{r} {g} {b}");
    assert_eq!(a, 255);
}

#[test]
fn geometry_overhanging_its_tile_is_clipped() {
    let image = render("fill-overhang-clipped", |gpu| {
        let (v, i) = overhang();
        let big = gpu.fill(&v, &i);
        let tiles = [tile(0.0, 0.0, 32.0)];
        gpu.render(&frame(&tiles, &[0..1], &[fill(0, GREEN, &[(0, &big)])]), SIZE, SIZE)
    });
    assert_color(&image, 16, 16, GREEN);
    assert_color(&image, 48, 16, BACKGROUND);
    assert_color(&image, 16, 48, BACKGROUND);
    assert_color(&image, 48, 48, BACKGROUND);
}

#[test]
fn switching_clip_groups_rebuilds_the_clip() {
    let image = render("fill-switch-groups", |gpu| {
        let (v, i) = square();
        let full = gpu.fill(&v, &i);
        let (v, i) = overhang();
        let big = gpu.fill(&v, &i);
        let tiles = [
            // Group 0: one tile over everything.
            tile(0.0, 0.0, 64.0),
            // Group 1: tiles over the bottom-left and top-left quarters, so its prepass leaves clip ids 1 and 2 and
            // cleared depth in different places.
            tile(0.0, 32.0, 32.0),
            tile(0.0, 0.0, 32.0),
        ];
        let layers = [fill(0, RED, &[(0, &full)]), fill(1, BLUE, &[(2, &big)]), fill(0, GREEN, &[(0, &full)])];
        gpu.render(&frame(&tiles, &[0..1, 1..3], &layers), SIZE, SIZE)
    });
    // Group 0's clip is back everywhere, so its last layer covers the whole target.
    for (x, y) in [(8, 8), (56, 8), (8, 56), (56, 56)] {
        assert_color(&image, x, y, GREEN);
    }
}

#[test]
fn a_second_group_is_clipped_to_its_own_tiles() {
    let image = render("fill-second-group", |gpu| {
        let (v, i) = square();
        let full = gpu.fill(&v, &i);
        let (v, i) = overhang();
        let big = gpu.fill(&v, &i);
        let tiles = [tile(0.0, 0.0, 64.0), tile(0.0, 0.0, 32.0)];
        let layers = [fill(0, RED, &[(0, &full)]), fill(1, BLUE, &[(1, &big)])];
        gpu.render(&frame(&tiles, &[0..1, 1..2], &layers), SIZE, SIZE)
    });
    assert_color(&image, 16, 16, BLUE);
    assert_color(&image, 48, 16, RED);
    assert_color(&image, 16, 48, RED);
    assert_color(&image, 48, 48, RED);
}

#[test]
fn one_mesh_can_be_drawn_in_several_places() {
    let image = render("fill-world-copies", |gpu| {
        let (v, i) = square();
        let full = gpu.fill(&v, &i);
        // The same tile twice (world copies at low zoom).
        let tiles = [tile(0.0, 0.0, 32.0), tile(32.0, 32.0, 32.0)];
        gpu.render(&frame(&tiles, &[0..2], &[fill(0, BLUE, &[(0, &full), (1, &full)])]), SIZE, SIZE)
    });
    assert_color(&image, 16, 16, BLUE);
    assert_color(&image, 48, 48, BLUE);
    assert_color(&image, 48, 16, BACKGROUND);
    assert_color(&image, 16, 48, BACKGROUND);
}

/// Under perspective (as when pitched) the clip depth goes through a divide by a varying `w`; the depth `Equal` test
/// must still pass everywhere inside a tile, and neighbouring tiles must meet without cracks.
#[test]
fn perspective_leaves_no_holes_or_cracks() {
    let image = render("fill-perspective", |gpu| {
        let (v, i) = overhang();
        let big = gpu.fill(&v, &i);
        // A 4 × 4 grid of 16 px tiles, all filled, under strong perspective.
        let tiles: Vec<FrameTile> = (0..16).map(|n| tile((n % 4) as f32 * 16.0, (n / 4) as f32 * 16.0, 16.0)).collect();
        let draws: Vec<(u32, &_)> = (0..16).map(|n| (n, &big)).collect();
        let layers = [fill(0, BLUE, &draws)];
        gpu.render(&Frame { world: world(SIZE, SIZE, 0.02), ..frame(&tiles, &[0..16], &layers) }, SIZE, SIZE)
    });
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
            if (x - 32.0).abs() < half - 1.0 && !support::near(pixel(&image, sx, sy), BLUE, 1.0) {
                holes.push((sx, sy));
            }
        }
    }
    assert!(holes.is_empty(), "{} unfilled pixels, first {:?}", holes.len(), &holes[..holes.len().min(8)]);
    // And the check really looked: most of the target is inside the grid.
    let filled = (0..SIZE * SIZE).filter(|n| support::near(pixel(&image, n % SIZE, n / SIZE), BLUE, 1.0)).count();
    assert!(filled > 1500, "only {filled} pixels filled");
}

#[test]
fn backgrounds_cover_everything_with_their_opacity() {
    let image = render("fill-background", |gpu| {
        let (v, i) = square();
        let full = gpu.fill(&v, &i);
        // A tile over the left half only: the background isn't clipped to tiles.
        let tiles = [tile(0.0, 0.0, 32.0)];
        let layers = [
            LayerDraw::Background { color: [0.0, 0.0, 0.0, 0.5] },
            fill(0, RED, &[(0, &full)]),
            // Invisible layers draw nothing.
            LayerDraw::Background { color: [0.0, 0.0, 1.0, 0.0] },
        ];
        gpu.render(&Frame { clear: [1.0; 4], ..frame(&tiles, &[0..1], &layers) }, SIZE, SIZE)
    });
    // Half black over the white clear colour, everywhere; the fill drawn after it on top.
    let grey = [0.5, 0.5, 0.5, 1.0];
    for (x, y) in [(48, 8), (48, 56), (8, 56), (63, 63)] {
        assert_color(&image, x, y, grey);
    }
    assert_color(&image, 16, 16, RED);
}

/// `FillPaint` meshes: per-vertex colours at two zoom stops, blended by `t`, times their palette token's colour, times
/// the layer's colour, with the layer's opacity.
#[test]
fn per_feature_fill_colours_combine_with_the_paint() {
    const RED8: [u8; 4] = [255, 0, 0, 255];
    const BLUE8: [u8; 4] = [0, 0, 255, 255];
    let palette = [[0.5, 1.0, 1.0, 1.0], [1.0, 1.0, 0.4, 0.5]];
    let image = render("fill-paint", |gpu| {
        // Three columns of 21 px: no tokens, tokens 1 and 2, and a token past the palette (white).
        let column = |x0: i16, token: [u16; 2]| {
            let x1 = x0 + E / 3;
            [[x0, 0], [x1, 0], [x0, E], [x1, E]].map(|pos| FillPaintVertex { pos, color: [RED8, BLUE8], token })
        };
        let vertices: Vec<FillPaintVertex> =
            [column(0, [0, 0]), column(E / 3, [1, 2]), column(2 * (E / 3), [9, 0])].concat();
        let indices: Vec<u32> = (0..3).flat_map(|q| [0, 1, 2, 2, 1, 3].map(|i| q * 4 + i)).collect();
        let mesh = gpu.mesh(MeshKind::FillPaint, vertices, indices);
        let tiles = [tile(0.0, 0.0, 64.0)];
        let paint = FillPaint { color: [1.0, 1.0, 0.5, 1.0], opacity: 0.5, t: 0.25 };
        let draws = vec![TileDraw { tile: 0, mesh: &mesh, indices: 0..18 }];
        let layers = [LayerDraw::Fill { group: 0, paint, draws }];
        gpu.render(&Frame { clear: [1.0; 4], palette: &palette, ..frame(&tiles, &[0..1], &layers) }, SIZE, SIZE)
    });
    let over_white = |[r, g, b, a]: [f32; 4]| {
        let a = a * 0.5;
        [r * a + 1.0 - a, g * a + 1.0 - a, b * a + 1.0 - a, 1.0]
    };
    let mix = |lower: [f32; 4], upper: [f32; 4]| -> [f32; 4] {
        std::array::from_fn(|c| (lower[c] * 0.75 + upper[c] * 0.25) * [1.0, 1.0, 0.5, 1.0][c])
    };
    let (red, blue) = ([1.0, 0.0, 0.0, 1.0], [0.0, 0.0, 1.0, 1.0]);
    let tint = |c: [f32; 4], t: [f32; 4]| std::array::from_fn(|i| c[i] * t[i]);
    assert_color(&image, 10, 32, over_white(mix(red, blue)));
    assert_color(&image, 32, 32, over_white(mix(tint(red, palette[0]), tint(blue, palette[1]))));
    assert_color(&image, 53, 32, over_white(mix(red, blue)));
}

/// The palette changes per frame (a theme cross-fades): a map drawing frame after frame shows every change, including
/// a palette that shrinks (tokens past its end are white).
#[test]
fn palette_changes_reach_the_next_frame() {
    const WHITE8: [u8; 4] = [255; 4];
    let (red, green) = ([1.0, 0.0, 0.0, 1.0], [0.0, 1.0, 0.0, 1.0]);
    let palettes: [&[[f32; 4]]; 4] = [&[red], &[green], &[green], &[]];
    let images = support::render_all("fill-palette-frames", |gpu| {
        let (v, i) = square();
        let vertices: Vec<FillPaintVertex> =
            v.iter().map(|&pos| FillPaintVertex { pos, color: [WHITE8; 2], token: [1, 1] }).collect();
        let mesh = gpu.mesh(MeshKind::FillPaint, vertices, i.to_vec());
        let tiles = [tile(0.0, 0.0, 64.0)];
        let layers =
            [LayerDraw::Fill { group: 0, paint: FillPaint::solid([1.0; 4]), draws: vec![support::all(&mesh, 0)] }];
        let frames: Vec<Frame> =
            palettes.iter().map(|&palette| Frame { palette, ..frame(&tiles, &[0..1], &layers) }).collect();
        gpu.render_frames(&frames, SIZE, SIZE)
    });
    for (image, expected) in images.iter().zip([red, green, green, [1.0; 4]]) {
        assert_color(image, 32, 32, expected);
    }
}

#[test]
fn draws_of_the_wrong_kind_are_skipped() {
    let image = render("fill-wrong-kind", |gpu| {
        let (v, i) = square();
        let full = gpu.fill(&v, &i);
        let tiles = [tile(0.0, 0.0, 64.0)];
        // A fill mesh in a line layer, and a range past the mesh's end: neither draws anything.
        let layers = [
            LayerDraw::Line {
                group: 0,
                paint: level_render::LinePaint::solid(RED, 4.0),
                draws: vec![support::all(&full, 0)],
            },
            LayerDraw::Fill {
                group: 0,
                paint: FillPaint::solid(RED),
                draws: vec![TileDraw { tile: 0, mesh: &full, indices: 6..12 }],
            },
            // A draw of a tile outside the layer's clip group.
            LayerDraw::Fill { group: 0, paint: FillPaint::solid(RED), draws: vec![support::all(&full, 5)] },
        ];
        gpu.render(&frame(&tiles, &[0..1], &layers), SIZE, SIZE)
    });
    assert!(image.rgba.chunks_exact(4).all(|p| support::near(p.try_into().unwrap(), BACKGROUND, 1.0)));
}

//! Circle layers on the software adapter (WARP), checked against their analytic shapes: the antialiased edge, the
//! stroke outside the radius, blur, drop shadows (against a numerical Gaussian blur of the disc), per-feature paint,
//! the pixel ratio, circles that cross tile edges, tiles that overlap, and bearing and pitch.
//!
//! Unless a test says otherwise, world px are target px (origin top left, pixel ratio 1, so dp are px), and circle
//! centres are px of one 256 px tile at the origin.

// `groups: &[0..n]` is one clip group spanning n tiles, not a list of numbers.
#![allow(clippy::single_range_in_vec_init)]

mod support;

use level_geometry::vertex::{CirclePaintVertex, CircleVertex};
use level_render::{
    CirclePaint, CircleShadow, FirstInstance, Frame, GeometryAllocator, GeometryArena, GpuContext, GpuOptions, Image,
    LayerDraw, MeshKind, TileMesh,
};
use support::{BLACK, Gpu, UNITS, WHITE, all, frame, near, pixel, render, tile, unit_tile, world};

const RED: [f32; 4] = [0.9, 0.1, 0.1, 1.0];
const BLUE: [f32; 4] = [0.1, 0.2, 0.9, 1.0];

/// Circles centred on `centres` (px of the unit tile).
fn circles(gpu: &mut Gpu, centres: &[[f32; 2]]) -> TileMesh {
    circles_in(gpu, centres, UNITS)
}

/// Circles centred on `centres`, in px of a tile of `units_per_px`.
fn circles_in(gpu: &mut Gpu, centres: &[[f32; 2]], units_per_px: f32) -> TileMesh {
    let mut vertices = Vec::new();
    let mut indices = Vec::new();
    for &centre in centres {
        let pos = centre.map(|c| (c * units_per_px).round() as i16);
        indices.extend(CircleVertex::QUAD_INDICES.map(|i| vertices.len() as u32 + i));
        vertices.extend(CircleVertex::quad(pos));
    }
    gpu.mesh(MeshKind::Circle, vertices, indices)
}

/// A circle layer drawing all of `mesh` in tile 0.
fn layer(mesh: &TileMesh, paint: CirclePaint) -> LayerDraw<'_> {
    LayerDraw::Circle { group: 0, paint, draws: vec![all(mesh, 0)] }
}

/// What the renderer draws over white at a pixel whose centre is `d` px from the centre of a circle with `radius`,
/// `stroke` width and `blur` (straight colours with their opacity in alpha): the whole circle ramps over one px
/// centred on the outer edge, widened inwards by blur × the outer radius; the fill has its own one-px ramp within
/// that, and the stroke the rest.
fn shade(d: f32, radius: f32, stroke: f32, blur: f32, fill: [f32; 4], stroke_color: [f32; 4]) -> [f32; 4] {
    let outer = radius + stroke;
    let whole = ((outer + 0.5 - d) / (1.0 + blur * outer)).clamp(0.0, 1.0);
    let inner = (radius + 0.5 - d).clamp(0.0, 1.0).min(whole);
    let (a, b) = (fill[3] * inner, stroke_color[3] * (whole - inner));
    std::array::from_fn(|c| if c == 3 { 1.0 } else { fill[c] * a + stroke_color[c] * b + 1.0 - a - b })
}

/// Checks every pixel against `expected(pixel centre)`, within `tolerance` / 255 per channel; returns how many pixels
/// the shapes touched (not white).
#[track_caller]
fn assert_pixels(image: &Image, tolerance: f32, expected: impl Fn([f32; 2]) -> [f32; 4]) -> usize {
    let mut wrong = Vec::new();
    let mut touched = 0;
    for y in 0..image.height {
        for x in 0..image.width {
            let want = expected([x as f32 + 0.5, y as f32 + 0.5]);
            let actual = pixel(image, x, y);
            if !near(actual, want, tolerance) {
                wrong.push((x, y, actual, want.map(|c| (c * 255.0).round())));
            }
            touched += usize::from(want != WHITE);
        }
    }
    assert!(
        wrong.is_empty(),
        "{} pixels wrong (x, y, actual, expected), first {:?}",
        wrong.len(),
        &wrong[..wrong.len().min(6)]
    );
    touched
}

fn distance(p: [f32; 2], c: [f32; 2]) -> f32 {
    (p[0] - c[0]).hypot(p[1] - c[1])
}

/// Fills, strokes outside the radius and blurs: every pixel as the analytic coverage says, at centres on pixel centres,
/// corners and in between.
#[test]
fn circles_cover_the_right_pixels() {
    // (centre, radius, stroke width, blur)
    let cases: [([f32; 2], f32, f32, f32); 6] = [
        ([24.5, 24.5], 12.0, 0.0, 0.0),
        ([72.0, 24.0], 9.3, 4.0, 0.0),
        ([120.25, 26.75], 3.0, 1.5, 0.0),
        // A stroke thinner than a px, and one around nothing.
        ([160.5, 24.5], 10.0, 0.5, 0.0),
        ([24.5, 72.5], 0.0, 6.0, 0.0),
        // Blurred: half the outer radius, and all of it (only the centre is fully covered).
        ([72.5, 72.5], 12.0, 3.0, 0.5),
    ];
    let full_blur = ([120.5, 72.5], 12.0, 0.0, 1.0);
    let stroke_color = [0.1, 0.2, 0.9, 0.8];
    let image = render("circle-shapes", |gpu| {
        let meshes: Vec<TileMesh> =
            cases.iter().chain([&full_blur]).map(|&(centre, ..)| circles(gpu, &[centre])).collect();
        let layers: Vec<LayerDraw> = meshes
            .iter()
            .zip(cases.iter().chain([&full_blur]))
            .map(|(mesh, &(_, radius, stroke_width, blur))| {
                let paint = CirclePaint { stroke_width, stroke_color, blur, ..CirclePaint::solid(RED, radius) };
                layer(mesh, paint)
            })
            .collect();
        let tiles = [unit_tile()];
        gpu.render(&frame(&tiles, &layers, 192, 96), 192, 96)
    });
    let touched = assert_pixels(&image, 1.5, |p| {
        let (centre, radius, stroke, blur) =
            *cases.iter().chain([&full_blur]).min_by(|a, b| distance(p, a.0).total_cmp(&distance(p, b.0))).unwrap();
        shade(distance(p, centre), radius, stroke, blur, RED, stroke_color)
    });
    assert!(touched > 2000, "{touched}");
    // The stroke is outside the radius: 9.3 + 4 px out, the ring is stroke colour, and inside 9.3 it's the fill.
    let ring = pixel(&image, 72 + 11, 24);
    assert!(near(ring, shade(11.5, 9.3, 4.0, 0.0, RED, stroke_color), 1.0) && ring[2] > ring[0], "{ring:?}");
    let fully_blurred = pixel(&image, 120, 72);
    assert!(fully_blurred[1] > 30, "only the centre of a fully blurred circle is nearly covered: {fully_blurred:?}");
}

/// A translucent fill and stroke split each pixel between them: neither shows through the other, and circles drawn
/// later cover earlier ones, in draw order.
#[test]
fn translucent_circles_blend_in_draw_order() {
    let image = render("circle-translucent", |gpu| {
        // Overlapping circles, drawn left to right.
        let mesh = circles(gpu, &[[20.5, 20.5], [32.5, 20.5]]);
        let paint = CirclePaint {
            opacity: 0.5,
            stroke_width: 3.0,
            stroke_color: BLUE,
            stroke_opacity: 0.5,
            ..CirclePaint::solid(BLACK, 8.0)
        };
        let tiles = [unit_tile()];
        gpu.render(&frame(&tiles, &[layer(&mesh, paint)], 56, 40), 56, 40)
    });
    // In the first circle's fill only: half black over white.
    assert!(near(pixel(&image, 14, 20), [0.5, 0.5, 0.5, 1.0], 1.5), "{:?}", pixel(&image, 14, 20));
    // In the first's fill, under the second's stroke: half blue over half grey.
    let over = pixel(&image, 22, 20);
    let want = [0.1 * 0.5 + 0.25, 0.2 * 0.5 + 0.25, 0.9 * 0.5 + 0.25, 1.0];
    assert!(near(over, want, 1.5), "{over:?}");
}

/// A drop shadow is the circle's whole disc (fill and stroke), moved on screen and blurred by a Gaussian of σ = blur
/// / 2 (with the pixel filter): checked against a numerical convolution of the disc, alone and under its circle, for
/// discs larger and smaller than their blur.
#[test]
fn shadows_are_the_blurred_disc_under_the_circle() {
    // (centre, radius, stroke width, shadow blur, offset)
    type Case = ([f32; 2], f32, f32, f32, [f32; 2]);
    let cases: [Case; 3] = [
        ([40.0, 40.0], 14.0, 2.0, 8.0, [3.0, 6.0]),
        ([110.5, 36.5], 2.0, 1.0, 12.0, [0.0, 0.0]),
        ([170.0, 40.0], 8.0, 0.0, 0.0, [4.0, 4.0]),
    ];
    let shadow_color = [0.0, 0.1, 0.3, 0.6];
    for (name, visible) in [("circle-shadow", false), ("circle-shadow-under", true)] {
        let image = render(name, |gpu| {
            let meshes: Vec<TileMesh> = cases.iter().map(|&(centre, ..)| circles(gpu, &[centre])).collect();
            let layers: Vec<LayerDraw> = meshes
                .iter()
                .zip(&cases)
                .map(|(mesh, &(_, radius, stroke_width, blur, offset))| {
                    let paint = CirclePaint {
                        stroke_width,
                        stroke_color: BLUE,
                        opacity: if visible { 1.0 } else { 0.0 },
                        stroke_opacity: if visible { 1.0 } else { 0.0 },
                        shadow: Some(CircleShadow { color: shadow_color, blur, offset }),
                        ..CirclePaint::solid(RED, radius)
                    };
                    layer(mesh, paint)
                })
                .collect();
            let tiles = [unit_tile()];
            gpu.render(&frame(&tiles, &layers, 208, 80), 208, 80)
        });
        let touched =
            assert_pixels(&image, 2.5, |p| {
                let &(centre, radius, stroke, blur, offset) =
                    cases.iter().min_by(|a, b| distance(p, a.0).total_cmp(&distance(p, b.0))).unwrap();
                let sigma = ((0.5 * blur).powi(2) + 1.0 / std::f32::consts::TAU).sqrt();
                let shadow = shadow_color[3]
                    * blurred_disc(distance(p, [centre[0] + offset[0], centre[1] + offset[1]]), radius + stroke, sigma);
                let circle = if visible { shade(distance(p, centre), radius, stroke, 0.0, RED, BLUE) } else { WHITE };
                // The circle over the shadow over white: where the circle covers a, (1 − a) of the shadowed white shows.
                let cover = if visible { circle_alpha(distance(p, centre), radius + stroke) } else { 0.0 };
                std::array::from_fn(|c| {
                    if c == 3 { 1.0 } else { circle[c] - (1.0 - cover) * shadow * (1.0 - shadow_color[c]) }
                })
            });
        assert!(touched > 3000, "{name}: {touched}");
    }
}

/// The whole circle's coverage at `d` px from its centre (no blur).
fn circle_alpha(d: f32, outer: f32) -> f32 {
    (outer + 0.5 - d).clamp(0.0, 1.0)
}

/// The error function, to 1.5e-7 (Abramowitz and Stegun 7.1.26).
fn erf(x: f64) -> f64 {
    let t = 1.0 / (1.0 + 0.3275911 * x.abs());
    let poly = t * (0.254829592 + t * (-0.284496736 + t * (1.421413741 + t * (-1.453152027 + t * 1.061405429))));
    (1.0 - poly * (-x * x).exp()).copysign(x)
}

/// A disc of radius `r` blurred by a Gaussian of σ `sigma`, at `d` from its centre: the Gaussian integrated over the
/// disc, exactly across each chord and numerically (Simpson, 2000 steps) along.
fn blurred_disc(d: f32, r: f32, sigma: f32) -> f32 {
    let (d, r, s) = (f64::from(d), f64::from(r), f64::from(sigma));
    let steps = 2000;
    let h = 2.0 * r / f64::from(steps);
    let k = 1.0 / (s * std::f64::consts::SQRT_2);
    let mut sum = 0.0;
    for i in 0..=steps {
        let y = -r + f64::from(i) * h;
        let chord = (r * r - y * y).max(0.0).sqrt();
        let across = 0.5 * (erf((chord - d) * k) - erf((-chord - d) * k));
        let gauss = (-0.5 * (y / s).powi(2)).exp() / (s * (std::f64::consts::TAU).sqrt());
        let weight = if i == 0 || i == steps {
            1.0
        } else if i % 2 == 1 {
            4.0
        } else {
            2.0
        };
        sum += weight * gauss * across;
    }
    (sum * h / 3.0) as f32
}

/// `CirclePaint` meshes: each per-feature value blends between its zoom stops by its own factor and combines with the
/// layer's paint: colours (with palette tokens) multiply, radius and stroke width multiply, blurs and offsets add.
#[test]
fn per_feature_circle_paint_combines_with_the_paint() {
    const RED8: [u8; 4] = [255, 0, 0, 255];
    const BLUE8: [u8; 4] = [0, 0, 255, 255];
    const WHITE8: [u8; 4] = [255; 4];
    let palette = [[0.0, 1.0, 0.0, 1.0]];
    // Blend factors: fill 0.25, radius 0.5, stroke width 0.5, blur 0; stroke 0.75, shadow 0, shadow blur 0, offset 1.
    let paint = CirclePaint {
        radius: 2.0,
        color: [1.0; 4],
        opacity: 1.0,
        stroke_width: 1.0,
        stroke_color: [1.0; 4],
        stroke_opacity: 1.0,
        blur: 0.0,
        shadow: Some(CircleShadow { color: [1.0; 4], blur: 0.0, offset: [0.0, 2.0] }),
        t: [0.25, 0.5, 0.5, 0.0, 0.75, 0.0, 0.0, 1.0],
    };
    let features = [
        // Radius (4 + 8·0.5)·2 = 16 px, stroke (2 + 2·0.5)·1 = 3 px; red → blue at 0.25; stroke white → token green at
        // 0.75; no shadow (transparent).
        (
            [36.5, 32.5],
            CirclePaintVertex {
                color: [RED8, BLUE8],
                stroke_color: [WHITE8; 2],
                stroke_token: [0, 1],
                shadow_color: [[0; 4]; 2],
                radius: [64, 192],
                stroke_width: [32, 64],
                ..CirclePaintVertex::default()
            },
        ),
        // Radius 4·2 = 8 px, no stroke width (0 · 1); black, with a black shadow 2 + (4 − 0)·1 = 6 px down, unblurred.
        (
            [100.5, 28.5],
            CirclePaintVertex {
                color: [[0, 0, 0, 255]; 2],
                stroke_color: [WHITE8; 2],
                shadow_color: [[0, 0, 0, 255]; 2],
                radius: [64, 64],
                stroke_width: [0, 0],
                shadow_offset: [[0, 0], [0, 64]],
                ..CirclePaintVertex::default()
            },
        ),
    ];
    let image = render("circle-paint", |gpu| {
        let mut vertices = Vec::new();
        let mut indices = Vec::new();
        for (centre, paint) in features {
            let pos = centre.map(|c| (c * UNITS).round() as i16);
            indices.extend(CircleVertex::QUAD_INDICES.map(|i| vertices.len() as u32 + i));
            vertices.extend(CircleVertex::quad(pos).map(|circle| CirclePaintVertex { circle, ..paint }));
        }
        let mesh = gpu.mesh(MeshKind::CirclePaint, vertices, indices);
        let tiles = [unit_tile()];
        let layers = [layer(&mesh, paint)];
        gpu.render(&Frame { palette: &palette, ..frame(&tiles, &layers, 128, 64) }, 128, 64)
    });
    let fill = [0.75, 0.0, 0.25, 1.0];
    let stroke = [0.25, 1.0, 0.25, 1.0];
    let sigma = (1.0 / std::f32::consts::TAU).sqrt();
    let touched = assert_pixels(&image, 2.0, |p| {
        if p[0] < 72.0 {
            shade(distance(p, features[0].0), 16.0, 3.0, 0.0, fill, stroke)
        } else {
            let centre = features[1].0;
            let circle = shade(distance(p, centre), 8.0, 0.0, 0.0, BLACK, BLACK);
            let shadow = blurred_disc(distance(p, [centre[0], centre[1] + 6.0]), 8.0, sigma);
            let cover = circle_alpha(distance(p, centre), 8.0);
            std::array::from_fn(|c| if c == 3 { 1.0 } else { circle[c] - (1.0 - cover) * shadow })
        }
    });
    assert!(touched > 900, "{touched}");
}

/// Radius, stroke, blur and shadow are dp: at pixel ratio 2 they cover twice the physical px.
#[test]
fn sizes_scale_with_the_pixel_ratio() {
    let image = render("circle-pixel-ratio", |gpu| {
        let mesh = circles(gpu, &[[16.0, 16.0]]);
        let tiles = [unit_tile()];
        let paint = CirclePaint { stroke_width: 2.0, stroke_color: BLUE, ..CirclePaint::solid(RED, 6.0) };
        let layers = [layer(&mesh, paint)];
        // 32 × 32 logical px on a 64 × 64 target.
        let frame = Frame { pixel_ratio: 2.0, world: world(32, 32, 0.0), ..frame(&tiles, &layers, 32, 32) };
        gpu.render(&frame, 64, 64)
    });
    assert_pixels(&image, 1.5, |p| shade(distance(p, [32.0, 32.0]), 12.0, 4.0, 0.0, RED, BLUE));
}

/// Circles aren't clipped to their tile: one centred near a tile's edge is whole, across the next tile's square. Where
/// tiles of a clip group overlap (a coarse tile standing in for missing finer ones), each circle is drawn by one tile:
/// the coarse tile's circles whose centres a finer (later) tile covers are left to it, including centres on the
/// coarse tile's edges of the finer one, which belong to the finer tile only on its own side.
#[test]
fn circles_cross_tile_edges_and_overlapping_tiles_draw_each_once() {
    // Tile 0 (coarse) covers the 128 px target at 32 units per px; tile 1 (finer) its top-left quarter at 64.
    let image = render("circle-tiles", |gpu| {
        let coarse = circles_in(
            gpu,
            &[
                // Under the fine tile: left to it.
                [32.0, 32.0],
                // Just inside the fine tile's right edge (coarse unit 2047, fine 4094): left to it too.
                [2047.0 / 32.0, 16.0],
                // On its right edge (coarse unit 2048, fine 4096): the fine tile's neighbour's, which isn't there.
                [64.0, 48.0],
                // Outside it.
                [96.0, 96.0],
            ],
            32.0,
        );
        // The fine tile's own circles, one reaching past its edge.
        let fine = circles_in(gpu, &[[32.0, 32.0], [2047.0 / 32.0, 16.0], [60.0, 58.0]], 64.0);
        let tiles = [tile(0.0, 0.0, 128.0), tile(0.0, 0.0, 64.0)];
        let layers = [
            LayerDraw::Circle { group: 0, paint: CirclePaint::solid(RED, 10.0), draws: vec![all(&coarse, 0)] },
            LayerDraw::Circle { group: 0, paint: CirclePaint::solid(BLUE, 6.0), draws: vec![all(&fine, 1)] },
        ];
        gpu.render(&Frame { groups: &[0..2], ..frame(&tiles, &layers, 128, 128) }, 128, 128)
    });
    let red = [(64.0, 48.0), (96.0, 96.0)];
    let blue = [(32.0, 32.0), (2047.0 / 32.0, 16.0), (60.0, 58.0)];
    // (Where blue edges cross red ones, the red was stored in 8 bits before the blue blended over it.)
    assert_pixels(&image, 2.5, |p| {
        let near_red = red.iter().map(|&(x, y)| distance(p, [x, y])).fold(f32::INFINITY, f32::min);
        let near_blue = blue.iter().map(|&(x, y)| distance(p, [x, y])).fold(f32::INFINITY, f32::min);
        // Red circles are drawn first, blue over them.
        let under = shade(near_red, 10.0, 0.0, 0.0, RED, RED);
        let a = circle_alpha(near_blue, 6.0);
        std::array::from_fn(|c| if c == 3 { 1.0 } else { BLUE[c] * a + under[c] * (1.0 - a) })
    });
    // The circle at (60, 58) reaches 2 px past the fine tile's square (64 px), whole.
    assert!(near(pixel(&image, 64, 58), BLUE, 1.0) && pixel(&image, 65, 58)[0] < 60);
}

/// With bearing and pitch (a real camera transform), circles are centred where the camera projects their points, and
/// face the screen: round, and the same size in px near and far.
#[test]
fn circles_face_the_screen_at_bearing_and_pitch() {
    use level_geo::{Camera, MercatorPoint, TileId, Transform, Viewport, WrappedTileId};
    const SIZE: u32 = 160;
    let tile_id = WrappedTileId::new(0, TileId::new(12, 1000, 1500).expect("tile"));
    let n = 4096.0;
    let mercator = |[x, y]: [f64; 2]| MercatorPoint::new((1000.0 + x / n) / n, (1500.0 + y / n) / n);
    let camera = Camera::new(mercator([2048.0, 2048.0]).to_lng_lat(), 12.0).with_bearing(35.0).with_pitch(55.0);
    let transform = Transform::new(camera, Viewport::new(f64::from(SIZE), f64::from(SIZE), 1.0));
    // Near the bottom of the view, at the centre, and towards the horizon; and one off to the side.
    let points = [[2048.0, 2600.0], [2048.0, 2048.0], [2048.0, 1500.0], [2500.0, 2048.0]];
    let (radius, stroke) = (7.0, 2.0);
    let image = render("circle-pitch", |gpu| {
        let vertices: Vec<CircleVertex> = points.iter().flat_map(|p| CircleVertex::quad(p.map(|c| c as i16))).collect();
        let indices: Vec<u32> =
            (0..points.len() as u32).flat_map(|q| CircleVertex::QUAD_INDICES.map(|i| 4 * q + i)).collect();
        let mesh = gpu.mesh(MeshKind::Circle, vertices, indices);
        let offset = transform.tile_offset(tile_id);
        let tiles = [level_render::FrameTile {
            offset: [offset.x as f32, offset.y as f32],
            px_per_unit: transform.pixels_per_tile_unit(tile_id, 4096) as f32,
        }];
        let paint = CirclePaint { stroke_width: stroke, stroke_color: BLUE, ..CirclePaint::solid(RED, radius) };
        let layers = [layer(&mesh, paint)];
        let frame = Frame { world: transform.world_matrix(), ..frame(&tiles, &layers, SIZE, SIZE) };
        gpu.render(&frame, SIZE, SIZE)
    });
    let centres: Vec<[f32; 2]> = points
        .iter()
        .map(|&p| {
            let s = transform.mercator_to_screen(mercator(p));
            [s.x as f32, s.y as f32]
        })
        .collect();
    // Far apart on screen (so the check below sees each one alone), and inside the view.
    for (i, a) in centres.iter().enumerate() {
        assert!(a.iter().all(|&c| (12.0..SIZE as f32 - 12.0).contains(&c)), "{a:?}");
        assert!(centres[i + 1..].iter().all(|b| distance(*a, *b) > 2.0 * (radius + stroke) + 2.0), "{centres:?}");
    }
    let touched = assert_pixels(&image, 2.5, |p| {
        let centre = *centres.iter().min_by(|a, b| distance(p, **a).total_cmp(&distance(p, **b))).unwrap();
        shade(distance(p, centre), radius, stroke, 0.0, RED, BLUE)
    });
    assert!(touched > 4 * 240, "{touched}");
}

/// Without multisampling (GLES), circles look the same: their edges are antialiased in the shader, and the quads reach
/// past them, so multisampling adds nothing.
#[test]
fn circles_look_the_same_without_multisampling() {
    let scene = |gpu: &mut Gpu| {
        let mesh = circles(gpu, &[[20.3, 20.6], [50.5, 21.0]]);
        let paint = CirclePaint {
            stroke_width: 2.5,
            stroke_color: BLUE,
            shadow: Some(CircleShadow::default()),
            ..CirclePaint::solid(RED, 9.0)
        };
        let tiles = [unit_tile()];
        gpu.render(&frame(&tiles, &[layer(&mesh, paint)], 72, 44), 72, 44)
    };
    let single = {
        let options = GpuOptions { force_software: true, allow_msaa: false, ..GpuOptions::default() };
        let ctx = GpuContext::new(&options).expect("WARP");
        assert_eq!(ctx.caps.sample_count, 1);
        let mut gpu = Gpu { ctx, arena: GeometryArena::new(GeometryAllocator::new()) };
        scene(&mut gpu)
    };
    let mut gpu = Gpu::new(FirstInstance::Auto);
    assert_eq!(gpu.ctx.caps.sample_count, 4, "WARP multisamples");
    let multi = scene(&mut gpu);
    support::save("circle-single-sample", &single);
    let worst = single.rgba.iter().zip(&multi.rgba).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
    assert!(worst <= 1, "differs by up to {worst}");
    assert!(single.rgba.chunks_exact(4).any(|p| p[0] < 250), "something was drawn");
}

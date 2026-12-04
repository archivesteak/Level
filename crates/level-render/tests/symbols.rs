//! Symbols on the software adapter (WARP): glyphs and icons from atlas pages, halos, slant, colour icons, text
//! background boxes and their shadows, checked against analytic shapes and exact coverage.
//!
//! Symbol positions are logical px from the target's top-left; unless a test says otherwise the pixel ratio is 1, so
//! they are target px. Most glyphs are synthetic signed distance fields, of shapes whose exact distance is known,
//! encoded as `level_text` encodes glyphs; one test draws real glyphs from the built-in fonts.

mod support;

use std::f32::consts::PI;

use ab_glyph_rasterizer::{Point, Rasterizer, point};
use level_render::{
    AtlasPage, BoxInstance, FillPaint, Frame, Image, LayerDraw, PageWrite, PageWriteError, QuadBatch, QuadInstance,
    SymbolAtlases, SymbolCut, SymbolFrame, TILE_EXTENT,
};
use level_text::{AtlasConfig, AtlasEntry, FontLibrary, GlyphAtlas, GlyphBitmap, GlyphKey, GlyphRasterizer, builtin};
use skrifa::MetadataProvider;
use skrifa::instance::{LocationRef, Size};
use skrifa::outline::{DrawSettings, OutlinePen};
use support::{Gpu, WHITE, ink, near, pixel, render, sd_box, sd_disc};

/// The disc sprite: radius 20 texels, centred in 56 × 56 texels (8 texels of field around it).
const DISC_RADIUS: f32 = 20.0;
const DISC_SIZE: u32 = 56;
/// The square sprite: 32 texels across, centred in 48 × 48 texels.
const SQUARE_HALF: f32 = 16.0;
const SQUARE_SIZE: u32 = 48;

/// How far outside the outline, in texels, the field reaches before it saturates: byte 0, decoded.
const REACH: f32 = (0.75 - 0.5 / 255.0) * 8.0;

const BLACK8: [u8; 4] = [0, 0, 0, 255];
const HALO8: [u8; 4] = [51, 153, 255, 255];
const HALO: [f32; 4] = [0.2, 0.6, 1.0, 1.0];

/// A signed distance in texels (positive outside) as `level_text` stores it, so that `(0.75 − v) · 8` recovers it
/// from the byte `v` / 255 (to within the byte's truncation).
fn encode(d: f32) -> u8 {
    (255.0 - 255.0 * ((d / 8.0).clamp(-1.0, 1.0) + 0.25)) as u8
}

/// A `size` × `size` signed distance field of the shape whose distance from texel coordinates is `sd`.
fn field(size: u32, sd: impl Fn([f32; 2]) -> f32) -> Vec<u8> {
    let mut texels = Vec::with_capacity((size * size) as usize);
    for y in 0..size {
        for x in 0..size {
            texels.push(encode(sd([x as f32 + 0.5, y as f32 + 0.5])));
        }
    }
    texels
}

fn disc_field() -> Vec<u8> {
    let c = DISC_SIZE as f32 / 2.0;
    field(DISC_SIZE, |p| sd_disc(p, [c, c], DISC_RADIUS))
}

fn square_field() -> Vec<u8> {
    let c = SQUARE_SIZE as f32 / 2.0;
    field(SQUARE_SIZE, |p| sd_box(p, [c - SQUARE_HALF; 2], [c + SQUARE_HALF; 2]))
}

/// Writes a square sprite of `size` texels at `at` in `page` (created `page_size` square), returning its rect.
fn put(
    gpu: &Gpu,
    atlases: &mut SymbolAtlases,
    page: AtlasPage,
    page_size: u32,
    at: [u32; 2],
    size: u32,
    data: &[u8],
) -> [u16; 4] {
    let write = PageWrite { page, page_size, x: at[0], y: at[1], width: size, height: size, data };
    atlases.write(&gpu.ctx, &write).expect("atlas write");
    [at[0] as u16, at[1] as u16, size as u16, size as u16]
}

/// A black quad of `rect` at `center`, `px_per_texel` logical px per texel.
fn quad(center: [f32; 2], rect: [u16; 4], px_per_texel: f32) -> QuadInstance {
    QuadInstance { center, rect, scale: QuadInstance::encode_scale(px_per_texel), color: BLACK8, ..Default::default() }
}

/// A frame of nothing but `symbols` on a white `width` × `height` target (physical px).
fn frame<'a>(symbols: SymbolFrame<'a>, pixel_ratio: f32, width: u32, height: u32) -> Frame<'a> {
    Frame { pixel_ratio, symbols: Some(symbols), ..support::frame(&[], &[], width, height) }
}

/// Symbols over a `width` × `height` viewport.
fn symbols<'a>(
    atlases: &'a SymbolAtlases,
    viewport: [u32; 2],
    boxes: &'a [BoxInstance],
    quads: &'a [QuadInstance],
    batches: &'a [QuadBatch],
) -> SymbolFrame<'a> {
    SymbolFrame {
        atlases,
        viewport: viewport.map(|v| v as f32),
        boxes,
        quads,
        batches,
        below_puck: batches.len(),
        cuts: &[],
        puck: &[],
    }
}

/// `p` relative to `center`, rotated back by `angle` (clockwise on screen): where it is in a quad or box drawn at
/// `center` rotated by `angle`.
fn unrotate(p: [f32; 2], center: [f32; 2], angle: f32) -> [f32; 2] {
    let (s, c) = angle.sin_cos();
    let d = [p[0] - center[0], p[1] - center[1]];
    [c * d[0] + s * d[1], -s * d[0] + c * d[1]]
}

/// The coverage the symbol shaders give a pixel whose centre is `d` physical px from an edge (positive outside): a
/// linear ramp one px wide centred on it.
fn coverage(d: f32) -> f32 {
    (0.5 - d).clamp(0.0, 1.0)
}

/// Compares the ink (black over white) of every pixel with [`coverage`] of the signed distance `sd` (physical px)
/// at its centre, where `sd` is `Some`, and returns the largest difference, which must be at most `tolerance`.
#[track_caller]
fn assert_coverage(image: &Image, sd: impl Fn([f32; 2]) -> Option<f32>, tolerance: f32) -> f32 {
    let mut worst = (0.0f32, 0, 0, 0.0f32, 0.0f32);
    let mut checked = 0;
    for y in 0..image.height {
        for x in 0..image.width {
            let Some(d) = sd([x as f32 + 0.5, y as f32 + 0.5]) else { continue };
            let (actual, expected) = (ink(image, x, y), coverage(d));
            checked += 1;
            if (actual - expected).abs() > worst.0 {
                worst = ((actual - expected).abs(), x, y, actual, expected);
            }
        }
    }
    let (error, x, y, actual, expected) = worst;
    assert!(checked > 1000, "only {checked} pixels checked");
    assert!(error <= tolerance, "({x}, {y}): ink {actual:.3}, expected {expected:.3}");
    error
}

/// The ramp's width in px across edges: from the least-squares slope of the ink against the distance, over the
/// pixels `sd` gives a distance for that are partly covered.
fn ramp_width(image: &Image, sd: impl Fn([f32; 2]) -> Option<f32>) -> f32 {
    let mut samples = Vec::new();
    for y in 0..image.height {
        for x in 0..image.width {
            let Some(d) = sd([x as f32 + 0.5, y as f32 + 0.5]) else { continue };
            let c = ink(image, x, y);
            if c > 0.05 && c < 0.95 {
                samples.push((d, c));
            }
        }
    }
    assert!(samples.len() > 40, "only {} partly covered pixels", samples.len());
    let n = samples.len() as f32;
    let (mean_d, mean_c) = samples.iter().fold((0.0, 0.0), |(a, b), &(d, c)| (a + d / n, b + c / n));
    let (covariance, variance) = samples
        .iter()
        .fold((0.0, 0.0), |(cv, v), &(d, c)| (cv + (d - mean_d) * (c - mean_c), v + (d - mean_d).powi(2)));
    -variance / covariance
}

/// A disc's distance field drawn at several scales and a rotation: every pixel's ink is the disc's analytic
/// coverage, a ramp one px wide centred on the edge, and the ink adds up to the disc's area, so the half-covered
/// contour is at the right radius. The smallest (0.5 px per texel, 16 px text at pixel ratio 1) has the field
/// saturating 1 px inside its edge, which must not harden it.
#[test]
fn sdf_discs_match_their_shape_at_any_scale() {
    // (centre, px per texel, angle)
    const DISCS: [([f32; 2], f32, f32); 5] = [
        ([40.0, 40.0], 1.0, 0.0),
        ([40.0, 100.0], 0.75, 0.0),
        ([205.3, 110.2], 0.5, 0.0),
        ([140.0, 64.0], 2.0, 0.0),
        ([260.0, 64.0], 1.5, PI / 6.0),
    ];
    let image = render("symbol-discs", |gpu| {
        let mut atlases = SymbolAtlases::new(&gpu.ctx);
        let rect = put(gpu, &mut atlases, AtlasPage::Glyph(0), 64, [4, 4], DISC_SIZE, &disc_field());
        let quads: Vec<QuadInstance> = DISCS
            .iter()
            .map(|&(c, k, a)| QuadInstance { angle: QuadInstance::encode_angle(a), ..quad(c, rect, k) })
            .collect();
        let batches = [QuadBatch { atlas: AtlasPage::Glyph(0), instances: 0..5 }];
        gpu.render(&frame(symbols(&atlases, [320, 128], &[], &quads, &batches), 1.0, 320, 128), 320, 128)
    });
    let sd = |p| DISCS.iter().map(|&(c, k, _)| sd_disc(p, c, DISC_RADIUS * k)).reduce(f32::min);
    let error = assert_coverage(&image, sd, 0.04);
    let width = ramp_width(&image, sd);
    println!("discs: largest ink error {error:.4}, ramp {width:.3} px");
    assert!((width - 1.0).abs() < 0.03, "ramp {width} px wide");
    for (c, k, _) in DISCS {
        let r = DISC_RADIUS * k;
        let mut area = 0.0;
        for y in (c[1] - r - 3.0) as u32..(c[1] + r + 3.0) as u32 {
            for x in (c[0] - r - 3.0) as u32..(c[0] + r + 3.0) as u32 {
                area += ink(&image, x, y);
            }
        }
        let radius = (area / PI).sqrt();
        println!("disc of radius {r}: ink as a disc of radius {radius:.3}");
        assert!((radius - r).abs() < 0.05, "radius {r} drawn as {radius}");
    }
}

/// At pixel ratio 2 the ramp is still one physical px wide, and sizes are logical px.
#[test]
fn sdf_ramp_is_one_physical_px_at_pixel_ratio_2() {
    // (centre in logical px, logical px per texel)
    const DISCS: [([f32; 2], f32); 2] = [([30.0, 32.0], 1.0), ([64.0, 32.0], 0.5)];
    let image = render("symbol-pixel-ratio", |gpu| {
        let mut atlases = SymbolAtlases::new(&gpu.ctx);
        let rect = put(gpu, &mut atlases, AtlasPage::Glyph(0), 64, [0, 0], DISC_SIZE, &disc_field());
        let quads: Vec<QuadInstance> = DISCS.iter().map(|&(c, k)| quad(c, rect, k)).collect();
        let batches = [QuadBatch { atlas: AtlasPage::Glyph(0), instances: 0..2 }];
        // 80 × 64 logical px on a 160 × 128 target.
        gpu.render(&frame(symbols(&atlases, [80, 64], &[], &quads, &batches), 2.0, 160, 128), 160, 128)
    });
    let sd = |p| DISCS.iter().map(|&(c, k)| sd_disc(p, c.map(|v| 2.0 * v), 2.0 * DISC_RADIUS * k)).reduce(f32::min);
    let error = assert_coverage(&image, sd, 0.04);
    let width = ramp_width(&image, sd);
    println!("pixel ratio 2: largest ink error {error:.4}, ramp {width:.3} physical px");
    assert!((width - 1.0).abs() < 0.03, "ramp {width} physical px wide");
}

/// A square's edges at 45° (the text rotated by 45°) get the same one-px ramp as upright ones, not the √2 wider ramp
/// of `fwidth`.
#[test]
fn sdf_edges_at_45_degrees_are_not_blurred() {
    // Off the pixel grid, so that edges don't fall between pixels (where every pixel is either in or out).
    const SQUARES: [([f32; 2], f32); 2] = [([48.3, 48.2], 0.0), ([144.3, 48.2], PI / 4.0)];
    const K: f32 = 1.25;
    let image = render("symbol-45-degrees", |gpu| {
        let mut atlases = SymbolAtlases::new(&gpu.ctx);
        let rect = put(gpu, &mut atlases, AtlasPage::Glyph(0), 64, [8, 8], SQUARE_SIZE, &square_field());
        let quads: Vec<QuadInstance> = SQUARES
            .iter()
            .map(|&(c, a)| QuadInstance { angle: QuadInstance::encode_angle(a), ..quad(c, rect, K) })
            .collect();
        let batches = [QuadBatch { atlas: AtlasPage::Glyph(0), instances: 0..2 }];
        gpu.render(&frame(symbols(&atlases, [192, 96], &[], &quads, &batches), 1.0, 192, 96), 192, 96)
    });
    let half = SQUARE_HALF * K;
    // The distance to one square, and whether `p` is by an edge rather than a corner.
    let square = |p, (c, a): ([f32; 2], f32)| {
        let local = unrotate(p, c, a);
        (sd_box(local, [-half; 2], [half; 2]), local[0].abs().min(local[1].abs()) < half - 2.0)
    };
    for (i, s) in SQUARES.into_iter().enumerate() {
        let sd = |p: [f32; 2]| {
            let (d, by_edge) = square(p, s);
            let other = square(p, SQUARES[1 - i]).0;
            (by_edge && other > 1.0).then_some(d)
        };
        let error = assert_coverage(&image, sd, 0.04);
        let width = ramp_width(&image, sd);
        println!("square at {:.0}°: largest ink error {error:.4}, ramp {width:.3} px", s.1.to_degrees());
        assert!((width - 1.0).abs() < 0.03, "at {}°, the ramp is {width} px wide", s.1.to_degrees());
    }
    // The whole image is the two squares, but for the pixels at their corners, which the field rounds a little (a
    // distance field sampled bilinearly can't keep a sharp corner).
    let corners: Vec<[f32; 2]> = SQUARES
        .iter()
        .flat_map(|&(c, a)| {
            let (s, cos) = a.sin_cos();
            [[-half, -half], [half, -half], [-half, half], [half, half]]
                .map(|[x, y]| [c[0] + cos * x - s * y, c[1] + s * x + cos * y])
        })
        .collect();
    let sd = |p: [f32; 2]| {
        let by_corner = corners.iter().any(|q| (p[0] - q[0]).hypot(p[1] - q[1]) < 1.5);
        (!by_corner).then(|| SQUARES.iter().map(|&s| square(p, s).0).fold(f32::INFINITY, f32::min))
    };
    assert_coverage(&image, sd, 0.04);
}

/// The colour a halo test pixel should be: white, under the halo colour with coverage `halo`, under black with
/// coverage `fill`.
fn halo_color(fill: f32, halo: f32) -> [f32; 4] {
    std::array::from_fn(|c| if c == 3 { 1.0 } else { (1.0 - halo + HALO[c] * halo) * (1.0 - fill) })
}

/// The largest channel difference between each pixel and `expected` (0‥1), where it is `Some`.
fn largest_difference(image: &Image, expected: impl Fn([f32; 2]) -> Option<[f32; 4]>) -> (f32, u32, u32) {
    let mut worst = (0.0f32, 0, 0);
    for y in 0..image.height {
        for x in 0..image.width {
            let Some(want) = expected([x as f32 + 0.5, y as f32 + 0.5]) else { continue };
            let actual = pixel(image, x, y);
            let error = (0..4).map(|c| (f32::from(actual[c]) / 255.0 - want[c]).abs()).fold(0.0, f32::max);
            if error > worst.0 {
                worst = (error, x, y);
            }
        }
    }
    worst
}

/// Halos are the glyph's outline moved outwards: a ring of the halo colour from the outline to the halo width, with
/// the text colour inside; blur widens the ramp around the moved outline; a halo wider than the field reaches is cut
/// back to it rather than filling the quad.
#[test]
fn halos_ring_the_glyph() {
    // (centre, halo width, halo blur): each disc at 1 px per texel, so the field reaches 6 px outside the outline. The
    // centres are off the pixel grid by 0.3 px, so no pixel centre sits exactly at a ramp's end.
    const DISCS: [([f32; 2], f32, f32); 3] =
        [([36.3, 36.0], 3.0, 0.0), ([100.3, 36.0], 2.0, 2.0), ([164.3, 36.0], 10.0, 0.0)];
    let image = render("symbol-halos", |gpu| {
        let mut atlases = SymbolAtlases::new(&gpu.ctx);
        let rect = put(gpu, &mut atlases, AtlasPage::Glyph(0), 64, [0, 0], DISC_SIZE, &disc_field());
        let quads: Vec<QuadInstance> = DISCS
            .iter()
            .map(|&(c, width, blur)| QuadInstance {
                halo: HALO8,
                halo_width: (width * 8.0) as u8,
                halo_blur: (blur * 8.0) as u8,
                ..quad(c, rect, 1.0)
            })
            .collect();
        let batches = [QuadBatch { atlas: AtlasPage::Glyph(0), instances: 0..3 }];
        gpu.render(&frame(symbols(&atlases, [200, 72], &[], &quads, &batches), 1.0, 200, 72), 200, 72)
    });
    // The halo's coverage: a ramp 1 + blur px wide centred on the moved outline, ending where the field does at most.
    let halo = |d: f32, width: f32, blur: f32| {
        let ramp = 1.0 + blur;
        let end = (width + 0.5 * ramp).min(REACH);
        ((end - d) / ramp).clamp(0.0, 1.0)
    };
    let nearest = |p: [f32; 2]| {
        DISCS.iter().map(|&(c, w, b)| (sd_disc(p, c, DISC_RADIUS), w, b)).min_by(|a, b| a.0.total_cmp(&b.0)).unwrap()
    };
    let (error, x, y) = largest_difference(&image, |p| {
        let (d, width, blur) = nearest(p);
        // Within a texel of where the field saturates, filtering mixes saturated texels with ones that aren't, which
        // read a little nearer than they are: a halo cut back to the field's reach has a slightly soft edge there.
        let cut = width + 0.5 * (1.0 + blur) > REACH;
        (!cut || !(REACH - 1.5..REACH + 1.0).contains(&d)).then(|| halo_color(coverage(d), halo(d, width, blur)))
    });
    println!("halos: largest channel error {error:.4} at ({x}, {y})");
    assert!(error < 0.05, "({x}, {y}) is {:?}", pixel(&image, x, y));
    // Away from the ramps, exact: text inside, halo in the ring, white outside (also in the quads' corners).
    let (error, x, y) = largest_difference(&image, |p| {
        let (d, width, blur) = nearest(p);
        let cut = width + 0.5 * (1.0 + blur) > REACH;
        let reach = (width + 0.5 * (1.0 + blur)).min(REACH);
        if d < -1.0 {
            Some(halo_color(1.0, 1.0))
        } else if d > 1.0 && d < reach - 1.0 - blur {
            Some(halo_color(0.0, 1.0))
        } else if d > reach + if cut { 1.0 } else { 0.5 } {
            Some(WHITE)
        } else {
            None
        }
    });
    assert!(error <= 2.0 / 255.0, "({x}, {y}) is {:?}", pixel(&image, x, y));
    // The blurred halo's ramp is 3 px wide, the sharp one's 1 px: count the pixels right of each disc, clear of the
    // fill's ramp, that are between the halo colour (red 51) and white.
    let partial = |cx: f32| (cx as u32 + 21..cx as u32 + 28).filter(|&x| (54..252).contains(&pixel(&image, x, 36)[0]));
    assert_eq!((partial(DISCS[0].0[0]).count(), partial(DISCS[1].0[0]).count()), (1, 3));
}

/// Every halo is drawn before any fill, across batches: halos wider than the gaps between glyphs never cover a
/// neighbour's fill, whichever of the two comes first.
#[test]
fn halos_never_cover_a_neighbours_fill() {
    // Discs 2 px apart with 5 px halos: the first two in one batch, the third in a later batch, after a batch of a
    // colour icon (so the two glyph batches don't merge).
    const CENTRES: [[f32; 2]; 3] = [[32.0, 32.0], [74.0, 32.0], [116.0, 32.0]];
    let image = render("symbol-halo-order", |gpu| {
        let mut atlases = SymbolAtlases::new(&gpu.ctx);
        let rect = put(gpu, &mut atlases, AtlasPage::Glyph(0), 64, [0, 0], DISC_SIZE, &disc_field());
        let icon = put(gpu, &mut atlases, AtlasPage::ColorIcon(0), 4, [0, 0], 4, &[[255, 0, 0, 255]; 16].concat());
        let glyph = |c| QuadInstance { halo: HALO8, halo_width: 40, ..quad(c, rect, 1.0) };
        let quads = [
            glyph(CENTRES[0]),
            glyph(CENTRES[1]),
            QuadInstance { color: [255; 4], ..quad([156.0, 8.0], icon, 1.0) },
            glyph(CENTRES[2]),
        ];
        let batches = [
            QuadBatch { atlas: AtlasPage::Glyph(0), instances: 0..2 },
            QuadBatch { atlas: AtlasPage::ColorIcon(0), instances: 2..3 },
            QuadBatch { atlas: AtlasPage::Glyph(0), instances: 3..4 },
        ];
        gpu.render(&frame(symbols(&atlases, [168, 64], &[], &quads, &batches), 1.0, 168, 64), 168, 64)
    });
    let (error, x, y) = largest_difference(&image, |p| {
        let d = CENTRES.iter().map(|&c| sd_disc(p, c, DISC_RADIUS)).reduce(f32::min).unwrap();
        if d < -1.0 {
            Some(halo_color(1.0, 1.0))
        } else if d > 1.0 && d < 4.0 {
            Some(halo_color(0.0, 1.0))
        } else {
            None
        }
    });
    assert!(error <= 2.0 / 255.0, "({x}, {y}) is {:?}", pixel(&image, x, y));
    // The gaps are halo, and the icon is drawn.
    assert!(near(pixel(&image, 53, 32), HALO, 2.0) && near(pixel(&image, 95, 32), HALO, 2.0));
    assert!(near(pixel(&image, 155, 7), [1.0, 0.0, 0.0, 1.0], 1.0) && near(pixel(&image, 160, 12), WHITE, 1.0));
}

/// Noto Sans Regular: the font `level_text` builds in.
const NOTO_REGULAR: &[u8] = include_bytes!("../../../assets/fonts/NotoSans-Regular.ttf");

/// Draws an outline into a rasterizer, `origin` (px, y up, in the outline's coordinates) at the canvas's top-left.
struct CoveragePen {
    rasterizer: Rasterizer,
    origin: [f32; 2],
    start: Point,
    last: Point,
}

impl CoveragePen {
    fn map(&self, x: f32, y: f32) -> Point {
        point(x - self.origin[0], self.origin[1] - y)
    }

    fn close_contour(&mut self) {
        if self.last != self.start {
            self.rasterizer.draw_line(self.last, self.start);
        }
        self.last = self.start;
    }
}

impl OutlinePen for CoveragePen {
    fn move_to(&mut self, x: f32, y: f32) {
        self.close_contour();
        self.start = self.map(x, y);
        self.last = self.start;
    }

    fn line_to(&mut self, x: f32, y: f32) {
        let p = self.map(x, y);
        self.rasterizer.draw_line(self.last, p);
        self.last = p;
    }

    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        let p = self.map(x, y);
        self.rasterizer.draw_quad(self.last, self.map(cx0, cy0), p);
        self.last = p;
    }

    fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
        let p = self.map(x, y);
        self.rasterizer.draw_cubic(self.last, self.map(cx0, cy0), self.map(cx1, cy1), p);
        self.last = p;
    }

    fn close(&mut self) {
        self.close_contour();
    }
}

/// The exact area coverage of glyph `glyph` of Noto Sans Regular drawn at `ppem` px per em, on a `width` × `height`
/// canvas whose top-left corner is at `origin` (px, y up) in the outline's coordinates.
fn outline_coverage(glyph: u32, ppem: f32, origin: [f32; 2], width: usize, height: usize) -> Vec<f32> {
    let font = skrifa::FontRef::new(NOTO_REGULAR).expect("font");
    let outline = font.outline_glyphs().get(skrifa::GlyphId::new(glyph)).expect("outline");
    let mut pen = CoveragePen {
        rasterizer: Rasterizer::new(width, height),
        origin,
        start: point(0.0, 0.0),
        last: point(0.0, 0.0),
    };
    outline.draw(DrawSettings::unhinted(Size::new(ppem), LocationRef::default()), &mut pen).expect("outline");
    pen.close_contour();
    let mut coverage = vec![0.0; width * height];
    pen.rasterizer.for_each_pixel(|i, alpha| coverage[i] = alpha.min(1.0));
    coverage
}

/// What the symbol shader should draw at texel coordinates `s` of a glyph's field at `k` physical px per texel, on
/// the CPU: the bytes filtered bilinearly (zero around them, the atlas's padding), decoded to a distance, and a ramp
/// one px wide.
fn field_coverage(field: &GlyphBitmap, s: [f32; 2], k: f32) -> f32 {
    let texel = |x: f32, y: f32| {
        let inside = (0.0..field.width as f32).contains(&x) && (0.0..field.height as f32).contains(&y);
        if inside { f32::from(field.data[y as usize * field.width as usize + x as usize]) / 255.0 } else { 0.0 }
    };
    let (x0, y0) = ((s[0] - 0.5).floor(), (s[1] - 0.5).floor());
    let (tx, ty) = (s[0] - 0.5 - x0, s[1] - 0.5 - y0);
    let top = texel(x0, y0) * (1.0 - tx) + texel(x0 + 1.0, y0) * tx;
    let bottom = texel(x0, y0 + 1.0) * (1.0 - tx) + texel(x0 + 1.0, y0 + 1.0) * tx;
    let v = top * (1.0 - ty) + bottom * ty;
    coverage((0.75 - 0.5 / 255.0 - v) * 8.0 * k)
}

/// Real glyphs, rasterised by `level_text` and uploaded through its atlas, at 32, 48 and 64 px per em: the ink is
/// what the field describes, and it matches the outline's exact area coverage in total and on average along the
/// edges, and pixel for pixel at the atlas's own size.
#[test]
fn real_glyphs_match_their_outlines() {
    let library = FontLibrary::with_builtin_fonts();
    let font = library.find(builtin::REGULAR).expect("built-in font");
    let mut atlas = GlyphAtlas::new(AtlasConfig { page_size: 128, max_pages: 1, padding: 1 });
    let mut rasterizer = GlyphRasterizer::new();
    // (character, px per texel): the atlas has 32 texels per em.
    let glyphs = [('O', 1.0), ('O', 2.0), ('A', 1.0), ('g', 1.0), ('e', 1.5)];
    let mut x = 8.0;
    let placed: Vec<([f32; 2], u32, AtlasEntry, f32)> = glyphs
        .iter()
        .map(|&(ch, k)| {
            let glyph = library.glyph_for_char(font, ch).expect("glyph");
            let entry = atlas.get_or_insert(&library, &mut rasterizer, GlyphKey::new(font, glyph)).expect("fits");
            // Each bitmap's top-left corner on a pixel corner, so its pixels line up with the reference canvas.
            let at = [x, 8.0];
            x += (f32::from(entry.width) * k).ceil() + 8.0;
            (at, glyph, entry, k)
        })
        .collect();
    let uploads = atlas.take_uploads();
    let size = |entry: AtlasEntry, k: f32| [f32::from(entry.width) * k, f32::from(entry.height) * k];
    let (width, height) = (x as u32, 16 + placed.iter().map(|&(_, _, e, k)| size(e, k)[1] as u32).max().unwrap());
    let image = render("symbol-glyphs", |gpu| {
        let mut atlases = SymbolAtlases::new(&gpu.ctx);
        atlases.upload_glyphs(&gpu.ctx, atlas.config().page_size, &uploads);
        let quads: Vec<QuadInstance> = placed
            .iter()
            .map(|&(at, _, e, k)| {
                let [w, h] = size(e, k);
                quad([at[0] + w / 2.0, at[1] + h / 2.0], [e.x, e.y, e.width, e.height], k)
            })
            .collect();
        let batches = [QuadBatch { atlas: AtlasPage::Glyph(0), instances: 0..quads.len() as u32 }];
        gpu.render(&frame(symbols(&atlases, [width, height], &[], &quads, &batches), 1.0, width, height), width, height)
    });
    let mut inked = 0.0;
    for &(at, glyph, e, k) in &placed {
        let [w, h] = size(e, k).map(|v| v as usize);
        let exact = outline_coverage(glyph, 32.0 * k, [f32::from(e.bearing_x) * k, f32::from(e.bearing_y) * k], w, h);
        let field = rasterizer.rasterize(&library, font, glyph).expect("glyph");
        let (mut ink_sum, mut area, mut edge_error, mut edge_pixels) = (0.0, 0.0, 0.0, 0);
        let (mut worst_exact, mut worst_field) = (0.0f32, 0.0f32);
        for j in 0..h {
            for i in 0..w {
                let actual = ink(&image, at[0] as u32 + i as u32, at[1] as u32 + j as u32);
                let expected = exact[j * w + i];
                ink_sum += actual;
                area += expected;
                worst_exact = worst_exact.max((actual - expected).abs());
                if actual.max(expected) > 0.0 && actual.min(expected) < 1.0 {
                    edge_error += (actual - expected).abs();
                    edge_pixels += 1;
                }
                let s = [(i as f32 + 0.5) / k, (j as f32 + 0.5) / k];
                worst_field = worst_field.max((actual - field_coverage(&field, s, k)).abs());
            }
        }
        inked += ink_sum;
        let mean = edge_error / edge_pixels as f32;
        println!(
            "glyph {glyph} at {k} px per texel: ink / area {:.4}; against the outline, mean edge error {mean:.4}, worst \
             {worst_exact:.3}; against the field, worst {worst_field:.4}",
            ink_sum / area,
        );
        // The renderer draws the field as it is...
        assert!(worst_field < 0.03, "glyph {glyph} at {k}: {worst_field} from the field");
        // ... and the field is the outline: the same area, the same edges on average, and at the atlas's own size
        // (texel centres on pixel centres, where the field holds the rasteriser's coverage) pixel for pixel.
        // Magnified, the field's distances between texels are those of level_text's distance transform, off by up to
        // a few tenths of a texel near some edges and corners.
        assert!((ink_sum / area - 1.0).abs() < 0.01, "glyph {glyph} at {k}: ink {ink_sum}, area {area}");
        assert!(mean < 0.02, "glyph {glyph} at {k}: mean edge error {mean}");
        if k == 1.0 {
            assert!(worst_exact < 0.03, "glyph {glyph}: worst {worst_exact}");
        }
    }
    // Nothing is drawn outside the bitmaps.
    let total: f32 = (0..height).flat_map(|y| (0..width).map(move |x| (x, y))).map(|(x, y)| ink(&image, x, y)).sum();
    assert!((total - inked).abs() < 0.01, "ink outside the glyphs: {}", total - inked);
}

/// Slant shears a quad around its centre: each row of a square moves right by −(y − centre)·tan(slant), keeping its
/// width, and the slanted edges keep a one-px ramp across them (the derivatives measure the shear).
#[test]
fn slant_shears_quads_around_their_centre() {
    // (centre, slant in degrees)
    const SQUARES: [([f32; 2], i8); 3] = [([40.3, 40.2], 20), ([120.3, 40.2], -20), ([200.3, 40.2], 45)];
    let image = render("symbol-slant", |gpu| {
        let mut atlases = SymbolAtlases::new(&gpu.ctx);
        let rect = put(gpu, &mut atlases, AtlasPage::Glyph(0), 64, [0, 0], SQUARE_SIZE, &square_field());
        let quads: Vec<QuadInstance> =
            SQUARES.iter().map(|&(c, slant)| QuadInstance { slant, ..quad(c, rect, 1.0) }).collect();
        let batches = [QuadBatch { atlas: AtlasPage::Glyph(0), instances: 0..3 }];
        gpu.render(&frame(symbols(&atlases, [256, 80], &[], &quads, &batches), 1.0, 256, 80), 256, 80)
    });
    let h = SQUARE_HALF;
    for (c, slant) in SQUARES {
        let t = f32::from(slant).to_radians().tan();
        // Signed distance to the slanted square, a parallelogram (exact but around its corners).
        let parallelogram = |p: [f32; 2]| {
            let (x, y) = (p[0] - c[0], p[1] - c[1]);
            (y.abs() - h).max(((x + y * t).abs() - h) / t.hypot(1.0))
        };
        let columns = (c[0] - 2.0 * h - 8.0) as u32..(c[0] + 2.0 * h + 8.0) as u32;
        let (mut worst_width, mut worst_centre) = (0.0f32, 0.0f32);
        // Rows clear of the top and bottom edges, whose corners bend the distance along the rows next to them.
        for y in (c[1] - h + 2.5) as u32..(c[1] + h - 2.5) as u32 {
            // The row's ink and its centre, against the same sums of the exact coverage at the pixels' centres
            // (which, across edges slanted from the pixel grid, add up to the row's width and centre only nearly).
            let sums = |cover: &dyn Fn(u32) -> f32| {
                columns.clone().fold((0.0, 0.0), |(s, m), x| (s + cover(x), m + cover(x) * (x as f32 + 0.5)))
            };
            let (sum, moment) = sums(&|x| ink(&image, x, y));
            let (want, want_moment) = sums(&|x| coverage(parallelogram([x as f32 + 0.5, y as f32 + 0.5])));
            let row = y as f32 + 0.5 - c[1];
            let shift = want_moment / want - (c[0] - row * t);
            assert!((want - 2.0 * h).abs() < 0.1 && shift.abs() < 0.05, "slant {slant}, row {y}: {want} px, {shift}");
            worst_width = worst_width.max((sum - want).abs());
            worst_centre = worst_centre.max((moment / sum - want_moment / want).abs());
        }
        println!("slant {slant}°: rows' ink off by up to {worst_width:.4} px, their centres by {worst_centre:.4} px");
        assert!(worst_width < 0.05 && worst_centre < 0.02, "slant {slant}: {worst_width}, {worst_centre}");
        // Every pixel but those at the corners against the parallelogram's distance, across all edges. (Inside a
        // corner the field bends along the corner's bisector; 2 × 2 blocks across the bend measure a direction between
        // the two edges', so the ramp's width is between theirs: the acute corners of a 45° slant reach 3 px.)
        let corners = [-h, h].map(|y| [-h, h].map(|x| [c[0] + x - y * t, c[1] + y]));
        let sd = |p: [f32; 2]| {
            let by_corner = corners.as_flattened().iter().any(|q| (p[0] - q[0]).hypot(p[1] - q[1]) < 3.0);
            (!by_corner && columns.contains(&(p[0] as u32))).then(|| parallelogram(p))
        };
        let error = assert_coverage(&image, sd, 0.04);
        println!("slant {slant}°: largest ink error {error:.4}");
    }
}

/// Colour icons: premultiplied texels filtered linearly and multiplied by the instance colour. Magnified, their texels
/// come out exactly, and edges fade towards the background without dark fringes.
#[test]
fn colour_icons_are_filtered_premultiplied() {
    // A 2 × 2 icon in a ring of transparent padding, at (2, 2) on an 8 × 8 page: red, green, blue and half-transparent
    // white, premultiplied.
    const TEXELS: [[u8; 4]; 4] = [[255, 0, 0, 255], [0, 255, 0, 255], [0, 0, 255, 255], [128, 128, 128, 128]];
    const GREY: [f32; 4] = [0.9, 0.9, 0.9, 1.0];
    // (centre, colour): untinted, and orange at half opacity. 8 px per texel.
    const ICONS: [([f32; 2], [u8; 4]); 2] = [([40.0, 40.0], [255; 4]), ([100.0, 40.0], [255, 128, 0, 128])];
    let mut page = [[0u8; 4]; 64];
    for (i, &texel) in TEXELS.iter().enumerate() {
        page[(3 + i / 2) * 8 + 3 + i % 2] = texel;
    }
    let region: Vec<u8> = (2..6).flat_map(|y| (2..6).flat_map(move |x| page[y * 8 + x])).collect();
    let image = render("symbol-colour-icons", |gpu| {
        let mut atlases = SymbolAtlases::new(&gpu.ctx);
        let rect = [2, 2, 4, 4];
        let write =
            PageWrite { page: AtlasPage::ColorIcon(0), page_size: 8, x: 2, y: 2, width: 4, height: 4, data: &region };
        atlases.write(&gpu.ctx, &write).expect("atlas write");
        let quads = ICONS.map(|(c, color)| QuadInstance { color, ..quad(c, rect, 8.0) });
        let batches = [QuadBatch { atlas: AtlasPage::ColorIcon(0), instances: 0..2 }];
        let frame = Frame { clear: GREY, ..frame(symbols(&atlases, [140, 80], &[], &quads, &batches), 1.0, 140, 80) };
        gpu.render(&frame, 140, 80)
    });
    // Bilinear filtering of the page's texels (zero outside the icon's region) at texel coordinates `s`.
    let sample = |s: [f32; 2]| -> [f32; 4] {
        let texel =
            |x: f32, y: f32| page[(y.clamp(0.0, 7.0) * 8.0 + x.clamp(0.0, 7.0)) as usize].map(|v| f32::from(v) / 255.0);
        let (x0, y0) = ((s[0] - 0.5).floor(), (s[1] - 0.5).floor());
        let (tx, ty) = (s[0] - 0.5 - x0, s[1] - 0.5 - y0);
        let (a, b, c, d) = (texel(x0, y0), texel(x0 + 1.0, y0), texel(x0, y0 + 1.0), texel(x0 + 1.0, y0 + 1.0));
        std::array::from_fn(|i| (a[i] * (1.0 - tx) + b[i] * tx) * (1.0 - ty) + (c[i] * (1.0 - tx) + d[i] * tx) * ty)
    };
    let (error, x, y) = largest_difference(&image, |p| {
        let mut out = GREY;
        for (c, color) in ICONS {
            let corner = [p[0] - (c[0] - 16.0), p[1] - (c[1] - 16.0)];
            if (0.0..32.0).contains(&corner[0]) && (0.0..32.0).contains(&corner[1]) {
                let texel = sample([2.0 + corner[0] / 8.0, 2.0 + corner[1] / 8.0]);
                let alpha = f32::from(color[3]) / 255.0;
                let tint: [f32; 4] =
                    std::array::from_fn(|i| if i == 3 { alpha } else { f32::from(color[i]) / 255.0 * alpha });
                let source: [f32; 4] = std::array::from_fn(|i| texel[i] * tint[i]);
                out = std::array::from_fn(|i| source[i] + out[i] * (1.0 - source[3]));
            }
        }
        Some(out)
    });
    println!("colour icons: largest channel error {error:.4} at ({x}, {y})");
    assert!(error <= 2.0 / 255.0, "({x}, {y}) is {:?}", pixel(&image, x, y));
    // No dark fringes: where only the white texel and transparent ones are filtered, nothing is darker than the grey,
    // and where only the red one is, red stays at least as red as the grey.
    for y in 44..56 {
        for x in 44..56 {
            assert!(pixel(&image, x, y).iter().all(|&v| v >= 229), "({x}, {y}) is {:?}", pixel(&image, x, y));
        }
    }
    for y in 24..36 {
        for x in 24..36 {
            assert!(pixel(&image, x, y)[0] >= 229, "({x}, {y}) is {:?}", pixel(&image, x, y));
        }
    }
}

/// Snapped colour icons with a texel per physical px land on whole pixels wherever their centre is: each pixel is one
/// texel, exactly. Unsnapped, the same quad is filtered across pixels; turned, snapping leaves it alone.
#[test]
fn snapped_icons_are_drawn_texel_for_pixel() {
    // A 6 × 4 checkerboard of red and blue in a ring of transparent padding: 8 × 6 texels at (1, 1) on a 16 × 16 page.
    const RED: [u8; 4] = [255, 0, 0, 255];
    const BLUE: [u8; 4] = [0, 0, 255, 255];
    let texel = |x: usize, y: usize| -> [u8; 4] {
        if x == 0 || y == 0 || x == 7 || y == 5 {
            [0; 4]
        } else if (x + y).is_multiple_of(2) {
            RED
        } else {
            BLUE
        }
    };
    let region: Vec<u8> = (0..6).flat_map(|y| (0..8).flat_map(move |x| texel(x, y))).collect();
    // Pixel ratio 2, half a logical px per texel: a texel per physical px. Centres off the pixel grid.
    let snapped = QuadInstance { flags: QuadInstance::SNAP, ..quad([20.3, 15.7], [1, 1, 8, 6], 0.5) };
    let loose = quad([40.3, 15.7], [1, 1, 8, 6], 0.5);
    let turned = QuadInstance { angle: QuadInstance::encode_angle(0.3), ..snapped };
    let turned = QuadInstance { center: [60.3, 15.7], ..turned };
    let image = render("symbol-snapped-icons", |gpu| {
        let mut atlases = SymbolAtlases::new(&gpu.ctx);
        let write =
            PageWrite { page: AtlasPage::ColorIcon(0), page_size: 16, x: 1, y: 1, width: 8, height: 6, data: &region };
        atlases.write(&gpu.ctx, &write).expect("atlas write");
        let quads = [snapped, loose, turned].map(|q| QuadInstance { color: [255; 4], ..q });
        let batches = [QuadBatch { atlas: AtlasPage::ColorIcon(0), instances: 0..3 }];
        gpu.render(&frame(symbols(&atlases, [80, 40], &[], &quads, &batches), 2.0, 160, 80), 160, 80)
    });
    // Over the white target: opaque texels as they are, transparent ones white.
    let expected = |t: [u8; 4]| if t[3] == 0 { [255; 4] } else { t };
    // The snapped quad's top-left: (20.3 − 2, 15.7 − 1.5) logical = (36.6, 28.4) physical, to (37, 28).
    for y in 0..6 {
        for x in 0..8 {
            let got = pixel(&image, 37 + x, 28 + y);
            let want = expected(texel(x as usize, y as usize));
            assert!(
                got.iter().zip(want).all(|(&g, w)| g.abs_diff(w) <= 1),
                "snapped texel ({x}, {y}) is {got:?}, expected {want:?}"
            );
        }
    }
    // Unsnapped, at the same fraction of a pixel: texels blend into their neighbours (red and blue into purple).
    let blended = (0..6).flat_map(|y| (0..8).map(move |x| (x, y))).any(|(x, y)| {
        let got = pixel(&image, 77 + x, 28 + y);
        got[0] > 60 && got[2] > 60
    });
    assert!(blended, "the unsnapped quad is filtered across pixels");
    // Turned quads aren't snapped (their corners can't all be on pixel corners): still drawn, around their centre.
    assert_ne!(pixel(&image, 120, 31), [255; 4], "the turned quad is drawn around (120.6, 31.4)");

    // At a pixel ratio whose texel scale 1 / 2.625 the instance can't hold exactly (1560 / 4096 is 0.99975 px per
    // texel): a wide checkerboard still lands texel for pixel to its far end.
    const WIDE: usize = 202;
    let wide = |x: usize, y: usize| -> [u8; 4] {
        if x == 0 || y == 0 || x == WIDE - 1 || y == 5 {
            [0; 4]
        } else if (x + y).is_multiple_of(2) {
            RED
        } else {
            BLUE
        }
    };
    let region: Vec<u8> = (0..6).flat_map(|y| (0..WIDE).flat_map(move |x| wide(x, y))).collect();
    let ratio = 2.625;
    let center = [50.13, 10.29];
    let image = render("symbol-snapped-icons-2.625", |gpu| {
        let mut atlases = SymbolAtlases::new(&gpu.ctx);
        let write = PageWrite {
            page: AtlasPage::ColorIcon(0),
            page_size: 256,
            x: 1,
            y: 1,
            width: WIDE as u32,
            height: 6,
            data: &region,
        };
        atlases.write(&gpu.ctx, &write).expect("atlas write");
        let q = quad(center, [1, 1, WIDE as u16, 6], 1.0 / ratio);
        let quads = [QuadInstance { color: [255; 4], flags: QuadInstance::SNAP, ..q }];
        let batches = [QuadBatch { atlas: AtlasPage::ColorIcon(0), instances: 0..1 }];
        // The logical viewport is the physical size over the ratio, as the engine makes it.
        let viewport = [263.0 / ratio, 53.0 / ratio];
        let symbols = SymbolFrame {
            atlases: &atlases,
            viewport,
            boxes: &[],
            quads: &quads,
            batches: &batches,
            below_puck: batches.len(),
            cuts: &[],
            puck: &[],
        };
        gpu.render(&frame(symbols, ratio, 263, 53), 263, 53)
    });
    let left = ((center[0] - WIDE as f32 / 2.0 / ratio) * ratio + 0.5).floor() as u32;
    let top = ((center[1] - 3.0 / ratio) * ratio + 0.5).floor() as u32;
    for y in 0..6 {
        for x in 0..WIDE {
            let got = pixel(&image, left + x as u32, top + y);
            let want = expected(wide(x, y as usize));
            assert!(
                got.iter().zip(want).all(|(&g, w)| g.abs_diff(w) <= 1),
                "texel ({x}, {y}) at ratio {ratio} is {got:?}, expected {want:?}"
            );
        }
    }
}

/// Signed distance from `p` to a box at `center`, half size `half`, turned `angle` clockwise, with corners rounded by
/// `radius` clamped to half its shorter side.
fn sd_round_box(p: [f32; 2], center: [f32; 2], half: [f32; 2], radius: f32, angle: f32) -> f32 {
    let [x, y] = unrotate(p, center, angle);
    let r = radius.clamp(0.0, half[0].min(half[1]));
    let q = [x.abs() - half[0] + r, y.abs() - half[1] + r];
    q[0].max(0.0).hypot(q[1].max(0.0)) + q[0].max(q[1]).min(0.0) - r
}

/// A black box.
fn text_box(center: [f32; 2], half_size: [f32; 2], radius: f32, angle: f32) -> BoxInstance {
    BoxInstance { center, half_size, angle, radius, color: BLACK8, ..BoxInstance::default() }
}

/// Text background boxes are antialiased rounded rectangles: radii past half the shorter side make pills, and boxes
/// turn around their centre.
#[test]
fn boxes_are_rounded_rectangles() {
    let boxes = [
        // A pill (radius clamped to 14), a turned rounded box, and a tall pill (radius clamped to half its width).
        text_box([60.3, 30.2], [44.0, 14.0], 100.0, 0.0),
        text_box([170.3, 40.2], [40.0, 16.0], 6.0, PI / 6.0),
        text_box([60.3, 84.2], [10.0, 22.0], 50.0, 0.0),
    ];
    let image = render("symbol-boxes", |gpu| {
        let atlases = SymbolAtlases::new(&gpu.ctx);
        gpu.render(&frame(symbols(&atlases, [240, 112], &boxes, &[], &[]), 1.0, 240, 112), 240, 112)
    });
    let sd = |p| boxes.iter().map(|b| sd_round_box(p, b.center, b.half_size, b.radius, b.angle)).reduce(f32::min);
    let error = assert_coverage(&image, sd, 0.01);
    println!("boxes: largest ink error {error:.4}");
    // The pill's ends are round: 14 px from the end's centre, not the box's corner.
    assert!(ink(&image, 17, 17) == 0.0 && ink(&image, 60, 17) == 1.0);
}

/// The error function, to 1.5e-7 (Abramowitz and Stegun 7.1.26).
fn erf(x: f64) -> f64 {
    let t = 1.0 / (1.0 + 0.327_591_1 * x.abs());
    let poly =
        t * (0.254_829_592 + t * (-0.284_496_736 + t * (1.421_413_741 + t * (-1.453_152_027 + t * 1.061_405_429))));
    (1.0 - poly * (-x * x).exp()).copysign(x)
}

/// A box shadow is the box moved by the offset (on screen) and blurred by a Gaussian of σ = blur / 2 combined with
/// the pixel filter, across its nearest edge; the box covers it; it falls off monotonically.
#[test]
fn box_shadows_blur_the_box_below_it() {
    const GREY8: [u8; 4] = [128, 128, 128, 255];
    let shadow = BoxInstance {
        color: GREY8,
        shadow_color: [0, 0, 0, 128],
        shadow_offset: [0.0, 8.0],
        shadow_blur: 6.0,
        ..text_box([64.0, 40.0], [40.0, 12.0], 4.0, 0.0)
    };
    // A second box with a transparent shadow, and a transparent box with a shadow: each draws only what shows.
    let others = [
        BoxInstance { shadow_color: [0, 0, 0, 0], ..text_box([160.0, 40.0], [20.0, 12.0], 0.0, 0.0) },
        BoxInstance {
            color: [0; 4],
            shadow_color: [0, 0, 0, 255],
            shadow_blur: 0.0,
            ..text_box([160.0, 80.0], [20.0, 6.0], 0.0, 0.0)
        },
    ];
    let boxes = [shadow, others[0], others[1]];
    let image = render("symbol-box-shadow", |gpu| {
        let atlases = SymbolAtlases::new(&gpu.ctx);
        gpu.render(&frame(symbols(&atlases, [200, 96], &boxes, &[], &[]), 1.0, 200, 96), 200, 96)
    });
    let sigma = (f64::from(shadow.shadow_blur / 2.0).powi(2) + 1.0 / (2.0 * std::f64::consts::PI)).sqrt();
    let (error, x, y) = largest_difference(&image, |p| {
        if p[0] > 128.0 {
            return None;
        }
        let d = f64::from(sd_round_box(p, [64.0, 48.0], shadow.half_size, shadow.radius, 0.0));
        let dark = 128.0 / 255.0 * (0.5 - 0.5 * erf(d / (sigma * std::f64::consts::SQRT_2))) as f32;
        let cover = coverage(sd_round_box(p, shadow.center, shadow.half_size, shadow.radius, 0.0));
        let grey = 128.0 / 255.0;
        Some(std::array::from_fn(|c| if c == 3 { 1.0 } else { (1.0 - dark) * (1.0 - cover) + grey * cover }))
    });
    println!("box shadow: largest channel error {error:.4} at ({x}, {y})");
    assert!(error <= 2.0 / 255.0, "({x}, {y}) is {:?}", pixel(&image, x, y));
    // Below the box the shadow lightens steadily; it reaches further below than above (the offset); it is symmetric.
    let column: Vec<u8> = (53..96).map(|y| pixel(&image, 64, y)[0]).collect();
    assert!(column.is_sorted() && column[0] < 200 && column[42] == 255, "{column:?}");
    assert!(pixel(&image, 64, 26)[0] > pixel(&image, 64, 54)[0] + 40);
    for (dx, y) in [(30, 50), (41, 60), (45, 48)] {
        let (left, right) = (pixel(&image, 64 - dx, y)[0], pixel(&image, 63 + dx, y)[0]);
        assert!(left.abs_diff(right) <= 1, "({dx}, {y}): {left} vs {right}");
    }
    // The second box has no shadow; the third is only a sharp shadow.
    assert_eq!(pixel(&image, 160, 55), [255; 4]);
    assert_eq!(pixel(&image, 160, 40), [0, 0, 0, 255]);
    assert_eq!(pixel(&image, 160, 80), [0, 0, 0, 255]);
}

/// Batches draw their instances from their pages, whatever the pages and wherever the instances are in the buffer
/// (after the boxes, in the middle, merged or not); quads no batch refers to, batches past the end and batches of
/// pages that don't exist draw nothing. Symbols go over the map's layers, unclipped by its tiles, and leave the
/// target opaque. Drawn in every tile-index mode, as every render test.
#[test]
fn batches_draw_from_their_pages_over_the_map() {
    const E: i16 = TILE_EXTENT as i16;
    const LIGHT: [f32; 4] = [0.8, 0.9, 0.8, 1.0];
    const BLUE8: [u8; 4] = [0, 0, 255, 255];
    const ORANGE8: [u8; 4] = [255, 128, 0, 255];
    let image = render("symbol-batches", |gpu| {
        let mut atlases = SymbolAtlases::new(&gpu.ctx);
        let disc = put(gpu, &mut atlases, AtlasPage::Glyph(0), 64, [4, 4], DISC_SIZE, &disc_field());
        // A square on a bigger page, away from its origin.
        let square = put(gpu, &mut atlases, AtlasPage::Glyph(1), 128, [70, 70], SQUARE_SIZE, &square_field());
        // A ring as an SDF icon, on page 2 (pages 0 and 1 of SDF icons never exist).
        let c = DISC_SIZE as f32 / 2.0;
        let ring = field(DISC_SIZE, |p| (sd_disc(p, [c, c], 14.0)).abs() - 4.0);
        let ring = put(gpu, &mut atlases, AtlasPage::SdfIcon(2), 64, [0, 0], DISC_SIZE, &ring);
        let icon = put(gpu, &mut atlases, AtlasPage::ColorIcon(0), 4, [0, 0], 4, &[[0, 160, 0, 255]; 16].concat());
        let quads = [
            quad([40.0, 40.0], disc, 1.0),
            quad([120.0, 40.0], square, 1.0),
            quad([200.0, 40.0], square, 1.0),
            quad([280.0, 40.0], square, 1.0),
            QuadInstance { color: [255; 4], ..quad([40.0, 120.0], icon, 8.0) },
            quad([120.0, 120.0], disc, 1.0),
            QuadInstance { color: BLUE8, halo: ORANGE8, halo_width: 16, ..quad([200.0, 120.0], ring, 1.0) },
            quad([280.0, 120.0], disc, 1.0),
        ];
        let batches = [
            QuadBatch { atlas: AtlasPage::Glyph(0), instances: 0..1 },
            // Quad 1 is in no batch.
            QuadBatch { atlas: AtlasPage::Glyph(1), instances: 2..3 },
            QuadBatch { atlas: AtlasPage::Glyph(1), instances: 3..4 },
            QuadBatch { atlas: AtlasPage::Glyph(1), instances: 3..3 },
            QuadBatch { atlas: AtlasPage::ColorIcon(0), instances: 4..5 },
            QuadBatch { atlas: AtlasPage::Glyph(0), instances: 5..6 },
            QuadBatch { atlas: AtlasPage::SdfIcon(2), instances: 6..7 },
            // A page that doesn't exist, and instances past the end.
            QuadBatch { atlas: AtlasPage::Glyph(5), instances: 7..8 },
            QuadBatch { atlas: AtlasPage::Glyph(0), instances: 8..100 },
        ];
        let boxes = [
            BoxInstance { color: [255, 0, 0, 255], ..text_box([160.0, 80.0], [6.0, 6.0], 0.0, 0.0) },
            BoxInstance { color: [0; 4], ..text_box([180.0, 80.0], [6.0, 6.0], 0.0, 0.0) },
        ];
        // A fill over the left half, through one tile.
        let fill = gpu.fill(&[[0, 0], [E, 0], [0, E], [E, E]], &[0, 1, 2, 2, 1, 3]);
        let tiles = [support::tile(0.0, 0.0, 160.0)];
        let layers =
            [LayerDraw::Fill { group: 0, paint: FillPaint::solid(LIGHT), draws: vec![support::all(&fill, 0)] }];
        let frame = Frame {
            symbols: Some(symbols(&atlases, [320, 160], &boxes, &quads, &batches)),
            ..support::frame(&tiles, &layers, 320, 160)
        };
        gpu.render(&frame, 320, 160)
    });
    let black = [0.0, 0.0, 0.0, 1.0];
    for ((x, y), expected, what) in [
        ((40, 40), black, "disc over the fill"),
        ((120, 40), LIGHT, "the quad in no batch"),
        ((200, 40), black, "square"),
        ((280, 40), black, "square after it"),
        ((215, 40), black, "square's edge"),
        ((217, 40), WHITE, "past the square"),
        ((40, 120), [0.0, 160.0 / 255.0, 0.0, 1.0], "colour icon"),
        ((120, 120), black, "disc on the fill's edge"),
        ((200, 120), WHITE, "the ring's hole"),
        ((214, 120), [0.0, 0.0, 1.0, 1.0], "the ring"),
        ((219, 120), [1.0, 128.0 / 255.0, 0.0, 1.0], "the ring's halo"),
        ((280, 120), WHITE, "the batch of a missing page"),
        ((160, 80), [1.0, 0.0, 0.0, 1.0], "box, unclipped"),
        ((180, 80), WHITE, "transparent box"),
        ((150, 150), LIGHT, "the fill"),
    ] {
        let actual = pixel(&image, x, y);
        assert!(near(actual, expected, 1.0), "{what} at ({x}, {y}) is {actual:?}");
    }
    assert!(image.rgba.chunks_exact(4).all(|p| p[3] == 255), "the target stays opaque");
}

/// Labels before a cut are drawn just before the cut's layer: over the layers below it, under it and the layers above.
/// The rest are drawn after every layer, and so is a cut past the last layer.
#[test]
fn cuts_draw_labels_between_layers() {
    const E: i16 = TILE_EXTENT as i16;
    const LIGHT: [f32; 4] = [0.8, 0.9, 0.8, 1.0];
    const GREEN: [f32; 4] = [0.0, 0.5, 0.0, 1.0];
    let image = render("symbol-cuts", |gpu| {
        let mut atlases = SymbolAtlases::new(&gpu.ctx);
        let disc = put(gpu, &mut atlases, AtlasPage::Glyph(0), 64, [4, 4], DISC_SIZE, &disc_field());
        let quads = [
            // Before the cut: one under the top fill, one under nothing but the bottom fill.
            quad([40.0, 40.0], disc, 1.0),
            quad([40.0, 120.0], disc, 1.0),
            // After every layer.
            quad([120.0, 40.0], disc, 1.0),
            // A cut past the last layer.
            quad([240.0, 40.0], disc, 1.0),
        ];
        // Batches that would merge, if not for the cuts.
        let batches = [
            QuadBatch { atlas: AtlasPage::Glyph(0), instances: 0..2 },
            QuadBatch { atlas: AtlasPage::Glyph(0), instances: 2..3 },
            QuadBatch { atlas: AtlasPage::Glyph(0), instances: 3..4 },
        ];
        let boxes = [
            BoxInstance { color: [255, 0, 0, 255], ..text_box([80.0, 20.0], [6.0, 6.0], 0.0, 0.0) },
            BoxInstance { color: [0, 0, 255, 255], ..text_box([80.0, 60.0], [6.0, 6.0], 0.0, 0.0) },
        ];
        let cuts = [SymbolCut { layer: 1, boxes: 1, batches: 1 }, SymbolCut { layer: 5, boxes: 1, batches: 2 }];
        // The bottom fill covers the tile, the top one its upper half.
        let whole = gpu.fill(&[[0, 0], [E, 0], [0, E], [E, E]], &[0, 1, 2, 2, 1, 3]);
        let upper = gpu.fill(&[[0, 0], [E, 0], [0, E / 2], [E, E / 2]], &[0, 1, 2, 2, 1, 3]);
        let tiles = [support::tile(0.0, 0.0, 160.0)];
        let layers = [
            LayerDraw::Fill { group: 0, paint: FillPaint::solid(LIGHT), draws: vec![support::all(&whole, 0)] },
            LayerDraw::Fill { group: 0, paint: FillPaint::solid(GREEN), draws: vec![support::all(&upper, 0)] },
        ];
        let frame = Frame {
            symbols: Some(SymbolFrame { cuts: &cuts, ..symbols(&atlases, [320, 160], &boxes, &quads, &batches) }),
            ..support::frame(&tiles, &layers, 320, 160)
        };
        gpu.render(&frame, 320, 160)
    });
    let black = [0.0, 0.0, 0.0, 1.0];
    for ((x, y), expected, what) in [
        ((40, 40), GREEN, "a label before the cut, under the top fill"),
        ((40, 120), black, "a label before the cut, over the bottom fill"),
        ((80, 20), GREEN, "a box before the cut, under the top fill"),
        ((120, 40), black, "a label after the cut, over the top fill"),
        ((80, 60), [0.0, 0.0, 1.0, 1.0], "a box after the cut, over the top fill"),
        ((240, 40), black, "a label of a cut past the last layer"),
        ((120, 120), LIGHT, "the bottom fill"),
    ] {
        let actual = pixel(&image, x, y);
        assert!(near(actual, expected, 1.0), "{what} at ({x}, {y}) is {actual:?}");
    }
}

/// A renderer draws frame after frame: its instance buffer grows when a frame has many more symbols, and nothing of
/// one frame's symbols is left in the next (nor after a frame without symbols).
#[test]
fn frames_grow_the_instance_buffer_and_forget_old_symbols() {
    const SIZE: u32 = 512;
    // Frame 1: 4096 small discs (128 KiB of instances, where the buffer starts at 4 KiB), 3 px across, on a 64 × 64
    // grid 8 px apart. (So small that the field is saturated inside them: their middles are 80% covered.)
    let grid: Vec<QuadInstance> = (0..4096)
        .map(|i| quad([8.0 * (i % 64) as f32 + 4.0, 8.0 * (i / 64) as f32 + 4.0], [0, 0, 56, 56], 0.15))
        .collect();
    let images = support::render_all("symbol-frames", |gpu| {
        let mut atlases = SymbolAtlases::new(&gpu.ctx);
        let disc = put(gpu, &mut atlases, AtlasPage::Glyph(0), 64, [0, 0], DISC_SIZE, &disc_field());
        let one = [quad([40.0, 40.0], disc, 1.0)];
        let other = [quad([200.0, 200.0], disc, 1.0)];
        let batch = |n: usize| [QuadBatch { atlas: AtlasPage::Glyph(0), instances: 0..n as u32 }];
        let (b1, b4096) = (batch(1), batch(4096));
        let viewport = [SIZE, SIZE];
        let frames = [
            frame(symbols(&atlases, viewport, &[], &one, &b1), 1.0, SIZE, SIZE),
            frame(symbols(&atlases, viewport, &[], &grid, &b4096), 1.0, SIZE, SIZE),
            frame(symbols(&atlases, viewport, &[], &other, &b1), 1.0, SIZE, SIZE),
            support::frame(&[], &[], SIZE, SIZE),
        ];
        gpu.render_frames(&frames, SIZE, SIZE)
    });
    let dark = |image: &Image, x, y| ink(image, x, y) > 0.5;
    assert!(dark(&images[0], 40, 40) && !dark(&images[0], 200, 200));
    // Every disc of the grid, and nothing between them.
    for i in 0..64 {
        for j in 0..64 {
            assert!(dark(&images[1], 8 * i + 4, 8 * j + 4), "grid disc {i}, {j}");
            assert!(ink(&images[1], 8 * i, 8 * j) == 0.0, "between grid discs {i}, {j}");
        }
    }
    assert!(dark(&images[2], 200, 200) && ink(&images[2], 40, 40) == 0.0 && ink(&images[2], 4, 4) == 0.0);
    assert!(images[3].rgba.iter().all(|&v| v == 255), "a frame without symbols draws none");
}

/// Writes are checked: a new page's size, the region's bounds (a page keeps the size it was made with) and the data's
/// length; a refused write creates and writes nothing.
#[test]
fn atlas_writes_are_checked() {
    let gpu = Gpu::new(level_render::FirstInstance::Auto);
    let mut atlases = SymbolAtlases::new(&gpu.ctx);
    let mut write = |page, page_size, [x, y, width, height]: [u32; 4], data: &[u8]| {
        atlases.write(&gpu.ctx, &PageWrite { page, page_size, x, y, width, height, data })
    };
    let max = gpu.ctx.caps.max_texture_side;
    assert_eq!(write(AtlasPage::Glyph(0), 0, [0, 0, 1, 1], &[0]), Err(PageWriteError::PageSize(0)));
    assert_eq!(write(AtlasPage::Glyph(0), max + 1, [0, 0, 1, 1], &[0]), Err(PageWriteError::PageSize(max + 1)));
    // Checked against the size the new page would have.
    assert_eq!(write(AtlasPage::Glyph(0), 32, [0, 0, 33, 1], &[0; 33]), Err(PageWriteError::OutOfBounds));
    assert_eq!(write(AtlasPage::Glyph(0), 32, [0, 0, 32, 32], &[7; 1024]), Ok(()));
    // The page keeps its size of 32, whatever later writes say.
    assert_eq!(write(AtlasPage::Glyph(0), 64, [30, 0, 4, 1], &[0; 4]), Err(PageWriteError::OutOfBounds));
    assert_eq!(write(AtlasPage::Glyph(0), 32, [u32::MAX, 0, 2, 1], &[0; 2]), Err(PageWriteError::OutOfBounds));
    assert_eq!(
        write(AtlasPage::Glyph(0), 32, [0, 0, 2, 2], &[0; 3]),
        Err(PageWriteError::DataLength { len: 3, expected: 4 })
    );
    // Colour pages take four bytes a texel; an empty region is fine (and creates its page).
    assert_eq!(
        write(AtlasPage::ColorIcon(3), 16, [0, 0, 2, 2], &[0; 4]),
        Err(PageWriteError::DataLength { len: 4, expected: 16 })
    );
    assert_eq!(write(AtlasPage::ColorIcon(1), 8, [0, 0, 2, 2], &[0; 16]), Ok(()));
    assert_eq!(write(AtlasPage::SdfIcon(1), 16, [16, 16, 0, 0], &[]), Ok(()));
    assert_eq!(
        [
            AtlasPage::Glyph(0),
            AtlasPage::Glyph(1),
            AtlasPage::SdfIcon(0),
            AtlasPage::SdfIcon(1),
            AtlasPage::ColorIcon(1),
            AtlasPage::ColorIcon(3),
        ]
        .map(|page| atlases.page_size(page)),
        [Some(32), None, None, Some(16), Some(8), None]
    );
    assert_eq!(atlases.bytes(), 32 * 32 + 16 * 16 + 8 * 8 * 4);
}

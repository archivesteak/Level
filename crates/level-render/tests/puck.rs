//! The location puck on the software adapter (WARP): discs on the screen (fill, a ring outside the radius, a line
//! centred on the edge, a blurred halo) against their analytic shapes, discs on a plane seen in perspective against the
//! exact distance from their projected edge, nothing above the plane's horizon, the heading cone, and the puck's place
//! between the labels and the markers, with app icons among its parts.
//!
//! Puck shapes are in physical px; unless a test says otherwise the pixel ratio is 1.

mod support;

use level_render::{
    AtlasPage, Frame, Image, PageWrite, PuckPart, PuckShape, QuadBatch, QuadInstance, SymbolAtlases, SymbolFrame,
};
use support::{Gpu, WHITE, assert_color, ink, near, pixel, render};

const RED: [f32; 4] = [0.9, 0.1, 0.1, 1.0];
const BLUE: [f32; 4] = [0.1, 0.2, 0.9, 1.0];
const BLACK: [f32; 4] = [0.0, 0.0, 0.0, 1.0];
const CLEAR: [f32; 4] = [0.0; 4];

/// The screen around `center` (physical px) as a shape's plane, turned so that the plane's −y points `angle` radians
/// clockwise from the top of the screen.
fn screen_plane(center: [f32; 2], angle: f32) -> [[f32; 4]; 3] {
    let (s, c) = angle.sin_cos();
    let [x, y] = center;
    [[c, s, -(c * x + s * y), 0.0], [-s, c, s * x - c * y, 0.0], [0.0, 0.0, 1.0, 0.0]]
}

/// A disc on the screen at `center`: `radius` px, a stroke `width` px reaching `outset` px past the radius, and a halo
/// blurred by σ `blur` px, all in the square it reaches.
fn disc(center: [f32; 2], radius: f32, width: f32, outset: f32, blur: f32) -> PuckShape {
    let reach = radius + outset + 4.0 * blur + 2.0;
    PuckShape {
        to_local: screen_plane(center, 0.0),
        bounds: [center[0] - reach, center[1] - reach, center[0] + reach, center[1] + reach],
        size: [radius, width, outset, blur],
        kind: PuckShape::DISC,
        ..PuckShape::default()
    }
}

/// A frame of nothing but the puck `parts` over white, `width` × `height` physical px at `ratio`.
fn frame<'a>(atlases: &'a SymbolAtlases, parts: &'a [PuckPart], ratio: f32, width: u32, height: u32) -> Frame<'a> {
    symbols_frame(atlases, &[], &[], 0, parts, ratio, width, height)
}

#[allow(clippy::too_many_arguments)]
fn symbols_frame<'a>(
    atlases: &'a SymbolAtlases,
    quads: &'a [QuadInstance],
    batches: &'a [QuadBatch],
    below_puck: usize,
    puck: &'a [PuckPart],
    ratio: f32,
    width: u32,
    height: u32,
) -> Frame<'a> {
    let viewport = [width as f32 / ratio, height as f32 / ratio];
    let symbols = SymbolFrame { atlases, viewport, boxes: &[], quads, batches, below_puck, cuts: &[], puck };
    Frame { pixel_ratio: ratio, symbols: Some(symbols), ..support::frame(&[], &[], width, height) }
}

fn distance(p: [f32; 2], c: [f32; 2]) -> f32 {
    (p[0] - c[0]).hypot(p[1] - c[1])
}

/// Over white, a disc `d` px from the centre of a disc whose fill reaches `inner` px and whose stroke reaches `outer`
/// px: each edge a one-px ramp, the fill and the stroke splitting each pixel.
fn shade(d: f32, inner: f32, outer: f32, fill: [f32; 4], stroke: [f32; 4]) -> [f32; 4] {
    let whole = (outer + 0.5 - d).clamp(0.0, 1.0);
    let covered = (inner + 0.5 - d).clamp(0.0, 1.0).min(whole);
    let (a, b) = (fill[3] * covered, stroke[3] * (whole - covered));
    std::array::from_fn(|c| if c == 3 { 1.0 } else { fill[c] * a + stroke[c] * b + 1.0 - a - b })
}

/// Checks every pixel against `expected(pixel centre)` within `tolerance` / 255 per channel; returns how many pixels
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

/// A dot with a ring outside its radius, a line centred on a disc's edge, and discs at centres on pixel centres,
/// corners and in between: every pixel as the analytic coverage says.
#[test]
fn discs_fill_and_stroke_the_right_pixels() {
    // (centre, radius, stroke width, outset)
    let cases: [([f32; 2], f32, f32, f32); 4] = [
        ([24.5, 24.5], 10.0, 3.0, 3.0),
        ([72.0, 24.0], 14.3, 2.0, 1.0),
        ([116.25, 26.75], 4.0, 0.0, 0.0),
        ([152.5, 24.5], 7.0, 1.0, 0.5),
    ];
    let image = render("puck-discs", |gpu| {
        let atlases = SymbolAtlases::new(&gpu.ctx);
        let parts: Vec<PuckPart> = cases
            .iter()
            .map(|&(centre, radius, width, outset)| {
                PuckPart::Shape(PuckShape { fill: RED, stroke: BLUE, ..disc(centre, radius, width, outset, 0.0) })
            })
            .collect();
        gpu.render(&frame(&atlases, &parts, 1.0, 176, 56), 176, 56)
    });
    let touched = assert_pixels(&image, 1.5, |p| {
        let &(centre, radius, width, outset) =
            cases.iter().min_by(|a, b| distance(p, a.0).total_cmp(&distance(p, b.0))).unwrap();
        shade(distance(p, centre), radius + outset - width, radius + outset, RED, BLUE)
    });
    assert!(touched > 1000, "{touched}");
}

/// Bounds and shapes are in physical px, whatever the pixel ratio.
#[test]
fn shapes_are_in_physical_px() {
    let image = render("puck-ratio", |gpu| {
        let atlases = SymbolAtlases::new(&gpu.ctx);
        let parts = [PuckPart::Shape(PuckShape { fill: RED, stroke: BLUE, ..disc([60.0, 40.0], 20.0, 6.0, 6.0, 0.0) })];
        gpu.render(&frame(&atlases, &parts, 2.625, 120, 80), 120, 80)
    });
    assert_pixels(&image, 1.5, |p| shade(distance(p, [60.0, 40.0]), 20.0, 26.0, RED, BLUE));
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
        let gauss = (-0.5 * (y / s).powi(2)).exp() / (s * std::f64::consts::TAU.sqrt());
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

/// The halo is the whole disc (fill and ring) blurred by a Gaussian of the halo's σ with the pixel filter, under the
/// disc: against a numerical convolution, for a halo wider and narrower than the dot.
#[test]
fn halos_are_the_blurred_disc_under_it() {
    // (centre, radius, ring, σ)
    let cases: [([f32; 2], f32, f32, f32); 2] = [([40.0, 40.0], 8.0, 3.0, 5.0), ([110.5, 40.5], 12.0, 0.0, 1.5)];
    let halo = [0.0, 0.1, 0.3, 0.6];
    let image = render("puck-halo", |gpu| {
        let atlases = SymbolAtlases::new(&gpu.ctx);
        let parts: Vec<PuckPart> = cases
            .iter()
            .map(|&(centre, radius, ring, blur)| {
                PuckPart::Shape(PuckShape { fill: RED, stroke: WHITE, halo, ..disc(centre, radius, ring, ring, blur) })
            })
            .collect();
        gpu.render(&frame(&atlases, &parts, 1.0, 160, 80), 160, 80)
    });
    let touched = assert_pixels(&image, 2.5, |p| {
        let &(centre, radius, ring, blur) =
            cases.iter().min_by(|a, b| distance(p, a.0).total_cmp(&distance(p, b.0))).unwrap();
        let d = distance(p, centre);
        let sigma = (blur * blur + 1.0 / std::f32::consts::TAU).sqrt();
        let shadow = halo[3] * blurred_disc(d, radius + ring, sigma);
        let dot = shade(d, radius, radius + ring, RED, WHITE);
        let cover = (radius + ring + 0.5 - d).clamp(0.0, 1.0);
        // The dot over the halo over white: where the dot covers a, (1 − a) of the haloed white shows.
        std::array::from_fn(|c| if c == 3 { 1.0 } else { dot[c] - (1.0 - cover) * shadow * (1.0 - halo[c]) })
    });
    assert!(touched > 2000, "{touched}");
}

/// A 3 × 3 matrix times a point, by rows.
fn apply(m: &[[f64; 3]; 3], p: [f64; 2]) -> [f64; 3] {
    std::array::from_fn(|i| m[i][0] * p[0] + m[i][1] * p[1] + m[i][2])
}

/// The inverse of a 3 × 3 matrix.
fn inverse(m: &[[f64; 3]; 3]) -> [[f64; 3]; 3] {
    let c = |r0: usize, r1: usize, c0: usize, c1: usize| m[r0][c0] * m[r1][c1] - m[r0][c1] * m[r1][c0];
    let cof = [
        [c(1, 2, 1, 2), -c(1, 2, 0, 2), c(1, 2, 0, 1)],
        [-c(0, 2, 1, 2), c(0, 2, 0, 2), -c(0, 2, 0, 1)],
        [c(0, 1, 1, 2), -c(0, 1, 0, 2), c(0, 1, 0, 1)],
    ];
    let det = m[0][0] * cof[0][0] + m[0][1] * cof[0][1] + m[0][2] * cof[0][2];
    std::array::from_fn(|i| std::array::from_fn(|j| cof[j][i] / det))
}

/// A plane seen in perspective, tilted away and turned: plane units (metres, say) to homogeneous physical px. The
/// plane's origin is at (100, `y`), and its far side runs up towards a horizon about 1.38 / `depth` px above that
/// (`depth`: how fast the depth grows per unit towards the far side).
fn tilted(depth: f64, y: f64) -> [[f64; 3]; 3] {
    let (s, c) = 0.4f64.sin_cos();
    // Turned, 2.5 px per unit across and 1.5 along, divided by the depth; then moved on screen, which adds the move
    // times the depth row to the first two rows.
    [[2.5 * c, -2.5 * s - 100.0 * depth, 100.0], [1.5 * s, 1.5 * c - y * depth, y], [0.0, -depth, 1.0]]
}

/// Signed distance (px, negative inside) from `p` to the image of the circle of `radius` around the plane's origin,
/// measured along the image of its edge (`edge`, 4096 points), with the inside from `to_plane`. Pixels more than a few
/// px from the edge get ±10.
fn projected_circle_distance(p: [f64; 2], to_plane: &[[f64; 3]; 3], radius: f64, edge: &[[f64; 2]]) -> f64 {
    let q = apply(to_plane, p);
    let from_centre = (q[0] / q[2]).hypot(q[1] / q[2]);
    let inside = q[2] > 0.0 && from_centre < radius;
    // At least 0.9 px per unit anywhere in view: 4 units off, the pixel is well clear of the edge.
    if q[2] > 0.0 && (from_centre - radius).abs() > 4.0 {
        return if inside { -10.0 } else { 10.0 };
    }
    let mut nearest = f64::INFINITY;
    for (a, b) in edge.iter().zip(edge.iter().cycle().skip(1)) {
        let ab = [b[0] - a[0], b[1] - a[1]];
        let ap = [p[0] - a[0], p[1] - a[1]];
        let t = ((ap[0] * ab[0] + ap[1] * ab[1]) / (ab[0] * ab[0] + ab[1] * ab[1])).clamp(0.0, 1.0);
        nearest = nearest.min((ap[0] - ab[0] * t).hypot(ap[1] - ab[1] * t));
    }
    if inside { -nearest } else { nearest }
}

/// A disc on a plane in perspective (an accuracy circle on a tilted map): its fill, and a line centred on its edge,
/// cover the pixels the exact distance from its projected edge says, in screen px: the edge is one px wide
/// everywhere, however foreshortened.
#[test]
fn discs_on_a_tilted_plane_are_exact() {
    let to_screen = tilted(0.008, 100.0);
    let to_plane = inverse(&to_screen);
    let rows = to_plane.map(|r| [r[0] as f32, r[1] as f32, r[2] as f32, 0.0]);
    let radius = 30.0;
    let edge: Vec<[f64; 2]> = (0..4096)
        .map(|i| {
            let t = f64::from(i) / 4096.0 * std::f64::consts::TAU;
            let h = apply(&to_screen, [radius * t.cos(), radius * t.sin()]);
            [h[0] / h[2], h[1] / h[2]]
        })
        .collect();
    // The whole ellipse is in the target.
    assert!(edge.iter().all(|p| p.iter().all(|&c| (8.0..192.0).contains(&c))), "{edge:?}");
    let cases = [("puck-tilted-fill", BLACK, CLEAR, 0.0, 0.0), ("puck-tilted-line", CLEAR, BLACK, 2.0, 1.0)];
    for (name, fill, stroke, width, outset) in cases {
        let image = render(name, |gpu| {
            let atlases = SymbolAtlases::new(&gpu.ctx);
            let shape = PuckShape {
                to_local: rows,
                bounds: [0.0, 0.0, 200.0, 200.0],
                fill,
                stroke,
                size: [radius as f32, width, outset, 0.0],
                kind: PuckShape::DISC,
                ..PuckShape::default()
            };
            gpu.render(&frame(&atlases, &[PuckPart::Shape(shape)], 1.0, 200, 200), 200, 200)
        });
        let mut worst = (0.0f32, 0, 0);
        let mut touched = 0;
        for y in 0..200u32 {
            for x in 0..200u32 {
                let sd = projected_circle_distance([f64::from(x) + 0.5, f64::from(y) + 0.5], &to_plane, radius, &edge);
                let sd = sd as f32;
                let whole = (0.5 - (sd - outset)).clamp(0.0, 1.0);
                let inner = (0.5 - (sd - outset + width)).clamp(0.0, 1.0).min(whole);
                let expected = if fill[3] > 0.0 { inner } else { whole - inner };
                let error = (ink(&image, x, y) - expected).abs();
                touched += usize::from(expected > 0.0);
                if error > worst.0 {
                    worst = (error, x, y);
                }
            }
        }
        // The shader takes the distance to first order (the plane's derivative at the pixel); the edge bends a
        // little across a px.
        assert!(worst.0 < 0.04, "{name}: ink off by {:.3} at ({}, {})", worst.0, worst.1, worst.2);
        assert!(touched > 500, "{name}: {touched}");
    }
}

/// Where the plane's horizon crosses the target, pixels beyond it see no plane: a disc reaching past the horizon draws
/// only on the near side (its image there is a hyperbola whose other branch would show above).
#[test]
fn nothing_is_drawn_beyond_the_horizon() {
    let to_screen = tilted(0.02, 130.0);
    let to_plane = inverse(&to_screen);
    let rows = to_plane.map(|r| [r[0] as f32, r[1] as f32, r[2] as f32, 0.0]);
    let image = render("puck-horizon", |gpu| {
        let atlases = SymbolAtlases::new(&gpu.ctx);
        let shape = PuckShape {
            to_local: rows,
            bounds: [0.0, 0.0, 200.0, 200.0],
            fill: BLACK,
            size: [400.0, 0.0, 0.0, 0.0],
            kind: PuckShape::DISC,
            ..PuckShape::default()
        };
        gpu.render(&frame(&atlases, &[PuckPart::Shape(shape)], 1.0, 200, 200), 200, 200)
    });
    // Whether a point on screen sees the plane inside the disc.
    let inside = |x: f64, y: f64| {
        let q = apply(&to_plane, [x, y]);
        q[2] > 0.0 && (q[0] / q[2]).hypot(q[1] / q[2]) < 400.0
    };
    let (mut beyond, mut near_side, mut between) = (0, 0, 0);
    for y in 0..200u32 {
        for x in 0..200u32 {
            let (cx, cy) = (f64::from(x) + 0.5, f64::from(y) + 0.5);
            // Near the horizon the plane rushes past, so the edge is judged on screen: around the pixel.
            let around = |want: bool| {
                [-1.5, 0.0, 1.5].iter().all(|dx| [-1.5, 0.0, 1.5].iter().all(|dy| inside(cx + dx, cy + dy) == want))
            };
            if apply(&to_plane, [cx, cy])[2] <= 0.0 {
                beyond += 1;
                assert_eq!(ink(&image, x, y), 0.0, "({x}, {y}) is beyond the horizon");
            } else if around(true) {
                near_side += 1;
                assert_eq!(ink(&image, x, y), 1.0, "({x}, {y}) is well inside the disc");
            } else if around(false) {
                // Between the disc's far edge and the horizon: the horizon isn't an edge of the disc.
                between += 1;
                assert_eq!(ink(&image, x, y), 0.0, "({x}, {y}) is well outside the disc");
            }
        }
    }
    assert!(
        beyond > 1000 && near_side > 1000 && between > 100,
        "{beyond} beyond, {near_side} inside, {between} between"
    );
}

/// The heading cone points along its plane's −y, turned clockwise on screen with the plane: its sides are one-px
/// ramps, and it fades from its tip to its length.
#[test]
fn cones_point_where_they_are_turned() {
    let (center, angle, length, half) = ([60.5, 60.5], 0.6f32, 50.0f32, 0.5f32);
    let image = render("puck-cone", |gpu| {
        let atlases = SymbolAtlases::new(&gpu.ctx);
        let reach = length + 1.0;
        let shape = PuckShape {
            to_local: screen_plane(center, angle),
            bounds: [center[0] - reach, center[1] - reach, center[0] + reach, center[1] + reach],
            fill: BLACK,
            size: [length, half, 0.0, 0.0],
            kind: PuckShape::CONE,
            ..PuckShape::default()
        };
        gpu.render(&frame(&atlases, &[PuckPart::Shape(shape)], 1.0, 121, 121), 121, 121)
    });
    let smoothstep = |t: f32| {
        let t = t.clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    };
    let (sin, cos) = angle.sin_cos();
    let mut worst = 0.0f32;
    for y in 0..121u32 {
        for x in 0..121u32 {
            let (dx, dy) = (x as f32 + 0.5 - center[0], y as f32 + 0.5 - center[1]);
            // Along the heading, and to its right.
            let (along, across) = (dx * sin - dy * cos, dx * cos + dy * sin);
            let d = along.hypot(across);
            let off = across.atan2(along).abs() - half;
            let edge = if off < std::f32::consts::FRAC_PI_2 { d * off.sin() } else { d };
            let expected = (0.5 - edge).clamp(0.0, 1.0) * (1.0 - smoothstep(d / length));
            worst = worst.max((ink(&image, x, y) - expected).abs());
        }
    }
    assert!(worst < 0.01, "ink off by {worst:.4}");
    // Along the heading it's dark near the tip; behind it, nothing.
    let at = |t: f32| [(center[0] + t * sin) as u32, (center[1] - t * cos) as u32];
    let [x, y] = at(10.0);
    assert!(ink(&image, x, y) > 0.8, "{}", ink(&image, x, y));
    let [x, y] = at(-10.0);
    assert_eq!(ink(&image, x, y), 0.0);
}

/// A solid `color` square of 12 × 12 texels at `at` on colour page 0, and a quad drawing its middle 8 × 8 upright at
/// `center`, a texel per px, on whole pixels.
fn square(gpu: &Gpu, atlases: &mut SymbolAtlases, at: [u32; 2], color: [u8; 4], center: [f32; 2]) -> QuadInstance {
    let data = color.repeat(12 * 12);
    let write = PageWrite {
        page: AtlasPage::ColorIcon(0),
        page_size: 128,
        x: at[0],
        y: at[1],
        width: 12,
        height: 12,
        data: &data,
    };
    atlases.write(&gpu.ctx, &write).expect("atlas write");
    QuadInstance {
        center,
        rect: [at[0] as u16 + 2, at[1] as u16 + 2, 8, 8],
        scale: QuadInstance::encode_scale(1.0),
        color: [255; 4],
        flags: QuadInstance::SNAP,
        ..QuadInstance::default()
    }
}

/// The puck is drawn over the labels and under the markers, its parts in order: here a label (blue), then the puck (a
/// red disc, an app's icon, a black dot), then a marker (green), all over each other.
#[test]
fn the_puck_is_between_the_labels_and_the_markers() {
    let image = render("puck-order", |gpu| {
        let mut atlases = SymbolAtlases::new(&gpu.ctx);
        let label = square(gpu, &mut atlases, [0, 0], [0, 0, 255, 255], [30.0, 30.0]);
        let marker = square(gpu, &mut atlases, [16, 0], [0, 255, 0, 255], [42.0, 42.0]);
        let icon = square(gpu, &mut atlases, [32, 0], [255, 255, 0, 255], [36.0, 36.0]);
        let quads = [label, marker];
        let batches = [
            QuadBatch { atlas: AtlasPage::ColorIcon(0), instances: 0..1 },
            QuadBatch { atlas: AtlasPage::ColorIcon(0), instances: 1..2 },
        ];
        let parts = [
            PuckPart::Shape(PuckShape { fill: RED, ..disc([36.0, 36.0], 12.0, 0.0, 0.0, 0.0) }),
            PuckPart::Icon { atlas: AtlasPage::ColorIcon(0), quad: icon },
            PuckPart::Shape(PuckShape { fill: BLACK, ..disc([36.0, 36.0], 2.0, 0.0, 0.0, 0.0) }),
            // A page that doesn't exist: skipped.
            PuckPart::Icon { atlas: AtlasPage::SdfIcon(3), quad: icon },
        ];
        gpu.render(&symbols_frame(&atlases, &quads, &batches, 1, &parts, 1.0, 72, 72), 72, 72)
    });
    // The label alone (the label covers [26, 34) both ways, the icon [32, 40), the marker [38, 46)), and under the disc.
    assert_color(&image, 26, 26, [0.0, 0.0, 1.0, 1.0]);
    assert_color(&image, 28, 30, RED);
    // The icon over the disc, the dot over the icon, the marker over everything.
    assert_color(&image, 33, 33, [1.0, 1.0, 0.0, 1.0]);
    assert_color(&image, 36, 36, BLACK);
    assert_color(&image, 39, 39, [0.0, 1.0, 0.0, 1.0]);
    assert_color(&image, 45, 45, [0.0, 1.0, 0.0, 1.0]);
}

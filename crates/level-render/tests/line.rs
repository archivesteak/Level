//! Line layers on the software adapter (WARP), checked against analytic shapes and coverage: joins, caps, the
//! antialiasing ramp, blur, thin lines, dashes, translucency, per-feature paint, offsets, per-tile clipping, and bearing
//! and pitch (with a fill).
//!
//! Unless a test says otherwise, world px are target px (origin top left, pixel ratio 1, so dp are px), and line points
//! are px of one 256 px tile at the origin.

// `groups: &[0..n]` is one clip group spanning n tiles, not a list of numbers.
#![allow(clippy::single_range_in_vec_init)]

mod support;

use std::f32::consts::{FRAC_1_SQRT_2, SQRT_2};

use level_geometry::vertex::{FillPaintVertex, LinePaintVertex};
use level_geometry::{LineCap, LineJoin, LineStyle};
use level_render::{Dash, FillPaint, Frame, LayerDraw, LinePaint, MeshKind, TileMesh};
use support::{
    BLACK, Lines, WHITE, all, assert_shape, distance_to_segment, frame, ink, near, pixel, render, sd_box, sd_disc,
    sd_stroke, tile, unit_tile, world,
};

const GREY: [f32; 4] = [0.5, 0.5, 0.5, 1.0];

fn style(join: LineJoin, cap: LineCap) -> LineStyle {
    LineStyle::new(join, cap)
}

const BUTT: LineStyle = LineStyle::new(LineJoin::Miter, LineCap::Butt);

/// A line layer drawing all of `mesh` in tile 0.
fn layer(mesh: &TileMesh, paint: LinePaint) -> LayerDraw<'_> {
    LayerDraw::Line { group: 0, paint, draws: vec![all(mesh, 0)] }
}

/// The ink (coverage of black over white) the renderer gives a pixel whose centre is `d` px from the centre of a line
/// `width` px wide with `blur` px of blur, unpitched: a ramp one px wide (plus the blur, inwards) centred on the edge,
/// and lines under one px drawn one px wide with their ink scaled by the width.
fn coverage(d: f32, width: f32, blur: f32) -> f32 {
    let edge = 0.5 * width.max(1.0) + 0.5;
    width.min(1.0) * ((edge - d) / (1.0 + blur)).clamp(0.0, 1.0)
}

/// Checks the ink of column `x` for rows `rows` against `expected(row centre)`, within `tolerance`.
#[track_caller]
fn assert_column(image: &level_render::Image, x: u32, rows: std::ops::Range<u32>, expected: impl Fn(f32) -> f32) {
    for y in rows {
        let (actual, want) = (ink(image, x, y), expected(y as f32 + 0.5));
        assert!((actual - want).abs() <= 0.02, "({x}, {y}): ink {actual:.3}, expected {want:.3}");
    }
}

/// L-shaped lines (right, then up), 16 px wide, with each join: covered exactly where the analytic stroke is.
#[test]
fn joins_cover_the_right_pixels() {
    const JOINS: [LineJoin; 3] = [LineJoin::Miter, LineJoin::Bevel, LineJoin::Round];
    let corner = |i: usize| -> [[f32; 2]; 3] {
        let x = 80.0 * i as f32;
        [[x + 8.0, 72.0], [x + 56.0, 72.0], [x + 56.0, 8.0]]
    };
    let image = render("line-joins", |gpu| {
        let lines = JOINS
            .iter()
            .enumerate()
            .fold(Lines::new(), |lines, (i, &join)| lines.add(&corner(i), false, style(join, LineCap::Butt)));
        let mesh = gpu.lines(&lines);
        let tiles = [unit_tile()];
        let layers = [layer(&mesh, LinePaint::solid(BLACK, 16.0))];
        gpu.render(&frame(&tiles, &layers, 240, 96), 240, 96)
    });
    let sd = |p: [f32; 2]| {
        (0..3)
            .map(|i| {
                let [a, b, c] = corner(i);
                let body = sd_stroke(p, a, b, 8.0, 0.0).min(sd_stroke(p, b, c, 8.0, 0.0));
                // The outer corner of the turn, below and right of the joint.
                let square = sd_box(p, b, [b[0] + 8.0, b[1] + 8.0]);
                let join = match JOINS[i] {
                    LineJoin::Miter => square,
                    LineJoin::Bevel => square.max((p[0] - b[0] + p[1] - b[1] - 8.0) / SQRT_2),
                    LineJoin::Round => square.max(sd_disc(p, b, 8.0)),
                };
                body.min(join)
            })
            .fold(f32::INFINITY, f32::min)
    };
    let (inside, outside) = assert_shape(&image, sd, 1.0, BLACK, WHITE, 2.0);
    assert!(inside > 3000 && outside > 10000, "{inside} {outside}");
}

/// Horizontal lines 16 px wide with each cap.
#[test]
fn caps_cover_the_right_pixels() {
    let line = |y: f32| [[32.0, y], [96.0, y]];
    let image = render("line-caps", |gpu| {
        let lines = Lines::new()
            .add(&line(16.0), false, style(LineJoin::Miter, LineCap::Butt))
            .add(&line(48.0), false, style(LineJoin::Miter, LineCap::Square))
            .add(&line(80.0), false, style(LineJoin::Miter, LineCap::Round));
        let mesh = gpu.lines(&lines);
        let tiles = [unit_tile()];
        let layers = [layer(&mesh, LinePaint::solid(BLACK, 16.0))];
        gpu.render(&frame(&tiles, &layers, 128, 96), 128, 96)
    });
    let sd = |p: [f32; 2]| {
        let [a, b] = line(16.0);
        let butt = sd_stroke(p, a, b, 8.0, 0.0);
        let [a, b] = line(48.0);
        let square = sd_stroke(p, a, b, 8.0, 8.0);
        let [a, b] = line(80.0);
        let round = distance_to_segment(p, a, b) - 8.0;
        butt.min(square).min(round)
    };
    let (inside, outside) = assert_shape(&image, sd, 1.0, BLACK, WHITE, 2.0);
    assert!(inside > 2500 && outside > 5000, "{inside} {outside}");
    // Just past the ends: only square and round caps reach there.
    let past_end = |y| ink(&image, 99, y);
    assert!(past_end(16) < 0.01 && past_end(48) > 0.99 && past_end(80) > 0.99);
}

/// The ink across an edge follows a ramp one px wide centred on it, exactly as the analytic coverage says, for
/// horizontal and slanted lines; it never goes back, and it keeps the line's area.
#[test]
fn antialiasing_ramp_is_monotonic_and_one_px_wide() {
    // The slanted line runs 2560 × 1482 tile units (30.07°), whose unit normal rounds to (−32, 55) / 63: 1% long.
    // The shader renormalises it, so the width must come out exact anyway.
    let slope = 1482.0 / 2560.0;
    let lines = Lines::new()
        // Edges at 27.3 and 33.3, between pixel centres.
        .add(&[[-16.0, 30.3], [144.0, 30.3]], false, BUTT)
        // Down to the right, through (−16, 50).
        .add(&[[-16.0, 50.0], [144.0, 50.0 + 160.0 * slope]], false, BUTT);
    assert!(lines.vertices().iter().any(|v| v.extrude == [-32, 55]), "the normal rounds as the test assumes");
    let image = render("line-antialiasing", |gpu| {
        let mesh = gpu.lines(&lines);
        let tiles = [unit_tile()];
        let layers = [layer(&mesh, LinePaint::solid(BLACK, 6.0))];
        gpu.render(&frame(&tiles, &layers, 128, 128), 128, 128)
    });
    // Across the horizontal line.
    assert_column(&image, 64, 20..41, |y| coverage((y - 30.3).abs(), 6.0, 0.0));
    let column: Vec<f32> = (20..41).map(|y| ink(&image, 64, y)).collect();
    let peak = column.iter().position(|&c| c > 0.999).expect("a covered pixel");
    assert!(column[..=peak].is_sorted() && column[peak..].iter().rev().is_sorted(), "{column:?}");
    let ramp = column.iter().filter(|&&c| c > 0.01 && c < 0.99).count();
    assert!(ramp <= 4, "{ramp} partly covered pixels across two edges: {column:?}");
    let area: f32 = column.iter().sum();
    assert!((area - 6.0).abs() < 0.03, "area {area}");

    // Across the slanted one, the ramp is one px wide perpendicular to the line.
    let angle = slope.atan();
    let (sin, cos) = angle.sin_cos();
    for x in [24, 48, 64] {
        let x_centre = x as f32 + 0.5;
        let centre_y = 50.0 + (x_centre + 16.0) * slope;
        let rows = (centre_y - 8.0) as u32..(centre_y + 8.0) as u32;
        // Distance from (x + 0.5, y) to the line through (−16, 50).
        let expected = |y: f32| coverage(((x_centre + 16.0) * sin - (y - 50.0) * cos).abs(), 6.0, 0.0);
        assert_column(&image, x, rows.clone(), expected);
        // No bias either (a line 1% too wide would add 0.07 here). Point samples of a ramp 1 / cos px tall don't
        // add up to the continuous area exactly, so compare with the samples' sum.
        let (area, want): (f32, f32) =
            rows.map(|y| (ink(&image, x, y), expected(y as f32 + 0.5))).fold((0.0, 0.0), |a, b| (a.0 + b.0, a.1 + b.1));
        assert!((area - want).abs() < 0.03, "column {x}: area {area}, expected {want}");
        assert!((want - 6.0 / cos).abs() < 0.1, "about the width across: {want}");
    }
}

/// Blur widens the ramp inwards: the ink falls off over 1 + blur px, ending where an unblurred line's ramp ends.
#[test]
fn blur_widens_the_ramp() {
    let image = render("line-blur", |gpu| {
        let lines = Lines::new().add(&[[-16.0, 20.5], [144.0, 20.5]], false, BUTT);
        let sharp = Lines::new().add(&[[-16.0, 50.5], [144.0, 50.5]], false, BUTT);
        let (blurred, sharp) = (gpu.lines(&lines), gpu.lines(&sharp));
        let tiles = [unit_tile()];
        let layers = [
            layer(&blurred, LinePaint { blur: 4.0, ..LinePaint::solid(BLACK, 12.0) }),
            layer(&sharp, LinePaint::solid(BLACK, 12.0)),
        ];
        gpu.render(&frame(&tiles, &layers, 128, 72), 128, 72)
    });
    assert_column(&image, 64, 8..34, |y| coverage((y - 20.5).abs(), 12.0, 4.0));
    let partial = |rows: std::ops::Range<u32>| rows.filter(|&y| (0.01..0.99).contains(&ink(&image, 64, y))).count();
    assert!(partial(8..34) >= 8, "blurred: {} partly covered pixels", partial(8..34));
    assert!(partial(38..64) <= 2, "sharp: {} partly covered pixels", partial(38..64));
    // Both end at the same place, 6.5 px from their centre.
    assert!(ink(&image, 64, 26) > 0.0 && ink(&image, 64, 27) == 0.0);
    assert!(ink(&image, 64, 56) > 0.0 && ink(&image, 64, 57) == 0.0);
}

/// Lines thinner than a pixel are drawn one px wide with their ink scaled by the width: centred on a row, the row
/// gets the width as ink; between rows, each gets half.
#[test]
fn sub_pixel_lines_fade() {
    const WIDTHS: [f32; 3] = [0.25, 0.5, 0.75];
    let image = render("line-thin", |gpu| {
        // Per width, a line centred on a row and one on the boundary between two rows.
        let meshes: Vec<TileMesh> = (0..WIDTHS.len())
            .map(|i| {
                let y = 8.0 + 16.0 * i as f32;
                let (centred, between) = ([[-16.0, y + 0.5], [144.0, y + 0.5]], [[-16.0, y + 64.0], [144.0, y + 64.0]]);
                gpu.lines(&Lines::new().add(&centred, false, BUTT).add(&between, false, BUTT))
            })
            .collect();
        let tiles = [unit_tile()];
        let layers: Vec<LayerDraw> =
            meshes.iter().zip(WIDTHS).map(|(mesh, width)| layer(mesh, LinePaint::solid(BLACK, width))).collect();
        gpu.render(&frame(&tiles, &layers, 128, 128), 128, 128)
    });
    for (i, width) in WIDTHS.into_iter().enumerate() {
        let y = 8 + 16 * i as u32;
        // Centred on row y.
        assert_column(&image, 64, y - 3..y + 4, |row| coverage((row - (y as f32 + 0.5)).abs(), width, 0.0));
        assert!((ink(&image, 64, y) - width).abs() < 0.02, "{width}: {}", ink(&image, 64, y));
        // On the boundary between rows y + 63 and y + 64.
        let y = y + 64;
        assert_column(&image, 64, y - 3..y + 4, |row| coverage((row - y as f32).abs(), width, 0.0));
        let area: f32 = (y - 3..y + 4).map(|row| ink(&image, 64, row)).sum();
        assert!((area - width).abs() < 0.02, "{width}: area {area}");
    }
}

/// Round dashes (for round-capped lines) are capsules: each dash reaches half a width past both ends with a round end,
/// so `[0, 2]` draws dots one width across, two widths apart. Checked against the exact shapes on a horizontal and a
/// diagonal line.
#[test]
fn round_dashes_are_dots_and_capsules() {
    const ROUND: LineStyle = LineStyle::new(LineJoin::Round, LineCap::Round);
    // The diagonal is 12 periods of 12 px long, so it ends on a dot.
    let (a, b) = ([20.0, 70.0], [20.0 + 144.0 * FRAC_1_SQRT_2, 70.0 + 144.0 * FRAC_1_SQRT_2]);
    let image = render("line-round-dashes", |gpu| {
        let dots = gpu.lines(&Lines::new().add(&[[8.0, 16.5], [248.0, 16.5]], false, ROUND));
        let dashes = gpu.lines(&Lines::new().add(&[[8.0, 48.5], [248.0, 48.5]], false, ROUND));
        let diagonal = gpu.lines(&Lines::new().add(&[a, b], false, ROUND));
        let tiles = [unit_tile()];
        let dotted =
            |width| LinePaint { dash: Some(Dash::new(&[0.0, 2.0]).rounded()), ..LinePaint::solid(BLACK, width) };
        let layers = [
            layer(&dots, dotted(8.0)),
            layer(&dashes, LinePaint { dash: Some(Dash::new(&[2.0, 2.0]).rounded()), ..LinePaint::solid(BLACK, 6.0) }),
            layer(&diagonal, dotted(6.0)),
        ];
        gpu.render(&frame(&tiles, &layers, 256, 200), 256, 200)
    });
    let sd = |p: [f32; 2]| {
        // Dots of radius 4 every 16 px from x = 8 to 248.
        let dots = (0..=15).map(|k| sd_disc(p, [8.0 + 16.0 * k as f32, 16.5], 4.0));
        // Dashes 12 px long every 24 px, radius 3; the last starts at the line's end, where the cap rounds it.
        let dashes = (0..=10).map(|k| {
            let start = 8.0 + 24.0 * k as f32;
            distance_to_segment(p, [start, 48.5], [(start + 12.0).min(248.0), 48.5]) - 3.0
        });
        // Dots of radius 3 every 12 px along the diagonal.
        let diagonal = (0..=12).map(|k| {
            let t = 12.0 * k as f32 * FRAC_1_SQRT_2;
            sd_disc(p, [a[0] + t, a[1] + t], 3.0)
        });
        dots.chain(dashes).chain(diagonal).fold(f32::INFINITY, f32::min)
    };
    let (inside, outside) = assert_shape(&image, sd, 1.0, BLACK, WHITE, 2.0);
    assert!(inside > 250 && outside > 40000, "{inside} {outside}");
}

/// The ink along the centre of a dashed line is the pattern box-filtered over each pixel: dash and gap lengths come
/// out exact (in line widths), with antialiased ends; odd lists repeat; patterns finer than a pixel average out.
#[test]
fn dashes_match_their_lengths() {
    // (dash pattern in widths, line width px); each line runs from x = 8 on its own row.
    let cases: [(&[f32], f32); 5] = [
        (&[2.0, 1.0], 4.0),
        (&[1.1, 0.9], 4.0),
        (&[3.0], 4.0),
        (&[1.0, 1.0, 2.0], 4.0),
        // A period of 0.8 px: finer than a pixel.
        (&[0.4, 0.4], 1.0),
    ];
    let row = |i: usize| 8.0 + 16.0 * i as f32;
    let image = render("line-dashes", |gpu| {
        let meshes: Vec<TileMesh> = (0..cases.len())
            .map(|i| gpu.lines(&Lines::new().add(&[[8.0, row(i) + 0.5], [248.0, row(i) + 0.5]], false, BUTT)))
            .collect();
        let tiles = [unit_tile()];
        let layers: Vec<LayerDraw> = meshes
            .iter()
            .zip(cases)
            .map(|(mesh, (dash, width))| {
                layer(mesh, LinePaint { dash: Some(Dash::new(dash)), ..LinePaint::solid(BLACK, width) })
            })
            .collect();
        gpu.render(&frame(&tiles, &layers, 256, 80), 256, 80)
    });
    for (i, (dash, width)) in cases.into_iter().enumerate() {
        // The pattern's dashes in px from the line's start, over two periods of an even list.
        let list: Vec<f32> = if dash.len() % 2 == 1 { [dash, dash].concat() } else { dash.to_vec() };
        let period: f32 = list.iter().sum::<f32>() * width;
        let mut dashes = Vec::new();
        let mut at = 0.0;
        for (k, length) in list.iter().enumerate() {
            if k % 2 == 0 {
                dashes.push((at, at + length * width));
            }
            at += length * width;
        }
        let covered = |lo: f32, hi: f32| -> f32 {
            let first = (lo / period).floor() as i32 - 1;
            (first..first + 3)
                .flat_map(|n| dashes.iter().map(move |&(a, b)| (a + n as f32 * period, b + n as f32 * period)))
                .map(|(a, b)| (hi.min(b) - lo.max(a)).max(0.0))
                .sum()
        };
        let y = row(i) as u32;
        for x in 10..246 {
            // The pixel's footprint along the line, from the line's start at x = 8.
            let lo = x as f32 - 8.0;
            let expected = if period < 1.0 { covered(0.0, period) / period } else { covered(lo, lo + 1.0) };
            let actual = ink(&image, x, y);
            assert!((actual - expected).abs() < 0.03, "{dash:?} at x = {x}: ink {actual:.3}, expected {expected:.3}");
        }
    }
    // Odd lists repeat: [3] is 12 px on, 12 px off; [1, 1, 2] is 4 on, 4 off, 8 on, 4 off, 4 on, 8 off.
    let runs = |i: usize| {
        let y = row(i) as u32;
        let mut runs = Vec::new();
        let (mut on, mut length) = (true, 0);
        for x in 8..248 {
            let dark = ink(&image, x, y) > 0.5;
            if dark == on {
                length += 1;
            } else {
                runs.push(length);
                (on, length) = (dark, 1);
            }
        }
        runs
    };
    assert_eq!(runs(2)[..6], [12, 12, 12, 12, 12, 12]);
    assert_eq!(runs(3)[..8], [4, 4, 8, 4, 4, 8, 4, 4]);
}

/// A translucent line blends once per pixel: where its geometry overlaps itself (inside sharp turns, round join fans)
/// and where it crosses itself, it is as light as anywhere else.
#[test]
fn translucent_lines_blend_once() {
    // Two sharp turns (round, and miter turned bevel by the limit), and a line crossing itself, 16 px wide.
    let v = |x: f32| [[x, 16.0], [x + 96.0, 56.0], [x, 96.0]];
    let bowtie = [[80.0, 128.0], [176.0, 208.0], [176.0, 128.0], [80.0, 208.0]];
    let image = render("line-translucent", |gpu| {
        let lines = Lines::new()
            .add(&v(16.0), false, style(LineJoin::Round, LineCap::Butt))
            .add(&v(136.0), false, style(LineJoin::Miter, LineCap::Butt))
            .add(&bowtie, false, style(LineJoin::Round, LineCap::Round));
        let mesh = gpu.lines(&lines);
        let tiles = [unit_tile()];
        let layers = [layer(&mesh, LinePaint { opacity: 0.5, ..LinePaint::solid(BLACK, 16.0) })];
        gpu.render(&frame(&tiles, &layers, 256, 224), 256, 224)
    });
    let segments: Vec<([f32; 2], [f32; 2])> = [v(16.0), v(136.0)]
        .iter()
        .flat_map(|p| [(p[0], p[1]), (p[1], p[2])])
        .chain(bowtie.windows(2).map(|w| (w[0], w[1])))
        .collect();
    // Inside the segments' rectangles: half black everywhere, overlaps included. More than 8 px from every segment
    // (past the joins and caps): white. The joins themselves are checked by the next assertion.
    let sd = |p: [f32; 2]| {
        let body = segments.iter().map(|&(a, b)| sd_stroke(p, a, b, 8.0, 0.0)).fold(f32::INFINITY, f32::min);
        let beyond = segments.iter().map(|&(a, b)| distance_to_segment(p, a, b) - 8.0).fold(f32::INFINITY, f32::min);
        if body < 0.0 { body } else { beyond.max(0.0) }
    };
    let (inside, outside) = assert_shape(&image, sd, 1.0, GREY, WHITE, 1.5);
    assert!(inside > 8000 && outside > 20000, "{inside} {outside}");
    // Nowhere darker: the joins' fans and triangles, the overlaps inside the turns and the crossing blend once too.
    let darkest = image.rgba.chunks_exact(4).map(|p| p[0]).min().unwrap();
    assert!(darkest >= 126, "a pixel is {darkest}: blended twice");
}

/// `LinePaint` meshes: each per-feature value blends between its zoom stops by its own factor and combines with the
/// layer's paint: colours (with palette tokens) multiply, widths multiply, offsets and blurs add.
#[test]
fn per_feature_line_paint_combines_with_the_paint() {
    const RED: [u8; 4] = [255, 0, 0, 255];
    const BLUE: [u8; 4] = [0, 0, 255, 255];
    const WHITE8: [u8; 4] = [255; 4];
    let palette = [[0.0, 1.0, 0.0, 1.0], [0.0, 0.0, 1.0, 1.0]];
    // Blend factors: colour 0.25, width 0.5, offset 0.75, blur 1.
    let paint = LinePaint {
        color: [1.0, 1.0, 1.0, 1.0],
        opacity: 1.0,
        width: 2.0,
        offset: 1.0,
        blur: 0.5,
        t: [0.25, 0.5, 0.75, 1.0],
        dash: None,
    };
    // (row, colours, tokens, width stops, offset stops, blur stops) in 1/16 dp.
    type Feature = (f32, [[u8; 4]; 2], [u16; 2], [u16; 2], [i16; 2], [u16; 2]);
    let features: [Feature; 3] = [
        (12.0, [RED, BLUE], [0, 0], [32, 96], [0, 64], [0, 0]),
        (40.0, [[0, 0, 0, 255]; 2], [0, 0], [16, 16], [-32, -32], [0, 32]),
        (56.0, [WHITE8; 2], [1, 2], [48, 48], [0, 0], [0, 0]),
    ];
    let image = render("line-paint", |gpu| {
        let mut vertices = Vec::new();
        let mut indices = Vec::new();
        for (y, color, token, width, offset, blur) in features {
            let lines = Lines::new().add(&[[-16.0, y], [144.0, y]], false, BUTT);
            let base = vertices.len() as u32;
            indices.extend(lines.buffers.indices.iter().map(|i| i + base));
            let paint_vertex = |&line| LinePaintVertex { line, color, width, offset, blur, token };
            vertices.extend(lines.vertices().iter().map(paint_vertex));
        }
        let mesh = gpu.mesh(MeshKind::LinePaint, vertices, indices);
        let tiles = [unit_tile()];
        let layers = [layer(&mesh, paint)];
        gpu.render(&Frame { palette: &palette, ..frame(&tiles, &layers, 128, 72) }, 128, 72)
    });
    // (centre row, width, blur, colour) each feature should come out as.
    let expected = [
        // Width (2 + 4·0.5)·2 = 8; offset 4·0.75 + 1 = 4; blur 0 + 0.5; colour red → blue at 0.25.
        (16.0, 8.0, 0.5, [0.75, 0.0, 0.25, 1.0]),
        // Width 1·2; offset −2 + 1; blur 2·1 + 0.5; black.
        (39.0, 2.0, 2.5, [0.0, 0.0, 0.0, 1.0]),
        // Width 3·2; offset 0 + 1; blur 0.5; white × green → white × blue at 0.25.
        (57.0, 6.0, 0.5, [0.0, 0.75, 0.25, 1.0]),
    ];
    for y in 0..72 {
        let centre = y as f32 + 0.5;
        let (d, width, blur, color) = expected
            .iter()
            .map(|&(c, w, b, color)| ((centre - c).abs(), w, b, color))
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .unwrap();
        let alpha = coverage(d, width, blur);
        let want: [f32; 4] = std::array::from_fn(|c| if c == 3 { 1.0 } else { color[c] * alpha + 1.0 - alpha });
        let actual = pixel(&image, 64, y);
        assert!(near(actual, want, 3.0), "row {y}: {actual:?}, expected {:?}", want.map(|c| c * 255.0));
    }
}

/// Offsets move a line to the right of its direction, caps and joins with it: square caps exactly, round caps shrink
/// into butt ends rather than hooking back, and outward joins are the joins of the offset line, with nothing drawn
/// between the original joint and the offset line.
#[test]
fn offsets_move_lines_sideways() {
    let image = render("line-offset", |gpu| {
        let lines = Lines::new()
            // Rightwards, butt caps: offset down.
            .add(&[[16.0, 16.0], [112.0, 16.0]], false, BUTT)
            // Leftwards, square caps: offset up.
            .add(&[[112.0, 48.0], [16.0, 48.0]], false, style(LineJoin::Miter, LineCap::Square))
            // Rightwards, round caps.
            .add(&[[16.0, 80.0], [112.0, 80.0]], false, style(LineJoin::Miter, LineCap::Round));
        let mesh = gpu.lines(&lines);
        let tiles = [unit_tile()];
        let layers = [layer(&mesh, LinePaint { offset: 6.0, ..LinePaint::solid(BLACK, 4.0) })];
        gpu.render(&frame(&tiles, &layers, 128, 96), 128, 96)
    });
    let sd = |p: [f32; 2]| {
        let butt = sd_box(p, [16.0, 20.0], [112.0, 24.0]);
        let square = sd_box(p, [14.0, 40.0], [114.0, 44.0]);
        // The round caps' shrunk half discs have no room at this offset: butt ends.
        let round = sd_box(p, [16.0, 84.0], [112.0, 88.0]);
        butt.min(square).min(round)
    };
    let (inside, outside) = assert_shape(&image, sd, 1.0, BLACK, WHITE, 2.0);
    assert!(inside > 400 && outside > 9000, "{inside} {outside}");

    // A right turn with the offset outwards (left, −10 px), 6 px wide, with miter and round joins.
    let turn = |x: f32| [[x, 40.0], [x + 56.0, 40.0], [x + 56.0, 112.0]];
    let image = render("line-offset-joins", |gpu| {
        let (miter, round) = (style(LineJoin::Miter, LineCap::Butt), style(LineJoin::Round, LineCap::Butt));
        let lines = Lines::new().add(&turn(16.0), false, miter).add(&turn(112.0), false, round);
        let mesh = gpu.lines(&lines);
        let tiles = [unit_tile()];
        let layers = [layer(&mesh, LinePaint { offset: -10.0, ..LinePaint::solid(BLACK, 6.0) })];
        gpu.render(&frame(&tiles, &layers, 208, 128), 208, 128)
    });
    let sd = |p: [f32; 2]| {
        // The offset lines: y = 30 from the start, then x = joint + 10 down to the end.
        let miter = sd_box(p, [16.0, 27.0], [85.0, 33.0]).min(sd_box(p, [79.0, 27.0], [85.0, 112.0]));
        let b = [168.0, 40.0];
        let straight = sd_box(p, [112.0, 27.0], [168.0, 33.0]).min(sd_box(p, [175.0, 40.0], [181.0, 112.0]));
        // The round join of the offset line: a quarter ring of radius 10 ± 3 above and right of the joint.
        let ring = ((p[0] - b[0]).hypot(p[1] - b[1]) - 10.0).abs() - 3.0;
        let quarter = (b[0] - p[0]).max(p[1] - b[1]);
        miter.min(straight.min(ring.max(quarter)))
    };
    let (inside, outside) = assert_shape(&image, sd, 1.0, BLACK, WHITE, 2.0);
    assert!(inside > 1000 && outside > 15000, "{inside} {outside}");
    // The original joints, 10 px from the offset lines, stay empty.
    assert!(ink(&image, 72, 40) == 0.0 && ink(&image, 168, 40) == 0.0);
}

/// Widths, offsets and blurs are dp: at pixel ratio 2 they cover twice the physical px.
#[test]
fn widths_and_offsets_scale_with_the_pixel_ratio() {
    let image = render("line-pixel-ratio", |gpu| {
        let mesh = gpu.lines(&Lines::new().add(&[[-8.0, 20.0], [72.0, 20.0]], false, BUTT));
        let tiles = [unit_tile()];
        let layers = [layer(&mesh, LinePaint { offset: 4.0, ..LinePaint::solid(BLACK, 3.0) })];
        // 64 × 64 logical px on a 128 × 128 target.
        let frame = Frame { pixel_ratio: 2.0, world: world(64, 64, 0.0), ..frame(&tiles, &layers, 64, 64) };
        gpu.render(&frame, 128, 128)
    });
    // Centre (20 + 4) · 2 = 48 physical px, 6 px wide.
    assert_column(&image, 64, 36..60, |y| coverage((y - 48.0).abs(), 6.0, 0.0));
}

/// Lines are clipped per tile like fills: a finer tile's lines replace a fallback tile's where it covers them, and no
/// tile's lines reach past its square, translucent or not.
#[test]
fn lines_are_clipped_per_tile() {
    for (name, opacity) in [("line-clip", 1.0), ("line-clip-translucent", 0.5)] {
        let image = render(name, |gpu| {
            // Tile 0 covers the target (128 px); tile 1, finer, its top-left quarter. Both lines overhang their tiles.
            let coarse = gpu.lines(&Lines::with_scale(32.0).add(&[[-4.0, 32.0], [132.0, 32.0]], false, BUTT));
            let fine = gpu.lines(&Lines::with_scale(64.0).add(&[[-4.0, 16.0], [100.0, 16.0]], false, BUTT));
            let tiles = [tile(0.0, 0.0, 128.0), tile(0.0, 0.0, 64.0)];
            let paint = LinePaint { opacity, ..LinePaint::solid(BLACK, 8.0) };
            let layers = [LayerDraw::Line { group: 0, paint, draws: vec![all(&coarse, 0), all(&fine, 1)] }];
            gpu.render(&Frame { groups: &[0..2], ..frame(&tiles, &layers, 128, 128) }, 128, 128)
        });
        let ink_at = |x, y| ink(&image, x, y);
        assert!((ink_at(96, 32) - opacity).abs() < 0.01, "coarse line outside the fine tile");
        assert_eq!(ink_at(32, 32), 0.0, "coarse line under the fine tile");
        assert!((ink_at(32, 16) - opacity).abs() < 0.01, "fine line in its tile");
        assert_eq!(ink_at(96, 16), 0.0, "fine line past its tile");
    }
}

/// With bearing and pitch (a real camera transform), fills and lines land where the camera projects them, and
/// translucent lines still blend once.
#[test]
fn fills_and_lines_work_at_bearing_and_pitch() {
    use level_geo::{Camera, MercatorPoint, TileId, Transform, Viewport, WrappedTileId};
    const SIZE: u32 = 128;
    const RED: [f32; 4] = [1.0, 0.0, 0.0, 1.0];
    let tile_id = WrappedTileId::new(0, TileId::new(12, 1000, 1500).expect("tile"));
    // Tile units of tile 12/1000/1500 → Mercator (4096 tiles across at zoom 12, 4096 units across a tile).
    let n = 4096.0;
    let mercator = |[x, y]: [f64; 2]| MercatorPoint::new((1000.0 + x / n) / n, (1500.0 + y / n) / n);
    let camera = Camera::new(mercator([2048.0, 2048.0]).to_lng_lat(), 12.0).with_bearing(30.0).with_pitch(50.0);
    let transform = Transform::new(camera, Viewport::new(f64::from(SIZE), f64::from(SIZE), 1.0));
    // Tile units: 8 per px at the centre, which is the tile's centre (2048, 2048).
    let line = [[1648.0, 1920.0], [2448.0, 1920.0]];
    let v = [[1850.0, 2120.0], [2250.0, 2220.0], [1850.0, 2320.0]];
    let quad = [[1650.0, 1700.0], [1850.0, 1700.0], [1850.0, 1850.0], [1650.0, 1850.0]];
    let image = render("line-pitch", |gpu| {
        let units = |p: &[[f64; 2]]| p.iter().map(|&[x, y]| [x as i32, y as i32]).collect::<Vec<_>>();
        let mut buffers = level_geometry::LineBuffers::new();
        let mut tessellator = level_geometry::LineTessellator::new();
        tessellator.tessellate(&units(&line), false, &BUTT, &mut buffers);
        let solid = gpu.mesh(MeshKind::Line, buffers.vertices.clone(), buffers.indices.clone());
        buffers.clear();
        tessellator.tessellate(&units(&v), false, &style(LineJoin::Round, LineCap::Butt), &mut buffers);
        let translucent = gpu.mesh(MeshKind::Line, buffers.vertices.clone(), buffers.indices.clone());
        let corners =
            quad.map(|[x, y]| FillPaintVertex { pos: [x as i16, y as i16], color: [[255; 4]; 2], token: [1; 2] });
        let area = gpu.mesh(MeshKind::FillPaint, corners.to_vec(), vec![0, 1, 2, 0, 2, 3]);
        let offset = transform.tile_offset(tile_id);
        let tiles = [level_render::FrameTile {
            offset: [offset.x as f32, offset.y as f32],
            px_per_unit: transform.pixels_per_tile_unit(tile_id, 4096) as f32,
        }];
        let layers = [
            // White × the palette's red.
            LayerDraw::Fill { group: 0, paint: FillPaint::solid(WHITE), draws: vec![all(&area, 0)] },
            layer(&solid, LinePaint::solid(BLACK, 8.0)),
            layer(&translucent, LinePaint { opacity: 0.5, ..LinePaint::solid(BLACK, 10.0) }),
        ];
        let frame = Frame { world: transform.world_matrix(), palette: &[RED], ..frame(&tiles, &layers, SIZE, SIZE) };
        gpu.render(&frame, SIZE, SIZE)
    });
    let screen = |u: [f64; 2]| {
        let s = transform.mercator_to_screen(mercator(u));
        [s.x as f32, s.y as f32]
    };
    let (a, b) = (screen(line[0]), screen(line[1]));
    let v_screen = v.map(screen);
    let quad_screen = quad.map(screen);
    // Signed distance to the projected quad (convex; its winding on screen may flip with the transform).
    let clockwise = {
        let [p, q, r, _] = quad_screen;
        (q[0] - p[0]) * (r[1] - p[1]) - (q[1] - p[1]) * (r[0] - p[0]) > 0.0
    };
    let sd_quad = |p: [f32; 2]| {
        (0..4)
            .map(|i| {
                let (e0, e1) = (quad_screen[i], quad_screen[(i + 1) % 4]);
                let (dx, dy) = (e1[0] - e0[0], e1[1] - e0[1]);
                let outward = (dx * (p[1] - e0[1]) - dy * (p[0] - e0[0])) / dx.hypot(dy);
                if clockwise { -outward } else { outward }
            })
            .fold(f32::NEG_INFINITY, f32::max)
    };
    let (mut on_line, mut in_fill) = (0, 0);
    for y in 0..SIZE {
        for x in 0..SIZE {
            let p = [x as f32 + 0.5, y as f32 + 0.5];
            let to_line = distance_to_segment(p, a, b);
            let [v0, v1, v2] = v_screen;
            let to_v = distance_to_segment(p, v0, v1).min(distance_to_segment(p, v1, v2));
            let to_fill = sd_quad(p);
            let near_ends = [a, b, v0, v2].iter().any(|e| (p[0] - e[0]).hypot(p[1] - e[1]) < 4.0);
            let actual = pixel(&image, x, y);
            let value = actual[0];
            if to_fill < -1.5 {
                assert!(near(actual, RED, 2.0), "({x}, {y}) in the fill is {actual:?}");
                in_fill += 1;
            } else if to_line < 0.8 && !near_ends {
                // On the projected centre line: covered.
                assert!(value <= 2, "({x}, {y}) on the line is {value}");
                on_line += 1;
            } else if to_v < 0.8 && !near_ends {
                assert!((126..=129).contains(&value), "({x}, {y}) on the translucent line is {value}");
            } else if to_line > 14.0 && to_v > 16.0 && to_fill > 1.5 {
                assert!(near(actual, WHITE, 0.0), "({x}, {y}) far from everything is {actual:?}");
            }
            if to_line > 14.0 {
                assert!(value >= 126, "({x}, {y}) is {value}: the translucent line blended twice");
            }
        }
    }
    assert!(on_line > 60 && in_fill > 100, "only {on_line} pixels on the line and {in_fill} in the fill checked");
}

//! Icons: images and SVG paths made into colour and SDF bitmaps, and the icon atlas's allocation, replacement, removal
//! and uploads. The drawn icons are saved to `target/tmp/icons/` for review.

use std::path::PathBuf;

use level_text::{
    AtlasConfig, IconAtlas, IconBitmap, IconEntry, IconError, IconImage, IconKind, SDF_BUFFER, VectorIcon, VectorPath,
    VectorStroke,
};

/// A circle of radius 10 around (12, 12) in a 24 × 24 view box, as two arcs.
const CIRCLE: &str = "M 2 12 A 10 10 0 1 0 22 12 A 10 10 0 1 0 2 12 Z";

fn circle(size_dp: f32) -> VectorIcon {
    VectorIcon {
        size_dp: [size_dp, size_dp],
        view_box: [0.0, 0.0, 24.0, 24.0],
        paths: vec![VectorPath::filled(CIRCLE, [255, 0, 0, 255])],
    }
}

fn save(name: &str, width: u32, height: u32, color: png::ColorType, data: &[u8]) {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("icons");
    std::fs::create_dir_all(&dir).expect("output folder");
    let file = std::fs::File::create(dir.join(format!("{name}.png"))).expect("png file");
    let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), width, height);
    encoder.set_color(color);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.write_header().expect("header").write_image_data(data).expect("image");
}

/// The signed distance in texels an SDF byte encodes: positive outside, 0 on the outline.
fn distance(byte: u8) -> f32 {
    (0.75 - f32::from(byte) / 255.0) * 8.0
}

#[test]
fn straight_alpha_images_are_premultiplied() {
    let pixels = [200, 100, 50, 128, 10, 20, 30, 255, 255, 255, 255, 0, 0, 0, 0, 0];
    let image = IconImage { width: 2, height: 2, pixels: &pixels, premultiplied: false, pixel_ratio: 2.0 };
    let bitmap = IconBitmap::from_image(&image, false).unwrap();
    assert_eq!(bitmap.kind, IconKind::Color);
    assert_eq!((bitmap.width, bitmap.height, bitmap.border), (2, 2, 0));
    // 200 × 128 / 255 = 100.4, 100 × 128 / 255 = 50.2, 50 × 128 / 255 = 25.1; opaque and transparent texels.
    assert_eq!(bitmap.data, [100, 50, 25, 128, 10, 20, 30, 255, 0, 0, 0, 0, 0, 0, 0, 0]);
    assert_eq!(bitmap.size_dp(), [1.0, 1.0]);

    let premultiplied = IconImage { premultiplied: true, ..image };
    assert_eq!(IconBitmap::from_image(&premultiplied, false).unwrap().data, pixels);
}

#[test]
fn colour_icons_draw_their_padding_texel() {
    let pixels: Vec<u8> = (0..6 * 4 * 4).map(|i| (i % 251) as u8 | 1).collect();
    let image = IconImage { width: 6, height: 4, pixels: &pixels, premultiplied: true, pixel_ratio: 2.0 };
    let bitmap = IconBitmap::from_image(&image, false).unwrap();
    let mut atlas = IconAtlas::default();
    let entry = atlas.insert("marker", &bitmap).unwrap();
    assert_eq!(entry.kind, IconKind::Color);
    assert_eq!(entry.size_dp, [3.0, 2.0]);
    // The quad covers the icon and the transparent texel around it.
    assert_eq!([entry.rect[2], entry.rect[3]], [8, 6]);
    assert_eq!(entry.quad_size_dp(), [4.0, 3.0]);

    let uploads = atlas.take_uploads();
    assert_eq!(uploads.len(), 1);
    let upload = &uploads[0];
    assert_eq!((upload.kind, upload.page), (IconKind::Color, entry.page));
    assert_eq!([upload.x, upload.y, upload.width, upload.height], entry.rect.map(u32::from));
    assert_eq!(upload.data.len(), 8 * 6 * 4);
    for y in 0..6 {
        for x in 0..8 {
            let texel = &upload.data[(y * 8 + x) * 4..][..4];
            if (1..7).contains(&x) && (1..5).contains(&y) {
                let source = ((y - 1) * 6 + (x - 1)) * 4;
                assert_eq!(texel, &pixels[source..source + 4], "texel ({x}, {y})");
            } else {
                assert_eq!(texel, [0; 4], "padding texel ({x}, {y})");
            }
        }
    }
    assert!(!atlas.has_uploads());
}

#[test]
fn sdf_icons_from_images_use_their_alpha() {
    // A 20 × 10 image: an opaque 10 × 10 square on its left half, transparent on the right. Colours don't matter.
    let mut pixels = vec![0u8; 20 * 10 * 4];
    for y in 0..10 {
        for x in 0..10 {
            pixels[(y * 20 + x) * 4..][..4].copy_from_slice(&[9, 99, 199, 255]);
        }
    }
    let image = IconImage { width: 20, height: 10, pixels: &pixels, premultiplied: false, pixel_ratio: 1.0 };
    let bitmap = IconBitmap::from_image(&image, true).unwrap();
    assert_eq!(bitmap.kind, IconKind::Sdf);
    let border = SDF_BUFFER;
    assert_eq!((bitmap.width, bitmap.height, bitmap.border), (20 + 2 * border, 10 + 2 * border, border));
    assert_eq!(bitmap.size_dp(), [20.0, 10.0]);
    let at = |x: u32, y: u32| distance(bitmap.data[(y * bitmap.width + x) as usize]);
    let row = border + 5;
    // Inside the square: at least the field's 2 texels in. Far to the right: saturated at 6 texels out.
    assert!(at(border + 4, row) <= -2.0 + 0.05);
    assert!(at(border + 19, row) >= 6.0 - 0.05);
    // A hard edge (texels fully in or out, as glyph stems aligned with the texels) is measured between texel centres,
    // as for glyphs: ±1 either side of it, so the outline (the zero crossing) is exactly at the edge, between texels 9
    // and 10 of the image.
    let (inside, outside) = (at(border + 9, row), at(border + 10, row));
    assert!((inside - -1.0).abs() < 0.05 && (outside - 1.0).abs() < 0.05, "{inside} {outside}");
    assert!((at(border + 12, row) - 3.0).abs() < 0.05, "{}", at(border + 12, row));

    let mut atlas = IconAtlas::default();
    let entry = atlas.insert("square", &bitmap).unwrap();
    // The quad is the field with its buffer; the atlas padding stays outside it.
    assert_eq!([entry.rect[2], entry.rect[3]], [32, 22]);
    let upload = &atlas.take_uploads()[0];
    assert_eq!((upload.kind, upload.width, upload.height), (IconKind::Sdf, 34, 24));
    assert_eq!([upload.x + 1, upload.y + 1], [u32::from(entry.rect[0]), u32::from(entry.rect[1])]);
    assert_eq!(upload.data.len(), 34 * 24);
}

#[test]
fn vector_icons_are_drawn_at_the_screens_scale() {
    // 12 dp at 2.75 px per dp (a Pixel): 33 texels, drawn straight at that size.
    let icon = VectorIcon {
        paths: vec![
            VectorPath::filled(CIRCLE, [255, 0, 0, 255]),
            // A white square in the middle, drawn over the circle.
            VectorPath::filled("M 9 9 H 15 V 15 H 9 Z", [255, 255, 255, 255]),
        ],
        ..circle(12.0)
    };
    let bitmap = IconBitmap::from_vector(&icon, 2.75, false).unwrap();
    assert_eq!((bitmap.kind, bitmap.width, bitmap.height, bitmap.border), (IconKind::Color, 33, 33, 0));
    assert_eq!(bitmap.size_dp(), [12.0, 12.0]);
    save("vector-colour", 33, 33, png::ColorType::Rgba, &bitmap.data);

    let texel = |x: u32, y: u32| -> [u8; 4] { bitmap.data[((y * 33 + x) * 4) as usize..][..4].try_into().unwrap() };
    assert_eq!(texel(16, 16), [255, 255, 255, 255], "the square");
    assert_eq!(texel(16, 6), [255, 0, 0, 255], "the circle");
    assert_eq!(texel(1, 1), [0, 0, 0, 0], "outside the circle");
    // Its area: π r² for a radius of 10 / 24 of the side, with the white square's (6 / 24 of the side) counted in.
    let covered: f32 = bitmap.data.chunks_exact(4).map(|t| f32::from(t[3]) / 255.0).sum();
    let radius = 10.0 / 24.0 * 33.0;
    let expected = std::f32::consts::PI * radius * radius;
    assert!((covered / expected - 1.0).abs() < 0.01, "covered {covered}, expected {expected}");
    // Premultiplied: no colour channel above alpha, including the antialiased edge.
    assert!(bitmap.data.chunks_exact(4).all(|t| t[0] <= t[3] && t[1] <= t[3] && t[2] <= t[3]));
}

#[test]
fn vector_sdf_icons_measure_the_distance_to_their_outline() {
    let bitmap = IconBitmap::from_vector(&circle(24.0), 2.0, true).unwrap();
    let border = SDF_BUFFER;
    assert_eq!((bitmap.kind, bitmap.width, bitmap.border), (IconKind::Sdf, 48 + 2 * border, border));
    save("vector-sdf", bitmap.width, bitmap.height, png::ColorType::Grayscale, &bitmap.data);

    // The circle has radius 20 texels around the middle of the canvas.
    let center = bitmap.width as f32 / 2.0;
    let field = |x: u32, y: u32| distance(bitmap.data[(y * bitmap.width + x) as usize]);
    let mut worst: f32 = 0.0;
    for y in 0..bitmap.height {
        for x in 0..bitmap.width {
            let (dx, dy) = (x as f32 + 0.5 - center, y as f32 + 0.5 - center);
            let exact = dx.hypot(dy) - 20.0;
            // The field spans 2 texels inside to 6 outside, and saturates beyond.
            if (-1.5..5.5).contains(&exact) {
                worst = worst.max((field(x, y) - exact).abs());
            }
        }
    }
    // Where the circle runs along texel edges (its tops and sides), texels are fully in or out, and the field measures
    // between texel centres: up to half a texel off there, as for glyphs. Elsewhere coverage places it within a
    // fraction of a texel.
    assert!(worst < 0.56, "the field is {worst} texels off the exact distance");
    // The outline itself, where the shader draws the edge, is where the field crosses zero between texel centres: on
    // every row through the circle, within a quarter texel of the exact circle.
    for y in 0..bitmap.height {
        let dy = y as f32 + 0.5 - center;
        if dy.abs() > 19.0 {
            continue;
        }
        let exact = center + (400.0 - dy * dy).sqrt();
        let x = (center as u32..bitmap.width - 1).find(|&x| field(x, y) < 0.0 && field(x + 1, y) >= 0.0).unwrap();
        let (a, b) = (field(x, y), field(x + 1, y));
        let crossing = x as f32 + 0.5 + a / (a - b);
        assert!((crossing - exact).abs() < 0.25, "row {y}: outline at {crossing}, exact {exact}");
    }

    // Strokes count as coverage too: a ring 2 units wide, with no fill.
    let ring = VectorIcon {
        paths: vec![VectorPath {
            fill: None,
            stroke: Some(VectorStroke { color: [0, 0, 255, 255], width: 2.0, round: true }),
            ..VectorPath::filled(CIRCLE, [0; 4])
        }],
        ..circle(24.0)
    };
    let ring = IconBitmap::from_vector(&ring, 2.0, true).unwrap();
    save("vector-sdf-ring", ring.width, ring.height, png::ColorType::Grayscale, &ring.data);
    let at = |x: f32| distance(ring.data[(center as u32 * ring.width + x as u32) as usize]);
    // On the ring (4 texels wide, 20 texels right of the middle), well inside; at the middle, 18 texels from its inner
    // edge.
    assert!(at(center + 20.0) <= -1.0, "{}", at(center + 20.0));
    assert!(at(center) >= 5.95);
}

/// A 24 × 24 marker: a gradient pin (red at the top, blue at the bottom) in a half-transparent group, with a white
/// dot.
#[cfg(feature = "svg")]
const PIN_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24">
  <defs>
    <linearGradient id="g" x1="0" y1="0" x2="0" y2="1">
      <stop offset="0" stop-color="#ff0000"/>
      <stop offset="1" stop-color="#0000ff"/>
    </linearGradient>
  </defs>
  <g opacity="0.5">
    <rect x="2" y="2" width="20" height="20" rx="4" fill="url(#g)"/>
  </g>
  <circle cx="12" cy="12" r="3" fill="#ffffff"/>
</svg>"##;

#[cfg(feature = "svg")]
#[test]
fn svg_documents_draw_everything_svg_draws() {
    // Its own size, 24 dp, at 2 px per dp.
    let bitmap = IconBitmap::from_svg(PIN_SVG.as_bytes(), None, 2.0, false).unwrap();
    assert_eq!((bitmap.kind, bitmap.width, bitmap.height), (IconKind::Color, 48, 48));
    assert_eq!(bitmap.size_dp(), [24.0, 24.0]);
    save("svg-colour", 48, 48, png::ColorType::Rgba, &bitmap.data);
    let texel = |x: u32, y: u32| -> [u8; 4] { bitmap.data[((y * 48 + x) * 4) as usize..][..4].try_into().unwrap() };
    // The group's opacity halves the gradient: red near the top, blue near the bottom, premultiplied (≈ 128 at half
    // alpha). The dot is opaque white; outside the rectangle is transparent.
    let [r, g, b, a] = texel(24, 6);
    assert!(a.abs_diff(128) <= 1 && r > 100 && b < 40 && g == 0, "top {:?}", [r, g, b, a]);
    let [r, _, b, a] = texel(24, 41);
    assert!(a.abs_diff(128) <= 1 && b > 100 && r < 40, "bottom {:?}", [r, b, a]);
    assert_eq!(texel(24, 24), [255; 4]);
    assert_eq!(texel(1, 1), [0; 4]);
    assert!(bitmap.data.chunks_exact(4).all(|t| t[0] <= t[3] && t[1] <= t[3] && t[2] <= t[3]));

    // Another size stretches the document over it.
    let small = IconBitmap::from_svg(PIN_SVG.as_bytes(), Some([12.0, 6.0]), 2.0, false).unwrap();
    assert_eq!((small.width, small.height), (24, 12));
    // As an SDF icon: the shape of everything drawn (the group's half alpha counts as coverage just under the edge).
    let sdf = IconBitmap::from_svg(PIN_SVG.as_bytes(), None, 2.0, true).unwrap();
    assert_eq!((sdf.kind, sdf.width, sdf.border), (IconKind::Sdf, 48 + 2 * SDF_BUFFER, SDF_BUFFER));
    save("svg-sdf", sdf.width, sdf.height, png::ColorType::Grayscale, &sdf.data);
    let middle = sdf.width / 2;
    assert!(distance(sdf.data[(middle * sdf.width + middle) as usize]) < 0.0, "the dot is inside");

    assert!(matches!(IconBitmap::from_svg(b"<svg", None, 2.0, false), Err(IconError::InvalidSvg(_))));
    assert_eq!(
        IconBitmap::from_svg(PIN_SVG.as_bytes(), Some([0.0, 1.0]), 2.0, false),
        Err(IconError::InvalidSize("size"))
    );
    assert_eq!(IconBitmap::from_svg(PIN_SVG.as_bytes(), None, 0.0, false), Err(IconError::InvalidSize("pixel ratio")));
}

#[test]
fn replacing_and_removing_icons() {
    let mut atlas = IconAtlas::default();
    let red = IconBitmap::from_vector(&circle(10.0), 2.0, false).unwrap();
    let id = atlas.id("dot");
    assert_eq!(atlas.get(id), None);
    assert!(!atlas.contains("dot"));
    let generation = atlas.generation();

    let first = atlas.insert("dot", &red).unwrap();
    assert_eq!(atlas.get(id), Some(first));
    assert!(atlas.generation() > generation);
    assert_eq!(atlas.len(), 1);

    // Replaced before the GPU took the first upload: only the new one is left to apply.
    let larger = IconBitmap::from_vector(&circle(16.0), 2.0, false).unwrap();
    let generation = atlas.generation();
    let second = atlas.insert("dot", &larger).unwrap();
    assert_eq!(atlas.find("dot"), Some(id));
    assert_eq!(atlas.get(id), Some(second));
    assert_eq!(second.size_dp, [16.0, 16.0]);
    assert!(atlas.generation() > generation);
    assert_eq!(atlas.len(), 1);
    let uploads = atlas.take_uploads();
    assert_eq!(uploads.len(), 1);
    assert_eq!(uploads[0].width, 34);

    // Removing keeps the name's id: tiles holding it find nothing, and find the icon again once it's back.
    let generation = atlas.generation();
    assert!(atlas.remove("dot"));
    assert!(!atlas.remove("dot"));
    assert!(atlas.generation() > generation);
    assert_eq!((atlas.get(id), atlas.len(), atlas.is_empty()), (None, 0, true));
    assert_eq!(atlas.id("dot"), id);
    assert_eq!(atlas.name(id), Some("dot"));
    atlas.insert("dot", &red).unwrap();
    assert!(atlas.get(id).is_some());
}

#[test]
fn only_icons_tiles_use_bump_the_generation() {
    let mut atlas = IconAtlas::default();
    let dot = IconBitmap::from_vector(&circle(10.0), 2.0, false).unwrap();
    // Markers look icons up by name every frame: no tile to rebuild.
    let generation = atlas.generation();
    atlas.insert("marker", &dot).unwrap();
    atlas.insert("marker", &dot).unwrap();
    assert!(atlas.remove("marker"));
    assert_eq!(atlas.generation(), generation);
    // A tile looked the name up (registered or not): changes to it now rebuild tiles.
    let (id, entry) = atlas.lookup("pin");
    assert_eq!((atlas.find("pin"), entry), (Some(id), None));
    atlas.insert("pin", &dot).unwrap();
    assert!(atlas.generation() > generation);
    let generation = atlas.generation();
    assert!(atlas.remove("pin"));
    assert!(atlas.generation() > generation);
}

#[test]
fn blank_icons_are_cleared_slots() {
    let mut atlas = IconAtlas::default();
    let entry = atlas.insert_blank("view", 30, 20, 2.5).unwrap();
    assert_eq!((entry.kind, entry.size_dp, entry.texels_per_dp), (IconKind::Color, [12.0, 8.0], 2.5));
    assert_eq!(entry.padding, 1);
    let [x, y, width, height] = entry.inner_rect();
    assert_eq!([x, y, width, height], [u32::from(entry.rect[0]) + 1, u32::from(entry.rect[1]) + 1, 30, 20]);
    // One upload: zeros over the icon and its padding.
    let uploads = atlas.take_uploads();
    assert_eq!(uploads.len(), 1);
    assert_eq!((uploads[0].width, uploads[0].height), (32, 22));
    assert!(uploads[0].data.len() == 32 * 22 * 4 && uploads[0].data.iter().all(|&b| b == 0));
    // Its own size, the largest icon a page takes, or none.
    assert_eq!(atlas.max_side(), 1022);
    assert!(atlas.insert_blank("big", 1022, 1, 1.0).is_ok());
    assert!(matches!(atlas.insert_blank("huge", 1023, 1, 1.0), Err(IconError::TooLarge { .. })));
    assert!(matches!(atlas.insert_blank("none", 0, 4, 1.0), Err(IconError::InvalidSize(_))));
    assert!(matches!(atlas.insert_blank("ratio", 4, 4, 0.0), Err(IconError::InvalidSize(_))));
    // An image's inner rect is the image.
    let dot = IconBitmap::from_vector(&circle(10.0), 2.0, false).unwrap();
    let image = atlas.insert("dot", &dot).unwrap();
    assert_eq!(image.inner_rect()[2..], [20, 20]);
}

#[test]
fn icons_never_overlap() {
    let mut atlas = IconAtlas::new(AtlasConfig { page_size: 256, max_pages: 8, padding: 1 });
    let mut entries: Vec<IconEntry> = Vec::new();
    for i in 0..120u32 {
        let (width, height) = (4 + i * 7 % 29, 3 + i * 11 % 37);
        let pixels = vec![255u8; (width * height * 4) as usize];
        let image = IconImage { width, height, pixels: &pixels, premultiplied: true, pixel_ratio: 1.0 };
        let bitmap = IconBitmap::from_image(&image, i % 3 == 0).unwrap();
        entries.push(atlas.insert(&format!("icon-{i}"), &bitmap).unwrap());
        // Churn: replace some and remove others as we go.
        if i % 5 == 4 {
            atlas.remove(&format!("icon-{}", i - 2));
        }
    }
    let live: Vec<IconEntry> =
        (0..120).filter_map(|i| atlas.find(&format!("icon-{i}")).and_then(|id| atlas.get(id))).collect();
    assert_eq!(live.len(), atlas.len());
    // The rectangles the atlas allocated: SDF rects plus their padding; colour rects already include it.
    let allocated = |e: &IconEntry| {
        let [x, y, w, h] = e.rect.map(i32::from);
        if e.kind == IconKind::Sdf { [x - 1, y - 1, x + w + 1, y + h + 1] } else { [x, y, x + w, y + h] }
    };
    for (i, a) in live.iter().enumerate() {
        let ra = allocated(a);
        assert!(ra[0] >= 0 && ra[1] >= 0 && ra[2] <= 256 && ra[3] <= 256);
        for b in &live[i + 1..] {
            let rb = allocated(b);
            let overlap = a.kind == b.kind
                && a.page == b.page
                && ra[0] < rb[2]
                && rb[0] < ra[2]
                && ra[1] < rb[3]
                && rb[1] < ra[3];
            assert!(!overlap, "{a:?} overlaps {b:?}");
        }
    }
}

#[test]
fn a_full_atlas_refuses_icons_and_gives_a_replaced_icon_its_room() {
    let mut atlas = IconAtlas::new(AtlasConfig { page_size: 64, max_pages: 1, padding: 1 });
    let square = |side: u32| {
        let pixels = vec![255u8; (side * side * 4) as usize];
        IconBitmap::from_image(
            &IconImage { width: side, height: side, pixels: &pixels, premultiplied: true, pixel_ratio: 1.0 },
            false,
        )
        .unwrap()
    };
    atlas.insert("big", &square(60)).unwrap();
    assert_eq!(atlas.insert("small", &square(10)), Err(IconError::Full));
    assert!(!atlas.contains("small"));
    // Too large for any page: refused, and the icon it would replace stays.
    assert_eq!(atlas.insert("big", &square(63)), Err(IconError::TooLarge { width: 63, height: 63 }));
    assert!(atlas.contains("big"));
    // Only the old icon's room fits its replacement.
    let replaced = atlas.insert("big", &square(62)).unwrap();
    assert_eq!(replaced.size_dp, [62.0, 62.0]);
    assert_eq!(atlas.len(), 1);
    // SDF icons have their own pages.
    let pixels = vec![255u8; 10 * 10 * 4];
    let sdf = IconBitmap::from_image(
        &IconImage { width: 10, height: 10, pixels: &pixels, premultiplied: true, pixel_ratio: 1.0 },
        true,
    )
    .unwrap();
    assert_eq!(atlas.insert("sdf", &sdf).unwrap().kind, IconKind::Sdf);
    assert_eq!(atlas.page_counts(), (1, 1));
}

#[test]
fn invalid_icons_are_refused() {
    let pixels = [0u8; 16];
    let image =
        |width, height, pixel_ratio| IconImage { width, height, pixels: &pixels, premultiplied: false, pixel_ratio };
    assert_eq!(
        IconBitmap::from_image(&image(2, 3, 1.0), false),
        Err(IconError::InvalidImage { len: 16, expected: 24 })
    );
    assert_eq!(IconBitmap::from_image(&image(0, 3, 1.0), false), Err(IconError::InvalidSize("image size")));
    assert_eq!(IconBitmap::from_image(&image(2, 2, 0.0), false), Err(IconError::InvalidSize("pixel ratio")));
    assert_eq!(IconBitmap::from_image(&image(2, 2, f32::NAN), true), Err(IconError::InvalidSize("pixel ratio")));
    let wide = vec![0u8; 3000 * 4];
    let wide = IconImage { width: 3000, height: 1, pixels: &wide, premultiplied: false, pixel_ratio: 1.0 };
    assert_eq!(IconBitmap::from_image(&wide, false), Err(IconError::TooLarge { width: 3000, height: 1 }));

    let broken = VectorIcon { paths: vec![VectorPath::filled("M 0 0 L nonsense", [0; 4])], ..circle(10.0) };
    assert!(matches!(IconBitmap::from_vector(&broken, 1.0, false), Err(IconError::InvalidPath(_))));
    assert_eq!(IconBitmap::from_vector(&circle(-1.0), 1.0, false), Err(IconError::InvalidSize("size")));
    assert_eq!(
        IconBitmap::from_vector(&circle(10.0), f32::INFINITY, false),
        Err(IconError::InvalidSize("pixel ratio"))
    );
    let flat = VectorIcon { view_box: [0.0, 0.0, 24.0, 0.0], ..circle(10.0) };
    assert_eq!(IconBitmap::from_vector(&flat, 1.0, false), Err(IconError::InvalidSize("view box")));

    // A bitmap whose data doesn't match its size.
    let mut bitmap = IconBitmap::from_vector(&circle(4.0), 1.0, false).unwrap();
    bitmap.data.pop();
    assert!(matches!(IconAtlas::default().insert("x", &bitmap), Err(IconError::InvalidImage { .. })));
    // An empty path set draws a transparent icon: allowed.
    let empty = VectorIcon { paths: Vec::new(), ..circle(4.0) };
    assert!(IconBitmap::from_vector(&empty, 1.0, false).unwrap().data.iter().all(|&b| b == 0));
}

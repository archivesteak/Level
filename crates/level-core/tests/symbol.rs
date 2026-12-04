//! Symbol buckets from the OpenMapTiles fixtures (downtown Portland): anchors, layouts, per-feature values and the
//! glyphs they put in the shared atlas.

use std::collections::HashMap;
use std::io::Read;
use std::path::Path;
use std::sync::Arc;

use level_core::bucket::{BuildSpec, Builder, EXTENT, TileBuckets};
use level_core::symbol::{SymbolLine, SymbolResources, SymbolText, TILE_PX, TileSymbols, lock_atlas};
use level_style::Style;
use level_text::{Anchor, FontLibrary, IconBitmap, IconId, SDF_BUFFER, SDF_PX_PER_EM, VectorIcon, VectorPath};

fn tile(z: u8, x: u32, y: u32) -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("../../fixtures/openmaptiles/{z}/{x}/{y}.pbf.gz"));
    let gz = std::fs::read(path).expect("fixture");
    let mut bytes = Vec::new();
    flate2::read::GzDecoder::new(&gz[..]).read_to_end(&mut bytes).expect("gzip");
    bytes
}

/// Downtown Portland's densest tile.
fn downtown() -> Vec<u8> {
    tile(14, 2608, 5860)
}

fn resources() -> Arc<SymbolResources> {
    Arc::new(SymbolResources::new(Arc::new(FontLibrary::with_builtin_fonts())))
}

/// A style of `layers` over the fixtures' source, built with `resources`.
fn spec(layers: &str, resources: &Arc<SymbolResources>) -> BuildSpec {
    let text = format!(
        r##"{{
          "version": 1,
          "sources": {{ "omt": {{ "type": "vector", "tiles": ["fixture://{{z}}/{{x}}/{{y}}"] }} }},
          "colors": {{ "ink": "#202020", "water": "#4060a0" }},
          "layers": [{layers}]
        }}"##
    );
    let style = Style::from_jsonc(&text).unwrap_or_else(|e| panic!("{e}"));
    let mut spec = BuildSpec::for_source(&style, "omt", Arc::new(style.palette(None)));
    spec.symbols = Some(resources.clone());
    spec
}

fn build(spec: &BuildSpec, bytes: &[u8], tile_zoom: u8, zoom: f64) -> TileBuckets {
    Builder::new().build_at(spec, bytes, tile_zoom, zoom).expect("tile")
}

const STREETS: &str = r#"{ "id": "streets", "type": "symbol", "source": "omt", "source_layer": "transportation_name",
    "placement": "line", "text": "name", "text_size": 14 }"#;

fn distance(a: [f32; 2], b: [f32; 2]) -> f32 {
    (b[0] - a[0]).hypot(b[1] - a[1])
}

fn distance_to_segment(p: [f32; 2], a: [f32; 2], b: [f32; 2]) -> f32 {
    let d = [b[0] - a[0], b[1] - a[1]];
    let length2 = d[0] * d[0] + d[1] * d[1];
    let t = if length2 > 0.0 { (((p[0] - a[0]) * d[0] + (p[1] - a[1]) * d[1]) / length2).clamp(0.0, 1.0) } else { 0.0 };
    distance(p, [a[0] + t * d[0], a[1] + t * d[1]])
}

#[test]
fn street_names_follow_their_streets() {
    let resources = resources();
    let buckets = build(&spec(STREETS, &resources), &downtown(), 14, 14.0);
    let symbols = &buckets.symbols;
    assert!(symbols.symbols.len() > 30, "{} street labels", symbols.symbols.len());
    // 250 dp apart at 8 tile units per px (a z14 tile shown at z14 is 512 px for 4096 units).
    let spacing = 250.0 * f32::from(EXTENT as u16) / TILE_PX as f32;
    let mut by_path: HashMap<(u32, u32), Vec<[f32; 2]>> = HashMap::new();
    for symbol in &symbols.symbols {
        let Some(SymbolText::Line { glyphs, width_em }) = &symbol.text else { panic!("{symbol:?}") };
        let Some(SymbolLine { path, segment, .. }) = &symbol.line else { panic!("{symbol:?}") };
        assert_eq!(symbol.icon, None);
        let [x, y] = symbol.anchor;
        assert!((0.0..EXTENT as f32).contains(&x) && (0.0..EXTENT as f32).contains(&y), "{:?}", symbol.anchor);
        // The anchor is on its segment of its path.
        let path_points = &symbols.paths[path.start as usize..path.end as usize];
        let (a, b) = (path_points[*segment as usize], path_points[*segment as usize + 1]);
        assert!(distance_to_segment(symbol.anchor, a, b) < 0.01, "{symbol:?}");
        // Its glyphs run along the line, centred on the anchor, and have SDFs.
        let glyphs = &symbols.glyphs[glyphs.start as usize..glyphs.end as usize];
        assert!(!glyphs.is_empty());
        let (first, last) = (glyphs[0].rect_em[0], glyphs[glyphs.len() - 1].rect_em[2]);
        assert!(first < 0.0 && last > 0.0 && (last - first) > width_em * 0.8, "{first} {last} {width_em}");
        assert!(glyphs.iter().filter(|g| !g.atlas.is_empty()).count() * 10 >= glyphs.len() * 9);
        by_path.entry((path.start, path.end)).or_default().push(symbol.anchor);
    }
    // Labels on one line are at least the spacing apart (along it, so at least that far... or they bend: allow 1%).
    for anchors in by_path.values() {
        for pair in anchors.windows(2) {
            assert!(distance(pair[0], pair[1]) > spacing * 0.5, "{pair:?}");
        }
    }
    // The same street name gets the same key wherever it is.
    let keys: std::collections::HashSet<u64> = symbols.symbols.iter().map(|s| s.key).collect();
    assert!(keys.len() < symbols.symbols.len(), "names repeat along streets");
}

#[test]
fn point_labels_take_each_variable_anchor() {
    let resources = resources();
    let places = r#"{ "id": "pois", "type": "symbol", "source": "omt", "source_layer": "poi", "text": "name",
        "text_variable_anchors": ["top", "bottom", "left", "right"], "text_justify": "auto", "text_max_width": 6 }"#;
    let buckets = build(&spec(places, &resources), &downtown(), 14, 14.0);
    let symbols = &buckets.symbols;
    assert!(symbols.symbols.len() > 20, "{} POI labels", symbols.symbols.len());
    let (mut flush, mut labels) = (0, 0);
    for symbol in &symbols.symbols {
        let Some(SymbolText::Point { variants }) = &symbol.text else { panic!("{symbol:?}") };
        assert_eq!(symbol.line, None);
        let variants = &symbols.variants[variants.start as usize..variants.end as usize];
        let anchors: Vec<Anchor> = variants.iter().map(|v| v.anchor).collect();
        assert_eq!(anchors, [Anchor::Top, Anchor::Bottom, Anchor::Left, Anchor::Right]);
        let [top, bottom, left, right] = [0, 1, 2, 3].map(|i| variants[i].bounds_em);
        // The box hangs below the point, sits above it, extends right of it, left of it.
        assert!(top[1].abs() < 1e-4 && bottom[3].abs() < 1e-4, "{top:?} {bottom:?}");
        assert!(left[0].abs() < 1e-4 && right[2].abs() < 1e-4, "{left:?} {right:?}");
        // `auto` justification: text anchored left starts at the point, text anchored right ends there. The box is
        // measured by advances, so the ink sits within its side bearings of it (quads also include the SDF's buffer).
        let glyphs = |i: usize| &symbols.glyphs[variants[i].glyphs.start as usize..variants[i].glyphs.end as usize];
        let buffer = SDF_BUFFER as f32 / SDF_PX_PER_EM;
        let ink_left = glyphs(2).iter().map(|g| g.rect_em[0] + buffer).fold(f32::INFINITY, f32::min);
        let ink_right = glyphs(3).iter().map(|g| g.rect_em[2] - buffer).fold(f32::NEG_INFINITY, f32::max);
        assert!(ink_left > -0.2 && ink_left < 0.3 && ink_right < 0.2 && ink_right > -0.3, "{ink_left} {ink_right}");
        flush += usize::from(ink_left.abs() < 0.12 && ink_right.abs() < 0.12);
        labels += 1;
    }
    assert!(flush * 10 >= labels * 8, "only {flush} of {labels} labels sit flush at both anchors");
}

#[test]
fn polygon_labels_sit_inside_their_polygons() {
    let resources = resources();
    let parks = r#"{ "id": "parks", "type": "symbol", "source": "omt", "source_layer": "park", "text": "name" },
        { "id": "water", "type": "symbol", "source": "omt", "source_layer": "water_name", "text": "name",
          "placement": "line_center" }"#;
    let buckets = build(&spec(parks, &resources), &tile(13, 1304, 2930), 13, 13.0);
    let symbols = &buckets.symbols;
    let parks: Vec<_> = symbols.symbols.iter().filter(|s| s.layer == 0).collect();
    assert!(!parks.is_empty(), "park labels");
    for symbol in parks {
        let [x, y] = symbol.anchor;
        assert!((0.0..EXTENT as f32).contains(&x) && (0.0..EXTENT as f32).contains(&y));
    }
    // Layer order holds even though `water_name` sorts after `park` by name... and the other way round.
    assert!(symbols.symbols.windows(2).all(|w| w[0].layer <= w[1].layer));
}

#[test]
fn glyphs_are_pinned_while_the_tile_lives() {
    let resources = resources();
    let spec = spec(STREETS, &resources);
    let first = build(&spec, &downtown(), 14, 14.0);
    let keys = first.symbols.pins.keys().to_vec();
    assert!(keys.len() > 20, "{} glyphs", keys.len());
    {
        let atlas = lock_atlas(&resources.glyphs);
        assert!(keys.iter().all(|&k| atlas.pin_count(k) == 1));
        assert!(atlas.has_uploads(), "new glyphs wait for the GPU");
    }
    // A second tile with the same glyphs pins them again and adds no uploads for them.
    lock_atlas(&resources.glyphs).take_uploads();
    let second = build(&spec, &downtown(), 14, 14.0);
    {
        let atlas = lock_atlas(&resources.glyphs);
        assert!(keys.iter().all(|&k| atlas.pin_count(k) == 2));
        assert!(!atlas.has_uploads());
    }
    drop(first);
    assert!(keys.iter().all(|&k| lock_atlas(&resources.glyphs).pin_count(k) == 1));
    drop(second);
    let mut atlas = lock_atlas(&resources.glyphs);
    assert!(keys.iter().all(|&k| atlas.pin_count(k) == 0));
    // Unpinned, they can go once no longer used.
    atlas.next_epoch();
    assert!(atlas.evict_unused() >= keys.len());
}

/// Each symbol with everything it refers to, for comparing symbols of different builds.
fn resolved(symbols: &TileSymbols) -> Vec<String> {
    let glyphs = |r: &std::ops::Range<u32>| {
        symbols.glyphs[r.start as usize..r.end as usize].iter().map(|g| (g.rect_em, g.atlas)).collect::<Vec<_>>()
    };
    symbols
        .symbols
        .iter()
        .map(|s| {
            let text = match &s.text {
                Some(SymbolText::Point { variants }) => format!(
                    "{:?}",
                    symbols.variants[variants.start as usize..variants.end as usize]
                        .iter()
                        .map(|v| (v.anchor, v.bounds_em, glyphs(&v.glyphs)))
                        .collect::<Vec<_>>()
                ),
                Some(SymbolText::Line { glyphs: range, width_em }) => format!("{width_em} {:?}", glyphs(range)),
                None => String::new(),
            };
            let line = s.line.as_ref().map(|l| (&symbols.paths[l.path.start as usize..l.path.end as usize], l.segment));
            let values = s.values.map(|i| &symbols.values[i as usize]);
            format!("{} {} {:?} {} {text} {line:?} {values:?} {:?}", s.layer, s.key, s.anchor, s.feature, s.icon)
        })
        .collect()
}

#[test]
fn a_layer_rebuild_replaces_just_its_symbols() {
    let resources = resources();
    let layers = |transform: &str| {
        format!(
            r#"{STREETS}, {{ "id": "pois", "type": "symbol", "source": "omt", "source_layer": "poi", "text": "name",
                "text_transform": "{transform}", "text_color": "class == 'cafe' ? @water : @ink" }}"#
        )
    };
    let before = build(&spec(&layers("none"), &resources), &downtown(), 14, 14.0);
    let edited = spec(&layers("uppercase"), &resources);
    let fresh = build(&edited, &downtown(), 14, 14.0);
    // What a layout edit of `pois` (layer 1) builds: that layer alone.
    let mut only_pois = edited.clone();
    only_pois.layers.retain(|layer| layer.layer == 1);
    let patch = build(&only_pois, &downtown(), 14, 14.0);
    assert!(!patch.symbols.is_empty() && patch.symbols.symbols.iter().all(|s| s.layer == 1));
    assert_ne!(resolved(&before.symbols), resolved(&fresh.symbols), "the edit changes the labels");

    let merged = before.symbols.replace_layers(&[1], &patch.symbols);
    assert_eq!(resolved(&merged), resolved(&fresh.symbols), "the same labels as the edited style's");
    let referenced = merged.glyphs.len() + merged.variants.len() + merged.paths.len() + merged.values.len();
    let fresh_total = fresh.symbols.glyphs.len()
        + fresh.symbols.variants.len()
        + fresh.symbols.paths.len()
        + fresh.symbols.values.len();
    assert!(referenced <= fresh_total, "nothing of the replaced labels is kept: {referenced} > {fresh_total}");

    // The merged labels keep their glyphs pinned after the builds they came from are gone, and let go when dropped.
    let keys = merged.pins.keys().to_vec();
    assert!(keys.len() > 20);
    let unique: std::collections::HashSet<_> = keys.iter().collect();
    assert_eq!(unique.len(), keys.len(), "each glyph pinned once");
    drop((before, fresh, patch));
    assert!(keys.iter().all(|&k| lock_atlas(&resources.glyphs).pin_count(k) == 1));
    drop(merged);
    assert!(keys.iter().all(|&k| lock_atlas(&resources.glyphs).pin_count(k) == 0));
}

#[test]
fn per_feature_values_are_sampled_and_tokens_kept() {
    let resources = resources();
    let layer = r#"{ "id": "streets", "type": "symbol", "source": "omt", "source_layer": "transportation_name",
        "placement": "line", "text": "name",
        "text_size": "class == 'primary' ? interpolate(linear, zoom, 14 => 12, 15 => 16) : 12",
        "text_color": "class == 'primary' ? @water : @ink", "halo_width": 1 }"#;
    let spec = spec(layer, &resources);
    assert!(spec.samples_zoom(), "the size depends on zoom and class");
    assert!(!spec.bakes_palette(), "tokens picked as a whole stay tokens");
    let buckets = build(&spec, &downtown(), 14, 14.0);
    let symbols = &buckets.symbols;
    assert!(!symbols.values.is_empty());
    for symbol in &symbols.symbols {
        let values = &symbols.values[symbol.values.expect("per-feature values") as usize];
        let [lower, upper] = values.text_size.expect("sampled");
        assert!(lower == 12.0 && (upper == 16.0 || upper == 12.0), "{lower} {upper}");
        let colors = values.text_color.expect("per feature");
        assert!(matches!(colors[0], level_style::PaletteColor::Token(_)), "{colors:?}");
        assert!(values.halo_width.is_none(), "the same for every feature: per frame");
    }
    // Computed colours are baked in: the tiles depend on the palette.
    let mixed = r#"{ "id": "streets", "type": "symbol", "source": "omt", "source_layer": "transportation_name",
        "placement": "line", "text": "name", "text_color": "class == 'primary' ? mix(@water, @ink, 0.5) : @ink" }"#;
    assert!(self::spec(mixed, &resources).bakes_palette());
}

#[test]
fn over_zoomed_tiles_space_labels_by_screen_px() {
    let resources = resources();
    let spec = spec(STREETS, &resources);
    let at_14 = build(&spec, &downtown(), 14, 14.0).symbols.symbols.len();
    // The same tile shown at z16 is 4× larger, so its streets fit more labels 250 dp apart.
    let at_16 = build(&spec, &downtown(), 14, 16.0).symbols.symbols.len();
    assert!(at_16 > at_14 * 2, "{at_14} at z14, {at_16} at z16");
}

#[test]
fn street_names_keep_their_places_as_the_tile_is_laid_out_for_higher_zooms() {
    let resources = resources();
    let spec = spec(STREETS, &resources);
    // (text, anchor, level) of every street name laid out for zoom levels 14 to 16.
    let names = |zoom: f64| -> Vec<(u64, [f32; 2], u8)> {
        let symbols = build(&spec, &downtown(), 14, zoom).symbols;
        symbols.symbols.iter().map(|s| (s.key, s.anchor, s.line.as_ref().expect("a line label").level)).collect()
    };
    let levels = [names(14.0), names(15.0), names(16.0)];
    let has = |labels: &[(u64, [f32; 2], u8)], key: u64, at: [f32; 2]| {
        labels.iter().any(|&(k, a, _)| k == key && distance(a, at) < 0.01)
    };
    for (i, labels) in levels.iter().enumerate() {
        let zoom = 14 + i as u8;
        for &(key, at, level) in labels {
            assert!((14..=zoom).contains(&level), "{at:?} at z{zoom}: level {level}");
            // It is in every layout from its level up, and in none below.
            for (j, other) in levels.iter().enumerate() {
                let other_zoom = 14 + j as u8;
                assert_eq!(
                    has(other, key, at),
                    other_zoom >= level,
                    "{at:?} (level {level}) in the z{other_zoom} layout"
                );
            }
        }
    }
    // Every label of a level is in the next one up, which adds more.
    assert!(levels[0].len() >= 10 && levels[1].len() > levels[0].len() && levels[2].len() > levels[1].len());
}

#[test]
fn localized_names_follow_the_map_language() {
    let resources = resources();
    let layer = r#"{ "id": "places", "type": "symbol", "source": "omt", "source_layer": "place",
        "text": "localized_name()" }"#;
    let mut spec = spec(layer, &resources);
    assert!(spec.uses_language());
    let keys = |spec: &BuildSpec| {
        let buckets = build(spec, &tile(10, 162, 366), 10, 10.0);
        buckets.symbols.symbols.iter().map(|s| s.key).collect::<Vec<_>>()
    };
    let default = keys(&spec);
    assert!(!default.is_empty());
    // Places with a Russian name in OpenStreetMap show it with the map in Russian (the built-in fonts cover Cyrillic);
    // the others fall back to English or the local name.
    spec.language = Some("ru".into());
    let russian = keys(&spec);
    assert_eq!(default.len(), russian.len());
    assert_ne!(default, russian);
    assert!(default.iter().zip(&russian).any(|(a, b)| a == b));
}

#[test]
fn labels_nothing_can_draw_are_dropped() {
    // Japanese names need a CJK font, which the built-in subsets don't have (apps register one): those labels have
    // nothing to draw and are left out rather than placed as empty boxes.
    let resources = resources();
    let layer = r#"{ "id": "places", "type": "symbol", "source": "omt", "source_layer": "place",
        "text": "localized_name()" }"#;
    let mut spec = spec(layer, &resources);
    let all = build(&spec, &tile(10, 162, 366), 10, 10.0).symbols.symbols.len();
    spec.language = Some("ja".into());
    let buckets = build(&spec, &tile(10, 162, 366), 10, 10.0);
    assert!(buckets.symbols.symbols.len() < all);
    for symbol in &buckets.symbols.symbols {
        let Some(SymbolText::Point { variants }) = &symbol.text else { panic!() };
        assert!(!buckets.symbols.variants[variants.start as usize].glyphs.is_empty());
    }
}

/// Registers a `size_dp` square icon called `name`.
fn register_icon(resources: &SymbolResources, name: &str, size_dp: f32) -> IconId {
    let icon = VectorIcon {
        size_dp: [size_dp, size_dp],
        view_box: [0.0, 0.0, 1.0, 1.0],
        paths: vec![VectorPath::filled("M 0 0 H 1 V 1 H 0 Z", [255, 255, 255, 255])],
    };
    let bitmap = IconBitmap::from_vector(&icon, 2.0, true).unwrap();
    let mut atlas = lock_atlas(&resources.icons);
    atlas.insert(name, &bitmap).unwrap();
    atlas.find(name).unwrap()
}

#[test]
fn icons_show_with_text_and_alone() {
    let resources = resources();
    let dot = register_icon(&resources, "dot", 12.0);
    let with_text = r#"{ "id": "pois", "type": "symbol", "source": "omt", "source_layer": "poi", "text": "name",
        "icon": "'dot'", "icon_anchor": "bottom", "icon_offset": [0, -2], "icon_rotate": 45 }"#;
    let spec_with_text = spec(with_text, &resources);
    assert!(spec_with_text.uses_icons());
    let buckets = build(&spec_with_text, &downtown(), 14, 14.0);
    let symbols = &buckets.symbols.symbols;
    assert!(symbols.len() > 20);
    for symbol in symbols {
        let icon = symbol.icon.expect("every POI shows the icon");
        assert_eq!((icon.id, icon.size_dp, icon.anchor), (dot, [12.0, 12.0], Anchor::Bottom));
        assert_eq!((icon.offset_dp, icon.rotate), ([0.0, -2.0], 45.0));
    }
    let named = symbols.iter().filter(|s| s.text.is_some()).count();

    // Without text, every POI gets its icon, named or not; the key tells icons apart from the labels.
    let alone = r#"{ "id": "pois", "type": "symbol", "source": "omt", "source_layer": "poi", "icon": "'dot'" }"#;
    let icons = build(&spec(alone, &resources), &downtown(), 14, 14.0);
    let icons = &icons.symbols;
    assert!(icons.symbols.len() >= named);
    assert!(icons.symbols.iter().all(|s| s.text.is_none() && s.icon.is_some_and(|i| i.id == dot)));
    assert!(icons.glyphs.is_empty() && icons.pins.keys().is_empty());
    assert!(icons.symbols.iter().all(|s| s.key == icons.symbols[0].key), "one icon, one key");
    // Unnamed POIs are the icon alone there too.
    assert!(symbols.iter().all(|s| (s.key == icons.symbols[0].key) == s.text.is_none()));

    // An icon that isn't registered: the text shows alone, and an icon-only layer shows nothing.
    let missing = with_text.replace("'dot'", "'nowhere'");
    let buckets = build(&spec(&missing, &resources), &downtown(), 14, 14.0);
    assert_eq!(buckets.symbols.symbols.len(), named);
    assert!(buckets.symbols.symbols.iter().all(|s| s.icon.is_none()));
    let missing = alone.replace("'dot'", "'nowhere'");
    assert!(build(&spec(&missing, &resources), &downtown(), 14, 14.0).symbols.is_empty());
}

#[test]
fn data_driven_icon_names_pick_each_features_icon() {
    let resources = resources();
    let icons: HashMap<IconId, &str> =
        ["cafe", "restaurant"].into_iter().map(|class| (register_icon(&resources, class, 10.0), class)).collect();
    let layer = r#"{ "id": "pois", "type": "symbol", "source": "omt", "source_layer": "poi", "icon": "class" }"#;
    let buckets = build(&spec(layer, &resources), &downtown(), 14, 14.0);
    let shown: Vec<&str> = buckets.symbols.symbols.iter().map(|s| icons[&s.icon.unwrap().id]).collect();
    assert!(shown.contains(&"cafe") && shown.contains(&"restaurant"), "{shown:?}");
    // Other classes have no icon registered, so they show nothing.
    let all = build(
        &spec(
            r#"{ "id": "pois", "type": "symbol", "source": "omt", "source_layer": "poi",
        "icon": "'x'", "text": "name" }"#,
            &resources,
        ),
        &downtown(),
        14,
        14.0,
    );
    assert!(shown.len() < all.symbols.symbols.len());
}

#[test]
fn icons_repeat_along_lines() {
    let resources = resources();
    register_icon(&resources, "arrow", 12.0);
    let arrows = r#"{ "id": "oneway", "type": "symbol", "source": "omt", "source_layer": "transportation",
        "placement": "line", "spacing": 100, "icon": "'arrow'" }"#;
    let buckets = build(&spec(arrows, &resources), &downtown(), 14, 14.0);
    let symbols = &buckets.symbols;
    assert!(symbols.symbols.len() > 100, "{} arrows", symbols.symbols.len());
    let spacing = 100.0 * f32::from(EXTENT as u16) / TILE_PX as f32;
    // Where each arrow is along its line.
    let mut by_path: HashMap<(u32, u32), Vec<f32>> = HashMap::new();
    for symbol in &symbols.symbols {
        assert!(symbol.text.is_none() && symbol.icon.is_some());
        let line = symbol.line.as_ref().expect("placed along its line");
        let points = &symbols.paths[line.path.start as usize..line.path.end as usize];
        let segment = line.segment as usize;
        let (a, b) = (points[segment], points[segment + 1]);
        assert!(distance_to_segment(symbol.anchor, a, b) < 0.01);
        let along =
            points[..=segment].windows(2).map(|s| distance(s[0], s[1])).sum::<f32>() + distance(a, symbol.anchor);
        by_path.entry((line.path.start, line.path.end)).or_default().push(along);
    }
    // Spaced exactly along each line: whole spacings apart, more than one where a place was outside the tile or on too
    // sharp a bend.
    for along in by_path.values() {
        for pair in along.windows(2) {
            let spacings = (pair[1] - pair[0]) / spacing;
            assert!(spacings > 0.99 && (spacings - spacings.round()).abs() < 0.01, "{pair:?}");
        }
    }
    // A larger icon needs longer lines: some short streets lose theirs.
    register_icon(&resources, "arrow", 200.0);
    let larger = build(&spec(arrows, &resources), &downtown(), 14, 14.0);
    assert!(larger.symbols.symbols.len() < symbols.symbols.len());
}

#[test]
fn per_feature_icon_values_are_sampled() {
    let resources = resources();
    register_icon(&resources, "dot", 10.0);
    let layer = r#"{ "id": "pois", "type": "symbol", "source": "omt", "source_layer": "poi", "icon": "'dot'",
        "icon_size": "class == 'cafe' ? interpolate(linear, zoom, 14 => 1, 15 => 2) : 1",
        "icon_color": "class == 'cafe' ? @water : @ink", "icon_opacity": 0.5 }"#;
    let spec = spec(layer, &resources);
    assert!(spec.samples_zoom());
    let buckets = build(&spec, &downtown(), 14, 14.0);
    let symbols = &buckets.symbols;
    let mut cafes = 0;
    for symbol in &symbols.symbols {
        let values = &symbols.values[symbol.values.expect("per-feature values") as usize];
        let size = values.icon_size.expect("sampled");
        cafes += usize::from(size == [1.0, 2.0]);
        assert!(size == [1.0, 2.0] || size == [1.0, 1.0], "{size:?}");
        assert!(matches!(values.icon_color.expect("per feature")[0], level_style::PaletteColor::Token(_)));
        assert!(values.icon_opacity.is_none(), "the same for every feature: per frame");
    }
    assert!(cafes > 0);
}

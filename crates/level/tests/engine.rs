//! The engine end to end, headless on the software adapter (WARP): real OpenMapTiles fixtures (downtown Portland) go
//! through the fetcher, loader, workers, tile set and renderer, come back with `Map::snapshot`, and input goes through
//! the same calls hosts make. Each test saves what it drew under Cargo's test temp folder.

use std::collections::HashMap;
use std::f64::consts::FRAC_PI_2;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

mod support;

use level::query::GeometryType;
use level::{
    Camera, ChangeReason, DVec2, EaseOptions, EdgeInsets, Engine, Event, FeatureId, FetchCompletion, FetchRequest,
    FetchResult, Fetcher, GeoJson, GesturePhase, IconImage, Image, LngLat, Map, MapStyle, MapTap, Marker,
    MarkerContent, PlatformGesture, Pointer, QueryRegion, RequestId, StyleChange, StyleError, TileBuilds, TouchEvent,
    TouchKind, Transition,
};
use parking_lot::Mutex;
use serde_json::json;
use support::{Fixtures, builtin_style, engine, save_png};

/// Physical px, at a pixel ratio of 1.
const SIZE: u32 = 256;
const TIMEOUT: Duration = Duration::from_secs(60);

const BACKGROUND: [u8; 3] = [255, 255, 255];
const WATER: [u8; 3] = [0, 0, 255];
const PARK: [u8; 3] = [0, 255, 0];
const BUILDING: [u8; 3] = [255, 0, 0];

/// Never answers (a network that hangs).
#[derive(Default)]
struct Silent(Mutex<Vec<FetchCompletion>>);

impl Fetcher for Silent {
    fn fetch(&self, _request: FetchRequest, completion: FetchCompletion) {
        self.0.lock().push(completion);
    }

    fn cancel(&self, _id: RequestId) {}
}

/// Fails every fetch while `down`, as a device without a network does, and serves the fixtures otherwise. Notes when
/// each fetch came.
#[derive(Default)]
struct Outage {
    down: AtomicBool,
    fetches: Mutex<Vec<Instant>>,
    fixtures: Fixtures,
}

impl Outage {
    /// The fetches since the first `since`.
    fn fetches_after(&self, since: usize) -> Vec<Instant> {
        self.fetches.lock()[since..].to_vec()
    }
}

impl Fetcher for Outage {
    fn fetch(&self, request: FetchRequest, completion: FetchCompletion) {
        self.fetches.lock().push(Instant::now());
        if self.down.load(Ordering::Relaxed) {
            completion.complete(FetchResult::Failed("offline".into()));
        } else {
            self.fixtures.fetch(request, completion);
        }
    }

    fn cancel(&self, _id: RequestId) {}
}

/// Water, parks and buildings in pure colours, so every pixel says what it shows.
fn style() -> MapStyle {
    MapStyle::from_jsonc(
        r##"{
          "version": 1,
          "sources": { "fixtures": { "type": "vector", "tiles": ["fixture://{z}/{x}/{y}"], "minzoom": 10, "maxzoom": 14 } },
          "layers": [
            { "id": "background", "type": "background", "color": "#ffffff" },
            { "id": "water", "type": "fill", "source": "fixtures", "source_layer": "water", "color": "#0000ff" },
            { "id": "park", "type": "fill", "source": "fixtures", "source_layer": "park", "color": "#00ff00" },
            { "id": "building", "type": "fill", "source": "fixtures", "source_layer": "building", "color": "#ff0000" }
          ]
        }"##,
    )
    .expect("valid style")
}

/// The north-west corner of tile `z/x/y`.
fn tile_corner(z: u8, x: u32, y: u32) -> LngLat {
    let n = f64::from(1u32 << z);
    let lng = f64::from(x) / n * 360.0 - 180.0;
    let lat = (std::f64::consts::PI * (1.0 - 2.0 * f64::from(y) / n)).sinh().atan().to_degrees();
    LngLat::new(lng, lat)
}

/// Where four fixture tiles meet, on the Willamette, zoomed so a z14 tile is ~724 px: the view needs all four.
fn downtown() -> Camera {
    Camera::new(tile_corner(14, 2609, 5860), 14.5)
}

fn headless_map(engine: &Engine, camera: Camera) -> Map {
    let map = engine.create_map(camera);
    map.resize(SIZE, SIZE, 1.0);
    map.set_style(style());
    map
}

fn snapshot(map: &Map, name: &str) -> Image {
    let snapshot = map.snapshot(TIMEOUT).expect("snapshot");
    save(name, &snapshot.image);
    assert!(snapshot.complete, "{name}: tiles still missing after {TIMEOUT:?}");
    snapshot.image
}

fn save(name: &str, image: &Image) {
    save_png(&PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("level-engine/{name}.png")), image);
}

fn pixel(image: &Image, x: u32, y: u32) -> [u8; 3] {
    let i = ((y * image.width + x) * 4) as usize;
    [image.rgba[i], image.rgba[i + 1], image.rgba[i + 2]]
}

fn count(image: &Image, color: [u8; 3]) -> usize {
    image.rgba.chunks_exact(4).filter(|p| p[..3] == color).count()
}

fn close(a: [u8; 3], b: [u8; 3], tolerance: u8) -> bool {
    a.iter().zip(b).all(|(&a, b)| a.abs_diff(b) <= tolerance)
}

/// A touch drag from `from` to `to` (logical px) that stops before lifting, so nothing flings.
fn drag(map: &Map, from: (f64, f64), to: (f64, f64)) {
    let event = |kind, (x, y): (f64, f64)| {
        map.touch(&TouchEvent::new(kind, level::clock::now_ns(), 0, &[Pointer::new(0, x, y)]));
    };
    event(TouchKind::Down, from);
    for i in 1..=10 {
        let f = f64::from(i) / 10.0;
        event(TouchKind::Move, (from.0 + (to.0 - from.0) * f, from.1 + (to.1 - from.1) * f));
        std::thread::sleep(Duration::from_millis(8));
    }
    // Longer than the velocity tracker's stop gap: the finger rested, so the release has no velocity.
    std::thread::sleep(Duration::from_millis(120));
    event(TouchKind::Up, to);
}

/// The share of pixels where `actual(x, y)` matches `expected(x, y)` within `tolerance`, over the pixels `expected`
/// defines.
fn agreement(actual: &Image, tolerance: u8, expected: impl Fn(u32, u32) -> Option<[u8; 3]>) -> f64 {
    let (mut compared, mut matched) = (0u32, 0u32);
    for y in 0..actual.height {
        for x in 0..actual.width {
            if let Some(want) = expected(x, y) {
                compared += 1;
                matched += u32::from(close(pixel(actual, x, y), want, tolerance));
            }
        }
    }
    assert!(compared > 1000, "too few pixels compared: {compared}");
    f64::from(matched) / f64::from(compared)
}

#[test]
fn draws_the_fixture_tiles() {
    let engine = engine(Arc::new(Fixtures::default()));
    let map = headless_map(&engine, downtown());
    let image = snapshot(&map, "downtown");
    assert_eq!((image.width, image.height), (SIZE, SIZE));

    let total = (SIZE * SIZE) as usize;
    let [water, park, building, background] = [WATER, PARK, BUILDING, BACKGROUND].map(|c| count(&image, c));
    // Old Town: city blocks, a park along the riverside, and the Willamette in the south-east corner.
    assert!(water * 50 > total, "water: {water} of {total} px");
    assert!(park * 10 > total, "park: {park} of {total} px");
    assert!(building * 10 > total, "buildings: {building} of {total} px");
    assert!(background * 10 > total, "streets and open ground: {background} of {total} px");
    // South-east is river, north-west is streets and buildings, never water.
    assert_eq!(pixel(&image, SIZE - 2, SIZE - 2), WATER);
    assert_ne!(pixel(&image, 1, 1), WATER);
    // Nearly every pixel is one of the style's colours; the rest are antialiased edges.
    let pure = water + park + building + background;
    assert!(pure * 100 > total * 90, "only {pure} of {total} px are style colours");

    // Drawing is deterministic: the same view again gives the same pixels.
    assert_eq!(snapshot(&map, "downtown-again").rgba, image.rgba);
}

#[test]
fn touch_drags_move_the_map_with_the_finger() {
    let engine = engine(Arc::new(Fixtures::default()));
    let map = headless_map(&engine, downtown());
    let before = snapshot(&map, "pan-before");

    drag(&map, (80.0, 90.0), (140.0, 130.0));
    let after = snapshot(&map, "pan-after");
    assert_ne!(map.camera().center, downtown().center);

    // Everything moved 60 px right and 40 px down.
    let share = agreement(&after, 2, |x, y| (x >= 60 && y >= 40).then(|| pixel(&before, x - 60, y - 40)));
    assert!(share > 0.99, "only {:.2}% of pixels moved with the finger", share * 100.0);
}

#[test]
fn rotation_and_wheel_zoom_turn_around_their_anchor() {
    let engine = engine(Arc::new(Fixtures::default()));
    let map = headless_map(&engine, downtown());
    let before = snapshot(&map, "turn-before");

    // A quarter turn clockwise around the centre.
    let center = level::DVec2::splat(f64::from(SIZE) / 2.0);
    let rotate = |phase, rotation| {
        let gesture = PlatformGesture::Rotate { phase, location: center, rotation, velocity: 0.0 };
        map.platform_gesture(gesture, level::clock::now_ns());
    };
    rotate(GesturePhase::Began, 0.0);
    rotate(GesturePhase::Changed, FRAC_PI_2);
    rotate(GesturePhase::Ended, FRAC_PI_2);
    let turned = snapshot(&map, "turn-rotated");
    assert!((map.camera().bearing.abs() - 90.0).abs() < 1e-9, "bearing {}", map.camera().bearing);
    // Clockwise on screen: what was at offset (dx, dy) from the centre is now at (-dy, dx).
    let share = agreement(&turned, 3, |x, y| Some(pixel(&before, y, SIZE - 1 - x)));
    assert!(share > 0.97, "only {:.2}% of pixels turned with the fingers", share * 100.0);

    // One wheel level in, at the centre: the centre stays, everything else doubles its distance from it.
    map.scroll_zoom(1.0, center.x, center.y, false);
    let zoomed = snapshot(&map, "turn-zoomed");
    let camera = map.camera();
    assert!((camera.zoom - 15.5).abs() < 1e-9, "zoom {}", camera.zoom);
    assert!((camera.center.lng - downtown().center.lng).abs() < 1e-9);
    assert!((camera.center.lat - downtown().center.lat).abs() < 1e-9);
    let c = f64::from(SIZE) / 2.0;
    let share = agreement(&zoomed, 3, |x, y| {
        // Where this pixel's centre was before, if the 3×3 pixels around it there are all one colour.
        let old = |v: u32| (c + (f64::from(v) + 0.5 - c) / 2.0).floor() as u32;
        let (ox, oy) = (old(x), old(y));
        let want = pixel(&turned, ox, oy);
        let uniform = (ox.saturating_sub(1)..=(ox + 1).min(SIZE - 1))
            .all(|nx| (oy.saturating_sub(1)..=(oy + 1).min(SIZE - 1)).all(|ny| pixel(&turned, nx, ny) == want));
        uniform.then_some(want)
    });
    assert!(share > 0.99, "only {:.2}% of pixels scaled around the cursor", share * 100.0);
}

/// Draws frames (a headless map draws only for snapshots) until `done` or 5 s pass.
fn frames_until(map: &Map, mut done: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !done() && std::time::Instant::now() < deadline {
        map.snapshot(Duration::ZERO).expect("snapshot");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The events of `map` so far.
fn map_events(engine: &Engine, map: &Map) -> Vec<Event> {
    let id = map.id();
    engine
        .poll_events()
        .into_iter()
        .filter(|event| match event {
            Event::CameraChanged { map, .. } => *map == id,
            Event::CameraIdle(map) => *map == id,
            Event::Click(tap) | Event::LongPress(tap) => tap.map == id,
            Event::MarkerClick { map, .. } => *map == id,
            _ => false,
        })
        .collect()
}

fn assert_near(a: DVec2, b: DVec2) {
    assert!(a.distance(b) < 1e-6, "{a} is not {b}");
}

#[test]
fn camera_calls_apply_at_once_and_the_host_hears_of_every_change() {
    let engine = engine(Arc::new(Fixtures::default()));
    let map = headless_map(&engine, downtown());
    snapshot(&map, "camera-start");
    map_events(&engine, &map);

    // A jump shows in the camera and in projections before any frame.
    let there = Camera::new(tile_corner(14, 2610, 5861), 15.0);
    map.jump_to(there);
    assert_eq!(map.camera().center, there.center);
    assert_eq!(map.camera().zoom, 15.0);
    let middle = DVec2::splat(f64::from(SIZE) / 2.0);
    assert_near(map.project(there.center).expect("in view"), middle);
    let ground = map.unproject(middle).expect("not above the horizon");
    assert_near(DVec2::new(ground.lng, ground.lat), DVec2::new(there.center.lng, there.center.lat));
    let bounds = map.visible_bounds();
    assert!(bounds.west < there.center.lng && there.center.lng < bounds.east);

    // An ease starts where the camera is, runs frame by frame, and ends where it was going.
    let options = EaseOptions { duration: Some(Duration::from_millis(250)), ..EaseOptions::default() };
    map.ease_to(downtown(), options);
    assert_eq!(map.camera().center, there.center, "nothing moves before a frame");
    frames_until(&map, || map.camera() == downtown());
    assert_eq!(map.camera(), downtown());
    // One more frame reports the rest.
    map.snapshot(Duration::ZERO).expect("snapshot");

    let events = map_events(&engine, &map);
    let changes: Vec<ChangeReason> = events
        .iter()
        .filter_map(|e| if let Event::CameraChanged { reason, .. } = e { Some(*reason) } else { None })
        .collect();
    assert_eq!(changes.first(), Some(&ChangeReason::Api), "{events:?}");
    assert!(changes.len() > 2, "the ease changed the camera over several frames: {events:?}");
    assert!(changes[1..].iter().all(|r| *r == ChangeReason::Animation), "{events:?}");
    assert_eq!(events.last(), Some(&Event::CameraIdle(map.id())), "{events:?}");
    let idles = events.iter().filter(|e| matches!(e, Event::CameraIdle(_))).count();
    assert_eq!(idles, 2, "once after the jump, once after the ease: {events:?}");

    // Fitting points puts them inside the view, clear of the padding.
    let (a, b) = (tile_corner(14, 2609, 5860), tile_corner(14, 2611, 5862));
    let padding = EdgeInsets { top: 20.0, left: 10.0, bottom: 60.0, right: 30.0 };
    assert!(map.fit_points(&[a, b], padding, Transition::Jump));
    for point in [a, b] {
        let p = map.project(point).expect("in view");
        assert!(p.x >= 10.0 - 1e-6 && p.x <= f64::from(SIZE) - 30.0 + 1e-6, "{p}");
        assert!(p.y >= 20.0 - 1e-6 && p.y <= f64::from(SIZE) - 60.0 + 1e-6, "{p}");
    }
}

#[test]
fn a_tap_is_a_click_where_it_was() {
    let engine = engine(Arc::new(Fixtures::default()));
    let map = headless_map(&engine, downtown());
    snapshot(&map, "tap-start");
    map_events(&engine, &map);

    let at = DVec2::new(64.0, 192.0);
    let touch = |kind| map.touch(&TouchEvent::new(kind, level::clock::now_ns(), 0, &[Pointer::new(0, at.x, at.y)]));
    touch(TouchKind::Down);
    std::thread::sleep(Duration::from_millis(40));
    touch(TouchKind::Up);
    // A second tap could follow for 300 ms: the click comes after.
    std::thread::sleep(Duration::from_millis(350));
    let mut events = Vec::new();
    frames_until(&map, || {
        events.extend(map_events(&engine, &map));
        !events.is_empty()
    });
    // The style has no interactive layers: no features.
    let expected = MapTap { map: map.id(), position: at, coordinate: map.unproject(at), features: Vec::new() };
    assert_eq!(events, [Event::Click(expected)]);
    assert_eq!(map.camera(), downtown(), "a single tap doesn't move the map");
}

/// A pixel of `image` whose 5 × 5 neighbourhood is all `color`: well inside what's drawn in it.
fn inside(image: &Image, color: [u8; 3]) -> DVec2 {
    (2..image.height - 2)
        .flat_map(|y| (2..image.width - 2).map(move |x| (x, y)))
        .find(|&(x, y)| (0..5).all(|dy| (0..5).all(|dx| pixel(image, x + dx - 2, y + dy - 2) == color)))
        .map(|(x, y)| DVec2::new(f64::from(x) + 0.5, f64::from(y) + 0.5))
        .unwrap_or_else(|| panic!("nothing drawn in {color:?}"))
}

#[test]
fn queries_find_what_the_map_draws_where_it_draws_it() {
    let engine = engine(Arc::new(Fixtures::default()));
    let map = headless_map(&engine, downtown());
    let image = snapshot(&map, "query");
    for (color, layer) in [(WATER, "water"), (PARK, "park"), (BUILDING, "building")] {
        let at = inside(&image, color);
        let found = map.query_rendered_features(QueryRegion::point(at), None);
        let top = found.first().unwrap_or_else(|| panic!("{layer}: nothing at {at}"));
        assert_eq!(top.layer, layer, "the topmost feature at {at} is what's drawn there: {found:?}");
        assert_eq!((top.source.as_str(), top.source_layer.as_deref()), ("fixtures", Some(layer)));
        assert_eq!(top.geometry, GeometryType::Polygon);
        assert!(top.id.is_some(), "fixture features have ids");
        // Only the layers asked about.
        let only = map.query_rendered_features(QueryRegion::point(at), Some(&["nothing", layer]));
        assert!(only.iter().all(|f| f.layer == layer) && !only.is_empty(), "{only:?}");
    }
    // Where only the background is drawn, nothing is found.
    let blank = inside(&image, BACKGROUND);
    assert_eq!(map.query_rendered_features(QueryRegion::point(blank), None), []);
    // A box over the whole view finds features of every layer, each once per layer.
    let all = QueryRegion::Box { min: DVec2::ZERO, max: DVec2::splat(f64::from(SIZE)) };
    let found = map.query_rendered_features(all, None);
    for layer in ["water", "park", "building"] {
        assert!(found.iter().any(|f| f.layer == layer), "no {layer} in view: {found:?}");
    }
    let mut ids: Vec<(String, String)> =
        found.iter().filter_map(|f| Some((f.layer.clone(), f.id.as_ref()?.to_string()))).collect();
    let count = ids.len();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), count, "a feature once per layer, though tiles overlap at their edges");
    // Topmost layer first.
    let order: Vec<&str> = found.iter().map(|f| f.layer.as_str()).collect();
    let mut sorted = order.clone();
    sorted.sort_by_key(|layer| std::cmp::Reverse(["water", "park", "building"].iter().position(|l| l == layer)));
    assert_eq!(order, sorted);
}

#[test]
fn clicks_carry_the_features_of_interactive_layers() {
    let engine = engine(Arc::new(Fixtures::default()));
    let map = headless_map(&engine, downtown());
    let image = snapshot(&map, "click-features");
    let (building, park) = (inside(&image, BUILDING), inside(&image, PARK));
    // Buildings are interactive; the rest of the style is as before.
    let interactive = MapStyle::from_jsonc(
        r##"{
          "version": 1,
          "sources": { "fixtures": { "type": "vector", "tiles": ["fixture://{z}/{x}/{y}"], "minzoom": 10, "maxzoom": 14 } },
          "layers": [
            { "id": "background", "type": "background", "color": "#ffffff" },
            { "id": "water", "type": "fill", "source": "fixtures", "source_layer": "water", "color": "#0000ff" },
            { "id": "park", "type": "fill", "source": "fixtures", "source_layer": "park", "color": "#00ff00" },
            { "id": "building", "type": "fill", "source": "fixtures", "source_layer": "building", "color": "#ff0000",
              "interactive": true }
          ]
        }"##,
    )
    .expect("valid style");
    map.set_style(interactive);
    snapshot(&map, "click-features-interactive");
    map_events(&engine, &map);
    let [Event::Click(click)] = &tap(&engine, &map, building)[..] else { panic!("one click") };
    let layers: Vec<&str> = click.features.iter().map(|f| f.layer.as_str()).collect();
    assert_eq!(layers.first(), Some(&"building"), "{:?}", click.features);
    assert!(layers.iter().all(|&l| l == "building"), "only interactive layers: {layers:?}");
    let [Event::Click(click)] = &tap(&engine, &map, park)[..] else { panic!("one click") };
    assert!(click.features.iter().all(|f| f.layer == "building"), "parks aren't interactive: {:?}", click.features);
}

#[test]
fn queries_find_icons_where_theyre_placed_with_their_geojson_ids() {
    let engine = engine(Arc::new(Fixtures::default()));
    // A 16 × 16 magenta square.
    let pixels: Vec<u8> = [255, 0, 255, 255].repeat(16 * 16);
    let square = IconImage { width: 16, height: 16, pixels: &pixels, premultiplied: false, pixel_ratio: 1.0 };
    engine.add_icon("square", &square, false).expect("icon");
    let feature = serde_json::json!({ "type": "Feature", "id": "cafe-1", "properties": { "name": "Café", "seats": 12 },
        "geometry": { "type": "Point", "coordinates": [0.0, 0.0] } });
    let style = format!(
        r##"{{
          "version": 1,
          "sources": {{ "places": {{ "type": "geojson", "data": {{ "type": "FeatureCollection", "features": [{feature}] }} }} }},
          "layers": [
            {{ "id": "background", "type": "background", "color": "#ffffff" }},
            {{ "id": "dots", "type": "circle", "source": "places", "radius": 3, "color": "#0000ff" }},
            {{ "id": "icons", "type": "symbol", "source": "places", "icon": "'square'", "padding": 0 }}
          ]
        }}"##
    );
    let map = engine.create_map(Camera::new(LngLat::new(0.0, 0.0), 10.0));
    map.resize(SIZE, SIZE, 1.0);
    map.set_style(MapStyle::from_jsonc(&style).expect("valid style"));
    let image = snapshot(&map, "query-icons");
    let center = DVec2::splat(f64::from(SIZE) / 2.0);
    assert_eq!(pixel(&image, SIZE / 2 + 6, SIZE / 2 + 6), MAGENTA, "the icon is drawn over the dot");

    // The icon's corner: the icon and nothing else (the dot is 3 px).
    let found = map.query_rendered_features(QueryRegion::point(center + DVec2::splat(6.0)), None);
    let [icon] = &found[..] else { panic!("the icon alone: {found:?}") };
    assert_eq!((icon.layer.as_str(), icon.source.as_str(), icon.source_layer.as_deref()), ("icons", "places", None));
    assert_eq!(icon.id, Some(serde_json::json!("cafe-1")), "the data's id, not the tile's key for it");
    assert_eq!(icon.geometry, GeometryType::Point);
    assert_eq!(serde_json::Value::Object(icon.properties.clone()), serde_json::json!({ "name": "Café", "seats": 12 }));
    // The point: the icon on top, then the dot under it.
    let found = map.query_rendered_features(QueryRegion::point(center), None);
    let layers: Vec<&str> = found.iter().map(|f| f.layer.as_str()).collect();
    assert_eq!(layers, ["icons", "dots"]);
    assert!(found.iter().all(|f| f.id == Some(serde_json::json!("cafe-1"))));
    // Beside the icon, nothing; with a finger's slop, the icon.
    let beside = center + DVec2::new(12.0, 0.0);
    assert_eq!(map.query_rendered_features(QueryRegion::point(beside), None), []);
    let near = map.query_rendered_features(QueryRegion::Point { position: beside, radius: 5.0 }, None);
    assert_eq!(near.iter().map(|f| f.layer.as_str()).collect::<Vec<_>>(), ["icons"]);

    // A layer added at runtime moves the icons up a place, but not their key: hits still name their layers.
    let halo = r##"{ "id": "halo", "type": "circle", "source": "places", "radius": 5, "color": "#00ff00" }"##;
    map.add_layer_json(halo, Some("dots")).expect("layer added");
    snapshot(&map, "query-icons-edited");
    let found = map.query_rendered_features(QueryRegion::point(center), None);
    let layers: Vec<&str> = found.iter().map(|f| f.layer.as_str()).collect();
    assert_eq!(layers, ["icons", "dots", "halo"]);
}

const MAGENTA: [u8; 3] = [255, 0, 255];

/// Taps at `at` and waits out the double-tap timeout, drawing frames: the map's events meanwhile.
fn tap(engine: &Engine, map: &Map, at: DVec2) -> Vec<Event> {
    let touch = |kind| map.touch(&TouchEvent::new(kind, level::clock::now_ns(), 0, &[Pointer::new(0, at.x, at.y)]));
    touch(TouchKind::Down);
    std::thread::sleep(Duration::from_millis(40));
    touch(TouchKind::Up);
    let mut events = Vec::new();
    let until = std::time::Instant::now() + Duration::from_millis(500);
    frames_until(map, || {
        events.extend(map_events(engine, map));
        std::time::Instant::now() >= until
    });
    events
}

#[test]
fn icon_markers_draw_above_the_map_and_take_taps() {
    let engine = engine(Arc::new(Fixtures::default()));
    // A 16 × 16 magenta square.
    let pixels: Vec<u8> = [255, 0, 255, 255].repeat(16 * 16);
    let square = IconImage { width: 16, height: 16, pixels: &pixels, premultiplied: false, pixel_ratio: 1.0 };
    engine.add_icon("square", &square, false).expect("icon");
    let map = headless_map(&engine, downtown());
    let center = DVec2::new(64.0, 64.0);
    let at = map.unproject(center).expect("on the map");
    let id = map.add_marker(Marker::new(at, MarkerContent::icon("square")));
    let image = snapshot(&map, "marker");
    // Centred on its point, 16 px: [56, 72) both ways, whatever the map draws there.
    for (x, y) in [(56, 56), (71, 56), (56, 71), (71, 71), (64, 64)] {
        assert_eq!(pixel(&image, x, y), MAGENTA, "({x}, {y})");
    }
    for (x, y) in [(54, 64), (74, 64), (64, 54), (64, 74)] {
        assert_ne!(pixel(&image, x, y), MAGENTA, "({x}, {y})");
    }
    map_events(&engine, &map);

    // A tap on it is a marker click, not a map click; one beside it is a map click.
    assert_eq!(tap(&engine, &map, DVec2::new(60.0, 68.0)), [Event::MarkerClick { map: map.id(), marker: id }]);
    let beside = DVec2::new(100.0, 64.0);
    let expected = MapTap { map: map.id(), position: beside, coordinate: map.unproject(beside), features: Vec::new() };
    assert_eq!(tap(&engine, &map, beside), [Event::Click(expected)]);
    // Not clickable: taps go to the map.
    let unclickable = Marker { clickable: false, ..map.marker(id).expect("marker") };
    assert!(map.update_marker(id, unclickable));
    assert!(matches!(tap(&engine, &map, center)[..], [Event::Click(_)]));

    // A view marker isn't drawn; the host places its view where the layout says: tip on the point, 4 px up.
    let view = Marker { anchor: [0.5, 1.0], offset: [0.0, -4.0], ..Marker::new(at, MarkerContent::view(40.0, 60.0)) };
    let view = map.add_marker(view);
    let mut layout = Vec::new();
    map.marker_layout(level::clock::now_ns(), &mut layout);
    assert_eq!(layout.len(), 1);
    let place = layout[0];
    assert_eq!(place.id, view);
    assert!((place.x - 44.0).abs() < 1e-3 && (place.y - 0.0).abs() < 1e-3, "{place:?}");
    assert_eq!((place.rotation, place.opacity), (0.0, 1.0));

    // Removed: gone from the picture.
    assert!(map.remove_marker(id));
    assert!(!map.remove_marker(id));
    let image = snapshot(&map, "marker-removed");
    assert_ne!(pixel(&image, 64, 64), MAGENTA);
}

#[test]
fn prefetched_parents_make_zooming_out_instant() {
    let engine = engine(Arc::new(Fixtures::default()));
    let map = headless_map(&engine, downtown());
    snapshot(&map, "prefetch-before");
    // The parents of the view's centre load after it, below every visible tile (local files: well within a second).
    std::thread::sleep(Duration::from_secs(1));

    map.scroll_zoom(-1.0, f64::from(SIZE) / 2.0, f64::from(SIZE) / 2.0, false);
    let zoomed_out = map.snapshot(Duration::ZERO).expect("snapshot");
    save("prefetch-zoomed-out", &zoomed_out.image);
    assert!(zoomed_out.complete, "the z13 tile was prefetched, so the first frame after zooming out is complete");
    // And it's the same picture as a map that loaded that view from scratch.
    let camera = map.camera();
    assert!((camera.zoom - 13.5).abs() < 1e-9);
    let fresh = engine.create_map(camera);
    fresh.resize(SIZE, SIZE, 1.0);
    fresh.set_style(style());
    assert_eq!(snapshot(&fresh, "prefetch-fresh").rgba, zoomed_out.image.rgba);
}

#[test]
fn offline_the_engine_rests_and_back_online_it_loads_at_once() {
    let outage = Arc::new(Outage { down: AtomicBool::new(true), ..Outage::default() });
    let engine = engine(outage.clone());
    engine.set_online(false);
    let map = headless_map(&engine, downtown());
    assert!(!map.snapshot(Duration::from_millis(200)).expect("snapshot").complete, "nothing loads offline");
    let failed = outage.fetches.lock().len();
    assert!(failed > 0);

    // A snapshot waits past the failed tiles' first retry (a second after they failed), with the map taking frames
    // for it. Offline, no timer wakes the engine then: the tiles are tried again only at the snapshot's own deadline.
    let wait = Duration::from_millis(1500);
    let deadline = Instant::now() + wait;
    assert!(!map.snapshot(wait).expect("snapshot").complete);
    let retries = outage.fetches_after(failed);
    assert!(retries.iter().all(|&at| at + Duration::from_millis(100) >= deadline), "retried before the deadline");

    // Back online, and the engine told: what failed is tried at once, not after its backoff (two seconds by now).
    outage.down.store(false, Ordering::Relaxed);
    let tried = outage.fetches.lock().len();
    let online = Instant::now();
    engine.set_online(true);
    snapshot(&map, "back-online");
    let first = outage.fetches_after(tried).first().copied().expect("tiles fetched again");
    assert!(first - online < Duration::from_millis(1000), "retried {:?} after coming online", first - online);
}

/// What `engine` holds once its frames so far are over (snapshots are served mid-frame; a new one waits for a frame
/// that starts after them).
fn memory_after_frame(engine: &Engine, map: &Map) -> level::MemoryUse {
    map.snapshot(Duration::ZERO).expect("snapshot");
    engine.memory()
}

#[test]
fn memory_pressure_frees_what_no_view_needs_and_keeps_the_picture() {
    let engine = engine(Arc::new(Fixtures::default()));
    let map = headless_map(&engine, downtown());
    let downtown_before = snapshot(&map, "trim-downtown");
    // Over to the fixtures' north-west corner: mostly other tiles, so downtown's are spare now.
    map.jump_to(Camera::new(tile_corner(14, 2608, 5859), 14.5));
    let north_west = snapshot(&map, "trim-north-west");
    let held = memory_after_frame(&engine, &map);
    assert!(held.tiles > 0 && held.geometry_buffers >= held.tiles / 4, "{held:?}");
    assert!(held.geometry > 0 && held.geometry <= held.tiles && held.geometry <= held.geometry_buffers, "{held:?}");

    // A smaller budget frees spare tiles at the next frame; trimming frees every one, and empty geometry buffers.
    engine.set_tile_cache_bytes(0);
    let after_budget = map.snapshot(Duration::ZERO).expect("snapshot");
    let budgeted = memory_after_frame(&engine, &map);
    assert!(budgeted.tiles < held.tiles, "{budgeted:?} after {held:?}");
    engine.trim();
    let after_trim = map.snapshot(Duration::ZERO).expect("snapshot");
    let trimmed = memory_after_frame(&engine, &map);
    assert!(trimmed.tiles <= budgeted.tiles && trimmed.geometry_buffers <= budgeted.geometry_buffers);
    // The view's tiles stayed: the same picture at once, nothing missing.
    for after in [&after_budget, &after_trim] {
        assert!(after.complete);
        assert_eq!(after.image.rgba, north_west.rgba);
    }

    // Downtown's tiles load again on the way back.
    engine.set_tile_cache_bytes(level::DEFAULT_TILE_CACHE_BYTES);
    map.jump_to(downtown());
    assert_eq!(snapshot(&map, "trim-downtown-again").rgba, downtown_before.rgba);
}

/// The fixture style in palette tokens, with a `dark` theme and a slow transition. Residential landuse computes its
/// colour with tokens, so the source's tiles bake the palette in and get rebuilt on theme switches.
fn themed_style() -> MapStyle {
    MapStyle::from_jsonc(
        r##"{
          "version": 1,
          "transition": 3000,
          "sources": { "fixtures": { "type": "vector", "tiles": ["fixture://{z}/{x}/{y}"], "minzoom": 10, "maxzoom": 14 } },
          "colors": { "land": "#ffffff", "water": "#0000ff", "park": "#00ff00", "building": "#ff0000" },
          "themes": { "dark": { "land": "#000000", "water": "#000080", "park": "#008000", "building": "#800000" } },
          "layers": [
            { "id": "background", "type": "background", "color": "@land" },
            { "id": "residential", "type": "fill", "source": "fixtures", "source_layer": "landuse",
              "filter": "class == 'residential'", "color": "class == 'residential' ? mix(@land, @water, 0.5) : @park" },
            { "id": "water", "type": "fill", "source": "fixtures", "source_layer": "water", "color": "@water" },
            { "id": "park", "type": "fill", "source": "fixtures", "source_layer": "park", "color": "@park" },
            { "id": "building", "type": "fill", "source": "fixtures", "source_layer": "building", "color": "@building" }
          ]
        }"##,
    )
    .expect("valid style")
}

#[test]
fn themes_cross_fade_every_colour() {
    let engine = engine(Arc::new(Fixtures::default()));
    let map = engine.create_map(downtown());
    map.resize(SIZE, SIZE, 1.0);
    map.set_style(themed_style());
    let light = snapshot(&map, "theme-light");
    // Same pictures as the plain style: the base palette has its colours.
    assert_eq!(light.rgba, snapshot_of(&engine, style(), "theme-plain").rgba);

    // Mid-switch, every colour is on its way from the light palette to the dark one.
    map.set_theme(Some("dark"), true);
    let mid = map.snapshot(Duration::from_millis(600)).expect("snapshot");
    save("theme-mid", &mid.image);
    assert!(!mid.complete, "a 3 s cross-fade is still running");
    let [_, _, blue] = pixel(&mid.image, SIZE - 2, SIZE - 2);
    assert!(blue > 128 && blue < 255, "the river is between light and dark: {blue}");
    let land = pixel(&mid.image, 1, 1);
    assert!(light.rgba[..3] != land[..] && land != [0, 0, 0], "the land is fading: {land:?}");

    // The fade ends on exactly the dark palette.
    let dark = snapshot(&map, "theme-dark");
    let dark_colors = [[0, 0, 0], [0, 0, 128], [0, 128, 0], [128, 0, 0]];
    assert_eq!(pixel(&dark, SIZE - 2, SIZE - 2), [0, 0, 128]);
    let pure: usize = dark_colors.iter().map(|&c| count(&dark, c)).sum();
    assert!(pure * 100 > (SIZE * SIZE) as usize * 90, "only {pure} px are dark style colours");
    // Everything that was light water is dark water now, and so on for each colour.
    let share = agreement(&dark, 0, |x, y| {
        let before = pixel(&light, x, y);
        [BACKGROUND, WATER, PARK, BUILDING].iter().position(|&c| c == before).map(|i| dark_colors[i])
    });
    assert!(share > 0.999, "only {:.2}% of pixels took their dark colour", share * 100.0);

    // Back to the base palette at once: the very same pixels as before, in the first frame (the rebuilt tiles keep
    // drawing until theirs arrive, and draw the same). Asking for the current theme changes nothing.
    map.set_theme(None, false);
    map.set_theme(None, true);
    let now = map.snapshot(Duration::ZERO).expect("snapshot");
    save("theme-light-at-once", &now.image);
    assert_eq!(now.image.rgba, light.rgba);
    assert_eq!(snapshot(&map, "theme-light-again").rgba, light.rgba);
    // An unknown theme shows the base palette.
    map.set_theme(Some("sepia"), true);
    assert_eq!(snapshot(&map, "theme-unknown").rgba, light.rgba);
}

/// A fresh headless map of `style` at the default camera, pictured.
fn snapshot_of(engine: &Engine, style: MapStyle, name: &str) -> Image {
    let map = engine.create_map(downtown());
    map.resize(SIZE, SIZE, 1.0);
    map.set_style(style);
    snapshot(&map, name)
}

/// `layers` over the fixture source, above a background of `@land`. Colours are palette tokens with a `dark` theme.
fn fixture_style(layers: &str) -> MapStyle {
    let head = r##"{
      "version": 1,
      "sources": { "fixtures": { "type": "vector", "tiles": ["fixture://{z}/{x}/{y}"], "minzoom": 10, "maxzoom": 14 } },
      "colors": { "land": "#ffffff", "road": "#000000", "water": "#0000ff", "building": "#ff0000", "edge": "#00ff00" },
      "themes": {
        "dark": { "land": "#000000", "road": "#ffffff", "water": "#000080", "building": "#800000", "edge": "#008000" }
      },
      "layers": [
        { "id": "land", "type": "background", "color": "@land" },
    "##;
    MapStyle::from_jsonc(&[head, layers, "]}"].concat()).expect("valid style")
}

/// A fresh headless map of `style` at `camera`, pictured.
fn snapshot_at(engine: &Engine, style: MapStyle, camera: Camera, name: &str) -> Image {
    let map = engine.create_map(camera);
    map.resize(SIZE, SIZE, 1.0);
    map.set_style(style);
    snapshot(&map, name)
}

/// The most common value of the red channel among pixels that aren't white.
fn common_red(image: &Image) -> u8 {
    let mut histogram = [0u32; 256];
    for p in image.rgba.chunks_exact(4).filter(|p| p[..3] != [255, 255, 255]) {
        histogram[usize::from(p[0])] += 1;
    }
    (0..=255u8).max_by_key(|&v| histogram[usize::from(v)]).expect("256 values")
}

#[test]
fn restyling_a_map_shows_the_new_style() {
    let engine = engine(Arc::new(Fixtures::default()));
    let map = headless_map(&engine, downtown());
    let before = snapshot(&map, "restyle-before");
    // What the viewer does when a style file is saved: another style on the same map, with other sources and layers.
    let other = fixture_style(
        r#"{ "id": "streets", "type": "line", "source": "fixtures", "source_layer": "transportation",
             "color": "@road", "width": 3 }"#,
    );
    map.set_style(other.clone());
    let after = snapshot(&map, "restyle-after");
    assert_ne!(after.rgba, before.rgba);
    // Nothing of the old style is left: the same picture as a fresh map of the new style.
    assert_eq!(after.rgba, snapshot_of(&engine, other, "restyle-fresh").rgba);
    map.set_style(style());
    assert_eq!(snapshot(&map, "restyle-back").rgba, before.rgba);
}

#[test]
fn translucent_lines_blend_once_per_pixel() {
    let engine = engine(Arc::new(Fixtures::default()));
    // Every street at half opacity. Streets cross and turn, and line geometry overlaps itself inside turns: blended
    // twice, those pixels would be darker than the rest of the street.
    let line = r#"{ "id": "streets", "type": "line", "source": "fixtures", "source_layer": "transportation",
                    "color": "@road", "opacity": OPACITY, "width": 8, "join": "JOIN", "cap": "round" }"#;
    for (name, opacity, join) in [
        ("lines-translucent", "0.5", "round"),
        ("lines-translucent-miter", "0.5", "miter"),
        // Opacity built per feature: the renderer can't tell it's translucent, so it always blends once.
        ("lines-translucent-per-feature", r#""class == 'no such class' ? 1 : 0.5""#, "round"),
    ] {
        let image = snapshot_of(&engine, fixture_style(&line.replace("OPACITY", opacity).replace("JOIN", join)), name);
        let street = common_red(&image);
        assert!((100..=200).contains(&street), "{name}: half-black streets over white: {street}");
        let streets = image.rgba.chunks_exact(4).filter(|p| p[0] == street).count();
        assert!(streets * 20 > (SIZE * SIZE) as usize, "{name}: only {streets} px of street");
        let darkest = image.rgba.chunks_exact(4).map(|p| p[0]).min().expect("pixels");
        assert!(darkest + 1 >= street, "{name}: {darkest} is darker than a street ({street}): blended twice");
        assert!(image.rgba.chunks_exact(4).all(|p| p[0] == p[1] && p[1] == p[2]), "{name}: greys only");
    }
}

#[test]
fn per_feature_paint_draws_like_per_frame_paint() {
    let engine = engine(Arc::new(Fixtures::default()));
    // The same paint as per-frame values, and built into the vertices (reading `class` makes it per feature): palette
    // colours, zoom-dependent widths (sampled at the tile's zoom and the next, blended per frame) and opacity.
    let per_frame = r#"
        { "id": "water", "type": "fill", "source": "fixtures", "source_layer": "water", "color": "@water" },
        { "id": "buildings", "type": "fill", "source": "fixtures", "source_layer": "building", "color": "@building",
          "opacity": 0.8, "outline_color": "@edge", "outline_width": "interpolate(linear, zoom, 14 => 1, 16 => 3)" },
        { "id": "streets", "type": "line", "source": "fixtures", "source_layer": "transportation", "color": "@road",
          "width": "interpolate(linear, zoom, 14 => 2, 16 => 12)", "opacity": 0.9, "join": "round", "cap": "round" }"#;
    let per_feature = r#"
        { "id": "water", "type": "fill", "source": "fixtures", "source_layer": "water",
          "color": "class == 'no such class' ? @road : @water" },
        { "id": "buildings", "type": "fill", "source": "fixtures", "source_layer": "building",
          "color": "class == 'no such class' ? @road : @building", "opacity": "class == 'no such class' ? 1 : 0.8",
          "outline_color": "class == 'no such class' ? @road : @edge",
          "outline_width": "class == 'no such class' ? 9 : interpolate(linear, zoom, 14 => 1, 16 => 3)" },
        { "id": "streets", "type": "line", "source": "fixtures", "source_layer": "transportation",
          "color": "class == 'no such class' ? @water : @road",
          "width": "class == 'no such class' ? 20 : interpolate(linear, zoom, 14 => 2, 16 => 12)",
          "opacity": "class == 'no such class' ? 1 : 0.9", "join": "round", "cap": "round" }"#;
    // At z14.5 the z14 tiles blend their samples halfway; at z15.5 they're over-zoomed and rebuilt for z15.
    for (zoom, name) in [(14.5, "z14.5"), (15.5, "z15.5")] {
        let camera = Camera::new(downtown().center, zoom);
        let expected = snapshot_at(&engine, fixture_style(per_frame), camera, &format!("paint-per-frame-{name}"));
        let actual = snapshot_at(&engine, fixture_style(per_feature), camera, &format!("paint-per-feature-{name}"));
        let share = agreement(&actual, 2, |x, y| Some(pixel(&expected, x, y)));
        assert!(share > 0.998, "{name}: only {:.3}% of pixels agree", share * 100.0);
        // Water, streets (0.9 black over whatever is below) and building outlines all show.
        // (The river is out of view at z15.5.)
        assert!(zoom > 15.0 || count(&actual, WATER) * 50 > (SIZE * SIZE) as usize, "{name}: water");
        let streets = actual.rgba.chunks_exact(4).filter(|p| p[0] < 40 && p[1] < 40 && p[2] < 40).count();
        assert!(streets * 50 > (SIZE * SIZE) as usize, "{name}: only {streets} px of street");
        // Outlines are 1.25–2.75 px wide, antialiased over the buildings' pink: count mostly green pixels.
        let outlines = actual.rgba.chunks_exact(4).filter(|p| p[1] > 180 && p[0] < 128).count();
        assert!(outlines * 200 > (SIZE * SIZE) as usize, "{name}: only {outlines} px of building outline");
    }

    // Tokens chosen per feature keep following the palette: in the dark theme, both draw the dark colours.
    let map = |style, name: &str| {
        let map = engine.create_map(downtown());
        map.resize(SIZE, SIZE, 1.0);
        map.set_style(style);
        map.set_theme(Some("dark"), false);
        snapshot(&map, name)
    };
    let expected = map(fixture_style(per_frame), "paint-per-frame-dark");
    let actual = map(fixture_style(per_feature), "paint-per-feature-dark");
    let share = agreement(&actual, 2, |x, y| Some(pixel(&expected, x, y)));
    assert!(share > 0.998, "dark: only {:.3}% of pixels agree", share * 100.0);
    assert_eq!(pixel(&actual, SIZE - 2, SIZE - 2), [0, 0, 128], "dark water");

    // And features do get their own paint: minor streets in one colour, the others in another.
    let split = fixture_style(
        r#"{ "id": "streets", "type": "line", "source": "fixtures", "source_layer": "transportation",
             "color": "class == 'minor' ? @water : @building", "width": 4 }"#,
    );
    let image = snapshot_of(&engine, split, "paint-by-class");
    for (color, what) in [(WATER, "minor streets"), (BUILDING, "other streets")] {
        let n = count(&image, color);
        assert!(n * 100 > (SIZE * SIZE) as usize, "{what}: only {n} px");
    }
}

#[test]
fn dashes_draw_part_of_each_line() {
    let engine = engine(Arc::new(Fixtures::default()));
    let streets = |dash: &str| {
        fixture_style(&format!(
            r#"{{ "id": "streets", "type": "line", "source": "fixtures", "source_layer": "transportation",
                  "color": "@road", "width": 4 {dash} }}"#
        ))
    };
    let solid = snapshot_of(&engine, streets(""), "dash-solid");
    let dashed = snapshot_of(&engine, streets(r#", "dasharray": [2, 2]"#), "dash-2-2");
    let sparse = snapshot_of(&engine, streets(r#", "dasharray": [1, 5]"#), "dash-1-5");
    let ink = |image: &Image| image.rgba.chunks_exact(4).filter(|p| p[0] < 128).count() as f64;
    let (solid_ink, dashed_ink, sparse_ink) = (ink(&solid), ink(&dashed), ink(&sparse));
    assert!(solid_ink > f64::from(SIZE * SIZE) / 50.0, "streets: {solid_ink} px");
    // Half of each street is dash, and a sixth with [1, 5]. More in practice: every line starts with a dash, and many
    // street segments at this zoom are only a few dashes long; crossings add other streets' dashes to gaps.
    let (half, sixth) = (dashed_ink / solid_ink, sparse_ink / solid_ink);
    let report = format!("[2, 2] inks {:.1}%, [1, 5] {:.1}% of the solid streets", half * 100.0, sixth * 100.0);
    assert!((0.45..0.75).contains(&half) && (0.15..0.45).contains(&sixth), "{report}");
    assert!(sixth < half * 0.7, "{report}");
    // Dashes lie on the streets.
    let on_streets = (0..SIZE)
        .flat_map(|y| (0..SIZE).map(move |x| (x, y)))
        .filter(|&(x, y)| pixel(&dashed, x, y)[0] < 128)
        .filter(|&(x, y)| pixel(&solid, x, y)[0] < 200)
        .count() as f64;
    assert!(
        on_streets / dashed_ink > 0.999,
        "{:.2}% of dash pixels are off the streets",
        100.0 - 100.0 * on_streets / dashed_ink
    );
}

#[test]
fn backgrounds_above_the_bottom_cover_the_layers_below() {
    let engine = engine(Arc::new(Fixtures::default()));
    let style = fixture_style(
        r#"{ "id": "water", "type": "fill", "source": "fixtures", "source_layer": "water", "color": "@water" },
           { "id": "veil", "type": "background", "color": "@road", "opacity": 0.5 }"#,
    );
    let image = snapshot_of(&engine, style, "background-veil");
    // Half black over the white land and over the blue river, everywhere.
    let [r, g, b] = pixel(&image, SIZE - 2, SIZE - 2);
    assert!(r == 0 && g == 0 && (100..=200).contains(&b), "veiled water: {:?}", [r, g, b]);
    let land = pixel(&image, 1, 1);
    assert!(land[0] == land[1] && land[1] == land[2] && (100..=200).contains(&land[0]), "veiled land: {land:?}");
    assert!(image.rgba.chunks_exact(4).all(|p| p[0] <= 200 && p[2] <= 200), "nothing escapes the veil");
}

/// Level Light over the fixtures, as a phone draws it: 2 physical px per dp.
fn level_light_map(engine: &Engine, zoom: f64) -> Map {
    let map = engine.create_map(Camera::new(downtown().center, zoom));
    map.resize(2 * SIZE, 2 * SIZE, 2.0);
    map.set_style(builtin_style("level-light"));
    map
}

fn rgb(hex: u32) -> [u8; 3] {
    [(hex >> 16) as u8, (hex >> 8) as u8, hex as u8]
}

#[test]
fn level_light_and_dark_draw_downtown() {
    let engine = engine(Arc::new(Fixtures::default()));
    let map = level_light_map(&engine, 14.5);
    let light = snapshot(&map, "level-light-z14.5");
    let total = light.rgba.len() / 4;
    let share = |image: &Image, hex: u32| count(image, rgb(hex)) as f64 / total as f64;
    // Old Town: the river, city blocks of buildings, white streets with grey casings.
    assert_eq!(pixel(&light, 2 * SIZE - 2, 2 * SIZE - 2), rgb(0xcdd1d6), "the Willamette");
    assert!(share(&light, 0xcdd1d6) > 0.02, "water");
    assert!(share(&light, 0xe3e3e3) > 0.05, "buildings");
    assert!(share(&light, 0xffffff) > 0.03, "streets");
    assert!(share(&light, 0xdadada) + share(&light, 0xcbcbcb) > 0.005, "casings");
    assert_eq!(snapshot(&map, "level-light-z14.5-again").rgba, light.rgba, "deterministic");

    // Level Dark: each light colour becomes its dark counterpart. Only inside areas of one colour: an antialiased edge
    // can blend to a token's colour in one theme and not in the other.
    map.set_theme(Some("dark"), false);
    let dark = snapshot(&map, "level-dark-z14.5");
    assert_eq!(pixel(&dark, 2 * SIZE - 2, 2 * SIZE - 2), rgb(0x22272d), "the dark Willamette");
    let pairs = [
        (0xf3f3f3, 0x121314), // land
        (0xcdd1d6, 0x22272d), // water
        (0xe3e3e3, 0x1f2022), // building
        (0xdadada, 0x1a1b1d), // casing
    ];
    let expected_dark = |x: u32, y: u32| {
        let before = pixel(&light, x, y);
        let (xs, ys) =
            (x.saturating_sub(1)..=(x + 1).min(light.width - 1), y.saturating_sub(1)..=(y + 1).min(light.height - 1));
        let uniform = ys.into_iter().all(|ny| xs.clone().all(|nx| pixel(&light, nx, ny) == before));
        let pair = pairs.iter().find(|&&(l, _)| rgb(l) == before);
        pair.filter(|_| uniform).map(|&(_, d)| rgb(d))
    };
    let matched = agreement(&dark, 1, expected_dark);
    if matched <= 0.99 {
        // The most common misses: light colour, expected dark colour, actual dark colour.
        type Miss = ([u8; 3], [u8; 3], [u8; 3]);
        let mut misses: HashMap<Miss, u32> = HashMap::new();
        for y in 0..dark.height {
            for x in 0..dark.width {
                let actual = pixel(&dark, x, y);
                if let Some(want) = expected_dark(x, y).filter(|&want| !close(actual, want, 1)) {
                    *misses.entry((pixel(&light, x, y), want, actual)).or_default() += 1;
                }
            }
        }
        let mut misses: Vec<_> = misses.into_iter().collect();
        misses.sort_by_key(|&(_, n)| std::cmp::Reverse(n));
        panic!("only {:.2}% took their dark colour; misses: {:?}", matched * 100.0, &misses[..misses.len().min(8)]);
    }
    map.set_theme(None, false);
    assert_eq!(snapshot(&map, "level-light-z14.5-back").rgba, light.rgba);

    // Closer in, past the source's last zoom: tiles are over-zoomed and rebuilt for z16, buildings get outlines.
    let close = snapshot(&level_light_map(&engine, 16.0), "level-light-z16");
    assert!(share(&close, 0xe3e3e3) > 0.05, "buildings");
    assert!(share(&close, 0xd7d7d7) > 0.002, "building outlines");
    assert!(share(&close, 0xffffff) > 0.05, "streets");
}

#[test]
fn snapshots_time_out_to_what_has_arrived() {
    let engine = engine(Arc::new(Silent::default()));
    let map = headless_map(&engine, downtown());
    let snapshot = map.snapshot(Duration::from_millis(300)).expect("snapshot");
    assert!(!snapshot.complete);
    assert_eq!(count(&snapshot.image, BACKGROUND), (SIZE * SIZE) as usize, "nothing arrived: only the background");
}

/// A red square 9° wide, west (`side < 0`) or east of the prime meridian.
fn square(side: f64) -> serde_json::Value {
    let (a, b) = if side < 0.0 { (-10.0, -1.0) } else { (1.0, 10.0) };
    serde_json::json!({ "type": "Feature", "properties": {},
        "geometry": { "type": "Polygon", "coordinates": [[[a, -4.0], [b, -4.0], [b, 4.0], [a, 4.0], [a, -4.0]]] } })
}

#[test]
fn geojson_data_is_replaced_at_runtime() {
    let engine = engine(Arc::new(Fixtures::default()));
    let style = format!(
        r##"{{
          "version": 1,
          "sources": {{ "shapes": {{ "type": "geojson", "data": {} }} }},
          "layers": [
            {{ "id": "background", "type": "background", "color": "#ffffff" }},
            {{ "id": "shapes", "type": "fill", "source": "shapes", "color": "#ff0000" }}
          ]
        }}"##,
        square(-1.0)
    );
    let map = engine.create_map(Camera::new(LngLat::new(0.0, 0.0), 3.0));
    map.resize(SIZE, SIZE, 1.0);
    map.set_style(MapStyle::from_jsonc(&style).expect("valid style"));
    let (west, east) = ((SIZE / 4, SIZE / 2), (3 * SIZE / 4, SIZE / 2));
    let image = snapshot(&map, "geojson-inline");
    assert_eq!((pixel(&image, west.0, west.1), pixel(&image, east.0, east.1)), (BUILDING, BACKGROUND));

    // New data: the snapshot waits until it's indexed and its tiles are up.
    map.set_geojson("shapes", serde_json::json!({ "type": "FeatureCollection", "features": [square(1.0)] }));
    let image = snapshot(&map, "geojson-replaced");
    assert_eq!((pixel(&image, west.0, west.1), pixel(&image, east.0, east.1)), (BACKGROUND, BUILDING));
    assert!(engine.poll_events().iter().all(|e| !matches!(e, Event::SourceError { .. })));

    // Bad data is reported, and the last good data keeps showing; so does a source the style doesn't have.
    map.set_geojson("shapes", GeoJson::Text("{ not json".into()));
    let started = std::time::Instant::now();
    let image = snapshot(&map, "geojson-bad");
    // The map is loaded as soon as the data is found bad, not when the snapshot gives up waiting.
    assert!(started.elapsed() < TIMEOUT / 4, "the snapshot waited {:?}", started.elapsed());
    assert_eq!((pixel(&image, west.0, west.1), pixel(&image, east.0, east.1)), (BACKGROUND, BUILDING));
    map.set_geojson("nowhere", GeoJson::Text("{}".into()));
    snapshot(&map, "geojson-nowhere");
    let errors: Vec<(String, String)> = engine
        .poll_events()
        .into_iter()
        .filter_map(|e| match e {
            Event::SourceError { map: id, source, message } if id == map.id() => Some((source, message)),
            _ => None,
        })
        .collect();
    assert_eq!(errors.len(), 2, "{errors:?}");
    assert!(errors[0].0 == "shapes" && errors[0].1.contains("invalid JSON"), "{errors:?}");
    assert!(errors[1].0 == "nowhere" && errors[1].1.contains("no GeoJSON source"), "{errors:?}");
}

/// Waits until the workers have finished every tile build started so far (prefetches go on after a snapshot), and
/// returns how many there have been.
fn settled_builds(engine: &Engine) -> TileBuilds {
    let mut last = engine.tile_builds();
    let mut since = std::time::Instant::now();
    let deadline = since + TIMEOUT;
    while since.elapsed() < Duration::from_millis(500) && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
        let now = engine.tile_builds();
        if now != last {
            (last, since) = (now, std::time::Instant::now());
        }
    }
    last
}

/// The fixture source and `sources` (`, "id": {…}` each), drawn by `layers`.
fn layers_style(sources: &str, layers: &[&str]) -> MapStyle {
    let fixtures =
        r#""fixtures": { "type": "vector", "tiles": ["fixture://{z}/{x}/{y}"], "minzoom": 10, "maxzoom": 14 }"#;
    let text = format!(r#"{{ "version": 1, "sources": {{ {fixtures}{sources} }}, "layers": [{}] }}"#, layers.join(","));
    MapStyle::from_jsonc(&text).unwrap_or_else(|e| panic!("{e}"))
}

/// A square around the middle of the downtown view, about 60 px a side.
fn downtown_square() -> serde_json::Value {
    let c = downtown().center;
    let (w, e, s, n) = (c.lng - 0.002, c.lng + 0.002, c.lat - 0.0014, c.lat + 0.0014);
    json!({ "type": "Feature", "properties": {},
        "geometry": { "type": "Polygon", "coordinates": [[[w, s], [e, s], [e, n], [w, n], [w, s]]] } })
}

#[test]
fn runtime_edits_redo_only_what_they_change_and_draw_like_the_edited_style() {
    let engine = engine(Arc::new(Fixtures::default()));
    let map = headless_map(&engine, downtown());
    snapshot(&map, "edit-start");
    let background = r##"{ "id": "background", "type": "background", "color": "#ffffff" }"##;
    let water =
        r##"{ "id": "water", "type": "fill", "source": "fixtures", "source_layer": "water", "color": "#00ffff" }"##;
    let park =
        r##"{ "id": "park", "type": "fill", "source": "fixtures", "source_layer": "park", "color": "#00ff00" }"##;
    let hidden_park = &park.replace(r#""color""#, r#""visible": false, "color""#);
    let tall = r##"{ "id": "building", "type": "fill", "source": "fixtures", "source_layer": "building",
                     "filter": "render_height > 15", "color": "#ff0000" }"##;
    let streets = r##"{ "id": "streets", "type": "line", "source": "fixtures", "source_layer": "transportation",
                        "color": "#000000", "width": 3 }"##;
    let shapes_source = format!(r#"{{ "type": "geojson", "data": {} }}"#, downtown_square());
    let with_shapes = format!(r#", "shapes": {shapes_source}"#);
    let shapes = r##"{ "id": "shapes", "type": "fill", "source": "shapes", "color": "#ff00ff" }"##;

    // Makes an edit, and returns what the workers built for it: the edit's picture is the picture of a map that loads
    // the edited style (`expected`).
    let step = |name: &str, edit: &dyn Fn() -> Result<StyleChange, StyleError>, expected: MapStyle| {
        let before = settled_builds(&engine);
        let change = edit().unwrap_or_else(|e| panic!("{name}: {e}"));
        let image = snapshot(&map, name);
        let after = settled_builds(&engine);
        let fresh = snapshot_of(&engine, expected, &format!("{name}-fresh"));
        assert!(image.rgba == fresh.rgba, "{name}: not the picture of the edited style");
        let built = TileBuilds {
            tiles: after.tiles - before.tiles,
            patches: after.patches - before.patches,
            layers: after.layers - before.layers,
        };
        (change, built)
    };
    let nothing = TileBuilds::default();
    // Patches of one layer each, for the view's four tiles and the parents prefetched.
    let one_layer = |built: TileBuilds| built.tiles == 0 && built.patches >= 4 && built.layers == built.patches;

    // Paint: new uniforms, blended over the style's transition.
    let (change, built) = step(
        "edit-paint",
        &|| map.set_layer_property("water", "color", json!("#00ffff")),
        layers_style("", &[background, water, park, BUILDING_LAYER]),
    );
    assert_eq!(change, StyleChange::Paint { layer: "water".into() });
    assert_eq!(built, nothing, "a paint edit builds nothing");

    // Layout (here the filter): the tiles build that layer alone.
    let (change, built) = step(
        "edit-filter",
        &|| map.set_filter("building", "render_height > 15"),
        layers_style("", &[background, water, park, tall]),
    );
    assert_eq!(change, StyleChange::Layout { layer: "building".into() });
    assert!(one_layer(built), "{built:?}");

    // A layer added below another: the same.
    let (change, built) = step(
        "edit-add-layer",
        &|| map.add_layer_json(streets, Some("building")),
        layers_style("", &[background, water, park, streets, tall]),
    );
    assert_eq!(change, StyleChange::LayerAdded { layer: "streets".into(), index: 3 });
    assert!(one_layer(built), "{built:?}");

    // Hidden: its buckets are dropped. Shown again: built alone.
    let (change, built) = step(
        "edit-hide",
        &|| map.set_layer_property("park", "visible", json!(false)),
        layers_style("", &[background, water, hidden_park, streets, tall]),
    );
    assert_eq!(change, StyleChange::Layout { layer: "park".into() });
    assert_eq!(built, nothing, "hiding a layer builds nothing");
    let (_, built) = step(
        "edit-show",
        &|| map.set_layer_property("park", "visible", json!(true)),
        layers_style("", &[background, water, park, streets, tall]),
    );
    assert!(one_layer(built), "{built:?}");

    // Removed: its buckets are dropped.
    let (change, built) =
        step("edit-remove-layer", &|| map.remove_layer("park"), layers_style("", &[background, water, streets, tall]));
    assert_eq!(change, StyleChange::LayerRemoved { layer: "park".into(), index: 2 });
    assert_eq!(built, nothing);

    // A source added loads nothing until a layer draws it; then its tiles load (whole: it had none). The other
    // source's tiles aren't touched.
    let (change, built) = step(
        "edit-add-source",
        &|| map.add_source_json("shapes", &shapes_source),
        layers_style(&with_shapes, &[background, water, streets, tall]),
    );
    assert_eq!(change, StyleChange::SourceAdded { source: "shapes".into() });
    assert_eq!(built, nothing);
    let (_, built) = step(
        "edit-add-shapes",
        &|| map.add_layer_json(shapes, None),
        layers_style(&with_shapes, &[background, water, streets, tall, shapes]),
    );
    assert!(built.tiles > 0 && built.patches == 0 && built.layers == built.tiles, "{built:?}");

    // Both removed again: nothing is built.
    let (_, built) = step(
        "edit-remove-shapes",
        &|| map.remove_layer("shapes"),
        layers_style(&with_shapes, &[background, water, streets, tall]),
    );
    assert_eq!(built, nothing);
    let (change, built) = step(
        "edit-remove-source",
        &|| map.remove_source("shapes"),
        layers_style("", &[background, water, streets, tall]),
    );
    assert_eq!(change, StyleChange::SourceRemoved { source: "shapes".into() });
    assert_eq!(built, nothing);
}

const BUILDING_LAYER: &str =
    r##"{ "id": "building", "type": "fill", "source": "fixtures", "source_layer": "building", "color": "#ff0000" }"##;

#[test]
fn paint_edits_fade_over_the_transition() {
    let engine = engine(Arc::new(Fixtures::default()));
    let map = headless_map(&engine, downtown());
    snapshot(&map, "paint-fade-before");
    let river = (SIZE - 2, SIZE - 2);
    map.set_layer_property("water", "transition", json!(3000)).expect("a valid edit");
    map.set_layer_property("water", "color", json!("#000000")).expect("a valid edit");
    let mid = map.snapshot(Duration::from_millis(600)).expect("snapshot");
    save("paint-fade-mid", &mid.image);
    assert!(!mid.complete, "a 3 s fade is still running");
    let [r, g, b] = pixel(&mid.image, river.0, river.1);
    assert!(r == 0 && g == 0 && b > 64 && b < 255, "the river is between blue and black: {:?}", [r, g, b]);

    // Another colour mid-fade blends on from where the river is, without a jump.
    map.set_layer_property("water", "color", json!("#00ff00")).expect("a valid edit");
    let next = map.snapshot(Duration::ZERO).expect("snapshot");
    save("paint-fade-again", &next.image);
    let [r, g, b2] = pixel(&next.image, river.0, river.1);
    assert!(r == 0 && g < 64 && b2 > 64 && b2 <= b, "no jump: {:?} after {b}", [r, g, b2]);
    // It ends on exactly the new colour, as if the style had it.
    let end = snapshot(&map, "paint-fade-end");
    assert_eq!(pixel(&end, river.0, river.1), PARK);
    let green_water = r##"{ "id": "water", "type": "fill", "source": "fixtures", "source_layer": "water",
                            "color": "#00ff00", "transition": 3000 }"##;
    let park =
        r##"{ "id": "park", "type": "fill", "source": "fixtures", "source_layer": "park", "color": "#00ff00" }"##;
    let background = r##"{ "id": "background", "type": "background", "color": "#ffffff" }"##;
    let edited = layers_style("", &[background, green_water, park, BUILDING_LAYER]);
    assert!(end.rgba == snapshot_of(&engine, edited, "paint-fade-fresh").rgba);
}

#[test]
fn paint_edits_leave_labels_in_place() {
    let engine = engine(Arc::new(Fixtures::default()));
    let map = level_light_map(&engine, 14.5);
    let before = snapshot(&map, "labels-paint-before");
    let builds = settled_builds(&engine);
    // With no transition, the first frame after the edit is already the final picture: labels that were placed
    // again, or faded out and in, would show in it.
    map.set_layer_property("street-names", "transition", json!(0)).expect("a valid edit");
    map.set_layer_property("street-names", "text_color", json!("#ff0000")).expect("a valid edit");
    let first = map.snapshot(Duration::ZERO).expect("snapshot");
    save("labels-paint-first-frame", &first.image);
    let after = snapshot(&map, "labels-paint-after");
    assert!(first.image.rgba == after.rgba, "the labels changed after the first frame");
    let red = |image: &Image| image.rgba.chunks_exact(4).filter(|p| p[0] > 200 && p[1] < 80 && p[2] < 80).count();
    assert_eq!(red(&before), 0);
    assert!(red(&after) > 100, "street names are red: {} px", red(&after));
    assert_eq!(settled_builds(&engine), builds, "nothing was built");
}

#[test]
fn label_layout_edits_rebuild_only_those_labels() {
    let engine = engine(Arc::new(Fixtures::default()));
    let map = level_light_map(&engine, 14.5);
    let before = snapshot(&map, "labels-layout-before");
    let builds = settled_builds(&engine);
    let change = map.set_layer_property("street-names", "text_transform", json!("uppercase")).expect("a valid edit");
    assert_eq!(change, StyleChange::Layout { layer: "street-names".into() });
    let after = snapshot(&map, "labels-layout-after");
    assert!(after.rgba != before.rgba, "street names are in capitals");
    let now = settled_builds(&engine);
    let (patches, layers) = (now.patches - builds.patches, now.layers - builds.layers);
    assert!(now.tiles == builds.tiles && patches > 0 && layers == patches, "{builds:?} → {now:?}");
    // The same picture as Level Light with that change, loaded afresh: the other labels kept their places.
    let text = std::fs::read_to_string(support::repo().join("styles/level-light.jsonc")).expect("level-light.jsonc");
    let edited = text
        .replace(
            r#""tilejson": "https://tiles.openfreemap.org/planet""#,
            r#""tiles": ["fixture://{z}/{x}/{y}"], "minzoom": 10, "maxzoom": 14"#,
        )
        .replace(
            r#""spacing": 300, "max_angle": 40,"#,
            r#""spacing": 300, "max_angle": 40, "text_transform": "uppercase","#,
        );
    let fresh = engine.create_map(Camera::new(downtown().center, 14.5));
    fresh.resize(2 * SIZE, 2 * SIZE, 2.0);
    fresh.set_style(MapStyle::from_jsonc(&edited).expect("valid style"));
    assert!(snapshot(&fresh, "labels-layout-fresh").rgba == after.rgba, "not the picture of the edited style");
}

#[test]
fn bad_edits_are_errors_and_change_nothing() {
    let engine = engine(Arc::new(Fixtures::default()));
    let map = headless_map(&engine, downtown());
    let before = snapshot(&map, "bad-edits-before");
    let water = r#"{ "id": "water", "type": "fill", "source": "fixtures", "source_layer": "water" }"#;
    let source = r#"{ "type": "geojson", "data": { "type": "FeatureCollection", "features": [] } }"#;
    let errors = [
        ("no such layer", map.set_layer_property("waterr", "color", json!("#000000")), "did you mean \"water\""),
        ("bad value", map.set_layer_property("water", "color", json!("blue-ish")), "expected a Color"),
        ("no such key", map.set_layer_property("water", "text_size", json!(12)), "text_size"),
        ("bad filter", map.set_filter("water", "class =="), "filter"),
        ("taken id", map.add_layer_json(water, None), "already a layer"),
        (
            "no such source",
            map.add_layer_json(&water.replace("water\"", "lake\"").replace("fixtures", "lakes"), None),
            "lakes",
        ),
        ("before nothing", map.add_layer_json(&water.replace("\"water\"", "\"lake\""), Some("sky")), "sky"),
        ("remove nothing", map.remove_layer("sky"), "sky"),
        ("source taken", map.add_source_json("fixtures", source), "already a source"),
        ("source in use", map.remove_source("fixtures"), "used by"),
    ];
    for (what, result, needle) in errors {
        let error = result.expect_err(what).to_string();
        assert!(error.contains(needle), "{what}: {error}");
    }
    // Nothing changed, and an edit to what's already there changes nothing either.
    assert_eq!(map.set_layer_property("water", "color", json!("#0000ff")).expect("valid"), StyleChange::None);
    assert!(snapshot(&map, "bad-edits-after").rgba == before.rgba);
}

#[test]
fn edits_start_from_an_empty_style_and_a_new_style_drops_them() {
    let engine = engine(Arc::new(Fixtures::default()));
    let map = engine.create_map(downtown());
    map.resize(SIZE, SIZE, 1.0);
    let veil = r##"{ "id": "veil", "type": "background", "color": "#ff00ff" }"##;
    assert_eq!(
        map.add_layer_json(veil, None).expect("valid"),
        StyleChange::LayerAdded { layer: "veil".into(), index: 0 }
    );
    let image = snapshot(&map, "edit-empty-style");
    assert_eq!(count(&image, MAGENTA), (SIZE * SIZE) as usize);
    // A new style replaces the edited one; edits apply to it from then on.
    map.set_style(style());
    let fresh = snapshot(&map, "edit-new-style");
    assert!(fresh.rgba == snapshot_of(&engine, style(), "edit-new-style-fresh").rgba);
    assert!(map.remove_layer("veil").is_err());
}

#[test]
fn geojson_sources_added_at_runtime_take_data_as_bytes() {
    let engine = engine(Arc::new(Fixtures::default()));
    let map = headless_map(&engine, downtown());
    snapshot(&map, "geojson-bytes-before");
    let empty = r#"{ "type": "geojson", "data": { "type": "FeatureCollection", "features": [] } }"#;
    map.add_source_json("points", empty).expect("a valid source");
    let circles = r##"{ "id": "points", "type": "circle", "source": "points", "radius": 12, "color": "#ff00ff" }"##;
    map.add_layer_json(circles, None).expect("a valid layer");
    let c = downtown().center;
    let point =
        json!({ "type": "Feature", "properties": {}, "geometry": { "type": "Point", "coordinates": [c.lng, c.lat] } });
    map.set_geojson("points", GeoJson::Bytes(point.to_string().into_bytes()));
    let image = snapshot(&map, "geojson-bytes");
    assert_eq!(pixel(&image, SIZE / 2, SIZE / 2), MAGENTA);
    assert!(engine.poll_events().iter().all(|e| !matches!(e, Event::SourceError { .. })));

    // Bytes that aren't UTF-8 JSON are reported, and the point stays.
    map.set_geojson("points", GeoJson::Bytes(b"\xff\xfe{".to_vec()));
    let image = snapshot(&map, "geojson-bytes-bad");
    assert_eq!(pixel(&image, SIZE / 2, SIZE / 2), MAGENTA);
    let errors: Vec<String> = engine
        .poll_events()
        .into_iter()
        .filter_map(|e| match e {
            Event::SourceError { source, message, .. } if source == "points" => Some(message),
            _ => None,
        })
        .collect();
    assert_eq!(errors.len(), 1, "{errors:?}");
}

#[test]
fn snapshots_need_a_size() {
    let engine = engine(Arc::new(Fixtures::default()));
    let map = engine.create_map(downtown());
    let error = map.snapshot(TIMEOUT).expect_err("a map without a size can't be pictured");
    assert!(error.contains("size"), "{error}");
}

/// A square on one side of the meridian (as [`square`]) with id `id`.
fn square_with_id(side: f64, id: serde_json::Value) -> serde_json::Value {
    let mut feature = square(side);
    feature["id"] = id;
    feature
}

#[test]
fn feature_state_repaints_features_without_rebuilding_tiles() {
    let engine = engine(Arc::new(Fixtures::default()));
    let data = json!({ "type": "FeatureCollection", "features": [
        square_with_id(-1.0, json!("west")), square_with_id(1.0, json!(2)) ] });
    let style = format!(
        r##"{{
          "version": 1,
          "sources": {{ "shapes": {{ "type": "geojson", "data": {data} }} }},
          "layers": [
            {{ "id": "background", "type": "background", "color": "#ffffff" }},
            {{ "id": "shapes", "type": "fill", "source": "shapes", "transition": 2000,
               "color": "state.selected ? #ff0000 : #0000ff" }}
          ]
        }}"##
    );
    let map = engine.create_map(Camera::new(LngLat::new(0.0, 0.0), 3.0));
    map.resize(SIZE, SIZE, 1.0);
    map.set_style(MapStyle::from_jsonc(&style).expect("valid style"));
    let (west, east) = (
        DVec2::new(f64::from(SIZE / 4), f64::from(SIZE / 2)),
        DVec2::new(f64::from(3 * SIZE / 4), f64::from(SIZE / 2)),
    );
    let at = |image: &Image, p: DVec2| pixel(image, p.x as u32, p.y as u32);
    let image = snapshot(&map, "state-before");
    assert_eq!((at(&image, west), at(&image, east)), (WATER, WATER));
    let builds = settled_builds(&engine);

    // Selecting a feature fades it to red, with no tile built again.
    let west_id = FeatureId::from("west");
    map.set_feature_state("shapes", &west_id, json!({ "selected": true }).as_object().unwrap());
    let mid = map.snapshot(Duration::from_millis(400)).expect("snapshot");
    save("state-mid", &mid.image);
    assert!(!mid.complete, "a 2 s fade is still running");
    let [r, g, b] = at(&mid.image, west);
    assert!(r > 0 && r < 255 && g == 0 && b > 0 && b < 255, "between blue and red: {:?}", [r, g, b]);
    let image = snapshot(&map, "state-selected");
    assert_eq!((at(&image, west), at(&image, east)), (BUILDING, WATER));
    assert_eq!(settled_builds(&engine), builds, "no tile was built again");

    // Queries carry the state, and the map hands it back.
    let found = map.query_rendered_features(QueryRegion::point(west), None);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].id, Some(json!("west")));
    assert_eq!(serde_json::Value::Object(found[0].state.clone()), json!({ "selected": true }));
    assert_eq!(map.feature_state("shapes", &west_id), *json!({ "selected": true }).as_object().unwrap());
    assert!(map.query_rendered_features(QueryRegion::point(east), None)[0].state.is_empty());

    // A null value removes its key: back to blue.
    map.set_feature_state("shapes", &west_id, json!({ "selected": null }).as_object().unwrap());
    assert!(map.feature_state("shapes", &west_id).is_empty());
    let image = snapshot(&map, "state-cleared");
    assert_eq!(at(&image, west), WATER);

    // State set for a feature the data doesn't have yet shows once it arrives, in its first build.
    map.set_feature_state("shapes", &FeatureId::from(3), json!({ "selected": true }).as_object().unwrap());
    map.set_geojson(
        "shapes",
        json!({ "type": "FeatureCollection", "features": [
        square_with_id(-1.0, json!("west")), square_with_id(1.0, json!(3)) ] }),
    );
    let image = snapshot(&map, "state-new-data");
    assert_eq!((at(&image, west), at(&image, east)), (WATER, BUILDING));

    // A new style starts with no state.
    map.set_style(MapStyle::from_jsonc(&style).expect("valid style"));
    assert!(map.feature_state("shapes", &FeatureId::from(3)).is_empty());
    let image = snapshot(&map, "state-new-style");
    assert_eq!((at(&image, west), at(&image, east)), (WATER, WATER));
}

/// A point feature at (`lng`, 0) with `id` and `name`.
fn named_point(lng: f64, id: serde_json::Value, name: &str) -> serde_json::Value {
    json!({ "type": "Feature", "id": id, "properties": { "name": name },
            "geometry": { "type": "Point", "coordinates": [lng, 0.0] } })
}

/// Draws frames until the events of the engine so far satisfy `done` (5 s at most), and returns them.
fn events_until(engine: &Engine, map: &Map, done: impl Fn(&[Event]) -> bool) -> Vec<Event> {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let mut events = Vec::new();
    loop {
        events.extend(engine.poll_events());
        if done(&events) {
            return events;
        }
        assert!(std::time::Instant::now() < deadline, "not there after 5 s: {events:?}");
        map.snapshot(Duration::ZERO).expect("snapshot");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The last accessible-features report of `events`.
fn accessible(events: &[Event]) -> Option<&[level::AccessibleFeature]> {
    events.iter().rev().find_map(|event| match event {
        Event::AccessibleFeatures { features, .. } => Some(&features[..]),
        _ => None,
    })
}

/// The last attributions report of `events`.
fn attributions(events: &[Event]) -> Option<&[String]> {
    events.iter().rev().find_map(|event| match event {
        Event::AttributionsChanged { attributions, .. } => Some(&attributions[..]),
        _ => None,
    })
}

#[test]
fn maps_report_their_attributions_and_accessible_features() {
    let engine = engine(Arc::new(Fixtures::default()));
    let data = json!({ "type": "FeatureCollection", "features": [
        named_point(-10.0, json!("cafe"), "Café"), named_point(10.0, json!(2), " "),
        named_point(170.0, json!(3), "Far away") ] });
    let style = |accessibility: &str| {
        format!(
            r##"{{
              "version": 1,
              "sources": {{
                "places": {{ "type": "geojson", "data": {data}, "attribution": "© Places" }},
                "unused": {{ "type": "geojson", "data": {{ "type": "FeatureCollection", "features": [] }},
                             "attribution": "© Unused" }}
              }},
              "layers": [
                {{ "id": "background", "type": "background", "color": "#ffffff" }},
                {{ "id": "places", "type": "circle", "source": "places", "radius": 10, "color": "#0000ff"
                   {accessibility} }}
              ]
            }}"##
        )
    };
    let labelled = style(r#", "accessibility": { "label": "state.selected ? 'Selected: ' + name : name" }"#);
    // The world is 512 × 2² px across at zoom 2: 10° of longitude is 2048 / 36 px.
    let map = engine.create_map(Camera::new(LngLat::new(0.0, 0.0), 2.0));
    map.resize(SIZE, SIZE, 1.0);
    map.set_style(MapStyle::from_jsonc(&labelled).expect("valid style"));
    let events = events_until(&engine, &map, |events| accessible(events).is_some_and(|f| !f.is_empty()));

    // Only drawn sources are credited.
    assert_eq!(attributions(&events), Some(&["© Places".to_string()][..]));
    assert_eq!(map.attributions(), ["© Places"]);

    // The café, around its circle; the blank label and what's off screen aren't offered.
    let features = accessible(&events).unwrap();
    let [cafe] = features else { panic!("one feature: {features:?}") };
    let step = 2048.0 / 36.0;
    let center = 128.0 - step;
    assert_eq!(cafe.label, "Café");
    assert_eq!((cafe.feature.layer.as_str(), cafe.feature.id.clone()), ("places", Some(json!("cafe"))));
    for (got, wanted) in cafe.rect.iter().zip([center - 10.0, 118.0, center + 10.0, 138.0]) {
        assert!((got - wanted).abs() < 1.5, "{:?} isn't around the café at {center}", cafe.rect);
    }

    // Labels read the state; the camera moving moves the rectangle.
    map.set_feature_state("places", &FeatureId::from("cafe"), json!({ "selected": true }).as_object().unwrap());
    let events = events_until(&engine, &map, |events| accessible(events).is_some());
    assert_eq!(accessible(&events).unwrap()[0].label, "Selected: Café");
    map.jump_to(Camera::new(LngLat::new(10.0, 0.0), 2.0));
    let events = events_until(&engine, &map, |events| accessible(events).is_some());
    let moved = &accessible(&events).unwrap()[0];
    assert!((moved.rect[0] - (center - step - 10.0)).abs() < 1.5, "{:?}", moved.rect);

    // A style with no labels and no attributions: both lists empty.
    map.set_style(
        MapStyle::from_jsonc(&style("").replace("\"attribution\": \"© Places\"", "\"maxzoom\": 14")).unwrap(),
    );
    let events = events_until(&engine, &map, |events| accessible(events).is_some() && attributions(events).is_some());
    assert_eq!((accessible(&events).unwrap().len(), attributions(&events).unwrap().len()), (0, 0));
    assert!(map.attributions().is_empty());

    // A snapshot's taker can credit what it shows at once (a static map).
    let still = engine.create_map(Camera::new(LngLat::new(0.0, 0.0), 2.0));
    still.resize(SIZE, SIZE, 1.0);
    still.set_style(MapStyle::from_jsonc(&labelled).expect("valid style"));
    snapshot(&still, "attributed-snapshot");
    assert_eq!(still.attributions(), ["© Places"]);
}

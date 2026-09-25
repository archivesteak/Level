//! The engine end to end, headless on the software adapter (WARP): real OpenMapTiles fixtures (downtown Portland) go
//! through the fetcher, loader, workers, tile set and renderer, come back with `Map::snapshot`, and input goes through
//! the same calls hosts make. Each test saves what it drew under Cargo's test temp folder.

use std::f64::consts::FRAC_PI_2;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use level::{
    Camera, Engine, EngineConfig, FetchCompletion, FetchRequest, FetchResult, Fetcher, GesturePhase, GpuOptions, Image,
    LngLat, Map, MapStyle, PlatformGesture, Pointer, RequestId, TouchEvent, TouchKind,
};
use parking_lot::Mutex;

/// Physical px, at a pixel ratio of 1.
const SIZE: u32 = 256;
const TIMEOUT: Duration = Duration::from_secs(60);

const BACKGROUND: [u8; 3] = [255, 255, 255];
const WATER: [u8; 3] = [0, 0, 255];
const PARK: [u8; 3] = [0, 255, 0];
const BUILDING: [u8; 3] = [255, 0, 0];

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/openmaptiles")
}

/// Serves `fixture://z/x/y` from the fixture folder, gzipped as a server would send it; missing tiles are 404s.
struct Fixtures;

impl Fetcher for Fixtures {
    fn fetch(&self, request: FetchRequest, completion: FetchCompletion) {
        // Answer on another thread, as a real fetcher would.
        std::thread::spawn(move || {
            let result = match request.url.strip_prefix("fixture://") {
                Some(path) => match std::fs::read(fixtures_dir().join(format!("{path}.pbf.gz"))) {
                    Ok(bytes) => FetchResult::Ok(bytes),
                    Err(_) => FetchResult::NoContent,
                },
                None => FetchResult::Failed(format!("not a fixture URL: {}", request.url)),
            };
            completion.complete(result);
        });
    }

    fn cancel(&self, _id: RequestId) {}
}

/// Never answers (a network that hangs).
#[derive(Default)]
struct Silent(Mutex<Vec<FetchCompletion>>);

impl Fetcher for Silent {
    fn fetch(&self, _request: FetchRequest, completion: FetchCompletion) {
        self.0.lock().push(completion);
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

fn engine(fetcher: Arc<dyn Fetcher>) -> Engine {
    let mut config = EngineConfig::new(fetcher);
    config.gpu = GpuOptions { force_software: true, ..GpuOptions::default() };
    config.worker_threads = 2;
    Engine::new(config)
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
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("level-engine");
    std::fs::create_dir_all(&dir).expect("output folder");
    let file = std::fs::File::create(dir.join(format!("{name}.png"))).expect("output file");
    let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), image.width, image.height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.write_header().and_then(|mut w| w.write_image_data(&image.rgba)).expect("write PNG");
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
    let engine = engine(Arc::new(Fixtures));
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
    let engine = engine(Arc::new(Fixtures));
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
    let engine = engine(Arc::new(Fixtures));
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

#[test]
fn prefetched_parents_make_zooming_out_instant() {
    let engine = engine(Arc::new(Fixtures));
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
    let engine = engine(Arc::new(Fixtures));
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

#[test]
fn snapshots_time_out_to_what_has_arrived() {
    let engine = engine(Arc::new(Silent::default()));
    let map = headless_map(&engine, downtown());
    let snapshot = map.snapshot(Duration::from_millis(300)).expect("snapshot");
    assert!(!snapshot.complete);
    assert_eq!(count(&snapshot.image, BACKGROUND), (SIZE * SIZE) as usize, "nothing arrived: only the background");
}

#[test]
fn snapshots_need_a_size() {
    let engine = engine(Arc::new(Fixtures));
    let map = engine.create_map(downtown());
    let error = map.snapshot(TIMEOUT).expect_err("a map without a size can't be pictured");
    assert!(error.contains("size"), "{error}");
}

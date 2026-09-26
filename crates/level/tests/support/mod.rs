//! What the engine tests and the render tests share: the fixture tiles, a headless engine on WARP, and PNG files.

use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use level::{
    Engine, EngineConfig, FetchCompletion, FetchRequest, FetchResult, Fetcher, GpuOptions, Image, MapStyle, RequestId,
};

/// The repository root (`crates/level` is two levels down).
pub fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2).expect("the repository root").to_path_buf()
}

/// Serves `fixture://z/x/y` from `fixtures/openmaptiles`, gzipped as a server would send it: tiles that aren't there are
/// 404s, and tiles listed in `failing` (as `z/x/y`) fail as if the network were down. `fixture://geojson/<file>` serves
/// `fixtures/geojson/<file>` as it is.
#[derive(Default)]
pub struct Fixtures {
    pub failing: Vec<String>,
}

impl Fetcher for Fixtures {
    fn fetch(&self, request: FetchRequest, completion: FetchCompletion) {
        let failing = self.failing.clone();
        // Answer on another thread, as a real fetcher would.
        std::thread::spawn(move || {
            let result = match request.url.strip_prefix("fixture://") {
                Some(path) if failing.iter().any(|f| f == path) => FetchResult::Failed(format!("{path}: offline")),
                Some(path) if path.starts_with("geojson/") => match std::fs::read(repo().join("fixtures").join(path)) {
                    Ok(bytes) => FetchResult::Ok(bytes),
                    Err(_) => FetchResult::NoContent,
                },
                Some(path) => match std::fs::read(repo().join(format!("fixtures/openmaptiles/{path}.pbf.gz"))) {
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

/// Whose turn it is on WARP: one engine at a time.
///
/// WARP (Windows' software adapter) compiles pixel shaders on a thread pool its devices share, and its compiler can
/// crash the process (an access violation in `d3d10warp!PixelJitProgram::ClassifyVars`) when several devices compile at
/// once: about one run in three of the engine tests did, running in parallel, once labels were drawn; none did serially.
/// It's WARP's race (one engine keeps one device for all its maps, and real GPUs don't run WARP), but tests must be
/// reliable, so they take turns.
static WARP: Mutex<()> = Mutex::new(());

/// An engine on the software adapter; it has WARP to itself while it lives.
pub struct TestEngine {
    // Dropped before the turn ends: fields drop in order.
    engine: Engine,
    _turn: MutexGuard<'static, ()>,
}

impl Deref for TestEngine {
    type Target = Engine;

    fn deref(&self) -> &Engine {
        &self.engine
    }
}

/// An engine on the software adapter, once no other test's engine is using it.
pub fn engine(fetcher: Arc<dyn Fetcher>) -> TestEngine {
    // A test that failed while holding the turn has dropped its engine all the same.
    let turn = WARP.lock().unwrap_or_else(PoisonError::into_inner);
    let mut config = EngineConfig::new(fetcher);
    config.gpu = GpuOptions { force_software: true, ..GpuOptions::default() };
    config.worker_threads = 2;
    TestEngine { engine: Engine::new(config), _turn: turn }
}

/// Built-in style `name` (`styles/<name>.jsonc`) with its TileJSON source pointed at the fixtures.
pub fn builtin_style(name: &str) -> MapStyle {
    let path = repo().join(format!("styles/{name}.jsonc"));
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let text = text.replace(
        r#""tilejson": "https://tiles.openfreemap.org/planet""#,
        r#""tiles": ["fixture://{z}/{x}/{y}"], "minzoom": 10, "maxzoom": 14"#,
    );
    MapStyle::from_jsonc(&text).unwrap_or_else(|e| panic!("{name}: {e}"))
}

/// Writes `image` as an RGBA PNG.
pub fn save_png(path: &Path, image: &Image) {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).expect("output folder");
    }
    let file = std::fs::File::create(path).expect("output file");
    let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), image.width, image.height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.write_header().and_then(|mut w| w.write_image_data(&image.rgba)).expect("write PNG");
}

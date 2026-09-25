//! What the engine tests and the render tests share: the fixture tiles, a headless engine on WARP, and PNG files.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use level::{
    Engine, EngineConfig, FetchCompletion, FetchRequest, FetchResult, Fetcher, GpuOptions, Image, MapStyle, RequestId,
};

/// The repository root (`crates/level` is two levels down).
pub fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2).expect("the repository root").to_path_buf()
}

/// Serves `fixture://z/x/y` from `fixtures/openmaptiles`, gzipped as a server would send it: tiles that aren't there are
/// 404s, and tiles listed in `failing` (as `z/x/y`) fail as if the network were down.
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

/// An engine on the software adapter.
pub fn engine(fetcher: Arc<dyn Fetcher>) -> Engine {
    let mut config = EngineConfig::new(fetcher);
    config.gpu = GpuOptions { force_software: true, ..GpuOptions::default() };
    config.worker_threads = 2;
    Engine::new(config)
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

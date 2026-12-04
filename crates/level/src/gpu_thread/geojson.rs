//! GeoJSON sources on the GPU thread: indexing their data on a worker, cutting their tiles from the index on workers,
//! and replacing the data at runtime ([`Map::set_geojson`](crate::Map::set_geojson)) without a blank frame.
//!
//! - **Indexing.** A source's data is indexed ([`GeoJsonIndex`]) by one worker job: straight from the style's inline
//!   data or the data given, or once a URL has been fetched through the host. GeoJSON URLs name data that changes, so
//!   they skip the disk cache, and a failed fetch is retried with backoff, as a TileJSON is. Until its first index
//!   arrives the source isn't resolved, like a vector source waiting for its TileJSON.
//! - **Tiles.** Each tile is a job that cuts the tile's MVT bytes from the shared index and builds them exactly like a
//!   vector tile's (`tile_build`). A tile with no features is empty, and costs no upload.
//! - **New data** is indexed while the old index keeps serving. When the new index arrives, the source's tiles are
//!   reloaded ([`TileSet::reload`](crate::tiles::TileSet::reload)): the old ones draw until their replacements are
//!   uploaded. Until then the map doesn't count as loaded, so snapshots wait for the new data.
//! - **Bad data** is logged and reported as [`Event::SourceError`]: data that isn't GeoJSON, and features that were
//!   skipped. A source whose first data is bad shows nothing (it counts as loaded); bad new data leaves the old data
//!   showing.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crossbeam_channel::Sender;
use level_core::geojson::{GeoJsonIndex, GeoJsonOptions};
use level_geo::TileId;
use level_style::{GeoJsonData, Source};

use super::{MapState, Msg, SOURCE_RETRY_MAX_NS, SOURCE_RETRY_NS, SourceState};
use crate::cache::CacheKey;
use crate::clock;
use crate::engine::{Event, MapId, Shared};
use crate::loader::{Build, Done, LoadHandle, LoadRequest, Loaded, Loader};
use crate::source::Resolved;
use crate::style::{CompiledSource, CompiledStyle, MapStyle, SourceTiles};
use crate::tiles::BuiltTile;

/// GeoJSON data for [`Map::set_geojson`](crate::Map::set_geojson).
#[derive(Clone, Debug, PartialEq)]
pub enum GeoJson {
    /// A parsed GeoJSON object: a `FeatureCollection`, a `Feature` or a geometry.
    Value(serde_json::Value),
    /// GeoJSON text, parsed on a worker, so large data never stalls the caller.
    Text(String),
    /// GeoJSON text as UTF-8 bytes (as it comes from a file or the network), checked and parsed on a worker.
    Bytes(Vec<u8>),
    /// A URL to fetch the data from, with the engine's fetcher.
    Url(String),
}

impl From<serde_json::Value> for GeoJson {
    fn from(value: serde_json::Value) -> Self {
        GeoJson::Value(value)
    }
}

/// What indexing works from.
enum Input {
    /// The style's inline data, in the source with this id.
    Style(MapStyle, String),
    /// Data given at runtime.
    Given(Arc<GeoJson>),
}

/// A GeoJSON source's data and index.
pub(crate) struct GeoJsonState {
    options: GeoJsonOptions,
    /// Data given with `set_geojson`; `None` shows the style's.
    data: Option<Arc<GeoJson>>,
    /// The index of what the source shows.
    index: Option<Arc<GeoJsonIndex>>,
    /// The data has to be indexed: it's new, or a fetch failed and is retried.
    stale: bool,
    /// The indexing whose result is awaited; results of others are dropped. 0 when none is.
    request: u64,
}

impl GeoJsonState {
    /// The index tiles are cut from, once there is one.
    pub(super) fn index(&self) -> Option<&Arc<GeoJsonIndex>> {
        self.index.as_ref()
    }
}

/// A number no other indexing has.
fn next_request() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// The state of `source` of `style`, if it's a GeoJSON source: its data waits to be indexed.
pub(super) fn state_for(style: &MapStyle, source: &CompiledSource) -> Option<GeoJsonState> {
    if source.tiles != SourceTiles::GeoJson {
        return None;
    }
    let Some(Source::GeoJson(geojson)) = style.document().source(&source.id) else { return None };
    Some(GeoJsonState {
        options: GeoJsonOptions::from_source(geojson),
        data: None,
        index: None,
        stale: true,
        request: 0,
    })
}

/// Whether a source has no data on its way: a GeoJSON source's newest data is indexed. (Other sources always are.)
pub(super) fn settled(source: &SourceState) -> bool {
    source.geojson.as_ref().is_none_or(|g| !g.stale && g.request == 0)
}

/// Starts indexing source `index`'s data if it needs it. Returns when to come back to retry a failed fetch.
#[allow(clippy::too_many_arguments)]
pub(super) fn prepare(
    source: &mut SourceState,
    style: &CompiledStyle,
    index: usize,
    map: MapId,
    now_ns: u64,
    loader: &Loader,
    sender: &Sender<Msg>,
) -> Option<u64> {
    let Some(geojson) = &mut source.geojson else { return None };
    if !geojson.stale || source.pending.is_some() {
        return None;
    }
    if let Some(at) = source.retry_at_ns.filter(|&at| now_ns < at) {
        return Some(at);
    }
    source.retry_at_ns = None;
    let request = next_request();
    geojson.stale = false;
    geojson.request = request;
    let id = &style.sources[index].id;
    let input = match &geojson.data {
        Some(data) => Input::Given(data.clone()),
        None => Input::Style(style.style.clone(), id.clone()),
    };
    let url = match &input {
        Input::Given(data) => match &**data {
            GeoJson::Url(url) => Some(url.clone()),
            _ => None,
        },
        Input::Style(style, id) => match style.document().source(id) {
            Some(Source::GeoJson(source)) => match &source.data {
                GeoJsonData::Url(url) => Some(url.clone()),
                GeoJsonData::Inline(_) => None,
            },
            _ => None,
        },
    };
    let sender = sender.clone();
    let done: Done<Arc<GeoJsonIndex>> = Arc::new(move |loaded| {
        let _ = sender.send(Msg::GeoJsonIndexed { map, source: index, request, loaded });
    });
    let options = geojson.options.clone();
    source.pending = Some(match url {
        Some(url) => {
            let key = CacheKey { source: id.clone(), version: "geojson".into(), z: 0, x: 0, y: 0 };
            let build: Build<Arc<GeoJsonIndex>> = Arc::new(move |_, bytes| {
                GeoJsonIndex::from_slice(bytes, &options).map(Arc::new).map_err(|e| e.to_string())
            });
            loader.uncached().load(LoadRequest { key, url, priority: i32::MAX }, build, done)
        }
        None => loader.run(i32::MAX, move || index_input(&input, &options), done),
    });
    None
}

/// Indexes data that needs no fetching.
fn index_input(input: &Input, options: &GeoJsonOptions) -> Loaded<Arc<GeoJsonIndex>> {
    let indexed = match input {
        Input::Given(data) => match &**data {
            GeoJson::Value(value) => GeoJsonIndex::new(value, options),
            GeoJson::Text(text) => GeoJsonIndex::from_slice(text.as_bytes(), options),
            GeoJson::Bytes(bytes) => GeoJsonIndex::from_slice(bytes, options),
            GeoJson::Url(_) => unreachable!("URLs are fetched first"),
        },
        Input::Style(style, id) => match style.document().source(id) {
            Some(Source::GeoJson(source)) => match &source.data {
                GeoJsonData::Inline(value) => GeoJsonIndex::new(value, options),
                GeoJsonData::Url(_) => unreachable!("URLs are fetched first"),
            },
            _ => unreachable!("the source is a GeoJSON source of this style"),
        },
    };
    match indexed {
        Ok(index) => Loaded::Data { value: Arc::new(index), stale: false },
        Err(e) => Loaded::Corrupt(e.to_string()),
    }
}

/// An indexing finished: shows the new index, reloading the source's tiles, or reports what went wrong.
pub(super) fn indexed(
    state: &mut MapState,
    shared: &Shared,
    map: MapId,
    index: usize,
    request: u64,
    loaded: Loaded<Arc<GeoJsonIndex>>,
) {
    let generation = state.next_generation();
    let Some(id) = state.style.as_ref().and_then(|s| s.sources.get(index)).map(|s| s.id.clone()) else { return };
    let Some(source) = state.sources.get_mut(index) else { return };
    let Some(geojson) = source.geojson.as_mut().filter(|g| g.request == request) else { return };
    geojson.request = 0;
    source.pending = None;
    let report = |message: String| {
        log::warn!("source {id}: {message}");
        shared.push_event(Event::SourceError { map, source: id.clone(), message });
    };
    let new = match loaded {
        Loaded::Data { value, .. } => {
            source.failures = 0;
            if value.skipped() > 0 {
                let problem = value.problem().unwrap_or_default();
                report(format!("{} GeoJSON features skipped ({problem})", value.skipped()));
            }
            Some(value)
        }
        Loaded::Unavailable(message) => {
            // Offline or failing: try again later, showing what there is meanwhile.
            source.failures += 1;
            let delay = SOURCE_RETRY_NS.saturating_mul(1 << (source.failures - 1).min(6)).min(SOURCE_RETRY_MAX_NS);
            log::warn!("source {id}: can't load its GeoJSON ({message}); retrying in {} s", delay / 1_000_000_000);
            source.retry_at_ns = Some(clock::now_ns().saturating_add(delay));
            geojson.stale = true;
            state.dirty = true;
            return;
        }
        Loaded::Empty => {
            report("the GeoJSON URL returned no data".into());
            None
        }
        Loaded::Corrupt(message) => {
            report(format!("bad GeoJSON: {message}"));
            None
        }
    };
    // Whatever came of it, the source is settled again: the next frame finds the map loaded.
    state.dirty = true;
    let new = match (new, &geojson.index) {
        (Some(new), _) => new,
        // Bad new data: the old data keeps showing.
        (None, Some(_)) => return,
        // Bad first data: the source shows nothing, and counts as loaded.
        (None, None) => {
            let empty = serde_json::json!({ "type": "FeatureCollection", "features": [] });
            Arc::new(GeoJsonIndex::new(&empty, &geojson.options).expect("an empty collection is GeoJSON"))
        }
    };
    let max_zoom = new.max_zoom();
    if geojson.index.replace(new).is_some() {
        // Tiles of the old index keep drawing until their replacements are up; loads in flight are dropped.
        source.generation = generation;
        source.tiles.reload();
    }
    source.resolved = Some(Resolved::from_templates(vec![format!("geojson://{id}/{{z}}/{{x}}/{{y}}")], 0, max_zoom));
}

/// Replaces the data of the map's GeoJSON source `id`: it's indexed on a worker, and shown once it is.
pub(super) fn set_data(state: &mut MapState, shared: &Shared, map: MapId, id: &str, data: GeoJson) {
    let index = state.style.as_ref().and_then(|style| style.sources.iter().position(|s| s.id == id));
    let Some(source) = index.and_then(|i| state.sources.get_mut(i)).filter(|s| s.geojson.is_some()) else {
        let message = format!("set_geojson: the map's style has no GeoJSON source {id}");
        log::warn!("{message}");
        shared.push_event(Event::SourceError { map, source: id.to_owned(), message });
        return;
    };
    if let Some(pending) = source.pending.take() {
        pending.cancel();
    }
    (source.retry_at_ns, source.failures) = (None, 0);
    let geojson = source.geojson.as_mut().expect("checked above");
    geojson.data = Some(Arc::new(data));
    geojson.stale = true;
    // A result of the old data that's on its way is dropped.
    geojson.request = 0;
    state.dirty = true;
}

/// Starts building tile `tile` from `index`: its bytes are cut on a worker, then built by `build` like a vector
/// tile's. A tile without features is [`Loaded::Empty`].
pub(super) fn load_tile(
    loader: &Loader,
    index: &Arc<GeoJsonIndex>,
    tile: TileId,
    priority: i32,
    build: Build<BuiltTile>,
    done: Done<BuiltTile>,
) -> LoadHandle {
    let index = index.clone();
    let job = move || {
        let Some(bytes) = index.tile(tile.z, tile.x, tile.y) else { return Loaded::Empty };
        let key = CacheKey { source: String::new(), version: String::new(), z: tile.z, x: tile.x, y: tile.y };
        match build(&key, &bytes) {
            Ok(value) => Loaded::Data { value, stale: false },
            Err(e) => Loaded::Corrupt(e),
        }
    };
    loader.run(priority, job, done)
}

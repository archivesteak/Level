//! One map's tiles from one source: which tiles the view wants, which are loading or on the GPU, and what to draw
//! while some are still missing (docs/PLAN.md §4.3).
//!
//! Each frame [`TileSet::update`] takes the tiles covering the view (nearest first), starts loads for missing ones,
//! cancels loads that scrolled away, and picks the tiles to draw: each wanted tile if it's ready, otherwise its ready
//! children and its nearest ready ancestor (up to [`MAX_FALLBACK_LEVELS`] up). The renderer's clip keeps a coarse
//! fallback tile from painting over finer ones, so mixing levels is safe. Nothing flashes to the background: a tile
//! only disappears when something at least as good covers its area, or when it's no longer near the view.
//!
//! Below every visible tile, it **prefetches**: the tiles where the camera will come to rest (a fling's or an
//! animation's end is known in advance), then the parents of the view's tiles up to [`PREFETCH_PARENT_LEVELS`] up,
//! which show at once when zooming out. Prefetched tiles upload only with what the frame's upload budget has left.
//!
//! A tile is built for an **evaluation zoom** (see `level_core::bucket`): its own zoom, or, for a tile shown beyond
//! the source's maximum zoom whose paint samples zoom, the zoom level it's shown at. Ready tiles are **rebuilt** when
//! that changes, or when a theme switch changes colours they bake in ([`TileSet::refresh`]); the old build keeps
//! drawing until the new one is uploaded.
//!
//! A runtime layout edit rebuilds only the edited layers ([`TileSet::rebuild_layers`]): a **patch** builds just those
//! layers from the tile's data, and goes into the ready tile as another mesh set, in place of their old ranges (and
//! labels). Until it's uploaded the tile draws its old buckets, so nothing blinks.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use level_core::bucket::{LayerRange, MeshKind, Part};
use level_core::symbol::TileSymbols;
use level_geo::{TileCoverOptions, TileId, Transform, WrappedTileId};
use level_render::{GeometryArena, GpuContext, PreparedMesh, TileMesh};

use crate::feature_state::TileState;
use crate::loader::{LoadHandle, Loaded};

/// How far up to look for a ready ancestor to draw in place of a missing tile.
pub(crate) const MAX_FALLBACK_LEVELS: u8 = 4;
/// How many levels of parents of the view's tiles to prefetch.
pub(crate) const PREFETCH_PARENT_LEVELS: u8 = 3;
/// Load priority of the view's nearest tile; the others count down from it, and prefetches go below zero.
const VISIBLE_PRIORITY: i32 = 1_000_000;
/// First retry of an unavailable tile after this long, doubling up to [`RETRY_MAX_NS`].
const RETRY_BASE_NS: u64 = 1_000_000_000;
const RETRY_MAX_NS: u64 = 60_000_000_000;
/// Keep at most this many tiny "nothing here" / "bad tile" records.
const MAX_NEGATIVE_ENTRIES: usize = 2048;

/// A tile's meshes, one per vertex format, indexed by [`mesh_index`].
pub(crate) type Meshes<T> = [Option<T>; 6];

/// Where a tile keeps its mesh of vertex format `kind` in [`Meshes`].
pub(crate) fn mesh_index(kind: MeshKind) -> usize {
    match kind {
        MeshKind::Fill => 0,
        MeshKind::FillPaint => 1,
        MeshKind::Line => 2,
        MeshKind::LinePaint => 3,
        MeshKind::Circle => 4,
        MeshKind::CirclePaint => 5,
    }
}

/// A tile built on a worker: its geometry, prepared for upload, and each style layer part's index range. Style layers
/// are known by their keys (see `style::Slots`), which runtime edits don't change.
#[derive(Debug)]
pub(crate) struct BuiltTile {
    /// Boxed: builds travel in messages and wait in tile slots, which stay small.
    pub meshes: Box<Meshes<PreparedMesh>>,
    pub layers: Vec<LayerRange>,
    /// Its labels and icons, if it has any.
    pub symbols: Option<Arc<TileSymbols>>,
    /// The (inflated) MVT bytes it was built from, for rendered-feature queries.
    pub data: Option<Arc<[u8]>>,
    /// The zoom its paint was evaluated at.
    pub eval_zoom: u8,
    /// Unique for every build, so a rebuilt tile's labels are told from the old ones.
    pub build: u64,
    /// A build of only some style layers, to go into the ready tile in place of theirs; `None` for the whole tile.
    pub patch: Option<Patch>,
    /// Its features whose paint reads feature state (see [`crate::feature_state`]).
    pub state: TileState,
    /// The source's feature state generation it was built with.
    pub state_generation: u64,
}

/// The style layers a patch rebuilt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Patch {
    /// Their keys.
    pub layers: Arc<[u32]>,
    /// Some of them are symbol layers: the tile's labels of those layers are replaced by the patch's.
    pub symbols: bool,
}

/// A number no other tile build has.
pub(crate) fn next_build() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// A tile on the GPU.
#[derive(Debug)]
pub(crate) struct ReadyTile {
    /// Its mesh sets: the tile's build, then patches of single layers (runtime edits) since.
    pub meshes: Vec<Meshes<TileMesh>>,
    /// Sorted by layer, then part.
    pub layers: Vec<ReadyRange>,
    /// Its labels and icons, placed and drawn each frame on the CPU side; they keep their glyphs in the atlas. Shared,
    /// so labels can still fade out once the tile is gone.
    pub symbols: Option<Arc<TileSymbols>>,
    /// The MVT bytes it was built from ([`BuiltTile::data`]).
    pub data: Option<Arc<[u8]>>,
    /// The zoom its paint was evaluated at.
    pub eval_zoom: u8,
    /// Which build this is ([`BuiltTile::build`]); a patch with labels makes it the patch's.
    pub build: u64,
    /// Its features whose paint reads feature state, and its labels' values as state left them.
    pub state: TileState,
}

/// A style layer part in a ready tile: its range, in mesh set `set`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ReadyRange {
    pub set: usize,
    pub range: LayerRange,
}

impl ReadyTile {
    fn new(meshes: Meshes<TileMesh>, built: BuiltTile) -> Self {
        Self {
            meshes: vec![meshes],
            layers: built.layers.into_iter().map(|range| ReadyRange { set: 0, range }).collect(),
            symbols: built.symbols,
            data: built.data,
            eval_zoom: built.eval_zoom,
            build: built.build,
            state: built.state,
        }
    }

    /// What it holds: its meshes on the GPU, its data (for queries) and its stateful features' vertices, which the
    /// cache's budget counts alike.
    fn bytes(&self) -> u64 {
        self.meshes.iter().flatten().flatten().map(TileMesh::bytes).sum::<u64>()
            + self.data.as_ref().map_or(0, |d| d.len() as u64)
            + self.state.bytes()
    }

    /// The mesh and index range of `part` of style layer `layer` (its key), if this tile has any of it.
    pub fn part(&self, layer: u32, part: Part) -> Option<(&TileMesh, &LayerRange)> {
        let i = self.layers.binary_search_by_key(&(layer, part), |r| (r.range.layer, r.range.part)).ok()?;
        let ReadyRange { set, range } = &self.layers[i];
        Some((self.meshes[*set][mesh_index(range.kind)].as_ref()?, range))
    }

    /// Puts `built`, a patch uploaded as `meshes`, in place of its layers' buckets (and labels).
    fn apply_patch(&mut self, patch: &Patch, meshes: Meshes<TileMesh>, built: BuiltTile) {
        self.layers.retain(|r| !patch.layers.contains(&r.range.layer));
        let set = self.meshes.len();
        self.meshes.push(meshes);
        self.layers.extend(built.layers.into_iter().map(|range| ReadyRange { set, range }));
        self.layers.sort_by_key(|r| (r.range.layer, r.range.part));
        self.state.apply_patch(&patch.layers, set, built.state);
        self.free_unused_sets();
        if patch.symbols {
            self.state.reset_symbols();
            let old = self.symbols.take();
            let symbols = match (old, built.symbols) {
                (Some(old), Some(new)) => Some(Arc::new(old.replace_layers(&patch.layers, &new))),
                (Some(old), None) => Some(Arc::new(old.replace_layers(&patch.layers, &TileSymbols::default()))),
                (None, new) => new,
            };
            self.symbols = symbols.filter(|s| !s.is_empty());
            // Its labels changed: they're indexed again, keeping the ids of those that stayed.
            self.build = built.build;
        }
    }

    /// Forgets the buckets of the style layers `layers` (removed or hidden at runtime).
    fn drop_layers(&mut self, layers: &[u32]) {
        self.layers.retain(|r| !layers.contains(&r.range.layer));
        self.state.drop_layers(layers);
        self.free_unused_sets();
    }

    /// Frees the mesh sets no range is in any more.
    fn free_unused_sets(&mut self) {
        let mut used = vec![false; self.meshes.len()];
        for range in &self.layers {
            used[range.set] = true;
        }
        if used.iter().all(|&u| u) {
            return;
        }
        let mut moved = vec![0; used.len()];
        let mut kept = Vec::with_capacity(used.len());
        for (i, meshes) in self.meshes.drain(..).enumerate() {
            if used[i] {
                moved[i] = kept.len();
                kept.push(meshes);
            }
        }
        self.meshes = kept;
        for range in &mut self.layers {
            range.set = moved[range.set];
        }
        self.state.move_sets(&used, &moved);
    }
}

enum Slot {
    Loading(LoadHandle),
    Built(BuiltTile),
    Ready(ReadyTile),
    /// There's no data here (HTTP 204/404).
    Empty,
    /// Couldn't be fetched; retry at this time.
    Unavailable {
        retry_at_ns: u64,
    },
    /// Bad data; not retried this session.
    Corrupt,
}

/// A ready tile being rebuilt, whole or only some layers (`layers`: their keys, `None` for the whole tile). The old
/// build keeps drawing until the new one is uploaded, so nothing flashes.
enum Refresh {
    /// Load it (again, after a failure) from this time.
    Wanted {
        retry_at_ns: u64,
        layers: Option<Arc<[u32]>>,
    },
    Loading(LoadHandle, Option<Arc<[u32]>>),
    /// Built, and waiting to go up; then the layers `then` are rebuilt (they were edited after it was started).
    Built(BuiltTile, Option<Arc<[u32]>>),
}

impl Refresh {
    /// A whole rebuild, as soon as possible.
    const WHOLE: Refresh = Refresh::Wanted { retry_at_ns: 0, layers: None };

    /// The layers it rebuilds (`None`: all of them).
    fn layers(&self) -> Option<Arc<[u32]>> {
        match self {
            Refresh::Wanted { layers, .. } | Refresh::Loading(_, layers) => layers.clone(),
            Refresh::Built(built, then) => {
                let built = built.patch.as_ref().map(|p| p.layers.clone());
                if then.is_some() { union(built, then.clone()) } else { built }
            }
        }
    }

    /// This rebuild, redone for an edit of `layers` (`None`: every layer) made while it was on its way.
    fn redo(self, layers: Option<Arc<[u32]>>) -> Refresh {
        match (self, layers) {
            // A build that arrived is still good for the layers not edited: it goes up, then those are rebuilt.
            (Refresh::Built(built, then), Some(layers)) => {
                let then = if then.is_some() { union(then, Some(layers)) } else { Some(layers) };
                Refresh::Built(built, then)
            }
            // One still loading was started with the old build step: it starts again, with these layers too.
            (pending, layers) => {
                if let Refresh::Loading(handle, _) = &pending {
                    handle.cancel();
                }
                Refresh::Wanted { retry_at_ns: 0, layers: union(pending.layers(), layers) }
            }
        }
    }
}

/// The layers of both rebuilds (`None`: every layer).
fn union(a: Option<Arc<[u32]>>, b: Option<Arc<[u32]>>) -> Option<Arc<[u32]>> {
    let (a, b) = (a?, b?);
    let mut layers: Vec<u32> = a.iter().chain(b.iter()).copied().collect();
    layers.sort_unstable();
    layers.dedup();
    Some(layers.into())
}

struct Entry {
    slot: Slot,
    /// Only for [`Slot::Ready`] tiles, and for a patch, [`Slot::Built`] ones waiting to go up.
    refresh: Option<Refresh>,
    /// The ready tile bakes in colours of a palette that's no longer shown.
    palette_stale: bool,
    /// The frame this tile was last wanted, prefetched or drawn in ([`TileSet::frame`]).
    last_used: u64,
    /// Failed attempts in a row (for the retry backoff).
    failures: u32,
}

impl Entry {
    fn new(frame: u64) -> Self {
        Self {
            slot: Slot::Unavailable { retry_at_ns: 0 },
            refresh: None,
            palette_stale: false,
            last_used: frame,
            failures: 0,
        }
    }
}

impl Drop for Entry {
    /// Forgetting a tile stops its loads.
    fn drop(&mut self) {
        if let Slot::Loading(handle) = &self.slot {
            handle.cancel();
        }
        if let Some(Refresh::Loading(handle, _)) = &self.refresh {
            handle.cancel();
        }
    }
}

/// The retry time after `failures` failed loads in a row.
fn retry_at(now_ns: u64, failures: u32) -> u64 {
    now_ns.saturating_add(RETRY_BASE_NS.saturating_mul(1 << failures.saturating_sub(1).min(6)).min(RETRY_MAX_NS))
}

/// Upload limits for one frame, shared by all maps and sources, so tile arrivals never cause a hitch.
#[derive(Clone, Copy, Debug)]
pub(crate) struct UploadBudget {
    pub tiles: u32,
    pub bytes: u64,
}

impl UploadBudget {
    pub fn per_frame() -> Self {
        Self { tiles: 3, bytes: 2 * 1024 * 1024 }
    }
}

/// Puts built tiles' meshes on the GPU, within the frame's budget.
pub(crate) trait Uploader {
    /// Whether the frame's budget is spent.
    fn spent(&self) -> bool;
    /// Uploads a tile's meshes, charging the budget one tile and their bytes.
    fn upload(&mut self, meshes: Meshes<PreparedMesh>) -> Meshes<TileMesh>;
}

/// The engine's uploader.
pub(crate) struct GpuUploader<'a> {
    pub ctx: &'a GpuContext,
    pub arena: &'a mut GeometryArena,
    pub budget: &'a mut UploadBudget,
}

impl Uploader for GpuUploader<'_> {
    fn spent(&self) -> bool {
        self.budget.tiles == 0 || self.budget.bytes == 0
    }

    fn upload(&mut self, meshes: Meshes<PreparedMesh>) -> Meshes<TileMesh> {
        let meshes = meshes.map(|mesh| mesh.map(|prepared| self.arena.upload(self.ctx, prepared)));
        let bytes: u64 = meshes.iter().flatten().map(TileMesh::bytes).sum();
        self.budget.tiles = self.budget.tiles.saturating_sub(1);
        self.budget.bytes = self.budget.bytes.saturating_sub(bytes);
        meshes
    }
}

/// What an update found.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct UpdateResult {
    /// When the next failed tile should be retried.
    pub next_retry_ns: Option<u64>,
    /// Every wanted tile is ready, empty or bad, and built for the view: nothing more will arrive for it.
    pub complete: bool,
    /// Built tiles of the view are waiting for the next frame's upload budget.
    pub waiting_uploads: bool,
}

/// What [`TileSet::update`] loads tiles for.
pub(crate) struct View<'a> {
    pub transform: &'a Transform,
    /// Where the camera will come to rest, while it moves on its own.
    pub predicted: Option<&'a Transform>,
    pub options: &'a TileCoverOptions,
    /// The evaluation zoom of over-zoomed tiles, when the source's paint samples zoom; `None` builds every tile at
    /// its own zoom.
    pub overzoom_eval: Option<u8>,
}

impl View<'_> {
    /// The zoom tile `id` is built for.
    fn eval_zoom(&self, id: TileId) -> u8 {
        match self.overzoom_eval {
            Some(zoom) if id.z >= self.options.max_zoom => zoom.max(id.z),
            _ => id.z,
        }
    }
}

/// Starts loading a tile: its id, evaluation zoom and priority, and the style layers to build (their keys; `None`:
/// the whole tile).
pub(crate) type Load<'a> = dyn FnMut(TileId, u8, i32, Option<Arc<[u32]>>) -> LoadHandle + 'a;

#[derive(Default)]
pub(crate) struct TileSet {
    entries: HashMap<TileId, Entry>,
    /// The last update's frame: its time in ns (or one more than the last frame's, if that's later), so frames
    /// compare across tile sets and [`evict`] can free the least recently used tiles of them all.
    frame: u64,
    /// The tiles covering the view, nearest the centre first.
    wanted: Vec<WrappedTileId>,
    wanted_ids: HashSet<TileId>,
    /// Tiles loaded ahead of need, most useful first.
    prefetch: Vec<WrappedTileId>,
    prefetch_ids: HashSet<TileId>,
    /// Scratch: the tiles covering the predicted view.
    predicted: Vec<WrappedTileId>,
    draw: Vec<WrappedTileId>,
    ready_bytes: u64,
    /// The last update found the view complete.
    complete: bool,
    /// The source's feature state generation now.
    state_generation: u64,
    /// Tiles uploaded since the last [`take_stale_state`](Self::take_stale_state) that were built with an older
    /// feature state.
    stale_state: Vec<TileId>,
}

impl Drop for TileSet {
    fn drop(&mut self) {
        self.clear();
    }
}

impl TileSet {
    /// Cancels every load and forgets every tile.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.wanted.clear();
        self.wanted_ids.clear();
        self.prefetch.clear();
        self.prefetch_ids.clear();
        self.draw.clear();
        self.ready_bytes = 0;
        self.complete = false;
        self.stale_state.clear();
    }

    /// The source's feature state is now at `generation`: tiles built with an older one are listed as they're
    /// uploaded ([`take_stale_state`](Self::take_stale_state)).
    pub fn set_state_generation(&mut self, generation: u64) {
        self.state_generation = generation;
    }

    /// The tiles uploaded since the last call that were built with an older feature state, to bring up to date.
    pub fn take_stale_state(&mut self) -> Vec<TileId> {
        std::mem::take(&mut self.stale_state)
    }

    /// Ready tile `id`.
    pub fn ready_mut(&mut self, id: TileId) -> Option<&mut ReadyTile> {
        match &mut self.entries.get_mut(&id)?.slot {
            Slot::Ready(ready) => Some(ready),
            _ => None,
        }
    }

    /// Every ready tile.
    pub fn ready_tiles_mut(&mut self) -> impl Iterator<Item = &mut ReadyTile> {
        self.entries.values_mut().filter_map(|entry| match &mut entry.slot {
            Slot::Ready(ready) => Some(ready),
            _ => None,
        })
    }

    /// Rebuilds every tile, with the source's new build step: a theme switch changed colours the tiles bake in.
    /// Tiles in view keep drawing until their rebuilds are uploaded; the others are dropped. Loads in flight restart.
    /// The caller also gives the source a new generation, so results of the old build step are ignored.
    pub fn refresh(&mut self) {
        self.rebuild(None, true);
    }

    /// Rebuilds the style layers `layers` (their keys) of every tile, with the source's new build step: a runtime edit
    /// changed what they build. Like [`refresh`](Self::refresh), but tiles only build those layers again (a patch),
    /// and draw their old buckets until the patch is uploaded; and prefetched tiles are patched too (after the view's),
    /// rather than dropped and loaded again whole.
    pub fn rebuild_layers(&mut self, layers: &[u32]) {
        self.rebuild(Some(layers.into()), false);
    }

    /// Forgets the buckets of the style layers `layers` (their keys) in every ready tile: the layers were removed or
    /// hidden. Mesh sets only they used are freed.
    pub fn drop_layers(&mut self, layers: &[u32]) {
        for entry in self.entries.values_mut() {
            if let Slot::Ready(ready) = &mut entry.slot {
                let before = ready.bytes();
                ready.drop_layers(layers);
                self.ready_bytes -= before - ready.bytes();
            }
        }
    }

    /// Has the tiles in view (and for a patch, those prefetched) rebuild `layers` (every layer for `None`) while their
    /// old builds keep drawing, drops the other ready tiles, and restarts loads in flight. `palette`: the colours tiles
    /// bake in are stale too.
    fn rebuild(&mut self, layers: Option<Arc<[u32]>>, palette: bool) {
        let mut shown: HashSet<TileId> = self.wanted.iter().chain(&self.draw).map(|t| t.id).collect();
        if layers.is_some() {
            shown.extend(&self.prefetch_ids);
        }
        let mut freed = 0;
        self.entries.retain(|id, entry| {
            let pending = entry.refresh.take();
            let rebuilds = match &entry.slot {
                Slot::Ready(_) => shown.contains(id),
                // Built, but not uploaded yet: for a patch, it goes up as it is, then takes the patch.
                Slot::Built(_) => layers.is_some(),
                _ => false,
            };
            if rebuilds {
                entry.refresh = Some(match pending {
                    Some(pending) => pending.redo(layers.clone()),
                    None => Refresh::Wanted { retry_at_ns: 0, layers: layers.clone() },
                });
                entry.palette_stale |= palette;
                return true;
            }
            if let Some(Refresh::Loading(handle, _)) = &pending {
                handle.cancel();
            }
            match &entry.slot {
                Slot::Ready(ready) => {
                    freed += ready.bytes();
                    false
                }
                // Loads in flight start again, and so do builds that haven't gone up.
                Slot::Loading(_) | Slot::Built(_) => {
                    let slot = std::mem::replace(&mut entry.slot, Slot::Unavailable { retry_at_ns: 0 });
                    if let Slot::Loading(handle) = slot {
                        handle.cancel();
                    }
                    entry.failures = 0;
                    true
                }
                Slot::Unavailable { .. } | Slot::Empty | Slot::Corrupt => true,
            }
        });
        self.ready_bytes -= freed;
        self.complete = false;
    }

    /// Reloads every tile: the source's data changed (new GeoJSON). Like [`refresh`](Self::refresh), and tiles that
    /// had no data, or bad data, are loaded again too. Tiles in view keep drawing until their replacements are
    /// uploaded.
    pub fn reload(&mut self) {
        self.refresh();
        for entry in self.entries.values_mut() {
            if matches!(entry.slot, Slot::Empty | Slot::Corrupt) {
                entry.slot = Slot::Unavailable { retry_at_ns: 0 };
                entry.failures = 0;
            }
        }
    }

    /// Records the outcome of a load, and returns whether it can change the picture: a tile in view, or a possible
    /// stand-in while the view is incomplete. Results for tiles that were cancelled meanwhile are dropped.
    pub fn loaded(&mut self, id: TileId, loaded: Loaded<BuiltTile>, now_ns: u64) -> bool {
        let shows = self.wanted_ids.contains(&id) || !self.complete;
        let Some(entry) = self.entries.get_mut(&id) else { return false };
        let refreshing = match &entry.refresh {
            Some(Refresh::Loading(_, layers)) => Some(layers.clone()),
            _ => None,
        };
        if refreshing.is_none() && !matches!(entry.slot, Slot::Loading(_)) {
            return false;
        }
        let slot = match loaded {
            Loaded::Data { value, .. } => {
                entry.failures = 0;
                Slot::Built(value)
            }
            Loaded::Empty => {
                entry.failures = 0;
                Slot::Empty
            }
            Loaded::Unavailable(message) => {
                entry.failures += 1;
                let retry_at_ns = retry_at(now_ns, entry.failures);
                log::debug!(
                    "tile {}/{}/{} unavailable ({message}); retrying in {} s",
                    id.z,
                    id.x,
                    id.y,
                    (retry_at_ns - now_ns) / 1_000_000_000
                );
                Slot::Unavailable { retry_at_ns }
            }
            Loaded::Corrupt(message) => {
                log::warn!("tile {}/{}/{} is bad and won't be drawn: {message}", id.z, id.x, id.y);
                Slot::Corrupt
            }
        };
        let Some(layers) = refreshing else {
            entry.slot = slot;
            return shows;
        };
        entry.refresh = match slot {
            Slot::Built(built) => Some(Refresh::Built(built, None)),
            // The old build keeps drawing until a retry succeeds.
            Slot::Unavailable { retry_at_ns } => Some(Refresh::Wanted { retry_at_ns, layers }),
            // The tile has no (readable) data any more.
            gone => {
                if let Slot::Ready(ready) = std::mem::replace(&mut entry.slot, gone) {
                    self.ready_bytes -= ready.bytes();
                }
                None
            }
        };
        shows
    }

    /// Uploads prefetched tiles with what's left of the frame's budget (after every source's
    /// [`update`](Self::update)).
    pub fn upload_prefetched(&mut self, uploader: &mut dyn Uploader) {
        let stale = (self.state_generation, &mut self.stale_state);
        upload_tiles(&self.prefetch, &mut self.entries, &mut self.ready_bytes, stale, uploader);
    }

    /// Works out the tiles for `view`: starts loads and rebuilds through `load`, prefetches, cancels loads that are
    /// no longer wanted, uploads the view's built tiles and rebuilds (nearest first, within the budget), and picks
    /// what to draw ([`draw_list`](Self::draw_list)).
    pub fn update(
        &mut self,
        view: &View<'_>,
        now_ns: u64,
        load: &mut Load<'_>,
        uploader: &mut dyn Uploader,
    ) -> UpdateResult {
        self.frame = (self.frame + 1).max(now_ns);
        let frame = self.frame;
        view.transform.covering_tiles_into(view.options, &mut self.wanted);
        self.wanted_ids.clear();
        self.wanted_ids.extend(self.wanted.iter().map(|w| w.id));
        self.plan_prefetch(view);

        // Loads for tiles neither wanted nor prefetched stop (dropping an entry cancels its loads), and so do built
        // tiles.
        let (wanted, prefetch) = (&self.wanted_ids, &self.prefetch_ids);
        self.entries.retain(|id, entry| match &entry.slot {
            Slot::Loading(_) | Slot::Built(_) => wanted.contains(id) || prefetch.contains(id),
            _ => true,
        });

        // Start what's missing, and rebuilds, nearest first.
        let mut next_retry: Option<u64> = None;
        let mut retry = |at: u64| next_retry = Some(next_retry.map_or(at, |t: u64| t.min(at)));
        for (rank, tile) in self.wanted.iter().enumerate() {
            let priority = VISIBLE_PRIORITY - rank as i32;
            let eval_zoom = view.eval_zoom(tile.id);
            let entry = self.entries.entry(tile.id).or_insert_with(|| Entry::new(frame));
            entry.last_used = frame;
            if let Slot::Unavailable { retry_at_ns } = entry.slot {
                if now_ns >= retry_at_ns {
                    entry.slot = Slot::Loading(load(tile.id, eval_zoom, priority, None));
                } else {
                    retry(retry_at_ns);
                }
            }
            // A ready tile built for another evaluation zoom, or with an old palette baked in, is rebuilt whole.
            if let Slot::Ready(ready) = &entry.slot {
                let rebuild = entry.palette_stale || ready.eval_zoom != eval_zoom;
                match &entry.refresh {
                    None if rebuild => entry.refresh = Some(Refresh::WHOLE),
                    // A patch goes into the build it was made for; the whole rebuild redoes its layers too.
                    Some(pending) if rebuild && pending.layers().is_some() => {
                        if let Some(Refresh::Loading(handle, _)) = &entry.refresh {
                            handle.cancel();
                        }
                        entry.refresh = Some(Refresh::WHOLE);
                    }
                    Some(Refresh::Built(built, _)) if built.eval_zoom != eval_zoom => {
                        entry.refresh = rebuild.then_some(Refresh::WHOLE);
                    }
                    _ => {}
                }
            }
            if let Some(Refresh::Wanted { retry_at_ns, layers }) = &entry.refresh {
                if now_ns >= *retry_at_ns {
                    let layers = layers.clone();
                    // A patch is built for the build it goes into.
                    let eval_zoom = layers.as_ref().and_then(|_| built_eval_zoom(&entry.slot)).unwrap_or(eval_zoom);
                    entry.refresh = Some(Refresh::Loading(load(tile.id, eval_zoom, priority, layers.clone()), layers));
                } else {
                    retry(*retry_at_ns);
                }
            }
        }
        // Then prefetches, below every visible tile, and their layer patches. Failed ones are retried when a frame
        // comes anyway.
        for (rank, tile) in self.prefetch.iter().enumerate() {
            let entry = self.entries.entry(tile.id).or_insert_with(|| Entry::new(frame));
            entry.last_used = frame;
            let priority = -1 - rank as i32;
            if let Slot::Unavailable { retry_at_ns } = entry.slot
                && now_ns >= retry_at_ns
            {
                entry.slot = Slot::Loading(load(tile.id, view.eval_zoom(tile.id), priority, None));
            }
            if let Some(Refresh::Wanted { retry_at_ns, layers: Some(layers) }) = &entry.refresh
                && let Some(eval_zoom) = built_eval_zoom(&entry.slot)
                && now_ns >= *retry_at_ns
            {
                let layers = Some(layers.clone());
                entry.refresh = Some(Refresh::Loading(load(tile.id, eval_zoom, priority, layers.clone()), layers));
            }
        }

        // Tiles that arrived, or just came into view having been prefetched, go up now, so this frame shows them.
        let stale = (self.state_generation, &mut self.stale_state);
        let waiting_uploads = upload_tiles(&self.wanted, &mut self.entries, &mut self.ready_bytes, stale, uploader);
        let complete = self.wanted.iter().all(|tile| {
            self.entries.get(&tile.id).is_some_and(|entry| {
                entry.refresh.is_none() && matches!(entry.slot, Slot::Ready(_) | Slot::Empty | Slot::Corrupt)
            })
        });
        let result = UpdateResult { next_retry_ns: next_retry, complete, waiting_uploads };

        // What to draw: each wanted tile, or its stand-ins.
        let mut draw: Vec<WrappedTileId> = Vec::with_capacity(self.wanted.len());
        let mut seen: HashSet<WrappedTileId> = HashSet::with_capacity(self.wanted.len());
        let is_ready = |entries: &HashMap<TileId, Entry>, id: TileId| {
            matches!(entries.get(&id).map(|e| &e.slot), Some(Slot::Ready(_)))
        };
        let covered = |entries: &HashMap<TileId, Entry>, id: TileId| {
            matches!(entries.get(&id).map(|e| &e.slot), Some(Slot::Ready(_) | Slot::Empty | Slot::Corrupt))
        };
        for &tile in &self.wanted {
            if covered(&self.entries, tile.id) {
                if is_ready(&self.entries, tile.id) && seen.insert(tile) {
                    draw.push(tile);
                }
                continue;
            }
            // Finer tiles already loaded (zooming out) cover their part exactly.
            let mut children_ready = 0;
            if let Some(children) = tile.children() {
                for child in children {
                    if is_ready(&self.entries, child.id) {
                        children_ready += 1;
                        if seen.insert(child) {
                            draw.push(child);
                        }
                    }
                }
            }
            // The nearest ready ancestor fills the rest (zooming in, panning into new areas).
            if children_ready < 4 {
                let mut ancestor = tile;
                for _ in 0..MAX_FALLBACK_LEVELS {
                    let Some(parent) = ancestor.parent() else { break };
                    ancestor = parent;
                    if is_ready(&self.entries, ancestor.id) {
                        if seen.insert(ancestor) {
                            draw.push(ancestor);
                        }
                        break;
                    }
                }
            }
        }
        for tile in &draw {
            if let Some(entry) = self.entries.get_mut(&tile.id) {
                entry.last_used = frame;
            }
        }
        // Tiles waiting for a rebuild only stay while they're in view: out of view, their old colours would show if
        // they came back as stand-ins. Stand-ins don't get rebuilt. Prefetched tiles waiting for a layer patch stay:
        // the patch is less work than loading them again.
        if self.entries.values().any(|e| e.refresh.is_some()) {
            let drawn: HashSet<TileId> = draw.iter().map(|t| t.id).collect();
            let (wanted, prefetch) = (&self.wanted_ids, &self.prefetch_ids);
            let mut freed = 0;
            self.entries.retain(|id, entry| {
                let Some(refresh) = &entry.refresh else { return true };
                if wanted.contains(id) || (prefetch.contains(id) && refresh.layers().is_some()) {
                    return true;
                }
                if !drawn.contains(id) {
                    if let Slot::Ready(ready) = &entry.slot {
                        freed += ready.bytes();
                    }
                    return false;
                }
                if let Some(Refresh::Loading(handle, layers)) = &entry.refresh {
                    handle.cancel();
                    let layers = layers.clone();
                    entry.refresh = Some(Refresh::Wanted { retry_at_ns: 0, layers });
                }
                true
            });
            self.ready_bytes -= freed;
        }
        // Coarsest first: finer tiles get the higher clip ids and win where they overlap.
        draw.sort_unstable_by_key(|t| (t.id.z, t.wrap, t.id.x, t.id.y));
        self.draw = draw;
        self.complete = result.complete;
        result
    }

    /// Picks the tiles to load ahead of need, most useful first: where the camera will come to rest, then the
    /// parents of the view's tiles, one level up at a time and nearest the centre first. That's a third more tiles
    /// (¼ + 1/16 + 1/64), and zooming out shows at once what was on screen.
    fn plan_prefetch(&mut self, view: &View<'_>) {
        self.prefetch.clear();
        self.prefetch_ids.clear();
        let (wanted, prefetch, ids) = (&self.wanted_ids, &mut self.prefetch, &mut self.prefetch_ids);
        let mut add = |tile: WrappedTileId| {
            if !wanted.contains(&tile.id) && ids.insert(tile.id) {
                prefetch.push(tile);
            }
        };
        if let Some(predicted) = view.predicted {
            predicted.covering_tiles_into(view.options, &mut self.predicted);
            self.predicted.iter().copied().for_each(&mut add);
        }
        for levels in 1..=PREFETCH_PARENT_LEVELS {
            for tile in &self.wanted {
                let ancestor = (0..levels).try_fold(*tile, |t, _| t.parent());
                if let Some(ancestor) = ancestor.filter(|a| a.id.z >= view.options.min_zoom) {
                    add(ancestor);
                }
            }
        }
    }

    /// The tiles to draw this frame, coarsest first, with their GPU data.
    pub fn draw_list(&self) -> impl Iterator<Item = (WrappedTileId, &ReadyTile)> {
        self.draw.iter().filter_map(|tile| match &self.entries.get(&tile.id)?.slot {
            Slot::Ready(ready) => Some((*tile, ready)),
            _ => None,
        })
    }

    /// Makes every tile that failed to load due now, its backoff forgotten (the network is back). Returns whether
    /// there were any.
    pub fn retry_now(&mut self) -> bool {
        let mut any = false;
        for entry in self.entries.values_mut() {
            if let Slot::Unavailable { retry_at_ns } = &mut entry.slot {
                *retry_at_ns = 0;
                entry.failures = 0;
                any = true;
            }
            if let Some(Refresh::Wanted { retry_at_ns, .. }) = &mut entry.refresh
                && *retry_at_ns > 0
            {
                *retry_at_ns = 0;
                entry.failures = 0;
                any = true;
            }
        }
        any
    }

    /// What the ready tiles hold, on the GPU and off ([`ReadyTile::bytes`]).
    pub fn ready_bytes(&self) -> u64 {
        self.ready_bytes
    }

    /// Forgets tiles that couldn't be had once they leave the view, and the oldest records of empty and bad tiles
    /// beyond [`MAX_NEGATIVE_ENTRIES`].
    pub fn forget_failed(&mut self) {
        let frame = self.frame;
        // Unavailable tiles that left the view are forgotten (they'll be tried afresh if they come back).
        self.entries.retain(|_, e| !(matches!(e.slot, Slot::Unavailable { .. }) && e.last_used < frame));
        let negative = self.entries.values().filter(|e| matches!(e.slot, Slot::Empty | Slot::Corrupt)).count();
        if negative > MAX_NEGATIVE_ENTRIES {
            let mut old: Vec<(u64, TileId)> = self
                .entries
                .iter()
                .filter(|(_, e)| matches!(e.slot, Slot::Empty | Slot::Corrupt) && e.last_used < frame)
                .map(|(id, e)| (e.last_used, *id))
                .collect();
            old.sort_unstable();
            for (_, id) in old.into_iter().take(negative - MAX_NEGATIVE_ENTRIES) {
                self.entries.remove(&id);
            }
        }
    }
}

/// Frees ready tiles that weren't used in their set's last frame, least recently used first across all `sets`, until
/// at most `max_bytes` of ready tiles remain in all of them, or none is left to free (the tiles of each set's view
/// and prefetch always stay). Returns the bytes freed.
pub(crate) fn evict<'a>(sets: impl IntoIterator<Item = &'a mut TileSet>, max_bytes: u64) -> u64 {
    let mut sets: Vec<&mut TileSet> = sets.into_iter().collect();
    let total: u64 = sets.iter().map(|set| set.ready_bytes).sum();
    if total <= max_bytes {
        return 0;
    }
    let mut candidates: Vec<(u64, usize, TileId, u64)> = Vec::new();
    for (i, set) in sets.iter().enumerate() {
        let frame = set.frame;
        candidates.extend(set.entries.iter().filter(|(_, e)| e.last_used < frame).filter_map(
            |(id, e)| match &e.slot {
                Slot::Ready(ready) => Some((e.last_used, i, *id, ready.bytes())),
                _ => None,
            },
        ));
    }
    candidates.sort_unstable_by_key(|&(last_used, ..)| last_used);
    let mut freed = 0;
    for (_, i, id, bytes) in candidates {
        if total - freed <= max_bytes {
            break;
        }
        sets[i].entries.remove(&id);
        sets[i].ready_bytes -= bytes;
        freed += bytes;
    }
    freed
}

/// Uploads the built tiles and rebuilds among `tiles`, in order, while the budget lasts. Tiles built with a feature
/// state generation older than `stale.0` are listed in `stale.1`. Returns whether any are still waiting.
fn upload_tiles(
    tiles: &[WrappedTileId],
    entries: &mut HashMap<TileId, Entry>,
    ready_bytes: &mut u64,
    stale: (u64, &mut Vec<TileId>),
    uploader: &mut dyn Uploader,
) -> bool {
    let (state_generation, stale) = stale;
    for tile in tiles {
        let Some(entry) = entries.get_mut(&tile.id) else { continue };
        // The tile's build goes up before its patch (one made after a layer edit, while it waited).
        loop {
            let rebuilt = matches!(entry.refresh, Some(Refresh::Built(..)));
            let first = matches!(entry.slot, Slot::Built(_));
            if !rebuilt && !first {
                break;
            }
            if uploader.spent() {
                return true;
            }
            let mut built = if first {
                let Slot::Built(built) = std::mem::replace(&mut entry.slot, Slot::Empty) else { unreachable!() };
                built
            } else {
                let Some(Refresh::Built(built, then)) = entry.refresh.take() else { unreachable!() };
                // A patch leaves the rest of the tile as it was, old palette and all.
                if built.patch.is_none() {
                    entry.palette_stale = false;
                }
                // Layers edited since it was started are built again.
                entry.refresh = then.map(|layers| Refresh::Wanted { retry_at_ns: 0, layers: Some(layers) });
                built
            };
            let meshes = uploader.upload(std::mem::take(&mut *built.meshes));
            if built.state_generation < state_generation && !stale.contains(&tile.id) {
                stale.push(tile.id);
            }
            match (built.patch.clone(), &mut entry.slot) {
                (Some(patch), Slot::Ready(ready)) => {
                    let before = ready.bytes();
                    ready.apply_patch(&patch, meshes, built);
                    *ready_bytes = *ready_bytes - before + ready.bytes();
                }
                // Patches only start for ready (or built) tiles, which stay so while they load.
                (Some(_), _) => {}
                (None, slot) => {
                    let ready = ReadyTile::new(meshes, built);
                    *ready_bytes += ready.bytes();
                    if let Slot::Ready(old) = std::mem::replace(slot, Slot::Ready(ready)) {
                        *ready_bytes -= old.bytes();
                    }
                }
            }
        }
    }
    false
}

/// The evaluation zoom of the tile's build, if it has one (ready, or built and waiting to go up).
fn built_eval_zoom(slot: &Slot) -> Option<u8> {
    match slot {
        Slot::Ready(ready) => Some(ready.eval_zoom),
        Slot::Built(built) => Some(built.eval_zoom),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use level_geo::{Camera, LngLat, Viewport};

    use super::*;

    /// A 1024×768 view of Portland at `zoom`.
    fn transform(zoom: f64) -> Transform {
        Transform::new(Camera::new(LngLat::new(-122.68, 45.52), zoom), Viewport::new(1024.0, 768.0, 1.0))
    }

    /// Uploads up to this many tiles. Tiles in these tests have no meshes, so no GPU is needed.
    struct Budget(u32);

    impl Uploader for Budget {
        fn spent(&self) -> bool {
            self.0 == 0
        }

        fn upload(&mut self, meshes: Meshes<PreparedMesh>) -> Meshes<TileMesh> {
            assert!(meshes.iter().all(Option::is_none));
            self.0 -= 1;
            Default::default()
        }
    }

    type Loads = Vec<(TileId, u8, i32)>;
    /// Loads with the layers they build (`None`: the whole tile).
    type Patches = Vec<(TileId, u8, i32, Option<Arc<[u32]>>)>;

    /// Runs a frame's update at `now_ns` with `budget`, returning the loads it started as (tile, eval zoom, priority,
    /// layers).
    fn frame_patches(
        tiles: &mut TileSet,
        view: &View<'_>,
        now_ns: u64,
        budget: &mut Budget,
    ) -> (UpdateResult, Patches) {
        let mut loads = Vec::new();
        let mut load = |tile, eval, priority, layers| {
            loads.push((tile, eval, priority, layers));
            LoadHandle::detached()
        };
        let result = tiles.update(view, now_ns, &mut load, budget);
        (result, loads)
    }

    /// Runs a frame's update at `now_ns` with `budget`, returning the loads it started as (tile, eval zoom, priority).
    fn frame(tiles: &mut TileSet, view: &View<'_>, now_ns: u64, budget: &mut Budget) -> (UpdateResult, Loads) {
        let (result, loads) = frame_patches(tiles, view, now_ns, budget);
        (result, loads.into_iter().map(|(tile, eval, priority, _)| (tile, eval, priority)).collect())
    }

    /// A frame with an unlimited budget.
    fn update(tiles: &mut TileSet, view: &View<'_>) -> (UpdateResult, Loads) {
        frame(tiles, view, 0, &mut Budget(u32::MAX))
    }

    /// A tile's build, with nothing to draw.
    fn built(eval_zoom: u8) -> Loaded<BuiltTile> {
        built_layers(eval_zoom, &[], None, 0)
    }

    /// A build of style layers `layers` (a fill range each, starting at index `first`), with nothing to draw: the
    /// whole tile, or `patch`.
    fn built_layers(eval_zoom: u8, layers: &[u32], patch: Option<Patch>, first: u32) -> Loaded<BuiltTile> {
        let layers = layers
            .iter()
            .map(|&layer| LayerRange { layer, part: Part::Fill, kind: MeshKind::Fill, indices: first..first + 3 })
            .collect();
        let value = BuiltTile {
            meshes: Box::default(),
            layers,
            symbols: None,
            data: None,
            eval_zoom,
            build: next_build(),
            patch,
            state: TileState::default(),
            state_generation: 0,
        };
        Loaded::Data { value, stale: false }
    }

    /// Each ready tile's layer ranges as (layer, mesh set, first index), by tile.
    fn ranges(tiles: &TileSet) -> HashMap<TileId, Vec<(u32, usize, u32)>> {
        tiles
            .entries
            .iter()
            .filter_map(|(id, entry)| match &entry.slot {
                Slot::Ready(ready) => {
                    let ranges = ready.layers.iter().map(|r| (r.range.layer, r.set, r.range.indices.start)).collect();
                    Some((*id, ranges))
                }
                _ => None,
            })
            .collect()
    }

    /// Delivers a build for every load, at its evaluation zoom. Returns how many deliveries could change the picture.
    fn deliver(tiles: &mut TileSet, loads: &Loads) -> usize {
        loads.iter().filter(|&&(tile, eval, _)| tiles.loaded(tile, built(eval), 0)).count()
    }

    /// The tiles drawn, with the zoom each was built for.
    fn drawn(tiles: &TileSet) -> Vec<(TileId, u8)> {
        tiles.draw_list().map(|(tile, ready)| (tile.id, ready.eval_zoom)).collect()
    }

    fn options() -> TileCoverOptions {
        TileCoverOptions { min_zoom: 0, max_zoom: 14, ..TileCoverOptions::default() }
    }

    #[test]
    fn prefetches_below_the_view_where_the_camera_is_heading_and_parents() {
        let options = TileCoverOptions { min_zoom: 0, max_zoom: 14, ..TileCoverOptions::default() };
        let here = transform(12.3);
        let mut there = transform(12.3);
        there.set_camera(Camera::new(LngLat::new(-122.5, 45.6), 12.3));
        let mut tiles = TileSet::default();
        let view = View { transform: &here, predicted: Some(&there), options: &options, overzoom_eval: None };
        let (result, loads) = update(&mut tiles, &view);
        assert!(!result.complete);

        let visible: Vec<_> = loads.iter().filter(|l| l.2 > 0).collect();
        let prefetched: Vec<_> = loads.iter().filter(|l| l.2 < 0).collect();
        assert_eq!(visible.len(), tiles.wanted.len());
        assert!(visible.iter().all(|l| l.0.z == 12 && l.1 == 12), "visible tiles at the data zoom");
        assert!(visible.windows(2).all(|w| w[0].2 > w[1].2), "nearest first");
        // Where the camera is heading comes first, then parents up to three levels.
        let first_parent = prefetched.iter().position(|l| l.0.z < 12).expect("parents");
        assert!(first_parent > 0 && prefetched[..first_parent].iter().all(|l| l.0.z == 12));
        let parent_levels: HashSet<u8> = prefetched[first_parent..].iter().map(|l| l.0.z).collect();
        assert_eq!(parent_levels, HashSet::from([11, 10, 9]));
        assert!(prefetched.windows(2).all(|w| w[0].2 > w[1].2), "in order of usefulness");
        let wanted: HashSet<TileId> = tiles.wanted.iter().map(|w| w.id).collect();
        assert!(prefetched.iter().all(|l| !wanted.contains(&l.0)), "nothing twice");

        // Loads in flight aren't started again, and prefetches stay loading while they're still useful.
        let (_, again) = update(&mut tiles, &view);
        assert!(again.is_empty(), "{again:?}");
        // Once the camera stops, the destination's loads are dropped, the parents' kept.
        let resting = View { predicted: None, ..view };
        let (_, again) = update(&mut tiles, &resting);
        assert!(again.is_empty());
        let loading = tiles.entries.values().filter(|e| matches!(e.slot, Slot::Loading(_))).count();
        assert_eq!(loading, tiles.wanted.len() + tiles.prefetch.len());
        assert!(tiles.prefetch.iter().all(|t| t.id.z < 12));
    }

    #[test]
    fn overzoomed_tiles_are_built_for_the_zoom_they_show() {
        let options = TileCoverOptions { min_zoom: 0, max_zoom: 14, ..TileCoverOptions::default() };
        let deep = transform(16.4);
        let mut tiles = TileSet::default();
        let view = View { transform: &deep, predicted: None, options: &options, overzoom_eval: Some(16) };
        let (_, loads) = update(&mut tiles, &view);
        let visible: Vec<_> = loads.iter().filter(|l| l.2 > 0).collect();
        assert!(!visible.is_empty() && visible.iter().all(|l| l.0.z == 14 && l.1 == 16), "{visible:?}");
        // Parents are built at their own zoom.
        assert!(loads.iter().filter(|l| l.0.z < 14).all(|l| l.1 == l.0.z));
        // Sources whose paint doesn't sample zoom build at the tile zoom.
        let mut tiles = TileSet::default();
        let (_, loads) = update(&mut tiles, &View { overzoom_eval: None, ..view });
        assert!(loads.iter().all(|l| l.1 == l.0.z));
    }

    #[test]
    fn arrivals_go_up_and_complete_the_view() {
        let options = options();
        let here = transform(12.3);
        let view = View { transform: &here, predicted: None, options: &options, overzoom_eval: None };
        let mut tiles = TileSet::default();
        let (result, loads) = update(&mut tiles, &view);
        assert!(!result.complete && drawn(&tiles).is_empty());
        let visible: Loads = loads.iter().copied().filter(|l| l.2 > 0).collect();
        assert_eq!(deliver(&mut tiles, &visible), visible.len(), "view tiles redraw");

        let (result, again) = update(&mut tiles, &view);
        assert!(again.is_empty());
        assert!(result.complete && !result.waiting_uploads);
        let mut shown: Vec<TileId> = drawn(&tiles).into_iter().map(|d| d.0).collect();
        let mut wanted: Vec<TileId> = visible.iter().map(|l| l.0).collect();
        shown.sort_unstable_by_key(|t| (t.x, t.y));
        wanted.sort_unstable_by_key(|t| (t.x, t.y));
        assert_eq!(shown, wanted);

        // Now the view is complete, prefetched tiles arriving don't redraw: they wait for the next frame.
        let parents: Loads = loads.iter().copied().filter(|l| l.2 < 0).collect();
        assert!(!parents.is_empty());
        assert_eq!(deliver(&mut tiles, &parents), 0);
    }

    #[test]
    fn the_view_uploads_before_prefetches() {
        let options = options();
        let here = transform(12.3);
        let view = View { transform: &here, predicted: None, options: &options, overzoom_eval: None };
        let mut tiles = TileSet::default();
        let (_, loads) = update(&mut tiles, &view);
        // Everything arrives at once; the budget takes two tiles a frame.
        deliver(&mut tiles, &loads);
        let visible = tiles.wanted.len();
        let mut frames = 0;
        loop {
            frames += 1;
            let mut budget = Budget(2);
            let (result, _) = frame(&mut tiles, &view, 0, &mut budget);
            let uploaded_prefetch = tiles
                .prefetch
                .iter()
                .any(|t| matches!(tiles.entries.get(&t.id).map(|e| &e.slot), Some(Slot::Ready(_))));
            // No prefetch goes up before the whole view is.
            assert!(!uploaded_prefetch || result.complete);
            if result.complete {
                assert!(!result.waiting_uploads);
                break;
            }
            assert!(result.waiting_uploads && budget.0 == 0);
            tiles.upload_prefetched(&mut budget);
        }
        assert_eq!(frames, visible.div_ceil(2));
    }

    #[test]
    fn missing_tiles_are_covered_by_stand_ins() {
        let options = options();
        let (near, nearer) = (transform(12.3), transform(13.2));
        let mut tiles = TileSet::default();
        let view = View { transform: &near, predicted: None, options: &options, overzoom_eval: None };
        let (_, loads) = update(&mut tiles, &view);
        deliver(&mut tiles, &loads);
        assert!(update(&mut tiles, &view).0.complete);

        // Zooming in: the z13 tiles are loading, so their z12 parents stand in.
        let closer = View { transform: &nearer, ..view };
        let (result, loads) = update(&mut tiles, &closer);
        assert!(!result.complete && loads.iter().any(|l| l.0.z == 13));
        let shown = drawn(&tiles);
        assert!(!shown.is_empty() && shown.iter().all(|d| d.0.z == 12), "{shown:?}");
        // As they arrive, they replace their parents.
        deliver(&mut tiles, &loads);
        assert!(update(&mut tiles, &closer).0.complete);
        assert!(drawn(&tiles).iter().all(|d| d.0.z == 13));
    }

    #[test]
    fn overzoomed_tiles_are_rebuilt_while_the_old_build_draws() {
        let options = options();
        let (at16, at17) = (transform(16.4), transform(17.2));
        let mut tiles = TileSet::default();
        let view16 = View { transform: &at16, predicted: None, options: &options, overzoom_eval: Some(16) };
        let (_, loads) = update(&mut tiles, &view16);
        deliver(&mut tiles, &loads);
        assert!(update(&mut tiles, &view16).0.complete);
        assert!(drawn(&tiles).iter().all(|d| d.1 == 16));

        // One level deeper: rebuilds at 17 start, and the builds for 16 keep drawing meanwhile.
        let view17 = View { transform: &at17, overzoom_eval: Some(17), ..view16 };
        let (result, loads) = update(&mut tiles, &view17);
        let rebuilds: Loads = loads.iter().copied().filter(|l| l.2 > 0).collect();
        assert!(!result.complete && !rebuilds.is_empty() && rebuilds.iter().all(|l| l.1 == 17));
        assert!(!drawn(&tiles).is_empty() && drawn(&tiles).iter().all(|d| d.1 == 16));
        deliver(&mut tiles, &rebuilds);
        assert!(update(&mut tiles, &view17).0.complete);
        assert!(drawn(&tiles).iter().all(|d| d.1 == 17));

        // Back at 16 before a rebuild for 17 lands: the late build is dropped instead of swapped in and redone.
        let (_, loads) = update(&mut tiles, &view16);
        let rebuilds: Loads = loads.iter().copied().filter(|l| l.2 > 0 && l.1 == 16).collect();
        deliver(&mut tiles, &rebuilds);
        assert!(update(&mut tiles, &view16).0.complete);
        let (_, loads) = update(&mut tiles, &view17);
        let late: Loads = loads.iter().copied().filter(|l| l.2 > 0).collect();
        assert!(!late.is_empty());
        let (_, loads) = update(&mut tiles, &view16);
        assert!(loads.iter().all(|l| l.2 < 0), "the tiles are right for 16 again: no rebuild");
        deliver(&mut tiles, &late);
        let (result, loads) = update(&mut tiles, &view16);
        assert!(result.complete && loads.is_empty());
        assert!(drawn(&tiles).iter().all(|d| d.1 == 16));
    }

    #[test]
    fn theme_refreshes_rebuild_the_view_and_forget_the_rest() {
        let options = options();
        let here = transform(12.3);
        let view = View { transform: &here, predicted: None, options: &options, overzoom_eval: None };
        let mut tiles = TileSet::default();
        let (_, loads) = update(&mut tiles, &view);
        deliver(&mut tiles, &loads);
        update(&mut tiles, &view);
        tiles.upload_prefetched(&mut Budget(u32::MAX));
        let parents = tiles.prefetch.len();
        let ready = |tiles: &TileSet| tiles.entries.values().filter(|e| matches!(e.slot, Slot::Ready(_))).count();
        assert_eq!(ready(&tiles), tiles.wanted.len() + parents);

        tiles.refresh();
        assert_eq!(ready(&tiles), tiles.wanted.len(), "out of view, old colours are dropped");
        let before = drawn(&tiles);
        let (result, loads) = update(&mut tiles, &view);
        assert!(!result.complete);
        assert_eq!(drawn(&tiles), before, "the old builds keep drawing");
        let rebuilds: Loads = loads.iter().copied().filter(|l| l.2 > 0).collect();
        assert_eq!(rebuilds.len(), tiles.wanted.len());
        assert_eq!(deliver(&mut tiles, &rebuilds), rebuilds.len());
        let (result, loads) = update(&mut tiles, &view);
        assert!(result.complete && loads.iter().all(|l| l.2 < 0), "rebuilt once: {loads:?}");
    }

    #[test]
    fn reloads_redo_the_view_including_tiles_that_had_nothing() {
        let options = options();
        let here = transform(12.3);
        let view = View { transform: &here, predicted: None, options: &options, overzoom_eval: None };
        let mut tiles = TileSet::default();
        let (_, loads) = update(&mut tiles, &view);
        let visible: Loads = loads.iter().copied().filter(|l| l.2 > 0).collect();
        // The first tile has no data; the rest do.
        let (empty, _, _) = visible[0];
        assert!(tiles.loaded(empty, Loaded::Empty, 0));
        deliver(&mut tiles, &visible[1..].to_vec());
        assert!(update(&mut tiles, &view).0.complete);
        let before = drawn(&tiles);

        tiles.reload();
        let (result, loads) = update(&mut tiles, &view);
        assert!(!result.complete);
        assert_eq!(drawn(&tiles), before, "the old data keeps drawing");
        let reloads: Loads = loads.iter().copied().filter(|l| l.2 > 0).collect();
        assert_eq!(reloads.len(), visible.len(), "the empty tile is loaded again too");
        assert!(reloads.iter().any(|l| l.0 == empty));
        // The new data has something where there was nothing, and nothing where the last tile was.
        let (gone, _, _) = *visible.last().unwrap();
        for &(tile, eval, _) in &reloads {
            tiles.loaded(tile, if tile == gone { Loaded::Empty } else { built(eval) }, 0);
        }
        let (result, _) = update(&mut tiles, &view);
        assert!(result.complete);
        let shown: HashSet<TileId> = drawn(&tiles).into_iter().map(|d| d.0).collect();
        assert!(shown.contains(&empty) && !shown.contains(&gone));
    }

    #[test]
    fn unavailable_tiles_retry_with_backoff() {
        let options = options();
        let here = transform(12.3);
        let view = View { transform: &here, predicted: None, options: &options, overzoom_eval: None };
        let mut tiles = TileSet::default();
        let (_, loads) = update(&mut tiles, &view);
        let (tile, ..) = loads[0];
        assert!(tiles.loaded(tile, Loaded::Unavailable("offline".into()), 0));
        let (result, loads) = frame(&mut tiles, &view, 10, &mut Budget(9));
        assert!(!loads.iter().any(|l| l.0 == tile));
        assert_eq!(result.next_retry_ns, Some(RETRY_BASE_NS));
        let (_, loads) = frame(&mut tiles, &view, RETRY_BASE_NS, &mut Budget(9));
        assert!(loads.iter().any(|l| l.0 == tile));
        // The second failure waits twice as long.
        assert!(tiles.loaded(tile, Loaded::Unavailable("offline".into()), RETRY_BASE_NS));
        let (result, _) = frame(&mut tiles, &view, RETRY_BASE_NS, &mut Budget(9));
        assert_eq!(result.next_retry_ns, Some(3 * RETRY_BASE_NS));

        // The network's back: it's tried at once, and a failure then waits the first delay again.
        assert!(tiles.retry_now());
        let (result, loads) = frame(&mut tiles, &view, RETRY_BASE_NS + 1, &mut Budget(9));
        assert!(loads.iter().any(|l| l.0 == tile));
        assert_eq!(result.next_retry_ns, None);
        assert!(tiles.loaded(tile, Loaded::Unavailable("offline".into()), RETRY_BASE_NS + 1));
        let (result, _) = frame(&mut tiles, &view, RETRY_BASE_NS + 1, &mut Budget(9));
        assert_eq!(result.next_retry_ns, Some(2 * RETRY_BASE_NS + 1));
    }

    /// A tile set whose view (at z12.3) is ready, every tile with style layers 0, 1 and 2 in mesh set 0.
    fn ready_with_three_layers(view: &View<'_>) -> TileSet {
        let mut tiles = TileSet::default();
        let (_, loads) = update(&mut tiles, view);
        for &(tile, eval, _) in &loads {
            tiles.loaded(tile, built_layers(eval, &[0, 1, 2], None, 0), 0);
        }
        assert!(update(&mut tiles, view).0.complete);
        tiles.upload_prefetched(&mut Budget(u32::MAX));
        tiles
    }

    /// How many mesh sets ready tile `id` has.
    fn sets(tiles: &TileSet, id: TileId) -> usize {
        match &tiles.entries[&id].slot {
            Slot::Ready(ready) => ready.meshes.len(),
            _ => 0,
        }
    }

    #[test]
    fn layer_edits_rebuild_only_those_layers_while_the_old_buckets_draw() {
        let options = options();
        let here = transform(12.3);
        let view = View { transform: &here, predicted: None, options: &options, overzoom_eval: None };
        let mut tiles = ready_with_three_layers(&view);
        let before = drawn(&tiles);
        let visible: Vec<TileId> = tiles.wanted.iter().map(|t| t.id).collect();
        let budget = || Budget(u32::MAX);

        // Layer 1 is edited: the view's tiles build it alone, and draw their old buckets meanwhile.
        tiles.rebuild_layers(&[1]);
        let (result, loads) = frame_patches(&mut tiles, &view, 0, &mut budget());
        assert!(!result.complete);
        assert_eq!(drawn(&tiles), before, "the old buckets keep drawing");
        let patches: Patches = loads.iter().filter(|l| l.2 > 0).cloned().collect();
        assert_eq!(patches.len(), visible.len());
        assert!(patches.iter().all(|l| l.3.as_deref() == Some(&[1][..])), "{patches:?}");
        // Prefetched parents are patched too, after the view.
        let parents: Patches = loads.iter().filter(|l| l.2 < 0).cloned().collect();
        assert_eq!(parents.len(), tiles.prefetch.len());
        assert!(parents.iter().all(|l| l.3.as_deref() == Some(&[1][..])), "{parents:?}");

        for (round, first) in [(0, 100), (1, 200)] {
            if round > 0 {
                tiles.rebuild_layers(&[1]);
                frame_patches(&mut tiles, &view, 0, &mut budget());
            }
            let patch = Patch { layers: Arc::from([1]), symbols: false };
            for &id in &visible {
                assert!(tiles.loaded(id, built_layers(before[0].1, &[1], Some(patch.clone()), first), 0));
            }
            let (result, loads) = frame_patches(&mut tiles, &view, 0, &mut budget());
            assert!(result.complete && loads.iter().all(|l| l.2 < 0), "patched once: {loads:?}");
            let ranges = ranges(&tiles);
            for id in &visible {
                // Layer 1 from the patch; 0 and 2 as they were. The first patch's set went with the second.
                assert_eq!(ranges[id], [(0, 0, 0), (1, 1, first), (2, 0, 0)]);
                assert_eq!(sets(&tiles, *id), 2);
            }
        }

        // Removed: its buckets go, and so does the set only it used.
        tiles.drop_layers(&[1]);
        let ranges = ranges(&tiles);
        for id in &visible {
            assert_eq!(ranges[id], [(0, 0, 0), (2, 0, 0)]);
            assert_eq!(sets(&tiles, *id), 1);
        }
        assert_eq!(drawn(&tiles), before);
    }

    #[test]
    fn layer_edits_add_up_and_whole_rebuilds_take_over() {
        let options = options();
        let here = transform(12.3);
        let view = View { transform: &here, predicted: None, options: &options, overzoom_eval: None };
        let mut tiles = ready_with_three_layers(&view);
        let visible = |loads: &Patches| -> Vec<Option<Arc<[u32]>>> {
            loads.iter().filter(|l| l.2 > 0).map(|l| l.3.clone()).collect()
        };
        tiles.rebuild_layers(&[2]);
        let (_, loads) = frame_patches(&mut tiles, &view, 0, &mut Budget(u32::MAX));
        assert!(visible(&loads).iter().all(|l| l.as_deref() == Some(&[2][..])));
        // Another edit while those load: they start again, with both layers.
        tiles.rebuild_layers(&[0]);
        let (_, loads) = frame_patches(&mut tiles, &view, 0, &mut Budget(u32::MAX));
        let both = visible(&loads);
        assert!(!both.is_empty() && both.iter().all(|l| l.as_deref() == Some(&[0, 2][..])), "{both:?}");
        // Patches that arrived stay good for the layers not edited since: they go up, then only the new edit is built.
        let first = both.len() / 2;
        let wanted: Vec<TileId> = tiles.wanted.iter().map(|t| t.id).collect();
        let patch = Patch { layers: Arc::from([0, 2]), symbols: false };
        for &id in &wanted[..first] {
            assert!(tiles.loaded(id, built_layers(12, &[0, 2], Some(patch.clone()), 100), 0));
        }
        tiles.rebuild_layers(&[1]);
        // (The patches go up in the first frame, and their tiles' loads start in the next.)
        let (_, mut loads) = frame_patches(&mut tiles, &view, 0, &mut Budget(u32::MAX));
        loads.extend(frame_patches(&mut tiles, &view, 0, &mut Budget(u32::MAX)).1);
        for (i, id) in wanted.iter().enumerate() {
            let load: Vec<_> = loads.iter().filter(|l| l.0 == *id).map(|l| l.3.as_deref()).collect();
            let expected: &[u32] = if i < first { &[1] } else { &[0, 1, 2] };
            assert_eq!(load, [Some(expected)], "tile {i}");
        }
        assert!(ranges(&tiles)[&wanted[0]].contains(&(0, 1, 100)), "the patch went up");
        // A theme switch that changes baked colours rebuilds the whole tile, which includes those layers.
        tiles.refresh();
        let (_, loads) = frame_patches(&mut tiles, &view, 0, &mut Budget(u32::MAX));
        let whole = visible(&loads);
        assert!(!whole.is_empty() && whole.iter().all(Option::is_none), "{whole:?}");
        // A layer edit after that doesn't make it a patch again.
        tiles.rebuild_layers(&[1]);
        let (_, loads) = frame_patches(&mut tiles, &view, 0, &mut Budget(u32::MAX));
        let whole = visible(&loads);
        assert!(!whole.is_empty() && whole.iter().all(Option::is_none), "{whole:?}");
    }

    #[test]
    fn tiles_built_before_a_layer_edit_go_up_then_take_their_patch() {
        let options = options();
        let here = transform(12.3);
        let view = View { transform: &here, predicted: None, options: &options, overzoom_eval: None };
        let mut tiles = TileSet::default();
        let (_, loads) = update(&mut tiles, &view);
        let (tile, eval, _) = loads[0];
        // Built, and waiting to go up (the frame's budget is spent) when layer 1 is edited.
        assert!(tiles.loaded(tile, built_layers(eval, &[0, 1, 2], None, 0), 0));
        tiles.rebuild_layers(&[1]);
        let (_, loads) = frame_patches(&mut tiles, &view, 0, &mut Budget(0));
        let again: Patches = loads.into_iter().filter(|l| l.0 == tile).collect();
        assert_eq!(again.len(), 1);
        assert_eq!((again[0].1, again[0].3.as_deref()), (eval, Some(&[1][..])), "only layer 1 is built again");

        let patch = Patch { layers: Arc::from([1]), symbols: false };
        assert!(tiles.loaded(tile, built_layers(eval, &[1], Some(patch), 100), 0));
        // Both go up in one frame: the build, then the patch in place of its layer 1.
        let mut budget = Budget(2);
        frame_patches(&mut tiles, &view, 0, &mut budget);
        assert_eq!(budget.0, 0);
        assert_eq!(ranges(&tiles)[&tile], [(0, 0, 0), (1, 1, 100), (2, 0, 0)]);
        assert!(tiles.entries[&tile].refresh.is_none());
    }

    /// Brings `tiles` to show `view` at `now_ns`, every tile holding `bytes` of data.
    fn settle(tiles: &mut TileSet, view: &View<'_>, now_ns: u64, bytes: usize) {
        let (_, loads) = frame(tiles, view, now_ns, &mut Budget(u32::MAX));
        for &(tile, eval, _) in &loads {
            let Loaded::Data { mut value, stale } = built(eval) else { unreachable!() };
            value.data = Some(vec![0; bytes].into());
            tiles.loaded(tile, Loaded::Data { value, stale }, now_ns);
        }
        let (result, _) = frame(tiles, view, now_ns + 1, &mut Budget(u32::MAX));
        assert!(result.complete);
    }

    /// The bytes of `tiles` its last frame didn't use, which eviction may free.
    fn spare_bytes(tiles: &TileSet) -> u64 {
        tiles
            .entries
            .values()
            .filter(|e| e.last_used < tiles.frame)
            .map(|e| match &e.slot {
                Slot::Ready(ready) => ready.bytes(),
                _ => 0,
            })
            .sum()
    }

    #[test]
    fn eviction_frees_the_oldest_tiles_of_every_set_and_keeps_every_view() {
        let options = options();
        let (portland, seattle, boise) = (transform(12.0), transform_at(-122.33, 47.6), transform_at(-116.2, 43.6));
        let view = |transform| View { transform, predicted: None, options: &options, overzoom_eval: None };
        // Two maps: one looked at Portland, then Boise; the other at Seattle, then Boise, later.
        let (mut old, mut newer) = (TileSet::default(), TileSet::default());
        settle(&mut old, &view(&portland), 1_000, 1000);
        settle(&mut newer, &view(&seattle), 2_000, 1000);
        settle(&mut old, &view(&boise), 3_000, 1000);
        settle(&mut newer, &view(&boise), 4_000, 1000);
        let (old_spare, newer_spare) = (spare_bytes(&old), spare_bytes(&newer));
        assert!(old_spare > 0 && newer_spare > 0);
        let in_view = old.ready_bytes() - old_spare + newer.ready_bytes() - newer_spare;
        let total = old.ready_bytes() + newer.ready_bytes();

        // Within the budget: nothing goes.
        assert_eq!(evict([&mut old, &mut newer], total), 0);
        // Room for all but the old map's spare tiles: exactly those go, though they're in another set.
        assert_eq!(evict([&mut old, &mut newer], total - old_spare), old_spare);
        assert_eq!((spare_bytes(&old), spare_bytes(&newer)), (0, newer_spare));
        // Nothing to spare: the rest goes, but every view stays whole.
        assert_eq!(evict([&mut old, &mut newer], 0), newer_spare);
        assert_eq!(old.ready_bytes() + newer.ready_bytes(), in_view);
        assert!(drawn(&old).len() == old.wanted.len() && drawn(&newer).len() == newer.wanted.len());
    }

    /// A 1024×768 view at zoom 12 of (`lng`, `lat`).
    fn transform_at(lng: f64, lat: f64) -> Transform {
        Transform::new(Camera::new(LngLat::new(lng, lat), 12.0), Viewport::new(1024.0, 768.0, 1.0))
    }
}

//! One map's tiles from one source: which tiles the view wants, which are loading or on the GPU, and what to draw
//! while some are still missing (docs/PLAN.md §4.3).
//!
//! Each frame [`TileSet::update`] takes the tiles covering the view (nearest first), starts loads for missing ones,
//! cancels loads that scrolled away, and picks the tiles to draw: each wanted tile if it's ready, otherwise its ready
//! children and its nearest ready ancestor (up to [`MAX_FALLBACK_LEVELS`] up). The renderer's clip keeps a coarse
//! fallback tile from painting over finer ones, so mixing levels is safe. Nothing flashes to the background: a tile
//! only disappears when something at least as good covers its area, or when it's no longer near the view.

use std::collections::{HashMap, HashSet};

use level_core::bucket::LayerRange;
use level_geo::{TileCoverOptions, TileId, Transform, WrappedTileId};
use level_render::{GeometryArena, GpuContext, PreparedMesh, TileMesh};

use crate::loader::{LoadHandle, Loaded};

/// How far up to look for a ready ancestor to draw in place of a missing tile.
pub(crate) const MAX_FALLBACK_LEVELS: u8 = 4;
/// First retry of an unavailable tile after this long, doubling up to [`RETRY_MAX_NS`].
const RETRY_BASE_NS: u64 = 1_000_000_000;
const RETRY_MAX_NS: u64 = 60_000_000_000;
/// Keep at most this many tiny "nothing here" / "bad tile" records.
const MAX_NEGATIVE_ENTRIES: usize = 2048;

/// A tile built on a worker: its geometry, prepared for upload, and each style layer's index range.
#[derive(Debug)]
pub(crate) struct BuiltTile {
    pub mesh: Option<PreparedMesh>,
    pub layers: Vec<LayerRange>,
}

/// A tile on the GPU.
#[derive(Debug)]
pub(crate) struct ReadyTile {
    pub mesh: Option<TileMesh>,
    /// Sorted by layer.
    pub layers: Vec<LayerRange>,
}

impl ReadyTile {
    fn bytes(&self) -> u64 {
        self.mesh.as_ref().map_or(0, TileMesh::bytes)
    }

    /// The index range of style layer `layer`, if this tile has any of it.
    pub fn layer(&self, layer: u32) -> Option<&LayerRange> {
        self.layers.binary_search_by_key(&layer, |r| r.layer).ok().map(|i| &self.layers[i])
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

/// A ready tile being rebuilt after a theme switch changed colours it bakes in. The old build keeps drawing until
/// the new one is uploaded, so nothing flashes.
enum Refresh {
    /// Load it (again, after a failure) from this time.
    Wanted {
        retry_at_ns: u64,
    },
    Loading(LoadHandle),
    Built(BuiltTile),
}

struct Entry {
    slot: Slot,
    /// Only for [`Slot::Ready`] tiles.
    refresh: Option<Refresh>,
    /// The frame this tile was last wanted or drawn in.
    last_used: u64,
    /// Failed attempts in a row (for the retry backoff).
    failures: u32,
}

impl Drop for Entry {
    /// Forgetting a tile stops its loads.
    fn drop(&mut self) {
        if let Slot::Loading(handle) = &self.slot {
            handle.cancel();
        }
        if let Some(Refresh::Loading(handle)) = &self.refresh {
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

    fn spent(&self) -> bool {
        self.tiles == 0 || self.bytes == 0
    }
}

/// What an update found.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct UpdateResult {
    /// When the next failed tile should be retried.
    pub next_retry_ns: Option<u64>,
    /// Every wanted tile is ready, empty or bad: nothing more will arrive for this view.
    pub complete: bool,
}

#[derive(Default)]
pub(crate) struct TileSet {
    entries: HashMap<TileId, Entry>,
    frame: u64,
    wanted: Vec<WrappedTileId>,
    draw: Vec<WrappedTileId>,
    ready_bytes: u64,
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
        self.draw.clear();
        self.ready_bytes = 0;
    }

    /// Rebuilds every tile, with the source's new build step: a theme switch changed colours the tiles bake in.
    /// Tiles in view keep drawing until their rebuilds are uploaded; the others are dropped. Loads in flight restart.
    /// The caller also gives the source a new generation, so results of the old build step are ignored.
    pub fn refresh(&mut self) {
        let shown: HashSet<TileId> = self.wanted.iter().chain(&self.draw).map(|t| t.id).collect();
        let mut freed = 0;
        self.entries.retain(|id, entry| match &entry.slot {
            Slot::Ready(ready) if !shown.contains(id) => {
                freed += ready.bytes();
                false
            }
            Slot::Ready(_) => {
                if let Some(Refresh::Loading(handle)) = entry.refresh.replace(Refresh::Wanted { retry_at_ns: 0 }) {
                    handle.cancel();
                }
                true
            }
            Slot::Loading(_) | Slot::Built(_) => {
                if let Slot::Loading(handle) = std::mem::replace(&mut entry.slot, Slot::Unavailable { retry_at_ns: 0 })
                {
                    handle.cancel();
                }
                entry.failures = 0;
                true
            }
            Slot::Unavailable { .. } | Slot::Empty | Slot::Corrupt => true,
        });
        self.ready_bytes -= freed;
    }

    /// Records the outcome of a load. Results for tiles that were cancelled meanwhile are dropped.
    pub fn loaded(&mut self, id: TileId, loaded: Loaded<BuiltTile>, now_ns: u64) {
        let Some(entry) = self.entries.get_mut(&id) else { return };
        let refreshing = matches!(entry.refresh, Some(Refresh::Loading(_)));
        if !refreshing && !matches!(entry.slot, Slot::Loading(_)) {
            return;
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
        if !refreshing {
            entry.slot = slot;
            return;
        }
        entry.refresh = match slot {
            Slot::Built(built) => Some(Refresh::Built(built)),
            // The old build keeps drawing until a retry succeeds.
            Slot::Unavailable { retry_at_ns } => Some(Refresh::Wanted { retry_at_ns }),
            // The tile has no (readable) data any more.
            gone => {
                if let Slot::Ready(ready) = std::mem::replace(&mut entry.slot, gone) {
                    self.ready_bytes -= ready.bytes();
                }
                None
            }
        };
    }

    /// Uploads built tiles and rebuilds, most wanted first, within `budget`. Returns whether any are still waiting.
    pub fn upload(&mut self, ctx: &GpuContext, arena: &mut GeometryArena, budget: &mut UploadBudget) -> bool {
        let mut waiting = false;
        for wanted in &self.wanted {
            let Some(entry) = self.entries.get_mut(&wanted.id) else { continue };
            let rebuilt = matches!(entry.refresh, Some(Refresh::Built(_)));
            if !rebuilt && !matches!(entry.slot, Slot::Built(_)) {
                continue;
            }
            if budget.spent() {
                waiting = true;
                break;
            }
            let built = if rebuilt {
                let Some(Refresh::Built(built)) = entry.refresh.take() else { unreachable!() };
                built
            } else {
                let Slot::Built(built) = std::mem::replace(&mut entry.slot, Slot::Empty) else { unreachable!() };
                built
            };
            let mesh = built.mesh.map(|prepared| arena.upload(ctx, prepared));
            let ready = ReadyTile { mesh, layers: built.layers };
            let bytes = ready.bytes();
            if let Slot::Ready(old) = std::mem::replace(&mut entry.slot, Slot::Ready(ready)) {
                self.ready_bytes -= old.bytes();
            }
            self.ready_bytes += bytes;
            budget.tiles -= 1;
            budget.bytes = budget.bytes.saturating_sub(bytes);
        }
        waiting
    }

    /// Works out the tiles for `transform`'s view: starts loads (through `load`, given the tile and its priority),
    /// cancels loads that are no longer wanted, and picks what to draw ([`draw_list`](Self::draw_list)).
    pub fn update(
        &mut self,
        transform: &Transform,
        options: &TileCoverOptions,
        now_ns: u64,
        load: &mut dyn FnMut(TileId, i32) -> LoadHandle,
    ) -> UpdateResult {
        self.frame += 1;
        let frame = self.frame;
        transform.covering_tiles_into(options, &mut self.wanted);
        let wanted: HashSet<TileId> = self.wanted.iter().map(|w| w.id).collect();

        // Loads for tiles that left the view stop (dropping an entry cancels its loads), and built-but-unwanted tiles
        // are dropped.
        self.entries.retain(|id, entry| match &entry.slot {
            Slot::Loading(_) | Slot::Built(_) => wanted.contains(id),
            _ => true,
        });

        // Start what's missing, and rebuilds, nearest first.
        let mut result = UpdateResult { next_retry_ns: None, complete: true };
        let mut next_retry: Option<u64> = None;
        let mut retry = |at: u64| next_retry = Some(next_retry.map_or(at, |t: u64| t.min(at)));
        for (rank, tile) in self.wanted.iter().enumerate() {
            let priority = 1_000_000 - rank as i32;
            let entry = self.entries.entry(tile.id).or_insert_with(|| Entry {
                slot: Slot::Unavailable { retry_at_ns: 0 },
                refresh: None,
                last_used: frame,
                failures: 0,
            });
            entry.last_used = frame;
            if let Slot::Unavailable { retry_at_ns } = entry.slot {
                if now_ns >= retry_at_ns {
                    entry.slot = Slot::Loading(load(tile.id, priority));
                } else {
                    retry(retry_at_ns);
                }
            }
            if let Some(Refresh::Wanted { retry_at_ns }) = entry.refresh {
                if now_ns >= retry_at_ns {
                    entry.refresh = Some(Refresh::Loading(load(tile.id, priority)));
                } else {
                    retry(retry_at_ns);
                }
            }
            if entry.refresh.is_some()
                || matches!(entry.slot, Slot::Loading(_) | Slot::Built(_) | Slot::Unavailable { .. })
            {
                result.complete = false;
            }
        }
        result.next_retry_ns = next_retry;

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
        // they came back as stand-ins. Stand-ins don't get rebuilt.
        if self.entries.values().any(|e| e.refresh.is_some()) {
            let drawn: HashSet<TileId> = draw.iter().map(|t| t.id).collect();
            let mut freed = 0;
            self.entries.retain(|id, entry| {
                if entry.refresh.is_none() || wanted.contains(id) {
                    return true;
                }
                if !drawn.contains(id) {
                    if let Slot::Ready(ready) = &entry.slot {
                        freed += ready.bytes();
                    }
                    return false;
                }
                if let Some(Refresh::Loading(handle)) = &entry.refresh {
                    handle.cancel();
                    entry.refresh = Some(Refresh::Wanted { retry_at_ns: 0 });
                }
                true
            });
            self.ready_bytes -= freed;
        }
        // Coarsest first: finer tiles get the higher clip ids and win where they overlap.
        draw.sort_unstable_by_key(|t| (t.id.z, t.wrap, t.id.x, t.id.y));
        self.draw = draw;
        result
    }

    /// The tiles to draw this frame, coarsest first, with their GPU data.
    pub fn draw_list(&self) -> impl Iterator<Item = (WrappedTileId, &ReadyTile)> {
        self.draw.iter().filter_map(|tile| match &self.entries.get(&tile.id)?.slot {
            Slot::Ready(ready) => Some((*tile, ready)),
            _ => None,
        })
    }

    /// Frees ready tiles that weren't used this frame, least recently used first, until at most `max_bytes` of
    /// geometry remain; and trims the records of empty and bad tiles.
    pub fn evict(&mut self, max_bytes: u64) {
        let frame = self.frame;
        if self.ready_bytes > max_bytes {
            let mut candidates: Vec<(u64, TileId, u64)> = self
                .entries
                .iter()
                .filter(|(_, e)| e.last_used < frame)
                .filter_map(|(id, e)| match &e.slot {
                    Slot::Ready(ready) => Some((e.last_used, *id, ready.bytes())),
                    _ => None,
                })
                .collect();
            candidates.sort_unstable_by_key(|&(last_used, ..)| last_used);
            for (_, id, bytes) in candidates {
                if self.ready_bytes <= max_bytes {
                    break;
                }
                self.entries.remove(&id);
                self.ready_bytes -= bytes;
            }
        }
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

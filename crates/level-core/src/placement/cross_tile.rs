//! Cross-tile symbol ids: the same label gets the same id in every tile that holds it.
//!
//! Placement keeps a label's state (opacity, text variant) by id. Tiles come and go: zooming in replaces a tile with
//! its four children, a parent stands in as a fallback until its children arrive, zooming out goes the other way, and
//! a tile is rebuilt when its evaluation zoom changes. Each time, the "new" tile's labels are mostly labels already on
//! screen, and if they got new ids they would all fade out and in again. So when a tile is added, each of its labels
//! looks for a label already indexed that is the same:
//!
//! - **same key**: the same style layer and the same 64-bit key (the caller hashes what the label shows, such as the
//!   text and icon), and
//! - **same place**: anchors within [`MATCH_DISTANCE_PX`] (4 px) of each other, measured at the **coarser** of the two
//!   tiles' zoom levels (512-px tiles). The coarser tile's anchor is the less precise one, generalised and quantised
//!   for its zoom, so the tolerance is that zoom's pixel: one level apart it is 4 px before zooming in and 8 px after,
//!   still small enough that two distinct labels with the same text (a street name repeated along a street, two cafés
//!   of a chain) keep separate ids. MapLibre GL's index behaves about the same: it rounds anchors to a 2-px grid at the
//!   coarser zoom and accepts neighbouring grid cells.
//!
//! Only tiles that can hold the same label are searched: the tile's ancestors and descendants of the same source in
//! the same world copy, and the tile's own previous version when it is rebuilt. Tiles of the same zoom never share
//! labels (bucket builders keep anchors inside their tile), and world copies are separate maps as far as placement is
//! concerned.
//!
//! One index serves a whole map, whatever its vector sources: tiles are keyed by (source, tile), so two sources can
//! index the same tile, labels only match within their source, and every id comes from the one counter. Placement then
//! sees a single id space.
//!
//! When several indexed labels match, the nearest wins (distance divided by the pair's tolerance), then the lowest id,
//! so the result never depends on the order in which tiles were added or on hash order. An id is **held** by at most
//! one tile per zoom level: once a label at zoom `z` has taken an id, no other label at `z` may take it. That settles
//! odd data deterministically: if the same label is in two tiles of one zoom (an anchor on a tile border, duplicated),
//! the first tile added takes the parent's id and the second gets a fresh one; placement then shows one of them, since
//! their shapes collide.
//!
//! An id is **alive** while any indexed tile holds it and is never handed out again while alive. Ids count up from 1;
//! after `u32::MAX` they wrap, skipping live ids (placement has long forgotten any retired id by then).

use std::collections::BTreeMap;

use level_geo::{TILE_SIZE, TileId, WrappedTileId};
use rustc_hash::FxHashMap;

/// How close two anchors must be to match, in px at the coarser of the two tiles' zoom levels (see the module docs).
pub const MATCH_DISTANCE_PX: f64 = 4.0;

/// One label of a tile, as the index sees it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TileSymbol {
    /// The style layer. Labels of different layers never match.
    pub layer: u32,
    /// What the label shows, hashed by the caller (its text and icon, say). Labels with different keys never match.
    pub key: u64,
    /// The anchor in world coordinates: Web Mercator, 0..1 across the world, y down, in the tile's canonical world
    /// (without the world copy's offset; copies are indexed separately anyway).
    pub anchor: [f64; 2],
}

/// An indexed label: its match key, anchor and id.
#[derive(Clone, Copy, Debug)]
struct Indexed {
    layer: u32,
    key: u64,
    anchor: [f64; 2],
    id: u32,
}

/// An indexed tile.
#[derive(Clone, Debug)]
struct TileEntry {
    /// Ids in the order the tile's symbols were given.
    ids: Vec<u32>,
    /// Labels sorted by (layer, key), for binary search.
    sorted: Vec<Indexed>,
}

impl TileEntry {
    /// The labels with this layer and key.
    fn matching(&self, layer: u32, key: u64) -> &[Indexed] {
        let start = self.sorted.partition_point(|e| (e.layer, e.key) < (layer, key));
        let len = self.sorted[start..].partition_point(|e| (e.layer, e.key) == (layer, key));
        &self.sorted[start..start + len]
    }
}

/// A tile whose labels a new tile's labels may match.
struct Related<'a> {
    entry: &'a TileEntry,
    /// Its zoom level.
    z: u8,
    /// For descendants: its canonical bounds (west, north, east, south); anchors further than the tolerance from them
    /// can't match anything in it.
    bounds: Option<[f64; 4]>,
}

/// Where an indexed tile is kept: its source (the caller's number for it) and the tile.
type TileKey = (u32, WrappedTileId);

/// Gives the same label the same id across tiles, zoom levels and rebuilds, for all of a map's sources (see the module
/// docs).
#[derive(Clone, Debug)]
pub struct CrossTileIndex {
    tiles: BTreeMap<TileKey, TileEntry>,
    /// Live ids, each with a bit per zoom level at which a tile holds it.
    held: FxHashMap<u32, u32>,
    next_id: u32,
}

impl Default for CrossTileIndex {
    fn default() -> Self {
        Self::new()
    }
}

/// The id's bit for zoom `z` in [`CrossTileIndex::held`]. Invalid zooms (past [`TileId::MAX_Z`]) share the last bit.
fn zoom_bit(z: u8) -> u32 {
    1 << z.min(31)
}

/// The match tolerance in world units for labels of tiles at zooms `a` and `b`.
fn tolerance(a: u8, b: u8) -> f64 {
    MATCH_DISTANCE_PX / (TILE_SIZE * f64::from(a.min(b).min(TileId::MAX_Z)).exp2())
}

impl CrossTileIndex {
    /// An empty index.
    pub fn new() -> Self {
        Self::starting_at(1)
    }

    fn starting_at(next_id: u32) -> Self {
        Self { tiles: BTreeMap::new(), held: FxHashMap::default(), next_id }
    }

    /// Indexes a tile of source `source` (any number the caller uses for it) and returns its labels' ids, in the order
    /// given. Each label takes the id of the same label in an indexed ancestor or descendant of the same source (or in
    /// this tile's previous version, when the tile is already indexed: a rebuild), or a fresh id. Indexing a tile
    /// again replaces it; ids only it held and no label took over retire.
    pub fn add_tile(&mut self, source: u32, tile: WrappedTileId, symbols: &[TileSymbol]) -> &[u32] {
        let Self { tiles, held, next_id } = self;
        let z = tile.id.z;
        let bit = zoom_bit(z);

        // A rebuild: the old version's ids are free for its successor (at this zoom) until the end.
        let old = tiles.remove(&(source, tile));
        if let Some(old) = &old {
            for id in &old.ids {
                if let Some(zooms) = held.get_mut(id) {
                    *zooms &= !bit;
                }
            }
        }

        let mut related: Vec<Related<'_>> = Vec::new();
        related.extend(old.as_ref().map(|entry| Related { entry, z, bounds: None }));
        for ancestor_z in 0..z.min(TileId::MAX_Z + 1) {
            let Some(id) = tile.id.ancestor(ancestor_z) else { continue };
            if let Some(entry) = tiles.get(&(source, WrappedTileId::new(tile.wrap, id))) {
                related.push(Related { entry, z: ancestor_z, bounds: None });
            }
        }
        if let Some(child_z) = z.checked_add(1) {
            let first = (source, WrappedTileId::new(tile.wrap, TileId { z: child_z, x: 0, y: 0 }));
            let last = (source, WrappedTileId::new(tile.wrap, TileId { z: u8::MAX, x: u32::MAX, y: u32::MAX }));
            for ((_, descendant), entry) in tiles.range(first..=last) {
                if tile.id.contains(&descendant.id) {
                    let (nw, se) = descendant.id.mercator_bounds();
                    let bounds = Some([nw.x, nw.y, se.x, se.y]);
                    related.push(Related { entry, z: descendant.id.z, bounds });
                }
            }
        }

        let mut ids = Vec::with_capacity(symbols.len());
        for symbol in symbols {
            let [x, y] = symbol.anchor;
            // The best match so far: (distance² / tolerance², id).
            let mut best: Option<(f64, u32)> = None;
            for r in &related {
                let tol = tolerance(z, r.z);
                if let Some([west, north, east, south]) = r.bounds {
                    let near = x >= west - tol && x <= east + tol && y >= north - tol && y <= south + tol;
                    if !near {
                        continue;
                    }
                }
                let tol2 = tol * tol;
                for e in r.entry.matching(symbol.layer, symbol.key) {
                    let d2 = (e.anchor[0] - x).powi(2) + (e.anchor[1] - y).powi(2);
                    // False for a NaN distance: a label without a finite anchor never matches.
                    let within = d2 <= tol2;
                    if !within || held.get(&e.id).is_some_and(|zooms| zooms & bit != 0) {
                        continue;
                    }
                    let score = d2 / tol2;
                    if best.is_none_or(|(s, id)| score < s || (score == s && e.id < id)) {
                        best = Some((score, e.id));
                    }
                }
            }
            let id = match best {
                Some((_, id)) => id,
                None => allocate(next_id, held),
            };
            *held.entry(id).or_insert(0) |= bit;
            ids.push(id);
        }

        if let Some(old) = old {
            for id in old.ids {
                if held.get(&id) == Some(&0) {
                    held.remove(&id);
                }
            }
        }
        let mut sorted: Vec<Indexed> = symbols
            .iter()
            .zip(&ids)
            .map(|(s, &id)| Indexed { layer: s.layer, key: s.key, anchor: s.anchor, id })
            .collect();
        sorted.sort_unstable_by_key(|e| (e.layer, e.key, e.id));
        tiles.insert((source, tile), TileEntry { ids, sorted });
        &tiles[&(source, tile)].ids
    }

    /// Removes a tile of source `source`; ids no other indexed tile holds retire. Returns whether it was indexed.
    pub fn remove_tile(&mut self, source: u32, tile: WrappedTileId) -> bool {
        let Some(entry) = self.tiles.remove(&(source, tile)) else { return false };
        let bit = zoom_bit(tile.id.z);
        for id in entry.ids {
            if let Some(zooms) = self.held.get_mut(&id) {
                *zooms &= !bit;
                if *zooms == 0 {
                    self.held.remove(&id);
                }
            }
        }
        true
    }

    /// The ids of an indexed tile's labels, in the order they were given.
    pub fn ids(&self, source: u32, tile: WrappedTileId) -> Option<&[u32]> {
        self.tiles.get(&(source, tile)).map(|entry| entry.ids.as_slice())
    }

    /// A fresh id for a symbol no tile holds (a marker, the location puck), so that it has placement state like a
    /// label's and no label ever takes its id. It stays alive until [released](Self::release) or [cleared](Self::clear).
    pub fn reserve(&mut self) -> u32 {
        let id = allocate(&mut self.next_id, &self.held);
        // No zoom bit: no tile holds it.
        self.held.insert(id, 0);
        id
    }

    /// Releases an id from [`reserve`](Self::reserve). Returns whether it was reserved.
    pub fn release(&mut self, id: u32) -> bool {
        let reserved = self.held.get(&id) == Some(&0);
        if reserved {
            self.held.remove(&id);
        }
        reserved
    }

    /// Whether an indexed tile holds the id, or it is [reserved](Self::reserve).
    pub fn is_alive(&self, id: u32) -> bool {
        self.held.contains_key(&id)
    }

    /// How many tiles are indexed.
    pub fn tile_count(&self) -> usize {
        self.tiles.len()
    }

    /// How many ids are alive (reserved ones included).
    pub fn id_count(&self) -> usize {
        self.held.len()
    }

    /// Removes every tile and reservation. Ids keep counting up, so ids retired here aren't handed out again soon
    /// (placement may still be fading them out).
    pub fn clear(&mut self) {
        self.tiles.clear();
        self.held.clear();
    }
}

/// The next id that isn't alive (ids are `1..=u32::MAX`, wrapping).
fn allocate(next_id: &mut u32, held: &FxHashMap<u32, u32>) -> u32 {
    loop {
        let id = *next_id;
        *next_id = next_id.checked_add(1).unwrap_or(1);
        if id != 0 && !held.contains_key(&id) {
            return id;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_wrap_around_skipping_live_ones() {
        let mut index = CrossTileIndex::starting_at(u32::MAX - 1);
        let tile = |x| WrappedTileId::new(0, TileId::new(10, x, 0).unwrap());
        let symbol = |key| TileSymbol { layer: 0, key, anchor: [0.0, 0.0] };
        assert_eq!(index.add_tile(0, tile(0), &[symbol(1), symbol(2)]), [u32::MAX - 1, u32::MAX]);
        // Past the last id: back to 1, never 0.
        assert_eq!(index.add_tile(0, tile(1), &[symbol(3)]), [1]);
        assert_eq!(index.add_tile(1, tile(2), &[symbol(4)]), [2]);
        index.remove_tile(1, tile(2));
        // As if the counter had come all the way round again: live ids are skipped, retired ones reused.
        index.next_id = u32::MAX - 1;
        assert_eq!(index.add_tile(0, tile(3), &[symbol(5), symbol(6)]), [2, 3]);
        assert!([u32::MAX - 1, u32::MAX, 1, 2, 3].iter().all(|&id| index.is_alive(id)));
        assert!(!index.is_alive(0) && !index.is_alive(4));
    }

    #[test]
    fn reserved_ids_are_never_given_to_labels() {
        let mut index = CrossTileIndex::starting_at(u32::MAX);
        let tile = |x| WrappedTileId::new(0, TileId::new(10, x, 0).unwrap());
        let symbol = |key| TileSymbol { layer: 0, key, anchor: [0.0, 0.0] };
        let reserved = index.reserve();
        assert_eq!(reserved, u32::MAX);
        assert!(index.is_alive(reserved));
        // Tiles come and go around it.
        assert_eq!(index.add_tile(0, tile(0), &[symbol(1)]), [1]);
        assert!(index.remove_tile(0, tile(0)));
        assert!(index.is_alive(reserved) && !index.is_alive(1));
        // As if the counter had come all the way round: the reserved id is skipped.
        index.next_id = u32::MAX;
        assert_eq!(index.add_tile(0, tile(1), &[symbol(2)]), [1]);
        // Only reserved ids release, once.
        assert!(!index.release(1), "a label's id isn't a reservation");
        assert!(index.release(reserved));
        assert!(!index.release(reserved));
        assert!(!index.is_alive(reserved) && index.is_alive(1));
    }

    #[test]
    fn tolerance_is_a_few_px_at_the_coarser_zoom() {
        let px_at = |z: u8| 1.0 / (TILE_SIZE * f64::from(z).exp2());
        assert_eq!(tolerance(14, 15), 4.0 * px_at(14));
        assert_eq!(tolerance(15, 14), 4.0 * px_at(14));
        assert_eq!(tolerance(12, 12), 4.0 * px_at(12));
        assert!(tolerance(200, 255) > 0.0);
    }
}

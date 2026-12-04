//! Feature state at runtime (`docs/STYLE.md` §12): what the app set, by source and feature, and how tiles show it.
//!
//! The host's calls ([`Map::set_feature_state`](crate::Map::set_feature_state)) go to the GPU thread, which keeps each
//! source's states ([`SourceStates`]). Tiles are built with the states of the moment (`level_core::state`), and list
//! the features whose paint reads state, with a copy of their vertices ([`TileState`]). When a feature's state
//! changes, its paint is worked out again in every ready tile that has it and written over its vertices, fading over
//! the layer's transition ([`restyle`], [`advance`]); its labels' values likewise, on the CPU. A tile built while the
//! state changed is brought up to date as it's uploaded. No tile is rebuilt.

use std::collections::BTreeMap;
use std::sync::Arc;

use level_core::bucket::{BuildSpec, LayerBuildKind, MeshKind, TileBuckets};
use level_core::state::{FeaturePaint, FeatureState, StateFeature, StateTable, with_tile_features};
use level_core::symbol::SymbolFeatureValues;
use level_geo::{CubicBezier, Easing};
use level_render::{GeometryArena, GpuContext, TileMesh};
use level_style::StateAccess;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::tiles::{ReadyTile, mesh_index};

/// A feature's state as the host set it: keys and JSON values.
pub type StateJson = serde_json::Map<String, serde_json::Value>;

/// One source's feature states, on the GPU thread.
#[derive(Clone, Debug, Default)]
pub(crate) struct SourceStates {
    /// What expressions read. Shared with the workers building the source's tiles.
    pub table: Arc<StateTable>,
    /// As the host set it, for queries.
    pub json: FxHashMap<u64, StateJson>,
    /// Bumped by every change, so tiles built before one are told apart.
    pub generation: u64,
}

impl SourceStates {
    /// Sets feature `key`'s state to `state` (it has none when that's empty).
    pub fn set(&mut self, key: u64, state: StateJson) {
        let table = Arc::make_mut(&mut self.table);
        if state.is_empty() {
            table.remove(&key);
            self.json.remove(&key);
        } else {
            table.insert(key, to_state(&state));
            self.json.insert(key, state);
        }
        self.generation += 1;
    }
}

/// A state as expressions read it.
fn to_state(json: &StateJson) -> FeatureState {
    json.iter().map(|(key, value)| (key.clone(), level_style::Value::from(value))).collect()
}

/// A tile's features whose paint reads feature state, and its labels' values as state changes left them.
#[derive(Debug, Default)]
pub(crate) struct TileState {
    /// Sorted by key.
    pub features: Vec<StatefulFeature>,
    /// Its labels' per-feature values as shown, once a state change touched them; until then, the tile's own.
    pub symbol_values: Option<Vec<SymbolFeatureValues>>,
    symbol_fades: Vec<SymbolFade>,
}

/// A feature of a layer whose paint reads feature state, in one of a tile's mesh sets.
#[derive(Debug)]
pub(crate) struct StatefulFeature {
    /// The mesh set its vertices are in.
    pub set: usize,
    pub feature: StateFeature,
    /// Its vertices, as on the GPU.
    pub vertices: Box<[u8]>,
    fade: Option<Fade<FeaturePaint>>,
}

/// A change fading in.
#[derive(Clone, Debug)]
struct Fade<T> {
    from: T,
    to: T,
    start_ns: u64,
    duration_ns: u64,
}

impl<T> Fade<T> {
    /// The eased progress at `now_ns`, 0–1.
    fn progress(&self, now_ns: u64) -> f32 {
        if self.duration_ns == 0 {
            return 1.0;
        }
        let t = (now_ns.saturating_sub(self.start_ns) as f64 / self.duration_ns as f64).min(1.0);
        // Ease in and out, like every other style transition: bezier(0.42, 0, 0.58, 1).
        Easing::CubicBezier(CubicBezier::new(0.42, 0.0, 0.58, 1.0)).ease(t) as f32
    }
}

/// A label value set fading in.
#[derive(Clone, Debug)]
struct SymbolFade {
    /// Which ([`TileSymbols::values`](level_core::symbol::TileSymbols::values)).
    index: u32,
    fade: Fade<SymbolFeatureValues>,
}

/// What a new target did to what a feature shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Retarget {
    /// It already shows it, or is fading to it.
    Unchanged,
    /// It shows it now.
    Snapped,
    /// It fades to it.
    Fading,
}

/// Points a shown value at `target`, fading over `duration_ns` from `shown` (snapping when that's 0). `fade` is its
/// fade in progress, if any.
fn retarget<T: Clone + PartialEq>(
    shown: &T,
    fade: &mut Option<Fade<T>>,
    target: T,
    duration_ns: u64,
    now_ns: u64,
) -> Retarget {
    if fade.as_ref().map_or(shown, |fade| &fade.to) == &target {
        return Retarget::Unchanged;
    }
    if duration_ns == 0 || shown == &target {
        *fade = None;
        return Retarget::Snapped;
    }
    *fade = Some(Fade { from: shown.clone(), to: target, start_ns: now_ns, duration_ns });
    Retarget::Fading
}

impl TileState {
    /// What a tile build lists ([`TileBuckets::state`], taken out of `buckets`), with copies of the features'
    /// vertices: in mesh set 0.
    pub fn built(buckets: &mut TileBuckets) -> Self {
        let features = std::mem::take(&mut buckets.state)
            .into_iter()
            .map(|feature| {
                let range = feature.vertices.start as usize..feature.vertices.end as usize;
                let vertices: &[u8] = match feature.kind {
                    MeshKind::FillPaint => bytemuck::cast_slice(&buckets.fill_paint.vertices[range]),
                    MeshKind::LinePaint => bytemuck::cast_slice(&buckets.line_paint.vertices[range]),
                    MeshKind::CirclePaint => bytemuck::cast_slice(&buckets.circle_paint.vertices[range]),
                    MeshKind::Fill | MeshKind::Line | MeshKind::Circle => &[],
                };
                StatefulFeature { set: 0, vertices: vertices.into(), feature, fade: None }
            })
            .collect();
        Self { features, symbol_values: None, symbol_fades: Vec::new() }
    }

    /// Memory its vertex copies take.
    pub fn bytes(&self) -> u64 {
        self.features.iter().map(|f| f.vertices.len() as u64).sum()
    }

    /// Whether something is fading.
    pub fn is_fading(&self) -> bool {
        !self.symbol_fades.is_empty() || self.features.iter().any(|f| f.fade.is_some())
    }

    /// Takes in a patch's features (`patch`, of the style layers `layers`, in mesh set `set`) in place of those
    /// layers' own.
    pub fn apply_patch(&mut self, layers: &[u32], set: usize, patch: TileState) {
        self.features.retain(|f| !layers.contains(&f.feature.layer));
        self.features.extend(patch.features.into_iter().map(|f| StatefulFeature { set, ..f }));
        self.features.sort_by_key(|f| f.feature.key);
    }

    /// Forgets the features of the style layers `layers`.
    pub fn drop_layers(&mut self, layers: &[u32]) {
        self.features.retain(|f| !layers.contains(&f.feature.layer));
    }

    /// The tile's mesh sets were renumbered: set `i` is now `moved[i]`, if `used[i]`.
    pub fn move_sets(&mut self, used: &[bool], moved: &[usize]) {
        self.features.retain(|f| used.get(f.set).copied().unwrap_or(false));
        for f in &mut self.features {
            f.set = moved[f.set];
        }
    }

    /// The tile's labels changed: their values are the new labels' own.
    pub fn reset_symbols(&mut self) {
        self.symbol_values = None;
        self.symbol_fades.clear();
    }
}

/// Writes features' vertices to the GPU.
pub(crate) trait VertexWriter {
    /// Overwrites `mesh`'s vertices from `first` on with `bytes`.
    fn write(&mut self, mesh: &TileMesh, first: u32, bytes: &[u8]);
}

/// The engine's writer.
pub(crate) struct GpuVertexWriter<'a> {
    pub ctx: &'a GpuContext,
    pub arena: &'a GeometryArena,
}

impl VertexWriter for GpuVertexWriter<'_> {
    fn write(&mut self, mesh: &TileMesh, first: u32, bytes: &[u8]) {
        self.arena.write_vertices(self.ctx, mesh, first, bytes);
    }
}

/// What [`restyle`] works with.
pub(crate) struct Restyle<'a> {
    /// What the source's tiles build.
    pub spec: &'a BuildSpec,
    /// The source's feature states.
    pub states: &'a StateTable,
    /// The transition of the style layer with this key, ns.
    pub transition_ns: &'a dyn Fn(u32) -> u64,
    pub now_ns: u64,
    /// Changes fade (`false` snaps: a tile that has just arrived shows the state at once).
    pub animate: bool,
}

/// Brings what `tile` shows of the features with a key in `keys` (every one when `None`) to their state now: the paint
/// of their fills, lines and circles, and their labels' values. Returns whether something started fading.
pub(crate) fn restyle(
    tile: &mut ReadyTile,
    keys: Option<&FxHashSet<u64>>,
    cx: &Restyle<'_>,
    writer: &mut dyn VertexWriter,
) -> bool {
    let Some(data) = tile.data.clone() else { return false };
    let zoom = f64::from(tile.eval_zoom);
    let wanted = |key: u64| keys.is_none_or(|keys| keys.contains(&key));
    let layer = |key: u32| cx.spec.layers.iter().find(|layer| layer.layer == key);
    let state = |key: u64| cx.states.get(&key).map(|s| s as &dyn StateAccess);
    let duration = |key: u32| if cx.animate { (cx.transition_ns)(key) } else { 0 };
    let mut fading = false;

    // Fills, lines and circles: new paint for each feature, reading each tile layer once.
    let mut jobs: BTreeMap<&str, Vec<(u32, usize)>> = BTreeMap::new();
    for (entry, f) in tile.state.features.iter().enumerate() {
        if wanted(f.feature.key)
            && let Some(build) = layer(f.feature.layer)
        {
            jobs.entry(build.source_layer.as_str()).or_default().push((f.feature.feature, entry));
        }
    }
    let mut targets: Vec<(usize, FeaturePaint)> = Vec::new();
    for (source_layer, mut list) in jobs {
        list.sort_unstable();
        let mut indices: Vec<u32> = list.iter().map(|&(index, _)| index).collect();
        indices.dedup();
        let features = &tile.state.features;
        let mut next = 0;
        with_tile_features(&data, source_layer, &indices, |index, access| {
            while next < list.len() && list[next].0 < index {
                next += 1;
            }
            while next < list.len() && list[next].0 == index {
                let entry = list[next].1;
                let f = &features[entry].feature;
                let paint = layer(f.layer)
                    .and_then(|build| build.feature_paint(f.part, access, state(f.key), zoom, &cx.spec.palette));
                if let Some(paint) = paint {
                    targets.push((entry, paint));
                }
                next += 1;
            }
        });
    }
    for (entry, target) in targets {
        let f = &mut tile.state.features[entry];
        let Some(shown) = FeaturePaint::read(f.feature.kind, &f.vertices) else { continue };
        match retarget(&shown, &mut f.fade, target, duration(f.feature.layer), cx.now_ns) {
            Retarget::Unchanged => {}
            Retarget::Fading => fading = true,
            Retarget::Snapped => {
                target.write(&mut f.vertices);
                if let Some(mesh) = tile.meshes.get(f.set).and_then(|set| set[mesh_index(f.feature.kind)].as_ref()) {
                    writer.write(mesh, f.feature.vertices.start, &f.vertices);
                }
            }
        }
    }

    // Labels: one value set per feature, which its anchors share.
    let Some(symbols) = tile.symbols.clone() else { return fading };
    let mut jobs: BTreeMap<&str, Vec<(u32, u32, u32, u64)>> = BTreeMap::new();
    for symbol in &symbols.symbols {
        if let (Some(key), Some(values)) = (symbol.id, symbol.values)
            && wanted(key)
            && let Some(build) = layer(symbol.layer)
        {
            jobs.entry(build.source_layer.as_str()).or_default().push((symbol.feature, values, symbol.layer, key));
        }
    }
    let mut targets: Vec<(u32, u32, SymbolFeatureValues)> = Vec::new();
    for (source_layer, mut list) in jobs {
        list.sort_unstable();
        list.dedup();
        let mut indices: Vec<u32> = list.iter().map(|&(index, ..)| index).collect();
        indices.dedup();
        let mut next = 0;
        with_tile_features(&data, source_layer, &indices, |index, access| {
            while next < list.len() && list[next].0 < index {
                next += 1;
            }
            while next < list.len() && list[next].0 == index {
                let (_, values, layer_key, key) = list[next];
                if let Some(LayerBuildKind::Symbol(build)) = layer(layer_key).map(|l| &l.kind)
                    && let Some(new) = build.feature_values(access, state(key), zoom, &cx.spec.palette)
                {
                    targets.push((values, layer_key, new));
                }
                next += 1;
            }
        });
    }
    if targets.is_empty() {
        return fading;
    }
    let state = &mut tile.state;
    let shown = state.symbol_values.get_or_insert_with(|| symbols.values.clone());
    for (index, layer_key, target) in targets {
        let Some(value) = shown.get_mut(index as usize) else { continue };
        let at = state.symbol_fades.iter().position(|f| f.index == index);
        let mut fade = at.map(|i| state.symbol_fades.swap_remove(i).fade);
        match retarget(value, &mut fade, target.clone(), duration(layer_key), cx.now_ns) {
            Retarget::Snapped => *value = target,
            Retarget::Fading => fading = true,
            Retarget::Unchanged => {}
        }
        if let Some(fade) = fade {
            state.symbol_fades.push(SymbolFade { index, fade });
        }
    }
    fading
}

/// Moves `tile`'s fades on to `now_ns`. Returns whether any is still going.
pub(crate) fn advance(tile: &mut ReadyTile, now_ns: u64, writer: &mut dyn VertexWriter) -> bool {
    let mut going = false;
    for f in &mut tile.state.features {
        let Some(fade) = &f.fade else { continue };
        let t = fade.progress(now_ns);
        fade.from.lerp(&fade.to, t).write(&mut f.vertices);
        if t >= 1.0 {
            f.fade = None;
        } else {
            going = true;
        }
        if let Some(mesh) = tile.meshes.get(f.set).and_then(|set| set[mesh_index(f.feature.kind)].as_ref()) {
            writer.write(mesh, f.feature.vertices.start, &f.vertices);
        }
    }
    let state = &mut tile.state;
    if let Some(shown) = &mut state.symbol_values {
        state.symbol_fades.retain(|SymbolFade { index, fade }| {
            let t = fade.progress(now_ns);
            if let Some(value) = shown.get_mut(*index as usize) {
                *value = fade.from.lerp(&fade.to, t);
            }
            t < 1.0
        });
        going |= !state.symbol_fades.is_empty();
    }
    going
}

#[cfg(test)]
mod tests;

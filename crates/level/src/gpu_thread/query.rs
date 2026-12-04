//! Rendered-feature queries on the GPU thread, where the drawn tiles and placed labels are (see [`crate::query`]).

use std::cmp::Reverse;

use level_core::bucket::EXTENT;
use level_core::query::{QueryArea, QueryContext, QueryHit, QueryLayer, query_tile, tile_feature};
use level_geo::{DVec2, MercatorPoint, Transform, WrappedTileId};
use level_style::Layer;
use level_text::IconAtlas;
use rustc_hash::FxHashMap;

use super::{MapState, SourceState};
use crate::query::{QueryRegion, RenderedFeature};
use crate::style::CompiledSource;
use crate::symbols::{DrawnTile, FrameInput, FrameMarkers};

/// How far from a tap still counts as on a feature, logical px: a finger's slop, for thin lines and small labels.
pub(super) const TAP_RADIUS_PX: f64 = 8.0;

/// A screen box, logical px: `[min_x, min_y, max_x, max_y]`.
pub(super) type ScreenRect = [f64; 4];

/// The box around nothing, which [`grow`] widens.
const NO_RECT: ScreenRect = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];

/// The features `state` draws now in `region`, of the layers `wanted` picks: topmost layer first, each feature once
/// per layer. `icons` is the icon atlas, which placed icons are measured with.
pub(super) fn query(
    state: &MapState,
    icons: &IconAtlas,
    region: &QueryRegion,
    now_ns: u64,
    wanted: &dyn Fn(&Layer) -> bool,
) -> Vec<RenderedFeature> {
    query_drawn(state, icons, region, now_ns, wanted).into_iter().map(|(feature, _)| feature).collect()
}

/// [`query`], with where each feature is drawn: around all of it (a fill or a line may reach past the region and the
/// view), or around its shown text and icon.
pub(super) fn query_drawn(
    state: &MapState,
    icons: &IconAtlas,
    region: &QueryRegion,
    now_ns: u64,
    wanted: &dyn Fn(&Layer) -> bool,
) -> Vec<(RenderedFeature, ScreenRect)> {
    let Some(style) = &state.style else { return Vec::new() };
    let document = style.style.document();
    let zoom = state.transform.camera().zoom;
    let shown = |layer: &Layer| layer.visible && layer.minzoom <= zoom && zoom < layer.maxzoom && wanted(layer);
    let mut found: Vec<(u32, RenderedFeature, ScreenRect)> = Vec::new();

    // Fills, lines and circles, in the tiles drawn now.
    let mut hits: Vec<QueryHit> = Vec::new();
    for (compiled, source) in style.sources.iter().zip(&state.sources) {
        let layers: Vec<QueryLayer<'_>> = (0u32..)
            .zip(document.layers())
            .filter(|(_, layer)| layer.source.as_deref() == Some(compiled.id.as_str()) && shown(layer))
            .filter_map(|(index, layer)| QueryLayer::from_style_layer(index, layer))
            .collect();
        if layers.is_empty() {
            continue;
        }
        for (tile, ready) in source.tiles.draw_list() {
            let Some(data) = &ready.data else { continue };
            let Some((area, units_per_px)) = tile_area(&state.transform, tile, region) else { continue };
            let cx =
                QueryContext { filter_zoom: f64::from(ready.eval_zoom), zoom, units_per_px, palette: &state.palette };
            hits.clear();
            if let Err(e) = query_tile(data, &layers, &area, &cx, &mut hits) {
                log::debug!("query: tile {tile:?} can't be read: {e}");
                continue;
            }
            for hit in hits.drain(..) {
                let Some(layer) = document.layers().get(hit.layer as usize) else { continue };
                let rect = screen_rect(&state.transform, tile, hit.bounds);
                let feature = rendered(state, layer, compiled, source, hit.id, hit.geometry, hit.properties);
                found.push((hit.layer, feature, rect));
            }
        }
    }

    // Labels and icons, where they're placed and shown.
    if document.layers().iter().any(|layer| matches!(layer.kind, level_style::LayerKind::Symbol(_)) && shown(layer)) {
        let tiles: Vec<DrawnTile<'_>> = state
            .sources
            .iter()
            .enumerate()
            .flat_map(|(source, s)| {
                s.tiles.draw_list().filter_map(move |(tile, ready)| DrawnTile::new(source as u32, tile, ready))
            })
            .collect();
        let input = FrameInput {
            transform: &state.transform,
            style,
            palette: &state.palette,
            tiles,
            icons,
            now_ns,
            moving: state.animating || state.gesture_active,
            loading: false,
            markers: FrameMarkers { list: &state.markers, generation: state.marker_generation },
            puck: state.puck.as_ref(),
        };
        for hit in state.symbols.hits(&input, region) {
            let Some(layer) = document.layers().get(hit.layer as usize) else { continue };
            let (Some(compiled), Some(source)) =
                (style.sources.get(hit.source as usize), state.sources.get(hit.source as usize))
            else {
                continue;
            };
            if !shown(layer) {
                continue;
            }
            let Some((_, ready)) =
                source.tiles.draw_list().find(|(tile, ready)| *tile == hit.tile && ready.build == hit.build)
            else {
                continue;
            };
            let Some(data) = &ready.data else { continue };
            let source_layer = layer.source_layer.as_deref().unwrap_or_default();
            let Some((id, geometry, properties)) = tile_feature(data, source_layer, hit.feature) else { continue };
            found.push((hit.layer, rendered(state, layer, compiled, source, id, geometry, properties), hit.rect));
        }
    }

    // Topmost layer first, keeping each layer's order. A feature with an id comes once per layer, around all its
    // parts: neighbouring tiles both have what crosses their edge, and a tile and its fallback parent may both be
    // drawn.
    found.sort_by_key(|(layer, ..)| Reverse(*layer));
    let mut seen: FxHashMap<(u32, String), usize> = FxHashMap::default();
    let mut out: Vec<(RenderedFeature, ScreenRect)> = Vec::with_capacity(found.len());
    for (layer, feature, rect) in found {
        if let Some(id) = &feature.id {
            match seen.entry((layer, id.to_string())) {
                std::collections::hash_map::Entry::Occupied(at) => {
                    let (_, union) = &mut out[*at.get()];
                    grow(union, rect);
                    continue;
                }
                std::collections::hash_map::Entry::Vacant(slot) => {
                    slot.insert(out.len());
                }
            }
        }
        out.push((feature, rect));
    }
    out
}

/// Widens `rect` to take in `other`.
fn grow(rect: &mut ScreenRect, other: ScreenRect) {
    *rect = [rect[0].min(other[0]), rect[1].min(other[1]), rect[2].max(other[2]), rect[3].max(other[3])];
}

/// Where `bounds` (`[min_x, min_y, max_x, max_y]` in `tile`'s units) are on screen: around their corners in front of
/// the camera ([`NO_RECT`] if none is).
fn screen_rect(transform: &Transform, tile: WrappedTileId, [x0, y0, x1, y1]: [f64; 4]) -> ScreenRect {
    let origin = tile.mercator_origin();
    let unit = tile.id.mercator_size() / f64::from(EXTENT);
    let mut rect = NO_RECT;
    for [x, y] in [[x0, y0], [x1, y0], [x0, y1], [x1, y1]] {
        let corner = MercatorPoint::new(origin.x + x * unit, origin.y + y * unit);
        if let Some(p) = transform.mercator_to_screen_checked(corner) {
            grow(&mut rect, [p.x, p.y, p.x, p.y]);
        }
    }
    rect
}

/// A hit as the API reports it, with its state in `map`. A GeoJSON source's features carry their data's ids; tiles
/// have number keys for them.
fn rendered(
    map: &MapState,
    layer: &Layer,
    compiled: &CompiledSource,
    source: &SourceState,
    id: Option<u64>,
    geometry: level_style::GeometryType,
    properties: serde_json::Map<String, serde_json::Value>,
) -> RenderedFeature {
    let index = source.geojson.as_ref().and_then(|geojson| geojson.index());
    let states = map.feature_states.get(&compiled.id);
    let state = id.and_then(|key| states?.json.get(&key)).cloned().unwrap_or_default();
    let id = id.map(|key| match index {
        Some(index) => index.feature_id(key).to_json(),
        None => serde_json::Value::from(key),
    });
    RenderedFeature {
        layer: layer.id.clone(),
        source: compiled.id.clone(),
        source_layer: layer.source_layer.clone(),
        id,
        geometry,
        properties,
        state,
    }
}

/// `region` on `tile`, in its units, and how many of them a logical px is there. `None` if the region misses the tile;
/// a point is only on the tile it's in (its neighbours have what crosses their edge too).
fn tile_area(transform: &Transform, tile: WrappedTileId, region: &QueryRegion) -> Option<(QueryArea, f64)> {
    let origin = tile.mercator_origin();
    let size = tile.id.mercator_size();
    let extent = f64::from(EXTENT);
    let to_tile = |p: DVec2| {
        let m = transform.screen_to_mercator(p)?;
        Some([(m.x - origin.x) / size * extent, (m.y - origin.y) / size * extent])
    };
    // Tile units a px, across and down (they differ with pitch): their mean.
    let units_per_px = |p: DVec2| {
        let (a, b, c) = (to_tile(p)?, to_tile(p + DVec2::X)?, to_tile(p + DVec2::Y)?);
        let d = |u: [f64; 2], v: [f64; 2]| (u[0] - v[0]).hypot(u[1] - v[1]);
        Some((d(a, b) + d(a, c)) / 2.0)
    };
    match *region {
        QueryRegion::Point { position, radius } => {
            let center = to_tile(position)?;
            if !((0.0..extent).contains(&center[0]) && (0.0..extent).contains(&center[1])) {
                return None;
            }
            let units = units_per_px(position)?;
            Some((QueryArea::Point { center, radius: radius * units }, units))
        }
        QueryRegion::Box { min, max } => {
            let corners = [min, DVec2::new(max.x, min.y), max, DVec2::new(min.x, max.y)];
            let corners: Vec<[f64; 2]> = corners.into_iter().map(to_tile).collect::<Option<_>>()?;
            let (lo, hi) = corners.iter().fold(([f64::MAX; 2], [f64::MIN; 2]), |(lo, hi), p| {
                ([lo[0].min(p[0]), lo[1].min(p[1])], [hi[0].max(p[0]), hi[1].max(p[1])])
            });
            if hi[0] < 0.0 || hi[1] < 0.0 || lo[0] > extent || lo[1] > extent {
                return None;
            }
            let units = units_per_px((min + max) / 2.0)?;
            Some((QueryArea::Polygon(corners), units))
        }
    }
}

//! Markers in label placement and in the frame (see [`crate::markers`]).
//!
//! Markers come before every label. First they settle among themselves: those with a [collision
//! priority](crate::Marker::collision) are tried by priority (then `z_index`, then age), and one that overlaps a marker
//! already kept is hidden. Then every marker still shown that [blocks labels](crate::Marker::blocks_labels) goes into
//! the label pass as an obstacle placed whatever it overlaps, so labels keep clear of it and a label never hides a
//! marker. Hidden colliding markers fade out and back in like labels (their placement state is kept under an id
//! reserved in the cross-tile index); markers that don't collide are shown at once.

use std::sync::Arc;

use level_core::placement::{Candidate, CollisionBox, CollisionGrid, CrossTileIndex, Placement};
use level_geo::{DVec2, Transform};
use level_render::{AtlasPage, QuadInstance};
use level_text::{IconAtlas, IconEntry, IconKind};
use rustc_hash::{FxHashMap, FxHashSet};

use super::{Output, color_bytes};
use crate::markers::{Marker, MarkerContent, MarkerId};

/// Where marker quads sort among the frame's quads: above every label.
const MARKER_ORDER: u64 = 1 << 63;

/// The map's markers for a frame.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct FrameMarkers<'a> {
    /// Every marker, by id.
    pub list: &'a [(MarkerId, Arc<Marker>)],
    /// The list's generations (`Markers::generation`): what changed since the last frame.
    pub generation: (u64, u64),
}

/// What changed in the markers since the last frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Change {
    None,
    /// Only positions: labels are placed around them again at the next pass.
    Moved,
    /// Markers came, went or changed shape: labels are placed around them again at once.
    Reshaped,
}

/// Where an icon marker was drawn, for taps.
#[derive(Clone, Copy, Debug)]
struct Hit {
    id: MarkerId,
    /// Its box before rotation, logical px.
    bounds: [f64; 4],
    /// What it turns around, and by how much (radians clockwise).
    pivot: DVec2,
    angle: f64,
}

/// A map's markers in placement and drawing.
#[derive(Default)]
pub(super) struct MarkerState {
    /// Placement ids reserved in the cross-tile index, by marker.
    ids: FxHashMap<MarkerId, u32>,
    generation: (u64, u64),
    /// Colliding markers that lost to one of higher priority in the last pass.
    hidden: FxHashSet<MarkerId>,
    /// Scratch for markers against markers.
    grid: CollisionGrid,
    /// Where the clickable icon markers were drawn in the last frame, bottom first.
    hits: Vec<Hit>,
}

impl MarkerState {
    /// Brings the reserved ids in line with `markers`, and says what changed.
    pub fn sync(&mut self, index: &mut CrossTileIndex, markers: &FrameMarkers<'_>) -> Change {
        if markers.generation == self.generation {
            return Change::None;
        }
        let reshaped = markers.generation.1 != self.generation.1;
        self.generation = markers.generation;
        if reshaped {
            let alive: FxHashSet<MarkerId> = markers.list.iter().map(|(id, _)| *id).collect();
            self.ids.retain(|id, reserved| {
                let keep = alive.contains(id);
                if !keep {
                    index.release(*reserved);
                }
                keep
            });
            for (id, _) in markers.list {
                self.ids.entry(*id).or_insert_with(|| index.reserve());
            }
            self.hidden.retain(|id| alive.contains(id));
            return Change::Reshaped;
        }
        Change::Moved
    }

    /// The markers as label obstacles for a pass at `transform`, highest priority first, after settling colliding
    /// markers among themselves in `area` (the placement area, px). Candidates are ordered: markers that don't
    /// collide (by id), then colliding ones by priority.
    pub fn candidates(
        &mut self,
        transform: &Transform,
        icons: &IconAtlas,
        markers: &FrameMarkers<'_>,
        area: [f64; 4],
    ) -> Vec<Candidate<'static>> {
        let mut order: Vec<(&MarkerId, &Arc<Marker>)> = markers.list.iter().map(|(id, m)| (id, m)).collect();
        order.sort_by(|(a_id, a), (b_id, b)| {
            let key = |m: &Marker| (m.collision.is_some(), m.collision.map_or(0.0, |p| -p));
            let (ka, kb) = (key(a), key(b));
            ka.0.cmp(&kb.0).then(ka.1.total_cmp(&kb.1)).then(b.z_index.cmp(&a.z_index)).then(a_id.cmp(b_id))
        });
        let [x0, y0, x1, y1] = area.map(|v| v as f32);
        self.grid.reset(CollisionBox::new([x0, y0], [x1, y1]));
        self.hidden.clear();
        let mut candidates = Vec::new();
        for (id, marker) in order {
            let Some(&placement_id) = self.ids.get(id) else { continue };
            let Some(shape) = shape(marker, transform, icons) else { continue };
            if marker.collision.is_some() {
                if self.grid.hits_box(&shape) {
                    self.hidden.insert(*id);
                    continue;
                }
                self.grid.insert_box(&shape);
            }
            if marker.blocks_labels || marker.collision.is_some() {
                let mut candidate = Candidate::new(placement_id).with_icon(shape);
                candidate.allow_overlap = true;
                candidate.obstacle = true;
                candidates.push(candidate);
            }
        }
        candidates
    }

    /// What labels keep clear of with `transform` (a camera ahead, see `MapSymbols::look_ahead`): the markers the
    /// last pass kept.
    pub fn obstacles<'m>(
        &'m self,
        transform: &'m Transform,
        icons: &'m IconAtlas,
        markers: &FrameMarkers<'m>,
    ) -> impl Iterator<Item = CollisionBox> + 'm {
        markers
            .list
            .iter()
            .filter(|(id, m)| (m.blocks_labels || m.collision.is_some()) && !self.hidden.contains(id))
            .filter_map(move |(_, m)| shape(m, transform, icons))
    }

    /// How opaque marker `id` is at `now_ns`, 0–1: its own opacity, times its fade if it collides.
    fn opacity(&self, id: MarkerId, marker: &Marker, placement: &Placement, now_ns: u64) -> f32 {
        if !marker.visible {
            return 0.0;
        }
        let fade = match (marker.collision, self.ids.get(&id)) {
            (Some(_), Some(&placement_id)) => placement.opacity(placement_id, now_ns).icon,
            (Some(_), None) => 0.0,
            (None, _) => 1.0,
        };
        (marker.opacity * fade).clamp(0.0, 1.0)
    }

    /// The fades of the colliding markers at `now_ns`, for view markers' layout.
    pub fn fades(&self, markers: &FrameMarkers<'_>, placement: &Placement, now_ns: u64) -> Vec<(MarkerId, f32)> {
        markers
            .list
            .iter()
            .filter(|(_, m)| m.collision.is_some())
            .map(|(id, m)| {
                let fade = self.ids.get(id).map_or(0.0, |&p| placement.opacity(p, now_ns).icon);
                (*id, if m.visible { fade } else { 0.0 })
            })
            .collect()
    }

    /// Draws the icon markers above every label, bottom first (by `z_index`, then age).
    pub fn draw(
        &mut self,
        out: &mut Output<'_>,
        transform: &Transform,
        icons: &IconAtlas,
        markers: &FrameMarkers<'_>,
        placement: &Placement,
        now_ns: u64,
    ) {
        self.hits.clear();
        let mut order: Vec<&(MarkerId, Arc<Marker>)> =
            markers.list.iter().filter(|(_, m)| matches!(m.content, MarkerContent::Icon { .. })).collect();
        order.sort_by_key(|(id, m)| (m.z_index, *id));
        for (rank, (id, marker)) in order.into_iter().enumerate() {
            let MarkerContent::Icon { name, scale, color } = &marker.content else { continue };
            let Some(entry) = icons.find(name).and_then(|icon| icons.get(icon)) else { continue };
            let alpha = self.opacity(*id, marker, placement, now_ns);
            if alpha <= 0.0 {
                continue;
            }
            let size = icon_size(&entry, *scale);
            let Some((bounds, pivot)) = marker.screen_box(transform, size) else { continue };
            let angle = marker.screen_angle(transform);
            let center =
                rotate_around(DVec2::new((bounds[0] + bounds[2]) / 2.0, (bounds[1] + bounds[3]) / 2.0), pivot, angle);
            let (page, tint) = match entry.kind {
                IconKind::Sdf => (AtlasPage::SdfIcon(entry.page), color_bytes(*color, alpha)),
                IconKind::Color => (AtlasPage::ColorIcon(entry.page), color_bytes([1.0; 4], alpha)),
            };
            out.sorted.push((
                MARKER_ORDER + rank as u64,
                page,
                QuadInstance {
                    center: [center.x as f32, center.y as f32],
                    rect: entry.rect,
                    angle: QuadInstance::encode_angle(angle as f32),
                    scale: QuadInstance::encode_scale(scale.max(0.0) / entry.texels_per_dp),
                    color: tint,
                    ..QuadInstance::default()
                },
            ));
            if marker.clickable {
                self.hits.push(Hit { id: *id, bounds, pivot, angle });
            }
        }
    }

    /// The topmost clickable icon marker drawn at `position` (logical px) in the last frame.
    pub fn hit(&self, position: DVec2) -> Option<MarkerId> {
        self.hits.iter().rev().find_map(|hit| {
            // Into the marker's own frame: turn the point back around the pivot.
            let p = rotate_around(position, hit.pivot, -hit.angle);
            let [left, top, right, bottom] = hit.bounds;
            (p.x >= left && p.x <= right && p.y >= top && p.y <= bottom).then_some(hit.id)
        })
    }
}

/// Where a visible marker collides with `transform`: the bounds of its box as turned, or `None` when it's hidden,
/// behind the camera or an icon that isn't registered.
fn shape(marker: &Marker, transform: &Transform, icons: &IconAtlas) -> Option<CollisionBox> {
    if !marker.visible {
        return None;
    }
    let size = content_size(marker, icons)?;
    let (bounds, pivot) = marker.screen_box(transform, size)?;
    let [x0, y0, x1, y1] = rotated_bounds(bounds, pivot, marker.screen_angle(transform));
    Some(CollisionBox::new([x0 as f32, y0 as f32], [x1 as f32, y1 as f32]))
}

/// The size of a marker's content in logical px, or `None` for an icon that isn't registered.
fn content_size(marker: &Marker, icons: &IconAtlas) -> Option<[f64; 2]> {
    match &marker.content {
        MarkerContent::Icon { name, scale, .. } => {
            icons.find(name).and_then(|icon| icons.get(icon)).map(|entry| icon_size(&entry, *scale))
        }
        MarkerContent::View { size } => Some(size.map(|v| f64::from(v.max(0.0)))),
    }
}

/// An icon's own size, scaled.
fn icon_size(entry: &IconEntry, scale: f32) -> [f64; 2] {
    let scale = f64::from(scale.max(0.0));
    entry.size_dp.map(|v| f64::from(v) * scale)
}

/// `point` turned by `angle` (radians clockwise, y down) around `pivot`.
fn rotate_around(point: DVec2, pivot: DVec2, angle: f64) -> DVec2 {
    if angle == 0.0 {
        return point;
    }
    let (sin, cos) = angle.sin_cos();
    let d = point - pivot;
    pivot + DVec2::new(d.x * cos - d.y * sin, d.x * sin + d.y * cos)
}

/// The axis-aligned bounds of `bounds` turned by `angle` around `pivot`.
fn rotated_bounds(bounds: [f64; 4], pivot: DVec2, angle: f64) -> [f64; 4] {
    if angle == 0.0 {
        return bounds;
    }
    let corners =
        [[0, 1], [2, 1], [2, 3], [0, 3]].map(|[x, y]| rotate_around(DVec2::new(bounds[x], bounds[y]), pivot, angle));
    let (mut min, mut max) = (corners[0], corners[0]);
    for c in &corners[1..] {
        min = min.min(*c);
        max = max.max(*c);
    }
    [min.x, min.y, max.x, max.y]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotation_is_clockwise_on_screen() {
        let p = rotate_around(DVec2::new(10.0, 0.0), DVec2::ZERO, std::f64::consts::FRAC_PI_2);
        assert!((p - DVec2::new(0.0, 10.0)).length() < 1e-12, "east turns to south (y down): {p}");
        let b = rotated_bounds([0.0, 0.0, 20.0, 10.0], DVec2::new(10.0, 5.0), std::f64::consts::FRAC_PI_2);
        for (got, want) in b.iter().zip([5.0, -5.0, 15.0, 15.0]) {
            assert!((got - want).abs() < 1e-9, "{b:?}");
        }
    }
}

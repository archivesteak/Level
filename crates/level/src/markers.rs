//! Markers: the app's own points on a map (`docs/PLAN.md` §4.13).
//!
//! A marker is an [icon](MarkerContent::Icon) the engine draws in the map's frame, or a [view](MarkerContent::View)
//! the app draws itself (a composable, a SwiftUI or UIKit view) that the engine places: the host asks where view
//! markers are for the frame it lays out ([`Map::marker_layout`](crate::Map::marker_layout)), with the same camera the
//! map draws that frame with.
//!
//! Markers take part in label placement ahead of every label. One that [blocks labels](Marker::blocks_labels) is an
//! obstacle labels keep clear of; one with a [collision priority](Marker::collision) also hides (fading out) where it
//! would overlap a colliding marker of higher priority, which declutters crowded markers. Taps on
//! [clickable](Marker::clickable) icon markers are reported as [`Event::MarkerClick`](crate::Event::MarkerClick); view
//! markers take their own touches.

use std::collections::BTreeMap;
use std::sync::Arc;

use level_geo::{DVec2, LngLat, Transform};
use level_text::IconAtlas;

/// Identifies a marker on its map.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct MarkerId(pub u64);

/// What a marker shows.
#[derive(Clone, Debug, PartialEq)]
pub enum MarkerContent {
    /// An icon registered with the engine ([`Engine::add_icon`](crate::Engine::add_icon) and friends): any bitmap,
    /// SVG, vector paths, or an app view rendered to an image. Until an icon of that name is registered the marker
    /// isn't drawn (and takes no room).
    Icon {
        /// The icon's name.
        name: Arc<str>,
        /// Multiplies the icon's own size.
        scale: f32,
        /// Tints an SDF icon (sRGB 0–1, straight alpha); colour icons show as they are.
        color: [f32; 4],
    },
    /// A view the app draws, `size` logical px (dp, pt): the engine only places it.
    View {
        /// Its size, for anchoring and collisions.
        size: [f32; 2],
    },
}

impl MarkerContent {
    /// The icon `name` at its own size, untinted.
    pub fn icon(name: &str) -> Self {
        Self::Icon { name: name.into(), scale: 1.0, color: [0.0, 0.0, 0.0, 1.0] }
    }

    /// An app view of `width` × `height` logical px.
    pub fn view(width: f32, height: f32) -> Self {
        Self::View { size: [width, height] }
    }
}

/// A marker: see the module docs.
#[derive(Clone, Debug, PartialEq)]
pub struct Marker {
    /// Where it is.
    pub position: LngLat,
    /// What it shows.
    pub content: MarkerContent,
    /// Which point of the content sits on the position, as fractions of its size from the top-left: `[0.5, 0.5]` (the
    /// default) is the centre, `[0.5, 1.0]` the bottom centre (a pin's tip).
    pub anchor: [f32; 2],
    /// Logical px added on screen after anchoring, y down.
    pub offset: [f32; 2],
    /// Degrees clockwise, around the position.
    pub rotation: f32,
    /// The rotation is from the map's north (the marker turns with the map, like a heading arrow) rather than from
    /// the top of the screen.
    pub rotate_with_map: bool,
    /// Drawing order among markers: higher on top; equal ones in the order they were added.
    pub z_index: i32,
    /// 0–1.
    pub opacity: f32,
    /// Hidden markers take no room and get no taps.
    pub visible: bool,
    /// Labels keep clear of it (on by default). A marker with a [`collision`](Self::collision) priority always does.
    pub blocks_labels: bool,
    /// With a priority, the marker hides where it would overlap a marker of higher priority that also has one (ties:
    /// the higher `z_index`, then the one added first).
    pub collision: Option<f32>,
    /// Taps on it are reported as [`Event::MarkerClick`](crate::Event::MarkerClick) (icon markers; views take their own
    /// touches).
    pub clickable: bool,
}

impl Marker {
    /// A visible, clickable marker showing `content` centred on `position`, blocking labels, without collisions.
    pub fn new(position: LngLat, content: MarkerContent) -> Self {
        Self {
            position,
            content,
            anchor: [0.5, 0.5],
            offset: [0.0, 0.0],
            rotation: 0.0,
            rotate_with_map: false,
            z_index: 0,
            opacity: 1.0,
            visible: true,
            blocks_labels: true,
            collision: None,
            clickable: true,
        }
    }

    /// The marker's box on screen, `[left, top, right, bottom]` in logical px, for content of `size`, before rotation,
    /// with the point it turns around (on the position). `None` when the position is behind the camera.
    pub(crate) fn screen_box(&self, transform: &Transform, size: [f64; 2]) -> Option<([f64; 4], DVec2)> {
        let at = transform.project_checked(self.position)?;
        let left = at.x + f64::from(self.offset[0]) - f64::from(self.anchor[0]) * size[0];
        let top = at.y + f64::from(self.offset[1]) - f64::from(self.anchor[1]) * size[1];
        Some(([left, top, left + size[0], top + size[1]], at))
    }

    /// The rotation on screen, radians clockwise.
    pub(crate) fn screen_angle(&self, transform: &Transform) -> f64 {
        let bearing = if self.rotate_with_map { transform.camera().bearing } else { 0.0 };
        (f64::from(self.rotation) - bearing).to_radians()
    }

    /// The content's size in logical px, or `None` for an icon that isn't registered.
    pub(crate) fn size(&self, icons: &IconAtlas) -> Option<[f64; 2]> {
        match &self.content {
            MarkerContent::Icon { name, scale, .. } => {
                let entry = icons.find(name).and_then(|icon| icons.get(icon))?;
                let scale = f64::from(scale.max(0.0));
                Some(entry.size_dp.map(|v| f64::from(v) * scale))
            }
            MarkerContent::View { size } => Some(size.map(|v| f64::from(v.max(0.0)))),
        }
    }
}

/// `point` turned by `angle` (radians clockwise, y down) around `pivot`.
pub(crate) fn rotate_around(point: DVec2, pivot: DVec2, angle: f64) -> DVec2 {
    if angle == 0.0 {
        return point;
    }
    let (sin, cos) = angle.sin_cos();
    let d = point - pivot;
    pivot + DVec2::new(d.x * cos - d.y * sin, d.x * sin + d.y * cos)
}

/// Where a marker is: for a frame ([`Map::marker_layout`](crate::Map::marker_layout)), or now
/// ([`Map::marker_place`](crate::Map::marker_place)).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MarkerPlace {
    /// The marker.
    pub id: MarkerId,
    /// The content's top-left corner, logical px from the map's top-left, before rotation.
    pub x: f32,
    /// See [`x`](Self::x).
    pub y: f32,
    /// The content's size, logical px.
    pub width: f32,
    /// See [`width`](Self::width).
    pub height: f32,
    /// Degrees clockwise on screen, around the marker's position (which is at `x + anchor.x × width − offset.x`,
    /// `y + anchor.y × height − offset.y`).
    pub rotation: f32,
    /// 0–1: the marker's opacity, times its fade when collisions hide it. 0 when it's hidden or behind the camera.
    pub opacity: f32,
}

/// A map's markers, shared by its handle and the GPU thread (in [`Control`](crate::control::Control)).
#[derive(Clone, Debug, Default)]
pub(crate) struct Markers {
    list: BTreeMap<MarkerId, Arc<Marker>>,
    next_id: u64,
    /// Counts changes, so the GPU thread copies the list only when it changed.
    generation: u64,
    /// Counts changes other than moves (a marker added, removed, resized, restyled): those place labels again at once;
    /// moves wait for the next placement pass.
    shape_generation: u64,
    /// Fades from collisions, by marker, as of the last frame (1 for markers that don't collide).
    fades: BTreeMap<MarkerId, f32>,
}

impl Markers {
    pub(crate) fn add(&mut self, marker: Marker) -> MarkerId {
        self.next_id += 1;
        let id = MarkerId(self.next_id);
        self.list.insert(id, Arc::new(marker));
        self.generation += 1;
        self.shape_generation += 1;
        id
    }

    pub(crate) fn update(&mut self, id: MarkerId, marker: Marker) -> bool {
        let Some(slot) = self.list.get_mut(&id) else { return false };
        if **slot == marker {
            return true;
        }
        let moved_only = Marker { position: slot.position, ..marker.clone() } == **slot;
        *slot = Arc::new(marker);
        self.generation += 1;
        if !moved_only {
            self.shape_generation += 1;
        }
        true
    }

    pub(crate) fn remove(&mut self, id: MarkerId) -> bool {
        let removed = self.list.remove(&id).is_some();
        if removed {
            self.fades.remove(&id);
            self.generation += 1;
            self.shape_generation += 1;
        }
        removed
    }

    pub(crate) fn get(&self, id: MarkerId) -> Option<&Marker> {
        self.list.get(&id).map(|m| &**m)
    }

    pub(crate) fn generation(&self) -> (u64, u64) {
        (self.generation, self.shape_generation)
    }

    /// Every marker, by id (the order they were added).
    pub(crate) fn list(&self) -> impl Iterator<Item = (MarkerId, &Arc<Marker>)> {
        self.list.iter().map(|(id, m)| (*id, m))
    }

    pub(crate) fn set_fades(&mut self, fades: impl IntoIterator<Item = (MarkerId, f32)>) {
        self.fades.clear();
        self.fades.extend(fades);
    }

    /// Where the view markers are with `transform`: every one (hidden ones with opacity 0), in drawing order (bottom
    /// first).
    pub(crate) fn layout(&self, transform: &Transform, out: &mut Vec<MarkerPlace>) {
        out.clear();
        let mut views: Vec<(&MarkerId, &Arc<Marker>)> =
            self.list.iter().filter(|(_, m)| matches!(m.content, MarkerContent::View { .. })).collect();
        views.sort_by_key(|(id, m)| (m.z_index, **id));
        for (&id, marker) in views {
            let MarkerContent::View { size } = marker.content else { continue };
            let size = size.map(|v| f64::from(v.max(0.0)));
            let place = self.place_with(id, marker, transform, size).unwrap_or(MarkerPlace {
                id,
                x: 0.0,
                y: 0.0,
                width: size[0] as f32,
                height: size[1] as f32,
                rotation: 0.0,
                opacity: 0.0,
            });
            out.push(place);
        }
    }

    /// Where marker `id` is with `transform`, if it's shown: visible, in front of the camera, not faded out by
    /// collisions, and (an icon marker) with its icon registered.
    pub(crate) fn place(&self, id: MarkerId, transform: &Transform, icons: &IconAtlas) -> Option<MarkerPlace> {
        let marker = self.list.get(&id)?;
        self.place_with(id, marker, transform, marker.size(icons)?).filter(|place| place.opacity > 0.0)
    }

    fn place_with(&self, id: MarkerId, marker: &Marker, transform: &Transform, size: [f64; 2]) -> Option<MarkerPlace> {
        if !marker.visible {
            return None;
        }
        let ([left, top, ..], _) = marker.screen_box(transform, size)?;
        let fade = self.fades.get(&id).copied().unwrap_or(1.0);
        Some(MarkerPlace {
            id,
            x: left as f32,
            y: top as f32,
            width: size[0] as f32,
            height: size[1] as f32,
            rotation: marker.screen_angle(transform).to_degrees() as f32,
            opacity: (marker.opacity * fade).clamp(0.0, 1.0),
        })
    }

    /// The markers shown at `point` (logical px) with `transform`, topmost first: view markers (which the host draws
    /// over the map) above icon markers, and each by `z_index`, then newest first.
    pub(crate) fn at(&self, point: DVec2, transform: &Transform, icons: &IconAtlas) -> Vec<MarkerId> {
        let mut hits: Vec<(bool, i32, MarkerId)> = Vec::new();
        for (&id, marker) in &self.list {
            let Some((p, [width, height])) = self.local(id, marker, point, transform, icons) else { continue };
            if (0.0..=width).contains(&p.x) && (0.0..=height).contains(&p.y) {
                hits.push((matches!(marker.content, MarkerContent::View { .. }), marker.z_index, id));
            }
        }
        hits.sort_by(|a, b| b.cmp(a));
        hits.into_iter().map(|(_, _, id)| id).collect()
    }

    /// `point` (logical px on the map) in marker `id`'s content with `transform`: logical px from the content's
    /// top-left corner, in its own unrotated frame (it may be outside the content). `None` if the marker isn't shown.
    pub(crate) fn local_point(
        &self,
        id: MarkerId,
        point: DVec2,
        transform: &Transform,
        icons: &IconAtlas,
    ) -> Option<DVec2> {
        let marker = self.list.get(&id)?;
        self.local(id, marker, point, transform, icons).map(|(p, _)| p)
    }

    /// `point` in the content of a shown marker, and the content's size.
    fn local(
        &self,
        id: MarkerId,
        marker: &Marker,
        point: DVec2,
        transform: &Transform,
        icons: &IconAtlas,
    ) -> Option<(DVec2, [f64; 2])> {
        let size = marker.size(icons)?;
        self.place_with(id, marker, transform, size).filter(|place| place.opacity > 0.0)?;
        let ([left, top, ..], pivot) = marker.screen_box(transform, size)?;
        // Into the marker's own frame: turn the point back around the pivot.
        let p = rotate_around(point, pivot, -marker.screen_angle(transform));
        Some((DVec2::new(p.x - left, p.y - top), size))
    }
}

#[cfg(test)]
mod tests {
    use level_geo::{Camera, Viewport};
    use level_text::{IconBitmap, IconImage};

    use super::*;

    /// (0, 0) at the middle of a 400 × 400 view, north up unless `bearing`.
    fn transform(bearing: f64) -> Transform {
        let camera = Camera { bearing, ..Camera::new(LngLat::new(0.0, 0.0), 2.0) };
        Transform::new(camera, Viewport::new(400.0, 400.0, 1.0))
    }

    /// An atlas with "dot", 10 × 10 dp.
    fn icons() -> IconAtlas {
        let mut atlas = IconAtlas::default();
        let pixels = [255u8; 20 * 20 * 4];
        let image = IconImage { width: 20, height: 20, pixels: &pixels, premultiplied: true, pixel_ratio: 2.0 };
        atlas.insert("dot", &IconBitmap::from_image(&image, false).unwrap()).unwrap();
        atlas
    }

    fn near(p: Option<DVec2>, x: f64, y: f64) -> bool {
        p.is_some_and(|p| (p.x - x).abs() < 1e-6 && (p.y - y).abs() < 1e-6)
    }

    #[test]
    fn touches_find_the_topmost_markers_shown() {
        let (transform, icons) = (transform(0.0), icons());
        let mut markers = Markers::default();
        // A view 40 × 20 centred on (0, 0): [180, 190]–[220, 210] on screen.
        let view = markers.add(Marker::new(LngLat::new(0.0, 0.0), MarkerContent::view(40.0, 20.0)));
        // The dot at twice its size, its bottom centre on (0, 0), on top: [190, 180]–[210, 200].
        let pin = markers.add(Marker {
            anchor: [0.5, 1.0],
            z_index: 5,
            ..Marker::new(
                LngLat::new(0.0, 0.0),
                MarkerContent::Icon { name: "dot".into(), scale: 2.0, color: [0.0; 4] },
            )
        });
        // Views are over icons whatever their z-index; outside both, nothing.
        assert_eq!(markers.at(DVec2::new(200.0, 195.0), &transform, &icons), [view, pin]);
        assert_eq!(markers.at(DVec2::new(200.0, 185.0), &transform, &icons), [pin]);
        assert_eq!(markers.at(DVec2::new(215.0, 205.0), &transform, &icons), [view]);
        assert!(markers.at(DVec2::new(230.0, 200.0), &transform, &icons).is_empty());
        // Among icons, by z-index, then newest first.
        let newer = markers.add(Marker {
            anchor: [0.5, 1.0],
            z_index: 5,
            ..Marker::new(LngLat::new(0.0, 0.0), MarkerContent::icon("dot"))
        });
        assert_eq!(markers.at(DVec2::new(200.0, 195.0), &transform, &icons), [view, newer, pin]);
        assert!(markers.remove(newer));

        // Where the touch is in the content, and where the marker is.
        assert!(near(markers.local_point(view, DVec2::new(185.0, 200.0), &transform, &icons), 5.0, 10.0));
        let place = markers.place(pin, &transform, &icons).unwrap();
        assert_eq!((place.x, place.y, place.width, place.height, place.opacity), (190.0, 180.0, 20.0, 20.0, 1.0));

        // Hidden, faded out by collisions, see-through, or an icon not registered: not there.
        let hidden = |markers: &Markers| markers.at(DVec2::new(200.0, 185.0), &transform, &icons).is_empty();
        let mut changed = markers.clone();
        changed.update(pin, Marker { visible: false, ..changed.get(pin).unwrap().clone() });
        assert!(hidden(&changed) && changed.place(pin, &transform, &icons).is_none());
        let mut changed = markers.clone();
        changed.update(pin, Marker { opacity: 0.0, ..changed.get(pin).unwrap().clone() });
        assert!(hidden(&changed));
        let mut changed = markers.clone();
        changed.update(pin, Marker { collision: Some(1.0), ..changed.get(pin).unwrap().clone() });
        changed.set_fades([(pin, 0.0)]);
        assert!(hidden(&changed));
        let mut changed = markers.clone();
        changed.update(pin, Marker { content: MarkerContent::icon("missing"), ..changed.get(pin).unwrap().clone() });
        assert!(hidden(&changed) && changed.local_point(pin, DVec2::new(200.0, 185.0), &transform, &icons).is_none());
    }

    #[test]
    fn touches_turn_with_the_marker() {
        let icons = icons();
        let mut markers = Markers::default();
        // Turned a quarter clockwise around its centre: its right end points down.
        let view = markers
            .add(Marker { rotation: 90.0, ..Marker::new(LngLat::new(0.0, 0.0), MarkerContent::view(40.0, 20.0)) });
        let north_up = transform(0.0);
        assert!(near(markers.local_point(view, DVec2::new(200.0, 215.0), &north_up, &icons), 35.0, 10.0));
        assert_eq!(markers.at(DVec2::new(200.0, 215.0), &north_up, &icons), [view]);
        assert!(markers.at(DVec2::new(215.0, 200.0), &north_up, &icons).is_empty(), "the unturned box's corner");
        // Turned with the map, from north: with the map turned a quarter the other way, it's upright on screen.
        let mut turned = markers.clone();
        turned.update(view, Marker { rotate_with_map: true, ..turned.get(view).unwrap().clone() });
        let east_up = transform(90.0);
        assert!(near(turned.local_point(view, DVec2::new(215.0, 205.0), &east_up, &icons), 35.0, 15.0));
        assert_eq!(turned.place(view, &east_up, &icons).unwrap().rotation, 0.0);
    }
}

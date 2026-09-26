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
}

/// Where a view marker is for a frame, from [`Map::marker_layout`](crate::Map::marker_layout).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MarkerPlace {
    /// The marker.
    pub id: MarkerId,
    /// The view's top-left corner, logical px from the map's top-left, before rotation.
    pub x: f32,
    /// See [`x`](Self::x).
    pub y: f32,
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
            let size = size.map(f64::from);
            let fade = self.fades.get(&id).copied().unwrap_or(1.0);
            let place = match marker.screen_box(transform, size).filter(|_| marker.visible) {
                Some(([left, top, ..], _)) => MarkerPlace {
                    id,
                    x: left as f32,
                    y: top as f32,
                    rotation: marker.screen_angle(transform).to_degrees() as f32,
                    opacity: (marker.opacity * fade).clamp(0.0, 1.0),
                },
                None => MarkerPlace { id, x: 0.0, y: 0.0, rotation: 0.0, opacity: 0.0 },
            };
            out.push(place);
        }
    }
}

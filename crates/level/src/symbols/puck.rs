//! The location puck in label placement and in the frame (see [`crate::location`]).
//!
//! The puck is drawn above every label and below the app's markers, bottom first: the accuracy circle, the heading
//! (the cone, or the app's heading icon), then the dot (the dot, ring and halo, or the app's dot icon). Everything is
//! projected here, in f64 at the frame's camera, as symbols are:
//!
//! - The accuracy circle lies on the ground: a disc of the accuracy's radius in metres around the location, drawn
//!   through the homography from the screen to the ground there, so it is exact at any zoom, bearing and pitch.
//! - The dot and the cone face the screen, sized in logical px, so they're round and the same size at any pitch. The
//!   cone (and a heading icon) points where the heading runs on the ground, as projected: at pitch that isn't simply
//!   the heading less the bearing.
//! - App icons are drawn from the icon atlas at their own size; an upright colour icon lands on whole pixels, as icon
//!   markers do.
//!
//! Labels keep clear of the dot: it goes into the label pass as an obstacle, as a marker that blocks labels does, under
//! an id reserved in the cross-tile index. The accuracy circle, the halo and the heading don't push labels away. The
//! puck isn't drawn while its location is behind the camera, nor are parts of it that are off screen.

use level_core::placement::{Candidate, CollisionBox, CrossTileIndex};
use level_geo::{DMat3, DVec2, DVec3, EARTH_CIRCUMFERENCE_M, LngLat, MercatorPoint, Transform};
use level_render::{AtlasPage, PuckPart, PuckShape, QuadInstance};
use level_text::{IconAtlas, IconEntry, IconKind};

use super::color_bytes;
use super::markers::Change;
use crate::location::{PuckFrame, PuckStyle};

/// The puck in placement.
#[derive(Default)]
pub(super) struct PuckState {
    /// Its placement id, reserved in the cross-tile index the first time a puck is shown.
    id: Option<u32>,
    /// Where the dot was and how large it was, in the last frame.
    last: Option<(LngLat, [f64; 2])>,
}

impl PuckState {
    /// Says what changed since the last frame: the dot came, went or changed size (labels are placed again at once),
    /// or only moved (at the next pass).
    pub fn sync(&mut self, index: &mut CrossTileIndex, puck: Option<&PuckFrame>, icons: &IconAtlas) -> Change {
        let now = puck.and_then(|p| Some((p.position, dot_size(&p.style, icons)?)));
        let last = std::mem::replace(&mut self.last, now);
        if now.is_some() && self.id.is_none() {
            self.id = Some(index.reserve());
        }
        match (last, now) {
            (None, None) => Change::None,
            (Some((from, a)), Some((to, b))) if a == b => {
                if from == to {
                    Change::None
                } else {
                    Change::Moved
                }
            }
            _ => Change::Reshaped,
        }
    }

    /// The dot as a label obstacle at `transform`.
    pub fn candidate(
        &self,
        transform: &Transform,
        icons: &IconAtlas,
        puck: Option<&PuckFrame>,
    ) -> Option<Candidate<'static>> {
        let dot = obstacle(transform, icons, puck?)?;
        let mut candidate = Candidate::new(self.id?).with_icon(dot);
        candidate.allow_overlap = true;
        candidate.obstacle = true;
        Some(candidate)
    }
}

/// Where the dot is on screen at `transform` (its box, logical px), for labels to keep clear of: `None` behind the
/// camera, or while its icon isn't registered.
pub(super) fn obstacle(transform: &Transform, icons: &IconAtlas, puck: &PuckFrame) -> Option<CollisionBox> {
    let [w, h] = dot_size(&puck.style, icons)?;
    let at = transform.project_checked(puck.position)?;
    let min = [(at.x - w / 2.0) as f32, (at.y - h / 2.0) as f32];
    Some(CollisionBox::new(min, [(at.x + w / 2.0) as f32, (at.y + h / 2.0) as f32]))
}

/// The dot's size in logical px: the ring's outer diameter, or the dot icon's own size (`None` while it isn't
/// registered).
fn dot_size(style: &PuckStyle, icons: &IconAtlas) -> Option<[f64; 2]> {
    match &style.dot_icon {
        Some(name) => icon(icons, name).map(|entry| entry.size_dp.map(f64::from)),
        None => {
            let diameter = 2.0 * (f64::from(style.dot_radius.max(0.0)) + f64::from(style.ring_width.max(0.0)));
            Some([diameter; 2])
        }
    }
}

fn icon(icons: &IconAtlas, name: &str) -> Option<IconEntry> {
    icons.find(name).and_then(|id| icons.get(id))
}

/// The puck's parts at `transform`, bottom first, into `out` (cleared first).
pub(super) fn draw(out: &mut Vec<PuckPart>, transform: &Transform, icons: &IconAtlas, puck: &PuckFrame) {
    out.clear();
    let Some(center) = transform.project_checked(puck.position) else { return };
    let viewport = transform.viewport();
    let ratio = viewport.pixel_ratio;
    let screen = [0.0, 0.0, viewport.width * ratio, viewport.height * ratio];
    let style = &*puck.style;
    // The location's copy of the world that's on screen.
    let origin = transform.nearest_copy(puck.position);
    if let Some(radius) = puck.accuracy
        && let Some(circle) = accuracy_circle(transform, origin, puck.position.lat, radius, style, screen)
    {
        out.push(PuckPart::Shape(circle));
    }
    // Physical px, as the shapes are.
    let c = center * ratio;
    if let Some(heading) = puck.heading
        && let Some(angle) = heading_angle(transform, origin, center, heading)
    {
        match &style.heading_icon {
            Some(name) => {
                if let Some(entry) = icon(icons, name) {
                    out.extend(icon_part(&entry, center, angle, style.heading_color, screen, ratio));
                }
            }
            None => {
                let length = f64::from(style.heading_length.max(0.0)) * ratio;
                let half = (f64::from(style.heading_spread) / 2.0).to_radians().clamp(0.0, std::f64::consts::PI);
                if length > 0.0 && half > 0.0 && style.heading_color[3] > 0.0 {
                    let reach = length + 1.0;
                    if let Some(bounds) = clip([c.x - reach, c.y - reach, c.x + reach, c.y + reach], screen) {
                        out.push(PuckPart::Shape(PuckShape {
                            to_local: screen_plane(c, angle),
                            bounds,
                            fill: style.heading_color,
                            size: [length as f32, half as f32, 0.0, 0.0],
                            kind: PuckShape::CONE,
                            ..PuckShape::default()
                        }));
                    }
                }
            }
        }
    }
    match &style.dot_icon {
        Some(name) => {
            if let Some(entry) = icon(icons, name) {
                out.extend(icon_part(&entry, center, 0.0, style.dot_color, screen, ratio));
            }
        }
        None => {
            let radius = f64::from(style.dot_radius.max(0.0)) * ratio;
            let ring = f64::from(style.ring_width.max(0.0)) * ratio;
            let sigma = f64::from(style.halo_width.max(0.0)) * ratio / 2.0;
            let halo = if style.halo_color[3] > 0.0 { style.halo_color } else { [0.0; 4] };
            let reach = radius + ring + if halo[3] > 0.0 { 4.0 * sigma + 1.0 } else { 0.0 } + 1.0;
            if radius + ring > 0.0
                && let Some(bounds) = clip([c.x - reach, c.y - reach, c.x + reach, c.y + reach], screen)
            {
                out.push(PuckPart::Shape(PuckShape {
                    to_local: screen_plane(c, 0.0),
                    bounds,
                    fill: style.dot_color,
                    stroke: style.ring_color,
                    halo,
                    size: [radius as f32, ring as f32, ring as f32, sigma as f32],
                    kind: PuckShape::DISC,
                    ..PuckShape::default()
                }));
            }
        }
    }
}

/// `bounds` (left, top, right, bottom) inside `screen`, as f32, or `None` if they don't meet.
fn clip(bounds: [f64; 4], screen: [f64; 4]) -> Option<[f32; 4]> {
    let b = [bounds[0].max(screen[0]), bounds[1].max(screen[1]), bounds[2].min(screen[2]), bounds[3].min(screen[3])];
    (b[0] < b[2] && b[1] < b[3]).then(|| b.map(|v| v as f32))
}

/// The screen around `center` (physical px) as a shape's plane, turned so that the plane's −y points `angle` radians
/// clockwise from the top of the screen.
fn screen_plane(center: DVec2, angle: f64) -> [[f32; 4]; 3] {
    let (s, c) = angle.sin_cos();
    let [x, y] = center.to_array();
    [
        [c as f32, s as f32, (-(c * x + s * y)) as f32, 0.0],
        [-s as f32, c as f32, (s * x - c * y) as f32, 0.0],
        [0.0, 0.0, 1.0, 0.0],
    ]
}

/// The rows of `m`, as a shape's plane.
fn rows(m: &DMat3) -> [[f32; 4]; 3] {
    [0, 1, 2].map(|i| {
        let row = m.row(i);
        [row.x as f32, row.y as f32, row.z as f32, 0.0]
    })
}

/// The accuracy circle: a disc of `radius` metres on the ground around `origin` (at latitude `lat`), seen through the
/// frame's camera, in the part of `screen` (physical px) it may cover.
fn accuracy_circle(
    transform: &Transform,
    origin: MercatorPoint,
    lat: f64,
    radius: f64,
    style: &PuckStyle,
    screen: [f64; 4],
) -> Option<PuckShape> {
    let ratio = transform.viewport().pixel_ratio;
    let stroke = f64::from(style.accuracy_stroke_width.max(0.0)) * ratio;
    let stroke_color = if stroke > 0.0 { style.accuracy_stroke } else { [0.0; 4] };
    if style.accuracy_fill[3] <= 0.0 && stroke_color[3] <= 0.0 {
        return None;
    }
    // World px per metre at the location's latitude: Mercator's scale there.
    let per_metre = transform.world_size() / (EARTH_CIRCUMFERENCE_M * lat.to_radians().cos());
    // Metres on the ground around the location → physical px on screen.
    let to_screen = DMat3::from_diagonal(DVec3::new(ratio, ratio, 1.0))
        * transform.ground_homography(origin)
        * DMat3::from_diagonal(DVec3::new(per_metre, per_metre, 1.0));
    let to_ground = to_screen.inverse();
    if !to_ground.is_finite() {
        return None;
    }
    // On screen it's inside the image of the square around it, if all of that is in front of the camera; else it may
    // be anywhere.
    let corners = [[-1.0, -1.0], [1.0, -1.0], [1.0, 1.0], [-1.0, 1.0]]
        .map(|[x, y]| to_screen * DVec3::new(x * radius, y * radius, 1.0));
    let mut bounds = if corners.iter().all(|c| c.z > 0.0) {
        let margin = stroke / 2.0 + 1.0;
        let points = corners.map(|c| DVec2::new(c.x, c.y) / c.z);
        let (min, max) = points.iter().fold((points[0], points[0]), |(min, max), p| (min.min(*p), max.max(*p)));
        [min.x - margin, min.y - margin, max.x + margin, max.y + margin]
    } else {
        screen
    };
    // Not above the cut-off of a pitched map, where no ground is drawn.
    if let Some(cutoff) = transform.horizon_cutoff_y() {
        bounds[1] = bounds[1].max(cutoff * ratio);
    }
    Some(PuckShape {
        to_local: rows(&to_ground),
        bounds: clip(bounds, screen)?,
        fill: style.accuracy_fill,
        stroke: stroke_color,
        size: [radius as f32, stroke as f32, (stroke / 2.0) as f32, 0.0],
        kind: PuckShape::DISC,
        ..PuckShape::default()
    })
}

/// Which way `heading` (degrees clockwise from north) runs on screen from `center` (the location's screen position,
/// logical px), in radians clockwise from the top of the screen: the ground's own direction, projected.
fn heading_angle(transform: &Transform, origin: MercatorPoint, center: DVec2, heading: f64) -> Option<f64> {
    let (sin, cos) = heading.to_radians().sin_cos();
    // One world px along the heading: east is +x, north −y.
    let step = DVec2::new(sin, -cos) / transform.world_size();
    let ahead = transform.mercator_to_screen_checked(MercatorPoint::from(origin.to_dvec2() + step))?;
    let d = ahead - center;
    (d.length_squared() > 0.0).then(|| d.x.atan2(-d.y))
}

/// An app's icon centred on `center` (logical px), turned `angle` radians clockwise, tinted `tint` if it's an SDF icon:
/// `None` if it's off `screen` (physical px).
fn icon_part(
    entry: &IconEntry,
    center: DVec2,
    angle: f64,
    tint: [f32; 4],
    screen: [f64; 4],
    ratio: f64,
) -> Option<PuckPart> {
    let half = f64::from(entry.size_dp[0]).hypot(f64::from(entry.size_dp[1])) / 2.0 + 1.0;
    let c = center * ratio;
    clip([c.x - half * ratio, c.y - half * ratio, c.x + half * ratio, c.y + half * ratio], screen)?;
    // Colour icons (bitmaps, app views) land on whole pixels when upright, drawn texel for pixel at the screen's
    // density.
    let (atlas, color, flags) = match entry.kind {
        IconKind::Sdf => (AtlasPage::SdfIcon(entry.page), color_bytes(tint, 1.0), 0),
        IconKind::Color => {
            (AtlasPage::ColorIcon(entry.page), [255; 4], if angle == 0.0 { QuadInstance::SNAP } else { 0 })
        }
    };
    Some(PuckPart::Icon {
        atlas,
        quad: QuadInstance {
            center: [center.x as f32, center.y as f32],
            rect: entry.rect,
            angle: QuadInstance::encode_angle(angle as f32),
            scale: QuadInstance::encode_scale(1.0 / entry.texels_per_dp),
            color,
            flags,
            ..QuadInstance::default()
        },
    })
}

#[cfg(test)]
mod tests {
    use level_geo::{Camera, EdgeInsets, Viewport};
    use level_text::{IconBitmap, IconImage};

    use super::*;
    use crate::location::PuckStyle;

    const PORTLAND: LngLat = LngLat::new(-122.6765, 45.5231);

    fn transform(bearing: f64, pitch: f64, ratio: f64) -> Transform {
        let camera = Camera { bearing, pitch, ..Camera::new(PORTLAND, 16.0) };
        Transform::new(camera, Viewport::new(400.0, 600.0, ratio))
    }

    fn frame(accuracy: Option<f64>, heading: Option<f64>, style: PuckStyle) -> PuckFrame {
        PuckFrame { position: PORTLAND, accuracy, heading, style: style.into() }
    }

    fn shapes(parts: &[PuckPart]) -> Vec<PuckShape> {
        parts.iter().filter_map(|p| if let PuckPart::Shape(s) = p { Some(*s) } else { None }).collect()
    }

    /// Where a shape's plane puts physical px `p`.
    fn local(shape: &PuckShape, p: DVec2) -> DVec2 {
        let r = shape.to_local.map(|row| DVec3::new(row[0].into(), row[1].into(), row[2].into()));
        let p1 = DVec3::new(p.x, p.y, 1.0);
        DVec2::new(r[0].dot(p1), r[1].dot(p1)) / r[2].dot(p1)
    }

    #[test]
    fn the_accuracy_circle_lies_on_the_ground() {
        for (bearing, pitch, ratio) in [(0.0, 0.0, 1.0), (30.0, 0.0, 2.625), (-70.0, 55.0, 3.0)] {
            let t = transform(bearing, pitch, ratio);
            let mut parts = Vec::new();
            draw(&mut parts, &t, &IconAtlas::default(), &frame(Some(80.0), None, PuckStyle::default()));
            // The circle, then the dot.
            let found = shapes(&parts);
            assert_eq!(found.len(), 2, "{parts:?}");
            let circle = found[0];
            assert_eq!((circle.kind, circle.size[0]), (PuckShape::DISC, 80.0));
            // Points 80 m from the location on the ground, wherever they are on screen, are on its edge; its plane is
            // the ground in metres (Mercator's scale at the latitude).
            let per_metre = t.world_size() / (EARTH_CIRCUMFERENCE_M * PORTLAND.lat.to_radians().cos());
            let origin = t.nearest_copy(PORTLAND);
            for degrees in (0..360).step_by(15) {
                let (s, c) = f64::from(degrees).to_radians().sin_cos();
                let ground =
                    MercatorPoint::from(origin.to_dvec2() + DVec2::new(c, s) * 80.0 * per_metre / t.world_size());
                let screen = t.mercator_to_screen_checked(ground).expect("in front") * ratio;
                let q = local(&circle, screen);
                assert!((q.length() - 80.0).abs() < 1e-3, "b{bearing} p{pitch}: {q}");
                let [x0, y0, x1, y1] = circle.bounds.map(f64::from);
                assert!(screen.x >= x0 && screen.x <= x1 && screen.y >= y0 && screen.y <= y1, "inside its bounds");
            }
            // The location is its centre.
            let at = t.project(PORTLAND) * ratio;
            assert!(local(&circle, at).length() < 1e-3);
        }
    }

    #[test]
    fn the_dot_and_cone_face_the_screen_and_the_cone_points_along_the_heading() {
        let ratio = 2.0;
        let style = PuckStyle::default();
        for (bearing, pitch) in [(0.0, 0.0), (40.0, 0.0), (40.0, 60.0)] {
            let t = transform(bearing, pitch, ratio);
            let mut parts = Vec::new();
            draw(&mut parts, &t, &IconAtlas::default(), &frame(None, Some(90.0), style.clone()));
            let found = shapes(&parts);
            assert_eq!(found.len(), 2, "{parts:?}");
            let (cone, dot) = (found[0], found[1]);
            let at = t.project(PORTLAND) * ratio;
            // East on the ground, as the map shows it.
            let east = t.project(LngLat::new(PORTLAND.lng + 0.001, PORTLAND.lat)) * ratio - at;
            // The cone's −y along it; px are px.
            let tip = local(&cone, at + east.normalize() * 10.0);
            assert!((tip - DVec2::new(0.0, -10.0)).length() < 1e-3, "b{bearing} p{pitch}: {tip}");
            if pitch == 0.0 {
                // Unpitched, that's the heading less the bearing.
                let angle = (90.0f64 - bearing).to_radians();
                let (s, c) = angle.sin_cos();
                assert!((local(&cone, at + DVec2::new(s, -c) * 7.0) - DVec2::new(0.0, -7.0)).length() < 1e-3);
            }
            // 48 dp long, 60° wide.
            assert_eq!((cone.kind, cone.size[0]), (PuckShape::CONE, 96.0));
            assert!((f64::from(cone.size[1]) - 30f64.to_radians()).abs() < 1e-6);
            // The dot: 6 dp and a 2.5 dp ring, a halo of σ 2 dp, in physical px, round on screen at any pitch.
            assert_eq!(dot.size, [12.0, 5.0, 5.0, 4.0]);
            assert!((local(&dot, at + DVec2::new(3.0, -4.0)) - DVec2::new(3.0, -4.0)).length() < 1e-3);
        }
    }

    #[test]
    fn app_icons_replace_the_dot_and_the_cone() {
        let mut icons = IconAtlas::default();
        let pixels = [255u8; 20 * 20 * 4];
        let image = IconImage { width: 20, height: 20, pixels: &pixels, premultiplied: true, pixel_ratio: 2.0 };
        icons.insert("me", &IconBitmap::from_image(&image, false).unwrap()).unwrap();
        icons.insert("arrow", &IconBitmap::from_image(&image, true).unwrap()).unwrap();
        let style =
            PuckStyle { dot_icon: Some("me".into()), heading_icon: Some("arrow".into()), ..PuckStyle::default() };
        let t = transform(0.0, 0.0, 2.0);
        let mut parts = Vec::new();
        draw(&mut parts, &t, &icons, &frame(Some(30.0), Some(45.0), style.clone()));
        // The circle, the heading icon turned 45°, tinted, then the dot icon upright, on whole pixels.
        assert_eq!(parts.len(), 3, "{parts:?}");
        assert!(matches!(parts[0], PuckPart::Shape(PuckShape { kind: PuckShape::DISC, .. })));
        let PuckPart::Icon { atlas: AtlasPage::SdfIcon(_), quad: arrow } = parts[1] else { panic!("{parts:?}") };
        assert_eq!(arrow.angle, QuadInstance::encode_angle(std::f32::consts::FRAC_PI_4));
        assert_eq!(arrow.color, color_bytes(style.heading_color, 1.0));
        let PuckPart::Icon { atlas: AtlasPage::ColorIcon(_), quad: dot } = parts[2] else { panic!("{parts:?}") };
        assert_eq!((dot.angle, dot.flags, dot.color), (0, QuadInstance::SNAP, [255; 4]));
        let at = t.project(PORTLAND);
        assert_eq!(dot.center, [at.x as f32, at.y as f32]);
        // The dot's box is what labels keep clear of: the icon's 10 × 10 dp.
        let dot_box = obstacle(&t, &icons, &frame(None, None, style.clone())).unwrap();
        assert_eq!((dot_box.max[0] - dot_box.min[0], dot_box.max[1] - dot_box.min[1]), (10.0, 10.0));
        // An icon not registered (yet) draws nothing there, and takes no room.
        let missing = PuckStyle { dot_icon: Some("later".into()), heading_icon: Some("later".into()), ..style };
        draw(&mut parts, &t, &icons, &frame(None, Some(45.0), missing.clone()));
        assert!(parts.is_empty(), "{parts:?}");
        assert!(obstacle(&t, &icons, &frame(None, None, missing)).is_none());
    }

    #[test]
    fn the_puck_hides_behind_the_camera_and_off_screen() {
        let mut parts = Vec::new();
        let style = PuckStyle::default();
        // Far off to the side: nothing but a large enough accuracy circle reaches the screen.
        let away = |accuracy| PuckFrame {
            position: LngLat::new(PORTLAND.lng + 0.05, PORTLAND.lat),
            ..frame(accuracy, Some(0.0), style.clone())
        };
        let t = transform(0.0, 0.0, 1.0);
        draw(&mut parts, &t, &IconAtlas::default(), &away(Some(10.0)));
        assert!(parts.is_empty(), "{parts:?}");
        draw(&mut parts, &t, &IconAtlas::default(), &away(Some(5000.0)));
        assert_eq!(shapes(&parts).len(), 1, "{parts:?}");
        assert_eq!(shapes(&parts)[0].bounds, [0.0, 0.0, 400.0, 600.0], "clipped to the screen");
        // Behind the camera of a steeply pitched map: nothing.
        let camera =
            Camera { pitch: 85.0, padding: EdgeInsets::new(500.0, 0.0, 0.0, 0.0), ..Camera::new(PORTLAND, 16.0) };
        let steep = Transform::new(camera, Viewport::new(400.0, 600.0, 1.0));
        let behind = PuckFrame {
            position: LngLat::new(PORTLAND.lng, PORTLAND.lat - 0.02),
            ..frame(Some(50.0), Some(0.0), style)
        };
        assert!(steep.project_checked(behind.position).is_none());
        draw(&mut parts, &steep, &IconAtlas::default(), &behind);
        assert!(parts.is_empty(), "{parts:?}");
    }

    #[test]
    fn labels_are_placed_again_when_the_dot_comes_moves_or_changes() {
        let mut index = CrossTileIndex::default();
        let mut state = PuckState::default();
        let icons = IconAtlas::default();
        let style = PuckStyle::default();
        let here = frame(None, None, style.clone());
        assert_eq!(state.sync(&mut index, None, &icons), Change::None);
        assert_eq!(state.sync(&mut index, Some(&here), &icons), Change::Reshaped);
        assert_eq!(state.sync(&mut index, Some(&here), &icons), Change::None);
        let moved = PuckFrame { position: LngLat::new(PORTLAND.lng, PORTLAND.lat + 1e-5), ..here.clone() };
        assert_eq!(state.sync(&mut index, Some(&moved), &icons), Change::Moved);
        let bigger = PuckFrame { style: PuckStyle { dot_radius: 9.0, ..style }.into(), ..moved };
        assert_eq!(state.sync(&mut index, Some(&bigger), &icons), Change::Reshaped);
        // Its obstacle: the ring's outer diameter, (9 + 2.5) × 2 dp, around the location.
        let t = transform(0.0, 0.0, 1.0);
        let candidate = state.candidate(&t, &icons, Some(&bigger)).expect("an obstacle");
        let dot = candidate.icon.unwrap();
        assert!(candidate.obstacle && candidate.allow_overlap);
        assert_eq!(dot.max[0] - dot.min[0], 23.0);
        assert_eq!(state.sync(&mut index, None, &icons), Change::Reshaped);
        assert!(state.candidate(&t, &icons, None).is_none());
    }
}

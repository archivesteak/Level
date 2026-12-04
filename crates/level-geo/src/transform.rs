//! The camera transform: projection between geographic, Mercator and screen space, and the GPU matrices.
//!
//! # Spaces
//!
//! - **Mercator**: normalised Web Mercator ([`MercatorPoint`]), `y` pointing south.
//! - **World px**: Mercator × [`Transform::world_size`], so one world px is one logical px at the centre of an
//!   unpitched view.
//! - **Screen**: logical px, origin at the top-left of the viewport, `y` pointing down.
//! - **Clip**: wgpu clip space (`x`, `y` in −1..1 with `y` up, depth 0..1).
//!
//! # Camera model
//!
//! A perspective camera with a vertical field of view of [`FIELD_OF_VIEW_DEG`] looks at the camera centre from
//! [`Transform::camera_distance`] = 1.5 × viewport height. At pitch 0 the ground plane sits exactly at that distance,
//! so one world px is one screen px everywhere: unpitched rendering is pixel-exact. The projection is off-axis: its
//! principal point is the centre of the *padded* viewport, so padding moves the vanishing point with the content.
//!
//! All maths is f64, relative to the camera centre, so nothing loses precision at zoom 22.

use glam::{DMat3, DMat4, DVec2, DVec3};

use crate::camera::{Camera, Viewport};
use crate::coords::{LngLat, LngLatBounds, MAX_LATITUDE, MercatorPoint, meters_per_pixel, world_size};
use crate::math::{MAX_COORDINATE, finite_clamp, finite_point, wrap_degrees};
use crate::tile::WrappedTileId;

/// Vertical field of view in degrees: `2·atan(1/3)` ≈ 36.87°, so the camera sits 1.5 viewport heights from the
/// centre.
pub const FIELD_OF_VIEW_DEG: f64 = 36.869_897_645_844_02;

/// `tan(FIELD_OF_VIEW / 2)`.
const TAN_HALF_FOV: f64 = 1.0 / 3.0;

/// How much further than the camera centre the ground may be before the view is cut off, when pitched. Beyond it,
/// data-zoom tiles would be drawn more than 8× (3 zoom levels) smaller than at the centre. Tile cover, the far plane
/// and [`Transform::visible_bounds`] stop there; [`Transform::horizon_cutoff_y`] reports where that is on screen.
pub const MAX_DISTANCE_RATIO: f64 = 8.0;

/// The camera transform: a [`Camera`] in a [`Viewport`], with derived values cached.
///
/// Construction sanitises both inputs ([`Camera::sanitized`], [`Viewport::sanitized`]) but applies no
/// [`CameraConstraints`](crate::CameraConstraints); that is the [`CameraController`](crate::CameraController)'s job.
#[derive(Clone, Debug)]
pub struct Transform {
    camera: Camera,
    viewport: Viewport,
    world_size: f64,
    /// Camera centre in normalised Mercator.
    center: DVec2,
    /// The padded centre on screen: where the camera centre projects.
    focal: DVec2,
    cos_b: f64,
    sin_b: f64,
    cos_p: f64,
    sin_p: f64,
    tan_p: f64,
    /// Camera-to-centre distance in px.
    distance: f64,
    /// Screen y above which the ground is further than `MAX_DISTANCE_RATIO` × `distance` (only when pitched).
    cutoff_y: Option<f64>,
    /// World px relative to the centre (`x`, `y`, height up) → clip.
    clip: DMat4,
}

impl Default for Transform {
    fn default() -> Self {
        Self::new(Camera::default(), Viewport::default())
    }
}

impl Transform {
    /// Creates a transform. Both inputs are sanitised.
    #[must_use]
    pub fn new(camera: Camera, viewport: Viewport) -> Self {
        let camera = camera.sanitized();
        let viewport = viewport.sanitized();
        let (width, height) = (viewport.width, viewport.height);
        let focal = viewport.padded_center(&camera.padding);
        let (sin_b, cos_b) = camera.bearing.to_radians().sin_cos();
        let (sin_p, cos_p) = camera.pitch.to_radians().sin_cos();
        let tan_p = sin_p / cos_p;
        let distance = 0.5 * height / TAN_HALF_FOV;

        let cutoff_y = (tan_p > 0.0).then(|| focal.y - distance * (1.0 - 1.0 / MAX_DISTANCE_RATIO) / tan_p);
        // Depth range: from the nearest visible ground (the bottom edge) to the furthest (top edge or cut-off).
        let ratio_at = |y: f64| distance / (distance + (y - focal.y) * tan_p);
        let top = cutoff_y.map_or(0.0, |c| c.max(0.0)).min(height);
        let far = distance * ratio_at(top).clamp(1.0, MAX_DISTANCE_RATIO) * 1.01;
        let near = (distance / 50.0).min(0.5 * distance * ratio_at(height).clamp(1e-3, 1.0));

        #[rustfmt::skip]
        let view = DMat4::from_cols_array_2d(&[
            [cos_b, -cos_p * sin_b, sin_p * sin_b, 0.0],
            [sin_b, cos_p * cos_b, -sin_p * cos_b, 0.0],
            [0.0, -sin_p, -cos_p, 0.0],
            [0.0, 0.0, distance, 1.0],
        ]);
        let depth = far / (distance * (far - near));
        #[rustfmt::skip]
        let projection = DMat4::from_cols_array_2d(&[
            [2.0 / width, 0.0, 0.0, 0.0],
            [0.0, -2.0 / height, 0.0, 0.0],
            [(2.0 * focal.x / width - 1.0) / distance, (1.0 - 2.0 * focal.y / height) / distance, depth, 1.0 / distance],
            [0.0, 0.0, -depth * near, 0.0],
        ]);

        let center = camera.center.to_mercator().to_dvec2();
        Self {
            camera,
            viewport,
            world_size: world_size(camera.zoom),
            center,
            focal,
            cos_b,
            sin_b,
            cos_p,
            sin_p,
            tan_p,
            distance,
            cutoff_y,
            clip: projection * view,
        }
    }

    /// Replaces the camera (sanitised) and recomputes the cache.
    pub fn set_camera(&mut self, camera: Camera) {
        *self = Self::new(camera, self.viewport);
    }

    /// Replaces the viewport (sanitised) and recomputes the cache.
    pub fn set_viewport(&mut self, viewport: Viewport) {
        *self = Self::new(self.camera, viewport);
    }

    /// The (sanitised) camera.
    #[inline]
    #[must_use]
    pub fn camera(&self) -> &Camera {
        &self.camera
    }

    /// The (sanitised) viewport.
    #[inline]
    #[must_use]
    pub fn viewport(&self) -> &Viewport {
        &self.viewport
    }

    /// World width in logical px at the camera zoom: `512 · 2^zoom`.
    #[inline]
    #[must_use]
    pub fn world_size(&self) -> f64 {
        self.world_size
    }

    /// The camera centre in normalised Mercator.
    #[inline]
    #[must_use]
    pub fn center_mercator(&self) -> MercatorPoint {
        self.center.into()
    }

    /// Where the camera centre appears on screen: the centre of the padded viewport.
    #[inline]
    #[must_use]
    pub fn focal_point(&self) -> DVec2 {
        self.focal
    }

    /// Distance from the camera to the camera centre, in px (1.5 × viewport height).
    #[inline]
    #[must_use]
    pub fn camera_distance(&self) -> f64 {
        self.distance
    }

    /// Ground resolution at `latitude` (degrees) for the camera zoom, in metres per logical px.
    #[must_use]
    pub fn meters_per_pixel(&self, latitude: f64) -> f64 {
        meters_per_pixel(latitude, self.camera.zoom)
    }

    /// When pitched, the screen y (logical px) above which the ground is further than [`MAX_DISTANCE_RATIO`] × the
    /// centre distance. Nothing is covered or drawn above it, so the host can draw a sky or fog there. `None` when
    /// the whole viewport is nearer than that (always so at pitch 0).
    #[must_use]
    pub fn horizon_cutoff_y(&self) -> Option<f64> {
        self.cutoff_y.filter(|&y| y > 0.0)
    }

    /// Projects a Mercator point to screen px (no wrapping: world copies land where they are).
    ///
    /// Results are clamped to ±10⁷ px. A point behind the camera (possible only when pitched) is pushed far below
    /// the viewport; use [`mercator_to_screen_checked`](Self::mercator_to_screen_checked) to detect it. Non-finite
    /// input gives a non-finite (NaN) result.
    #[must_use]
    pub fn mercator_to_screen(&self, point: MercatorPoint) -> DVec2 {
        let offset = (point.to_dvec2() - self.center) * self.world_size;
        let (screen, _) = self.project_offset(offset);
        screen
    }

    /// Like [`mercator_to_screen`](Self::mercator_to_screen), but `None` for a non-finite point or one that is not
    /// in front of the camera.
    #[must_use]
    pub fn mercator_to_screen_checked(&self, point: MercatorPoint) -> Option<DVec2> {
        let offset = (point.to_dvec2() - self.center) * self.world_size;
        let (screen, in_front) = self.project_offset(offset);
        (in_front && screen.is_finite()).then_some(screen)
    }

    /// The ground point under a screen position, in (unwrapped) normalised Mercator. `None` if the position is not
    /// finite or is at or above the horizon. The result may lie in a world copy (`x` outside 0..1) or beyond the
    /// poles (`y` outside 0..1).
    #[must_use]
    pub fn screen_to_mercator(&self, screen: DVec2) -> Option<MercatorPoint> {
        let offset = self.ground_offset(screen)?;
        Some((self.center + offset / self.world_size).into())
    }

    /// Projects a geographic position to screen px, choosing the world copy nearest the camera centre (so a marker
    /// at 179° shows up just east of a camera at −179°).
    ///
    /// Points behind the camera and non-finite input behave as in
    /// [`mercator_to_screen`](Self::mercator_to_screen); see [`project_checked`](Self::project_checked).
    #[must_use]
    pub fn project(&self, lng_lat: LngLat) -> DVec2 {
        self.mercator_to_screen(self.nearest_copy(lng_lat))
    }

    /// Like [`project`](Self::project), but `None` for non-finite input or a point that is not in front of the
    /// camera.
    #[must_use]
    pub fn project_checked(&self, lng_lat: LngLat) -> Option<DVec2> {
        self.mercator_to_screen_checked(self.nearest_copy(lng_lat))
    }

    /// The geographic position under a screen point: longitude wrapped into `[-180, 180)`, latitude clamped to
    /// ±[`MAX_LATITUDE`]. `None` if the point is not finite or is at or above the horizon.
    #[must_use]
    pub fn unproject(&self, screen: DVec2) -> Option<LngLat> {
        Some(self.screen_to_mercator(screen)?.to_lng_lat().sanitized())
    }

    /// The camera centre (normalised Mercator, unwrapped) that would put `point` at `screen`, keeping this
    /// transform's zoom, bearing, pitch, padding and viewport. `None` if `screen` is not finite or is at or above
    /// the horizon. This is the primitive behind anchored pans, zooms and rotations.
    #[must_use]
    pub fn center_for(&self, point: MercatorPoint, screen: DVec2) -> Option<MercatorPoint> {
        let offset = self.ground_offset(screen)?;
        let center = point.to_dvec2() - offset / self.world_size;
        center.is_finite().then(|| center.into())
    }

    /// Maps tile-local coordinates (`0..extent`, `y` down, `z` in the same units) of `tile` to clip space, in f64.
    ///
    /// The tile's origin is taken relative to the camera centre before any multiplication, so the matrix stays
    /// exact at any zoom. Column-major (`m.col(3)` is the translation).
    #[must_use]
    pub fn tile_matrix_f64(&self, tile: WrappedTileId, extent: u32) -> DMat4 {
        let tile_px = self.world_size * tile.id.mercator_size();
        let k = tile_px / f64::from(extent.max(1));
        let origin = self.tile_offset(tile);
        // clip · translate(origin) · scale(k), written out: the first three columns scale, the last is the
        // tile origin (relative to the camera) through the clip matrix.
        let c = &self.clip;
        DMat4::from_cols(c.x_axis * k, c.y_axis * k, c.z_axis * k, c.x_axis * origin.x + c.y_axis * origin.y + c.w_axis)
    }

    /// The tile matrix ([`tile_matrix_f64`](Self::tile_matrix_f64)) cast to f32 for the GPU, as column-major
    /// columns (WGSL `mat4x4<f32>` layout). Built in f64 relative to the camera and cast last, so vertices stay
    /// steady at zoom 22 and on a zoom-14 tile over-zoomed 256×.
    #[must_use]
    pub fn tile_matrix(&self, tile: WrappedTileId, extent: u32) -> [[f32; 4]; 4] {
        self.tile_matrix_f64(tile, extent).as_mat4().to_cols_array_2d()
    }

    /// Logical px per tile unit for `tile` at the camera zoom (exact at the camera centre when unpitched). Divide a
    /// width in px by this to get tile units.
    #[must_use]
    pub fn pixels_per_tile_unit(&self, tile: WrappedTileId, extent: u32) -> f64 {
        self.world_size * tile.id.mercator_size() / f64::from(extent.max(1))
    }

    /// Maps world px relative to the camera centre (`x` east, `y` south, `z` up, at the camera zoom) to clip space.
    /// Column-major. With [`tile_offset`](Self::tile_offset) and [`pixels_per_tile_unit`](Self::pixels_per_tile_unit)
    /// this is [`tile_matrix`](Self::tile_matrix) split in two: one matrix shared by every tile, plus a scale and an
    /// offset per tile, so a renderer can place many tiles in one draw.
    #[must_use]
    pub fn world_matrix(&self) -> [[f32; 4]; 4] {
        self.clip.as_mat4().to_cols_array_2d()
    }

    /// Where `tile`'s origin (its top-left corner) is, in world px relative to the camera centre. Computed in f64 and
    /// small near the view, so it stays exact when cast to f32 for the GPU.
    #[must_use]
    pub fn tile_offset(&self, tile: WrappedTileId) -> DVec2 {
        (tile.mercator_origin() - self.center) * self.world_size
    }

    /// The ground around `origin` (no wrapping) as seen on screen: the homography taking `(x, y, 1)`, a ground offset
    /// from `origin` in world px (x east, y south), to `w · (sx, sy, 1)`, where `(sx, sy)` is where the point is on
    /// screen in logical px (as [`mercator_to_screen`](Self::mercator_to_screen) puts it, unclamped) and `w` is its
    /// depth relative to the camera centre's: 1 there, and positive exactly for points in front of the camera. Built
    /// in f64 relative to `origin`, so it is exact near `origin` at any zoom; its inverse takes screen points back to
    /// the ground, with `1 / w` as the third component.
    #[must_use]
    pub fn ground_homography(&self, origin: MercatorPoint) -> DMat3 {
        let o = (origin.to_dvec2() - self.center) * self.world_size;
        let (cos_b, sin_b, sin_p, cos_p) = (self.cos_b, self.sin_b, self.sin_p, self.cos_p);
        // As `project_offset`: turned by the bearing, then divided by the depth, all affine in the offset.
        let x_r = DVec3::new(cos_b, sin_b, cos_b * o.x + sin_b * o.y);
        let y_r = DVec3::new(-sin_b, cos_b, -sin_b * o.x + cos_b * o.y);
        let w = (DVec3::Z * self.distance - y_r * sin_p) / self.distance;
        let sx = w * self.focal.x + x_r;
        let sy = w * self.focal.y + y_r * cos_p;
        DMat3::from_cols_array_2d(&[[sx.x, sy.x, w.x], [sx.y, sy.y, w.y], [sx.z, sy.z, w.z]])
    }

    /// Maps screen logical px (origin top-left, `y` down, depth 0) to clip space, for screen-space overlays.
    /// Column-major.
    #[must_use]
    pub fn screen_matrix(&self) -> [[f32; 4]; 4] {
        let (w, h) = (self.viewport.width, self.viewport.height);
        DMat4::from_cols_array_2d(&[
            [2.0 / w, 0.0, 0.0, 0.0],
            [0.0, -2.0 / h, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [-1.0, 1.0, 0.0, 1.0],
        ])
        .as_mat4()
        .to_cols_array_2d()
    }

    /// The ground seen through the viewport grown by `margin_px` on every side (clipped at
    /// [`horizon_cutoff_y`](Self::horizon_cutoff_y)), as a convex quadrilateral in unwrapped normalised Mercator:
    /// the ground points under the top-left, top-right, bottom-right and bottom-left corners. `None` if nothing is
    /// visible.
    #[must_use]
    pub fn visible_polygon(&self, margin_px: f64) -> Option<[MercatorPoint; 4]> {
        let m = finite_clamp(margin_px, 0.0, MAX_COORDINATE, 0.0);
        let (x0, x1, y1) = (-m, self.viewport.width + m, self.viewport.height + m);
        let y0 = self.cutoff_y.map_or(-m, |c| c.max(-m));
        if y0 >= y1 {
            return None;
        }
        let corner = |x: f64, y: f64| self.screen_to_mercator(DVec2::new(x, y));
        Some([corner(x0, y0)?, corner(x1, y0)?, corner(x1, y1)?, corner(x0, y1)?])
    }

    /// The geographic bounding box of the visible ground (see [`visible_polygon`](Self::visible_polygon)).
    ///
    /// When more than one world width is visible, longitudes span `[-180, 180]`; otherwise a box across the
    /// antimeridian has `west > east`. Latitudes are clamped to ±[`MAX_LATITUDE`].
    #[must_use]
    pub fn visible_bounds(&self) -> LngLatBounds {
        let Some(polygon) = self.visible_polygon(0.0) else {
            let c = self.camera.center;
            return LngLatBounds::new(c, c);
        };
        let (mut min, mut max) = (DVec2::splat(f64::INFINITY), DVec2::splat(f64::NEG_INFINITY));
        for p in polygon {
            min = min.min(p.to_dvec2());
            max = max.max(p.to_dvec2());
        }
        let north = MercatorPoint::new(0.0, min.y).to_lng_lat().lat.clamp(-MAX_LATITUDE, MAX_LATITUDE);
        let south = MercatorPoint::new(0.0, max.y).to_lng_lat().lat.clamp(-MAX_LATITUDE, MAX_LATITUDE);
        if max.x - min.x >= 1.0 {
            return LngLatBounds::from_edges(-180.0, south, 180.0, north);
        }
        let west = wrap_degrees(min.x * 360.0 - 180.0);
        let east = west + (max.x - min.x) * 360.0;
        let east = if east > 180.0 { east - 360.0 } else { east };
        LngLatBounds::from_edges(west, south, east, north)
    }

    /// The copy of `lng_lat` (in normalised Mercator, unwrapped) nearest the camera centre: the one
    /// [`project`](Self::project) shows.
    #[must_use]
    pub fn nearest_copy(&self, lng_lat: LngLat) -> MercatorPoint {
        let p = lng_lat.to_mercator();
        let dx = p.x - self.center.x;
        let dx = dx - (dx + 0.5).floor();
        MercatorPoint::new(self.center.x + dx, p.y)
    }

    /// Screen position of a ground offset from the centre (world px, north-up axes), and whether it is in front
    /// of the camera. Points behind are pushed far below the viewport.
    fn project_offset(&self, offset: DVec2) -> (DVec2, bool) {
        if !offset.is_finite() {
            return (DVec2::NAN, false);
        }
        let x_r = self.cos_b * offset.x + self.sin_b * offset.y;
        let y_r = -self.sin_b * offset.x + self.cos_b * offset.y;
        let z = self.distance - y_r * self.sin_p;
        let min_z = self.distance * 1e-6;
        let k = self.distance / z.max(min_z);
        let screen = self.focal + DVec2::new(x_r, y_r * self.cos_p) * k;
        (screen.clamp(DVec2::splat(-MAX_COORDINATE), DVec2::splat(MAX_COORDINATE)), z > min_z)
    }

    /// Ground offset from the centre (world px, north-up axes) under a screen position.
    fn ground_offset(&self, screen: DVec2) -> Option<DVec2> {
        let s = finite_point(screen)? - self.focal;
        let denominator = self.distance + s.y * self.tan_p;
        if denominator <= self.distance * 1e-9 {
            return None;
        }
        let t = self.distance / denominator;
        let (x_r, y_r) = (t * s.x, t * s.y / self.cos_p);
        let offset = DVec2::new(self.cos_b * x_r - self.sin_b * y_r, self.sin_b * x_r + self.cos_b * y_r);
        offset.is_finite().then_some(offset)
    }
}

#[cfg(test)]
mod tests {
    use glam::{DVec4, Vec4};

    use super::*;
    use crate::camera::EdgeInsets;
    use crate::tile::TileId;

    fn transform(center: LngLat, zoom: f64, bearing: f64, pitch: f64, padding: EdgeInsets) -> Transform {
        let camera = Camera { center, zoom, bearing, pitch, padding };
        Transform::new(camera, Viewport::new(412.0, 915.0, 2.625))
    }

    /// Screen position through the clip matrix, as the GPU would compute it but in f64.
    fn via_clip(t: &Transform, m: MercatorPoint) -> DVec2 {
        let o = (m.to_dvec2() - t.center) * t.world_size;
        let c = t.clip * DVec4::new(o.x, o.y, 0.0, 1.0);
        let ndc = c.truncate().truncate() / c.w;
        DVec2::new((ndc.x + 1.0) / 2.0 * t.viewport.width, (1.0 - ndc.y) / 2.0 * t.viewport.height)
    }

    #[test]
    fn fov_constant() {
        assert!(((2.0 * TAN_HALF_FOV.atan()).to_degrees() - FIELD_OF_VIEW_DEG).abs() < 1e-12);
    }

    #[test]
    fn centre_projects_to_padded_centre() {
        let pad = EdgeInsets::new(120.0, 10.0, 214.0, 30.0);
        for pitch in [0.0, 30.0, 60.0] {
            for bearing in [0.0, 45.0, -170.0] {
                let t = transform(LngLat::new(-122.679, 45.519), 14.3, bearing, pitch, pad);
                let s = t.project(t.camera.center);
                assert!((s - t.focal_point()).length() < 1e-6, "{s} {}", t.focal_point());
                assert!((t.focal_point() - DVec2::new(30.0 + 186.0, 120.0 + 290.5)).length() < 1e-12);
            }
        }
    }

    #[test]
    fn unpitched_is_pixel_exact() {
        let t = transform(LngLat::new(10.0, 50.0), 12.5, 0.0, 0.0, EdgeInsets::ZERO);
        let c = t.center_mercator();
        for (dx, dy) in [(1.0, 0.0), (0.0, 1.0), (-137.25, 480.5), (1000.0, -1000.0)] {
            let m = MercatorPoint::new(c.x + dx / t.world_size(), c.y + dy / t.world_size());
            let s = t.mercator_to_screen(m);
            let expected = t.focal_point() + DVec2::new(dx, dy);
            assert!((s - expected).length() < 1e-7, "{s} {expected}");
            assert!((via_clip(&t, m) - expected).length() < 1e-7);
        }
        // Bearing 90: east is up.
        let t = transform(LngLat::new(10.0, 50.0), 12.5, 90.0, 0.0, EdgeInsets::ZERO);
        let east = MercatorPoint::new(t.center.x + 100.0 / t.world_size, t.center.y);
        assert!((t.mercator_to_screen(east) - (t.focal_point() + DVec2::new(0.0, -100.0))).length() < 1e-7);
    }

    #[test]
    fn round_trips() {
        let pads = [EdgeInsets::ZERO, EdgeInsets::new(200.0, 0.0, 300.0, 50.0)];
        for zoom in [0.0, 3.7, 10.0, 16.25, 22.0] {
            for bearing in [0.0, 17.0, 90.0, -135.0, 179.9] {
                for pitch in [0.0, 20.0, 45.0, 60.0, 85.0] {
                    for pad in pads {
                        let t = transform(LngLat::new(139.7, 35.68), zoom, bearing, pitch, pad);
                        let top = t.horizon_cutoff_y().unwrap_or(0.0).max(0.0);
                        for (fx, fy) in [(0.0, 1.0), (0.5, 0.5), (1.0, 0.2), (0.3, 0.9), (0.99, 0.01)] {
                            let y = top + (915.0 - top) * fy;
                            let s = DVec2::new(412.0 * fx, y);
                            let m = t.screen_to_mercator(s).expect("below the cut-off");
                            let back = t.mercator_to_screen(m);
                            assert!((back - s).length() < 1e-6, "z{zoom} b{bearing} p{pitch}: {s} -> {back}");
                            assert!((via_clip(&t, m) - s).length() < 1e-6);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn geographic_round_trip_and_wrap() {
        let t = transform(LngLat::new(-179.0, 0.0), 6.0, 30.0, 40.0, EdgeInsets::ZERO);
        let p = LngLat::new(179.5, 0.2);
        let s = t.project(p);
        // The nearest copy is just west of the centre, on screen.
        assert!((0.0..412.0).contains(&s.x) && (0.0..915.0).contains(&s.y), "{s}");
        let q = t.unproject(s).unwrap();
        assert!((q.lng - p.lng).abs() < 1e-9 && (q.lat - p.lat).abs() < 1e-9);
        assert!(t.project_checked(LngLat::new(f64::NAN, 0.0)).is_none());
        assert!(t.project(LngLat::new(f64::NAN, 0.0)).is_nan());
        assert!(t.unproject(DVec2::new(f64::NAN, 1.0)).is_none());
    }

    #[test]
    fn the_ground_homography_projects_as_the_transform_does() {
        let pad = EdgeInsets::new(120.0, 10.0, 214.0, 30.0);
        for (zoom, bearing, pitch) in [(3.0, 0.0, 0.0), (14.3, 37.0, 0.0), (16.7, -120.0, 55.0), (22.0, 179.0, 85.0)] {
            let t = transform(LngLat::new(-122.68, 45.52), zoom, bearing, pitch, pad);
            // Somewhere off the camera centre, in view.
            let origin = t.screen_to_mercator(DVec2::new(300.0, 600.0)).expect("ground");
            let h = t.ground_homography(origin);
            for offset in [DVec2::ZERO, DVec2::new(1.0, 0.0), DVec2::new(-37.5, 81.25), DVec2::new(400.0, -900.0)] {
                let p = h * DVec3::new(offset.x, offset.y, 1.0);
                let point = MercatorPoint::from(origin.to_dvec2() + offset / t.world_size());
                let screen = t.mercator_to_screen_checked(point);
                assert_eq!(p.z > 0.0, screen.is_some(), "z{zoom} {offset}: w {}", p.z);
                if let Some(screen) = screen.filter(|s| s.abs().max_element() < 1e6) {
                    let s = DVec2::new(p.x, p.y) / p.z;
                    assert!((s - screen).length() < 1e-6 * (1.0 + screen.length()), "z{zoom} {offset}: {s} {screen}");
                }
            }
            // Its inverse takes the screen back to the ground.
            let back = h.inverse() * DVec3::new(300.0, 600.0, 1.0);
            assert!((DVec2::new(back.x, back.y) / back.z).length() < 1e-6, "{back}");
            // Depth 1 at the camera centre.
            let centre = t.ground_homography(t.center_mercator()) * DVec3::Z;
            assert!(
                (centre.z - 1.0).abs() < 1e-12 && (DVec2::new(centre.x, centre.y) - t.focal_point()).length() < 1e-9
            );
        }
    }

    #[test]
    fn horizon_and_behind() {
        let t = transform(LngLat::new(0.0, 0.0), 10.0, 0.0, 85.0, EdgeInsets::new(900.0, 0.0, 0.0, 0.0));
        let cut = t.horizon_cutoff_y().expect("steep pitch with top padding has a cut-off");
        assert!(cut > 0.0);
        // Above the true horizon there is no ground.
        assert!(t.screen_to_mercator(DVec2::new(200.0, 0.0)).is_none());
        // Behind the camera: pushed far below and flagged.
        let behind = MercatorPoint::new(t.center.x, t.center.y + 1e5 / t.world_size);
        assert!(t.mercator_to_screen_checked(behind).is_none());
        assert!(t.mercator_to_screen(behind).y > 915.0);
        assert!(transform(LngLat::default(), 3.0, 0.0, 0.0, EdgeInsets::ZERO).horizon_cutoff_y().is_none());
    }

    #[test]
    fn center_for_places_point() {
        let t = transform(LngLat::new(2.35, 48.85), 15.2, -30.0, 50.0, EdgeInsets::new(10.0, 20.0, 30.0, 40.0));
        let point = LngLat::new(2.351, 48.851).to_mercator();
        let screen = DVec2::new(100.0, 700.0);
        let center = t.center_for(point, screen).unwrap();
        let moved = Transform::new(Camera { center: center.to_lng_lat(), ..*t.camera() }, *t.viewport());
        assert!((moved.mercator_to_screen(point) - screen).length() < 1e-6);
    }

    /// The f32 tile matrix, applied in f32 like the GPU, matches the f64 projection at zoom 22 and on an
    /// over-zoomed tile, including rotation and pitch. So does the split form (shared world matrix, per-tile offset
    /// and scale) that batched rendering uses.
    #[test]
    fn tile_matrix_precision_at_z22() {
        let cases = [(22.0, 0.0, 0.0), (22.0, 37.0, 0.0), (21.7, -120.0, 55.0), (22.0, 10.0, 60.0)];
        for (zoom, bearing, pitch) in cases {
            let t = transform(LngLat::new(-122.679_123_4, 45.519_876_5), zoom, bearing, pitch, EdgeInsets::ZERO);
            let center = t.center_mercator();
            for z in [22u8, 14] {
                let id = TileId::at(z, center).unwrap();
                let tile = WrappedTileId::from(id);
                let extent = 4096u32;
                let m32 = glam::Mat4::from_cols_array_2d(&t.tile_matrix(tile, extent));
                let s = id.mercator_size() / f64::from(extent);
                let origin = tile.mercator_origin();
                let ppu = t.pixels_per_tile_unit(tile, extent);
                let world32 = glam::Mat4::from_cols_array_2d(&t.world_matrix());
                let (offset32, ppu32) = (t.tile_offset(tile).as_vec2(), ppu as f32);
                let to_screen = |clip: Vec4| {
                    let ndc = clip.truncate().truncate() / clip.w;
                    DVec2::new(
                        (f64::from(ndc.x) + 1.0) / 2.0 * t.viewport.width,
                        (1.0 - f64::from(ndc.y)) / 2.0 * t.viewport.height,
                    )
                };
                // Integer vertices (as i16 vertex data would be) on a grid around the camera centre.
                let (uc, vc) = ((center.x - origin.x) / s, (center.y - origin.y) / s);
                let (mut worst, mut worst_split, mut compared) = (0.0f64, 0.0f64, 0);
                for i in -4..=4 {
                    for j in -4..=4 {
                        let u = (uc + f64::from(i) * 50.0 / ppu).round().clamp(0.0, 4096.0);
                        let v = (vc + f64::from(j) * 100.0 / ppu).round().clamp(0.0, 4096.0);
                        let screen = to_screen(m32 * Vec4::new(u as f32, v as f32, 0.0, 1.0));
                        let world = offset32 + glam::Vec2::new(u as f32, v as f32) * ppu32;
                        let split = to_screen(world32 * Vec4::new(world.x, world.y, 0.0, 1.0));
                        let m = MercatorPoint::new(origin.x + u * s, origin.y + v * s);
                        let Some(reference) = t.mercator_to_screen_checked(m) else { continue };
                        worst = worst.max((screen - reference).length());
                        worst_split = worst_split.max((split - reference).length());
                        compared += 1;
                    }
                }
                assert!(compared >= 40, "only {compared} points compared");
                assert!(worst < 0.02, "zoom {zoom} bearing {bearing} pitch {pitch} tile z{z}: {worst} px");
                assert!(
                    worst_split < 0.02,
                    "split form, zoom {zoom} bearing {bearing} pitch {pitch} tile z{z}: {worst_split} px"
                );
            }
        }
    }

    /// The naive approach (absolute world coordinates in f32) is off by many px at zoom 22; ours is not.
    #[test]
    fn naive_f32_world_coordinates_would_shake() {
        let t = transform(LngLat::new(-122.679_123_4, 45.519_876_5), 22.0, 0.0, 0.0, EdgeInsets::ZERO);
        let world = t.center * t.world_size;
        let world32 = world.as_vec2();
        let error = (world32.as_dvec2() - world).length();
        assert!(error > 10.0, "f32 world px error {error}");
    }

    /// The written-out tile matrix equals `clip · translate · scale`.
    #[test]
    fn tile_matrix_is_clip_times_local() {
        let t = transform(LngLat::new(12.3, -45.6), 15.4, 123.0, 50.0, EdgeInsets::new(5.0, 6.0, 7.0, 8.0));
        let tile = WrappedTileId::new(-1, TileId::at(13, t.center_mercator()).unwrap());
        let k = t.world_size * tile.id.mercator_size() / 4096.0;
        let o = (tile.mercator_origin() - t.center) * t.world_size;
        let local = DMat4::from_scale_rotation_translation(
            glam::DVec3::splat(k),
            glam::DQuat::IDENTITY,
            glam::DVec3::new(o.x, o.y, 0.0),
        );
        let expected = t.clip * local;
        let actual = t.tile_matrix_f64(tile, 4096);
        for (a, e) in actual.to_cols_array().iter().zip(expected.to_cols_array()) {
            assert!((a - e).abs() <= 1e-12 * e.abs().max(1.0), "{a} vs {e}");
        }
    }

    #[test]
    fn pixels_per_tile_unit_and_screen_matrix() {
        let t = transform(LngLat::default(), 14.5, 0.0, 0.0, EdgeInsets::ZERO);
        let tile = WrappedTileId::from(TileId::new(14, 0, 0).unwrap());
        assert!((t.pixels_per_tile_unit(tile, 4096) - 512.0 * 2f64.sqrt() / 4096.0).abs() < 1e-12);
        let tile = WrappedTileId::from(TileId::new(12, 0, 0).unwrap());
        assert!((t.pixels_per_tile_unit(tile, 8192) - 512.0 * 2f64.powf(2.5) / 8192.0).abs() < 1e-12);
        let m = glam::Mat4::from_cols_array_2d(&t.screen_matrix());
        let c = m * Vec4::new(412.0, 915.0, 0.0, 1.0);
        assert!((c.x - 1.0).abs() < 1e-6 && (c.y + 1.0).abs() < 1e-6);
        let c = m * Vec4::new(0.0, 0.0, 0.0, 1.0);
        assert!((c.x + 1.0).abs() < 1e-6 && (c.y - 1.0).abs() < 1e-6);
    }

    #[test]
    fn depth_in_range_for_visible_ground() {
        for pitch in [0.0, 30.0, 60.0, 85.0] {
            let t = transform(LngLat::new(5.0, 5.0), 10.0, 20.0, pitch, EdgeInsets::ZERO);
            let top = t.horizon_cutoff_y().unwrap_or(0.0);
            for (x, y) in [(0.0, top), (412.0, 915.0), (206.0, 457.0), (0.0, 915.0)] {
                let m = t.screen_to_mercator(DVec2::new(x, y)).unwrap();
                let o = (m.to_dvec2() - t.center) * t.world_size;
                let c = t.clip * DVec4::new(o.x, o.y, 0.0, 1.0);
                let depth = c.z / c.w;
                assert!((0.0..=1.0).contains(&depth), "pitch {pitch} ({x}, {y}): depth {depth}");
            }
        }
    }

    #[test]
    fn visible_bounds_basic_and_antimeridian() {
        let t = transform(LngLat::new(0.0, 0.0), 2.0, 0.0, 0.0, EdgeInsets::ZERO);
        let b = t.visible_bounds();
        assert!((b.west + 412.0 / 2048.0 * 180.0).abs() < 1e-9, "{b:?}");
        assert!(b.north > 0.0 && b.south < 0.0);

        let t = transform(LngLat::new(179.0, 0.0), 5.0, 0.0, 0.0, EdgeInsets::ZERO);
        let b = t.visible_bounds();
        assert!(b.crosses_antimeridian(), "{b:?}");
        assert!(b.contains(LngLat::new(179.0, 0.0)) && b.contains(LngLat::new(-179.5, 0.0)));

        // 412 px of a 512 px world: 80% of the longitudes.
        let t = transform(LngLat::new(0.0, 0.0), 0.0, 0.0, 0.0, EdgeInsets::ZERO);
        let b = t.visible_bounds();
        assert!((b.east - 206.0 / 512.0 * 360.0).abs() < 1e-9 && b.west == -b.east, "{b:?}");
        assert!((b.north - MAX_LATITUDE).abs() < 1e-9);
        // More than a world: every longitude.
        let wide = Transform::new(Camera::default(), Viewport::new(1600.0, 400.0, 1.0));
        let b = wide.visible_bounds();
        assert_eq!((b.west, b.east), (-180.0, 180.0));
    }

    #[test]
    fn meters_per_pixel_matches_free_function() {
        let t = transform(LngLat::new(0.0, 45.0), 10.0, 0.0, 0.0, EdgeInsets::ZERO);
        assert_eq!(t.meters_per_pixel(45.0), meters_per_pixel(45.0, 10.0));
    }
}

//! Which tiles cover the view.

use glam::DVec2;

use crate::math::finite_clamp;
use crate::tile::{TileId, WrappedTileId};
use crate::transform::Transform;

/// A safety bound on the number of tiles one cover returns. Only reachable with extreme settings (for example a
/// source `min_zoom` far above the camera zoom); the cover then keeps the tiles nearest the centre.
pub const MAX_COVER_TILES: usize = 1 << 14;

/// Options for [`Transform::covering_tiles`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TileCoverOptions {
    /// The source's minimum zoom. Below it, `min_zoom` tiles are used (under-zoomed).
    pub min_zoom: u8,
    /// The source's maximum (data) zoom, e.g. 14. Above it, `max_zoom` tiles are over-zoomed.
    pub max_zoom: u8,
    /// Use `round(zoom)` instead of `floor(zoom)` for the data zoom (for raster sources).
    pub round_zoom: bool,
    /// Grow the viewport by this many logical px on every side (prefetch).
    pub margin_px: f64,
}

impl Default for TileCoverOptions {
    fn default() -> Self {
        Self { min_zoom: 0, max_zoom: 14, round_zoom: false, margin_px: 0.0 }
    }
}

impl Transform {
    /// The zoom level of the tiles [`covering_tiles`](Self::covering_tiles) returns:
    /// `clamp(floor(zoom), min_zoom, max_zoom)` (`round` with `round_zoom`), and at most [`TileId::MAX_Z`].
    #[must_use]
    pub fn data_zoom(&self, options: &TileCoverOptions) -> u8 {
        let zoom = self.camera().zoom;
        let z = if options.round_zoom { zoom.round() } else { zoom.floor() };
        let max = options.max_zoom.min(TileId::MAX_Z);
        let min = options.min_zoom.min(max);
        // `as` saturates, so negative zooms give 0.
        (z as u8).clamp(min, max)
    }

    /// The tiles at [`data_zoom`](Self::data_zoom) that intersect the visible ground, nearest first.
    ///
    /// The cover is exact for any bearing and pitch: it rasterises the ground polygon under the (margin-grown)
    /// viewport, clipped at the [`horizon_cutoff_y`](Self::horizon_cutoff_y), row by row. Every visible screen point
    /// lies in a returned tile; tiles that only touch the view's edge are left out. World copies are returned with
    /// their `wrap`, so the antimeridian needs no special handling. Tiles are sorted by distance from the camera
    /// centre (the centre of the padded viewport), ties broken by tile order, so the result is deterministic.
    #[must_use]
    pub fn covering_tiles(&self, options: &TileCoverOptions) -> Vec<WrappedTileId> {
        let mut tiles = Vec::new();
        self.covering_tiles_into(options, &mut tiles);
        tiles
    }

    /// [`covering_tiles`](Self::covering_tiles) into a reusable buffer (cleared first).
    pub fn covering_tiles_into(&self, options: &TileCoverOptions, out: &mut Vec<WrappedTileId>) {
        out.clear();
        let z = self.data_zoom(options);
        let Some(polygon) = self.visible_polygon(finite_clamp(options.margin_px, 0.0, 1.0e6, 0.0)) else {
            return;
        };
        let Some(n) = TileId::tiles_per_axis(z) else { return };
        let scale = f64::from(n);
        let poly = polygon.map(|p| p.to_dvec2() * scale);
        let center = self.center_mercator().to_dvec2() * scale;

        let (y_min, y_max) =
            poly.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), p| (lo.min(p.y), hi.max(p.y)));
        // Rows whose interior meets the polygon; tiles beyond the poles do not exist.
        let first_row = y_min.floor().max(0.0);
        let last_row = (y_max.ceil() - 1.0).min(scale - 1.0);
        if first_row > last_row {
            return;
        }
        let (first_row, last_row) = (first_row as u32, last_row as u32);

        // Column spans per row, and their total, to honour MAX_COVER_TILES.
        let mut spans = smallvec::SmallVec::<[(u32, i64, i64); 64]>::new();
        let mut total: u64 = 0;
        for row in first_row..=last_row {
            let Some((lo, hi)) = row_span(&poly, f64::from(row), f64::from(row) + 1.0) else { continue };
            let (x0, x1) = (lo.floor(), hi.ceil() - 1.0);
            if x0 > x1 {
                continue;
            }
            // Saturating casts: the polygon is bounded, this only guards absurd inputs.
            let (x0, x1) = (x0 as i64, x1 as i64);
            spans.push((row, x0, x1));
            total = total.saturating_add(x1.abs_diff(x0).saturating_add(1));
        }

        // With too many tiles, keep a disc around the centre that holds about the limit.
        let radius = (total > MAX_COVER_TILES as u64).then(|| (MAX_COVER_TILES as f64 / std::f64::consts::PI).sqrt());
        out.reserve(total.min(MAX_COVER_TILES as u64) as usize);
        for (row, mut x0, mut x1) in spans {
            if let Some(r) = radius {
                let dy = (f64::from(row) + 0.5 - center.y).abs();
                if dy > r {
                    continue;
                }
                let half = (r * r - dy * dy).sqrt();
                x0 = x0.max((center.x - half).floor() as i64);
                x1 = x1.min((center.x + half).ceil() as i64);
            }
            for x in x0..=x1 {
                if let Some(tile) = WrappedTileId::from_unwrapped(z, x, row) {
                    out.push(tile);
                }
            }
        }

        let distance = |t: &WrappedTileId| {
            let c = DVec2::new(t.unwrapped_x() as f64 + 0.5, f64::from(t.id.y) + 0.5);
            c.distance_squared(center)
        };
        out.sort_unstable_by(|a, b| distance(a).total_cmp(&distance(b)).then_with(|| a.cmp(b)));
        out.truncate(MAX_COVER_TILES);
    }
}

/// The `x` extent of a convex polygon within the band `y0 ≤ y ≤ y1`, or `None` if they do not meet.
fn row_span(poly: &[DVec2; 4], y0: f64, y1: f64) -> Option<(f64, f64)> {
    let (mut lo, mut hi) = (f64::INFINITY, f64::NEG_INFINITY);
    for (i, &a) in poly.iter().enumerate() {
        let b = poly[(i + 1) % poly.len()];
        // Clip the edge a→b to the band.
        let (mut t0, mut t1) = (0.0f64, 1.0f64);
        let dy = b.y - a.y;
        if dy == 0.0 {
            if a.y < y0 || a.y > y1 {
                continue;
            }
        } else {
            let (ta, tb) = ((y0 - a.y) / dy, (y1 - a.y) / dy);
            t0 = t0.max(ta.min(tb));
            t1 = t1.min(ta.max(tb));
            if t0 > t1 {
                continue;
            }
        }
        let (xa, xb) = (a.x + (b.x - a.x) * t0, a.x + (b.x - a.x) * t1);
        lo = lo.min(xa.min(xb));
        hi = hi.max(xa.max(xb));
    }
    (lo <= hi).then_some((lo, hi))
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;
    use crate::camera::{Camera, EdgeInsets, Viewport};
    use crate::coords::{LngLat, MercatorPoint};

    fn transform(center: LngLat, zoom: f64, bearing: f64, pitch: f64, padding: EdgeInsets) -> Transform {
        Transform::new(Camera { center, zoom, bearing, pitch, padding }, Viewport::new(412.0, 915.0, 2.625))
    }

    fn tile_of(z: u8, m: MercatorPoint) -> Option<WrappedTileId> {
        let n = f64::from(TileId::tiles_per_axis(z)?);
        if !(0.0..1.0).contains(&m.y) {
            return None;
        }
        WrappedTileId::from_unwrapped(z, (m.x * n).floor() as i64, (m.y * n).floor() as u32)
    }

    /// Whether a tile overlaps the visible viewport (below any cut-off), with a tolerance in px: either a screen
    /// sample lies in the tile (large tiles), or a point of the tile's outline projects on screen (slivers).
    fn tile_touches_screen(t: &Transform, tile: &WrappedTileId, tolerance: f64) -> bool {
        let origin = tile.mercator_origin();
        let s = tile.id.mercator_size();
        let (w, h) = (t.viewport().width, t.viewport().height);
        let top = t.horizon_cutoff_y().unwrap_or(0.0).max(0.0);
        let in_tile =
            |m: MercatorPoint| m.x >= origin.x && m.x <= origin.x + s && m.y >= origin.y && m.y <= origin.y + s;
        for i in 0..=40 {
            for j in 0..=80 {
                let p = DVec2::new(w * f64::from(i) / 40.0, top + (h - top) * f64::from(j) / 80.0);
                if t.screen_to_mercator(p).is_some_and(in_tile) {
                    return true;
                }
            }
        }
        let steps = 1024;
        for k in 0..=steps {
            let f = s * f64::from(k) / f64::from(steps);
            let outline = [
                MercatorPoint::new(origin.x + f, origin.y),
                MercatorPoint::new(origin.x + f, origin.y + s),
                MercatorPoint::new(origin.x, origin.y + f),
                MercatorPoint::new(origin.x + s, origin.y + f),
            ];
            for m in outline {
                if let Some(p) = t.mercator_to_screen_checked(m)
                    && p.x >= -tolerance
                    && p.x <= w + tolerance
                    && p.y >= top - tolerance
                    && p.y <= h + tolerance
                {
                    return true;
                }
            }
        }
        false
    }

    fn check_cover(t: &Transform, options: &TileCoverOptions) -> Vec<WrappedTileId> {
        let tiles = t.covering_tiles(options);
        let set: HashSet<_> = tiles.iter().copied().collect();
        assert_eq!(set.len(), tiles.len(), "duplicates");
        let z = t.data_zoom(options);
        assert!(tiles.iter().all(|t| t.id.z == z && t.id.is_valid()));

        // Every visible screen point lies in a returned tile.
        let (w, h) = (t.viewport().width, t.viewport().height);
        let top = t.horizon_cutoff_y().unwrap_or(0.0).max(0.0);
        for i in 0..=40 {
            for j in 0..=80 {
                // Inset by a hair: a point exactly on a tile edge that only touches the view is in no returned tile.
                let s = DVec2::new(
                    0.01 + (w - 0.02) * f64::from(i) / 40.0,
                    top + 0.01 + (h - top - 0.02) * f64::from(j) / 80.0,
                );
                let Some(m) = t.screen_to_mercator(s) else { panic!("no ground under {s}") };
                if let Some(tile) = tile_of(z, m) {
                    assert!(set.contains(&tile), "{s} -> {m:?} in {tile} not covered");
                }
            }
        }
        // Nothing returned is completely off screen.
        if options.margin_px == 0.0 {
            for tile in &tiles {
                assert!(tile_touches_screen(t, tile, 1.0), "{tile} is off screen");
            }
        }
        // Sorted by distance from the centre.
        let c = t.center_mercator().to_dvec2() * f64::from(1u32 << z);
        let d: Vec<f64> = tiles
            .iter()
            .map(|t| DVec2::new(t.unwrapped_x() as f64 + 0.5, f64::from(t.id.y) + 0.5).distance(c))
            .collect();
        assert!(d.windows(2).all(|w| w[0] <= w[1]), "not sorted by distance");
        tiles
    }

    #[test]
    fn flat_cover() {
        let t = transform(LngLat::new(-122.679, 45.519), 14.3, 0.0, 0.0, EdgeInsets::ZERO);
        let tiles = check_cover(&t, &TileCoverOptions::default());
        // 412×915 px at 1.23 px per tile px: 1–2 columns by 2–3 rows.
        assert!((2..=9).contains(&tiles.len()), "{}", tiles.len());
        assert_eq!(tiles[0].id, TileId::at(14, t.center_mercator()).unwrap());
    }

    #[test]
    fn rotated_and_pitched_cover() {
        let pads = [EdgeInsets::ZERO, EdgeInsets::new(120.0, 0.0, 214.0, 0.0)];
        for bearing in [0.0, 33.0, 90.0, -150.0] {
            for pitch in [0.0, 30.0, 60.0] {
                for pad in pads {
                    let t = transform(LngLat::new(13.4, 52.5), 12.7, bearing, pitch, pad);
                    check_cover(&t, &TileCoverOptions::default());
                }
            }
        }
    }

    #[test]
    fn steep_pitch_is_cut_off_and_bounded() {
        let t = transform(LngLat::new(13.4, 52.5), 15.0, 20.0, 85.0, EdgeInsets::new(600.0, 0.0, 0.0, 0.0));
        assert!(t.horizon_cutoff_y().is_some());
        let tiles = check_cover(&t, &TileCoverOptions { max_zoom: 16, ..Default::default() });
        assert!(tiles.len() < 400, "{}", tiles.len());
    }

    #[test]
    fn antimeridian_cover() {
        let t = transform(LngLat::new(179.9, -17.0), 9.0, 45.0, 40.0, EdgeInsets::ZERO);
        let tiles = check_cover(&t, &TileCoverOptions::default());
        assert!(tiles.iter().any(|t| t.wrap == 0) && tiles.iter().any(|t| t.wrap == 1), "{tiles:?}");
        let t = transform(LngLat::new(-179.9, 0.0), 9.0, 0.0, 0.0, EdgeInsets::ZERO);
        let tiles = check_cover(&t, &TileCoverOptions::default());
        assert!(tiles.iter().any(|t| t.wrap == -1));
    }

    #[test]
    fn world_copies_at_low_zoom() {
        let t = Transform::new(Camera::new(LngLat::new(0.0, 0.0), 0.0), Viewport::new(1600.0, 400.0, 1.0));
        let tiles = check_cover(&t, &TileCoverOptions::default());
        let wraps: HashSet<_> = tiles.iter().map(|t| t.wrap).collect();
        assert_eq!(wraps, HashSet::from([-2, -1, 0, 1, 2]));
        assert!(tiles.iter().all(|t| t.id == TileId::ROOT));
        assert_eq!(tiles[0].wrap, 0);
    }

    #[test]
    fn overzoom_and_zoom_rules() {
        let t = transform(LngLat::new(-122.679, 45.519), 21.6, 0.0, 0.0, EdgeInsets::ZERO);
        let options = TileCoverOptions { max_zoom: 14, ..Default::default() };
        assert_eq!(t.data_zoom(&options), 14);
        let tiles = check_cover(&t, &options);
        assert!((1..=2).contains(&tiles.len()), "{tiles:?}");
        assert_eq!(t.data_zoom(&TileCoverOptions { round_zoom: true, max_zoom: 22, ..Default::default() }), 22);
        assert_eq!(t.data_zoom(&TileCoverOptions { max_zoom: 22, ..Default::default() }), 21);
        let low = transform(LngLat::default(), 2.2, 0.0, 0.0, EdgeInsets::ZERO);
        assert_eq!(low.data_zoom(&TileCoverOptions { min_zoom: 4, max_zoom: 14, ..Default::default() }), 4);
        assert_eq!(low.data_zoom(&TileCoverOptions { min_zoom: 9, max_zoom: 3, ..Default::default() }), 3);
        assert_eq!(low.data_zoom(&TileCoverOptions { min_zoom: 0, max_zoom: 255, ..Default::default() }), 2);
    }

    #[test]
    fn margin_adds_ring() {
        let t = transform(LngLat::new(8.0, 47.0), 13.5, 0.0, 0.0, EdgeInsets::ZERO);
        let base: HashSet<_> = t.covering_tiles(&TileCoverOptions::default()).into_iter().collect();
        let more = check_cover(&t, &TileCoverOptions { margin_px: 512.0, ..Default::default() });
        assert!(more.len() > base.len());
        assert!(base.iter().all(|t| more.contains(t)));
    }

    #[test]
    fn huge_underzoom_is_bounded() {
        let t = Transform::new(Camera::new(LngLat::new(0.0, 0.0), 0.0), Viewport::new(4000.0, 4000.0, 1.0));
        let options = TileCoverOptions { min_zoom: 14, max_zoom: 14, ..Default::default() };
        let tiles = t.covering_tiles(&options);
        assert!(!tiles.is_empty() && tiles.len() <= MAX_COVER_TILES);
        let c = t.center_mercator().to_dvec2() * f64::from(1u32 << 14);
        let first = DVec2::new(tiles[0].unwrapped_x() as f64 + 0.5, f64::from(tiles[0].id.y) + 0.5);
        assert!(first.distance(c) < 1.0);
    }

    #[test]
    fn nothing_visible() {
        // Padding pushes the centre so far down that the whole viewport is above the cut-off.
        let t = transform(LngLat::default(), 5.0, 0.0, 85.0, EdgeInsets::new(16_000.0, 0.0, 0.0, 0.0));
        assert!(t.covering_tiles(&TileCoverOptions::default()).is_empty());
    }
}

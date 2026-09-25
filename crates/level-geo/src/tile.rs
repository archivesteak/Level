//! Tile addressing: canonical tiles and their horizontal world copies.

use std::fmt;

use glam::DVec2;

use crate::coords::{LngLatBounds, MercatorPoint};

/// A tile in the XYZ scheme: `x` grows eastward and `y` southward, both in `0..2^z`.
///
/// Fields are public so tiles can be written as literals and matched on. [`TileId::new`] validates; every method is
/// total and never panics, even on an invalid literal (they return `None` or a best-effort value, as documented).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TileId {
    /// Zoom level.
    pub z: u8,
    /// Column, `0..2^z`, west to east.
    pub x: u32,
    /// Row, `0..2^z`, north to south.
    pub y: u32,
}

impl TileId {
    /// The deepest supported zoom level. Coordinates at this level still fit `u32`, and their children do not exist.
    pub const MAX_Z: u8 = 30;

    /// The single tile at zoom 0.
    pub const ROOT: Self = Self { z: 0, x: 0, y: 0 };

    /// Creates a tile, or `None` if `z > MAX_Z` or `x` or `y` is out of range for `z`.
    #[must_use]
    pub const fn new(z: u8, x: u32, y: u32) -> Option<Self> {
        let tile = Self { z, x, y };
        if tile.is_valid() { Some(tile) } else { None }
    }

    /// The number of tiles along each axis at zoom `z` (`2^z`), or `None` if `z > MAX_Z`.
    #[must_use]
    pub const fn tiles_per_axis(z: u8) -> Option<u32> {
        if z > Self::MAX_Z { None } else { Some(1u32 << z) }
    }

    /// Whether `z <= MAX_Z` and `x`, `y` are in `0..2^z`.
    #[must_use]
    pub const fn is_valid(&self) -> bool {
        match Self::tiles_per_axis(self.z) {
            Some(n) => self.x < n && self.y < n,
            None => false,
        }
    }

    /// The tile at zoom `z` containing the Mercator point, with `x` wrapped into the primary world. Returns `None`
    /// for `z > MAX_Z` or a point that is not finite or lies beyond the poles (`y` outside `0..=1`).
    #[must_use]
    pub fn at(z: u8, point: MercatorPoint) -> Option<Self> {
        let n = f64::from(Self::tiles_per_axis(z)?);
        if !point.is_finite() || !(0.0..=1.0).contains(&point.y) {
            return None;
        }
        let p = point.wrapped();
        // `as` saturates; `min` keeps the bottom and right edges inside the last row and column.
        let x = ((p.x * n).floor() as u32).min(n as u32 - 1);
        let y = ((p.y * n).floor() as u32).min(n as u32 - 1);
        Some(Self { z, x, y })
    }

    /// The tile one level up, or `None` at zoom 0.
    #[must_use]
    pub const fn parent(&self) -> Option<Self> {
        if self.z == 0 { None } else { Some(Self { z: self.z - 1, x: self.x >> 1, y: self.y >> 1 }) }
    }

    /// The ancestor at zoom `z` (the tile itself when `z == self.z`), or `None` if `z > self.z`.
    #[must_use]
    pub const fn ancestor(&self, z: u8) -> Option<Self> {
        if z > self.z {
            return None;
        }
        let shift = self.z - z;
        // Shifting a u32 by 32 or more would overflow; any such ancestor of a valid tile is (0, 0).
        if shift >= 32 {
            Some(Self { z, x: 0, y: 0 })
        } else {
            Some(Self { z, x: self.x >> shift, y: self.y >> shift })
        }
    }

    /// The four tiles one level down, in the order north-west, north-east, south-west, south-east. `None` when
    /// `z >= MAX_Z` or the tile is invalid.
    #[must_use]
    pub const fn children(&self) -> Option<[Self; 4]> {
        if self.z >= Self::MAX_Z || !self.is_valid() {
            return None;
        }
        let (z, x, y) = (self.z + 1, self.x * 2, self.y * 2);
        Some([Self { z, x, y }, Self { z, x: x + 1, y }, Self { z, x, y: y + 1 }, Self { z, x: x + 1, y: y + 1 }])
    }

    /// Whether `self` is `other` or one of its ancestors.
    #[must_use]
    pub const fn contains(&self, other: &Self) -> bool {
        match other.ancestor(self.z) {
            Some(a) => a.x == self.x && a.y == self.y,
            None => false,
        }
    }

    /// The tile's size in normalised Mercator units (`1 / 2^z`).
    #[must_use]
    pub fn mercator_size(&self) -> f64 {
        (-f64::from(self.z)).exp2()
    }

    /// North-west and south-east corners in normalised Mercator.
    #[must_use]
    pub fn mercator_bounds(&self) -> (MercatorPoint, MercatorPoint) {
        let s = self.mercator_size();
        let (x, y) = (f64::from(self.x) * s, f64::from(self.y) * s);
        (MercatorPoint::new(x, y), MercatorPoint::new(x + s, y + s))
    }

    /// The tile's geographic bounds.
    #[must_use]
    pub fn bounds(&self) -> LngLatBounds {
        let (nw, se) = self.mercator_bounds();
        let (nw, se) = (nw.to_lng_lat(), se.to_lng_lat());
        LngLatBounds::from_edges(nw.lng, se.lat, se.lng, nw.lat)
    }
}

impl fmt::Display for TileId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}/{}", self.z, self.x, self.y)
    }
}

/// A tile in a particular horizontal copy of the world: `wrap = 0` is the primary world, `-1` the copy to its west,
/// `1` the copy to its east. Used wherever the antimeridian is visible.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct WrappedTileId {
    /// World copy, 0 for the primary world.
    pub wrap: i32,
    /// The canonical tile (its data is the same in every copy).
    pub id: TileId,
}

impl From<TileId> for WrappedTileId {
    #[inline]
    fn from(id: TileId) -> Self {
        Self { wrap: 0, id }
    }
}

impl WrappedTileId {
    /// Creates a wrapped tile.
    #[inline]
    #[must_use]
    pub const fn new(wrap: i32, id: TileId) -> Self {
        Self { wrap, id }
    }

    /// Creates a wrapped tile from an unwrapped column `x` (any integer). `None` if `z > MAX_Z`, `y` is out of
    /// range, or the copy index does not fit `i32`.
    #[must_use]
    pub fn from_unwrapped(z: u8, x: i64, y: u32) -> Option<Self> {
        let n = i64::from(TileId::tiles_per_axis(z)?);
        let wrap = i32::try_from(x.div_euclid(n)).ok()?;
        let id = TileId::new(z, u32::try_from(x.rem_euclid(n)).ok()?, y)?;
        Some(Self { wrap, id })
    }

    /// The column counted from the primary world's west edge: `x + wrap · 2^z`.
    #[must_use]
    pub fn unwrapped_x(&self) -> i64 {
        let n = TileId::tiles_per_axis(self.id.z).map_or(0, i64::from);
        i64::from(self.id.x) + i64::from(self.wrap) * n
    }

    /// The north-west corner in normalised Mercator, including the world copy's offset.
    #[must_use]
    pub fn mercator_origin(&self) -> DVec2 {
        let s = self.id.mercator_size();
        DVec2::new(f64::from(self.wrap) + f64::from(self.id.x) * s, f64::from(self.id.y) * s)
    }

    /// The parent tile in the same world copy, or `None` at zoom 0.
    #[must_use]
    pub fn parent(&self) -> Option<Self> {
        Some(Self { wrap: self.wrap, id: self.id.parent()? })
    }

    /// The four children in the same world copy (see [`TileId::children`]).
    #[must_use]
    pub fn children(&self) -> Option<[Self; 4]> {
        Some(self.id.children()?.map(|id| Self { wrap: self.wrap, id }))
    }
}

impl fmt::Display for WrappedTileId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.wrap == 0 { write!(f, "{}", self.id) } else { write!(f, "{}@{}", self.id, self.wrap) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coords::LngLat;

    #[test]
    fn validation() {
        assert!(TileId::new(0, 0, 0).is_some());
        assert!(TileId::new(0, 1, 0).is_none());
        assert!(TileId::new(3, 7, 7).is_some());
        assert!(TileId::new(3, 8, 0).is_none());
        assert!(TileId::new(31, 0, 0).is_none());
        assert!(TileId::new(30, (1 << 30) - 1, 0).is_some());
        assert!(!TileId { z: 200, x: 0, y: 0 }.is_valid());
    }

    #[test]
    fn hierarchy() {
        let t = TileId::new(14, 2621, 5718).unwrap();
        let p = t.parent().unwrap();
        assert_eq!(p, TileId { z: 13, x: 1310, y: 2859 });
        assert!(p.children().unwrap().contains(&t));
        assert!(p.contains(&t) && t.contains(&t) && !t.contains(&p));
        assert_eq!(t.ancestor(0), Some(TileId::ROOT));
        assert_eq!(t.ancestor(15), None);
        assert_eq!(TileId::ROOT.parent(), None);
        assert_eq!(TileId { z: 30, x: 0, y: 0 }.children(), None);
        assert_eq!(TileId { z: 2, x: 9, y: 0 }.children(), None);
        // Invalid literals never panic.
        let bad = TileId { z: 255, x: u32::MAX, y: u32::MAX };
        assert_eq!(bad.ancestor(0), Some(TileId::ROOT));
        let _ = (bad.bounds(), bad.mercator_bounds(), bad.parent(), WrappedTileId::from(bad).mercator_origin());
        assert_eq!(WrappedTileId::from(bad).unwrapped_x(), i64::from(u32::MAX));
    }

    #[test]
    fn bounds_and_lookup() {
        let t = TileId::new(1, 1, 0).unwrap();
        let b = t.bounds();
        assert!((b.west - 0.0).abs() < 1e-12 && (b.east - 180.0).abs() < 1e-12);
        assert!(b.south.abs() < 1e-12 && (b.north - crate::MAX_LATITUDE).abs() < 1e-9);
        let p = LngLat::new(-122.679, 45.519).to_mercator();
        let t = TileId::at(14, p).unwrap();
        assert_eq!((t.x, t.y), (2608, 5860));
        assert_eq!(TileId::at(3, MercatorPoint::new(1.0, 1.0)), TileId::new(3, 0, 7));
        assert_eq!(TileId::at(3, MercatorPoint::new(0.5, 1.5)), None);
    }

    #[test]
    fn wrapping() {
        let w = WrappedTileId::from_unwrapped(2, -1, 1).unwrap();
        assert_eq!(w, WrappedTileId::new(-1, TileId { z: 2, x: 3, y: 1 }));
        assert_eq!(w.unwrapped_x(), -1);
        assert_eq!(w.mercator_origin(), DVec2::new(-0.25, 0.25));
        assert_eq!(WrappedTileId::from_unwrapped(2, 9, 0).unwrap().wrap, 2);
        assert_eq!(w.to_string(), "2/3/1@-1");
        assert_eq!(w.parent().unwrap(), WrappedTileId::new(-1, TileId { z: 1, x: 1, y: 0 }));
        assert!(w.children().unwrap().iter().all(|c| c.wrap == -1));
        assert_eq!(WrappedTileId::from_unwrapped(2, 0, 4), None);
        assert_eq!(WrappedTileId::from_unwrapped(0, i64::MAX, 0), None);
    }
}

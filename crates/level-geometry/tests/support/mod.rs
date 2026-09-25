//! Test support: an MVT fixture reader, CPU rasterisers and a reference model of stroked lines.
//!
//! Every test binary compiles all of it but uses only part of it.
#![allow(dead_code)]

pub mod mvt;
pub mod raster;
pub mod stroke;

use level_geometry::{FillBuffers, LineBuffers};

/// Checks the structural invariants of fill output appended as `range`, from `indices_from` in the index buffer:
/// whole triangles, indices inside the appended range, and positive winding.
pub fn check_fill_structure(out: &FillBuffers, range: &std::ops::Range<u32>, indices_from: usize) {
    let idx = &out.indices[indices_from..];
    assert_eq!(idx.len() % 3, 0, "whole triangles");
    assert_eq!(out.vertices.len(), range.end as usize, "range ends at the buffer end");
    for t in idx.chunks_exact(3) {
        for &i in t {
            assert!(range.contains(&i), "index {i} outside the appended range {range:?}");
        }
        let [a, b, c] = [t[0], t[1], t[2]].map(|i| {
            let v = out.vertices[i as usize];
            [i64::from(v[0]), i64::from(v[1])]
        });
        let area2 = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
        assert!(area2 > 0, "triangle {t:?} has non-positive winding ({area2})");
    }
}

/// Checks the structural invariants of line output appended as `range`, from `indices_from` in the index buffer:
/// whole triangles, indices inside the appended range, every appended vertex used, side values, extrusion lengths
/// within `max_extrude` (in units of 63), and positive winding at every width.
pub fn check_line_structure(out: &LineBuffers, range: &std::ops::Range<u32>, indices_from: usize, max_extrude: f64) {
    let idx = &out.indices[indices_from..];
    assert_eq!(idx.len() % 3, 0, "whole triangles");
    assert_eq!(out.vertices.len(), range.end as usize, "range ends at the buffer end");
    for v in &out.vertices[range.start as usize..] {
        let len = f64::from(v.extrude[0]).hypot(f64::from(v.extrude[1]));
        assert!(len <= max_extrude * 63.0 + 1e-9, "extrusion {:?} longer than {max_extrude}", v.extrude);
        assert!(matches!(v.side, -1..=1), "side {}", v.side);
        assert_eq!(v.side == 0, v.extrude == [0, 0], "centre vertices, and only they, have side 0: {v:?}");
        assert!(v.dist.is_finite() && v.dist >= 0.0, "dist {}", v.dist);
        assert_eq!(v.flags & !0b111, 0, "unknown flags {:#x}", v.flags);
    }
    let mut used = vec![false; range.len()];
    for &i in idx {
        if range.contains(&i) {
            used[(i - range.start) as usize] = true;
        }
    }
    if let Some(unused) = used.iter().position(|&u| !u) {
        panic!("vertex {} is not used by any triangle", range.start as usize + unused);
    }
    for t in idx.chunks_exact(3) {
        for &i in t {
            assert!(range.contains(&i), "index {i} outside the appended range {range:?}");
        }
        // Winding must hold at any width: check a thin, a typical and a very wide line.
        for hw in [0.5, 20.0, 4000.0] {
            let [a, b, c] = [t[0], t[1], t[2]].map(|i| {
                let v = out.vertices[i as usize];
                let k = hw / 63.0;
                [f64::from(v.pos[0]) + f64::from(v.extrude[0]) * k, f64::from(v.pos[1]) + f64::from(v.extrude[1]) * k]
            });
            let area2 = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
            assert!(area2 > 0.0, "triangle {t:?} has non-positive winding ({area2}) at half-width {hw}");
        }
    }
}

//! Cross-tile symbol ids: a label keeps its id when zooming in and out, when a fallback parent is replaced by its
//! children, when neighbours load and when its tile is rebuilt; different labels (and different sources) never share
//! an id.

use level_core::placement::{CrossTileIndex, MATCH_DISTANCE_PX, TileSymbol};
use level_geo::{MercatorPoint, TILE_SIZE, TileId, WrappedTileId};

/// The source most tests index their tiles under.
const SRC: u32 = 7;

fn tile(z: u8, x: u32, y: u32) -> WrappedTileId {
    WrappedTileId::new(0, TileId::new(z, x, y).unwrap())
}

/// One logical px at zoom `z`, in world units.
fn px(z: u8) -> f64 {
    1.0 / (TILE_SIZE * f64::from(z).exp2())
}

/// A point at fractions `(fx, fy)` across a tile.
fn inside(t: WrappedTileId, fx: f64, fy: f64) -> [f64; 2] {
    let s = t.id.mercator_size();
    [(f64::from(t.id.x) + fx) * s, (f64::from(t.id.y) + fy) * s]
}

fn label(key: u64, anchor: [f64; 2]) -> TileSymbol {
    TileSymbol { layer: 3, key, anchor }
}

fn moved(s: TileSymbol, dx: f64, dy: f64) -> TileSymbol {
    TileSymbol { anchor: [s.anchor[0] + dx, s.anchor[1] + dy], ..s }
}

/// Five labels of a z14 tile, and the same five as its children have them: each in the child that contains it, its
/// anchor moved by up to 3 px at z14 (children are generalised differently), plus a label only the children have.
fn family() -> (WrappedTileId, Vec<TileSymbol>, [WrappedTileId; 4], [Vec<TileSymbol>; 4]) {
    let parent = tile(14, 2608, 5860);
    let labels: Vec<TileSymbol> = [(0.2, 0.3), (0.7, 0.2), (0.3, 0.8), (0.8, 0.9), (0.51, 0.52)]
        .iter()
        .enumerate()
        .map(|(i, &(fx, fy))| label(100 + i as u64, inside(parent, fx, fy)))
        .collect();
    let children = parent.children().unwrap();
    let mut theirs: [Vec<TileSymbol>; 4] = Default::default();
    let drift = [(2.0, -1.0), (-2.5, 1.5), (0.0, 3.0), (1.0, 1.0), (-2.0, -2.0)];
    for (s, &(dx, dy)) in labels.iter().zip(&drift) {
        let s = moved(*s, dx * px(14), dy * px(14));
        let containing = TileId::at(15, MercatorPoint::new(s.anchor[0], s.anchor[1])).unwrap();
        theirs[children.iter().position(|c| c.id == containing).unwrap()].push(s);
    }
    theirs[0].push(label(999, inside(children[0], 0.5, 0.5)));
    (parent, labels, children, theirs)
}

/// The id each key got in a set of (symbols, ids).
fn ids_by_key(pairs: &[(&[TileSymbol], &[u32])]) -> Vec<(u64, u32)> {
    let mut out: Vec<(u64, u32)> =
        pairs.iter().flat_map(|(symbols, ids)| symbols.iter().map(|s| s.key).zip(ids.iter().copied())).collect();
    out.sort_unstable();
    out
}

#[test]
fn zooming_in_keeps_ids() {
    let (parent, labels, children, theirs) = family();
    let mut index = CrossTileIndex::new();
    let parent_ids = index.add_tile(SRC, parent, &labels).to_vec();
    assert_eq!(parent_ids.len(), 5);
    let mut child_ids = Vec::new();
    for (child, symbols) in children.iter().zip(&theirs) {
        child_ids.push(index.add_tile(SRC, *child, symbols).to_vec());
    }
    let pairs: Vec<(&[TileSymbol], &[u32])> =
        theirs.iter().zip(&child_ids).map(|(s, i)| (s.as_slice(), i.as_slice())).collect();
    let children_by_key = ids_by_key(&pairs);
    let parent_by_key = ids_by_key(&[(&labels, &parent_ids)]);
    for (key, id) in &parent_by_key {
        assert!(children_by_key.contains(&(*key, *id)), "label {key} kept its id");
    }
    let new = children_by_key.iter().find(|(key, _)| *key == 999).unwrap().1;
    assert!(!parent_ids.contains(&new), "a label only the children have is new");
    // The parent goes (zoom-in done): the ids live on in the children.
    assert!(index.remove_tile(SRC, parent));
    assert!(parent_ids.iter().all(|&id| index.is_alive(id)));
    assert_eq!(index.id_count(), 6);
}

#[test]
fn zooming_out_keeps_ids() {
    let (parent, labels, children, theirs) = family();
    let mut index = CrossTileIndex::new();
    let mut child_ids = Vec::new();
    for (child, symbols) in children.iter().zip(&theirs) {
        child_ids.push(index.add_tile(SRC, *child, symbols).to_vec());
    }
    let parent_ids = index.add_tile(SRC, parent, &labels).to_vec();
    let pairs: Vec<(&[TileSymbol], &[u32])> =
        theirs.iter().zip(&child_ids).map(|(s, i)| (s.as_slice(), i.as_slice())).collect();
    let children_by_key = ids_by_key(&pairs);
    for (key, id) in ids_by_key(&[(&labels, &parent_ids)]) {
        assert!(children_by_key.contains(&(key, id)), "label {key} kept its id");
    }
    for child in children {
        index.remove_tile(SRC, child);
    }
    assert!(parent_ids.iter().all(|&id| index.is_alive(id)));
    assert_eq!(index.id_count(), 5, "the children-only label retired with them");
    // Two levels at once: grandchildren against the z14 tile, with the tolerance of z14.
    let grandchild = children[3].children().unwrap()[0];
    let near = moved(labels[3], 3.5 * px(14), 0.0);
    let far = TileSymbol { anchor: inside(grandchild, 0.9, 0.9), ..labels[3] };
    let ids = index.add_tile(SRC, grandchild, &[near, far]).to_vec();
    assert_eq!(ids[0], parent_ids[3]);
    assert!(!parent_ids.contains(&ids[1]));
}

#[test]
fn a_fallback_parent_hands_its_ids_to_its_children() {
    // A z13 parent drawn while its z14 children load, one by one; then it goes.
    let (_, _, children, theirs) = family();
    let parent = children[0].parent().unwrap().parent().unwrap();
    let parent_labels: Vec<TileSymbol> = theirs.iter().flatten().map(|s| moved(*s, 0.0, -px(13))).collect();
    let mut index = CrossTileIndex::new();
    let parent_ids = index.add_tile(SRC, parent, &parent_labels).to_vec();
    let mut kept = Vec::new();
    for (child, symbols) in children.iter().zip(&theirs) {
        let ids = index.add_tile(SRC, *child, symbols).to_vec();
        for (s, id) in symbols.iter().zip(&ids) {
            let i = parent_labels.iter().position(|p| p.key == s.key).unwrap();
            assert_eq!(*id, parent_ids[i], "label {} kept its id", s.key);
            kept.push(*id);
        }
    }
    assert_eq!(kept.len(), parent_ids.len());
    index.remove_tile(SRC, parent);
    assert!(parent_ids.iter().all(|&id| index.is_alive(id)));
    assert_eq!(index.tile_count(), 4);
}

#[test]
fn loading_neighbours_changes_no_ids() {
    let a = tile(14, 2608, 5860);
    let b = tile(14, 2609, 5860);
    let mut index = CrossTileIndex::new();
    let labels = [label(1, inside(a, 0.5, 0.5)), label(2, inside(a, 0.998, 0.5))];
    let a_ids = index.add_tile(SRC, a, &labels).to_vec();
    // The neighbour has its own labels, one with the same key just across the border, 2 px from a's (odd data).
    let across = label(2, [inside(b, 0.0, 0.5)[0] + px(14), labels[1].anchor[1]]);
    let b_ids = index.add_tile(SRC, b, &[across, label(3, inside(b, 0.5, 0.5))]).to_vec();
    assert_eq!(index.ids(SRC, a), Some(a_ids.as_slice()));
    assert!(b_ids.iter().all(|id| !a_ids.contains(id)), "tiles of one zoom never share ids");
    // Their parent: its label 2 takes the nearer of the two.
    let parent = a.parent().unwrap();
    let ids = index.add_tile(SRC, parent, &[labels[1]]).to_vec();
    assert_eq!(ids, [a_ids[1]]);
}

#[test]
fn a_rebuilt_tile_keeps_its_ids() {
    let t = tile(15, 5217, 11720);
    let mut index = CrossTileIndex::new();
    let before = [label(1, inside(t, 0.1, 0.1)), label(2, inside(t, 0.5, 0.5)), label(3, inside(t, 0.9, 0.9))];
    let old = index.add_tile(SRC, t, &before).to_vec();
    // Rebuilt (for another evaluation zoom, say): label 2 gone, a new label 4, the others in a new order.
    let after = [before[2], label(4, inside(t, 0.3, 0.7)), before[0]];
    let new = index.add_tile(SRC, t, &after).to_vec();
    assert_eq!((new[0], new[2]), (old[2], old[0]));
    assert!(!old.contains(&new[1]));
    assert!(!index.is_alive(old[1]), "the dropped label's id retired");
    assert_eq!((index.tile_count(), index.id_count()), (1, 3));
    // Rebuilding with the same labels changes nothing.
    assert_eq!(index.add_tile(SRC, t, &after), new.as_slice());
}

#[test]
fn different_keys_or_layers_never_match() {
    let parent = tile(12, 652, 1465);
    let child = parent.children().unwrap()[1];
    let at = inside(child, 0.5, 0.5);
    let mut index = CrossTileIndex::new();
    let parent_ids = index.add_tile(SRC, parent, &[label(1, at), TileSymbol { layer: 4, key: 2, anchor: at }]).to_vec();
    let others = [label(2, at), TileSymbol { layer: 5, key: 2, anchor: at }, label(1, at)];
    let ids = index.add_tile(SRC, child, &others).to_vec();
    assert!(!parent_ids.contains(&ids[0]) && !parent_ids.contains(&ids[1]));
    assert_eq!(ids[2], parent_ids[0]);
}

#[test]
fn anchors_match_within_4_px_at_the_coarser_zoom() {
    assert_eq!(MATCH_DISTANCE_PX, 4.0);
    // The same distance in px at every zoom: the world distance halves with each level.
    for parent in [tile(4, 2, 5), tile(14, 2608, 5860), tile(20, 2608 << 6, 5860 << 6)] {
        let z = parent.id.z;
        let child = parent.children().unwrap()[0];
        let base = label(1, inside(child, 0.4, 0.4));
        for (d, matches) in [(0.0, true), (3.9, true), (4.1, false), (6.0, false)] {
            for (dx, dy) in [(1.0, 0.0), (0.0, -1.0), (0.6, 0.8)] {
                let shifted = moved(base, d * dx * px(z), d * dy * px(z));
                // Parent first (zooming in), and child first (zooming out).
                for parent_first in [true, false] {
                    let mut index = CrossTileIndex::new();
                    let (a, b) = if parent_first { (parent, child) } else { (child, parent) };
                    let first = index.add_tile(SRC, a, &[base]).to_vec();
                    let second = index.add_tile(SRC, b, &[shifted]).to_vec();
                    let what = format!("z{z}: {d} px along ({dx}, {dy}), parent first: {parent_first}");
                    assert_eq!(first == second, matches, "{what}");
                }
            }
        }
    }
}

#[test]
fn the_nearest_label_wins_and_each_id_is_taken_once_per_zoom() {
    let parent = tile(14, 2608, 5860);
    let children = parent.children().unwrap();
    let mut index = CrossTileIndex::new();
    // Two "Main St" labels 3 px apart in the parent (as along a street), matched by the nearest.
    let first = label(7, inside(children[0], 0.5, 0.5));
    let second = moved(first, 3.0 * px(14), 0.0);
    let parent_ids = index.add_tile(SRC, parent, &[first, second]).to_vec();
    let ids = index.add_tile(SRC, children[0], &[moved(second, 0.5 * px(14), 0.0)]).to_vec();
    assert_eq!(ids, [parent_ids[1]]);
    // Another child has the same label twice more (odd data). The nearest parent label's id is taken at z15, so the
    // first copy gets the other parent label's (still within 4 px) and the second a fresh id.
    let copies = [moved(second, 0.4 * px(14), 0.0), moved(second, 0.2 * px(14), 0.0)];
    let ids = index.add_tile(SRC, children[1], &copies).to_vec();
    assert_eq!(ids[0], parent_ids[0]);
    assert!(!parent_ids.contains(&ids[1]));
}

#[test]
fn world_copies_are_separate() {
    let t = TileId::new(14, 2608, 5860).unwrap();
    let labels = [label(1, [0.1, 0.1])];
    let mut index = CrossTileIndex::new();
    let home = index.add_tile(SRC, WrappedTileId::new(0, t), &labels).to_vec();
    let east = index.add_tile(SRC, WrappedTileId::new(1, t), &labels).to_vec();
    assert_ne!(home, east);
    let child = WrappedTileId::new(1, t.children().unwrap()[0]);
    assert_eq!(index.add_tile(SRC, child, &labels), east.as_slice());
}

#[test]
fn sources_share_one_id_space_and_never_match() {
    // Two vector sources showing the same tile, with labels that would match if they were one source.
    let (parent, labels, children, theirs) = family();
    let mut index = CrossTileIndex::new();
    let a = index.add_tile(1, parent, &labels).to_vec();
    let b = index.add_tile(2, parent, &labels).to_vec();
    assert!(a.iter().all(|id| !b.contains(id)), "one id space: no id is handed out twice");
    assert_eq!((index.ids(1, parent), index.ids(2, parent)), (Some(a.as_slice()), Some(b.as_slice())));
    // Each source's children match their own parent only.
    let a_child = index.add_tile(1, children[0], &theirs[0]).to_vec();
    let b_child = index.add_tile(2, children[0], &theirs[0]).to_vec();
    let kept = |child: &[u32], parent: &[u32]| child.iter().filter(|id| parent.contains(id)).count();
    assert_eq!(kept(&a_child, &a), theirs[0].len() - 1);
    assert_eq!(kept(&b_child, &b), theirs[0].len() - 1);
    assert_eq!(kept(&a_child, &b) + kept(&b_child, &a), 0);
    // Removing one source's tile leaves the other's alone.
    index.remove_tile(2, parent);
    index.remove_tile(2, children[0]);
    assert_eq!(index.ids(1, parent), Some(a.as_slice()));
    assert!(a.iter().all(|&id| index.is_alive(id)) && b.iter().all(|&id| !index.is_alive(id)));
    assert_eq!(index.ids(2, parent), None);
    assert!(!index.remove_tile(3, parent), "never indexed under that source");
}

#[test]
fn removing_tiles_retires_ids() {
    let (parent, labels, children, theirs) = family();
    let mut index = CrossTileIndex::new();
    let ids = index.add_tile(SRC, parent, &labels).to_vec();
    index.add_tile(SRC, children[0], &theirs[0]);
    assert!(!index.remove_tile(SRC, children[1]), "not indexed");
    index.remove_tile(SRC, parent);
    let alive: Vec<bool> = ids.iter().map(|&id| index.is_alive(id)).collect();
    // Only the labels the remaining child has live on.
    let in_child: Vec<bool> = labels.iter().map(|l| theirs[0].iter().any(|s| s.key == l.key)).collect();
    assert_eq!(alive, in_child);
    index.remove_tile(SRC, children[0]);
    assert_eq!((index.tile_count(), index.id_count()), (0, 0));
    assert!(ids.iter().all(|&id| !index.is_alive(id)));
    // Ids aren't handed out again soon: retired ids may still be fading out.
    let fresh = index.add_tile(SRC, parent, &labels).to_vec();
    assert!(fresh.iter().all(|id| !ids.contains(id)));
    index.clear();
    assert_eq!(index.id_count(), 0);
    assert!(index.add_tile(SRC, parent, &labels).iter().all(|id| !fresh.contains(id)));
}

#[test]
fn labels_without_a_finite_anchor_get_fresh_ids() {
    let parent = tile(14, 2608, 5860);
    let child = parent.children().unwrap()[0];
    let mut index = CrossTileIndex::new();
    let a = index.add_tile(SRC, parent, &[label(1, [f64::NAN, 0.5])]).to_vec();
    let b = index.add_tile(SRC, child, &[label(1, [f64::NAN, 0.5])]).to_vec();
    assert_ne!(a, b);
}

#[test]
fn the_same_operations_give_the_same_ids() {
    let run = || {
        let (parent, labels, children, theirs) = family();
        let mut index = CrossTileIndex::new();
        let mut out = Vec::new();
        out.push(index.add_tile(SRC, parent, &labels).to_vec());
        for (c, s) in children.iter().zip(&theirs).rev() {
            out.push(index.add_tile(SRC, *c, s).to_vec());
        }
        index.remove_tile(SRC, parent);
        out.push(index.add_tile(SRC, parent, &labels).to_vec());
        index.remove_tile(SRC, children[2]);
        out.push(index.add_tile(SRC, children[2], &theirs[2]).to_vec());
        out
    };
    assert_eq!(run(), run());
}

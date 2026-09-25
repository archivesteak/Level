//! Glyph atlas: allocation, uploads, eviction, pinning, page overflow and sharing between threads.

mod common;

use std::sync::Mutex;

use common::fonts;
use level_text::{
    AtlasConfig, AtlasEntry, AtlasError, FontId, GlyphAtlas, GlyphBitmap, GlyphKey, GlyphRasterizer, MAX_PAGE_SIZE,
};

/// A `width × height` bitmap whose texels are all `value`.
fn bitmap(width: u32, height: u32, value: u8) -> GlyphBitmap {
    GlyphBitmap { width, height, bearing_x: -6, bearing_y: 30, data: vec![value; (width * height) as usize] }
}

fn key(glyph: u32) -> GlyphKey {
    GlyphKey::new(FontId::from_index(0).unwrap(), glyph)
}

fn small_atlas(max_pages: u16) -> GlyphAtlas {
    GlyphAtlas::new(AtlasConfig { page_size: 64, max_pages, padding: 1 })
}

/// Whether two entries' padded rectangles overlap.
fn overlap(a: &AtlasEntry, b: &AtlasEntry) -> bool {
    let (ax0, ay0, ax1, ay1) = (a.x - 1, a.y - 1, a.x + a.width + 1, a.y + a.height + 1);
    let (bx0, by0, bx1, by1) = (b.x - 1, b.y - 1, b.x + b.width + 1, b.y + b.height + 1);
    a.page == b.page && ax0 < bx1 && bx0 < ax1 && ay0 < by1 && by0 < ay1
}

#[test]
fn allocates_without_overlap_and_queues_padded_uploads() {
    let mut atlas = GlyphAtlas::default();
    let mut entries = Vec::new();
    for glyph in 0..200 {
        let (width, height) = (10 + glyph % 23, 12 + glyph % 31);
        let entry = atlas.insert(key(glyph), &bitmap(width, height, glyph as u8)).unwrap();
        assert_eq!((u32::from(entry.width), u32::from(entry.height)), (width, height));
        assert_eq!((entry.bearing_x, entry.bearing_y), (-6, 30));
        assert!(u32::from(entry.x + entry.width) < 1024 && u32::from(entry.y + entry.height) < 1024);
        assert!(entry.x >= 1 && entry.y >= 1, "padding before the glyph");
        entries.push(entry);
    }
    for (index, a) in entries.iter().enumerate() {
        for b in &entries[index + 1..] {
            assert!(!overlap(a, b), "{a:?} overlaps {b:?}");
        }
    }
    assert_eq!(atlas.pages().len(), 1);
    let page = atlas.pages().next().unwrap();
    assert_eq!((page.width, page.height, page.glyphs), (1024, 1024, 200));
    assert!(page.allocated_texels > 0);

    let uploads = atlas.take_uploads();
    assert_eq!(uploads.len(), 200);
    assert!(atlas.take_uploads().is_empty(), "uploads are handed out once");
    for (glyph, (upload, entry)) in uploads.iter().zip(&entries).enumerate() {
        // The region is the glyph plus a 1-texel zero border.
        assert_eq!((upload.x + 1, upload.y + 1), (u32::from(entry.x), u32::from(entry.y)));
        assert_eq!((upload.width, upload.height), (u32::from(entry.width) + 2, u32::from(entry.height) + 2));
        assert_eq!(upload.data.len(), (upload.width * upload.height) as usize);
        let value = glyph as u8;
        for (row, texels) in upload.data.chunks(upload.width as usize).enumerate() {
            let border = row == 0 || row == upload.height as usize - 1;
            for (column, &texel) in texels.iter().enumerate() {
                let edge = border || column == 0 || column == upload.width as usize - 1;
                assert_eq!(texel, if edge { 0 } else { value });
            }
        }
    }
}

#[test]
fn lookups_and_duplicates() {
    let mut atlas = GlyphAtlas::default();
    assert_eq!(atlas.get(key(1)), None);
    assert!(atlas.is_empty());
    let entry = atlas.insert(key(1), &bitmap(20, 30, 9)).unwrap();
    assert_eq!(atlas.get(key(1)), Some(entry));
    assert_eq!(atlas.peek(key(1)), Some(entry));
    assert!(atlas.contains(key(1)));
    // Inserting again returns the stored entry and queues nothing.
    assert_eq!(atlas.insert(key(1), &bitmap(5, 5, 1)).unwrap(), entry);
    assert_eq!(atlas.take_uploads().len(), 1);
    assert_eq!(atlas.len(), 1);
}

#[test]
fn empty_glyphs_take_no_space() {
    let mut atlas = GlyphAtlas::default();
    assert_eq!(atlas.insert(key(3), &GlyphBitmap::empty()).unwrap(), AtlasEntry::EMPTY);
    assert!(atlas.get(key(3)).unwrap().is_empty());
    assert!(atlas.contains(key(3)));
    assert_eq!(atlas.pages().len(), 0, "no page needed");
    assert!(!atlas.has_uploads());
    assert!(atlas.pin(key(3)) && atlas.unpin(key(3)));
}

#[test]
fn rejects_bad_bitmaps() {
    let mut atlas = small_atlas(1);
    assert_eq!(atlas.insert(key(1), &bitmap(63, 10, 1)), Err(AtlasError::GlyphTooLarge { width: 63, height: 10 }));
    assert!(atlas.insert(key(1), &bitmap(62, 62, 1)).is_ok(), "exactly fits with padding");
    let broken = GlyphBitmap { data: vec![0; 5], ..bitmap(3, 3, 0) };
    assert_eq!(atlas.insert(key(2), &broken), Err(AtlasError::InvalidBitmap { len: 5, expected: 9 }));
    assert!(!atlas.contains(key(2)));
}

#[test]
fn pages_overflow_up_to_the_limit() {
    let mut atlas = small_atlas(3);
    // 30×30 glyphs (32×32 padded): four per 64² page.
    for glyph in 0..12 {
        atlas.insert(key(glyph), &bitmap(30, 30, 1)).unwrap();
    }
    assert_eq!(atlas.pages().len(), 3);
    assert!(atlas.pages().all(|page| page.glyphs == 4));
    let pages: Vec<_> = (0..12).map(|glyph| atlas.peek(key(glyph)).unwrap().page).collect();
    assert_eq!(pages, [0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2]);
    // Everything was used in this epoch: nothing may be evicted.
    assert_eq!(atlas.insert(key(12), &bitmap(30, 30, 1)), Err(AtlasError::Full));
    assert_eq!(atlas.pages().len(), 3, "never more than max_pages");
}

#[test]
fn evicts_least_recently_used_after_the_epoch() {
    let mut atlas = small_atlas(1);
    for glyph in 0..4 {
        atlas.insert(key(glyph), &bitmap(30, 30, 1)).unwrap();
    }
    atlas.next_epoch();
    // Glyph 0 is used in the new epoch; glyph 1 is the least recently used of the rest.
    assert!(atlas.get(key(0)).is_some());
    atlas.insert(key(10), &bitmap(30, 30, 1)).unwrap();
    assert!(!atlas.contains(key(1)));
    assert!(atlas.contains(key(0)) && atlas.contains(key(2)) && atlas.contains(key(3)));
    atlas.insert(key(11), &bitmap(30, 30, 1)).unwrap();
    assert!(!atlas.contains(key(2)));
    // 0, 10 and 11 are used in this epoch, 3 is left.
    atlas.insert(key(12), &bitmap(30, 30, 1)).unwrap();
    assert!(!atlas.contains(key(3)));
    assert_eq!(atlas.insert(key(13), &bitmap(30, 30, 1)), Err(AtlasError::Full));
    assert_eq!(atlas.len(), 4);
    assert_eq!(atlas.pages().next().unwrap().glyphs, 4);
}

#[test]
fn eviction_frees_enough_room_for_bigger_glyphs() {
    let mut atlas = small_atlas(1);
    for glyph in 0..16 {
        atlas.insert(key(glyph), &bitmap(14, 14, 1)).unwrap();
    }
    atlas.next_epoch();
    // A 62×62 glyph needs the whole page: every small glyph goes.
    let entry = atlas.insert(key(100), &bitmap(62, 62, 1)).unwrap();
    assert_eq!((entry.x, entry.y), (1, 1));
    assert_eq!(atlas.len(), 1);
}

#[test]
fn pinned_glyphs_are_never_evicted() {
    let mut atlas = small_atlas(1);
    for glyph in 0..4 {
        atlas.insert(key(glyph), &bitmap(30, 30, 1)).unwrap();
    }
    assert!(atlas.pin(key(0)));
    assert!(atlas.pin(key(0)));
    assert!(atlas.pin(key(1)));
    assert_eq!(atlas.pin_count(key(0)), 2);
    assert!(!atlas.pin(key(99)), "not in the atlas");
    for _ in 0..3 {
        atlas.next_epoch();
    }
    atlas.insert(key(10), &bitmap(30, 30, 1)).unwrap();
    atlas.insert(key(11), &bitmap(30, 30, 1)).unwrap();
    assert!(atlas.contains(key(0)) && atlas.contains(key(1)));
    assert!(!atlas.contains(key(2)) && !atlas.contains(key(3)));
    atlas.next_epoch();
    assert_eq!(atlas.insert(key(12), &bitmap(30, 30, 1)).map(|_| ()), Ok(()), "evicts 10");
    assert_eq!(atlas.insert(key(13), &bitmap(30, 30, 1)).map(|_| ()), Ok(()), "evicts 11");
    atlas.next_epoch();

    // One unpin of two keeps glyph 0 pinned; glyph 1 becomes evictable.
    assert!(atlas.unpin(key(0)));
    assert!(atlas.unpin(key(1)));
    assert!(!atlas.unpin(key(1)), "no pins left");
    assert_eq!(atlas.pin_count(key(0)), 1);
    atlas.next_epoch();
    atlas.insert(key(14), &bitmap(30, 30, 1)).unwrap();
    atlas.insert(key(15), &bitmap(30, 30, 1)).unwrap();
    atlas.insert(key(16), &bitmap(30, 30, 1)).unwrap();
    assert!(atlas.contains(key(0)));
    assert!(!atlas.contains(key(1)));
    assert_eq!(atlas.insert(key(17), &bitmap(30, 30, 1)), Err(AtlasError::Full));
}

#[test]
fn evicted_glyphs_drop_their_pending_uploads() {
    let mut atlas = small_atlas(1);
    for glyph in 0..4 {
        atlas.insert(key(glyph), &bitmap(30, 30, glyph as u8)).unwrap();
    }
    atlas.next_epoch();
    atlas.insert(key(4), &bitmap(30, 30, 4)).unwrap();
    let uploads = atlas.take_uploads();
    // Glyph 0 was evicted before its upload was taken: its upload is gone, and glyph 4 reuses its place.
    assert_eq!(uploads.len(), 4);
    assert!(uploads.iter().all(|upload| upload.data[upload.width as usize + 1] != 0));
    let entry = atlas.peek(key(4)).unwrap();
    assert_eq!((uploads[3].x + 1, uploads[3].y + 1), (u32::from(entry.x), u32::from(entry.y)));
}

#[test]
fn evict_unused() {
    let mut atlas = small_atlas(2);
    for glyph in 0..6 {
        atlas.insert(key(glyph), &bitmap(30, 30, 1)).unwrap();
    }
    atlas.pin(key(0));
    assert_eq!(atlas.evict_unused(), 0, "all used this epoch");
    atlas.next_epoch();
    atlas.get(key(5));
    assert_eq!(atlas.evict_unused(), 4);
    assert_eq!(atlas.len(), 2);
    assert_eq!(atlas.pages().map(|page| page.glyphs).sum::<usize>(), 2);
}

#[test]
fn config_is_clamped() {
    let atlas = GlyphAtlas::new(AtlasConfig { page_size: 8192, max_pages: 0, padding: 1 });
    assert_eq!(atlas.config().page_size, MAX_PAGE_SIZE);
    assert_eq!(atlas.config().max_pages, 1);
    let atlas = GlyphAtlas::new(AtlasConfig { page_size: 1, max_pages: 2, padding: 100 });
    assert_eq!(atlas.config().page_size, 16);
    assert_eq!(atlas.config().padding, 4);
    assert_eq!(GlyphAtlas::default().config(), &AtlasConfig { page_size: 1024, max_pages: 4, padding: 1 });
}

#[test]
fn get_or_insert_renders_glyphs() {
    let fonts = fonts();
    let mut atlas = GlyphAtlas::default();
    let mut rasterizer = GlyphRasterizer::new();
    let font = fonts.familjen_medium;
    let a = GlyphKey::new(font, fonts.library.glyph_for_char(font, 'A').unwrap());
    let entry = atlas.get_or_insert(&fonts.library, &mut rasterizer, a).unwrap();
    let bitmap = rasterizer.rasterize(&fonts.library, font, a.glyph).unwrap();
    assert_eq!((u32::from(entry.width), u32::from(entry.height)), (bitmap.width, bitmap.height));
    assert_eq!((i32::from(entry.bearing_x), i32::from(entry.bearing_y)), (bitmap.bearing_x, bitmap.bearing_y));
    let space = GlyphKey::new(font, fonts.library.glyph_for_char(font, ' ').unwrap());
    assert!(atlas.get_or_insert(&fonts.library, &mut rasterizer, space).unwrap().is_empty());
    // A glyph that cannot be rendered is stored as empty rather than failing every time.
    let bogus = GlyphKey::new(font, 60_000);
    assert!(atlas.get_or_insert(&fonts.library, &mut rasterizer, bogus).unwrap().is_empty());
    assert_eq!(atlas.take_uploads().len(), 1);
}

#[test]
fn shared_between_threads_with_rendering_outside_the_lock() {
    let fonts = fonts();
    let atlas = Mutex::new(GlyphAtlas::default());
    let text = "The quick brown fox jumps over the lazy dog: Αθήνα, Москва, Việt Nam.";
    let stack = fonts.stack();
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                let mut shaper = level_text::Shaper::new();
                let mut rasterizer = GlyphRasterizer::new();
                let run = shaper.shape(&fonts.library, text, &stack, &Default::default());
                for glyph in run.glyphs() {
                    let key = GlyphKey::new(glyph.font, glyph.glyph);
                    let cached = atlas.lock().unwrap().get(key);
                    if cached.is_none() {
                        let bitmap = rasterizer.rasterize(&fonts.library, key.font, key.glyph).unwrap();
                        let mut atlas = atlas.lock().unwrap();
                        atlas.insert(key, &bitmap).unwrap();
                        assert!(atlas.pin(key));
                    }
                }
            });
        }
    });
    let mut atlas = atlas.into_inner().unwrap();
    let run = level_text::Shaper::new().shape(&fonts.library, text, &stack, &Default::default());
    let mut distinct: Vec<_> = run.glyphs().iter().map(|glyph| GlyphKey::new(glyph.font, glyph.glyph)).collect();
    distinct.sort();
    distinct.dedup();
    assert_eq!(atlas.len(), distinct.len());
    // Each glyph with texels is uploaded exactly once, however many threads rendered it.
    let drawn = distinct.iter().filter(|&&key| !atlas.peek(key).unwrap().is_empty()).count();
    assert_eq!(atlas.take_uploads().len(), drawn);
}

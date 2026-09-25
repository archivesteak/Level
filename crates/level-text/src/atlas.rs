//! The CPU side of the glyph atlas: where each glyph's SDF lives in the R8 atlas textures, and which texels the GPU
//! thread still has to upload.

use etagere::{AllocId, Allocation, AtlasAllocator, size2};
use lru::LruCache;
use rustc_hash::{FxBuildHasher, FxHashMap, FxHashSet};

use crate::{AtlasError, FontId, FontLibrary, GlyphBitmap, GlyphRasterizer};

/// Largest atlas page side: the texture size every GLES 3.0 device supports.
pub const MAX_PAGE_SIZE: u32 = 2048;
/// Smallest atlas page side.
pub const MIN_PAGE_SIZE: u32 = 16;

/// Atlas settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AtlasConfig {
    /// Side of each square page, in texels. Clamped to [`MIN_PAGE_SIZE`]‥[`MAX_PAGE_SIZE`]. Default: 1024.
    pub page_size: u32,
    /// Most pages the atlas may create; once they are full, least recently used glyphs are evicted. At least 1.
    /// Default: 4.
    pub max_pages: u16,
    /// Empty texels kept around every glyph, so filtering never picks up a neighbour. Default: 1.
    pub padding: u32,
}

impl Default for AtlasConfig {
    fn default() -> Self {
        Self { page_size: 1024, max_pages: 4, padding: 1 }
    }
}

/// Identifies a glyph: a glyph index in a font.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct GlyphKey {
    /// The font.
    pub font: FontId,
    /// Glyph index in the font.
    pub glyph: u32,
}

impl GlyphKey {
    /// A key for glyph `glyph` of `font`.
    pub const fn new(font: FontId, glyph: u32) -> Self {
        Self { font, glyph }
    }
}

/// Where a glyph's SDF is in the atlas, and how to place it. Texel units at
/// [`SDF_PX_PER_EM`](crate::SDF_PX_PER_EM).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct AtlasEntry {
    /// Page (texture) index.
    pub page: u16,
    /// Left edge of the glyph's texels in the page.
    pub x: u16,
    /// Top edge of the glyph's texels in the page.
    pub y: u16,
    /// Width in texels; 0 for glyphs that draw nothing.
    pub width: u16,
    /// Height in texels; 0 for glyphs that draw nothing.
    pub height: u16,
    /// Texels from the pen position to the bitmap's left edge (see [`GlyphBitmap`]).
    pub bearing_x: i16,
    /// Texels from the baseline up to the bitmap's top edge (see [`GlyphBitmap`]).
    pub bearing_y: i16,
}

impl AtlasEntry {
    /// The entry of a glyph that draws nothing.
    pub const EMPTY: Self = Self { page: 0, x: 0, y: 0, width: 0, height: 0, bearing_x: 0, bearing_y: 0 };

    /// Whether the glyph draws nothing (and has no texels).
    pub fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0
    }
}

/// Texels the GPU thread must copy into an atlas page (a `write_texture` of an R8 region).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AtlasUpload {
    /// Page index. A page the GPU has not seen yet must be created first (square, [`AtlasConfig::page_size`], R8,
    /// zero-filled); pages are never removed.
    pub page: u16,
    /// Left edge of the region.
    pub x: u32,
    /// Top edge of the region.
    pub y: u32,
    /// Width of the region.
    pub width: u32,
    /// Height of the region.
    pub height: u32,
    /// `width × height` bytes, row by row, tightly packed. Includes the zero padding around the glyph, so stale
    /// texels of an evicted glyph never show through.
    pub data: Vec<u8>,
}

/// Usage of one atlas page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PageInfo {
    /// Width in texels.
    pub width: u32,
    /// Height in texels.
    pub height: u32,
    /// Glyphs stored on the page.
    pub glyphs: usize,
    /// Texels allocated to glyphs, padding and allocation slack included.
    pub allocated_texels: u64,
}

/// A stored glyph.
#[derive(Clone, Copy, Debug)]
struct Slot {
    entry: AtlasEntry,
    allocation: AllocId,
    /// Epoch of the last lookup or insertion.
    last_used: u64,
}

struct Page {
    allocator: AtlasAllocator,
    glyphs: usize,
}

/// Maps glyphs to their place in the atlas textures.
///
/// # Threads
///
/// Worker threads share one atlas behind a `Mutex`. Rasterising is the slow part, so do it outside the lock:
///
/// ```
/// # #[cfg(feature = "builtin-fonts")] {
/// use std::sync::Mutex;
/// use level_text::{FontLibrary, GlyphAtlas, GlyphKey, GlyphRasterizer};
///
/// let library = FontLibrary::with_builtin_fonts();
/// let atlas = Mutex::new(GlyphAtlas::default());
/// let mut rasterizer = GlyphRasterizer::new(); // one per worker
/// let key = GlyphKey::new(library.find("Noto Sans Regular").unwrap(), 36);
///
/// let cached = atlas.lock().unwrap().get(key);
/// let entry = match cached {
///     Some(entry) => entry,
///     None => {
///         let bitmap = rasterizer.rasterize(&library, key.font, key.glyph).unwrap_or_default();
///         // Another worker may have inserted it meanwhile; `insert` then returns the existing entry.
///         atlas.lock().unwrap().insert(key, &bitmap).unwrap()
///     }
/// };
/// # let _ = entry; }
/// ```
///
/// # Eviction
///
/// When every page is full and no new page may be created, the least recently used glyphs are evicted. Two kinds of
/// glyphs are never evicted:
/// - glyphs used (looked up or inserted) in the current *epoch*. The GPU thread advances the epoch with
///   [`next_epoch`](Self::next_epoch), typically once per frame, so a glyph a worker just got stays put at least
///   until the next frame;
/// - pinned glyphs. [`pin`](Self::pin) and [`unpin`](Self::unpin) count references, for example one per tile whose
///   labels use the glyph. Pin in the same lock scope as the lookup.
///
/// If only such glyphs remain, inserting fails with [`AtlasError::Full`].
///
/// # Uploads
///
/// Inserting a glyph queues its texels; the GPU thread collects them with [`take_uploads`](Self::take_uploads) and
/// applies them in order. Uploads of glyphs evicted before they were taken are dropped.
pub struct GlyphAtlas {
    config: AtlasConfig,
    pages: Vec<Page>,
    /// Unpinned glyphs, least recently used first.
    unpinned: LruCache<GlyphKey, Slot, FxBuildHasher>,
    /// Pinned glyphs and their pin counts.
    pinned: FxHashMap<GlyphKey, (Slot, u32)>,
    /// Glyphs that draw nothing; they take no space.
    empty: FxHashSet<GlyphKey>,
    uploads: Vec<AtlasUpload>,
    /// The glyph of each pending upload.
    upload_keys: Vec<GlyphKey>,
    epoch: u64,
}

impl Default for GlyphAtlas {
    fn default() -> Self {
        Self::new(AtlasConfig::default())
    }
}

impl std::fmt::Debug for GlyphAtlas {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GlyphAtlas")
            .field("config", &self.config)
            .field("pages", &self.pages.len())
            .field("glyphs", &self.len())
            .field("pinned", &self.pinned.len())
            .field("pending_uploads", &self.uploads.len())
            .field("epoch", &self.epoch)
            .finish()
    }
}

impl GlyphAtlas {
    /// Creates an empty atlas. Out-of-range settings are clamped (see [`AtlasConfig`]). No page exists until the
    /// first glyph with texels is inserted.
    pub fn new(config: AtlasConfig) -> Self {
        let page_size = config.page_size.clamp(MIN_PAGE_SIZE, MAX_PAGE_SIZE);
        let config =
            AtlasConfig { page_size, max_pages: config.max_pages.max(1), padding: config.padding.min(page_size / 4) };
        Self {
            config,
            pages: Vec::new(),
            unpinned: LruCache::unbounded_with_hasher(FxBuildHasher),
            pinned: FxHashMap::default(),
            empty: FxHashSet::default(),
            uploads: Vec::new(),
            upload_keys: Vec::new(),
            epoch: 0,
        }
    }

    /// The settings in use, after clamping.
    pub fn config(&self) -> &AtlasConfig {
        &self.config
    }

    /// The current epoch.
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// Starts a new epoch and returns it. Glyphs not used since the previous call become evictable (unless pinned).
    pub fn next_epoch(&mut self) -> u64 {
        self.epoch += 1;
        self.epoch
    }

    /// Looks up a glyph and marks it as used in the current epoch.
    pub fn get(&mut self, key: GlyphKey) -> Option<AtlasEntry> {
        let epoch = self.epoch;
        if let Some((slot, _)) = self.pinned.get_mut(&key) {
            slot.last_used = epoch;
            return Some(slot.entry);
        }
        if let Some(slot) = self.unpinned.get_mut(&key) {
            slot.last_used = epoch;
            return Some(slot.entry);
        }
        self.empty.contains(&key).then_some(AtlasEntry::EMPTY)
    }

    /// Looks up a glyph without marking it as used.
    pub fn peek(&self, key: GlyphKey) -> Option<AtlasEntry> {
        if let Some((slot, _)) = self.pinned.get(&key) {
            return Some(slot.entry);
        }
        if let Some(slot) = self.unpinned.peek(&key) {
            return Some(slot.entry);
        }
        self.empty.contains(&key).then_some(AtlasEntry::EMPTY)
    }

    /// Whether the glyph is in the atlas.
    pub fn contains(&self, key: GlyphKey) -> bool {
        self.pinned.contains_key(&key) || self.unpinned.contains(&key) || self.empty.contains(&key)
    }

    /// Stores a glyph's bitmap (usually rendered outside the lock) and queues its upload.
    ///
    /// If the glyph is already in the atlas, returns its entry without storing anything. Both cases mark it as used.
    ///
    /// # Errors
    ///
    /// - [`AtlasError::GlyphTooLarge`] if the bitmap plus padding is larger than a page;
    /// - [`AtlasError::InvalidBitmap`] if `data` does not hold `width × height` bytes;
    /// - [`AtlasError::Full`] if no space can be found or freed (see [eviction](Self#eviction)).
    pub fn insert(&mut self, key: GlyphKey, bitmap: &GlyphBitmap) -> Result<AtlasEntry, AtlasError> {
        if let Some(entry) = self.get(key) {
            return Ok(entry);
        }
        let (width, height) = (bitmap.width, bitmap.height);
        let expected = (width as usize).saturating_mul(height as usize);
        if bitmap.data.len() != expected {
            return Err(AtlasError::InvalidBitmap { len: bitmap.data.len(), expected });
        }
        if bitmap.is_empty() {
            self.empty.insert(key);
            return Ok(AtlasEntry::EMPTY);
        }
        let (padding, page_size) = (self.config.padding, self.config.page_size);
        let padded = |side: u32| side.checked_add(2 * padding).filter(|&padded| padded <= page_size);
        let (Some(padded_width), Some(padded_height)) = (padded(width), padded(height)) else {
            return Err(AtlasError::GlyphTooLarge { width, height });
        };

        let (page, allocation) = self.allocate(padded_width, padded_height)?;
        // Coordinates are below the page size (≤ 2048), so they fit in u16.
        let (left, top) = (allocation.rectangle.min.x as u32, allocation.rectangle.min.y as u32);
        let entry = AtlasEntry {
            page,
            x: (left + padding) as u16,
            y: (top + padding) as u16,
            width: width as u16,
            height: height as u16,
            bearing_x: bitmap.bearing_x.clamp(i16::MIN.into(), i16::MAX.into()) as i16,
            bearing_y: bitmap.bearing_y.clamp(i16::MIN.into(), i16::MAX.into()) as i16,
        };

        let mut data = vec![0u8; padded_width as usize * padded_height as usize];
        let (row, pad) = (width as usize, padding as usize);
        for (source, target) in
            bitmap.data.chunks_exact(row).zip(data.chunks_exact_mut(padded_width as usize).skip(pad))
        {
            target[pad..pad + row].copy_from_slice(source);
        }
        self.uploads.push(AtlasUpload { page, x: left, y: top, width: padded_width, height: padded_height, data });
        self.upload_keys.push(key);
        self.unpinned.put(key, Slot { entry, allocation: allocation.id, last_used: self.epoch });
        if let Some(page) = self.pages.get_mut(usize::from(page)) {
            page.glyphs += 1;
        }
        Ok(entry)
    }

    /// Looks up a glyph, rendering and inserting it if it is missing. Convenient when the atlas is not shared;
    /// shared atlases should render outside the lock (see [threads](Self#threads)).
    ///
    /// A glyph that cannot be rendered (unknown font or glyph, malformed or oversized outline) is logged and stored
    /// as drawing nothing, so it is not retried.
    ///
    /// # Errors
    ///
    /// As [`insert`](Self::insert).
    pub fn get_or_insert(
        &mut self,
        library: &FontLibrary,
        rasterizer: &mut GlyphRasterizer,
        key: GlyphKey,
    ) -> Result<AtlasEntry, AtlasError> {
        if let Some(entry) = self.get(key) {
            return Ok(entry);
        }
        let bitmap = rasterizer.rasterize(library, key.font, key.glyph).unwrap_or_else(|error| {
            log::warn!("glyph {} of {} not rendered: {error}", key.glyph, key.font);
            GlyphBitmap::empty()
        });
        self.insert(key, &bitmap)
    }

    /// Adds a reference to a glyph so it is never evicted. Returns `false` if the glyph is not in the atlas.
    pub fn pin(&mut self, key: GlyphKey) -> bool {
        if let Some((_, count)) = self.pinned.get_mut(&key) {
            *count = count.saturating_add(1);
            return true;
        }
        if let Some(mut slot) = self.unpinned.pop(&key) {
            slot.last_used = self.epoch;
            self.pinned.insert(key, (slot, 1));
            return true;
        }
        self.empty.contains(&key)
    }

    /// Removes a reference added by [`pin`](Self::pin). When the last one goes, the glyph becomes evictable again
    /// (as the most recently used). Returns `false` if the glyph was not pinned (glyphs that draw nothing always
    /// return `true`).
    pub fn unpin(&mut self, key: GlyphKey) -> bool {
        let Some((_, count)) = self.pinned.get_mut(&key) else {
            return self.empty.contains(&key);
        };
        if *count > 1 {
            *count -= 1;
            return true;
        }
        if let Some((mut slot, _)) = self.pinned.remove(&key) {
            slot.last_used = self.epoch;
            self.unpinned.put(key, slot);
        }
        true
    }

    /// Number of pins on a glyph.
    pub fn pin_count(&self, key: GlyphKey) -> u32 {
        self.pinned.get(&key).map_or(0, |&(_, count)| count)
    }

    /// Evicts every glyph that is neither pinned nor used in the current epoch, for example under memory pressure.
    /// Returns how many were evicted. Pages are kept.
    pub fn evict_unused(&mut self) -> usize {
        let mut evicted = 0;
        while self.unpinned.peek_lru().is_some_and(|(_, slot)| slot.last_used < self.epoch) {
            if let Some((key, slot)) = self.unpinned.pop_lru() {
                self.release(key, &slot);
                evicted += 1;
            }
        }
        evicted
    }

    /// Takes the queued uploads, oldest first. Apply them in this order.
    pub fn take_uploads(&mut self) -> Vec<AtlasUpload> {
        self.upload_keys.clear();
        std::mem::take(&mut self.uploads)
    }

    /// Whether uploads are waiting.
    pub fn has_uploads(&self) -> bool {
        !self.uploads.is_empty()
    }

    /// The pages created so far, in index order.
    pub fn pages(&self) -> impl ExactSizeIterator<Item = PageInfo> + '_ {
        let size = self.config.page_size;
        self.pages.iter().map(move |page| PageInfo {
            width: size,
            height: size,
            glyphs: page.glyphs,
            allocated_texels: u64::try_from(page.allocator.allocated_space()).unwrap_or(0),
        })
    }

    /// Number of glyphs in the atlas, including glyphs that draw nothing.
    pub fn len(&self) -> usize {
        self.unpinned.len() + self.pinned.len() + self.empty.len()
    }

    /// Whether the atlas holds no glyphs.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Finds room for a `width × height` rectangle: on an existing page, on a new page, or by evicting.
    fn allocate(&mut self, width: u32, height: u32) -> Result<(u16, Allocation), AtlasError> {
        let size = size2(width as i32, height as i32);
        for (index, page) in self.pages.iter_mut().enumerate() {
            if let Some(allocation) = page.allocator.allocate(size) {
                return Ok((index as u16, allocation));
            }
        }
        if self.pages.len() < usize::from(self.config.max_pages) {
            let side = self.config.page_size as i32;
            let mut allocator = AtlasAllocator::new(size2(side, side));
            let allocation = allocator.allocate(size).ok_or(AtlasError::GlyphTooLarge { width, height })?;
            self.pages.push(Page { allocator, glyphs: 0 });
            return Ok(((self.pages.len() - 1) as u16, allocation));
        }
        // Evict least recently used glyphs until one frees enough room. Glyphs used in this epoch are the most
        // recently used, so the first one reached means nothing else can go.
        while let Some((_, slot)) = self.unpinned.peek_lru() {
            if slot.last_used >= self.epoch {
                break;
            }
            let Some((key, slot)) = self.unpinned.pop_lru() else { break };
            self.release(key, &slot);
            let page_index = slot.entry.page;
            if let Some(page) = self.pages.get_mut(usize::from(page_index))
                && let Some(allocation) = page.allocator.allocate(size)
            {
                return Ok((page_index, allocation));
            }
        }
        Err(AtlasError::Full)
    }

    /// Frees an evicted glyph's texels and drops its pending upload.
    fn release(&mut self, key: GlyphKey, slot: &Slot) {
        if let Some(page) = self.pages.get_mut(usize::from(slot.entry.page)) {
            page.allocator.deallocate(slot.allocation);
            page.glyphs = page.glyphs.saturating_sub(1);
        }
        // A glyph has at most one pending upload: it is queued once per insertion.
        if let Some(index) = self.upload_keys.iter().position(|&pending| pending == key) {
            self.upload_keys.remove(index);
            self.uploads.remove(index);
        }
    }
}

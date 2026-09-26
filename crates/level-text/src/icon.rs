//! Icons: images an app registers by name, packed into atlas pages for the GPU thread.
//!
//! An icon comes from RGBA pixels at a pixel ratio ([`IconImage`]) or from SVG path data ([`VectorIcon`]), drawn at the
//! device's exact scale with kurbo and tiny-skia. Either becomes an [`IconBitmap`], of one of two kinds:
//! - **colour** icons: RGBA8 texels with premultiplied alpha, drawn as they are (a style's tint multiplies them);
//! - **SDF** icons: the icon's coverage as a signed distance field, encoded exactly like glyphs (see
//!   [`SDF_EDGE`](crate::SDF_EDGE)), so a style can tint them and give them a halo like text. Their colours are
//!   ignored.
//!
//! [`IconAtlas`] keeps each kind on its own square pages (R8 for SDF icons, RGBA8 for colour ones). Icons stay until
//! they are replaced or removed; nothing is evicted. Every change queues the texels the GPU thread must write
//! ([`IconAtlas::take_uploads`]). A change to an icon tiles use (one whose name went through [`IconAtlas::id`] or
//! [`IconAtlas::lookup`]) also bumps the [generation](IconAtlas::generation), so tiles laid out with the old icon can be
//! rebuilt; icons only markers show (which look icons up each frame) change without rebuilding any tile.
//!
//! Names are interned: [`IconAtlas::id`] gives a stable [`IconId`] for a name, registered or not, which tiles store
//! and frames look up without hashing strings.
//!
//! An icon can also be a [blank](IconAtlas::insert_blank) colour slot whose texels the GPU thread fills itself (an app
//! view drawn on the GPU and copied in).

use std::sync::Arc;

use etagere::{AllocId, AtlasAllocator, size2};
use kurbo::{BezPath, PathEl};
use rustc_hash::FxHashMap;
use tiny_skia::{FillRule, LineCap, LineJoin, Paint, PathBuilder, Pixmap, Stroke, Transform};

use crate::distance::DistanceTransform;
use crate::{AtlasConfig, MAX_PAGE_SIZE, MIN_PAGE_SIZE, SDF_BUFFER, SDF_CUTOFF, SDF_RADIUS};

/// Identifies an icon name in an [`IconAtlas`] (see [`IconAtlas::id`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct IconId(pub u32);

/// How an icon is stored and drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IconKind {
    /// RGBA8 texels, premultiplied alpha.
    Color,
    /// A signed distance field (one byte per texel), tinted by the style.
    Sdf,
}

impl IconKind {
    /// Bytes per texel.
    pub const fn texel_bytes(self) -> usize {
        match self {
            IconKind::Color => 4,
            IconKind::Sdf => 1,
        }
    }
}

/// Why an icon could not be made or stored.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
#[non_exhaustive]
pub enum IconError {
    /// The pixel data does not hold `width × height` RGBA texels.
    #[error("icon pixels have {len} bytes, expected {expected}")]
    InvalidImage {
        /// Bytes given.
        len: usize,
        /// `width × height × 4`.
        expected: usize,
    },
    /// A size, pixel ratio or view box that is zero, negative or not finite.
    #[error("icon {0} must be positive and finite")]
    InvalidSize(&'static str),
    /// SVG path data that does not parse.
    #[error("icon path data is not valid SVG path data: {0}")]
    InvalidPath(String),
    /// An SVG document that can't be read (only with the `svg` feature).
    #[error("the icon's SVG document can't be read: {0}")]
    InvalidSvg(String),
    /// The icon (with its border) is larger than an atlas page.
    #[error("a {width}×{height} icon does not fit on an atlas page")]
    TooLarge {
        /// Width in texels.
        width: u32,
        /// Height in texels.
        height: u32,
    },
    /// Every page of the icon's kind is full, and the atlas has reached its page limit.
    #[error("the icon atlas is full")]
    Full,
}

/// RGBA pixels of an image, to register as an icon.
#[derive(Clone, Copy, Debug)]
pub struct IconImage<'a> {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// `width × height` RGBA8 pixels, row by row from the top.
    pub pixels: &'a [u8],
    /// Whether the colours are already multiplied by alpha (Android bitmaps are; most image decoders' output isn't).
    pub premultiplied: bool,
    /// Image pixels per dp: 2 for an image made for a 2× screen. The icon is `width / pixel_ratio` dp wide.
    pub pixel_ratio: f32,
}

/// An icon drawn from SVG path data.
#[derive(Clone, Debug, PartialEq)]
pub struct VectorIcon {
    /// Its size, in dp.
    pub size_dp: [f32; 2],
    /// The rectangle of path coordinates shown, `[min_x, min_y, width, height]` (an SVG `viewBox`), stretched over
    /// `size_dp`.
    pub view_box: [f32; 4],
    /// Its paths, bottom to top.
    pub paths: Vec<VectorPath>,
}

/// One path of a [`VectorIcon`].
#[derive(Clone, Debug, PartialEq)]
pub struct VectorPath {
    /// SVG path data (`d`), in view box coordinates.
    pub data: String,
    /// Fill colour, straight-alpha RGBA; `None` leaves it unfilled. SDF icons only use whether it's filled.
    pub fill: Option<[u8; 4]>,
    /// Whether the fill uses the even-odd rule instead of non-zero.
    pub even_odd: bool,
    /// An outline.
    pub stroke: Option<VectorStroke>,
}

impl VectorPath {
    /// A path filled with `color` (non-zero rule), without a stroke.
    pub fn filled(data: impl Into<String>, color: [u8; 4]) -> Self {
        Self { data: data.into(), fill: Some(color), even_odd: false, stroke: None }
    }
}

/// The outline of a [`VectorPath`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VectorStroke {
    /// Straight-alpha RGBA.
    pub color: [u8; 4],
    /// Width in view box units.
    pub width: f32,
    /// Round caps and joins instead of butt caps and miter joins.
    pub round: bool,
}

/// An icon's texels, ready for [`IconAtlas::insert`]. Made outside the atlas's lock: drawing and the distance
/// transform are the slow part.
#[derive(Clone, Debug, PartialEq)]
pub struct IconBitmap {
    /// The kind.
    pub kind: IconKind,
    /// Width in texels, border included.
    pub width: u32,
    /// Height in texels, border included.
    pub height: u32,
    /// Texels on each side around the icon itself: the SDF buffer of SDF icons, 0 for colour icons.
    pub border: u32,
    /// Texels per dp.
    pub texels_per_dp: f32,
    /// `width × height` texels, row by row from the top: premultiplied RGBA8 or SDF bytes ([`IconKind::texel_bytes`]).
    pub data: Vec<u8>,
}

impl IconBitmap {
    /// An icon from an image's pixels. An SDF icon uses their alpha as coverage.
    ///
    /// # Errors
    ///
    /// [`IconError::InvalidImage`] if `pixels` is not `width × height × 4` bytes, [`IconError::InvalidSize`] for an
    /// empty image or a pixel ratio that isn't positive, [`IconError::TooLarge`] beyond the largest page.
    pub fn from_image(image: &IconImage<'_>, sdf: bool) -> Result<Self, IconError> {
        let IconImage { width, height, pixels, premultiplied, pixel_ratio } = *image;
        if width == 0 || height == 0 {
            return Err(IconError::InvalidSize("image size"));
        }
        if !(pixel_ratio.is_finite() && pixel_ratio > 0.0) {
            return Err(IconError::InvalidSize("pixel ratio"));
        }
        check_size(width, height, if sdf { SDF_BUFFER } else { 0 })?;
        let expected = width as usize * height as usize * 4;
        if pixels.len() != expected {
            return Err(IconError::InvalidImage { len: pixels.len(), expected });
        }
        if sdf {
            let alpha: Vec<u8> = pixels.chunks_exact(4).map(|p| p[3]).collect();
            return Ok(sdf_bitmap(&alpha, width, height, pixel_ratio));
        }
        let data = if premultiplied {
            pixels.to_vec()
        } else {
            let mut data = pixels.to_vec();
            for texel in data.chunks_exact_mut(4) {
                let alpha = u32::from(texel[3]);
                for channel in &mut texel[..3] {
                    // Rounded `c × a / 255`.
                    *channel = ((u32::from(*channel) * alpha + 127) / 255) as u8;
                }
            }
            data
        };
        Ok(Self { kind: IconKind::Color, width, height, border: 0, texels_per_dp: pixel_ratio, data })
    }

    /// An icon drawn from SVG path data at `pixel_ratio` texels per dp: the device's physical px per dp, so it is
    /// drawn at the screen's exact scale. Its size in texels is `size_dp × pixel_ratio`, rounded (at least 1), and the
    /// view box is stretched over exactly that.
    ///
    /// # Errors
    ///
    /// [`IconError::InvalidSize`] for a size, view box or pixel ratio that isn't positive, [`IconError::InvalidPath`]
    /// for path data that doesn't parse, [`IconError::TooLarge`] beyond the largest page.
    pub fn from_vector(icon: &VectorIcon, pixel_ratio: f32, sdf: bool) -> Result<Self, IconError> {
        let positive = |v: f32| v.is_finite() && v > 0.0;
        if !positive(pixel_ratio) {
            return Err(IconError::InvalidSize("pixel ratio"));
        }
        let [min_x, min_y, view_width, view_height] = icon.view_box;
        if !(positive(view_width) && positive(view_height) && min_x.is_finite() && min_y.is_finite()) {
            return Err(IconError::InvalidSize("view box"));
        }
        let mut canvas = Canvas::new(icon.size_dp, pixel_ratio, sdf)?;
        let (width, height, border) = (canvas.width as f32, canvas.height as f32, canvas.border as f32);
        let (sx, sy) = (width / view_width, height / view_height);
        let transform = Transform::from_row(sx, 0.0, 0.0, sy, border - min_x * sx, border - min_y * sy);
        for path in &icon.paths {
            let bez = BezPath::from_svg(&path.data).map_err(|e| IconError::InvalidPath(e.to_string()))?;
            let Some(skia) = skia_path(&bez) else { continue };
            // An SDF icon only needs coverage: everything is drawn opaque.
            let paint = |color: [u8; 4]| {
                let [r, g, b, a] = if sdf { [0, 0, 0, 255] } else { color };
                let mut paint = Paint::default();
                paint.set_color_rgba8(r, g, b, a);
                paint
            };
            if let Some(fill) = path.fill {
                let rule = if path.even_odd { FillRule::EvenOdd } else { FillRule::Winding };
                canvas.pixmap.fill_path(&skia, &paint(fill), rule, transform, None);
            }
            if let Some(stroke) = path.stroke
                && positive(stroke.width)
            {
                let (line_cap, line_join) =
                    if stroke.round { (LineCap::Round, LineJoin::Round) } else { (LineCap::Butt, LineJoin::Miter) };
                let style = Stroke { width: stroke.width, line_cap, line_join, ..Stroke::default() };
                canvas.pixmap.stroke_path(&skia, &paint(stroke.color), &style, transform, None);
            }
        }
        Ok(canvas.finish())
    }

    /// An icon from an SVG document, drawn by resvg at `pixel_ratio` texels per dp (the device's physical px per dp).
    /// Everything SVG draws is supported except text, which should be converted to paths, and embedded raster
    /// images. Its size is `size_dp`, or the document's own width and height (CSS px count as dp); the document is
    /// stretched over it. An SDF icon keeps only the shape (the alpha) of what it draws.
    ///
    /// # Errors
    ///
    /// [`IconError::InvalidSvg`] for a document resvg can't read, [`IconError::InvalidSize`] for a size or pixel
    /// ratio that isn't positive, [`IconError::TooLarge`] beyond the largest page.
    #[cfg(feature = "svg")]
    pub fn from_svg(svg: &[u8], size_dp: Option<[f32; 2]>, pixel_ratio: f32, sdf: bool) -> Result<Self, IconError> {
        use resvg::usvg;
        if !(pixel_ratio.is_finite() && pixel_ratio > 0.0) {
            return Err(IconError::InvalidSize("pixel ratio"));
        }
        let tree =
            usvg::Tree::from_data(svg, &usvg::Options::default()).map_err(|e| IconError::InvalidSvg(e.to_string()))?;
        let natural = tree.size();
        let mut canvas = Canvas::new(size_dp.unwrap_or([natural.width(), natural.height()]), pixel_ratio, sdf)?;
        let (sx, sy) = (canvas.width as f32 / natural.width(), canvas.height as f32 / natural.height());
        let border = canvas.border as f32;
        // resvg draws premultiplied colour, as the pages hold it.
        resvg::render(&tree, Transform::from_row(sx, 0.0, 0.0, sy, border, border), &mut canvas.pixmap.as_mut());
        Ok(canvas.finish())
    }

    /// The icon's own size in dp, border excluded.
    pub fn size_dp(&self) -> [f32; 2] {
        let inner = |side: u32| (side - 2 * self.border) as f32 / self.texels_per_dp;
        [inner(self.width), inner(self.height)]
    }
}

/// Where vector and SVG icons are drawn: `width × height` texels, with the SDF buffer around them for SDF icons.
struct Canvas {
    pixmap: Pixmap,
    width: u32,
    height: u32,
    border: u32,
    texels_per_dp: f32,
    sdf: bool,
}

impl Canvas {
    /// A transparent canvas for an icon of `size_dp` at `texels_per_dp` (positive): each side rounded to whole texels,
    /// at least 1.
    fn new(size_dp: [f32; 2], texels_per_dp: f32, sdf: bool) -> Result<Self, IconError> {
        if !size_dp.iter().all(|&v| v.is_finite() && v > 0.0) {
            return Err(IconError::InvalidSize("size"));
        }
        let texels = |dp: f32| (dp * texels_per_dp).round().clamp(1.0, MAX_PAGE_SIZE as f32) as u32;
        let (width, height) = (texels(size_dp[0]), texels(size_dp[1]));
        let border = if sdf { SDF_BUFFER } else { 0 };
        check_size(width, height, border)?;
        let pixmap = Pixmap::new(width + 2 * border, height + 2 * border).ok_or(IconError::InvalidSize("size"))?;
        Ok(Self { pixmap, width, height, border, texels_per_dp, sdf })
    }

    /// The icon: the premultiplied texels, or for an SDF icon the distance field of their alpha.
    fn finish(self) -> IconBitmap {
        let (width, height) = (self.pixmap.width(), self.pixmap.height());
        if !self.sdf {
            let data = self.pixmap.take();
            return IconBitmap {
                kind: IconKind::Color,
                width,
                height,
                border: 0,
                texels_per_dp: self.texels_per_dp,
                data,
            };
        }
        let alpha: Vec<u8> = self.pixmap.data().chunks_exact(4).map(|p| p[3]).collect();
        // Drawn with its buffer already: encode the whole canvas.
        let mut data = Vec::with_capacity(alpha.len());
        DistanceTransform::default().encode(
            &alpha,
            width as usize,
            height as usize,
            f64::from(SDF_RADIUS),
            f64::from(SDF_CUTOFF),
            &mut data,
        );
        IconBitmap { kind: IconKind::Sdf, width, height, border: self.border, texels_per_dp: self.texels_per_dp, data }
    }
}

/// Refuses icons whose texels plus border can't fit on the largest page (with a texel of padding either side).
fn check_size(width: u32, height: u32, border: u32) -> Result<(), IconError> {
    let limit = MAX_PAGE_SIZE - 2;
    if width.saturating_add(2 * border) > limit || height.saturating_add(2 * border) > limit {
        return Err(IconError::TooLarge { width, height });
    }
    Ok(())
}

/// The SDF of `alpha` coverage (`width × height`), with the SDF buffer added around it.
fn sdf_bitmap(alpha: &[u8], width: u32, height: u32, texels_per_dp: f32) -> IconBitmap {
    let border = SDF_BUFFER as usize;
    let (w, h) = (width as usize, height as usize);
    let (canvas_width, canvas_height) = (w + 2 * border, h + 2 * border);
    let mut canvas = vec![0u8; canvas_width * canvas_height];
    for (row, target) in alpha.chunks_exact(w).zip(canvas.chunks_exact_mut(canvas_width).skip(border)) {
        target[border..border + w].copy_from_slice(row);
    }
    let mut data = Vec::with_capacity(canvas.len());
    DistanceTransform::default().encode(
        &canvas,
        canvas_width,
        canvas_height,
        f64::from(SDF_RADIUS),
        f64::from(SDF_CUTOFF),
        &mut data,
    );
    IconBitmap {
        kind: IconKind::Sdf,
        width: canvas_width as u32,
        height: canvas_height as u32,
        border: SDF_BUFFER,
        texels_per_dp,
        data,
    }
}

/// A kurbo path as a tiny-skia path; `None` when it draws nothing.
fn skia_path(path: &BezPath) -> Option<tiny_skia::Path> {
    let mut builder = PathBuilder::new();
    let f = |v: f64| v as f32;
    for element in path.elements() {
        match *element {
            PathEl::MoveTo(p) => builder.move_to(f(p.x), f(p.y)),
            PathEl::LineTo(p) => builder.line_to(f(p.x), f(p.y)),
            PathEl::QuadTo(a, p) => builder.quad_to(f(a.x), f(a.y), f(p.x), f(p.y)),
            PathEl::CurveTo(a, b, p) => builder.cubic_to(f(a.x), f(a.y), f(b.x), f(b.y), f(p.x), f(p.y)),
            PathEl::ClosePath => builder.close(),
        }
    }
    builder.finish()
}

/// Where an icon is in the atlas, and its size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct IconEntry {
    /// The kind, which says which pages it is on.
    pub kind: IconKind,
    /// Page index among the pages of its kind.
    pub page: u16,
    /// The texels a quad draws, `[x, y, width, height]`: the icon with its border (SDF icons) or with the transparent
    /// padding texel around it (colour icons), so its edges are filtered rather than cut off. Centred on the icon.
    pub rect: [u16; 4],
    /// Transparent texels inside `rect` on each side of a colour icon (0 for SDF icons).
    pub padding: u16,
    /// The icon's own size in dp, for anchoring and collision.
    pub size_dp: [f32; 2],
    /// Texels per dp: a quad is `rect` size / `texels_per_dp` dp.
    pub texels_per_dp: f32,
}

impl IconEntry {
    /// The quad's size in dp (the icon with its border or padding).
    pub fn quad_size_dp(&self) -> [f32; 2] {
        [f32::from(self.rect[2]) / self.texels_per_dp, f32::from(self.rect[3]) / self.texels_per_dp]
    }

    /// The icon's own texels on its page, `[x, y, width, height]`: [`rect`](Self::rect) without the padding.
    pub fn inner_rect(&self) -> [u32; 4] {
        let [x, y, width, height] = self.rect.map(u32::from);
        let pad = u32::from(self.padding);
        [x + pad, y + pad, width - 2 * pad, height - 2 * pad]
    }
}

/// Texels the GPU thread must write into an icon page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IconUpload {
    /// Which pages.
    pub kind: IconKind,
    /// Page index among the pages of its kind. A page the GPU hasn't seen is created first (square,
    /// [`IconAtlas::page_size`], zero-filled); pages are never removed.
    pub page: u16,
    /// Left edge of the region.
    pub x: u32,
    /// Top edge of the region.
    pub y: u32,
    /// Width of the region.
    pub width: u32,
    /// Height of the region.
    pub height: u32,
    /// `width × height` texels ([`IconKind::texel_bytes`] each), row by row, tightly packed. Includes the zero padding
    /// around the icon, so an old icon's texels never show through.
    pub data: Vec<u8>,
}

#[derive(Clone, Copy, Debug)]
struct Slot {
    entry: IconEntry,
    allocation: AllocId,
}

/// Maps icon names to their place on the icon pages. Shared by the engine's workers behind a `Mutex`; make
/// [`IconBitmap`]s outside the lock.
pub struct IconAtlas {
    config: AtlasConfig,
    ids: FxHashMap<Arc<str>, IconId>,
    names: Vec<Arc<str>>,
    /// By id; `None` for names that aren't registered.
    slots: Vec<Option<Slot>>,
    /// By id: tiles may use the icon (its id was handed out), so changing it bumps the generation.
    referenced: Vec<bool>,
    color_pages: Vec<AtlasAllocator>,
    sdf_pages: Vec<AtlasAllocator>,
    uploads: Vec<IconUpload>,
    /// The icon of each pending upload.
    upload_ids: Vec<IconId>,
    generation: u64,
    registered: usize,
}

impl Default for IconAtlas {
    fn default() -> Self {
        Self::new(AtlasConfig { page_size: 1024, max_pages: 4, padding: 1 })
    }
}

impl std::fmt::Debug for IconAtlas {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IconAtlas")
            .field("config", &self.config)
            .field("icons", &self.registered)
            .field("color_pages", &self.color_pages.len())
            .field("sdf_pages", &self.sdf_pages.len())
            .field("pending_uploads", &self.uploads.len())
            .field("generation", &self.generation)
            .finish()
    }
}

impl IconAtlas {
    /// Creates an empty atlas. `max_pages` applies to each kind. Out-of-range settings are clamped as for the glyph
    /// atlas, and the padding is at least 1 (the texel colour icons draw around themselves).
    pub fn new(config: AtlasConfig) -> Self {
        let page_size = config.page_size.clamp(MIN_PAGE_SIZE, MAX_PAGE_SIZE);
        let padding = config.padding.clamp(1, page_size / 4);
        Self {
            config: AtlasConfig { page_size, max_pages: config.max_pages.max(1), padding },
            ids: FxHashMap::default(),
            names: Vec::new(),
            slots: Vec::new(),
            referenced: Vec::new(),
            color_pages: Vec::new(),
            sdf_pages: Vec::new(),
            uploads: Vec::new(),
            upload_ids: Vec::new(),
            generation: 0,
            registered: 0,
        }
    }

    /// The side of every page, in texels.
    pub fn page_size(&self) -> u32 {
        self.config.page_size
    }

    /// Changes whenever an icon tiles use is added, replaced or removed (see the module docs).
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// The largest icon side that fits on a page, in texels (padding and SDF border included).
    pub fn max_side(&self) -> u32 {
        self.config.page_size - 2 * self.config.padding
    }

    /// The id of `name`, registered or not, for a tile to store; the same name always gets the same id. From now on,
    /// changes to the icon bump the generation.
    pub fn id(&mut self, name: &str) -> IconId {
        let id = self.intern(name);
        self.referenced[id.0 as usize] = true;
        id
    }

    /// The id of `name` for a tile to store (as [`id`](Self::id)), and where the icon is if it's registered.
    pub fn lookup(&mut self, name: &str) -> (IconId, Option<IconEntry>) {
        let id = self.id(name);
        (id, self.get(id))
    }

    fn intern(&mut self, name: &str) -> IconId {
        if let Some(&id) = self.ids.get(name) {
            return id;
        }
        let id = IconId(self.names.len() as u32);
        let name: Arc<str> = name.into();
        self.names.push(name.clone());
        self.slots.push(None);
        self.referenced.push(false);
        self.ids.insert(name, id);
        id
    }

    /// Whether tiles may use the icon `name` (see [`id`](Self::id)).
    pub fn used_by_tiles(&self, name: &str) -> bool {
        self.find(name).is_some_and(|id| self.referenced[id.0 as usize])
    }

    /// Bumps the generation if tiles may use `id`.
    fn changed(&mut self, id: IconId) {
        if self.referenced[id.0 as usize] {
            self.generation += 1;
        }
    }

    /// The id of `name`, if it was ever looked up or registered.
    pub fn find(&self, name: &str) -> Option<IconId> {
        self.ids.get(name).copied()
    }

    /// The name of an id.
    pub fn name(&self, id: IconId) -> Option<&str> {
        self.names.get(id.0 as usize).map(|name| &**name)
    }

    /// Where the icon is, if it is registered.
    pub fn get(&self, id: IconId) -> Option<IconEntry> {
        self.slots.get(id.0 as usize).copied().flatten().map(|slot| slot.entry)
    }

    /// Whether an icon of that name is registered.
    pub fn contains(&self, name: &str) -> bool {
        self.find(name).and_then(|id| self.get(id)).is_some()
    }

    /// Number of registered icons.
    pub fn len(&self) -> usize {
        self.registered
    }

    /// Whether no icon is registered.
    pub fn is_empty(&self) -> bool {
        self.registered == 0
    }

    /// Pages created so far: colour pages, then SDF pages.
    pub fn page_counts(&self) -> (usize, usize) {
        (self.color_pages.len(), self.sdf_pages.len())
    }

    /// Registers `bitmap` as `name`, replacing an icon of that name, and queues its upload.
    ///
    /// # Errors
    ///
    /// [`IconError::InvalidImage`] if the data doesn't match the size, [`IconError::TooLarge`] if it doesn't fit on a
    /// page, [`IconError::Full`] if no page has room and no page may be added. An icon already registered under `name`
    /// stays, unless only its own room could have fit the new one: then the atlas is full and it is removed too.
    pub fn insert(&mut self, name: &str, bitmap: &IconBitmap) -> Result<IconEntry, IconError> {
        let (width, height) = (bitmap.width, bitmap.height);
        let expected = width as usize * height as usize * bitmap.kind.texel_bytes();
        if bitmap.data.len() != expected || width == 0 || height == 0 || 2 * bitmap.border >= width.min(height) {
            return Err(IconError::InvalidImage { len: bitmap.data.len(), expected });
        }
        self.place(name, bitmap.kind, width, height, bitmap.size_dp(), bitmap.texels_per_dp, Some(&bitmap.data))
    }

    /// Registers a transparent colour icon of `width` × `height` texels as `name` (replacing an icon of that name),
    /// for the GPU to draw into: its texels are at [`inner_rect`](IconEntry::inner_rect) on its page. The upload
    /// queued clears the icon and the padding around it.
    ///
    /// # Errors
    ///
    /// As [`insert`](Self::insert).
    pub fn insert_blank(
        &mut self,
        name: &str,
        width: u32,
        height: u32,
        texels_per_dp: f32,
    ) -> Result<IconEntry, IconError> {
        if width == 0 || height == 0 {
            return Err(IconError::InvalidSize("icon size"));
        }
        let size_dp = [width as f32 / texels_per_dp, height as f32 / texels_per_dp];
        self.place(name, IconKind::Color, width, height, size_dp, texels_per_dp, None)
    }

    /// Stores an icon of `width` × `height` texels (border included) whose texels are `data`, or zeros.
    #[allow(clippy::too_many_arguments)]
    fn place(
        &mut self,
        name: &str,
        kind: IconKind,
        width: u32,
        height: u32,
        size_dp: [f32; 2],
        texels_per_dp: f32,
        data: Option<&[u8]>,
    ) -> Result<IconEntry, IconError> {
        if !(texels_per_dp.is_finite() && texels_per_dp > 0.0) {
            return Err(IconError::InvalidSize("pixel ratio"));
        }
        let (padding, page_size) = (self.config.padding, self.config.page_size);
        let padded = |side: u32| side.checked_add(2 * padding).filter(|&padded| padded <= page_size);
        let (Some(padded_width), Some(padded_height)) = (padded(width), padded(height)) else {
            return Err(IconError::TooLarge { width, height });
        };
        let id = self.intern(name);
        let allocated = match self.allocate(kind, padded_width, padded_height) {
            Err(IconError::Full) if self.slots[id.0 as usize].is_some() => {
                // Only the old icon's room is left to try.
                self.remove(name);
                self.allocate(kind, padded_width, padded_height)
            }
            other => other,
        };
        let (page, allocation) = allocated?;
        if let Some(old) = self.slots[id.0 as usize].take() {
            self.release(id, &old);
        }
        let (left, top) = (allocation.rectangle.min.x as u32, allocation.rectangle.min.y as u32);
        // Colour icons draw the padding texel around them; SDF icons fade out within their own border.
        let (rect, inner_padding) = match kind {
            IconKind::Color => ([left, top, padded_width, padded_height], padding),
            IconKind::Sdf => ([left + padding, top + padding, width, height], 0),
        };
        let entry = IconEntry {
            kind,
            page,
            // Below the page size (≤ 2048): they fit in u16.
            rect: rect.map(|v| v as u16),
            padding: inner_padding as u16,
            size_dp,
            texels_per_dp,
        };
        let bytes = kind.texel_bytes();
        let mut padded_data = vec![0u8; padded_width as usize * padded_height as usize * bytes];
        if let Some(data) = data {
            let (row, pad) = (width as usize * bytes, padding as usize * bytes);
            for (source, target) in data
                .chunks_exact(row)
                .zip(padded_data.chunks_exact_mut(padded_width as usize * bytes).skip(padding as usize))
            {
                target[pad..pad + row].copy_from_slice(source);
            }
        }
        self.uploads.push(IconUpload {
            kind,
            page,
            x: left,
            y: top,
            width: padded_width,
            height: padded_height,
            data: padded_data,
        });
        self.upload_ids.push(id);
        self.slots[id.0 as usize] = Some(Slot { entry, allocation: allocation.id });
        self.registered += 1;
        self.changed(id);
        Ok(entry)
    }

    /// Removes the icon named `name`. Returns whether there was one.
    pub fn remove(&mut self, name: &str) -> bool {
        let Some(id) = self.find(name) else { return false };
        let Some(slot) = self.slots[id.0 as usize].take() else { return false };
        self.release(id, &slot);
        self.changed(id);
        true
    }

    /// Takes the queued uploads, oldest first. Apply them in this order.
    pub fn take_uploads(&mut self) -> Vec<IconUpload> {
        self.upload_ids.clear();
        std::mem::take(&mut self.uploads)
    }

    /// Whether uploads are waiting.
    pub fn has_uploads(&self) -> bool {
        !self.uploads.is_empty()
    }

    fn pages_mut(&mut self, kind: IconKind) -> &mut Vec<AtlasAllocator> {
        match kind {
            IconKind::Color => &mut self.color_pages,
            IconKind::Sdf => &mut self.sdf_pages,
        }
    }

    fn allocate(&mut self, kind: IconKind, width: u32, height: u32) -> Result<(u16, etagere::Allocation), IconError> {
        let size = size2(width as i32, height as i32);
        let (side, max_pages) = (self.config.page_size as i32, usize::from(self.config.max_pages));
        let pages = self.pages_mut(kind);
        for (index, page) in pages.iter_mut().enumerate() {
            if let Some(allocation) = page.allocate(size) {
                return Ok((index as u16, allocation));
            }
        }
        if pages.len() < max_pages {
            let mut page = AtlasAllocator::new(size2(side, side));
            let allocation = page.allocate(size).ok_or(IconError::TooLarge { width, height })?;
            pages.push(page);
            return Ok(((pages.len() - 1) as u16, allocation));
        }
        Err(IconError::Full)
    }

    /// Frees an icon's texels and drops its pending upload.
    fn release(&mut self, id: IconId, slot: &Slot) {
        let page = usize::from(slot.entry.page);
        if let Some(page) = self.pages_mut(slot.entry.kind).get_mut(page) {
            page.deallocate(slot.allocation);
        }
        if let Some(index) = self.upload_ids.iter().position(|&pending| pending == id) {
            self.upload_ids.remove(index);
            self.uploads.remove(index);
        }
        self.registered -= 1;
    }
}

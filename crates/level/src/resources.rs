//! Engine-wide text and icon resources: the fonts apps register, and the glyph and icon atlases every map shares.
//!
//! Workers build labels with a [`SymbolResources`] snapshot. Adding a font makes a new snapshot sharing the same
//! atlases (font ids never change, so glyphs already in the atlas stay valid) and bumps the fonts generation; icons
//! bump the icon atlas's generation. The GPU thread compares both each frame and lays out again the tiles that depend
//! on them.
//!
//! Vector and SVG icons are drawn at the largest screen scale of the maps so far, so they are sharp on every screen:
//! when a map appears on a denser screen, they are redrawn at its scale.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use level_core::symbol::{SymbolResources, lock_atlas};
use level_text::{FontError, FontLibrary, IconBitmap, IconError, IconImage, VectorIcon};
use parking_lot::{Mutex, RwLock};

/// The scale vector icons are drawn at before any map has a surface.
const INITIAL_ICON_SCALE: f32 = 2.0;

pub(crate) struct Resources {
    symbols: RwLock<Arc<SymbolResources>>,
    fonts_generation: AtomicU64,
    /// Vector icons by name, redrawn when the scale grows; with whether they are SDF icons.
    vectors: Mutex<VectorIcons>,
}

struct VectorIcons {
    icons: HashMap<String, (Drawing, bool)>,
    /// Physical px per dp they are drawn at.
    scale: f32,
}

/// What a scalable icon is drawn from.
enum Drawing {
    Paths(VectorIcon),
    #[cfg(feature = "svg")]
    Svg {
        document: Arc<[u8]>,
        size_dp: Option<[f32; 2]>,
    },
}

impl Drawing {
    fn draw(&self, scale: f32, sdf: bool) -> Result<IconBitmap, IconError> {
        match self {
            Drawing::Paths(icon) => IconBitmap::from_vector(icon, scale, sdf),
            #[cfg(feature = "svg")]
            Drawing::Svg { document, size_dp } => IconBitmap::from_svg(document, *size_dp, scale, sdf),
        }
    }
}

impl Resources {
    pub fn new() -> Self {
        let fonts = Arc::new(FontLibrary::with_builtin_fonts());
        Self {
            symbols: RwLock::new(Arc::new(SymbolResources::new(fonts))),
            fonts_generation: AtomicU64::new(0),
            vectors: Mutex::new(VectorIcons { icons: HashMap::new(), scale: INITIAL_ICON_SCALE }),
        }
    }

    /// What tile builds use now.
    pub fn symbols(&self) -> Arc<SymbolResources> {
        self.symbols.read().clone()
    }

    /// Changes whenever a font is added.
    pub fn fonts_generation(&self) -> u64 {
        self.fonts_generation.load(Ordering::Acquire)
    }

    /// Changes whenever an icon tiles use is added, replaced or removed.
    pub fn icons_generation(&self) -> u64 {
        lock_atlas(&self.symbols.read().icons).generation()
    }

    /// The largest side an icon can have, in texels.
    pub fn max_icon_side(&self) -> u32 {
        lock_atlas(&self.symbols.read().icons).max_side()
    }

    /// Adds a font file and returns its full name.
    pub fn add_font(&self, data: Arc<[u8]>) -> Result<String, FontError> {
        let mut symbols = self.symbols.write();
        let mut fonts = FontLibrary::clone(&symbols.fonts);
        let id = fonts.add(data)?;
        let name = fonts.name(id).unwrap_or_default().to_owned();
        *symbols = Arc::new(SymbolResources {
            fonts: Arc::new(fonts),
            glyphs: symbols.glyphs.clone(),
            icons: symbols.icons.clone(),
        });
        self.fonts_generation.fetch_add(1, Ordering::AcqRel);
        Ok(name)
    }

    /// The full names of the fonts, in the order they were added (built-in ones first).
    pub fn font_names(&self) -> Vec<String> {
        self.symbols.read().fonts.iter().map(|(_, name)| name.to_owned()).collect()
    }

    /// Registers an image icon (replacing any icon of that name).
    pub fn add_icon(&self, name: &str, image: &IconImage<'_>, sdf: bool) -> Result<(), IconError> {
        let bitmap = IconBitmap::from_image(image, sdf)?;
        // Under the vector lock, so a vector icon of the same name can't be redrawn over it meanwhile.
        let mut vectors = self.vectors.lock();
        self.insert(name, &bitmap)?;
        vectors.icons.remove(name);
        Ok(())
    }

    /// Registers a vector icon (replacing any icon of that name), drawn at the current scale.
    pub fn add_vector_icon(&self, name: &str, icon: VectorIcon, sdf: bool) -> Result<(), IconError> {
        self.add_drawing(name, Drawing::Paths(icon), sdf)
    }

    /// Registers an SVG document as an icon (replacing any icon of that name), drawn at the current scale.
    #[cfg(feature = "svg")]
    pub fn add_svg_icon(
        &self,
        name: &str,
        document: Arc<[u8]>,
        size_dp: Option<[f32; 2]>,
        sdf: bool,
    ) -> Result<(), IconError> {
        self.add_drawing(name, Drawing::Svg { document, size_dp }, sdf)
    }

    fn add_drawing(&self, name: &str, drawing: Drawing, sdf: bool) -> Result<(), IconError> {
        let mut vectors = self.vectors.lock();
        let bitmap = drawing.draw(vectors.scale, sdf)?;
        self.insert(name, &bitmap)?;
        vectors.icons.insert(name.to_owned(), (drawing, sdf));
        Ok(())
    }

    /// Removes an icon. Returns whether there was one.
    pub fn remove_icon(&self, name: &str) -> bool {
        let mut vectors = self.vectors.lock();
        vectors.icons.remove(name);
        lock_atlas(&self.symbols.read().icons).remove(name)
    }

    /// A map shows at `scale` physical px per dp: vector icons are redrawn if that's more than they were drawn for.
    pub fn show_at_scale(&self, scale: f32) {
        let mut vectors = self.vectors.lock();
        if !(scale.is_finite() && scale > vectors.scale) {
            return;
        }
        vectors.scale = scale;
        // Drawn outside the atlas lock; workers look icons up meanwhile.
        let bitmaps: Vec<(String, IconBitmap)> = vectors
            .icons
            .iter()
            .filter_map(|(name, (drawing, sdf))| match drawing.draw(scale, *sdf) {
                Ok(bitmap) => Some((name.clone(), bitmap)),
                Err(e) => {
                    log::warn!("icon {name:?} can't be redrawn at {scale}×: {e}");
                    None
                }
            })
            .collect();
        for (name, bitmap) in &bitmaps {
            if let Err(e) = self.insert(name, bitmap) {
                log::warn!("icon {name:?} can't be redrawn at {scale}×: {e}");
            }
        }
    }

    fn insert(&self, name: &str, bitmap: &IconBitmap) -> Result<(), IconError> {
        lock_atlas(&self.symbols.read().icons).insert(name, bitmap).map(drop)
    }
}

#[cfg(test)]
mod tests {
    use level_text::VectorPath;

    use super::*;

    fn square() -> VectorIcon {
        VectorIcon {
            size_dp: [10.0, 10.0],
            view_box: [0.0, 0.0, 1.0, 1.0],
            paths: vec![VectorPath::filled("M 0 0 H 1 V 1 H 0 Z", [255, 0, 0, 255])],
        }
    }

    fn entry(resources: &Resources, name: &str) -> Option<level_text::IconEntry> {
        let symbols = resources.symbols();
        let atlas = lock_atlas(&symbols.icons);
        atlas.find(name).and_then(|id| atlas.get(id))
    }

    #[test]
    fn fonts_are_added_without_losing_the_atlases() {
        let resources = Resources::new();
        let before = resources.symbols();
        let generation = resources.fonts_generation();
        let data = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/../../assets/fonts/NotoSans-Medium.ttf"));
        let name = resources.add_font(data.expect("font file").into()).unwrap();
        assert_eq!(name, "Noto Sans Medium");
        assert!(resources.fonts_generation() > generation);
        let after = resources.symbols();
        assert_eq!(after.fonts.len(), before.fonts.len() + 1);
        assert!(Arc::ptr_eq(&before.glyphs, &after.glyphs) && Arc::ptr_eq(&before.icons, &after.icons));
        assert_eq!(resources.font_names().last().map(String::as_str), Some("Noto Sans Medium"));
        assert!(resources.add_font(Arc::from(&b"not a font"[..])).is_err());
    }

    #[test]
    fn vector_icons_follow_the_densest_screen() {
        let resources = Resources::new();
        // Tiles use "square": changes to it bump the generation.
        lock_atlas(&resources.symbols().icons).lookup("square");
        let generation = resources.icons_generation();
        resources.add_vector_icon("square", square(), false).unwrap();
        assert!(resources.icons_generation() > generation);
        assert_eq!(entry(&resources, "square").unwrap().texels_per_dp, INITIAL_ICON_SCALE);
        // A denser screen redraws it; a less dense one doesn't.
        resources.show_at_scale(3.5);
        let redrawn = entry(&resources, "square").unwrap();
        assert_eq!((redrawn.texels_per_dp, redrawn.size_dp), (3.5, [10.0, 10.0]));
        let generation = resources.icons_generation();
        resources.show_at_scale(1.0);
        assert_eq!(resources.icons_generation(), generation);
        // Registered later: drawn at the densest scale so far.
        resources.add_vector_icon("later", square(), true).unwrap();
        assert_eq!(entry(&resources, "later").unwrap().texels_per_dp, 3.5);

        // An image of the same name replaces the vector icon, which then isn't redrawn over it.
        let pixels = [255u8; 4 * 4 * 4];
        let image = IconImage { width: 4, height: 4, pixels: &pixels, premultiplied: true, pixel_ratio: 1.0 };
        resources.add_icon("square", &image, false).unwrap();
        resources.show_at_scale(4.0);
        assert_eq!(entry(&resources, "square").unwrap().texels_per_dp, 1.0);
        assert_eq!(entry(&resources, "later").unwrap().texels_per_dp, 4.0);

        assert!(resources.remove_icon("later"));
        assert!(!resources.remove_icon("later"));
        resources.show_at_scale(5.0);
        assert!(entry(&resources, "later").is_none(), "removed icons aren't redrawn");
    }

    #[cfg(feature = "svg")]
    #[test]
    fn svg_icons_are_redrawn_too() {
        let resources = Resources::new();
        let svg: Arc<[u8]> =
            br#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="4"><rect width="8" height="4"/></svg>"#
                .as_slice()
                .into();
        resources.add_svg_icon("bar", svg.clone(), None, false).unwrap();
        let drawn = entry(&resources, "bar").unwrap();
        assert_eq!((drawn.size_dp, drawn.texels_per_dp), ([8.0, 4.0], INITIAL_ICON_SCALE));
        resources.show_at_scale(3.0);
        assert_eq!(entry(&resources, "bar").unwrap().texels_per_dp, 3.0);
        resources.add_svg_icon("sized", svg, Some([16.0, 16.0]), true).unwrap();
        assert_eq!(entry(&resources, "sized").unwrap().size_dp, [16.0, 16.0]);
        assert!(resources.add_svg_icon("bad", Arc::from(&b"nope"[..]), None, false).is_err());
    }
}

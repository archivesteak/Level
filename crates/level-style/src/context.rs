//! The evaluation context.

use std::fmt;
use std::sync::LazyLock;

use crate::{FeatureAccess, Palette, StateAccess};

static EMPTY_PALETTE: LazyLock<Palette> = LazyLock::new(Palette::new);

/// Everything an expression can read while it is evaluated: the zoom, the feature, its state, the palette and the map
/// language.
///
/// It is cheap to build (a few references), so build one per evaluation site:
///
/// ```
/// use level_style::{EvalContext, GeometryType, Palette, SimpleFeature};
/// let palette = Palette::new();
/// let road = SimpleFeature::new(GeometryType::Line).with("class", "primary");
/// let cx = EvalContext::new(&palette).with_zoom(14.0).with_feature(&road).with_language("de");
/// assert_eq!(cx.zoom, 14.0);
/// ```
#[derive(Clone, Copy)]
pub struct EvalContext<'a> {
    /// The zoom level (`zoom` in expressions).
    pub zoom: f64,
    /// The feature being evaluated, if any. Without one, feature properties read as `null`.
    pub feature: Option<&'a dyn FeatureAccess>,
    /// The feature's state, if any. Without it, `state.key` reads as `null`.
    pub state: Option<&'a dyn StateAccess>,
    /// The palette `@token`s resolve against: the active theme's, or a blend during a theme switch.
    pub palette: &'a Palette,
    /// The map language for `localized_name()`, such as `"de"` or `"pt-BR"`.
    pub language: Option<&'a str>,
}

impl<'a> EvalContext<'a> {
    /// A context at zoom 0 with no feature, state or language.
    pub fn new(palette: &'a Palette) -> EvalContext<'a> {
        EvalContext { zoom: 0.0, feature: None, state: None, palette, language: None }
    }

    /// Sets the zoom.
    #[must_use]
    pub fn with_zoom(mut self, zoom: f64) -> EvalContext<'a> {
        self.zoom = zoom;
        self
    }

    /// Sets the feature.
    #[must_use]
    pub fn with_feature(mut self, feature: &'a dyn FeatureAccess) -> EvalContext<'a> {
        self.feature = Some(feature);
        self
    }

    /// Sets the feature state.
    #[must_use]
    pub fn with_state(mut self, state: &'a dyn StateAccess) -> EvalContext<'a> {
        self.state = Some(state);
        self
    }

    /// Sets the palette.
    #[must_use]
    pub fn with_palette(mut self, palette: &'a Palette) -> EvalContext<'a> {
        self.palette = palette;
        self
    }

    /// Sets the map language.
    #[must_use]
    pub fn with_language(mut self, language: &'a str) -> EvalContext<'a> {
        self.language = Some(language);
        self
    }
}

impl Default for EvalContext<'static> {
    /// A context at zoom 0 with an empty palette and no feature, state or language.
    fn default() -> Self {
        EvalContext::new(&EMPTY_PALETTE)
    }
}

impl fmt::Debug for EvalContext<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EvalContext")
            .field("zoom", &self.zoom)
            .field("feature", &self.feature.map(|_| ".."))
            .field("state", &self.state.map(|_| ".."))
            .field("palette", &self.palette.len())
            .field("language", &self.language)
            .finish()
    }
}

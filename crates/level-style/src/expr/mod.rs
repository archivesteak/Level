//! The expression language: parsing, type checking, compilation and evaluation.
//!
//! The language is specified in `docs/STYLE.md` §9. Expressions are compiled into a tree of typed nodes with constant
//! subtrees folded; numbers, bools and colours evaluate without allocating.

pub(crate) mod ast;
pub(crate) mod compile;
pub(crate) mod curve;
pub(crate) mod lexer;
pub(crate) mod node;
pub(crate) mod parser;
pub(crate) mod types;

use std::borrow::Cow;
use std::fmt;
use std::sync::Arc;

use crate::diag::{Diagnostic, DiagnosticKind, LineIndex, Severity, StyleError};
use crate::{Color, EvalContext, Value};
use ast::Span;
pub use curve::Curve;
use node::Node;
use types::Deps;
pub use types::{EvalClass, ItemType, Type};

/// A problem found in an expression, located by byte offsets in the expression text.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ExprDiag {
    pub(crate) kind: DiagnosticKind,
    pub(crate) message: String,
    pub(crate) hint: Option<String>,
    pub(crate) span: Span,
}

impl ExprDiag {
    pub(crate) fn new(kind: DiagnosticKind, span: Span, message: impl Into<String>) -> ExprDiag {
        ExprDiag { kind, message: message.into(), hint: None, span }
    }

    pub(crate) fn syntax(span: Span, message: impl Into<String>) -> ExprDiag {
        ExprDiag::new(DiagnosticKind::ExpressionSyntax, span, message)
    }

    #[must_use]
    pub(crate) fn with_hint(mut self, hint: impl Into<String>) -> ExprDiag {
        self.hint = Some(hint.into());
        self
    }
}

/// A compiled expression.
///
/// Expressions are immutable and cheap to clone (they share their compiled tree). Most code uses them through a
/// [`Property`](crate::Property); evaluate one directly with [`Expression::eval`] and its typed variants.
///
/// ```
/// use level_style::{EvalContext, Expression, GeometryType, Palette, SimpleFeature, Type};
/// let filter = Expression::compile("class in ['primary', 'secondary'] && brunnel != 'tunnel'", Type::Bool)?;
/// let road = SimpleFeature::new(GeometryType::Line).with("class", "primary");
/// let palette = Palette::new();
/// assert_eq!(filter.eval_bool(&EvalContext::new(&palette).with_feature(&road)), Some(true));
/// # Ok::<(), level_style::StyleError>(())
/// ```
#[derive(Clone)]
pub struct Expression {
    inner: Arc<Inner>,
}

struct Inner {
    source: Box<str>,
    node: Node,
    ty: Type,
    deps: Deps,
}

impl Expression {
    /// Parses and type-checks `source`, which must produce a value of type `expected` (use [`Type::Value`] to accept
    /// anything). Palette tokens aren't checked here, since there is no style; they resolve against the palette
    /// passed at evaluation.
    ///
    /// # Errors
    ///
    /// Every syntax and type error in `source`, with positions into it.
    pub fn compile(source: &str, expected: Type) -> Result<Expression, StyleError> {
        let options = compile::CompileOptions::new(expected);
        Expression::compile_with(source, &options).map_err(|diags| {
            let index = LineIndex::new(source);
            let diagnostics = diags
                .into_iter()
                .map(|d| {
                    let (line, column) = index.line_col(source, d.span.start);
                    Diagnostic {
                        severity: Severity::Error,
                        kind: d.kind,
                        message: d.message,
                        hint: d.hint,
                        path: String::new(),
                        layer: None,
                        span: d.span.start..d.span.end,
                        line,
                        column,
                    }
                })
                .collect();
            StyleError::new(diagnostics, source)
        })
    }

    pub(crate) fn compile_with(
        source: &str,
        options: &compile::CompileOptions<'_>,
    ) -> Result<Expression, Vec<ExprDiag>> {
        let (expression, _) = Expression::compile_detailed(source, options)?;
        Ok(expression)
    }

    /// Compiles and also returns where each dependency is first used.
    pub(crate) fn compile_detailed(
        source: &str,
        options: &compile::CompileOptions<'_>,
    ) -> Result<(Expression, compile::DepSpans), Vec<ExprDiag>> {
        let ast = parser::parse(source).map_err(|d| vec![d])?;
        let compiled = compile::compile(&ast, options)?;
        let inner = Inner { source: source.into(), node: compiled.node, ty: compiled.ty, deps: compiled.deps };
        Ok((Expression { inner: Arc::new(inner) }, compiled.dep_spans))
    }

    /// The expression's source text.
    pub fn source(&self) -> &str {
        &self.inner.source
    }

    /// The static type of the expression's result.
    pub fn result_type(&self) -> Type {
        self.inner.ty
    }

    /// What the expression depends on: zoom, feature data and/or feature state.
    pub fn class(&self) -> EvalClass {
        self.inner.deps.class()
    }

    /// Whether the expression reads the palette (`@token`), so it changes with the theme.
    pub fn uses_palette(&self) -> bool {
        self.inner.deps.has(Deps::PALETTE)
    }

    /// How a colour expression uses the palette. Renderers keep [`PaletteUse::Select`] colours as token references
    /// (see [`eval_palette_color`](Self::eval_palette_color)), so they follow theme switches without re-evaluating.
    pub fn palette_use(&self) -> PaletteUse {
        if self.uses_palette() { self.inner.node.palette_use() } else { PaletteUse::None }
    }

    /// Evaluates to a colour, or to the palette token the expression chose as a whole (`class == 'park' ? @park :
    /// @land`). Tokens used in computations (`mix(@land, @water, 0.5)`) are evaluated to colours; see
    /// [`palette_use`](Self::palette_use). `None` on a runtime failure, like [`eval_color`](Self::eval_color).
    ///
    /// ```
    /// use level_style::{Color, EvalContext, Expression, GeometryType, Palette, PaletteColor, SimpleFeature, Type};
    /// let color = Expression::compile("class == 'park' ? @park : #cccccc", Type::Color)?;
    /// let palette: Palette = [("land", Color::WHITE), ("park", Color::BLACK)].into_iter().collect();
    /// let park = SimpleFeature::new(GeometryType::Polygon).with("class", "park");
    /// let cx = EvalContext::new(&palette).with_feature(&park);
    /// assert_eq!(color.eval_palette_color(&cx), Some(PaletteColor::Token(1)));
    /// # Ok::<(), level_style::StyleError>(())
    /// ```
    pub fn eval_palette_color(&self, cx: &EvalContext<'_>) -> Option<PaletteColor> {
        self.inner.node.eval_palette_color(cx).ok()
    }

    /// Whether the expression depends on the map language (`localized_name()`).
    pub fn uses_language(&self) -> bool {
        self.inner.deps.has(Deps::LANGUAGE)
    }

    /// The expression's value if it depends on nothing at all (not even the palette).
    pub fn constant_value(&self) -> Option<&Value<'static>> {
        match &self.inner.node {
            Node::Const(value) if self.inner.deps.is_empty() => Some(value),
            _ => None,
        }
    }

    /// Evaluates the expression. `None` means it failed at runtime (see `docs/STYLE.md` §9.8), such as arithmetic
    /// on a property that isn't a number.
    pub fn eval<'a>(&'a self, cx: &EvalContext<'a>) -> Option<Value<'a>> {
        self.inner.node.eval(cx).ok()
    }

    /// Evaluates to a number, without allocating. `None` if the result isn't a finite number.
    pub fn eval_number(&self, cx: &EvalContext<'_>) -> Option<f64> {
        self.inner.node.eval_num(cx).ok().filter(|n| n.is_finite())
    }

    /// Evaluates to a bool, without allocating. `null` counts as `false`; `None` means a runtime failure.
    pub fn eval_bool(&self, cx: &EvalContext<'_>) -> Option<bool> {
        self.inner.node.eval_bool(cx).ok()
    }

    /// Evaluates to a colour, without allocating. Strings in a colour syntax are parsed.
    pub fn eval_color(&self, cx: &EvalContext<'_>) -> Option<Color> {
        self.inner.node.eval_color(cx).ok()
    }

    /// Evaluates to text: strings as they are (borrowed from the feature when possible), numbers and bools
    /// converted. `None` for anything else, including `null`.
    pub fn eval_str<'a>(&'a self, cx: &EvalContext<'a>) -> Option<Cow<'a, str>> {
        node::value_to_text(self.inner.node.eval(cx).ok()?).ok()
    }

    /// Calls `f` with every feature property key the expression reads (via bare identifiers, `get()` and `has()`),
    /// so a tile decoder can skip the others. `localized_name()` reads `name:<language>`, `name:en`, `name:latin`
    /// and `name`; check [`Expression::uses_language`] for it.
    pub fn for_each_property_key(&self, mut f: impl FnMut(&str)) {
        self.inner.node.visit(&mut |node| match node {
            Node::Prop(key) | Node::Has(key) => f(key),
            Node::LocalizedName => {
                for key in ["name:en", "name:latin", "name"] {
                    f(key);
                }
            }
            _ => {}
        });
    }

    /// The zoom levels at which to sample a zoom-and-feature value for a tile shown over `min_zoom..=max_zoom`,
    /// and the curve to blend between them per frame. See `docs/STYLE.md` §10.
    ///
    /// ```
    /// use level_style::{EvalContext, Expression, Palette, SimpleFeature, GeometryType, Type};
    /// let width = Expression::compile("interpolate(exp(2), zoom, 12 => rank, 16 => rank * 8)", Type::Number)?;
    /// let stops = width.zoom_stops(14.0, 15.0);
    /// assert_eq!((stops.lower, stops.upper), (12.0, 16.0));
    /// // Per feature, at tile build:
    /// let road = SimpleFeature::new(GeometryType::Line).with("rank", 2.0);
    /// let palette = Palette::new();
    /// let at = |zoom| width.eval_number(&EvalContext::new(&palette).with_feature(&road).with_zoom(zoom)).unwrap();
    /// let (a, b) = (at(stops.lower), at(stops.upper));
    /// // Per frame: blending the two samples reproduces the exact value.
    /// let t = f64::from(stops.factor(14.5));
    /// assert!((a + (b - a) * t - at(14.5)).abs() < 1e-5);
    /// # Ok::<(), level_style::StyleError>(())
    /// ```
    pub fn zoom_stops(&self, min_zoom: f64, max_zoom: f64) -> ZoomStops {
        if !self.class().depends_on_zoom() {
            return ZoomStops::fixed(min_zoom.min(max_zoom));
        }
        zoom_stops(&self.inner.node, min_zoom, max_zoom)
    }

    pub(crate) fn node(&self) -> &Node {
        &self.inner.node
    }

    pub(crate) fn deps(&self) -> Deps {
        self.inner.deps
    }
}

impl PartialEq for Expression {
    /// Two expressions are equal when they compile to the same tree, whatever their formatting.
    fn eq(&self, other: &Expression) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
            || (self.inner.ty == other.inner.ty && self.inner.node == other.inner.node)
    }
}

impl fmt::Debug for Expression {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Expression")
            .field("source", &self.source())
            .field("type", &self.result_type())
            .field("class", &self.class())
            .field("uses_palette", &self.uses_palette())
            .finish()
    }
}

/// Shows the source text.
impl fmt::Display for Expression {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.source())
    }
}

/// How a colour expression uses the palette, from [`Expression::palette_use`]. Ordered from least to most dependent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PaletteUse {
    /// It doesn't read the palette.
    None,
    /// Its result is always a colour computed without the palette, or one palette token as it is:
    /// `class == 'park' ? @park : #cccccc`.
    Select,
    /// It computes with palette colours (`mix(@land, @water, 0.5)`, `alpha(@land, rank / 10)`, or a token in a
    /// condition), so its result depends on the palette's values.
    Compute,
}

/// A colour that may be a palette token, from [`Expression::eval_palette_color`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PaletteColor {
    /// A colour, independent of the palette.
    Color(Color),
    /// The palette token at this [position](crate::Palette::position): the same in every theme of a style.
    Token(usize),
}

impl PaletteColor {
    /// The colour, looking tokens up in `palette` (transparent if it hasn't got the token).
    pub fn resolve(self, palette: &crate::Palette) -> Color {
        match self {
            PaletteColor::Color(color) => color,
            PaletteColor::Token(i) => palette.iter().nth(i).map_or(Color::TRANSPARENT, |(_, color)| color),
        }
    }
}

/// Two zoom levels at which a zoom-and-feature value is sampled per feature, and how to blend between the two
/// samples per frame. Returned by [`Expression::zoom_stops`] and [`Property::zoom_stops`](crate::Property::zoom_stops).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ZoomStops {
    /// The zoom of the first sample.
    pub lower: f64,
    /// The zoom of the second sample.
    pub upper: f64,
    blend: Blend,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Blend {
    Curve(Curve),
    /// A `step`: jumps from the first sample to the second at `upper`.
    Step,
}

impl ZoomStops {
    /// Both samples at `zoom`, with a factor of 0: for values that don't depend on zoom.
    pub(crate) fn fixed(zoom: f64) -> ZoomStops {
        ZoomStops { lower: zoom, upper: zoom, blend: Blend::Curve(Curve::Linear) }
    }

    /// The blend factor at `zoom`: 0 means the `lower` sample, 1 the `upper` one.
    pub fn factor(&self, zoom: f64) -> f32 {
        let t = match self.blend {
            Blend::Curve(curve) => curve.factor(zoom, self.lower, self.upper),
            Blend::Step => {
                if self.upper > self.lower && zoom >= self.upper {
                    1.0
                } else {
                    0.0
                }
            }
        };
        t as f32
    }
}

fn zoom_stops(node: &Node, min_zoom: f64, max_zoom: f64) -> ZoomStops {
    let (min_zoom, max_zoom) = if min_zoom <= max_zoom { (min_zoom, max_zoom) } else { (max_zoom, min_zoom) };
    let linear = ZoomStops { lower: min_zoom, upper: max_zoom, blend: Blend::Curve(Curve::Linear) };
    match node {
        Node::Interpolate(i) if matches!(i.input, Node::Zoom) => {
            let (Some(&first), Some(&last)) = (i.stops.first(), i.stops.last()) else { return linear };
            let lower = i.stops.iter().rev().find(|&&s| s <= min_zoom).copied().unwrap_or(first);
            let upper = i.stops.iter().find(|&&s| s >= max_zoom).copied().unwrap_or(last);
            ZoomStops { lower, upper: upper.max(lower), blend: Blend::Curve(i.curve) }
        }
        Node::Step(s) if matches!(s.input, Node::Zoom) => {
            match s.stops.iter().find(|&&stop| stop > min_zoom && stop <= max_zoom) {
                Some(&stop) => ZoomStops { lower: min_zoom, upper: stop, blend: Blend::Step },
                None => ZoomStops { lower: min_zoom, upper: min_zoom, blend: Blend::Step },
            }
        }
        _ => linear,
    }
}

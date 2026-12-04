//! Typed property values: a constant or a compiled expression.

use std::fmt;

use jsonc_parser::ast;
use schemars::JsonSchema;
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::diag::DiagnosticKind;
use crate::expr::compile::CompileOptions;
use crate::reader::{Reader, Usage, describe, number_value, range_error, span};
use crate::spec::{PropertyKind, PropertySpec};
use crate::suggest::did_you_mean;
use crate::{Color, EvalClass, EvalContext, Expression, PaletteColor, PaletteUse, Type, Value, ZoomStops};

/// A property value: a constant, or an expression evaluated per zoom, feature or state.
///
/// ```
/// use level_style::{EvalClass, EvalContext, Palette, Style};
/// let style = Style::from_jsonc(r#"{ "version": 1, "sources": { "s": { "type": "geojson", "data": "x.json" } },
///   "layers": [{ "id": "l", "type": "line", "source": "s", "width": "interpolate(linear, zoom, 10 => 1, 20 => 11)" }] }"#)?;
/// let level_style::LayerKind::Line(line) = &style.layers()[0].kind else { unreachable!() };
/// assert_eq!(line.paint.width.class(), EvalClass::ZOOM);
/// let palette = Palette::new();
/// assert_eq!(line.paint.width.eval(&EvalContext::new(&palette).with_zoom(15.0)), 6.0);
/// assert_eq!(line.paint.color.constant(), Some(&level_style::Color::BLACK));
/// # Ok::<(), level_style::StyleError>(())
/// ```
#[derive(Clone, PartialEq)]
pub struct Property<T> {
    repr: Repr<T>,
}

#[derive(Clone, PartialEq)]
enum Repr<T> {
    Constant(T),
    Expression { expression: Expression, fallback: T, min: f64, max: f64 },
}

impl<T: PropertyType> Property<T> {
    /// A constant property.
    pub fn from_constant(value: T) -> Property<T> {
        Property { repr: Repr::Constant(value) }
    }

    /// A property computed by `expression`, using `fallback` when evaluation fails.
    pub fn from_expression(expression: Expression, fallback: T) -> Property<T> {
        Property { repr: Repr::Expression { expression, fallback, min: f64::NEG_INFINITY, max: f64::INFINITY } }
    }

    /// The value, if it is a constant. Palette colours (`"@water"`) are not constants: they change with the theme.
    pub fn constant(&self) -> Option<&T> {
        match &self.repr {
            Repr::Constant(value) => Some(value),
            Repr::Expression { .. } => None,
        }
    }

    /// The expression, if the value isn't a constant.
    pub fn expression(&self) -> Option<&Expression> {
        match &self.repr {
            Repr::Constant(_) => None,
            Repr::Expression { expression, .. } => Some(expression),
        }
    }

    /// What the value depends on. Constants and palette-only expressions are [`EvalClass::CONSTANT`].
    pub fn class(&self) -> EvalClass {
        self.expression().map_or(EvalClass::CONSTANT, Expression::class)
    }

    /// Whether the value reads the palette, so it changes (and animates) with the theme.
    pub fn uses_palette(&self) -> bool {
        self.expression().is_some_and(Expression::uses_palette)
    }

    /// Whether the value depends on the map language.
    pub fn uses_language(&self) -> bool {
        self.expression().is_some_and(Expression::uses_language)
    }

    /// The value used when evaluation fails at runtime: the property's default.
    pub fn fallback(&self) -> &T {
        match &self.repr {
            Repr::Constant(value) => value,
            Repr::Expression { fallback, .. } => fallback,
        }
    }

    /// Evaluates the property. It never fails: when the expression fails at runtime (see `docs/STYLE.md` §9.8), the
    /// property's default is used. Numbers are clamped to the property's range.
    pub fn eval(&self, cx: &EvalContext<'_>) -> T {
        match &self.repr {
            Repr::Constant(value) => value.clone(),
            Repr::Expression { expression, fallback, min, max } => match T::from_expression(expression, cx) {
                Some(value) => value.clamp_to(*min, *max),
                None => fallback.clone(),
            },
        }
    }

    /// For a zoom-and-feature value: the zoom levels to sample per feature for a tile shown over
    /// `min_zoom..=max_zoom`, and the per-frame blend. See [`Expression::zoom_stops`].
    pub fn zoom_stops(&self, min_zoom: f64, max_zoom: f64) -> ZoomStops {
        match self.expression() {
            Some(expression) => expression.zoom_stops(min_zoom, max_zoom),
            None => ZoomStops::fixed(min_zoom),
        }
    }

    fn with_range(mut self, lo: f64, hi: f64) -> Property<T> {
        if let Repr::Expression { min, max, .. } = &mut self.repr {
            (*min, *max) = (lo, hi);
        }
        self
    }
}

impl Property<Color> {
    /// How the colour uses the palette (constants don't). See [`Expression::palette_use`].
    pub fn palette_use(&self) -> PaletteUse {
        self.expression().map_or(PaletteUse::None, Expression::palette_use)
    }

    /// Evaluates the colour, keeping a palette token chosen as a whole as the token (see
    /// [`Expression::eval_palette_color`]). Like [`eval`](Self::eval), it never fails: the default is used instead.
    pub fn eval_palette_color(&self, cx: &EvalContext<'_>) -> PaletteColor {
        match &self.repr {
            Repr::Constant(color) => PaletteColor::Color(*color),
            Repr::Expression { expression, fallback, .. } => {
                expression.eval_palette_color(cx).unwrap_or(PaletteColor::Color(*fallback))
            }
        }
    }
}

impl<T: fmt::Debug> fmt::Debug for Property<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.repr {
            Repr::Constant(value) => f.debug_tuple("Constant").field(value).finish(),
            Repr::Expression { expression, .. } => f.debug_tuple("Expression").field(&expression.source()).finish(),
        }
    }
}

mod sealed {
    pub trait Sealed {}
    impl Sealed for f64 {}
    impl Sealed for bool {}
    impl Sealed for String {}
    impl Sealed for crate::Color {}
    impl Sealed for [f64; 2] {}
    impl Sealed for Vec<f64> {}
}
pub(crate) use sealed::Sealed;

/// A type a [`Property`] can hold. Implemented for `f64`, `bool`, `String`, [`Color`], `[f64; 2]`, `Vec<f64>` and
/// the keyword enums; it can't be implemented outside this crate.
pub trait PropertyType: Clone + PartialEq + fmt::Debug + Sealed {
    /// The static type expressions for the property must produce.
    const TYPE: Type;

    /// Evaluates `expression` into this type, or `None` on a runtime failure.
    #[doc(hidden)]
    fn from_expression(expression: &Expression, cx: &EvalContext<'_>) -> Option<Self>;

    /// Converts a constant value (from constant folding) into this type.
    #[doc(hidden)]
    fn from_value(value: &Value<'_>) -> Option<Self>;

    /// Clamps numbers into `min..=max`.
    #[doc(hidden)]
    fn clamp_to(self, _min: f64, _max: f64) -> Self {
        self
    }

    /// Checks a constant against the property's range, returning the problem.
    #[doc(hidden)]
    fn check(&self, _spec: &PropertySpec) -> Option<String> {
        None
    }
}

fn clamp(x: f64, min: f64, max: f64) -> f64 {
    x.max(min).min(max)
}

impl PropertyType for f64 {
    const TYPE: Type = Type::Number;

    fn from_expression(expression: &Expression, cx: &EvalContext<'_>) -> Option<f64> {
        expression.eval_number(cx)
    }

    fn from_value(value: &Value<'_>) -> Option<f64> {
        value.as_f64()
    }

    fn clamp_to(self, min: f64, max: f64) -> f64 {
        clamp(self, min, max)
    }

    fn check(&self, spec: &PropertySpec) -> Option<String> {
        range_error(&format!("`{}`", spec.name), *self, spec.min, spec.max)
    }
}

impl PropertyType for bool {
    const TYPE: Type = Type::Bool;

    fn from_expression(expression: &Expression, cx: &EvalContext<'_>) -> Option<bool> {
        expression.eval_bool(cx)
    }

    fn from_value(value: &Value<'_>) -> Option<bool> {
        match value {
            Value::Bool(b) => Some(*b),
            Value::Null => Some(false),
            _ => None,
        }
    }
}

impl PropertyType for Color {
    const TYPE: Type = Type::Color;

    fn from_expression(expression: &Expression, cx: &EvalContext<'_>) -> Option<Color> {
        expression.eval_color(cx)
    }

    fn from_value(value: &Value<'_>) -> Option<Color> {
        match value {
            Value::Color(c) => Some(*c),
            Value::String(s) => Color::parse(s).ok(),
            _ => None,
        }
    }
}

impl PropertyType for String {
    const TYPE: Type = Type::String;

    fn from_expression(expression: &Expression, cx: &EvalContext<'_>) -> Option<String> {
        expression.eval_str(cx).map(|s| s.into_owned())
    }

    fn from_value(value: &Value<'_>) -> Option<String> {
        match value {
            Value::String(s) => Some(s.to_string()),
            Value::Number(_) | Value::Bool(_) => Some(value.to_string()),
            _ => None,
        }
    }
}

fn numbers(value: &Value<'_>) -> Option<Vec<f64>> {
    value.as_array()?.iter().map(Value::as_f64).collect()
}

impl PropertyType for [f64; 2] {
    const TYPE: Type = Type::number_array(Some(2));

    fn from_expression(expression: &Expression, cx: &EvalContext<'_>) -> Option<[f64; 2]> {
        Self::from_value(&expression.eval(cx)?)
    }

    fn from_value(value: &Value<'_>) -> Option<[f64; 2]> {
        match value.as_array()? {
            [Value::Number(x), Value::Number(y)] => Some([*x, *y]),
            _ => None,
        }
    }

    fn clamp_to(self, min: f64, max: f64) -> [f64; 2] {
        self.map(|x| clamp(x, min, max))
    }

    fn check(&self, spec: &PropertySpec) -> Option<String> {
        self.iter().find_map(|x| range_error(&format!("each value of `{}`", spec.name), *x, spec.min, spec.max))
    }
}

impl PropertyType for Vec<f64> {
    const TYPE: Type = Type::number_array(None);

    fn from_expression(expression: &Expression, cx: &EvalContext<'_>) -> Option<Vec<f64>> {
        Self::from_value(&expression.eval(cx)?)
    }

    fn from_value(value: &Value<'_>) -> Option<Vec<f64>> {
        numbers(value)
    }

    fn clamp_to(self, min: f64, max: f64) -> Vec<f64> {
        self.into_iter().map(|x| clamp(x, min, max)).collect()
    }

    fn check(&self, spec: &PropertySpec) -> Option<String> {
        if self.is_empty() || self.len() > 8 {
            return Some(format!("`{}` needs 1 to 8 values, found {}", spec.name, self.len()));
        }
        if let Some(problem) =
            self.iter().find_map(|x| range_error(&format!("each value of `{}`", spec.name), *x, spec.min, spec.max))
        {
            return Some(problem);
        }
        (self.iter().sum::<f64>() <= 0.0).then(|| format!("`{}` needs at least one length above 0", spec.name))
    }
}

/// A keyword enum, such as [`Anchor`](crate::Anchor).
pub trait Keyword: Copy + Eq + fmt::Debug + 'static {
    /// Every keyword, in documentation order.
    const KEYWORDS: &'static [&'static str];
    /// The value for a keyword.
    fn from_keyword(keyword: &str) -> Option<Self>;
    /// The keyword for this value.
    fn keyword(self) -> &'static str;
}

impl<K: Keyword + Sealed> PropertyType for K {
    const TYPE: Type = Type::String;

    fn from_expression(expression: &Expression, cx: &EvalContext<'_>) -> Option<K> {
        K::from_keyword(&expression.eval_str(cx)?)
    }

    fn from_value(value: &Value<'_>) -> Option<K> {
        K::from_keyword(value.as_str()?)
    }
}

/// How a property's value is read from JSON: implemented for every field type of the property groups.
pub(crate) trait Field: Sized + Clone {
    /// The serde type mirroring the JSON, for the schema.
    type Raw: JsonSchema + Serialize + DeserializeOwned;
    /// Describes the type in docs and schemas.
    const TYPE_NAME: &'static str;
    /// Valid keywords, for keyword fields.
    const KEYWORDS: &'static [&'static str] = &[];
    /// The properties of nested groups.
    const CHILDREN: &'static [PropertySpec] = &[];

    /// Parses `value`, reporting problems; `default` is the property's default, used as the runtime fallback.
    fn parse(r: &mut Reader<'_>, value: &ast::Value<'_>, spec: &PropertySpec, default: Option<&Self>) -> Option<Self>;

    /// Whether the value is stored per feature in tiles (it reads feature data or state): changing it means rebuilding
    /// them.
    fn per_feature(&self) -> bool {
        false
    }

    /// Calls `f` with every expression in the value.
    fn for_each_expression(&self, _f: &mut dyn FnMut(&Expression)) {}

    /// Whether `self` and `other` differ in a layout or constant value nested inside (a paint group can hold layout
    /// properties, such as `text_background.padding`).
    fn layout_differs(&self, _other: &Self) -> bool {
        false
    }

    /// A group with its defaults, for nested groups (so setting `group.key` works while `group` is unset).
    fn default_group() -> Option<Self> {
        None
    }

    /// Sets a nested key (`rest` is the part after the dot), for nested groups.
    fn set_nested(
        &mut self,
        _r: &mut Reader<'_>,
        _rest: &str,
        _key_range: std::ops::Range<usize>,
        _value: &ast::Value<'_>,
    ) -> SetOutcome {
        SetOutcome::Unknown
    }
}

/// The result of setting one key on a property group.
#[derive(Clone, Copy, Debug)]
pub(crate) enum SetOutcome {
    /// The key isn't a property of this group.
    Unknown,
    /// The value was invalid; a diagnostic was reported.
    Invalid,
    /// The value was set.
    Set(Assigned),
}

/// What changed when a property was set.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Assigned {
    pub(crate) kind: PropertyKind,
    /// Whether the value changed.
    pub(crate) changed: bool,
    /// Whether the old or the new value is computed per feature.
    pub(crate) per_feature: bool,
}

/// Compile options for a property's expression.
fn options(spec: &PropertySpec, expected: Type) -> CompileOptions<'static> {
    let mut options = CompileOptions::new(expected);
    if !spec.keywords.is_empty() {
        options.keywords = Some(spec.keywords);
    }
    options.reject_bare_identifier = expected == Type::Color;
    options
}

/// Reads a property that may be an expression.
fn parse_property<T: PropertyType>(
    r: &mut Reader<'_>,
    value: &ast::Value<'_>,
    spec: &PropertySpec,
    fallback: T,
    constant: impl FnOnce(&mut Reader<'_>, &ast::Value<'_>) -> Option<Option<T>>,
) -> Option<Property<T>> {
    let is_expression = match value {
        ast::Value::StringLit(_) => true,
        ast::Value::Array(a) => {
            !a.elements.is_empty() && a.elements.iter().all(|e| matches!(e, ast::Value::StringLit(_)))
        }
        _ => false,
    };
    if !is_expression {
        let parsed = constant(r, value)?;
        let Some(parsed) = parsed else {
            let message =
                format!("`{}` must be {}, found {}", spec.name, expected_description::<T>(spec), describe(value));
            r.error(DiagnosticKind::TypeMismatch, span(value), message);
            return None;
        };
        return check_constant(r, value, spec, parsed).map(Property::from_constant);
    }
    let usage = Usage::Property { name: spec.name, kind: spec.kind, layer_type: layer_type_hint(r) };
    let expression = r.expression(value, &options(spec, T::TYPE), spec.expressions, usage)?;
    if let Some(constant) = expression.constant_value() {
        let Some(converted) = T::from_value(constant) else {
            let message = match constant {
                Value::Null => format!("`{}` is null; remove the key to use its default", spec.name),
                Value::String(s) if T::TYPE == Type::Color => format!("'{s}' is not a colour"),
                other => format!("`{}` can't be {}", spec.name, other.type_name()),
            };
            r.error(DiagnosticKind::InvalidValue, span(value), message);
            return None;
        };
        return check_constant(r, value, spec, converted).map(Property::from_constant);
    }
    if expression.deps().is_empty() {
        r.error(
            DiagnosticKind::InvalidValue,
            span(value),
            format!("`{}` always fails to evaluate, so it would always use its default", spec.name),
        )
        .hint = Some("check for divisions by zero and conversions such as to_number('abc')".into());
        return None;
    }
    Some(Property::from_expression(expression, fallback).with_range(spec.min, spec.max))
}

fn check_constant<T: PropertyType>(
    r: &mut Reader<'_>,
    value: &ast::Value<'_>,
    spec: &PropertySpec,
    parsed: T,
) -> Option<T> {
    match parsed.check(spec) {
        Some(problem) => {
            r.error(DiagnosticKind::InvalidValue, span(value), problem);
            None
        }
        None => Some(parsed),
    }
}

fn expected_description<T: PropertyType>(spec: &PropertySpec) -> String {
    match T::TYPE {
        Type::Number => "a number or an expression".into(),
        Type::Color => "a colour such as \"#ff8800\" or \"@token\"".into(),
        Type::String if !spec.keywords.is_empty() => format!("one of {}, or an expression", quoted(spec.keywords)),
        Type::String => "an expression string, such as \"name\" or \"'literal text'\"".into(),
        Type::Array { len: Some(2), .. } => "[x, y] or an expression".into(),
        Type::Array { .. } => "an array of numbers or an expression".into(),
        _ => "a value or an expression".into(),
    }
}

fn quoted(keywords: &[&str]) -> String {
    keywords.iter().map(|k| format!("\"{k}\"")).collect::<Vec<_>>().join(", ")
}

/// The layer type being read, for dependency messages ("background layers have no features").
fn layer_type_hint(r: &Reader<'_>) -> &'static str {
    r.layer_type.unwrap_or_default()
}

impl Field for Property<f64> {
    type Raw = crate::schema::NumberValue;
    const TYPE_NAME: &'static str = "number";

    fn parse(r: &mut Reader<'_>, value: &ast::Value<'_>, spec: &PropertySpec, default: Option<&Self>) -> Option<Self> {
        let fallback = default.and_then(|d| d.constant().copied()).unwrap_or(0.0);
        parse_property(r, value, spec, fallback, |_, value| {
            Some(match value {
                ast::Value::NumberLit(n) => number_value(n),
                _ => None,
            })
        })
    }

    fn per_feature(&self) -> bool {
        self.class().varies_per_feature()
    }

    fn for_each_expression(&self, f: &mut dyn FnMut(&Expression)) {
        self.expression().into_iter().for_each(f);
    }
}

impl Field for Property<Color> {
    type Raw = crate::schema::ColorValue;
    const TYPE_NAME: &'static str = "color";

    fn parse(r: &mut Reader<'_>, value: &ast::Value<'_>, spec: &PropertySpec, default: Option<&Self>) -> Option<Self> {
        let fallback = default.and_then(|d| d.constant().copied()).unwrap_or(Color::TRANSPARENT);
        parse_property(r, value, spec, fallback, |_, _| Some(None))
    }

    fn per_feature(&self) -> bool {
        self.class().varies_per_feature()
    }

    fn for_each_expression(&self, f: &mut dyn FnMut(&Expression)) {
        self.expression().into_iter().for_each(f);
    }
}

impl Field for Property<String> {
    type Raw = crate::schema::StringExpression;
    const TYPE_NAME: &'static str = "string";

    fn parse(r: &mut Reader<'_>, value: &ast::Value<'_>, spec: &PropertySpec, default: Option<&Self>) -> Option<Self> {
        let fallback = default.and_then(|d| d.constant().cloned()).unwrap_or_default();
        if !matches!(value, ast::Value::StringLit(_) | ast::Value::Array(_)) {
            let literal = crate::reader::to_json(value).to_string();
            r.error(
                DiagnosticKind::TypeMismatch,
                span(value),
                format!("`{}` must be an expression string, found {}", spec.name, describe(value)),
            )
            .hint = Some(format!("string properties are expressions; for literal text write \"'{literal}'\""));
            return None;
        }
        parse_property(r, value, spec, fallback, |_, _| Some(None))
    }

    fn per_feature(&self) -> bool {
        self.class().varies_per_feature()
    }

    fn for_each_expression(&self, f: &mut dyn FnMut(&Expression)) {
        self.expression().into_iter().for_each(f);
    }
}

fn json_numbers(value: &ast::Value<'_>) -> Option<Vec<f64>> {
    match value {
        ast::Value::Array(array) => array
            .elements
            .iter()
            .map(|e| match e {
                ast::Value::NumberLit(n) => number_value(n),
                _ => None,
            })
            .collect(),
        _ => None,
    }
}

impl Field for Property<[f64; 2]> {
    type Raw = crate::schema::PairValue;
    const TYPE_NAME: &'static str = "[number, number]";

    fn parse(r: &mut Reader<'_>, value: &ast::Value<'_>, spec: &PropertySpec, default: Option<&Self>) -> Option<Self> {
        let fallback = default.and_then(|d| d.constant().copied()).unwrap_or([0.0, 0.0]);
        parse_property(r, value, spec, fallback, |_, value| {
            Some(json_numbers(value).and_then(|n| <[f64; 2]>::try_from(n.as_slice()).ok()))
        })
    }

    fn per_feature(&self) -> bool {
        self.class().varies_per_feature()
    }

    fn for_each_expression(&self, f: &mut dyn FnMut(&Expression)) {
        self.expression().into_iter().for_each(f);
    }
}

impl Field for Property<Vec<f64>> {
    type Raw = crate::schema::NumberListValue;
    const TYPE_NAME: &'static str = "number[]";

    fn parse(r: &mut Reader<'_>, value: &ast::Value<'_>, spec: &PropertySpec, default: Option<&Self>) -> Option<Self> {
        let fallback = default.and_then(|d| d.constant().cloned()).unwrap_or_default();
        parse_property(r, value, spec, fallback, |_, value| Some(json_numbers(value)))
    }

    fn per_feature(&self) -> bool {
        self.class().varies_per_feature()
    }

    fn for_each_expression(&self, f: &mut dyn FnMut(&Expression)) {
        self.expression().into_iter().for_each(f);
    }
}

impl<K: Keyword + Sealed + JsonSchema + Serialize + DeserializeOwned> Field for Property<K> {
    type Raw = crate::schema::KeywordValue<K>;
    const TYPE_NAME: &'static str = "keyword";
    const KEYWORDS: &'static [&'static str] = K::KEYWORDS;

    fn parse(r: &mut Reader<'_>, value: &ast::Value<'_>, spec: &PropertySpec, default: Option<&Self>) -> Option<Self> {
        if let ast::Value::StringLit(s) = value
            && let Some(keyword) = K::from_keyword(&s.value)
        {
            return Some(Property::from_constant(keyword));
        }
        let fallback = default.and_then(|d| d.constant().copied()).or_else(|| K::from_keyword(K::KEYWORDS[0]))?;
        parse_property(r, value, spec, fallback, |_, _| Some(None))
    }

    fn per_feature(&self) -> bool {
        self.class().varies_per_feature()
    }

    fn for_each_expression(&self, f: &mut dyn FnMut(&Expression)) {
        self.expression().into_iter().for_each(f);
    }
}

impl Field for bool {
    type Raw = bool;
    const TYPE_NAME: &'static str = "bool";

    fn parse(r: &mut Reader<'_>, value: &ast::Value<'_>, spec: &PropertySpec, _: Option<&Self>) -> Option<Self> {
        r.expect_bool(value, &format!("`{}`", spec.name))
    }
}

impl Field for f64 {
    type Raw = f64;
    const TYPE_NAME: &'static str = "number";

    fn parse(r: &mut Reader<'_>, value: &ast::Value<'_>, spec: &PropertySpec, _: Option<&Self>) -> Option<Self> {
        if let ast::Value::StringLit(_) = value {
            r.error(
                DiagnosticKind::TypeMismatch,
                span(value),
                format!("`{}` must be a constant number, found a string", spec.name),
            )
            .hint = Some("this property doesn't take expressions".into());
            return None;
        }
        r.expect_number(value, &format!("`{}`", spec.name), spec.min, spec.max)
    }
}

/// Reads a constant keyword.
pub(crate) fn parse_keyword<K: Keyword>(r: &mut Reader<'_>, value: &ast::Value<'_>, what: &str) -> Option<K> {
    let text = r.expect_string(value, what)?;
    if let Some(keyword) = K::from_keyword(text) {
        return Some(keyword);
    }
    let hint = match did_you_mean(text, K::KEYWORDS.iter().copied()) {
        Some(best) => format!("did you mean \"{best}\"?"),
        None => format!("use one of {}", quoted(K::KEYWORDS)),
    };
    let message = format!("{what} must be one of {}, found \"{text}\"", quoted(K::KEYWORDS));
    r.error(DiagnosticKind::InvalidValue, span(value), message).hint = Some(hint);
    None
}

/// Whether a group type has layout or constant properties (at any depth).
fn has_layout_children<T: Field>() -> bool {
    fn any(specs: &[PropertySpec]) -> bool {
        specs.iter().any(|s| s.kind != PropertyKind::Paint || any(s.children))
    }
    any(T::CHILDREN)
}

/// A constant keyword field (such as `cap`).
pub(crate) trait ConstantKeyword: Keyword + JsonSchema + Serialize + DeserializeOwned {}

impl<K: ConstantKeyword> Field for K {
    type Raw = K;
    const TYPE_NAME: &'static str = "keyword";
    const KEYWORDS: &'static [&'static str] = K::KEYWORDS;

    fn parse(r: &mut Reader<'_>, value: &ast::Value<'_>, spec: &PropertySpec, _: Option<&Self>) -> Option<Self> {
        parse_keyword(r, value, &format!("`{}`", spec.name))
    }
}

impl<T: Field> Field for Option<T> {
    type Raw = T::Raw;
    const TYPE_NAME: &'static str = T::TYPE_NAME;
    const KEYWORDS: &'static [&'static str] = T::KEYWORDS;
    const CHILDREN: &'static [PropertySpec] = T::CHILDREN;

    fn parse(r: &mut Reader<'_>, value: &ast::Value<'_>, spec: &PropertySpec, default: Option<&Self>) -> Option<Self> {
        if let ast::Value::NullKeyword(_) = value {
            return Some(None);
        }
        T::parse(r, value, spec, default.and_then(Option::as_ref)).map(Some)
    }

    fn per_feature(&self) -> bool {
        self.as_ref().is_some_and(T::per_feature)
    }

    fn for_each_expression(&self, f: &mut dyn FnMut(&Expression)) {
        if let Some(value) = self {
            value.for_each_expression(f);
        }
    }

    fn layout_differs(&self, other: &Self) -> bool {
        match (self, other) {
            (Some(a), Some(b)) => a.layout_differs(b),
            (None, None) => false,
            // A group appears or disappears with all its values.
            _ => has_layout_children::<T>(),
        }
    }

    fn set_nested(
        &mut self,
        r: &mut Reader<'_>,
        rest: &str,
        key_range: std::ops::Range<usize>,
        value: &ast::Value<'_>,
    ) -> SetOutcome {
        match self {
            Some(inner) => inner.set_nested(r, rest, key_range, value),
            None => {
                // Setting a key of an unset group creates the group with its defaults first.
                let Some(mut group) = T::default_group() else { return SetOutcome::Unknown };
                let outcome = group.set_nested(r, rest, key_range, value);
                if let SetOutcome::Set(assigned) = outcome {
                    *self = Some(group);
                    let kind = if has_layout_children::<T>() { PropertyKind::Layout } else { assigned.kind };
                    return SetOutcome::Set(Assigned { kind, changed: true, ..assigned });
                }
                outcome
            }
        }
    }
}

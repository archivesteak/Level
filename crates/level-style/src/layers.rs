//! Layer types and their typed properties.
//!
//! Each property group is declared once, with [`property_group!`], which generates the typed struct, its
//! [`PropertySpec`] table, its defaults (parsed from the same JSON text that `docs/STYLE.md` shows), the setter used
//! by both loading and runtime editing, and the serde mirror used for the JSON Schema.

use std::ops::Range;
use std::sync::LazyLock;

use jsonc_parser::ast;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::diag::DiagnosticKind;
use crate::property::{Assigned, ConstantKeyword, Field, Keyword, Property, SetOutcome, parse_keyword};
use crate::reader::{Env, Reader, describe, span};
use crate::spec::{PropertyKind, PropertySpec};
use crate::suggest::did_you_mean;
use crate::{Color, EvalClass, Expression};

macro_rules! keywords {
    (
        $(#[doc = $doc:literal])*
        $name:ident, default $default:ident {
            $( $(#[doc = $vdoc:literal])* $variant:ident = $keyword:literal, )+
        }
    ) => {
        $(#[doc = $doc])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
        pub enum $name {
            $( $(#[doc = $vdoc])* #[serde(rename = $keyword)] $variant, )+
        }

        impl $name {
            /// Every keyword, in documentation order.
            pub const KEYWORDS: &'static [&'static str] = &[$($keyword),+];

            /// The keyword, as written in styles.
            pub fn as_str(self) -> &'static str {
                match self {
                    $( $name::$variant => $keyword, )+
                }
            }

            /// The value for a keyword.
            pub fn from_keyword(keyword: &str) -> Option<$name> {
                match keyword {
                    $( $keyword => Some($name::$variant), )+
                    _ => None,
                }
            }
        }

        impl Default for $name {
            fn default() -> $name {
                $name::$default
            }
        }

        impl Keyword for $name {
            const KEYWORDS: &'static [&'static str] = $name::KEYWORDS;

            fn from_keyword(keyword: &str) -> Option<$name> {
                $name::from_keyword(keyword)
            }

            fn keyword(self) -> &'static str {
                self.as_str()
            }
        }

        impl crate::property::Sealed for $name {}

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(self.as_str())
            }
        }
    };
}

keywords! {
    /// How line ends are drawn.
    LineCap, default Butt {
        /// Square, ending exactly at the end point.
        Butt = "butt",
        /// A half circle beyond the end point.
        Round = "round",
        /// A half square beyond the end point.
        Square = "square",
    }
}

keywords! {
    /// How line segments are joined.
    LineJoin, default Miter {
        /// A sharp corner, bevelled beyond `miter_limit`.
        Miter = "miter",
        /// A flat corner.
        Bevel = "bevel",
        /// A rounded corner.
        Round = "round",
    }
}

keywords! {
    /// Where symbols are placed.
    SymbolPlacement, default Point {
        /// At the feature's point (or a polygon's label point).
        Point = "point",
        /// Repeated along lines, following them.
        Line = "line",
        /// Once, at the middle of each line.
        LineCenter = "line_center",
    }
}

keywords! {
    /// The part of a label or icon placed at its anchor point.
    Anchor, default Center {
        /// The centre.
        Center = "center",
        /// The middle of the left edge.
        Left = "left",
        /// The middle of the right edge.
        Right = "right",
        /// The middle of the top edge.
        Top = "top",
        /// The middle of the bottom edge.
        Bottom = "bottom",
        /// The top-left corner.
        TopLeft = "top_left",
        /// The top-right corner.
        TopRight = "top_right",
        /// The bottom-left corner.
        BottomLeft = "bottom_left",
        /// The bottom-right corner.
        BottomRight = "bottom_right",
    }
}

keywords! {
    /// How the lines of multi-line text are aligned.
    TextJustify, default Center {
        /// Follows the anchor: left-anchored text is left-aligned, and so on.
        Auto = "auto",
        /// Left-aligned.
        Left = "left",
        /// Centred.
        Center = "center",
        /// Right-aligned.
        Right = "right",
    }
}

keywords! {
    /// Case conversion applied to label text.
    TextTransform, default None {
        /// Unchanged.
        None = "none",
        /// UPPER CASE.
        Uppercase = "uppercase",
        /// lower case.
        Lowercase = "lowercase",
    }
}

keywords! {
    /// What text rotates with.
    RotationAlignment, default Auto {
        /// Rotates with the map (follows lines).
        Map = "map",
        /// Stays upright on screen.
        Viewport = "viewport",
        /// `map` for line placement, `viewport` otherwise.
        Auto = "auto",
    }
}

impl ConstantKeyword for LineCap {}
impl ConstantKeyword for LineJoin {}
impl ConstantKeyword for SymbolPlacement {}
impl ConstantKeyword for RotationAlignment {}

/// The spec with this name in a group's table.
pub(crate) fn spec_named(specs: &'static [PropertySpec], name: &str) -> &'static PropertySpec {
    specs.iter().find(|s| s.name == name).unwrap_or(&specs[0])
}

/// Parses a default written as JSON text.
fn parse_default<T: Field>(text: &str, spec: &PropertySpec) -> Option<T> {
    let value = jsonc_parser::parse_to_ast(text, &Default::default(), &Default::default()).ok()?.value?;
    let mut reader = Reader::new(text, Env::default());
    T::parse(&mut reader, &value, spec, None).filter(|_| !reader.has_errors())
}

/// Reports an unknown key of `group` (a warning while loading, an error in strict mode).
pub(crate) fn unknown_key(
    r: &mut Reader<'_>,
    key: &str,
    range: Range<usize>,
    group: &str,
    known: impl IntoIterator<Item = &'static str> + Clone,
    elsewhere: Option<&str>,
) {
    let hint = match (did_you_mean(key, known.clone()), elsewhere) {
        (Some(best), _) => Some(format!("did you mean `{best}`?")),
        (None, Some(other)) => Some(format!("`{key}` applies to {other}")),
        (None, None) => None,
    };
    report_unknown_key(r, key, range, group, hint);
}

/// Reports an unknown key with a ready-made hint: a warning, or an error in strict mode (runtime edits).
pub(crate) fn report_unknown_key(
    r: &mut Reader<'_>,
    key: &str,
    range: Range<usize>,
    group: &str,
    hint: Option<String>,
) {
    let message = format!("unknown key `{key}` in {group}");
    let strict = r.strict_keys;
    r.at_key(key, |r| {
        let diagnostic = if strict {
            r.error(DiagnosticKind::UnknownKey, range, message)
        } else {
            r.warn(DiagnosticKind::UnknownKey, range, message)
        };
        diagnostic.hint = hint;
    });
}

macro_rules! kind {
    (paint) => {
        PropertyKind::Paint
    };
    (layout) => {
        PropertyKind::Layout
    };
    (constant) => {
        PropertyKind::Constant
    };
}

macro_rules! deps {
    (NONE) => {
        EvalClass::CONSTANT
    };
    (Z) => {
        EvalClass::ZOOM
    };
    (ZF) => {
        EvalClass::ZOOM_AND_FEATURE
    };
    (ZFS) => {
        EvalClass::ALL
    };
}

macro_rules! or {
    ($value:literal ; $default:expr) => {
        $value
    };
    (; $default:expr) => {
        $default
    };
}

macro_rules! property_group {
    (
        $(#[doc = $doc:literal])*
        $name:ident / $raw:ident = $schema_name:literal {
            $(
                $(#[doc = $fdoc:literal])*
                $field:ident : $ty:ty = $default:tt, $kind:ident, $deps:ident
                    $(, min = $min:literal)? $(, max = $max:literal)? ;
            )+
        }
    ) => {
        $(#[doc = $doc])*
        #[derive(Clone, Debug, PartialEq)]
        #[non_exhaustive]
        pub struct $name {
            $( $(#[doc = $fdoc])* pub $field: $ty, )+
        }

        impl $name {
            /// The properties of this group, as documented in `docs/STYLE.md`.
            pub const PROPERTIES: &'static [PropertySpec] = &[
                $(
                    PropertySpec {
                        name: stringify!($field),
                        kind: kind!($kind),
                        expressions: deps!($deps),
                        default: stringify!($default),
                        min: or!($($min)? ; f64::NEG_INFINITY),
                        max: or!($($max)? ; f64::INFINITY),
                        type_name: <$ty as Field>::TYPE_NAME,
                        keywords: <$ty as Field>::KEYWORDS,
                        children: <$ty as Field>::CHILDREN,
                        doc: concat!($($fdoc, "\n",)*),
                    },
                )+
            ];

            fn build_default() -> $name {
                $name {
                    $(
                        $field: parse_default::<$ty>(
                            stringify!($default),
                            spec_named(Self::PROPERTIES, stringify!($field)),
                        )
                        .unwrap_or_else(<$ty as Fallback>::fallback),
                    )+
                }
            }

            /// The shared default instance.
            pub(crate) fn defaults() -> &'static $name {
                static DEFAULTS: LazyLock<$name> = LazyLock::new($name::build_default);
                &DEFAULTS
            }

            /// Sets `key` (a property name, or `name.nested` for nested groups) from JSON; `null` resets it.
            pub(crate) fn set(
                &mut self,
                r: &mut Reader<'_>,
                key: &str,
                key_range: Range<usize>,
                value: &ast::Value<'_>,
            ) -> SetOutcome {
                let (head, rest) = match key.split_once('.') {
                    Some((head, rest)) => (head, Some(rest)),
                    None => (key, None),
                };
                match head {
                    $(
                        stringify!($field) => {
                            if let Some(rest) = rest {
                                return r.at_key(head, |r| self.$field.set_nested(r, rest, key_range, value));
                            }
                            let spec = spec_named(Self::PROPERTIES, head);
                            let default = &$name::defaults().$field;
                            let parsed = match value {
                                ast::Value::NullKeyword(_) => Some(default.clone()),
                                _ => r.at_key(head, |r| <$ty as Field>::parse(r, value, spec, Some(default))),
                            };
                            match parsed {
                                None => SetOutcome::Invalid,
                                Some(new) => {
                                    let changed = new != self.$field;
                                    let per_feature = new.per_feature() || self.$field.per_feature();
                                    let kind = if new.layout_differs(&self.$field) { PropertyKind::Layout } else { spec.kind };
                                    self.$field = new;
                                    SetOutcome::Set(Assigned { kind, changed, per_feature })
                                }
                            }
                        }
                    )+
                    _ => SetOutcome::Unknown,
                }
            }

            /// Calls `f` with every expression in the group.
            pub(crate) fn for_each_expression(&self, f: &mut dyn FnMut(&Expression)) {
                $( self.$field.for_each_expression(f); )+
            }
        }

        impl Default for $name {
            fn default() -> $name {
                $name::defaults().clone()
            }
        }

        impl Fallback for $name {
            fn fallback() -> $name {
                $name::default()
            }
        }

        impl Field for $name {
            type Raw = $raw;
            const TYPE_NAME: &'static str = "object";
            const CHILDREN: &'static [PropertySpec] = $name::PROPERTIES;

            fn parse(
                r: &mut Reader<'_>,
                value: &ast::Value<'_>,
                spec: &PropertySpec,
                _default: Option<&$name>,
            ) -> Option<$name> {
                let object = r.expect_object(value, &format!("`{}`", spec.name))?;
                let mut ok = r.check_duplicate_keys(object);
                let mut group = $name::default();
                let strict = std::mem::replace(&mut r.strict_keys, false);
                for prop in &object.properties {
                    let key = prop.name.as_str();
                    let key_range = crate::reader::name_range(&prop.name);
                    match group.set(r, key, key_range.clone(), &prop.value) {
                        SetOutcome::Set(_) => {}
                        SetOutcome::Invalid => ok = false,
                        SetOutcome::Unknown => {
                            let names = $name::PROPERTIES.iter().map(|s| s.name);
                            unknown_key(r, key, key_range, &format!("`{}`", spec.name), names, None);
                        }
                    }
                }
                r.strict_keys = strict;
                ok.then_some(group)
            }

            fn per_feature(&self) -> bool {
                false $( || self.$field.per_feature() )+
            }

            fn layout_differs(&self, other: &$name) -> bool {
                false $(
                    || (kind!($kind) != PropertyKind::Paint && self.$field != other.$field)
                    || self.$field.layout_differs(&other.$field)
                )+
            }

            fn for_each_expression(&self, f: &mut dyn FnMut(&Expression)) {
                $name::for_each_expression(self, f);
            }

            fn set_nested(
                &mut self,
                r: &mut Reader<'_>,
                rest: &str,
                key_range: Range<usize>,
                value: &ast::Value<'_>,
            ) -> SetOutcome {
                self.set(r, rest, key_range, value)
            }

            fn default_group() -> Option<$name> {
                Some($name::default())
            }
        }

        $(#[doc = $doc])*
        #[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
        #[serde(rename = $schema_name)]
        pub(crate) struct $raw {
            $(
                $(#[doc = $fdoc])*
                #[serde(default, skip_serializing_if = "Option::is_none")]
                pub(crate) $field: Option<<$ty as Field>::Raw>,
            )+
        }
    };
}

/// A value to use if a default fails to parse (which the tests rule out).
pub(crate) trait Fallback {
    fn fallback() -> Self;
}

impl Fallback for Property<f64> {
    fn fallback() -> Self {
        Property::from_constant(0.0)
    }
}

impl Fallback for Property<Color> {
    fn fallback() -> Self {
        Property::from_constant(Color::TRANSPARENT)
    }
}

impl Fallback for Property<[f64; 2]> {
    fn fallback() -> Self {
        Property::from_constant([0.0, 0.0])
    }
}

impl<K: Keyword + crate::property::PropertyType + Default> Fallback for Property<K> {
    fn fallback() -> Self {
        Property::from_constant(K::default())
    }
}

impl<T> Fallback for Option<T> {
    fn fallback() -> Self {
        None
    }
}

impl Fallback for bool {
    fn fallback() -> Self {
        false
    }
}

impl Fallback for f64 {
    fn fallback() -> Self {
        0.0
    }
}

impl<K: ConstantKeyword + Default> Fallback for K {
    fn fallback() -> Self {
        K::default()
    }
}

/// `font`: the name of a font stack in `fonts`.
impl Field for String {
    type Raw = String;
    const TYPE_NAME: &'static str = "font name";

    fn parse(r: &mut Reader<'_>, value: &ast::Value<'_>, spec: &PropertySpec, _: Option<&Self>) -> Option<Self> {
        let name = r.expect_nonempty_string(value, &format!("`{}`", spec.name))?.to_string();
        if !r.env.fonts.contains(&name) {
            let hint = match did_you_mean(&name, r.env.fonts.iter().map(String::as_str)) {
                Some(best) => format!("did you mean \"{best}\"?"),
                None if r.env.fonts.is_empty() => "define font stacks in the top-level `fonts` object".to_string(),
                None => format!(
                    "defined fonts: {}",
                    r.env.fonts.iter().map(|f| format!("\"{f}\"")).collect::<Vec<_>>().join(", ")
                ),
            };
            r.error(DiagnosticKind::UnknownFont, span(value), format!("unknown font \"{name}\"")).hint = Some(hint);
            return None;
        }
        Some(name)
    }
}

/// `text_variable_anchors`: a non-empty list of distinct anchors.
impl Field for Vec<Anchor> {
    type Raw = Vec<Anchor>;
    const TYPE_NAME: &'static str = "keyword[]";
    const KEYWORDS: &'static [&'static str] = Anchor::KEYWORDS;

    fn parse(r: &mut Reader<'_>, value: &ast::Value<'_>, spec: &PropertySpec, _: Option<&Self>) -> Option<Self> {
        let ast::Value::Array(array) = value else {
            let message = format!("`{}` must be an array of anchors, found {}", spec.name, describe(value));
            r.error(DiagnosticKind::TypeMismatch, span(value), message);
            return None;
        };
        if array.elements.is_empty() {
            r.error(DiagnosticKind::InvalidValue, span(value), format!("`{}` needs at least one anchor", spec.name));
            return None;
        }
        let mut anchors = Vec::with_capacity(array.elements.len());
        let mut ok = true;
        for (i, element) in array.elements.iter().enumerate() {
            let parsed = r.at_index(i, |r| parse_keyword::<Anchor>(r, element, "an anchor"));
            match parsed {
                Some(anchor) if anchors.contains(&anchor) => {
                    r.at_index(i, |r| {
                        r.error(
                            DiagnosticKind::InvalidValue,
                            span(element),
                            format!("anchor \"{anchor}\" is listed twice"),
                        );
                    });
                    ok = false;
                }
                Some(anchor) => anchors.push(anchor),
                None => ok = false,
            }
        }
        ok.then_some(anchors)
    }
}

property_group! {
    /// A drop shadow.
    Shadow / RawShadow = "Shadow" {
        /// The shadow colour.
        color: Property<Color> = "#00000040", paint, ZFS;
        /// The blur radius, in dp.
        blur: Property<f64> = 4, paint, ZFS, min = 0.0;
        /// The offset `[x, y]` in dp; y points down.
        offset: Property<[f64; 2]> = [0, 1], paint, ZFS;
    }
}

property_group! {
    /// A box drawn behind a label, for pill labels.
    TextBackground / RawTextBackground = "TextBackground" {
        /// The box colour.
        color: Property<Color> = "#ffffff", paint, ZFS;
        /// Space between the text and the box edge, `[x, y]` in dp.
        padding: Property<[f64; 2]> = [6, 3], layout, ZF, min = 0.0;
        /// The corner radius in dp, clamped to half the box height (so large values make a pill).
        radius: Property<f64> = 0, paint, ZFS, min = 0.0;
        /// A drop shadow under the box.
        shadow: Option<Shadow> = null, paint, ZFS;
    }
}

property_group! {
    /// The properties of a `background` layer.
    BackgroundPaint / RawBackgroundPaint = "BackgroundPaint" {
        /// The fill colour.
        color: Property<Color> = "#000000", paint, Z;
        /// The opacity, 0–1.
        opacity: Property<f64> = 1, paint, Z, min = 0.0, max = 1.0;
    }
}

property_group! {
    /// The paint properties of a `fill` layer.
    FillPaint / RawFillPaint = "FillPaint" {
        /// The fill colour.
        color: Property<Color> = "#000000", paint, ZFS;
        /// The opacity, 0–1.
        opacity: Property<f64> = 1, paint, ZFS, min = 0.0, max = 1.0;
        /// When set, an antialiased outline in this colour is drawn.
        outline_color: Option<Property<Color>> = null, paint, ZFS;
        /// The outline width in dp.
        outline_width: Property<f64> = 1, paint, ZFS, min = 0.0;
    }
}

property_group! {
    /// The layout properties of a `fill` layer.
    FillLayout / RawFillLayout = "FillLayout" {
        /// Whether polygon edges are antialiased.
        antialias: bool = true, constant, NONE;
    }
}

property_group! {
    /// The paint properties of a `line` layer.
    LinePaint / RawLinePaint = "LinePaint" {
        /// The line colour.
        color: Property<Color> = "#000000", paint, ZFS;
        /// The opacity, 0–1.
        opacity: Property<f64> = 1, paint, ZFS, min = 0.0, max = 1.0;
        /// The width in dp.
        width: Property<f64> = 1, paint, ZFS, min = 0.0;
        /// A sideways offset in dp; positive is right of the line's direction.
        offset: Property<f64> = 0, paint, ZFS;
        /// Edge blur in dp.
        blur: Property<f64> = 0, paint, ZFS, min = 0.0;
        /// Dash and gap lengths in line widths: dash, gap, dash… (1–8 values; odd lists repeat). Unset for a solid
        /// line.
        dasharray: Option<Property<Vec<f64>>> = null, paint, Z, min = 0.0;
    }
}

property_group! {
    /// The layout properties of a `line` layer.
    LineLayout / RawLineLayout = "LineLayout" {
        /// How line ends are drawn.
        cap: LineCap = "butt", constant, NONE;
        /// How segments are joined.
        join: LineJoin = "miter", constant, NONE;
        /// Miter joins sharper than this ratio are bevelled.
        miter_limit: f64 = 2, constant, NONE, min = 1.0;
    }
}

property_group! {
    /// The layout properties of a `symbol` layer: placement, text content and position, and icons.
    SymbolLayout / RawSymbolLayout = "SymbolLayout" {
        /// Where symbols are placed: at points, repeated along lines, or once at the middle of each line.
        placement: SymbolPlacement = "point", constant, NONE;
        /// The distance between labels along a line, in dp.
        spacing: Property<f64> = 250, layout, Z, min = 1.0;
        /// The most a line label may bend within 1 em, in degrees.
        max_angle: Property<f64> = 45, layout, Z, min = 0.0, max = 180.0;
        /// Draw even when colliding with other symbols.
        allow_overlap: bool = false, constant, NONE;
        /// Don't block other symbols.
        ignore_placement: bool = false, constant, NONE;
        /// With text and icon: show the icon alone when the text collides.
        optional: bool = false, constant, NONE;
        /// Extra space around the collision box, in dp.
        padding: Property<f64> = 2, layout, ZF, min = 0.0;
        /// Symbols with lower sort keys are placed first.
        sort_key: Option<Property<f64>> = null, layout, ZF;
        /// The label text. Always an expression: `"name"` shows the `name` property, `"'Hello'"` literal text.
        text: Option<Property<String>> = null, layout, ZF;
        /// The name of a font stack in `fonts`. Unset uses the `default` stack, or the engine's built-in font.
        font: Option<String> = null, constant, NONE;
        /// The text size in dp.
        text_size: Property<f64> = 16, layout, ZF, min = 0.0;
        /// Case conversion.
        text_transform: Property<TextTransform> = "none", layout, ZF;
        /// Text wraps at this width, in em (balanced lines); 0 disables wrapping.
        text_max_width: Property<f64> = 10, layout, ZF, min = 0.0;
        /// The line height, in em.
        text_line_height: Property<f64> = 1.2, layout, ZF, min = 0.0;
        /// Extra space between letters, in em.
        text_letter_spacing: Property<f64> = 0, layout, ZF;
        /// The part of the text placed at the anchor point.
        text_anchor: Property<Anchor> = "center", layout, ZF;
        /// Anchors tried in order until one fits; overrides `text_anchor`.
        text_variable_anchors: Option<Vec<Anchor>> = null, constant, NONE;
        /// The text offset `[x, y]`, in em; y points down.
        text_offset: Property<[f64; 2]> = [0, 0], layout, ZF;
        /// How the lines of multi-line text are aligned.
        text_justify: Property<TextJustify> = "center", layout, ZF;
        /// Whether text rotates with the map or stays upright on screen.
        text_rotation_alignment: RotationAlignment = "auto", constant, NONE;
        /// Synthetic italic: the slant in degrees.
        text_slant: Property<f64> = 0, layout, ZF, min = -45.0, max = 45.0;
        /// The icon: the name of an image registered with the engine. Always an expression: `"'pin'"`.
        icon: Option<Property<String>> = null, layout, ZF;
        /// The icon scale.
        icon_size: Property<f64> = 1, layout, ZF, min = 0.0;
        /// The part of the icon placed at the anchor point.
        icon_anchor: Property<Anchor> = "center", layout, ZF;
        /// The icon offset `[x, y]` in dp; y points down.
        icon_offset: Property<[f64; 2]> = [0, 0], layout, ZF;
        /// The icon rotation, in degrees clockwise.
        icon_rotate: Property<f64> = 0, layout, ZF;
    }
}

property_group! {
    /// The paint properties of a `symbol` layer.
    SymbolPaint / RawSymbolPaint = "SymbolPaint" {
        /// The text colour.
        text_color: Property<Color> = "#000000", paint, ZFS;
        /// The text opacity, 0–1.
        text_opacity: Property<f64> = 1, paint, ZFS, min = 0.0, max = 1.0;
        /// The halo (outline) colour.
        halo_color: Property<Color> = "#00000000", paint, ZFS;
        /// The halo width, in dp.
        halo_width: Property<f64> = 0, paint, ZFS, min = 0.0;
        /// The halo blur, in dp.
        halo_blur: Property<f64> = 0, paint, ZFS, min = 0.0;
        /// A box behind the text, for pill labels.
        text_background: Option<TextBackground> = null, paint, ZFS;
        /// The tint of SDF icons.
        icon_color: Property<Color> = "#000000", paint, ZFS;
        /// The icon opacity, 0–1.
        icon_opacity: Property<f64> = 1, paint, ZFS, min = 0.0, max = 1.0;
    }
}

property_group! {
    /// The paint properties of a `circle` layer.
    CirclePaint / RawCirclePaint = "CirclePaint" {
        /// The radius in dp.
        radius: Property<f64> = 5, paint, ZFS, min = 0.0;
        /// The fill colour.
        color: Property<Color> = "#000000", paint, ZFS;
        /// The fill opacity, 0–1.
        opacity: Property<f64> = 1, paint, ZFS, min = 0.0, max = 1.0;
        /// The stroke width in dp, drawn outside the radius.
        stroke_width: Property<f64> = 0, paint, ZFS, min = 0.0;
        /// The stroke colour.
        stroke_color: Property<Color> = "#000000", paint, ZFS;
        /// The stroke opacity, 0–1.
        stroke_opacity: Property<f64> = 1, paint, ZFS, min = 0.0, max = 1.0;
        /// Blur as a fraction of the radius, 0–1.
        blur: Property<f64> = 0, paint, ZFS, min = 0.0, max = 1.0;
        /// A drop shadow.
        shadow: Option<Shadow> = null, paint, ZFS;
    }
}

property_group! {
    /// The layout properties of a `circle` layer.
    CircleLayout / RawCircleLayout = "CircleLayout" {
        /// Circles with lower sort keys are drawn first (below).
        sort_key: Option<Property<f64>> = null, layout, ZF;
    }
}

/// A `background` layer.
#[derive(Clone, Debug, PartialEq, Default)]
#[non_exhaustive]
pub struct BackgroundLayer {
    /// Its properties.
    pub paint: BackgroundPaint,
}

/// A `fill` layer.
#[derive(Clone, Debug, PartialEq, Default)]
#[non_exhaustive]
pub struct FillLayer {
    /// Paint properties.
    pub paint: FillPaint,
    /// Layout properties.
    pub layout: FillLayout,
}

/// A `line` layer.
#[derive(Clone, Debug, PartialEq, Default)]
#[non_exhaustive]
pub struct LineLayer {
    /// Paint properties.
    pub paint: LinePaint,
    /// Layout properties.
    pub layout: LineLayout,
}

/// A `symbol` layer.
#[derive(Clone, Debug, PartialEq, Default)]
#[non_exhaustive]
pub struct SymbolLayer {
    /// Paint properties.
    pub paint: SymbolPaint,
    /// Layout properties.
    pub layout: SymbolLayout,
}

/// A `circle` layer.
#[derive(Clone, Debug, PartialEq, Default)]
#[non_exhaustive]
pub struct CircleLayer {
    /// Paint properties.
    pub paint: CirclePaint,
    /// Layout properties.
    pub layout: CircleLayout,
}

/// The type-specific part of a layer: its typed paint and layout properties.
#[derive(Clone, Debug, PartialEq)]
#[expect(
    clippy::large_enum_variant,
    reason = "a style has tens of layers, read on every frame: boxing the symbol variant would cost an indirection               and save nothing that matters"
)]
pub enum LayerKind {
    /// Fills the whole map.
    Background(BackgroundLayer),
    /// Filled polygons.
    Fill(FillLayer),
    /// Stroked lines.
    Line(LineLayer),
    /// Text and icons.
    Symbol(SymbolLayer),
    /// Circles at points.
    Circle(CircleLayer),
}

/// The type of a layer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum LayerType {
    /// `background`
    Background,
    /// `fill`
    Fill,
    /// `line`
    Line,
    /// `symbol`
    Symbol,
    /// `circle`
    Circle,
}

impl LayerType {
    /// Every layer type.
    pub const ALL: [LayerType; 5] =
        [LayerType::Background, LayerType::Fill, LayerType::Line, LayerType::Symbol, LayerType::Circle];

    /// Layer types reserved for later versions of the format.
    pub const RESERVED: [&'static str; 4] = ["raster", "fill_extrusion", "heatmap", "hillshade"];

    /// The name used in styles.
    pub fn as_str(self) -> &'static str {
        match self {
            LayerType::Background => "background",
            LayerType::Fill => "fill",
            LayerType::Line => "line",
            LayerType::Symbol => "symbol",
            LayerType::Circle => "circle",
        }
    }

    /// The type with this name.
    pub fn from_name(name: &str) -> Option<LayerType> {
        LayerType::ALL.into_iter().find(|t| t.as_str() == name)
    }

    /// The type's properties (not including the common layer fields). Nested groups list theirs in
    /// [`PropertySpec::children`].
    pub fn properties(self) -> Vec<&'static PropertySpec> {
        let groups: &[&'static [PropertySpec]] = match self {
            LayerType::Background => &[BackgroundPaint::PROPERTIES],
            LayerType::Fill => &[FillPaint::PROPERTIES, FillLayout::PROPERTIES],
            LayerType::Line => &[LinePaint::PROPERTIES, LineLayout::PROPERTIES],
            LayerType::Symbol => &[SymbolLayout::PROPERTIES, SymbolPaint::PROPERTIES],
            LayerType::Circle => &[CirclePaint::PROPERTIES, CircleLayout::PROPERTIES],
        };
        groups.iter().flat_map(|g| g.iter()).collect()
    }

    /// Whether features can be read (every type except `background`).
    pub fn has_features(self) -> bool {
        self != LayerType::Background
    }

    pub(crate) fn default_kind(self) -> LayerKind {
        match self {
            LayerType::Background => LayerKind::Background(BackgroundLayer::default()),
            LayerType::Fill => LayerKind::Fill(FillLayer::default()),
            LayerType::Line => LayerKind::Line(LineLayer::default()),
            LayerType::Symbol => LayerKind::Symbol(SymbolLayer::default()),
            LayerType::Circle => LayerKind::Circle(CircleLayer::default()),
        }
    }
}

impl std::fmt::Display for LayerType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl LayerKind {
    /// The layer type.
    pub fn layer_type(&self) -> LayerType {
        match self {
            LayerKind::Background(_) => LayerType::Background,
            LayerKind::Fill(_) => LayerType::Fill,
            LayerKind::Line(_) => LayerType::Line,
            LayerKind::Symbol(_) => LayerType::Symbol,
            LayerKind::Circle(_) => LayerType::Circle,
        }
    }

    /// The sort key, for symbol and circle layers.
    pub fn sort_key(&self) -> Option<&Property<f64>> {
        match self {
            LayerKind::Symbol(s) => s.layout.sort_key.as_ref(),
            LayerKind::Circle(c) => c.layout.sort_key.as_ref(),
            _ => None,
        }
    }

    /// Sets a type-specific property.
    pub(crate) fn set(
        &mut self,
        r: &mut Reader<'_>,
        key: &str,
        range: Range<usize>,
        value: &ast::Value<'_>,
    ) -> SetOutcome {
        let first = match self {
            LayerKind::Background(l) => l.paint.set(r, key, range.clone(), value),
            LayerKind::Fill(l) => l.paint.set(r, key, range.clone(), value),
            LayerKind::Line(l) => l.paint.set(r, key, range.clone(), value),
            LayerKind::Symbol(l) => l.layout.set(r, key, range.clone(), value),
            LayerKind::Circle(l) => l.paint.set(r, key, range.clone(), value),
        };
        if !matches!(first, SetOutcome::Unknown) {
            return first;
        }
        match self {
            LayerKind::Background(_) => SetOutcome::Unknown,
            LayerKind::Fill(l) => l.layout.set(r, key, range, value),
            LayerKind::Line(l) => l.layout.set(r, key, range, value),
            LayerKind::Symbol(l) => l.paint.set(r, key, range, value),
            LayerKind::Circle(l) => l.layout.set(r, key, range, value),
        }
    }

    /// Calls `f` with every expression of the type-specific properties.
    pub fn for_each_expression(&self, f: &mut dyn FnMut(&Expression)) {
        match self {
            LayerKind::Background(l) => l.paint.for_each_expression(f),
            LayerKind::Fill(l) => {
                l.paint.for_each_expression(f);
                l.layout.for_each_expression(f);
            }
            LayerKind::Line(l) => {
                l.paint.for_each_expression(f);
                l.layout.for_each_expression(f);
            }
            LayerKind::Symbol(l) => {
                l.layout.for_each_expression(f);
                l.paint.for_each_expression(f);
            }
            LayerKind::Circle(l) => {
                l.paint.for_each_expression(f);
                l.layout.for_each_expression(f);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every default in every table parses without diagnostics (so no [`Fallback`] is ever used).
    #[test]
    fn defaults_parse() {
        fn check(specs: &'static [PropertySpec], path: &str) {
            for spec in specs {
                let value = jsonc_parser::parse_to_ast(spec.default, &Default::default(), &Default::default())
                    .unwrap()
                    .value
                    .unwrap();
                let mut reader = Reader::new(spec.default, Env::default());
                let ok = match spec.type_name {
                    _ if spec.default == "null" => true,
                    "number" if spec.kind == PropertyKind::Constant => {
                        f64::parse(&mut reader, &value, spec, None).is_some()
                    }
                    "number" => Property::<f64>::parse(&mut reader, &value, spec, None).is_some(),
                    "color" => Property::<Color>::parse(&mut reader, &value, spec, None).is_some(),
                    "[number, number]" => Property::<[f64; 2]>::parse(&mut reader, &value, spec, None).is_some(),
                    "bool" => bool::parse(&mut reader, &value, spec, None).is_some(),
                    "keyword" => spec.keywords.contains(&spec.default.trim_matches('"')),
                    other => panic!("{path}{}: unexpected type {other}", spec.name),
                };
                assert!(ok && reader.diagnostics.is_empty(), "{path}{}: {:?}", spec.name, reader.diagnostics);
                check(spec.children, &format!("{path}{}.", spec.name));
            }
        }
        for layer_type in LayerType::ALL {
            let specs: Vec<PropertySpec> = layer_type.properties().into_iter().copied().collect();
            check(Box::leak(specs.into_boxed_slice()), &format!("{layer_type}."));
        }
    }

    #[test]
    fn defaults_have_expected_values() {
        let line = LinePaint::default();
        assert_eq!(line.width.constant(), Some(&1.0));
        assert_eq!(line.color.constant(), Some(&Color::BLACK));
        assert!(line.dasharray.is_none());
        let symbol = SymbolLayout::default();
        assert_eq!(symbol.text_anchor.constant(), Some(&Anchor::Center));
        assert_eq!(symbol.text_offset.constant(), Some(&[0.0, 0.0]));
        assert_eq!(symbol.text_line_height.constant(), Some(&1.2));
        let shadow = Shadow::default();
        assert_eq!(shadow.color.constant(), Some(&Color::from_rgba8(0, 0, 0, 0x40)));
        assert_eq!(LineLayout::default().miter_limit, 2.0);
        assert!(FillLayout::default().antialias);
        assert_eq!(TextBackground::default().padding.constant(), Some(&[6.0, 3.0]));
    }

    #[test]
    fn keywords() {
        assert_eq!(Anchor::from_keyword("top_left"), Some(Anchor::TopLeft));
        assert_eq!(Anchor::TopLeft.to_string(), "top_left");
        assert_eq!(SymbolPlacement::KEYWORDS, ["point", "line", "line_center"]);
        assert_eq!(TextTransform::default(), TextTransform::None);
        assert_eq!(LayerType::from_name("circle"), Some(LayerType::Circle));
        assert_eq!(LayerType::from_name("raster"), None);
    }
}

//! Runtime values, and the traits through which expressions read features and feature state.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::fmt::{self, Write as _};

use crate::Color;

/// A dynamic value: what feature properties, feature state and expressions produce.
///
/// Strings borrow from their source where possible (`Cow::Borrowed`), so reading and comparing feature properties
/// doesn't allocate.
#[derive(Clone, Debug, PartialEq, Default)]
pub enum Value<'a> {
    /// No value. Missing properties and state read as `Null`.
    #[default]
    Null,
    /// A bool.
    Bool(bool),
    /// A number. Expressions only ever produce finite numbers.
    Number(f64),
    /// A string.
    String(Cow<'a, str>),
    /// An sRGB colour.
    Color(Color),
    /// A list of values.
    Array(Vec<Value<'a>>),
}

impl<'a> Value<'a> {
    /// The name of this value's type, as used in error messages: `null`, `Bool`, `Number`, `String`, `Color` or
    /// `Array`.
    pub fn type_name(&self) -> &'static str {
        match self {
            Value::Null => "null",
            Value::Bool(_) => "Bool",
            Value::Number(_) => "Number",
            Value::String(_) => "String",
            Value::Color(_) => "Color",
            Value::Array(_) => "Array",
        }
    }

    /// Whether this is [`Value::Null`].
    pub fn is_null(&self) -> bool {
        matches!(self, Value::Null)
    }

    /// The number, if this is a [`Value::Number`].
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Number(n) => Some(*n),
            _ => None,
        }
    }

    /// The bool, if this is a [`Value::Bool`].
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Bool(b) => Some(*b),
            _ => None,
        }
    }

    /// The string, if this is a [`Value::String`].
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::String(s) => Some(s),
            _ => None,
        }
    }

    /// The colour, if this is a [`Value::Color`].
    pub fn as_color(&self) -> Option<Color> {
        match self {
            Value::Color(c) => Some(*c),
            _ => None,
        }
    }

    /// The items, if this is a [`Value::Array`].
    pub fn as_array(&self) -> Option<&[Value<'a>]> {
        match self {
            Value::Array(items) => Some(items),
            _ => None,
        }
    }

    /// A copy that owns its strings.
    pub fn into_owned(self) -> Value<'static> {
        match self {
            Value::Null => Value::Null,
            Value::Bool(b) => Value::Bool(b),
            Value::Number(n) => Value::Number(n),
            Value::String(s) => Value::String(Cow::Owned(s.into_owned())),
            Value::Color(c) => Value::Color(c),
            Value::Array(items) => Value::Array(items.into_iter().map(Value::into_owned).collect()),
        }
    }

    /// A copy that borrows its strings from `self`. Only arrays allocate.
    pub fn reborrow(&self) -> Value<'_> {
        match self {
            Value::Null => Value::Null,
            Value::Bool(b) => Value::Bool(*b),
            Value::Number(n) => Value::Number(*n),
            Value::String(s) => Value::String(Cow::Borrowed(s)),
            Value::Color(c) => Value::Color(*c),
            Value::Array(items) => Value::Array(items.iter().map(Value::reborrow).collect()),
        }
    }

    /// Converts to text the way the `to_string()` expression function does: `null` is empty, numbers have no
    /// trailing `.0`, colours are `#rrggbb[aa]`, and arrays are `[a, b]` with strings in single quotes.
    pub fn write_text(&self, out: &mut String) {
        match self {
            Value::Null => {}
            Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Value::Number(n) => write_number(*n, out),
            Value::String(s) => out.push_str(s),
            Value::Color(c) => {
                let _ = write!(out, "{c}");
            }
            Value::Array(items) => {
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    if let Value::String(s) = item {
                        out.push('\'');
                        out.push_str(s);
                        out.push('\'');
                    } else {
                        item.write_text(out);
                    }
                }
                out.push(']');
            }
        }
    }

    /// Equality as the `==` operator defines it: values of different types are never equal, numbers compare
    /// numerically and arrays item by item.
    pub fn loosely_equals(&self, other: &Value<'_>) -> bool {
        match (self, other) {
            (Value::Null, Value::Null) => true,
            (Value::Bool(a), Value::Bool(b)) => a == b,
            (Value::Number(a), Value::Number(b)) => a == b,
            (Value::String(a), Value::String(b)) => a == b,
            (Value::Color(a), Value::Color(b)) => a == b,
            (Value::Array(a), Value::Array(b)) => {
                a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.loosely_equals(y))
            }
            _ => false,
        }
    }
}

/// Formats like the `to_string()` expression function (see [`Value::write_text`]).
impl fmt::Display for Value<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut text = String::new();
        self.write_text(&mut text);
        f.write_str(&text)
    }
}

/// Writes a number without a trailing `.0` for whole numbers.
pub(crate) fn write_number(n: f64, out: &mut String) {
    if n == n.trunc() && n.abs() < 1e15 {
        // Whole and well inside i64, so the cast is exact.
        let _ = write!(out, "{}", n as i64);
    } else {
        let _ = write!(out, "{n}");
    }
}

impl From<f64> for Value<'_> {
    fn from(n: f64) -> Self {
        Value::Number(n)
    }
}

impl From<i32> for Value<'_> {
    fn from(n: i32) -> Self {
        Value::Number(f64::from(n))
    }
}

impl From<bool> for Value<'_> {
    fn from(b: bool) -> Self {
        Value::Bool(b)
    }
}

impl<'a> From<&'a str> for Value<'a> {
    fn from(s: &'a str) -> Self {
        Value::String(Cow::Borrowed(s))
    }
}

impl From<String> for Value<'_> {
    fn from(s: String) -> Self {
        Value::String(Cow::Owned(s))
    }
}

impl From<Color> for Value<'_> {
    fn from(c: Color) -> Self {
        Value::Color(c)
    }
}

impl<'a, T: Into<Value<'a>>> From<Vec<T>> for Value<'a> {
    fn from(items: Vec<T>) -> Self {
        Value::Array(items.into_iter().map(Into::into).collect())
    }
}

impl From<&serde_json::Value> for Value<'static> {
    /// Converts JSON: objects (which have no expression type) become `Null`.
    fn from(json: &serde_json::Value) -> Self {
        match json {
            serde_json::Value::Null | serde_json::Value::Object(_) => Value::Null,
            serde_json::Value::Bool(b) => Value::Bool(*b),
            serde_json::Value::Number(n) => n.as_f64().map_or(Value::Null, Value::Number),
            serde_json::Value::String(s) => Value::String(Cow::Owned(s.clone())),
            serde_json::Value::Array(items) => Value::Array(items.iter().map(Value::from).collect()),
        }
    }
}

/// The geometry type of a feature, as `geometry_type()` reports it. Multi-geometries use the same types.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GeometryType {
    /// Points and multi-points.
    Point,
    /// Line strings and multi-line strings.
    Line,
    /// Polygons and multi-polygons.
    Polygon,
}

impl GeometryType {
    /// `"point"`, `"line"` or `"polygon"`.
    pub fn as_str(self) -> &'static str {
        match self {
            GeometryType::Point => "point",
            GeometryType::Line => "line",
            GeometryType::Polygon => "polygon",
        }
    }

    /// The type named by [`GeometryType::as_str`].
    pub fn from_name(name: &str) -> Option<GeometryType> {
        match name {
            "point" => Some(GeometryType::Point),
            "line" => Some(GeometryType::Line),
            "polygon" => Some(GeometryType::Polygon),
            _ => None,
        }
    }
}

/// Read access to a feature, for evaluating expressions.
///
/// Implemented by the tile decoder and the GeoJSON tiler. Implementations should return strings borrowed from their
/// own storage (`Cow::Borrowed`), so evaluation doesn't allocate.
pub trait FeatureAccess {
    /// The value of property `key`, or `None` if the feature doesn't have it.
    fn property(&self, key: &str) -> Option<Value<'_>>;
    /// The feature id (a number or string), if it has one.
    fn id(&self) -> Option<Value<'_>>;
    /// The feature's geometry type.
    fn geometry_type(&self) -> GeometryType;
}

/// Read access to one feature's state (`state.key` in expressions).
pub trait StateAccess {
    /// The state value for `key`, or `None` if it isn't set.
    fn state(&self, key: &str) -> Option<Value<'_>>;
}

impl StateAccess for HashMap<String, Value<'_>> {
    fn state(&self, key: &str) -> Option<Value<'_>> {
        self.get(key).map(Value::reborrow)
    }
}

impl StateAccess for BTreeMap<String, Value<'_>> {
    fn state(&self, key: &str) -> Option<Value<'_>> {
        self.get(key).map(Value::reborrow)
    }
}

/// A small owned feature: a convenient [`FeatureAccess`] for tests, tools and small datasets.
///
/// Property lookup is a linear scan, which is fast for the handful of properties typical features have.
///
/// ```
/// use level_style::{GeometryType, SimpleFeature, Value};
/// let road = SimpleFeature::new(GeometryType::Line).with_id(7).with("class", "primary").with("rank", 3.0);
/// # use level_style::FeatureAccess;
/// assert_eq!(road.property("rank"), Some(Value::Number(3.0)));
/// ```
#[derive(Clone, Debug, PartialEq)]
pub struct SimpleFeature {
    /// The geometry type.
    pub geometry_type: GeometryType,
    /// The id, if any.
    pub id: Option<Value<'static>>,
    /// The properties, in insertion order.
    pub properties: Vec<(String, Value<'static>)>,
}

impl SimpleFeature {
    /// A feature with no id and no properties.
    pub fn new(geometry_type: GeometryType) -> SimpleFeature {
        SimpleFeature { geometry_type, id: None, properties: Vec::new() }
    }

    /// Sets the id.
    pub fn with_id<'a>(mut self, id: impl Into<Value<'a>>) -> SimpleFeature {
        self.id = Some(id.into().into_owned());
        self
    }

    /// Adds or replaces a property.
    pub fn with<'a>(mut self, key: impl Into<String>, value: impl Into<Value<'a>>) -> SimpleFeature {
        self.set(key, value);
        self
    }

    /// Adds or replaces a property.
    pub fn set<'a>(&mut self, key: impl Into<String>, value: impl Into<Value<'a>>) {
        let key = key.into();
        let value = value.into().into_owned();
        match self.properties.iter_mut().find(|(k, _)| *k == key) {
            Some(slot) => slot.1 = value,
            None => self.properties.push((key, value)),
        }
    }
}

impl FeatureAccess for SimpleFeature {
    fn property(&self, key: &str) -> Option<Value<'_>> {
        self.properties.iter().find(|(k, _)| k == key).map(|(_, v)| v.reborrow())
    }

    fn id(&self) -> Option<Value<'_>> {
        self.id.as_ref().map(Value::reborrow)
    }

    fn geometry_type(&self) -> GeometryType {
        self.geometry_type
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_forms() {
        let text = |v: Value<'_>| v.to_string();
        assert_eq!(text(Value::Null), "");
        assert_eq!(text(Value::Number(3.0)), "3");
        assert_eq!(text(Value::Number(-0.0)), "0");
        assert_eq!(text(Value::Number(2.5)), "2.5");
        assert_eq!(text(Value::Number(1e20)), "100000000000000000000");
        assert_eq!(text(Value::Bool(true)), "true");
        assert_eq!(text(Value::Color(Color::WHITE)), "#ffffff");
        assert_eq!(text(Value::from(vec![Value::from(1.0), Value::from("a")])), "[1, 'a']");
    }

    #[test]
    fn equality_and_conversions() {
        assert!(Value::from(1.0).loosely_equals(&Value::Number(1.0)));
        assert!(!Value::from("1").loosely_equals(&Value::Number(1.0)));
        assert!(Value::Null.loosely_equals(&Value::Null));
        let json = serde_json::json!({"a": [1, "x", null, true, {"o": 1}]});
        assert_eq!(
            Value::from(&json["a"]),
            Value::Array(vec![Value::Number(1.0), Value::from("x"), Value::Null, Value::Bool(true), Value::Null])
        );
        assert_eq!(Value::from("s").into_owned(), Value::String(Cow::Owned("s".into())));
    }

    #[test]
    fn simple_feature() {
        let mut f = SimpleFeature::new(GeometryType::Point).with("a", 1.0).with("a", 2.0);
        f.set("b", "x");
        assert_eq!(f.property("a"), Some(Value::Number(2.0)));
        assert_eq!(f.property("b").as_ref().and_then(Value::as_str), Some("x"));
        assert_eq!(f.property("c"), None);
        assert_eq!(f.id(), None);
        let mut state = HashMap::new();
        state.insert("hover".to_string(), Value::Bool(true));
        assert_eq!(state.state("hover"), Some(Value::Bool(true)));
    }
}

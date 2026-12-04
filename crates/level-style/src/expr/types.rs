//! Static types and evaluation classes.

use std::fmt;
use std::ops::{BitOr, BitOrAssign};

/// The static type of an expression, inferred and checked when a style loads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Type {
    /// Anything, including `null`: the type of feature data, feature state and `null`. Converted at runtime where a
    /// more specific type is expected.
    Value,
    /// A finite number.
    Number,
    /// Text.
    String,
    /// `true` or `false`.
    Bool,
    /// An sRGB colour.
    Color,
    /// A list of `item`s, with a length when it is known statically.
    Array {
        /// The type of every item.
        item: ItemType,
        /// The length, if known.
        len: Option<u32>,
    },
}

/// The item type of an [`Type::Array`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ItemType {
    /// Mixed or unknown items.
    Value,
    /// Numbers.
    Number,
    /// Strings.
    String,
    /// Bools.
    Bool,
    /// Colours.
    Color,
}

impl ItemType {
    /// The corresponding scalar [`Type`].
    pub fn to_type(self) -> Type {
        match self {
            ItemType::Value => Type::Value,
            ItemType::Number => Type::Number,
            ItemType::String => Type::String,
            ItemType::Bool => Type::Bool,
            ItemType::Color => Type::Color,
        }
    }

    pub(crate) fn from_type(ty: Type) -> ItemType {
        match ty {
            Type::Number => ItemType::Number,
            Type::String => ItemType::String,
            Type::Bool => ItemType::Bool,
            Type::Color => ItemType::Color,
            Type::Value | Type::Array { .. } => ItemType::Value,
        }
    }
}

impl Type {
    /// An array of numbers of length `len`.
    pub const fn number_array(len: Option<u32>) -> Type {
        Type::Array { item: ItemType::Number, len }
    }

    /// The most specific type both `a` and `b` fit, or `None` if they are incompatible (such as Number and String).
    /// `Value` absorbs everything.
    pub(crate) fn unify(a: Type, b: Type) -> Option<Type> {
        match (a, b) {
            _ if a == b => Some(a),
            (Type::Value, _) | (_, Type::Value) => Some(Type::Value),
            (Type::Array { item: ia, len: la }, Type::Array { item: ib, len: lb }) => {
                let item = if ia == ib { ia } else { ItemType::Value };
                let len = if la == lb { la } else { None };
                Some(Type::Array { item, len })
            }
            _ => None,
        }
    }

    /// Whether this type's values are always of the same kind as `other`'s, ignoring array details: used to reject
    /// comparisons that are always false.
    pub(crate) fn same_kind(self, other: Type) -> bool {
        std::mem::discriminant(&self) == std::mem::discriminant(&other)
    }
}

impl fmt::Display for Type {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Type::Value => f.write_str("Value"),
            Type::Number => f.write_str("Number"),
            Type::String => f.write_str("String"),
            Type::Bool => f.write_str("Bool"),
            Type::Color => f.write_str("Color"),
            Type::Array { item, len: Some(len) } => write!(f, "Array<{}, {len}>", item.to_type()),
            Type::Array { item: ItemType::Value, len: None } => f.write_str("Array"),
            Type::Array { item, len: None } => write!(f, "Array<{}>", item.to_type()),
        }
    }
}

/// What an expression depends on, computed when it is compiled. The flags combine: `ZOOM | FEATURE` is the
/// zoom-and-feature class.
///
/// See the "Evaluation classes" section of `docs/STYLE.md` for where the renderer computes each class.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct EvalClass(u8);

impl EvalClass {
    /// Depends on nothing: computed once.
    pub const CONSTANT: EvalClass = EvalClass(0);
    /// Depends on `zoom`: a per-frame uniform.
    pub const ZOOM: EvalClass = EvalClass(1);
    /// Depends on feature data: computed per feature at tile build.
    pub const FEATURE: EvalClass = EvalClass(2);
    /// Depends on `zoom` and feature data: two zoom stops per feature, blended per frame.
    pub const ZOOM_AND_FEATURE: EvalClass = EvalClass(3);
    /// Depends on feature state.
    pub const STATE: EvalClass = EvalClass(4);
    /// Every flag.
    pub const ALL: EvalClass = EvalClass(7);

    /// Whether no flag is set.
    pub const fn is_constant(self) -> bool {
        self.0 == 0
    }

    /// Whether the value depends on `zoom`.
    pub const fn depends_on_zoom(self) -> bool {
        self.0 & 1 != 0
    }

    /// Whether the value depends on feature data (properties, id or geometry type).
    pub const fn depends_on_feature(self) -> bool {
        self.0 & 2 != 0
    }

    /// Whether the value depends on feature state.
    pub const fn depends_on_state(self) -> bool {
        self.0 & 4 != 0
    }

    /// Whether the value can differ from one feature to another: it depends on feature data or feature state. Such
    /// paint is stored per feature in tiles, and state changes rewrite it (`docs/STYLE.md` §10).
    pub const fn varies_per_feature(self) -> bool {
        self.0 & 6 != 0
    }

    /// Whether every flag of `other` is set in `self`.
    pub const fn contains(self, other: EvalClass) -> bool {
        self.0 & other.0 == other.0
    }

    /// The flags of `self` that aren't in `other`.
    pub const fn without(self, other: EvalClass) -> EvalClass {
        EvalClass(self.0 & !other.0)
    }

    /// The union of two classes.
    pub const fn union(self, other: EvalClass) -> EvalClass {
        EvalClass(self.0 | other.0)
    }

    /// The raw bits: zoom 1, feature 2, state 4.
    pub const fn bits(self) -> u8 {
        self.0
    }
}

impl BitOr for EvalClass {
    type Output = EvalClass;

    fn bitor(self, rhs: EvalClass) -> EvalClass {
        self.union(rhs)
    }
}

impl BitOrAssign for EvalClass {
    fn bitor_assign(&mut self, rhs: EvalClass) {
        *self = self.union(rhs);
    }
}

impl fmt::Debug for EvalClass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

/// `Constant`, `Zoom`, `Feature`, `ZoomAndFeature`, with `+State` when state is involved.
impl fmt::Display for EvalClass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let base = match self.0 & 3 {
            0 => "Constant",
            1 => "Zoom",
            2 => "Feature",
            _ => "ZoomAndFeature",
        };
        match (self.depends_on_state(), self.0 & 3) {
            (true, 0) => f.write_str("State"),
            (true, _) => write!(f, "{base}+State"),
            (false, _) => f.write_str(base),
        }
    }
}

/// Internal dependency flags: the three [`EvalClass`] bits plus palette and language.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default, Debug)]
pub(crate) struct Deps(pub(crate) u8);

impl Deps {
    pub(crate) const NONE: Deps = Deps(0);
    pub(crate) const ZOOM: Deps = Deps(1);
    pub(crate) const FEATURE: Deps = Deps(2);
    pub(crate) const STATE: Deps = Deps(4);
    pub(crate) const PALETTE: Deps = Deps(8);
    pub(crate) const LANGUAGE: Deps = Deps(16);

    pub(crate) const fn has(self, other: Deps) -> bool {
        self.0 & other.0 != 0
    }

    pub(crate) const fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub(crate) const fn class(self) -> EvalClass {
        EvalClass(self.0 & 7)
    }
}

impl BitOr for Deps {
    type Output = Deps;

    fn bitor(self, rhs: Deps) -> Deps {
        Deps(self.0 | rhs.0)
    }
}

impl BitOrAssign for Deps {
    fn bitor_assign(&mut self, rhs: Deps) {
        self.0 |= rhs.0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn class_flags() {
        let zf = EvalClass::ZOOM | EvalClass::FEATURE;
        assert_eq!(zf, EvalClass::ZOOM_AND_FEATURE);
        assert!(zf.depends_on_zoom() && zf.depends_on_feature() && !zf.depends_on_state());
        assert!(EvalClass::CONSTANT.is_constant());
        assert!(EvalClass::ALL.contains(zf));
        assert_eq!(EvalClass::ALL.without(EvalClass::STATE), zf);
        assert_eq!(EvalClass::CONSTANT.to_string(), "Constant");
        assert_eq!(EvalClass::STATE.to_string(), "State");
        assert_eq!((EvalClass::ZOOM | EvalClass::STATE).to_string(), "Zoom+State");
        assert_eq!(zf.to_string(), "ZoomAndFeature");
        assert_eq!(Deps(8 | 2).class(), EvalClass::FEATURE);
    }

    #[test]
    fn unify_and_display() {
        assert_eq!(Type::unify(Type::Number, Type::Number), Some(Type::Number));
        assert_eq!(Type::unify(Type::Number, Type::Value), Some(Type::Value));
        assert_eq!(Type::unify(Type::Number, Type::String), None);
        assert_eq!(
            Type::unify(Type::number_array(Some(2)), Type::number_array(Some(3))),
            Some(Type::number_array(None))
        );
        assert_eq!(Type::number_array(Some(2)).to_string(), "Array<Number, 2>");
        assert_eq!(Type::Array { item: ItemType::Value, len: None }.to_string(), "Array");
        assert_eq!(Type::Array { item: ItemType::String, len: None }.to_string(), "Array<String>");
    }
}

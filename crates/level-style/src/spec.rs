//! Property metadata: the machine-readable form of the property tables in `docs/STYLE.md` §8.

use std::fmt;

use crate::EvalClass;

/// When a property is computed, and what changing it costs. See `docs/STYLE.md` §7.2.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PropertyKind {
    /// Computed per frame (zoom), per feature at tile build, or per state change. Changing it only updates uniforms,
    /// unless its value is stored per feature.
    Paint,
    /// Computed when tiles are built. Changing it rebuilds the layer's tiles.
    Layout,
    /// Only constants are allowed. Changing it rebuilds the layer's tiles.
    Constant,
}

impl PropertyKind {
    /// `paint`, `layout` or `constant`, as in the documentation tables.
    pub fn as_str(self) -> &'static str {
        match self {
            PropertyKind::Paint => "paint",
            PropertyKind::Layout => "layout",
            PropertyKind::Constant => "constant",
        }
    }
}

impl fmt::Display for PropertyKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Everything the format knows about one property: its name, kind, what it may depend on, default and range.
///
/// Useful for tools such as style editors. [`LayerType::properties`](crate::LayerType::properties) lists them per
/// layer type.
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub struct PropertySpec {
    /// The key, such as `text_size`.
    pub name: &'static str,
    /// Paint, layout or constant.
    pub kind: PropertyKind,
    /// What expressions for it may depend on ([`EvalClass::CONSTANT`] for constants only). The palette is always
    /// allowed where expressions are.
    pub expressions: EvalClass,
    /// The default as JSON text, or `null` when the property is unset by default.
    pub default: &'static str,
    /// The smallest allowed number (for numbers and number arrays).
    pub min: f64,
    /// The largest allowed number.
    pub max: f64,
    /// A short description of the value type, such as `number`, `color` or `keyword`.
    pub type_name: &'static str,
    /// The valid keywords, for keyword properties.
    pub keywords: &'static [&'static str],
    /// The properties of a nested object property (such as `text_background`).
    pub children: &'static [PropertySpec],
    /// The documentation.
    pub doc: &'static str,
}

impl PropertySpec {
    /// The documentation as one paragraph of plain text.
    pub fn description(&self) -> String {
        crate::schema::unwrap_lines(self.doc)
    }

    /// Whether expressions are allowed at all.
    pub fn accepts_expressions(&self) -> bool {
        self.kind != PropertyKind::Constant
    }

    /// The Expressions column of the documentation: `—`, `Z`, `Z F`, `Z F S`, …
    pub fn expressions_label(&self) -> String {
        let class = self.expressions;
        if class.is_constant() {
            return "—".to_string();
        }
        let mut parts = Vec::new();
        if class.depends_on_zoom() {
            parts.push("Z");
        }
        if class.depends_on_feature() {
            parts.push("F");
        }
        if class.depends_on_state() {
            parts.push("S");
        }
        parts.join(" ")
    }
}

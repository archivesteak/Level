//! Walking the JSONC syntax tree: paths, diagnostics, and compiling expression strings with exact locations.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::sync::Arc;

use jsonc_parser::ast;
use jsonc_parser::common::Ranged;

use crate::diag::{Diagnostic, DiagnosticKind, LineIndex, Severity};
use crate::expr::compile::{CompileOptions, DepSpans};
use crate::expr::types::Deps;
use crate::expr::{ExprDiag, Expression};
use crate::spec::PropertyKind;
use crate::{EvalClass, Type};

/// What layers can refer to: sources, fonts and palette tokens.
#[derive(Clone, Debug, Default)]
pub(crate) struct Env {
    /// Palette token names, sorted. `None` while parsing the palette itself.
    pub(crate) palette: Option<Arc<[Box<str>]>>,
    pub(crate) fonts: BTreeSet<String>,
    /// Source id → whether it is a vector source (which needs `source_layer`).
    pub(crate) sources: BTreeMap<String, SourceShape>,
}

/// The facts about a source that layers are checked against.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SourceShape {
    Vector,
    GeoJson,
}

/// One step of a JSON path.
#[derive(Clone, Debug)]
enum Segment {
    Key(String),
    Index(usize),
}

/// Walks a JSONC document, collecting diagnostics.
pub(crate) struct Reader<'s> {
    pub(crate) src: &'s str,
    lines: LineIndex,
    pub(crate) diagnostics: Vec<Diagnostic>,
    path: Vec<Segment>,
    /// The layer being read, for diagnostics.
    pub(crate) layer: Option<String>,
    pub(crate) env: Env,
    /// The type of the layer being read, for messages.
    pub(crate) layer_type: Option<&'static str>,
    /// Report unknown keys as errors rather than warnings (`set_layer_property`).
    pub(crate) strict_keys: bool,
}

/// What an expression is used for, which decides what it may depend on and how errors about that are phrased.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Usage<'a> {
    /// A layer property.
    Property { name: &'a str, kind: PropertyKind, layer_type: &'a str },
    /// A layer filter.
    Filter,
    /// A palette colour.
    Palette,
    /// A cluster property value.
    Cluster,
    /// `accessibility.label`.
    Accessibility,
    /// An expression compiled on its own, which may depend on anything.
    Standalone,
}

impl<'s> Reader<'s> {
    pub(crate) fn new(src: &'s str, env: Env) -> Reader<'s> {
        Reader {
            src,
            lines: LineIndex::new(src),
            diagnostics: Vec::new(),
            path: Vec::new(),
            layer: None,
            env,
            layer_type: None,
            strict_keys: false,
        }
    }

    /// Reports a problem at `range`.
    pub(crate) fn report(
        &mut self,
        severity: Severity,
        kind: DiagnosticKind,
        range: Range<usize>,
        message: impl Into<String>,
    ) -> &mut Diagnostic {
        let (line, column) = self.lines.line_col(self.src, range.start);
        self.diagnostics.push(Diagnostic {
            severity,
            kind,
            message: message.into(),
            hint: None,
            path: self.path_string(),
            layer: self.layer.clone(),
            span: range,
            line,
            column,
        });
        let last = self.diagnostics.len() - 1;
        &mut self.diagnostics[last]
    }

    pub(crate) fn error(
        &mut self,
        kind: DiagnosticKind,
        range: Range<usize>,
        message: impl Into<String>,
    ) -> &mut Diagnostic {
        self.report(Severity::Error, kind, range, message)
    }

    pub(crate) fn warn(
        &mut self,
        kind: DiagnosticKind,
        range: Range<usize>,
        message: impl Into<String>,
    ) -> &mut Diagnostic {
        self.report(Severity::Warning, kind, range, message)
    }

    pub(crate) fn has_errors(&self) -> bool {
        self.diagnostics.iter().any(Diagnostic::is_error)
    }

    pub(crate) fn error_count(&self) -> usize {
        self.diagnostics.iter().filter(|d| d.is_error()).count()
    }

    /// Runs `f` with `key` appended to the path.
    pub(crate) fn at_key<T>(&mut self, key: &str, f: impl FnOnce(&mut Self) -> T) -> T {
        self.path.push(Segment::Key(key.to_string()));
        let out = f(self);
        self.path.pop();
        out
    }

    /// Runs `f` with `[index]` appended to the path.
    pub(crate) fn at_index<T>(&mut self, index: usize, f: impl FnOnce(&mut Self) -> T) -> T {
        self.path.push(Segment::Index(index));
        let out = f(self);
        self.path.pop();
        out
    }

    /// Replaces the whole path (for runtime edits, which address a layer directly).
    pub(crate) fn set_path_root(&mut self, key: &str, index: usize) {
        self.path = vec![Segment::Key(key.to_string()), Segment::Index(index)];
    }

    fn path_string(&self) -> String {
        let mut out = String::new();
        for segment in &self.path {
            match segment {
                Segment::Index(i) => {
                    out.push('[');
                    out.push_str(&i.to_string());
                    out.push(']');
                }
                Segment::Key(key) if is_identifier(key) => {
                    if !out.is_empty() {
                        out.push('.');
                    }
                    out.push_str(key);
                }
                Segment::Key(key) => {
                    out.push('[');
                    out.push_str(&format!("{key:?}"));
                    out.push(']');
                }
            }
        }
        out
    }

    /// Reports duplicate keys in an object. Returns false if there were any.
    pub(crate) fn check_duplicate_keys(&mut self, object: &ast::Object<'_>) -> bool {
        let mut seen: BTreeMap<&str, usize> = BTreeMap::new();
        let mut ok = true;
        for prop in &object.properties {
            let name = prop.name.as_str();
            if let Some(&first) = seen.get(name) {
                let (line, _) = self.lines.line_col(self.src, first);
                let range = prop.name.range();
                self.at_key(name, |r| {
                    r.error(DiagnosticKind::DuplicateKey, range.start..range.end, format!("duplicate key `{name}`"))
                        .hint = Some(format!("it is already set on line {line}; remove one of them"));
                });
                ok = false;
            } else {
                seen.insert(name, prop.name.range().start);
            }
        }
        ok
    }

    /// Requires an object.
    pub(crate) fn expect_object<'v, 'a>(
        &mut self,
        value: &'v ast::Value<'a>,
        what: &str,
    ) -> Option<&'v ast::Object<'a>> {
        match value {
            ast::Value::Object(object) => Some(object),
            other => {
                self.error(
                    DiagnosticKind::TypeMismatch,
                    span(other),
                    format!("{what} must be an object, found {}", describe(other)),
                );
                None
            }
        }
    }

    /// Requires a string.
    pub(crate) fn expect_string<'v>(&mut self, value: &'v ast::Value<'_>, what: &str) -> Option<&'v str> {
        match value {
            ast::Value::StringLit(s) => Some(&s.value),
            other => {
                self.error(
                    DiagnosticKind::TypeMismatch,
                    span(other),
                    format!("{what} must be a string, found {}", describe(other)),
                );
                None
            }
        }
    }

    /// Requires a non-empty string.
    pub(crate) fn expect_nonempty_string<'v>(&mut self, value: &'v ast::Value<'_>, what: &str) -> Option<&'v str> {
        let text = self.expect_string(value, what)?;
        if text.trim().is_empty() {
            self.error(DiagnosticKind::InvalidValue, span(value), format!("{what} must not be empty"));
            return None;
        }
        Some(text)
    }

    /// Requires a bool.
    pub(crate) fn expect_bool(&mut self, value: &ast::Value<'_>, what: &str) -> Option<bool> {
        match value {
            ast::Value::BooleanLit(b) => Some(b.value),
            other => {
                self.error(
                    DiagnosticKind::TypeMismatch,
                    span(other),
                    format!("{what} must be true or false, found {}", describe(other)),
                );
                None
            }
        }
    }

    /// Requires a finite number in `min..=max`.
    pub(crate) fn expect_number(&mut self, value: &ast::Value<'_>, what: &str, min: f64, max: f64) -> Option<f64> {
        let n = match value {
            ast::Value::NumberLit(n) => number_value(n)?,
            other => {
                self.error(
                    DiagnosticKind::TypeMismatch,
                    span(other),
                    format!("{what} must be a number, found {}", describe(other)),
                );
                return None;
            }
        };
        if let Some(message) = range_error(what, n, min, max) {
            self.error(DiagnosticKind::InvalidValue, span(value), message);
            return None;
        }
        Some(n)
    }

    /// Requires a whole number in `min..=max`.
    pub(crate) fn expect_integer(&mut self, value: &ast::Value<'_>, what: &str, min: u32, max: u32) -> Option<u32> {
        let n = self.expect_number(value, what, f64::from(min), f64::from(max))?;
        if n.fract() != 0.0 {
            self.error(DiagnosticKind::InvalidValue, span(value), format!("{what} must be a whole number, found {n}"));
            return None;
        }
        // In range and whole, so the conversion is exact.
        Some(n as u32)
    }

    /// Compiles an expression written as a string (or an array of strings) and checks what it depends on.
    pub(crate) fn expression(
        &mut self,
        value: &ast::Value<'_>,
        options: &CompileOptions<'_>,
        allowed: EvalClass,
        usage: Usage<'_>,
    ) -> Option<Expression> {
        let text = ExprText::from_value(self.src, value)?;
        self.compile_text(&text, options, allowed, usage)
    }

    /// Compiles the reader's whole source text as one expression.
    pub(crate) fn expression_whole(
        &mut self,
        options: &CompileOptions<'_>,
        allowed: EvalClass,
        usage: Usage<'_>,
    ) -> Option<Expression> {
        let text = ExprText::whole(self.src);
        self.compile_text(&text, options, allowed, usage)
    }

    fn compile_text(
        &mut self,
        text: &ExprText,
        options: &CompileOptions<'_>,
        allowed: EvalClass,
        usage: Usage<'_>,
    ) -> Option<Expression> {
        let palette = self.env.palette.clone();
        let options = CompileOptions { palette: palette.as_deref().or(options.palette), ..*options };
        match Expression::compile_detailed(&text.text, &options) {
            Ok((expression, dep_spans)) => {
                if self.check_dependencies(&expression, &dep_spans, text, allowed, usage) {
                    Some(expression)
                } else {
                    None
                }
            }
            Err(diags) => {
                for diag in diags {
                    self.expression_diagnostic(text, diag, options.expected, usage);
                }
                None
            }
        }
    }

    fn expression_diagnostic(&mut self, text: &ExprText, diag: ExprDiag, expected: Type, usage: Usage<'_>) {
        let start = text.map(self.src, diag.span.start);
        let end = text.map(self.src, diag.span.end).max(start);
        let is_string_property =
            expected == Type::String && matches!(usage, Usage::Property { .. } | Usage::Accessibility);
        let quote_hint = is_string_property
            && matches!(diag.kind, DiagnosticKind::ExpressionSyntax | DiagnosticKind::TypeMismatch)
            && diag.hint.is_none();
        let out = self.error(diag.kind, start..end, diag.message);
        out.hint = diag.hint;
        if quote_hint {
            let literal = text.text.replace('\'', "\\'");
            out.hint = Some(format!(
                "string properties are expressions; for literal text, quote it inside the string: \"'{literal}'\""
            ));
        }
    }

    fn check_dependencies(
        &mut self,
        expression: &Expression,
        spans: &DepSpans,
        text: &ExprText,
        allowed: EvalClass,
        usage: Usage<'_>,
    ) -> bool {
        let used = expression.class();
        let forbidden = used.without(allowed);
        if forbidden.is_constant() {
            return true;
        }
        let (dep, span) = if forbidden.depends_on_state() {
            (Deps::STATE, spans.state)
        } else if forbidden.depends_on_feature() {
            (Deps::FEATURE, spans.feature)
        } else {
            (Deps::ZOOM, spans.zoom)
        };
        let (message, hint) = dependency_message(dep, usage, allowed);
        let range = match span {
            Some(s) => text.map(self.src, s.start)..text.map(self.src, s.end),
            None => text.whole.clone(),
        };
        self.error(DiagnosticKind::InvalidDependency, range, message).hint = Some(hint);
        false
    }
}

/// The message and hint for an expression that uses `dep` where it isn't allowed.
fn dependency_message(dep: Deps, usage: Usage<'_>, allowed: EvalClass) -> (String, String) {
    let what = match dep {
        Deps::STATE => "feature state",
        Deps::FEATURE => "feature data",
        _ => "`zoom`",
    };
    let only = if allowed.is_constant() {
        "constants".to_string()
    } else {
        let mut parts = Vec::new();
        if allowed.depends_on_zoom() {
            parts.push("`zoom`");
        }
        if allowed.depends_on_feature() {
            parts.push("feature data");
        }
        if allowed.depends_on_state() {
            parts.push("feature state");
        }
        parts.join(" and ")
    };
    match usage {
        Usage::Filter => (
            format!("filters can't use {what}"),
            "filters are evaluated when tiles are built, and state changes don't rebuild tiles; use state in a paint property instead, such as opacity: \"state.hidden ? 0 : 1\"".into(),
        ),
        Usage::Palette => (
            format!("palette colours can't use {what}"),
            "palette values are constant colours; they may refer to other tokens, like mix(@water, #000000, 0.1)".into(),
        ),
        Usage::Cluster => (
            format!("cluster property values can't use {what}"),
            "they are computed once per point when clusters are built, from the point's properties".into(),
        ),
        Usage::Accessibility | Usage::Standalone => (format!("this expression can't use {what}"), format!("it can use {only}")),
        Usage::Property { name, layer_type: "background", .. } if dep == Deps::FEATURE => (
            format!("`{name}` can't read feature data: background layers have no features"),
            "only `zoom` and palette colours are available".into(),
        ),
        Usage::Property { name, kind: PropertyKind::Layout, .. } if dep == Deps::STATE => (
            format!("`{name}` can't use feature state"),
            "layout properties are computed when tiles are built, and state changes don't rebuild tiles; paint properties such as colours and opacities can use state".into(),
        ),
        Usage::Property { name, .. } => (format!("`{name}` can't use {what}"), format!("it can only depend on {only}")),
    }
}

fn is_identifier(key: &str) -> bool {
    let mut chars = key.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_' || c == '$')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// The byte range of a property name.
pub(crate) fn name_range(name: &ast::ObjectPropName<'_>) -> Range<usize> {
    let r = name.range();
    r.start..r.end
}

/// The byte range of a value.
pub(crate) fn span(value: &ast::Value<'_>) -> Range<usize> {
    let r = value.range();
    r.start..r.end
}

/// "a string", "an object"…
pub(crate) fn describe(value: &ast::Value<'_>) -> &'static str {
    match value {
        ast::Value::StringLit(_) => "a string",
        ast::Value::NumberLit(_) => "a number",
        ast::Value::BooleanLit(_) => "a bool",
        ast::Value::Object(_) => "an object",
        ast::Value::Array(_) => "an array",
        ast::Value::NullKeyword(_) => "null",
    }
}

pub(crate) fn number_value(n: &ast::NumberLit<'_>) -> Option<f64> {
    n.value.parse::<f64>().ok().filter(|v| v.is_finite())
}

/// "`opacity` must be between 0 and 1, found 1.5", or `None` if in range.
pub(crate) fn range_error(what: &str, n: f64, min: f64, max: f64) -> Option<String> {
    let fmt = |v: f64| crate::Value::Number(v).to_string();
    if n >= min && n <= max {
        return None;
    }
    Some(match (min.is_finite(), max.is_finite()) {
        (true, true) => format!("{what} must be between {} and {}, found {}", fmt(min), fmt(max), fmt(n)),
        (true, false) => format!("{what} must be at least {}, found {}", fmt(min), fmt(n)),
        (false, true) => format!("{what} must be at most {}, found {}", fmt(max), fmt(n)),
        (false, false) => format!("{what} must be a finite number"),
    })
}

/// Converts a JSON syntax tree into a `serde_json::Value`.
pub(crate) fn to_json(value: &ast::Value<'_>) -> serde_json::Value {
    match value {
        ast::Value::StringLit(s) => serde_json::Value::String(s.value.to_string()),
        ast::Value::NumberLit(n) => {
            let number = n
                .value
                .parse::<serde_json::Number>()
                .ok()
                .or_else(|| number_value(n).and_then(serde_json::Number::from_f64));
            number.map_or(serde_json::Value::Null, serde_json::Value::Number)
        }
        ast::Value::BooleanLit(b) => serde_json::Value::Bool(b.value),
        ast::Value::NullKeyword(_) => serde_json::Value::Null,
        ast::Value::Array(a) => serde_json::Value::Array(a.elements.iter().map(to_json).collect()),
        ast::Value::Object(o) => serde_json::Value::Object(
            o.properties.iter().map(|p| (p.name.as_str().to_string(), to_json(&p.value))).collect(),
        ),
    }
}

/// The text of an expression and how its offsets map back to the document.
pub(crate) struct ExprText {
    pub(crate) text: String,
    segments: Vec<TextSegment>,
    /// The whole value in the document.
    pub(crate) whole: Range<usize>,
}

struct TextSegment {
    /// Where the segment starts in `text`.
    text_start: usize,
    /// Where the string's content (after the opening quote) starts in the document.
    doc_start: usize,
    /// The length of the raw (escaped) content in the document.
    raw_len: usize,
    /// Whether the raw content has escapes, so offsets must be walked.
    escaped: bool,
}

impl ExprText {
    /// The whole of `src` as the expression.
    pub(crate) fn whole(src: &str) -> ExprText {
        ExprText {
            text: src.to_string(),
            segments: vec![TextSegment { text_start: 0, doc_start: 0, raw_len: src.len(), escaped: false }],
            whole: 0..src.len(),
        }
    }

    /// A string, or a non-empty array of strings (joined with line breaks).
    pub(crate) fn from_value(src: &str, value: &ast::Value<'_>) -> Option<ExprText> {
        let mut out = ExprText { text: String::new(), segments: Vec::new(), whole: span(value) };
        let add = |lit: &ast::StringLit<'_>, out: &mut ExprText| {
            if !out.segments.is_empty() {
                out.text.push('\n');
            }
            let range = lit.range();
            let raw_len = range.end.saturating_sub(range.start + 2);
            let raw = src.get(range.start + 1..range.start + 1 + raw_len).unwrap_or("");
            out.segments.push(TextSegment {
                text_start: out.text.len(),
                doc_start: range.start + 1,
                raw_len,
                escaped: raw.contains('\\'),
            });
            out.text.push_str(&lit.value);
        };
        match value {
            ast::Value::StringLit(lit) => add(lit, &mut out),
            ast::Value::Array(array) if !array.elements.is_empty() => {
                for element in &array.elements {
                    let ast::Value::StringLit(lit) = element else { return None };
                    add(lit, &mut out);
                }
            }
            _ => return None,
        }
        Some(out)
    }

    /// Maps a byte offset in `text` to a byte offset in the document.
    pub(crate) fn map(&self, src: &str, offset: usize) -> usize {
        let index = self.segments.partition_point(|s| s.text_start <= offset).saturating_sub(1);
        let Some(segment) = self.segments.get(index) else { return self.whole.start };
        let local = offset - segment.text_start.min(offset);
        if !segment.escaped {
            return segment.doc_start + local.min(segment.raw_len);
        }
        let raw = src.get(segment.doc_start..segment.doc_start + segment.raw_len).unwrap_or("");
        let bytes = raw.as_bytes();
        let (mut decoded, mut i) = (0, 0);
        while i < raw.len() && decoded < local {
            if bytes[i] == b'\\' {
                if bytes.get(i + 1) == Some(&b'u') {
                    let unit = raw.get(i + 2..i + 6).and_then(|h| u32::from_str_radix(h, 16).ok()).unwrap_or(0);
                    let pair = (0xD800..0xDC00).contains(&unit) && raw.get(i + 6..i + 8) == Some("\\u");
                    if pair {
                        decoded += 4;
                        i += 12;
                    } else {
                        decoded += char::from_u32(unit).map_or(3, char::len_utf8);
                        i += 6;
                    }
                } else {
                    decoded += 1;
                    i += 2;
                }
            } else {
                let len = raw[i..].chars().next().map_or(1, char::len_utf8);
                decoded += len;
                i += len;
            }
        }
        segment.doc_start + i.min(raw.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(src: &str) -> ast::Value<'_> {
        jsonc_parser::parse_to_ast(src, &Default::default(), &Default::default()).unwrap().value.unwrap()
    }

    #[test]
    fn maps_plain_escaped_and_multiline_offsets() {
        let src = r#"  "a + b""#;
        let value = parse(src);
        let text = ExprText::from_value(src, &value).unwrap();
        assert_eq!(text.text, "a + b");
        assert_eq!(&src[text.map(src, 4)..text.map(src, 5)], "b");

        let src = r#""'é\"' + b""#;
        let value = parse(src);
        let text = ExprText::from_value(src, &value).unwrap();
        assert_eq!(text.text, "'é\"' + b");
        let b = text.text.find('b').unwrap();
        assert_eq!(&src[text.map(src, b)..text.map(src, b + 1)], "b");

        let src = "[\"first +\", \"  second\"]";
        let value = parse(src);
        let text = ExprText::from_value(src, &value).unwrap();
        assert_eq!(text.text, "first +\n  second");
        let s = text.text.find("second").unwrap();
        assert_eq!(&src[text.map(src, s)..text.map(src, s + 6)], "second");
        assert!(ExprText::from_value("[1]", &parse("[1]")).is_none());
        assert!(ExprText::from_value("[]", &parse("[]")).is_none());
    }

    #[test]
    fn paths() {
        let mut r = Reader::new("{}", Env::default());
        r.at_key("layers", |r| {
            r.at_index(3, |r| r.at_key("width", |r| r.error(DiagnosticKind::InvalidValue, 0..1, "x").path.clone()))
        });
        assert_eq!(r.diagnostics[0].path, "layers[3].width");
        r.at_key("fonts", |r| r.at_key("Noto Sans", |r| r.error(DiagnosticKind::InvalidValue, 0..1, "x").path.clone()));
        assert_eq!(r.diagnostics[1].path, "fonts[\"Noto Sans\"]");
        assert_eq!(range_error("x", 2.0, 0.0, 1.0).unwrap(), "x must be between 0 and 1, found 2");
        assert_eq!(range_error("x", -1.0, 0.0, f64::INFINITY).unwrap(), "x must be at least 0, found -1");
        assert!(range_error("x", 0.5, 0.0, 1.0).is_none());
    }
}

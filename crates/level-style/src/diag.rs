//! Diagnostics: errors and warnings with locations, hints and source snippets.

use std::fmt::{self, Write as _};
use std::ops::Range;
use std::sync::Arc;

/// How serious a diagnostic is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Severity {
    /// The style is loaded anyway; the problem is ignored or worked around.
    Warning,
    /// The style (or edit) is rejected.
    Error,
}

impl fmt::Display for Severity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Severity::Warning => "warning",
            Severity::Error => "error",
        })
    }
}

/// What kind of problem a diagnostic reports. [`DiagnosticKind::code`] is the stable name shown in messages; the
/// table in `docs/STYLE.md` §14 lists them all.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum DiagnosticKind {
    /// The document isn't valid JSONC.
    JsonSyntax,
    /// An expression can't be parsed.
    ExpressionSyntax,
    /// A value or expression has the wrong type.
    TypeMismatch,
    /// A value is out of range or malformed.
    InvalidValue,
    /// A required key is missing.
    MissingKey,
    /// A key appears twice in one object.
    DuplicateKey,
    /// Two layers have the same id.
    DuplicateLayerId,
    /// A layer uses a source that isn't defined.
    UnknownSource,
    /// A layer uses a font name that isn't in `fonts`.
    UnknownFont,
    /// A palette token that isn't in `colors`.
    UnknownToken,
    /// An expression calls a function that doesn't exist.
    UnknownFunction,
    /// A runtime edit names a layer that doesn't exist.
    UnknownLayer,
    /// A bad combination of layer type, `source` and `source_layer`.
    SourceLayer,
    /// An expression uses `zoom`, feature data or feature state where the property can't.
    InvalidDependency,
    /// Palette tokens refer to each other in a cycle.
    PaletteCycle,
    /// A feature reserved for a later version of the format.
    Unsupported,
    /// `version` is missing or not 1.
    Version,
    /// A key that isn't part of the format.
    UnknownKey,
    /// A legacy spelling that is still accepted.
    Deprecated,
    /// Something valid that has no effect.
    NoEffect,
}

impl DiagnosticKind {
    /// The stable, kebab-case code, such as `unknown-source`.
    pub fn code(self) -> &'static str {
        match self {
            DiagnosticKind::JsonSyntax => "json-syntax",
            DiagnosticKind::ExpressionSyntax => "expression-syntax",
            DiagnosticKind::TypeMismatch => "type-mismatch",
            DiagnosticKind::InvalidValue => "invalid-value",
            DiagnosticKind::MissingKey => "missing-key",
            DiagnosticKind::DuplicateKey => "duplicate-key",
            DiagnosticKind::DuplicateLayerId => "duplicate-layer-id",
            DiagnosticKind::UnknownSource => "unknown-source",
            DiagnosticKind::UnknownFont => "unknown-font",
            DiagnosticKind::UnknownToken => "unknown-token",
            DiagnosticKind::UnknownFunction => "unknown-function",
            DiagnosticKind::UnknownLayer => "unknown-layer",
            DiagnosticKind::SourceLayer => "source-layer",
            DiagnosticKind::InvalidDependency => "invalid-dependency",
            DiagnosticKind::PaletteCycle => "palette-cycle",
            DiagnosticKind::Unsupported => "unsupported",
            DiagnosticKind::Version => "version",
            DiagnosticKind::UnknownKey => "unknown-key",
            DiagnosticKind::Deprecated => "deprecated",
            DiagnosticKind::NoEffect => "no-effect",
        }
    }

    /// Every kind, in the order of the table in `docs/STYLE.md`.
    pub const ALL: [DiagnosticKind; 20] = [
        DiagnosticKind::JsonSyntax,
        DiagnosticKind::ExpressionSyntax,
        DiagnosticKind::TypeMismatch,
        DiagnosticKind::InvalidValue,
        DiagnosticKind::MissingKey,
        DiagnosticKind::DuplicateKey,
        DiagnosticKind::DuplicateLayerId,
        DiagnosticKind::UnknownSource,
        DiagnosticKind::UnknownFont,
        DiagnosticKind::UnknownToken,
        DiagnosticKind::UnknownFunction,
        DiagnosticKind::UnknownLayer,
        DiagnosticKind::SourceLayer,
        DiagnosticKind::InvalidDependency,
        DiagnosticKind::PaletteCycle,
        DiagnosticKind::Unsupported,
        DiagnosticKind::Version,
        DiagnosticKind::UnknownKey,
        DiagnosticKind::Deprecated,
        DiagnosticKind::NoEffect,
    ];
}

impl fmt::Display for DiagnosticKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.code())
    }
}

/// One problem found in a style, an edit or an expression.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Diagnostic {
    /// Error or warning.
    pub severity: Severity,
    /// What kind of problem it is.
    pub kind: DiagnosticKind,
    /// What is wrong.
    pub message: String,
    /// How to fix it, when there is a useful suggestion.
    pub hint: Option<String>,
    /// The JSON path of the value, such as `layers[3].width`. Empty for the document itself.
    pub path: String,
    /// The id of the layer the problem is in, if any.
    pub layer: Option<String>,
    /// The byte range in the source text.
    pub span: Range<usize>,
    /// The 1-based line of the start of `span`. (An edit error that isn't about any text, such as an unknown layer
    /// id, has an empty span at line 1, column 1.)
    pub line: usize,
    /// The 1-based column (in characters) of the start of `span`.
    pub column: usize,
}

impl Diagnostic {
    /// Whether this is an error.
    pub fn is_error(&self) -> bool {
        self.severity == Severity::Error
    }

    /// Renders the diagnostic with a snippet of `source` (the text it was reported against), in the style of rustc:
    ///
    /// ```text
    /// error[unknown-source]: unknown source "bsae"
    ///  --> 6:48 at layers[0].source (layer "roads")
    ///   |
    /// 6 |     { "id": "roads", "type": "line", "source": "bsae", …
    ///   |                                                ^^^^^^
    ///   = hint: did you mean "base"?
    /// ```
    pub fn render(&self, source: &str) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "{}[{}]: {}", self.severity, self.kind.code(), self.message);
        let gutter = self.line.to_string().len();
        let pad = " ".repeat(gutter);
        if source.is_empty() {
            // An edit error that isn't about any text, such as an unknown layer id: there is no position to show.
            let _ = write!(out, "{pad}--> {}", if self.path.is_empty() { "the style" } else { &self.path });
        } else {
            let _ = write!(out, "{pad}--> {}:{}", self.line, self.column);
            if !self.path.is_empty() {
                let _ = write!(out, " at {}", self.path);
            }
        }
        if let Some(layer) = &self.layer {
            let _ = write!(out, " (layer {layer:?})");
        }
        out.push('\n');
        if let Some((text, underline)) = snippet(source, self.span.clone()) {
            let _ = writeln!(out, "{pad} |");
            let _ = writeln!(out, "{} | {}", self.line, text);
            let _ = writeln!(out, "{pad} | {underline}");
        }
        if let Some(hint) = &self.hint {
            let _ = writeln!(out, "{pad} = hint: {hint}");
        }
        out
    }
}

/// A one-line summary: `error[code] 6:47 at path: message (hint: …)`.
impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}[{}] {}:{}", self.severity, self.kind.code(), self.line, self.column)?;
        if !self.path.is_empty() {
            write!(f, " at {}", self.path)?;
        }
        write!(f, ": {}", self.message)?;
        if let Some(hint) = &self.hint {
            write!(f, " (hint: {hint})")?;
        }
        Ok(())
    }
}

/// The line containing `span.start` (tabs expanded) and a `^^^` underline of the span on that line.
fn snippet(source: &str, span: Range<usize>) -> Option<(String, String)> {
    let start = span.start.min(source.len());
    if !source.is_char_boundary(start) {
        return None;
    }
    let line_start = source[..start].rfind('\n').map_or(0, |i| i + 1);
    let line_end = source[start..].find('\n').map_or(source.len(), |i| start + i);
    let line = source[line_start..line_end].trim_end_matches('\r');
    if line.trim().is_empty() {
        return None;
    }
    let expand = |text: &str| text.replace('\t', "    ");
    let before = expand(&source[line_start..start]);
    let end = span.end.clamp(start, line_start + line.len());
    let marked = if source.is_char_boundary(end) { expand(&source[start..end]) } else { String::new() };
    let underline = format!("{}{}", " ".repeat(before.chars().count()), "^".repeat(marked.chars().count().max(1)));
    Some((expand(line), underline))
}

/// Errors (and warnings) that stopped a style, an edit or an expression from loading.
///
/// Its `Display` renders every diagnostic with a source snippet, followed by a count, like a compiler.
#[derive(Clone, Debug)]
pub struct StyleError {
    diagnostics: Vec<Diagnostic>,
    source: Arc<str>,
}

impl StyleError {
    pub(crate) fn new(mut diagnostics: Vec<Diagnostic>, source: &str) -> StyleError {
        diagnostics.sort_by_key(|d| (d.span.start, d.span.end));
        StyleError { diagnostics, source: source.into() }
    }

    /// Every diagnostic, errors and warnings, in source order.
    pub fn diagnostics(&self) -> &[Diagnostic] {
        &self.diagnostics
    }

    /// The errors.
    pub fn errors(&self) -> impl Iterator<Item = &Diagnostic> {
        self.diagnostics.iter().filter(|d| d.is_error())
    }

    /// The warnings.
    pub fn warnings(&self) -> impl Iterator<Item = &Diagnostic> {
        self.diagnostics.iter().filter(|d| !d.is_error())
    }

    /// The text the diagnostics point into.
    pub fn source(&self) -> &str {
        &self.source
    }
}

impl fmt::Display for StyleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for diagnostic in &self.diagnostics {
            writeln!(f, "{}", diagnostic.render(&self.source))?;
        }
        let errors = self.errors().count();
        let warnings = self.diagnostics.len() - errors;
        let plural = |n: usize, word: &str| format!("{n} {word}{}", if n == 1 { "" } else { "s" });
        match warnings {
            0 => write!(f, "{}", plural(errors, "error")),
            _ => write!(f, "{}, {}", plural(errors, "error"), plural(warnings, "warning")),
        }
    }
}

impl std::error::Error for StyleError {}

/// Maps byte offsets to 1-based lines and character columns.
pub(crate) struct LineIndex {
    starts: Vec<usize>,
}

impl LineIndex {
    pub(crate) fn new(text: &str) -> LineIndex {
        let mut starts = vec![0];
        starts.extend(text.match_indices('\n').map(|(i, _)| i + 1));
        LineIndex { starts }
    }

    /// The 1-based line and column of `offset` in `text`.
    pub(crate) fn line_col(&self, text: &str, offset: usize) -> (usize, usize) {
        let offset = offset.min(text.len());
        let line = self.starts.partition_point(|&s| s <= offset).max(1);
        let start = self.starts[line - 1];
        let column = text.get(start..offset).map_or(offset - start, |s| s.chars().count()) + 1;
        (line, column)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn diagnostic(span: Range<usize>, line: usize, column: usize) -> Diagnostic {
        Diagnostic {
            severity: Severity::Error,
            kind: DiagnosticKind::UnknownSource,
            message: "unknown source \"bsae\"".into(),
            hint: Some("did you mean \"base\"?".into()),
            path: "layers[0].source".into(),
            layer: Some("roads".into()),
            span,
            line,
            column,
        }
    }

    #[test]
    fn line_index() {
        let text = "ab\ncdé\n\nx";
        let index = LineIndex::new(text);
        assert_eq!(index.line_col(text, 0), (1, 1));
        assert_eq!(index.line_col(text, 3), (2, 1));
        assert_eq!(index.line_col(text, 7), (2, 4));
        assert_eq!(index.line_col(text, 8), (3, 1));
        assert_eq!(index.line_col(text, 9), (4, 1));
        assert_eq!(index.line_col(text, 99), (4, 2));
    }

    #[test]
    fn rendering() {
        let source = "{\n  \"source\": \"bsae\"\n}";
        let rendered = diagnostic(14..20, 2, 13).render(source);
        let expected = "error[unknown-source]: unknown source \"bsae\"\n \
                        --> 2:13 at layers[0].source (layer \"roads\")\n  \
                        |\n\
                        2 |   \"source\": \"bsae\"\n  \
                        |             ^^^^^^\n  \
                        = hint: did you mean \"base\"?\n";
        assert_eq!(rendered, expected);
        let one_line = diagnostic(14..20, 2, 13).to_string();
        assert_eq!(
            one_line,
            "error[unknown-source] 2:13 at layers[0].source: unknown source \"bsae\" (hint: did you mean \"base\"?)"
        );
    }

    #[test]
    fn error_summary() {
        let source = "{\n  \"source\": \"bsae\"\n}";
        let mut warning = diagnostic(0..1, 1, 1);
        warning.severity = Severity::Warning;
        let error = StyleError::new(vec![diagnostic(14..20, 2, 13), warning], source);
        let text = error.to_string();
        assert!(text.starts_with("warning[unknown-source]"), "{text}");
        assert!(text.ends_with("1 error, 1 warning"), "{text}");
        assert_eq!(error.errors().count(), 1);
        assert_eq!(error.warnings().count(), 1);
    }

    #[test]
    fn snippet_edges() {
        // Tabs expand; spans past the line end are cut; a span at the very end still gets one caret.
        let (line, underline) = snippet("\tab", 1..99).unwrap();
        assert_eq!(line, "    ab");
        assert_eq!(underline, "    ^^");
        let (_, underline) = snippet("ab", 2..2).unwrap();
        assert_eq!(underline, "  ^");
        assert!(snippet("é", 1..2).is_none());
    }
}

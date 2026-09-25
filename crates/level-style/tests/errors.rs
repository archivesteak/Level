//! Error messages: one case per diagnostic kind, checked for its position and against a rendered snapshot in
//! `tests/data/errors.snap`. After an intended change, regenerate the snapshot with
//! `LEVEL_BLESS=1 cargo test -p level-style --test errors` and review the diff.

use std::fmt::Write as _;
use std::path::Path;

use level_style::{Diagnostic, DiagnosticKind, Style};

/// A style with two sources, a font and a palette, and `layers` in its layer list, starting on line 7.
fn with_layers(layers: &str) -> String {
    format!(
        r##"{{
  "version": 1,
  "sources": {{ "tiles": {{ "type": "vector", "tiles": ["https://example.com/{{z}}/{{x}}/{{y}}.pbf"] }}, "points": {{ "type": "geojson", "data": "points.json" }} }},
  "fonts": {{ "regular": ["Noto Sans Regular"] }},
  "colors": {{ "land": "#f8f4f0", "water": "#a0c8f0" }},
  "layers": [
{layers}
  ]
}}
"##
    )
}

enum Input {
    /// A style document.
    Style(String),
    /// An edit applied to a valid style with one line layer, "roads".
    Edit(fn(&mut Style) -> Result<(), level_style::StyleError>),
}

struct Case {
    code: &'static str,
    /// The expected line and column of the first diagnostic with this code.
    at: (usize, usize),
    input: Input,
}

fn cases() -> Vec<Case> {
    let style = |code, at, text: &str| Case { code, at, input: Input::Style(text.to_string()) };
    let layers = |code, at, layers: &str| Case { code, at, input: Input::Style(with_layers(layers)) };
    vec![
        style("json-syntax", (2, 15), "{\n  \"version\": 1\n  \"layers\": []\n}\n"),
        layers(
            "expression-syntax",
            (7, 71),
            r#"    { "id": "roads", "type": "line", "source": "points", "width": "2 +* 3" }"#,
        ),
        layers(
            "type-mismatch",
            (7, 83),
            r#"    { "id": "roads", "type": "line", "source": "points", "width": "rank > 2 ? 1 : 'wide'" }"#,
        ),
        layers(
            "invalid-value",
            (7, 69),
            r#"    { "id": "roads", "type": "line", "source": "points", "opacity": 1.5 }"#,
        ),
        layers("missing-key", (7, 5), r#"    { "id": "roads", "source": "points", "width": 2 }"#),
        layers(
            "duplicate-key",
            (7, 70),
            r#"    { "id": "roads", "type": "line", "source": "points", "width": 1, "width": 2 }"#,
        ),
        layers(
            "duplicate-layer-id",
            (8, 13),
            "    { \"id\": \"roads\", \"type\": \"line\", \"source\": \"points\" },\n    { \"id\": \"roads\", \"type\": \"circle\", \"source\": \"points\" }",
        ),
        layers("unknown-source", (7, 48), r#"    { "id": "roads", "type": "line", "source": "point" }"#),
        layers(
            "unknown-font",
            (7, 85),
            r#"    { "id": "labels", "type": "symbol", "source": "points", "text": "name", "font": "regualr" }"#,
        ),
        layers(
            "unknown-token",
            (7, 68),
            r#"    { "id": "roads", "type": "line", "source": "points", "color": "@wtaer" }"#,
        ),
        layers(
            "unknown-function",
            (7, 68),
            r#"    { "id": "roads", "type": "line", "source": "points", "width": "sqr(zoom)" }"#,
        ),
        Case {
            code: "unknown-layer",
            at: (1, 1),
            input: Input::Edit(|style| style.set_layer_property("raods", "width", serde_json::json!(2)).map(drop)),
        },
        layers("source-layer", (7, 48), r#"    { "id": "roads", "type": "line", "source": "tiles" }"#),
        layers(
            "invalid-dependency",
            (7, 72),
            r#"    { "id": "roads", "type": "line", "source": "points", "dasharray": "state.hover ? [1, 1] : [2, 1]" }"#,
        ),
        style(
            "palette-cycle",
            (4, 12),
            "{\n  \"version\": 1,\n  \"colors\": {\n    \"ink\": \"@text\", \"text\": \"mix(@ink, #ffffff, 0.5)\"\n  },\n  \"layers\": []\n}\n",
        ),
        layers("unsupported", (7, 29), r#"    { "id": "heat", "type": "heatmap", "source": "points" }"#),
        style("version", (1, 14), "{ \"version\": 2, \"layers\": [] }\n"),
        layers("unknown-key", (7, 58), r#"    { "id": "roads", "type": "line", "source": "points", "widht": 2 }"#),
        layers(
            "deprecated",
            (7, 58),
            r#"    { "id": "roads", "type": "line", "source": "points", "visibility": "none" }"#,
        ),
        layers("no-effect", (7, 5), r#"    { "id": "labels", "type": "symbol", "source": "points" }"#),
    ]
}

/// Runs a case: its diagnostics and the rendered report.
fn run(input: &Input) -> (Vec<Diagnostic>, String) {
    match input {
        Input::Style(text) => match Style::from_jsonc(text) {
            Ok(style) => {
                let mut report: String = style.warnings().iter().map(|w| w.render(text) + "\n").collect();
                let n = style.warnings().len();
                let _ = write!(report, "0 errors, {n} warning{}", if n == 1 { "" } else { "s" });
                (style.warnings().to_vec(), report)
            }
            Err(error) => (error.diagnostics().to_vec(), error.to_string()),
        },
        Input::Edit(edit) => {
            let mut style =
                Style::from_jsonc(&with_layers(r#"    { "id": "roads", "type": "line", "source": "points" }"#))
                    .expect("the base style is valid");
            let error = edit(&mut style).expect_err("the edit fails");
            (error.diagnostics().to_vec(), error.to_string())
        }
    }
}

#[test]
fn every_kind_is_reported_where_expected() {
    let mut problems = Vec::new();
    for case in cases() {
        let (diagnostics, report) = run(&case.input);
        let Some(first) = diagnostics.iter().find(|d| d.kind.code() == case.code) else {
            problems.push(format!("{}: not reported; got\n{report}", case.code));
            continue;
        };
        if (first.line, first.column) != case.at {
            problems.push(format!(
                "{}: expected at {:?}, reported at {}:{}\n{report}",
                case.code, case.at, first.line, first.column
            ));
        }
        let expected =
            if matches!(case.code, "unknown-key" | "deprecated" | "no-effect") { "warning" } else { "error" };
        if first.severity.to_string() != expected {
            problems.push(format!("{}: expected a {expected}, got {first:?}", case.code));
        }
        if first.message.is_empty() || first.message.ends_with('.') {
            problems.push(format!("{}: messages are non-empty phrases without a final period: {first:?}", case.code));
        }
        if case.code != "json-syntax" && first.path.is_empty() {
            problems.push(format!("{}: no JSON path: {first:?}", case.code));
        }
    }
    assert!(problems.is_empty(), "\n{}", problems.join("\n\n"));
}

#[test]
fn every_kind_has_a_case() {
    let codes: Vec<&str> = cases().iter().map(|c| c.code).collect();
    for kind in DiagnosticKind::ALL {
        assert!(codes.contains(&kind.code()), "no case for {}", kind.code());
    }
    assert_eq!(codes.len(), DiagnosticKind::ALL.len(), "one case per kind");
}

#[test]
fn reports_match_the_snapshot() {
    let mut snapshot = String::from(
        "# Rendered diagnostics, one case per kind. Generated by tests/errors.rs; regenerate with LEVEL_BLESS=1.\n",
    );
    for case in cases() {
        let (_, report) = run(&case.input);
        let input = match &case.input {
            Input::Style(text) => text.trim_end().to_string(),
            Input::Edit(_) => "style.set_layer_property(\"raods\", \"width\", json!(2))".to_string(),
        };
        let _ = write!(snapshot, "\n=== {} ===\n{input}\n---\n{report}\n", case.code);
    }
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/errors.snap");
    if std::env::var_os("LEVEL_BLESS").is_some() {
        std::fs::write(&path, &snapshot).unwrap();
        return;
    }
    let expected = std::fs::read_to_string(&path).unwrap_or_default().replace("\r\n", "\n");
    if expected != snapshot {
        let line = expected.lines().zip(snapshot.lines()).position(|(a, b)| a != b).unwrap_or(0);
        panic!(
            "tests/data/errors.snap is out of date (first difference at line {}): run LEVEL_BLESS=1 cargo test -p level-style \
             --test errors and review the diff\n\nexpected: {:?}\n  actual: {:?}",
            line + 1,
            expected.lines().nth(line),
            snapshot.lines().nth(line)
        );
    }
}

#[test]
fn many_errors_are_reported_at_once_in_source_order() {
    let text = with_layers(concat!(
        "    { \"id\": \"a\", \"type\": \"line\", \"source\": \"nope\", \"width\": \"sqr(2)\" },\n",
        "    { \"id\": \"a\", \"type\": \"fill\", \"source\": \"points\", \"color\": \"@nope\", \"opacity\": 3 },\n",
        "    { \"id\": \"c\", \"type\": \"circle\", \"source\": \"tiles\", \"radius\": \"rank +\" }"
    ));
    let error = Style::from_jsonc(&text).unwrap_err();
    let kinds: Vec<&str> = error.diagnostics().iter().map(|d| d.kind.code()).collect();
    assert_eq!(
        kinds,
        [
            "unknown-source",
            "unknown-function",
            "duplicate-layer-id",
            "unknown-token",
            "invalid-value",
            "source-layer",
            "expression-syntax"
        ],
        "{error}"
    );
    let positions: Vec<(usize, usize)> = error.diagnostics().iter().map(|d| (d.line, d.column)).collect();
    let mut sorted = positions.clone();
    sorted.sort_unstable();
    assert_eq!(positions, sorted);
    assert!(error.to_string().ends_with("7 errors"));
}

#[test]
fn positions_count_characters_not_bytes() {
    let text = "{ \"version\": 1, \"name\": \"Café ☕\", \"layers\": [ { \"id\": \"é\", \"type\": \"line\", \"source\": \"x\" } ] }";
    let error = Style::from_jsonc(text).unwrap_err();
    let d = error.diagnostics().iter().find(|d| d.kind == DiagnosticKind::UnknownSource).unwrap();
    assert_eq!((d.line, d.column), (1, 86));
    assert_eq!(&text[d.span.clone()], "\"x\"");
    assert!(error.to_string().contains(&format!("{}^^^", " ".repeat(85))), "{error}");
}

#[test]
fn crlf_line_endings() {
    let text = with_layers(r#"    { "id": "roads", "type": "line", "source": "point" }"#).replace('\n', "\r\n");
    let error = Style::from_jsonc(&text).unwrap_err();
    let d = &error.diagnostics()[0];
    assert_eq!((d.line, d.column), (7, 48));
    assert!(!error.to_string().contains('\r'), "snippets don't carry the carriage return");
}

#[test]
fn mapbox_style_names_get_a_hint() {
    let text = with_layers(concat!(
        "    { \"id\": \"roads\", \"type\": \"line\", \"source\": \"points\", \"line-width\": 2, \"line_dasharray\": [1, 1] },\n",
        "    { \"id\": \"labels\", \"type\": \"symbol\", \"source\": \"points\", \"text-field\": \"name\", \"text_font\": \"regular\",\n",
        "      \"icon-image\": \"'dot'\", \"text-halo-color\": \"#fff\", \"symbol-placement\": \"line\" }"
    ));
    let style = Style::from_jsonc(&text).unwrap();
    let hints: Vec<&str> =
        style.warnings().iter().filter_map(|w| w.hint.as_deref()).filter(|h| h.starts_with("Level Style")).collect();
    let names = ["width", "dasharray", "text", "font", "icon", "halo_color", "placement"];
    assert_eq!(hints, names.map(|n| format!("Level Style calls this `{n}`")));
}

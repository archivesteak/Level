//! Checks every example in `docs/STYLE.md`, and its property tables, against the implementation, so the
//! specification can't drift from the code. See "About this document" in STYLE.md for the block conventions.

use std::collections::HashMap;

use level_style::{
    Color, EvalContext, FeatureAccess, GeometryType, LayerType, Palette, PropertySpec, SimpleFeature, Style, Type,
    Value,
};

struct Block {
    info: String,
    body: String,
    /// 1-based line of the opening fence.
    line: usize,
}

fn spec_text() -> String {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/STYLE.md");
    std::fs::read_to_string(path).expect("docs/STYLE.md").replace("\r\n", "\n")
}

fn blocks(text: &str) -> Vec<Block> {
    let mut out = Vec::new();
    let mut current: Option<Block> = None;
    for (i, line) in text.lines().enumerate() {
        match (&mut current, line.strip_prefix("```")) {
            (None, Some(info)) => {
                current = Some(Block { info: info.trim().to_string(), body: String::new(), line: i + 1 })
            }
            (Some(_), Some(rest)) if rest.trim().is_empty() => out.extend(current.take()),
            (Some(block), _) => {
                block.body.push_str(line);
                block.body.push('\n');
            }
            (None, None) => {}
        }
    }
    assert!(current.is_none(), "unterminated code block");
    out
}

/// The context of `expr` blocks, from the `json sample-feature` block.
struct Sample {
    zoom: f64,
    language: String,
    feature: SimpleFeature,
    state: HashMap<String, Value<'static>>,
}

fn sample(body: &str) -> Sample {
    let json: serde_json::Value = serde_json::from_str(body).expect("sample-feature JSON");
    let geometry = GeometryType::from_name(json["geometry_type"].as_str().unwrap()).unwrap();
    let mut feature = SimpleFeature::new(geometry).with_id(Value::from(&json["id"]));
    for (key, value) in json["properties"].as_object().unwrap() {
        feature.set(key.clone(), Value::from(value));
    }
    let state = json["state"].as_object().unwrap().iter().map(|(k, v)| (k.clone(), Value::from(v))).collect();
    Sample {
        zoom: json["zoom"].as_f64().unwrap(),
        language: json["language"].as_str().unwrap().to_string(),
        feature,
        state,
    }
}

/// Splits `expression // comment` at the last `//` outside quotes.
fn split_comment(line: &str) -> (&str, Option<&str>) {
    let mut quote: Option<char> = None;
    let mut split = None;
    let chars: Vec<(usize, char)> = line.char_indices().collect();
    for (k, &(i, c)) in chars.iter().enumerate() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if c == '\'' || c == '"' => quote = Some(c),
            None if c == '/' && chars.get(k + 1).is_some_and(|&(_, n)| n == '/') => {
                split = Some(i);
            }
            None => {}
        }
    }
    match split {
        Some(i) => (line[..i].trim(), Some(line[i + 2..].trim())),
        None => (line.trim(), None),
    }
}

fn close(a: &Value<'_>, b: &Value<'_>) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => (x - y).abs() <= 1e-9 * x.abs().max(1.0),
        (Value::Color(x), Value::Color(y)) => {
            x.to_array().iter().zip(y.to_array()).all(|(p, q)| (p - q).abs() <= 1.0 / 255.0 + 1e-6)
        }
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(p, q)| close(p, q)),
        _ => a == b,
    }
}

#[test]
fn every_example_in_the_spec() {
    let text = spec_text();
    let blocks = blocks(&text);
    let reference = blocks.iter().find(|b| b.info == "jsonc reference").expect("a reference style block");
    let reference = Style::from_jsonc(&reference.body).unwrap_or_else(|e| panic!("reference style:\n{e}"));
    assert!(reference.warnings().is_empty(), "reference style warnings: {:?}", reference.warnings());
    let sample = sample(&blocks.iter().find(|b| b.info == "json sample-feature").expect("a sample-feature block").body);
    let palette = reference.palette(None);

    let mut checked = HashMap::<&str, usize>::new();
    for (i, block) in blocks.iter().enumerate() {
        let at = format!("docs/STYLE.md:{}", block.line);
        match block.info.as_str() {
            "jsonc" | "jsonc reference" => {
                let style =
                    Style::from_jsonc(&block.body).unwrap_or_else(|e| panic!("{at}: style fails to load:\n{e}"));
                assert!(style.warnings().is_empty(), "{at}: warnings: {:#?}", style.warnings());
            }
            "jsonc layer" => {
                let mut style = reference.clone();
                style.add_layer_json(&block.body, None).unwrap_or_else(|e| panic!("{at}: layer rejected:\n{e}"));
                assert!(style.warnings().is_empty(), "{at}: warnings: {:#?}", style.warnings());
            }
            "jsonc source" => {
                let mut style = reference.clone();
                style
                    .add_source_json("doc_source", &block.body)
                    .unwrap_or_else(|e| panic!("{at}: source rejected:\n{e}"));
                assert!(style.warnings().is_empty(), "{at}: warnings: {:#?}", style.warnings());
            }
            "jsonc invalid" => {
                let error = Style::from_jsonc(&block.body).err().unwrap_or_else(|| panic!("{at}: invalid style loads"));
                if let Some(next) = blocks.get(i + 1).filter(|b| b.info == "text") {
                    let rendered = error.to_string();
                    assert_eq!(
                        rendered.trim_end(),
                        next.body.trim_end(),
                        "{at}: the error report differs from the doc"
                    );
                }
            }
            "expr" => {
                for (n, line) in block.body.lines().enumerate().filter(|(_, l)| !l.trim().is_empty()) {
                    let at = format!("docs/STYLE.md:{}", block.line + 1 + n);
                    let (source, expected) = split_comment(line);
                    let expression = reference
                        .compile_expression(source, Type::Value)
                        .unwrap_or_else(|e| panic!("{at}: `{source}` fails to compile:\n{e}"));
                    let Some(expected) = expected else { continue };
                    let cx = EvalContext::new(&palette)
                        .with_zoom(sample.zoom)
                        .with_language(&sample.language)
                        .with_feature(&sample.feature)
                        .with_state(&sample.state);
                    let actual = expression.eval(&cx).unwrap_or_else(|| panic!("{at}: `{source}` fails at runtime"));
                    let expected_expr = reference
                        .compile_expression(expected, Type::Value)
                        .unwrap_or_else(|e| panic!("{at}: expected value `{expected}` doesn't compile:\n{e}"));
                    let expected = expected_expr.eval(&cx).unwrap();
                    assert!(close(&actual, &expected), "{at}: `{source}` is {actual:?}, the doc says {expected:?}");
                }
            }
            "expr invalid" => {
                for (n, line) in block.body.lines().enumerate().filter(|(_, l)| !l.trim().is_empty()) {
                    let at = format!("docs/STYLE.md:{}", block.line + 1 + n);
                    let (source, comment) = split_comment(line);
                    let error = match reference.compile_expression(source, Type::Value) {
                        Ok(_) => panic!("{at}: `{source}` should fail to compile"),
                        Err(error) => error,
                    };
                    if let Some(needle) = comment.and_then(|c| c.strip_prefix("error:")) {
                        let needle = needle.trim();
                        let found = error.diagnostics().iter().any(|d| {
                            d.message.contains(needle) || d.hint.as_deref().is_some_and(|h| h.contains(needle))
                        });
                        assert!(found, "{at}: `{source}`: no diagnostic mentions {needle:?}:\n{error}");
                    }
                }
            }
            "json sample-feature" | "text" | "" => {}
            other => panic!("{at}: unknown block type `{other}`"),
        }
        *checked.entry(block.info.as_str()).or_default() += 1;
    }
    // Guard against the extraction silently matching nothing.
    for kind in ["jsonc", "jsonc layer", "jsonc source", "jsonc invalid", "expr", "expr invalid"] {
        assert!(checked.get(kind).copied().unwrap_or(0) > 0, "no `{kind}` blocks were checked");
    }
}

/// One row of a property table: name, default, kind, expressions.
struct Row {
    name: String,
    default: String,
    kind: String,
    expressions: String,
}

/// The property tables under `### 8.x <type>`.
fn property_tables(text: &str) -> HashMap<String, Vec<Row>> {
    let mut out: HashMap<String, Vec<Row>> = HashMap::new();
    let mut section: Option<String> = None;
    for line in text.lines() {
        if let Some(heading) = line.strip_prefix("### 8.") {
            section = heading.split_whitespace().nth(1).map(str::to_string);
            continue;
        }
        if line.starts_with("## ") {
            section = None;
        }
        let Some(section) = &section else { continue };
        if !line.starts_with("| `") {
            continue;
        }
        let cells: Vec<&str> = line.trim_matches('|').split('|').map(str::trim).collect();
        if cells.len() != 6 {
            continue;
        }
        out.entry(section.clone()).or_default().push(Row {
            name: cells[0].trim_matches('`').to_string(),
            default: cells[2].trim_matches('`').to_string(),
            kind: cells[4].to_string(),
            expressions: cells[5].to_string(),
        });
    }
    out
}

fn flatten(specs: &[&'static PropertySpec]) -> Vec<(String, &'static PropertySpec)> {
    fn walk(prefix: &str, spec: &'static PropertySpec, out: &mut Vec<(String, &'static PropertySpec)>) {
        let name = format!("{prefix}{}", spec.name);
        out.push((name.clone(), spec));
        for child in spec.children {
            walk(&format!("{name}."), child, out);
        }
    }
    let mut out = Vec::new();
    for spec in specs {
        walk("", spec, &mut out);
    }
    out
}

#[test]
fn property_tables_match_the_implementation() {
    let tables = property_tables(&spec_text());
    for layer_type in LayerType::ALL {
        let rows = tables.get(layer_type.as_str()).unwrap_or_else(|| panic!("no property table for {layer_type}"));
        let specs = flatten(&layer_type.properties());
        for (name, spec) in &specs {
            let row =
                rows.iter().find(|r| r.name == *name).unwrap_or_else(|| panic!("{layer_type}.{name} isn't documented"));
            let default = if spec.default == "null" { "none" } else { spec.default };
            assert_eq!(row.default, default, "{layer_type}.{name}: default");
            assert_eq!(row.kind, spec.kind.as_str(), "{layer_type}.{name}: kind");
            assert_eq!(row.expressions, spec.expressions_label(), "{layer_type}.{name}: expressions");
        }
        for row in rows {
            assert!(
                specs.iter().any(|(name, _)| *name == row.name),
                "{layer_type}: `{}` is documented but doesn't exist",
                row.name
            );
        }
    }
}

#[test]
fn every_diagnostic_code_is_documented() {
    let text = spec_text();
    for kind in level_style::DiagnosticKind::ALL {
        assert!(text.contains(&format!("| `{}` |", kind.code())), "`{}` is missing from the error table", kind.code());
    }
}

#[test]
fn sample_feature_is_consistent() {
    let text = spec_text();
    let blocks = blocks(&text);
    let sample = sample(&blocks.iter().find(|b| b.info == "json sample-feature").unwrap().body);
    assert_eq!(sample.feature.property("class"), Some(Value::from("primary")));
    assert_eq!(Color::parse("#3366cc").unwrap().to_string(), "#3366cc");
    let _ = Palette::new();
}

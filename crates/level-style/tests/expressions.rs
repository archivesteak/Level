//! Expression semantics, table-driven: every operator and function, nulls and missing properties, coercions,
//! interpolation curves, colour interpolation, `match`/`step` edges, `localized_name` fallbacks, static types and
//! evaluation classes.

use std::collections::HashMap;

use level_style::{
    Color, EvalClass, EvalContext, Expression, GeometryType, ItemType, Palette, PaletteColor, PaletteUse,
    SimpleFeature, Style, Type, Value,
};

fn feature() -> SimpleFeature {
    SimpleFeature::new(GeometryType::Line)
        .with_id(7.0)
        .with("class", "primary")
        .with("rank", 3.0)
        .with("ele", 12.5)
        .with("zero", 0.0)
        .with("name", "Main")
        .with("name:en", "Main St")
        .with("name:latin", "Maine")
        .with("name:fr", "")
        .with("name:pt", "Principal")
        .with("num_str", " 42 ")
        .with("flag", true)
        .with("flag_num", 1.0)
        .with("nothing", Value::Null)
        .with("color", "#ff0000")
        .with("bad_color", "nope")
        .with("tags", vec!["a", "b"])
        .with("numbers", vec![1.0, 2.0, 3.0])
        .with("big", 1e300)
}

fn state() -> HashMap<String, Value<'static>> {
    HashMap::from([("hover".to_string(), Value::Bool(true)), ("count".to_string(), Value::Number(2.0))])
}

fn palette() -> Palette {
    [("land", Color::WHITE), ("water", Color::new(0.0, 0.0, 1.0, 1.0))].into_iter().collect()
}

/// Evaluates `source` at zoom 12 with the test feature, state and palette, and language `fr`.
fn eval(source: &str) -> Option<Value<'static>> {
    let expression =
        Expression::compile(source, Type::Value).unwrap_or_else(|e| panic!("`{source}` doesn't compile:\n{e}"));
    let (feature, state, palette) = (feature(), state(), palette());
    let cx = EvalContext::new(&palette).with_zoom(12.0).with_feature(&feature).with_state(&state).with_language("fr");
    expression.eval(&cx).map(Value::into_owned)
}

fn close(a: &Value<'_>, b: &Value<'_>) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => (x - y).abs() <= 1e-9 * x.abs().max(1.0),
        (Value::Color(x), Value::Color(y)) => x.to_array().iter().zip(y.to_array()).all(|(p, q)| (p - q).abs() < 1e-5),
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(p, q)| close(p, q)),
        _ => a == b,
    }
}

/// `(expression, expected)`: the expected value is itself an expression (evaluated the same way), or `FAIL` for a
/// runtime failure.
fn check(cases: &[(&str, &str)]) {
    let mut failures = Vec::new();
    for (source, expected) in cases {
        let actual = eval(source);
        let ok = match (*expected, &actual) {
            ("FAIL", None) => true,
            ("FAIL", Some(_)) | (_, None) => false,
            (expected, Some(actual)) => close(actual, &eval(expected).unwrap()),
        };
        if !ok {
            failures.push(format!("`{source}`: expected {expected}, got {actual:?}"));
        }
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}

#[test]
fn literals() {
    check(&[
        ("3", "3"),
        ("-1.5", "-1.5"),
        (".5", "0.5"),
        ("1e3", "1000"),
        ("2.5E-1", "0.25"),
        ("'single'", "\"single\""),
        ("\"double\"", "'double'"),
        (r"'it\'s'", "\"it's\""),
        (r"'tab\there'", "'tab' + '\\t' + 'here'"),
        (r"'\u{e9}é'", "'éé'"),
        ("true", "true"),
        ("false", "false"),
        ("#fff", "#ffffff"),
        ("#FF000080", "rgba(255, 0, 0, 0.50196)"),
        ("[1, 'a', true]", "[1, 'a', true]"),
        ("[]", "[]"),
        ("[[1], [2, 3]]", "[[1], [2, 3]]"),
    ]);
    assert_eq!(eval("null"), Some(Value::Null));
}

#[test]
fn data_access() {
    check(&[
        ("class", "'primary'"),
        ("rank", "3"),
        ("get('name:en')", "'Main St'"),
        ("get('rank')", "3"),
        ("has('rank')", "true"),
        ("has('nothing')", "true"),
        ("has('missing')", "false"),
        ("zoom", "12"),
        ("geometry_type()", "'line'"),
        ("feature_id()", "7"),
        ("state.hover", "true"),
        ("state('count')", "2"),
        ("@water", "#0000ff"),
        ("tags", "['a', 'b']"),
    ]);
    assert_eq!(eval("missing"), Some(Value::Null));
    assert_eq!(eval("nothing"), Some(Value::Null));
    assert_eq!(eval("state.missing"), Some(Value::Null));
    assert_eq!(eval("@nope"), None, "an unknown token fails at runtime (the style loader rejects it earlier)");
}

#[test]
fn without_a_feature_or_state() {
    let palette = Palette::new();
    let cx = EvalContext::new(&palette);
    for (source, expected) in [
        ("class", Some(Value::Null)),
        ("has('class')", Some(Value::Bool(false))),
        ("feature_id()", Some(Value::Null)),
        ("geometry_type()", Some(Value::Null)),
        ("localized_name()", Some(Value::Null)),
        ("state.hover", Some(Value::Null)),
        ("zoom", Some(Value::Number(0.0))),
        ("@land", None),
    ] {
        let e = Expression::compile(source, Type::Value).unwrap();
        assert_eq!(e.eval(&cx).map(Value::into_owned), expected, "{source}");
    }
}

#[test]
fn arithmetic() {
    check(&[
        ("1 + 2 * 3", "7"),
        ("(1 + 2) * 3", "9"),
        ("10 - 4 - 3", "3"),
        ("7 / 2", "3.5"),
        ("7 % 3", "1"),
        ("-7 % 3", "-1"),
        ("7.5 % 2", "1.5"),
        ("-rank", "-3"),
        ("--rank", "3"),
        ("rank * 2 + ele", "18.5"),
        ("rank + 1", "4"),
        ("1 / 0", "FAIL"),
        ("0 / 0", "FAIL"),
        ("5 % 0", "FAIL"),
        ("big * big", "FAIL"),
        ("missing + 1", "FAIL"),
        ("missing * 2", "FAIL"),
        ("-missing", "FAIL"),
        ("flag + 1", "FAIL"),
        ("class * 2", "FAIL"),
        ("tags + 1", "FAIL"),
    ]);
}

#[test]
fn concatenation() {
    check(&[
        ("'a' + 'b'", "'ab'"),
        ("name + ' ' + class", "'Main primary'"),
        ("name + 1", "'Main1'"),
        ("1 + name", "'1Main'"),
        ("'x' + 2.5", "'x2.5'"),
        ("'x' + true", "'xtrue'"),
        ("'x' + missing", "'x'"),
        ("'x' + #ff0000", "'x#ff0000'"),
        ("'x' + [1, 'a']", "\"x[1, 'a']\""),
        ("class + rank", "'primary3'"),
        ("rank + class", "'3primary'"),
        ("missing + missing", "FAIL"),
    ]);
}

#[test]
fn equality() {
    check(&[
        ("rank == 3", "true"),
        ("rank != 3", "false"),
        ("class == 'primary'", "true"),
        ("'primary' == class", "true"),
        ("class != 'primary'", "false"),
        ("rank == '3'", "false"),
        ("num_str == 42", "false"),
        ("missing == null", "true"),
        ("nothing == null", "true"),
        ("class == null", "false"),
        ("missing != null", "false"),
        ("flag == true", "true"),
        ("flag_num == true", "false"),
        ("tags == ['a', 'b']", "true"),
        ("tags == ['a']", "false"),
        ("@water == #0000ff", "true"),
        ("state.hover == true", "true"),
        ("geometry_type() == 'line'", "true"),
        ("feature_id() == 7", "true"),
        ("1 / 0 == 1", "FAIL"),
    ]);
}

#[test]
fn ordering() {
    check(&[
        ("rank < 4", "true"),
        ("rank <= 3", "true"),
        ("rank > 3", "false"),
        ("rank >= 3", "true"),
        ("ele < rank", "false"),
        ("'abc' < 'abd'", "true"),
        ("'b' > 'abc'", "true"),
        ("'Z' < 'a'", "true"),
        ("class >= 'primary'", "true"),
        ("missing < 1", "false"),
        ("missing >= 1", "false"),
        ("class < 1", "false"),
        ("rank < 'x'", "false"),
        ("flag < 1", "false"),
        ("!(missing < 1)", "true"),
    ]);
}

#[test]
fn membership() {
    check(&[
        ("class in ['primary', 'secondary']", "true"),
        ("class in ['motorway']", "false"),
        ("class not in ['motorway', 'trunk']", "true"),
        ("rank in [1, 2, 3]", "true"),
        ("rank in ['3']", "false"),
        ("missing in ['a']", "false"),
        ("missing in [null]", "true"),
        ("missing not in ['a']", "true"),
        ("flag in [true]", "true"),
        ("class in ['a', 1, true, 'primary']", "true"),
        ("class in ['a', 'b', 'c', 'd', 'e', 'f', 'g', 'h', 'i', 'primary', 'z']", "true"),
        ("class in ['a', 'b', 'c', 'd', 'e', 'f', 'g', 'h', 'i', 'j', 'z']", "false"),
        ("'a' in tags", "true"),
        ("'c' in tags", "false"),
        ("2 in numbers", "true"),
        ("'a' in missing", "FAIL"),
        ("#0000ff in [@water]", "true"),
        ("[1] in [[1], [2]]", "true"),
    ]);
}

#[test]
fn logic() {
    check(&[
        ("true && false", "false"),
        ("true || false", "true"),
        ("!true", "false"),
        ("!missing", "true"),
        ("missing && true", "false"),
        ("missing || true", "true"),
        ("state.missing || state.hover", "true"),
        ("flag && rank == 3", "true"),
        ("false && 1 / 0 == 1", "false"),
        ("true || 1 / 0 == 1", "true"),
        ("true && 1 / 0 == 1", "FAIL"),
        ("flag_num && true", "FAIL"),
        ("!rank", "FAIL"),
        ("class == 'primary' && rank < 5 || false", "true"),
    ]);
}

#[test]
fn conditional_and_coalescing() {
    check(&[
        ("rank > 2 ? 'major' : 'minor'", "'major'"),
        ("rank > 5 ? 'major' : 'minor'", "'minor'"),
        ("missing ? 1 : 2", "2"),
        ("state.hover ? @water : @land", "#0000ff"),
        ("state.selected ? 1 : 0", "0"),
        ("rank ? 1 : 2", "FAIL"),
        ("rank > 1 ? rank > 2 ? 'a' : 'b' : 'c'", "'a'"),
        ("missing ?? 5", "5"),
        ("nothing ?? 5", "5"),
        ("rank ?? 5", "3"),
        ("1 / 0 ?? -1", "-1"),
        ("to_number('x') ?? missing ?? 9", "9"),
        ("missing ?? missing", "null"),
        ("zero ?? 1", "0"),
        ("get('name:fr') ?? 'x'", "''"),
        ("coalesce(missing, nothing, class)", "'primary'"),
        ("coalesce(1 / 0, rank)", "3"),
        ("coalesce(missing)", "null"),
        ("coalesce(get('name:fr'), name)", "''"),
    ]);
}

#[test]
fn match_edges() {
    check(&[
        ("match(class, 'primary' => 1, _ => 0)", "1"),
        ("match(class, 'x' => 1, _ => 0)", "0"),
        ("match(class, ['a', 'primary'] => 2, 'b' => 3, _ => 0)", "2"),
        ("match(rank, 1 => 'a', 3 => 'c', _ => 'z')", "'c'"),
        ("match(rank, -1 => 'neg', _ => 'z')", "'z'"),
        ("match(flag, true => 'yes', false => 'no', _ => '?')", "'yes'"),
        ("match(missing, 'a' => 1, _ => 0)", "0"),
        ("match(rank, 'a' => 1, _ => 0)", "0"),
        ("match(class, 'primary' => @water, _ => @land)", "#0000ff"),
        (
            "match(class, 'a' => 1, 'b' => 2, 'c' => 3, 'd' => 4, 'e' => 5, 'f' => 6, 'g' => 7, 'h' => 8, 'primary' => 9, _ => 0)",
            "9",
        ),
        (
            "match(class, 'a' => 1, 'b' => 2, 'c' => 3, 'd' => 4, 'e' => 5, 'f' => 6, 'g' => 7, 'h' => 8, 'i' => 9, _ => 0)",
            "0",
        ),
        ("match(1 / 0, 1 => 'a', _ => 'b')", "FAIL"),
        ("match(class, 'primary' => 1 / 0, _ => 0)", "FAIL"),
    ]);
}

#[test]
fn step_edges() {
    check(&[
        ("step(zoom, 'a', 10 => 'b', 14 => 'c')", "'b'"),
        ("step(9, 'a', 10 => 'b', 14 => 'c')", "'a'"),
        ("step(10, 'a', 10 => 'b', 14 => 'c')", "'b'"),
        ("step(13.999, 'a', 10 => 'b', 14 => 'c')", "'b'"),
        ("step(14, 'a', 10 => 'b', 14 => 'c')", "'c'"),
        ("step(100, 'a', 10 => 'b', 14 => 'c')", "'c'"),
        ("step(-5, 1, 0 => 2)", "1"),
        ("step(rank, 1, 3 => 2)", "2"),
        ("step(missing, 1, 3 => 2)", "FAIL"),
        ("step(zoom, @land, 12 => @water)", "#0000ff"),
        ("step(zoom, [1, 2], 12 => [3, 4])", "[3, 4]"),
    ]);
}

#[test]
fn interpolation_curves() {
    check(&[
        ("interpolate(linear, zoom, 10 => 0, 14 => 100)", "50"),
        ("interpolate(linear, 10, 10 => 0, 14 => 100)", "0"),
        ("interpolate(linear, 14, 10 => 0, 14 => 100)", "100"),
        ("interpolate(linear, 2, 10 => 0, 14 => 100)", "0"),
        ("interpolate(linear, 99, 10 => 0, 14 => 100)", "100"),
        ("interpolate(linear, 11, 10 => 0, 12 => 10, 14 => 30)", "5"),
        ("interpolate(linear, 13, 10 => 0, 12 => 10, 14 => 30)", "20"),
        ("interpolate(linear, 5, 10 => 7)", "7"),
        ("interpolate(linear, 50, 10 => 7)", "7"),
        // (2^2 − 1) / (2^4 − 1) = 0.2
        ("interpolate(exp(2), 14, 12 => 0, 16 => 150)", "30"),
        // (1.5^1 − 1) / (1.5^4 − 1) = 0.5 / 4.0625
        ("interpolate(exp(1.5), 13, 12 => 0, 16 => 4.0625)", "0.5"),
        // Bases below 1 grow faster at the start: (0.5^1 − 1) / (0.5^2 − 1) = 2/3
        ("interpolate(exp(0.5), 1, 0 => 0, 2 => 3)", "2"),
        ("interpolate(exp(1), 13, 12 => 0, 16 => 4)", "1"),
        // CSS ease-in-out is symmetric; CSS `ease` at 50% is 0.8024033877…
        ("interpolate(bezier(0.42, 0, 0.58, 1), 14, 12 => 0, 16 => 100)", "50"),
        ("interpolate(bezier(0.25, 0.1, 0.25, 1), 0.5, 0 => 0, 1 => 1)", "0.8024033877399112"),
        ("interpolate(bezier(0, 0, 1, 1), 0.3, 0 => 0, 1 => 1)", "0.3"),
        ("interpolate(linear, rank, 0 => 0, 10 => 100)", "30"),
        ("interpolate(linear, zoom, 10 => rank, 14 => rank * 3)", "6"),
        ("interpolate(linear, missing, 0 => 0, 10 => 100)", "FAIL"),
        ("interpolate(linear, class, 0 => 0, 10 => 100)", "FAIL"),
        ("interpolate(linear, zoom, 10 => missing, 14 => 1)", "FAIL"),
    ]);
}

#[test]
fn colour_and_array_interpolation() {
    check(&[
        // sRGB, channel by channel, not premultiplied.
        ("interpolate(linear, zoom, 10 => #000000, 14 => #ffffff)", "rgb(127.5, 127.5, 127.5)"),
        ("interpolate(linear, zoom, 10 => #ff000000, 14 => #0000ffff)", "rgba(127.5, 0, 127.5, 0.5)"),
        ("interpolate(linear, zoom, 10 => @land, 14 => @water)", "rgb(127.5, 127.5, 255)"),
        ("interpolate(exp(2), 14, 12 => #000000, 16 => #ffffff)", "rgb(51, 51, 51)"),
        ("interpolate(linear, zoom, 10 => [0, 0], 14 => [4, 2])", "[2, 1]"),
        ("interpolate(linear, zoom, 10 => [0, 0, 0], 14 => [4, 2, 8])", "[2, 1, 4]"),
        ("interpolate(linear, zoom, 10 => numbers, 14 => [3, 2, 1])", "[2, 2, 2]"),
        ("interpolate(linear, zoom, 10 => tags, 14 => [3, 2])", "FAIL"),
        ("interpolate(linear, zoom, 10 => get('color'), 14 => #0000ff)", "rgb(127.5, 0, 127.5)"),
    ]);
}

#[test]
fn maths() {
    check(&[
        ("min(3, 1, 2)", "1"),
        ("max(3, 1, 2)", "3"),
        ("min(rank)", "3"),
        ("abs(-2.5)", "2.5"),
        ("round(2.5)", "3"),
        ("round(-2.5)", "-3"),
        ("round(2.4)", "2"),
        ("floor(-1.5)", "-2"),
        ("ceil(-1.5)", "-1"),
        ("sqrt(16)", "4"),
        ("sqrt(-1)", "FAIL"),
        ("pow(2, 10)", "1024"),
        ("pow(-8, 1 / 3)", "FAIL"),
        ("pow(10, 400)", "FAIL"),
        ("clamp(15, 0, 10)", "10"),
        ("clamp(-5, 0, 10)", "0"),
        ("clamp(5, 0, 10)", "5"),
        ("clamp(5, 10, 0)", "0"),
        ("ln(1)", "0"),
        ("ln(0)", "FAIL"),
        ("log2(8)", "3"),
        ("log2(-1)", "FAIL"),
        ("max(rank, missing)", "FAIL"),
    ]);
}

#[test]
fn strings() {
    check(&[
        ("upper('straße')", "'STRASSE'"),
        ("lower('ÉTÉ')", "'été'"),
        ("upper(rank)", "'3'"),
        ("upper(missing)", "FAIL"),
        ("concat('a', 1, true, missing, #ff0000)", "'a1true#ff0000'"),
        ("concat(tags)", "\"['a', 'b']\""),
        ("to_string(null)", "''"),
        ("to_string(3)", "'3'"),
        ("to_string(-0)", "'0'"),
        ("to_string(2.50)", "'2.5'"),
        ("to_string(1e21)", "'1000000000000000000000'"),
        ("to_string(0.1)", "'0.1'"),
        ("to_string(true)", "'true'"),
        ("to_string(#ff880080)", "'#ff880080'"),
        ("to_string(#ff8800)", "'#ff8800'"),
        ("to_string(numbers)", "'[1, 2, 3]'"),
        ("to_number(num_str)", "42"),
        ("to_number('1e3')", "1000"),
        ("to_number(' -2.5 ')", "-2.5"),
        ("to_number(true)", "1"),
        ("to_number(false)", "0"),
        ("to_number(rank)", "3"),
        ("to_number('abc')", "FAIL"),
        ("to_number('inf')", "FAIL"),
        ("to_number('NaN')", "FAIL"),
        ("to_number('')", "FAIL"),
        ("to_number(missing)", "FAIL"),
        ("length('héllo')", "5"),
        ("length('')", "0"),
        ("length(tags)", "2"),
        ("length(rank)", "FAIL"),
        ("length(missing)", "FAIL"),
    ]);
}

#[test]
fn colours() {
    check(&[
        ("rgb(255, 136, 0)", "#ff8800"),
        ("rgb(100%, 0%, 50%)", "rgb(255, 0, 127.5)"),
        ("rgb(300, -5, 0)", "#ff0000"),
        ("rgba(0, 0, 0, 0.5)", "rgba(0, 0, 0, 0.5)"),
        ("rgba(0, 0, 0, 50%)", "rgba(0, 0, 0, 0.5)"),
        ("rgba(0, 0, 0, 7)", "#000000"),
        ("hsl(0, 100%, 50%)", "#ff0000"),
        ("hsl(120, 100, 25)", "rgb(0, 127.5, 0)"),
        ("hsl(210, 50%, 40%)", "rgb(51, 102, 153)"),
        ("hsl(-150, 50%, 40%)", "rgb(51, 102, 153)"),
        ("hsla(210, 50%, 40%, 25%)", "rgba(51, 102, 153, 0.25)"),
        ("rgb(rank * 85, 0, 0)", "rgb(255, 0, 0)"),
        ("rgb(missing, 0, 0)", "FAIL"),
        ("mix(#000000, #ffffff, 0.25)", "rgb(63.75, 63.75, 63.75)"),
        ("mix(#000000, #ffffff, 5)", "#ffffff"),
        ("mix(@land, @water, 0.5)", "rgb(127.5, 127.5, 255)"),
        ("mix(get('color'), #0000ff, 0.5)", "rgb(127.5, 0, 127.5)"),
        ("mix(get('bad_color'), #0000ff, 0.5)", "FAIL"),
        ("alpha(@water, 0.5)", "rgba(0, 0, 255, 0.5)"),
        ("alpha(#ff000080, 1)", "#ff0000"),
        ("alpha('#ff0000', 0.5)", "rgba(255, 0, 0, 0.5)"),
    ]);
}

#[test]
fn localized_name_fallbacks() {
    let palette = Palette::new();
    let name = |feature: &SimpleFeature, language: Option<&str>| {
        let e = Expression::compile("localized_name()", Type::Value).unwrap();
        let mut cx = EvalContext::new(&palette).with_feature(feature);
        if let Some(language) = language {
            cx = cx.with_language(language);
        }
        e.eval(&cx).map(Value::into_owned)
    };
    let full = SimpleFeature::new(GeometryType::Point)
        .with("name", "Wien")
        .with("name:latin", "Wien (latin)")
        .with("name:en", "Vienna")
        .with("name:de", "Wien (de)")
        .with("name:pt", "Viena")
        .with("name:pt-BR", "Viena (BR)")
        .with("name:fr", "");
    let cases: [(Option<&str>, &str); 9] = [
        (Some("de"), "Wien (de)"),
        (Some("pt-BR"), "Viena (BR)"),
        (Some("pt-PT"), "Viena"),
        (Some("pt_AO"), "Viena"),
        (Some("fr"), "Vienna"),
        (Some("xx"), "Vienna"),
        (Some(""), "Vienna"),
        (None, "Vienna"),
        (Some("en"), "Vienna"),
    ];
    for (language, expected) in cases {
        assert_eq!(name(&full, language), Some(Value::from(expected).into_owned()), "{language:?}");
    }
    let latin_only = SimpleFeature::new(GeometryType::Point).with("name", "Москва").with("name:latin", "Moskva");
    assert_eq!(name(&latin_only, Some("fr")), Some(Value::from("Moskva").into_owned()));
    let plain = SimpleFeature::new(GeometryType::Point).with("name", "Portland");
    assert_eq!(name(&plain, Some("de")), Some(Value::from("Portland").into_owned()));
    let none = SimpleFeature::new(GeometryType::Point).with("ref", "A1");
    assert_eq!(name(&none, Some("de")), Some(Value::Null));
    let long_tag = "x".repeat(100);
    assert_eq!(name(&full, Some(&long_tag)), Some(Value::from("Vienna").into_owned()), "long tags don't break");
}

#[test]
fn static_types() {
    let ty = |source: &str| Expression::compile(source, Type::Value).unwrap().result_type();
    assert_eq!(ty("1 + 2"), Type::Number);
    assert_eq!(ty("rank + 1"), Type::Value);
    assert_eq!(ty("'a' + rank"), Type::String);
    assert_eq!(ty("rank < 3"), Type::Bool);
    assert_eq!(ty("@water"), Type::Color);
    assert_eq!(ty("class"), Type::Value);
    assert_eq!(ty("[1, 2]"), Type::Array { item: ItemType::Number, len: Some(2) });
    assert_eq!(ty("[1, 'a']"), Type::Array { item: ItemType::Value, len: Some(2) });
    assert_eq!(ty("rank > 1 ? 'a' : 'b'"), Type::String);
    assert_eq!(ty("rank > 1 ? 'a' : class"), Type::Value);
    assert_eq!(ty("match(class, 'a' => 1, _ => 2)"), Type::Number);
    assert_eq!(ty("interpolate(linear, zoom, 1 => #000, 2 => #fff)"), Type::Color);
    assert_eq!(ty("interpolate(linear, zoom, 1 => [0, 1], 2 => [1, 2])"), Type::number_array(None));
    assert_eq!(ty("step(zoom, 'a', 1 => 'b')"), Type::String);
    assert_eq!(ty("localized_name()"), Type::Value);
    assert_eq!(ty("geometry_type()"), Type::String);
    assert_eq!(ty("to_string(rank)"), Type::String);
    assert_eq!(ty("length(class)"), Type::Number);
    assert_eq!(ty("mix(@land, #fff, 0.5)"), Type::Color);
    assert_eq!(ty("coalesce(missing, 1)"), Type::Value);
    assert_eq!(ty("coalesce(1, 2)"), Type::Number);
    assert_eq!(ty("missing ?? 'x'"), Type::Value);
    assert_eq!(Type::number_array(Some(2)).to_string(), "Array<Number, 2>");
}

#[test]
fn expected_types_are_checked() {
    let ok = |source: &str, ty: Type| assert!(Expression::compile(source, ty).is_ok(), "`{source}` as {ty}");
    let bad = |source: &str, ty: Type, needle: &str| {
        let error = Expression::compile(source, ty).expect_err(source);
        assert!(error.to_string().contains(needle), "`{source}` as {ty}:\n{error}");
    };
    ok("rank", Type::Number);
    ok("rank", Type::String);
    ok("rank", Type::Bool);
    ok("rank", Type::Color);
    ok("'#fff'", Type::Color);
    ok("[1, 2]", Type::number_array(Some(2)));
    ok("get('offset')", Type::number_array(Some(2)));
    bad("'a'", Type::Number, "expected a Number, found a String");
    bad("'4'", Type::Number, "write 4, without quotes");
    bad("1 + 2", Type::String, "convert it with to_string");
    bad("rank < 1", Type::Number, "expected a Number, found a Bool");
    bad("[1, 2, 3]", Type::number_array(Some(2)), "expected an Array<Number, 2>, found an Array<Number, 3>");
    bad("#fff", Type::Number, "found a Color");
}

#[test]
fn evaluation_classes() {
    let cases: &[(&str, EvalClass, bool, bool)] = &[
        ("1 + 2", EvalClass::CONSTANT, false, false),
        ("@land", EvalClass::CONSTANT, true, false),
        ("mix(@land, @water, 0.5)", EvalClass::CONSTANT, true, false),
        ("zoom * 2", EvalClass::ZOOM, false, false),
        ("interpolate(linear, zoom, 1 => @land, 5 => @water)", EvalClass::ZOOM, true, false),
        ("rank", EvalClass::FEATURE, false, false),
        ("get('x') ?? 1", EvalClass::FEATURE, false, false),
        ("has('x')", EvalClass::FEATURE, false, false),
        ("geometry_type() == 'point'", EvalClass::FEATURE, false, false),
        ("feature_id()", EvalClass::FEATURE, false, false),
        ("localized_name()", EvalClass::FEATURE, false, true),
        ("interpolate(linear, zoom, 1 => rank, 5 => 2)", EvalClass::ZOOM_AND_FEATURE, false, false),
        ("state.hover ? 1 : 0", EvalClass::STATE, false, false),
        ("state('x') ?? zoom", EvalClass::STATE | EvalClass::ZOOM, false, false),
        ("state.hover ? rank : zoom", EvalClass::ALL, false, false),
        ("state.hover ? @land : @water", EvalClass::STATE, true, false),
        // Folding removes dependencies that can't matter.
        ("false && rank == 1", EvalClass::CONSTANT, false, false),
        ("interpolate(linear, 5, 1 => 1, 10 => 2)", EvalClass::CONSTANT, false, false),
    ];
    for (source, class, palette, language) in cases {
        let e = Expression::compile(source, Type::Value).unwrap();
        assert_eq!((e.class(), e.uses_palette(), e.uses_language()), (*class, *palette, *language), "{source}");
    }
}

#[test]
fn palette_tokens_chosen_as_a_whole() {
    use PaletteColor::{Color as C, Token};
    let red = Color::new(1.0, 0.0, 0.0, 1.0);
    let grey = Color::new(0.5, 0.5, 0.5, 1.0);
    let cases: &[(&str, PaletteUse, Option<PaletteColor>)] = &[
        ("#ff0000", PaletteUse::None, Some(C(red))),
        ("color", PaletteUse::None, Some(C(red))),
        ("bad_color", PaletteUse::None, None),
        ("@water", PaletteUse::Select, Some(Token(1))),
        ("@nope", PaletteUse::Select, None),
        ("class == 'primary' ? @water : @land", PaletteUse::Select, Some(Token(1))),
        ("match(class, 'primary' => @land, _ => #000000)", PaletteUse::Select, Some(Token(0))),
        ("match(class, 'other' => @land, _ => #ff0000)", PaletteUse::Select, Some(C(red))),
        ("step(rank, @land, 2 => @water)", PaletteUse::Select, Some(Token(1))),
        ("state.hover ? @land : @water", PaletteUse::Select, Some(Token(0))),
        ("nothing ?? @water", PaletteUse::Select, Some(Token(1))),
        ("color ?? @water", PaletteUse::Select, Some(C(red))),
        // `??` takes the first non-null value, even when it isn't a colour.
        ("bad_color ?? @water", PaletteUse::Select, None),
        ("mix(@land, #000000, 0.5)", PaletteUse::Compute, Some(C(grey))),
        ("rank > 2 ? alpha(@water, 0.5) : @land", PaletteUse::Compute, Some(C(Color::new(0.0, 0.0, 1.0, 0.5)))),
        ("interpolate(linear, rank, 1 => @land, 5 => #000000)", PaletteUse::Compute, Some(C(grey))),
    ];
    let (feature, state, palette) = (feature(), state(), palette());
    let cx = EvalContext::new(&palette).with_zoom(12.0).with_feature(&feature).with_state(&state);
    for (source, palette_use, expected) in cases {
        let e = Expression::compile(source, Type::Color).unwrap_or_else(|e| panic!("`{source}`:\n{e}"));
        assert_eq!(e.palette_use(), *palette_use, "{source}");
        let got = e.eval_palette_color(&cx);
        assert_eq!(got, *expected, "{source}");
        assert_eq!(got.map(|c| c.resolve(&palette)), e.eval_color(&cx), "{source}: resolves like eval_color");
    }
}

#[test]
fn constant_folding() {
    for source in [
        "1 + 2 * 3",
        "'a' + 'b'",
        "upper('x')",
        "rgb(255, 0, 0)",
        "interpolate(linear, 5, 0 => 0, 10 => 1)",
        "match('a', 'a' => 1, _ => 2)",
        "step(3, 'x', 2 => 'y')",
        "[1, 2 + 3]",
        "false && rank == 1",
        "true || rank",
    ] {
        let e = Expression::compile(source, Type::Value).unwrap();
        assert!(e.constant_value().is_some(), "`{source}` should fold to a constant");
    }
    for source in ["@land", "rank + 1", "zoom", "1 / 0"] {
        let e = Expression::compile(source, Type::Value).unwrap();
        assert!(e.constant_value().is_none(), "`{source}` isn't constant");
    }
}

#[test]
fn feature_keys_are_reported() {
    let e = Expression::compile(
        "class in ['a'] && has('name:de') && get('ref') != null ? localized_name() : state.x",
        Type::Value,
    )
    .unwrap();
    let mut keys = Vec::new();
    e.for_each_property_key(|k| keys.push(k.to_string()));
    keys.sort();
    keys.dedup();
    assert_eq!(keys, ["class", "name", "name:de", "name:en", "name:latin", "ref"]);
}

#[test]
fn typed_evaluation_helpers() {
    let (feature, palette) = (feature(), palette());
    let cx = EvalContext::new(&palette).with_zoom(12.0).with_feature(&feature);
    let number = Expression::compile("rank * zoom", Type::Number).unwrap();
    assert_eq!(number.eval_number(&cx), Some(36.0));
    let text = Expression::compile("class", Type::String).unwrap();
    assert_eq!(text.eval_str(&cx).as_deref(), Some("primary"));
    assert!(matches!(text.eval_str(&cx), Some(std::borrow::Cow::Borrowed(_))), "strings are borrowed from the feature");
    let from_number = Expression::compile("rank", Type::String).unwrap();
    assert_eq!(from_number.eval_str(&cx).as_deref(), Some("3"));
    let missing = Expression::compile("missing", Type::String).unwrap();
    assert_eq!(missing.eval_str(&cx), None);
    let color = Expression::compile("get('color')", Type::Color).unwrap();
    assert_eq!(color.eval_color(&cx), Some(Color::new(1.0, 0.0, 0.0, 1.0)));
    let bad = Expression::compile("get('bad_color')", Type::Color).unwrap();
    assert_eq!(bad.eval_color(&cx), None);
    let flag = Expression::compile("state.hover", Type::Bool).unwrap();
    assert_eq!(flag.eval_bool(&cx), Some(false), "no state: null counts as false");
    assert_eq!(flag.to_string(), "state.hover");
    assert_eq!(flag, Expression::compile("state . hover", Type::Bool).unwrap(), "equal trees are equal");
}

#[test]
fn property_coercion_fallback_and_clamping() {
    let style = Style::from_jsonc(
        r#"{ "version": 1, "sources": { "s": { "type": "geojson", "data": "x" } }, "layers": [
            { "id": "l", "type": "line", "source": "s",
              "width": "w * 2", "opacity": "o", "color": "get('c')",
              "dasharray": "zoom > 10 ? [2, -1] : [1, 1]" },
            { "id": "t", "type": "symbol", "source": "s", "text": "label", "text_size": "size" }
        ] }"#,
    )
    .unwrap();
    let level_style::LayerKind::Line(line) = &style.layer("l").unwrap().kind else { panic!() };
    let level_style::LayerKind::Symbol(symbol) = &style.layer("t").unwrap().kind else { panic!() };
    let palette = Palette::new();
    let with = |f: &SimpleFeature, run: &dyn Fn(&EvalContext<'_>)| {
        run(&EvalContext::new(&palette).with_zoom(12.0).with_feature(f));
    };
    let good = SimpleFeature::new(GeometryType::Line)
        .with("w", 3.0)
        .with("o", 7.0)
        .with("c", "#00ff00")
        .with("label", 12.0)
        .with("size", -4.0);
    with(&good, &|cx| {
        assert_eq!(line.paint.width.eval(cx), 6.0);
        assert_eq!(line.paint.opacity.eval(cx), 1.0, "clamped to 0–1");
        assert_eq!(line.paint.color.eval(cx), Color::new(0.0, 1.0, 0.0, 1.0), "colour strings from data parse");
        assert_eq!(line.paint.dasharray.as_ref().unwrap().eval(cx), vec![2.0, 0.0], "clamped to ≥ 0");
        assert_eq!(symbol.layout.text.as_ref().unwrap().eval(cx), "12", "numbers become text");
        assert_eq!(symbol.layout.text_size.eval(cx), 0.0, "clamped to ≥ 0");
    });
    let bad = SimpleFeature::new(GeometryType::Line).with("w", "wide").with("c", "red").with("label", true);
    with(&bad, &|cx| {
        assert_eq!(line.paint.width.eval(cx), 1.0, "falls back to the default");
        assert_eq!(line.paint.opacity.eval(cx), 1.0);
        assert_eq!(line.paint.color.eval(cx), Color::BLACK);
        assert_eq!(symbol.layout.text.as_ref().unwrap().eval(cx), "true");
        assert_eq!(symbol.layout.text_size.eval(cx), 16.0);
    });
    let empty = SimpleFeature::new(GeometryType::Line);
    with(&empty, &|cx| assert_eq!(symbol.layout.text.as_ref().unwrap().eval(cx), "", "a missing label is empty"));
}

#[test]
fn long_expressions_and_nesting() {
    let many = (0..200).map(|i| format!("{i}")).collect::<Vec<_>>().join(" + ");
    assert_eq!(eval(&many), Some(Value::Number(19900.0)));
    let chain = (0..100).map(|_| "missing").collect::<Vec<_>>().join(" ?? ") + " ?? 1";
    assert!(
        Expression::compile(&chain, Type::Value).is_err(),
        "right-associative chains count towards the depth limit"
    );
    let nested = format!("{}1{}", "(".repeat(60), ")".repeat(60));
    assert_eq!(eval(&nested), Some(Value::Number(1.0)));
}

#[test]
fn filters_read_each_property_once() {
    use std::cell::Cell;
    struct Counting<'a>(&'a SimpleFeature, Cell<usize>);
    impl level_style::FeatureAccess for Counting<'_> {
        fn property(&self, key: &str) -> Option<Value<'_>> {
            self.1.set(self.1.get() + 1);
            self.0.property(key)
        }
        fn id(&self) -> Option<Value<'_>> {
            self.0.id()
        }
        fn geometry_type(&self) -> GeometryType {
            self.0.geometry_type
        }
    }
    let palette = Palette::new();
    let feature =
        SimpleFeature::new(GeometryType::Line).with("class", "primary").with("brunnel", "bridge").with("rank", 2.0);
    for (source, result, reads) in [
        ("class in ['primary', 'secondary', 'tertiary'] && brunnel != 'tunnel'", true, 2),
        ("class in ['motorway'] && brunnel != 'tunnel'", false, 1),
        ("match(class, ['motorway', 'trunk'] => true, ['primary', 'secondary'] => rank < 5, _ => false)", true, 2),
        ("zoom >= 12 || rank <= 3", true, 1),
        ("class == 'primary'", true, 1),
    ] {
        let expression = Expression::compile(source, Type::Bool).unwrap();
        let counting = Counting(&feature, Cell::new(0));
        let cx = EvalContext::new(&palette).with_zoom(10.0).with_feature(&counting);
        assert_eq!(expression.eval_bool(&cx), Some(result), "{source}");
        assert_eq!(counting.1.get(), reads, "{source}");
    }
}

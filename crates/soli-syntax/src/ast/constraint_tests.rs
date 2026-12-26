use super::*;
use crate::ast::{StmtKind, TypeKind};
use crate::lexer::Scanner;
use crate::parser::{contract_schema, Parser};

type Checked = Result<(), Box<dyn std::error::Error>>;

/// The declared fields of a struct whose body is `fields`.
fn fields_of(fields: &str) -> Result<Vec<crate::ast::FieldDecl>, String> {
    let source = format!("struct Order\n{fields}\nend");
    let tokens = Scanner::new(&source)
        .scan_tokens()
        .map_err(|e| e.to_string())?;
    let program = Parser::new(tokens).parse().map_err(|e| e.to_string())?;
    match &program.statements[0].kind {
        StmtKind::Class(class) => Ok(class.fields.clone()),
        other => Err(format!("not a struct: {other:?}")),
    }
}

fn type_of(ty: &str) -> Result<TypeAnnotation, String> {
    let field = fields_of(&format!("  value: {ty}"))?.remove(0);
    field.type_annotation.ok_or_else(|| "no type".into())
}

fn constraint_of(ty: &str) -> Result<Constraint, String> {
    match type_of(ty)?.kind {
        TypeKind::Constrained(constrained) => Ok(constrained.constraint),
        other => Err(format!("not constrained: {other:?}")),
    }
}

fn error_of(fields: &str) -> String {
    match fields_of(fields) {
        Ok(_) => "accepted".into(),
        Err(message) => message,
    }
}

#[test]
fn a_type_is_printed_as_it_is_read() -> Checked {
    for (written, printed) in [
        ("Int(1..12)", "Int(1..12)"),
        ("Int(-5..5)", "Int(-5..5)"),
        ("Int(min: 1, max: 12)", "Int(1..12)"),
        ("Int(0...10)", "Int(0...10)"),
        ("Int(max: 3)", "Int(max: 3)"),
        ("Int(one_of: [10, 20,])", "Int(one_of: [10, 20])"),
        ("Float(0..1)", "Float(0..1)"),
        ("Float(-0.5...1.0)", "Float(-0.5...1.0)"),
        (
            "Float(min: 100000000000000000000.0)",
            "Float(min: 100000000000000000000.0)",
        ),
        ("String(max_length: 80)?", "String(max_length: 80)?"),
        (r#"String(format: "^\\d$")"#, r#"String(format: r"^\d$")"#),
        (r#"String(format: r"^\d$")"#, r#"String(format: r"^\d$")"#),
        (
            r#"String(one_of: ["a", "é\n\"\\"])"#,
            r#"String(one_of: ["a", "é\n\"\\"])"#,
        ),
        (
            r#"String(one_of: ["\u{23}{x}"])"#,
            r#"String(one_of: ["\u{23}{x}"])"#,
        ),
        (
            "Array<Int(1..12)>(min_length: 1)",
            "Int(1..12)[](min_length: 1)",
        ),
        ("Array(max_length: 2)", "Array(max_length: 2)"),
        ("Hash<String, Int(min: 0)>?", "Hash<String, Int(min: 0)>?"),
    ] {
        let ty = type_of(written)?;
        assert_eq!(ty.to_string(), printed, "{written}");
        assert_eq!(type_of(printed)?.to_string(), printed, "{written}");
    }
    Ok(())
}

#[test]
fn a_constraint_no_value_could_meet_is_refused() {
    for (field, message) in [
        ("a: Int(12..1)", "no number is (12..1)"),
        ("a: Int(1...1)", "no number is (1...1)"),
        ("a: Float(min: 2, max: 1.5)", "no number is (2..1.5)"),
        (
            "a: String(min_length: 3, max_length: 2)",
            "min_length 3 is over max_length 2",
        ),
        (
            "a: Int(1..3, one_of: [2, 4])",
            "4 is in one_of but must be between 1 and 3",
        ),
        (
            "a: String(max_length: 2, one_of: [\"abc\"])",
            "\"abc\" is in one_of but must have at most 2 characters",
        ),
        ("a: Int(one_of: [])", "`one_of` needs a value"),
    ] {
        let error = error_of(field);
        assert!(error.contains(message), "{field}: {error}");
    }
    assert!(fields_of("a: Int(3..3)").is_ok());
    assert!(fields_of("a: String(min_length: 3, max_length: 3)").is_ok());
}

#[test]
fn a_constraint_that_does_not_fit_its_type_is_refused() {
    for (field, message) in [
        ("a: Int(1.5..2)", "expected a whole number"),
        ("a: Float(\"1\"..2)", "expected a number"),
        ("a: Int(1)", "expected a range such as `1..12`"),
        (
            "a: Int(max_length: 2)",
            "unknown constraint `max_length`: expected min, max, one_of",
        ),
        (
            "a: String(1..80)",
            "expected a named constraint: min_length, max_length, one_of, format",
        ),
        ("a: String(min: 1)", "unknown constraint `min`"),
        (
            "a: String(one_of: [1])",
            "expected a text without interpolation",
        ),
        (
            "a: String(format: \"#{b}\")",
            "expected a text without interpolation",
        ),
        ("a: String(max_length: -1)", "expected a length"),
        (
            "a: Array<Int>(one_of: [1])",
            "unknown constraint `one_of`: expected min_length, max_length",
        ),
        ("a: Int(min: 1, min: 2)", "`min` is given twice"),
        ("a: Int(1..2, max: 3)", "`max` is given twice"),
        ("a: Int(max: 3, 1..2)", "the bounds are given twice"),
        (
            "a: Int?(1..2)",
            "the constraint goes before the `?`: `Int(…)?`",
        ),
        ("a: Bool(one_of: [true])", "Bool takes no constraint"),
        ("a: Hash<String, Int>(max_length: 2)", "takes no constraint"),
        ("a: Line(1..2)", "Line takes no constraint"),
    ] {
        let error = error_of(field);
        assert!(error.contains(message), "{field}: {error}");
    }
}

#[test]
fn a_constraint_is_read_in_a_struct_only() {
    for source in [
        "let a: Int(1..2) = 1",
        "class Order\n  a: Int(1..2)\nend",
        "def f(a: Int(1..2))\n  a\nend",
        "struct Order\n  a: Int = (fn(b: Int(1..2)) { b })(1)\nend",
    ] {
        let parsed = Scanner::new(source)
            .scan_tokens()
            .map(|tokens| Parser::new(tokens).parse().is_ok());
        assert!(matches!(parsed, Ok(false)), "{source}");
    }
}

#[test]
fn a_literal_default_meets_the_constraint() {
    for (field, message) in [
        (
            "a: Int(1..12) = 13",
            "the default of a must be between 1 and 12",
        ),
        ("a: Int(min: 0) = -1", "the default of a must be at least 0"),
        (
            "a: Float(max: 1)? = 1.5",
            "the default of a must be at most 1",
        ),
        (
            "a: Float(min: 0) = -0.5",
            "the default of a must be at least 0",
        ),
        (
            "a: String(one_of: [\"b\"]) = \"c\"",
            "the default of a must be one of \"b\"",
        ),
        (
            "a: Array<Int>(min_length: 1) = []",
            "the default of a must have at least 1 item",
        ),
    ] {
        let error = error_of(field);
        assert!(error.contains(message), "{field}: {error}");
    }
    for field in [
        "a: Int(1..12) = 12",
        "a: Int(-3..3) = -3",
        "a: Int(1..12) = 6 * 2",
        "a: Int(1..12)? = nil",
        "a: String(one_of: [\"b\"]) = \"b\"",
    ] {
        assert_eq!(error_of(field), "accepted", "{field}");
    }
}

#[test]
fn each_bound_says_what_it_refuses() -> Checked {
    let int = |n| Sample::Number(Number::Int(n));
    let float = |n| Sample::Number(Number::Float(n));
    for (ty, sample, expected) in [
        ("Int(1..12)", int(1), None),
        ("Int(1..12)", int(12), None),
        ("Int(1..12)", int(0), Some("be between 1 and 12")),
        ("Int(1..12)", int(13), Some("be between 1 and 12")),
        ("Int(0...10)", int(9), None),
        (
            "Int(0...10)",
            int(10),
            Some("be at least 0 and less than 10"),
        ),
        ("Int(min: 1)", int(1), None),
        ("Int(min: 1)", int(0), Some("be at least 1")),
        ("Int(max: 1)", int(1), None),
        ("Int(max: 1)", int(2), Some("be at most 1")),
        (
            "Int(max: 9007199254740992)",
            int(9007199254740993),
            Some("be at most 9007199254740992"),
        ),
        ("Float(0..1)", float(1.0), None),
        ("Float(0..1)", int(1), None),
        ("Float(0..1)", float(1.000001), Some("be between 0 and 1")),
        ("Float(0..1)", float(f64::NAN), Some("be between 0 and 1")),
        ("Float(one_of: [1, 2.5])", float(1.0), None),
        (
            "Float(one_of: [1, 2.5])",
            float(2.0),
            Some("be one of 1, 2.5"),
        ),
        (
            "String(min_length: 2)",
            Sample::Text("é"),
            Some("have at least 2 characters"),
        ),
        ("String(min_length: 2)", Sample::Text("éé"), None),
        (
            "String(max_length: 1)",
            Sample::Text("ab"),
            Some("have at most 1 character"),
        ),
        (
            "String(min_length: 2, max_length: 3)",
            Sample::Text("abcd"),
            Some("have between 2 and 3 characters"),
        ),
        (
            "String(min_length: 3, max_length: 3)",
            Sample::Text("ab"),
            Some("have 3 characters"),
        ),
        ("String(one_of: [\"a\", \"b\"])", Sample::Text("b"), None),
        (
            "String(one_of: [\"a\", \"b\"])",
            Sample::Text("A"),
            Some("be one of \"a\", \"b\""),
        ),
        (
            "Array<Int>(min_length: 1)",
            Sample::List(0),
            Some("have at least 1 item"),
        ),
        ("Array<Int>(max_length: 2)", Sample::List(2), None),
        (
            "Array<Int>(max_length: 2)",
            Sample::List(3),
            Some("have at most 2 items"),
        ),
    ] {
        let refusal = constraint_of(ty)?.refusal(sample);
        assert_eq!(refusal.as_deref(), expected, "{ty} {sample:?}");
    }
    Ok(())
}

#[test]
fn the_schema_carries_each_constraint() -> Checked {
    for (ty, expected) in [
        (
            "Int(1..12)",
            r#"{"type":"integer","minimum":1,"maximum":12}"#,
        ),
        (
            "Float(0.0...1.0)",
            r#"{"type":"number","minimum":0.0,"exclusiveMaximum":1.0}"#,
        ),
        ("Int(min: 1)?", r#"{"type":["integer","null"],"minimum":1}"#),
        (
            "String(min_length: 1, max_length: 80)",
            r#"{"type":"string","minLength":1,"maxLength":80}"#,
        ),
        (
            "String(format: r\"^\\d#{2}$\")",
            r#"{"type":"string","pattern":"^\\d\u0023{2}$"}"#,
        ),
        (
            "String(one_of: [\"a\", \"b\"])",
            r#"{"type":"string","enum":["a","b"]}"#,
        ),
        (
            "Int(one_of: [1, 2])?",
            r#"{"type":["integer","null"],"enum":[1,2,null]}"#,
        ),
        (
            "Array<String(max_length: 3)>(min_length: 1, max_length: 2)",
            r#"{"type":"array","items":{"type":"string","maxLength":3},"minItems":1,"maxItems":2}"#,
        ),
        ("Array(max_length: 2)", r#"{"type":"array","maxItems":2}"#),
        (
            "Array<Line>(min_length: 1)",
            r##"{"type":"array","items":{"$ref":"#/components/schemas/Line"},"minItems":1}"##,
        ),
    ] {
        let raw = contract_schema(&fields_of(&format!("  value: {ty}"))?)?;
        let schema: serde_json::Value = serde_json::from_str(&raw)?;
        let expected: serde_json::Value = serde_json::from_str(expected)?;
        assert_eq!(schema["properties"]["value"], expected, "{ty}");
    }
    Ok(())
}

#[test]
fn a_control_character_stays_out_of_the_schema_and_the_source() {
    assert_eq!(json_text("a\u{7}\"#"), r#""a\u0007\"\u0023""#);
    assert_eq!(soli_text("a\u{7}\t"), r#""a\u{7}\t""#);
}

#[test]
fn every_pattern_of_a_type_is_found() -> Checked {
    let ty = type_of(r#"Hash<String, Array<String(format: "a")?>>?"#)?;
    let found: Vec<_> = crate::parser::patterns(&ty)
        .into_iter()
        .map(|p| p.0)
        .collect();
    assert_eq!(found, ["a"]);
    assert!(crate::parser::patterns(&type_of("Array<Int>")?).is_empty());
    Ok(())
}

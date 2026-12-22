//! The formatter's safety net: is the formatted text still the same program?
//!
//! Both texts are parsed and their trees compared without what formatting may
//! change: positions, parentheses (the shape of the tree already says how the
//! operators nest), and the spellings the printer picks between on purpose
//! (`if c … end` / `… if c`, `x unless c` / `unless c … end`,
//! `fn(x) { return e }` / `fn(x) { e }`).

use serde_json::{Map, Value};

use crate::ast::{Program, Stmt};

/// `Err` says what differs, and on which line of `source`.
pub(crate) fn check(source: &str, program: &Program, formatted: &str) -> Result<(), String> {
    if formatted == source {
        return Ok(());
    }
    let reparsed =
        crate::parse(formatted).map_err(|e| format!("the formatted text does not parse ({e})"))?;
    let before = &program.statements;
    let after = &reparsed.statements;
    for (index, stmt) in before.iter().enumerate() {
        let same = match after.get(index) {
            Some(other) => shape(stmt)? == shape(other)?,
            None => false,
        };
        if !same {
            return Err(changed_at(stmt.span.line_usize()));
        }
    }
    if after.len() > before.len() {
        return Err(changed_at(
            before.last().map_or(1, |stmt| stmt.span.line_usize()),
        ));
    }
    Ok(())
}

fn changed_at(line: usize) -> String {
    format!("formatting would change the code of the statement at line {line}")
}

fn shape(stmt: &Stmt) -> Result<Value, String> {
    serde_json::to_value(stmt)
        .map(normalise)
        .map_err(|e| format!("the syntax tree cannot be compared ({e})"))
}

fn normalise(value: Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.into_iter().map(normalise).collect()),
        Value::Object(fields) => {
            let mut fields: Map<String, Value> = fields
                .into_iter()
                .filter(|(name, _)| name != "span" && name != "source_path")
                .map(|(name, value)| (name, normalise(value)))
                .collect();
            // A node, once its position is gone, is its `kind` alone.
            match fields.remove("kind") {
                Some(kind) if fields.is_empty() => normalise_node(kind),
                Some(kind) => {
                    fields.insert("kind".to_string(), kind);
                    Value::Object(fields)
                }
                None => Value::Object(fields),
            }
        }
        other => other,
    }
}

fn node(variant: &str, payload: Value) -> Value {
    let mut kind = Map::new();
    kind.insert(variant.to_string(), payload);
    let mut fields = Map::new();
    fields.insert("kind".to_string(), Value::Object(kind));
    Value::Object(fields)
}

/// The payload of `value` when it is a node of this variant.
fn payload<'a>(value: &'a Value, variant: &str) -> Option<&'a Value> {
    value.get("kind")?.get(variant)
}

/// `kind` as a node, its children already normalised.
fn normalise_node(kind: Value) -> Value {
    let single = match kind {
        Value::Object(single) if single.len() == 1 => single,
        other => {
            let mut fields = Map::new();
            fields.insert("kind".to_string(), other);
            return Value::Object(fields);
        }
    };
    let Some((variant, inner)) = single.into_iter().next() else {
        return Value::Null;
    };
    match (variant.as_str(), inner) {
        ("Grouping", inner) => inner,
        // A body of one statement is that statement.
        ("Block", Value::Array(mut stmts)) if stmts.len() == 1 => stmts.remove(0),
        // `throw e` as a statement, and as an expression statement.
        ("Expression", inner) if payload(&inner, "Throw").is_some() => inner,
        ("Unless", Value::Object(mut fields)) => {
            let condition = fields.remove("condition").unwrap_or(Value::Null);
            let mut not = Map::new();
            not.insert("operator".to_string(), Value::from("Not"));
            not.insert("operand".to_string(), condition);
            fields.insert("condition".to_string(), node("Unary", Value::Object(not)));
            node("If", Value::Object(fields))
        }
        // `%n[-5]` holds the number -5; written out, it is `-` applied to 5.
        ("IntLiteral" | "FloatLiteral" | "DecimalLiteral", number) => {
            let text = match &number {
                Value::String(text) => text.clone(),
                other => other.to_string(),
            };
            let Some(positive) = text.strip_prefix('-') else {
                return node(&variant, Value::String(text));
            };
            let mut negated = Map::new();
            negated.insert("operator".to_string(), Value::from("Negate"));
            negated.insert("operand".to_string(), node(&variant, Value::from(positive)));
            node("Unary", Value::Object(negated))
        }
        ("Lambda", Value::Object(mut fields)) => {
            if let Some(Value::Array(body)) = fields.get_mut("body") {
                if let [only] = body.as_mut_slice() {
                    let returned = payload(only, "Return").filter(|e| !e.is_null()).cloned();
                    if let Some(returned) = returned {
                        let mut kind = Map::new();
                        kind.insert("Expression".to_string(), returned);
                        *only = normalise_node(Value::Object(kind));
                    }
                }
            }
            node("Lambda", Value::Object(fields))
        }
        (_, inner) => node(&variant, inner),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn same(before: &str, after: &str) -> Result<(), String> {
        let program = crate::parse(before).map_err(|e| e.to_string())?;
        check(before, &program, after)
    }

    #[test]
    fn layout_and_equivalent_spellings_are_the_same_program() {
        for (before, after) in [
            ("x=1+2", "x = 1 + 2\n"),
            ("x = (1 * 2) + 3", "x = 1 * 2 + 3\n"),
            ("if a\n  return 1\nend", "return 1 if a\n"),
            ("unless a\n  f()\nend", "f() unless a\n"),
            ("throw 1 if a", "if a\n  throw 1\nend\n"),
            ("f = fn(x) { return x }", "f = fn(x) { x }\n"),
            ("a = %n[-5 -1.5 2]", "a = [-5, -1.5, 2]\n"),
        ] {
            assert_eq!(same(before, after), Ok(()), "{before:?} / {after:?}");
        }
    }

    #[test]
    fn another_program_is_refused_with_its_line() {
        for (before, after) in [
            ("a = 1\nx = 2 * (3 + 4)", "a = 1\nx = 2 * 3 + 4\n"),
            ("a = 1\nf()", "a = 1\nf\n"),
            ("a = 1\nreturn 1 if a", "a = 1\nreturn 1 unless a\n"),
            ("a = 1\nx = \"b\"", "a = 1\nx = \"c\"\n"),
            ("a = 1\nf()", "a = 1\n"),
            ("a = 1\nf()", "a = 1\nf()\ng()\n"),
        ] {
            let error = same(before, after).expect_err(after);
            assert!(error.contains("line 2"), "{before:?}: {error}");
        }
        let error = same("x = 1", "x = = 1").expect_err("does not parse");
        assert!(error.contains("does not parse"), "{error}");
    }
}

//! The JSON Schema subset emitted for Soli contracts. No external references.
use serde_json::Value;

pub fn response(
    spec: &Value,
    method: &str,
    path: &str,
    status: u64,
    body: &Value,
) -> Result<(), String> {
    let method = method.to_ascii_lowercase();
    let responses = &spec["paths"][path][&method]["responses"];
    let key = status.to_string();
    let response = responses
        .get(&key)
        .or_else(|| responses.get(format!("{}XX", status / 100)))
        .or_else(|| responses.get("default"))
        .ok_or_else(|| format!("{method} {path}: undocumented response {status}"))?;
    let schema = response
        .pointer("/content/application~1json/schema")
        .ok_or_else(|| format!("{method} {path} {status}: missing JSON schema"))?;
    let parsed;
    let value = if let Some(raw) = body.as_str() {
        parsed = serde_json::from_str(raw).map_err(|e| format!("invalid JSON response: {e}"))?;
        &parsed
    } else {
        body
    };
    check(spec, schema, value, "response", 0)
}

/// The first keyword of a constrained field that `v` does not meet.
fn broken_keyword(s: &Value, v: &Value) -> Option<&'static str> {
    let number = v.as_f64();
    let text = v.as_str().map(|t| t.chars().count() as f64);
    let items = v.as_array().map(|a| a.len() as f64);
    let breaks = |key: &str, value: Option<f64>, refused: fn(f64, f64) -> bool| {
        let bound = s[key].as_f64();
        value.zip(bound).is_some_and(|(v, b)| refused(v, b))
    };
    let over = |key: &str, value| breaks(key, value, |v, b| v > b);
    let under = |key: &str, value| breaks(key, value, |v, b| v < b);
    let reaches = |key: &str, value| breaks(key, value, |v, b| v >= b);
    let listed = |values: &Vec<Value>| {
        let same = |c: &Value| c == v || (number.is_some() && c.as_f64() == number);
        values.iter().any(same)
    };
    let unmatched = |text: &str| {
        let pattern = s["pattern"].as_str()?;
        let regex = crate::regex_cache::get_safe_regex(pattern).ok()?;
        (!regex.is_match(text)).then_some(())
    };
    let checks = [
        ("minimum", under("minimum", number)),
        ("maximum", over("maximum", number)),
        ("exclusiveMaximum", reaches("exclusiveMaximum", number)),
        ("minLength", under("minLength", text)),
        ("maxLength", over("maxLength", text)),
        ("minItems", under("minItems", items)),
        ("maxItems", over("maxItems", items)),
        ("enum", s["enum"].as_array().is_some_and(|a| !listed(a))),
        ("pattern", v.as_str().and_then(unmatched).is_some()),
    ];
    checks
        .into_iter()
        .find_map(|(key, broken)| broken.then_some(key))
}

fn check(spec: &Value, s: &Value, v: &Value, path: &str, depth: usize) -> Result<(), String> {
    if depth > 96 {
        return Err(format!("{path}: cyclic or excessively deep schema"));
    }
    if let Some(reference) = s["$ref"].as_str() {
        let target = reference
            .strip_prefix("#/components/schemas/")
            .and_then(|n| spec["components"]["schemas"].get(n))
            .ok_or_else(|| format!("{path}: unresolved {reference}"))?;
        return check(spec, target, v, path, depth + 1);
    }
    // A nullable struct is emitted as anyOf [$ref, null].
    if let Some(branches) = s["anyOf"].as_array() {
        if branches.len() != 2 || branches[1]["type"] != "null" {
            return Err(format!("{path}: unsupported anyOf"));
        }
        if v.is_null() {
            return Ok(());
        }
        return check(spec, &branches[0], v, path, depth + 1);
    }
    let matches = |kind: &str| match kind {
        "null" => v.is_null(),
        "string" => v.is_string(),
        "boolean" => v.is_boolean(),
        "integer" => v.is_i64(),
        "number" => v.is_number(),
        "object" => v.is_object(),
        "array" => v.is_array(),
        _ => false,
    };
    if let Some(ty) = s.get("type") {
        if !ty.as_str().is_some_and(matches)
            && !ty
                .as_array()
                .is_some_and(|ts| ts.iter().any(|t| t.as_str().is_some_and(matches)))
        {
            return Err(format!("{path}: expected {ty}"));
        }
    }
    if let Some(keyword) = broken_keyword(s, v) {
        return Err(format!("{path}: breaks {keyword} {}", s[keyword]));
    }
    if let (Some(items), Some(inner)) = (v.as_array(), s.get("items")) {
        for (i, item) in items.iter().enumerate() {
            check(spec, inner, item, &format!("{path}[{i}]"), depth + 1)?;
        }
    }
    if let Some(obj) = v.as_object() {
        for name in s["required"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            if !obj.contains_key(name) {
                return Err(format!("{path}.{name}: required"));
            }
        }
        for (key, item) in obj {
            let at = format!("{path}.{key}");
            if let Some(inner) = s["properties"].get(key) {
                check(spec, inner, item, &at, depth + 1)?;
            } else if s["additionalProperties"] == false {
                return Err(format!("{at}: unknown field"));
            } else if s["additionalProperties"].is_object() {
                check(spec, &s["additionalProperties"], item, &at, depth + 1)?;
            }
        }
    }
    Ok(())
}

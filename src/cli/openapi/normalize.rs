//! Expand local OpenAPI references for request metadata, keeping recursive
//! model schemas as references. Parameter overrides are keyed by (in, name).
use super::{entries, Value};
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn resolve<'a>(spec: &'a Value, mut node: &'a Value) -> Result<&'a Value, String> {
    let mut seen = BTreeSet::new();
    while let Some(reference) = node.get("$ref") {
        let path = reference
            .as_str()
            .and_then(|r| r.strip_prefix('#'))
            .filter(|r| r.starts_with('/'))
            .ok_or("expected a local JSON pointer in $ref")?;
        if !seen.insert(path) {
            return Err(format!("cyclic reference #{path}"));
        }
        node = spec
            .pointer(path)
            .ok_or_else(|| format!("unknown reference #{path}"))?;
    }
    Ok(node)
}

fn parameters(spec: &Value, node: &Value) -> Result<BTreeMap<(String, String), Value>, String> {
    let mut result = BTreeMap::new();
    let Some(list) = node.get("parameters") else {
        return Ok(result);
    };
    for parameter in list.as_array().ok_or("expected a parameters array")? {
        let p = resolve(spec, parameter)?;
        let name = p["name"]
            .as_str()
            .filter(|n| !n.is_empty())
            .ok_or("missing parameter name")?;
        let location = p["in"].as_str().ok_or("missing parameter location")?;
        if result
            .insert((location.to_owned(), name.to_owned()), p.clone())
            .is_some()
        {
            return Err(format!("duplicate {location} parameter {name}"));
        }
    }
    Ok(result)
}

pub(super) fn document(spec: &Value) -> Result<Value, String> {
    let mut result = spec.clone();
    for (path, item) in entries(&spec["paths"]) {
        if path.starts_with("x-") {
            continue;
        }
        let item = resolve(spec, item)?;
        let shared = parameters(spec, item)?;
        let mut expanded = item.clone();
        for (method, op) in entries(item).filter(|(k, _)| super::is_method(k)) {
            if !op.is_object() {
                return Err(format!("invalid operation {method} {path}"));
            }
            let mut merged = shared.clone();
            merged.extend(parameters(spec, op)?);
            let target = &mut expanded[method];
            target["parameters"] = Value::Array(merged.into_values().collect());
            if let Some(body) = op.get("requestBody") {
                target["requestBody"] = resolve(spec, body)?.clone();
            }
            for (code, response) in entries(&op["responses"]) {
                target["responses"][code] = resolve(spec, response)?.clone();
            }
        }
        result["paths"][path] = expanded;
    }
    Ok(result)
}

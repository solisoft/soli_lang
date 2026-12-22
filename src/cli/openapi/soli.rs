//! Generate a standalone, importable Soli JSON client. Names and wire
//! metadata from the document are data, never expressions in generated code.
use super::{json, normalize, operations, Value};
use std::collections::BTreeSet;

fn literal(text: &str) -> String {
    // Both Soli quote styles interpolate. Escape the marker before lexing.
    Value::String(text.into())
        .to_string()
        .replace('#', r"\u{23}")
}

fn method_name(id: &str) -> bool {
    id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && solilang::bindings::valid_identifier(id)
        && !matches!(
            id,
            "invoke" | "raw" | "prepare" | "base_url" | "headers" | "operations"
        )
}

fn placeholders(path: &str) -> Result<BTreeSet<&str>, String> {
    if !path.starts_with('/')
        || path.starts_with("//")
        || path.contains(['?', '#', '\\'])
        || path.chars().any(char::is_control)
    {
        return Err(format!("invalid OpenAPI path {path}"));
    }
    let mut parts = path.split('{');
    let mut names = BTreeSet::new();
    if parts.next().is_some_and(|p| p.contains('}')) {
        return Err(format!("invalid path template {path}"));
    }
    for part in parts {
        let (key, tail) = part
            .split_once('}')
            .ok_or_else(|| format!("invalid path template {path}"))?;
        if key.is_empty() || key.contains('/') || tail.contains('}') {
            return Err(format!("invalid path template {path}"));
        }
        names.insert(key);
    }
    Ok(names)
}

pub(super) fn generate(spec: &Value) -> Result<String, String> {
    let mut metadata = json!({});
    let mut methods = String::new();
    for (path, method, op) in operations(spec) {
        let id = op["operationId"]
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or_else(|| format!("missing operationId for {method} {path}"))?;
        if metadata.get(id).is_some() {
            return Err(format!("duplicate operationId {id}"));
        }
        let mut missing = placeholders(path)?;
        let mut params = Vec::new();
        for p in op["parameters"].as_array().into_iter().flatten() {
            let name = p["name"].as_str().ok_or("missing parameter name")?;
            let group = p["in"].as_str().ok_or("missing parameter location")?;
            let style = match group {
                "path" => {
                    if !missing.remove(name) {
                        return Err(format!("{id}: undeclared path placeholder {name}"));
                    }
                    "simple"
                }
                "query" => "form",
                "header" => "simple",
                _ => return Err(format!("{id}: unsupported parameter location {group}")),
            };
            let schema = normalize::resolve(spec, &p["schema"])?;
            if p.get("content").is_some()
                || p["allowReserved"] == true
                || p.get("style").is_some_and(|v| v != style)
                || schema["type"] == "object"
                || schema["type"] == "array" && group != "query"
            {
                return Err(format!(
                    "{id}: unsupported encoding for {group} parameter {name}"
                ));
            }
            params.push(json!({"name":name,"in":group,"required":group=="path"||p["required"]==true,"explode":p["explode"]!=false}));
        }
        if let Some(name) = missing.first() {
            return Err(format!("{id}: missing path parameter {name}"));
        }
        let body = op.get("requestBody");
        if body.is_some_and(|b| !b["content"]["application/json"].is_object()) {
            return Err(format!("{id}: expected an application/json request body"));
        }
        metadata[id] = json!({"method":method.to_ascii_uppercase(),"path":path,"parameters":params,
            "body":body.is_some(),"required":op["requestBody"]["required"]==true});
        if method_name(id) {
            methods += &format!(
                "\n  def {id}(args = {{}})\n    return this.invoke({}, args)\n  end\n",
                literal(id)
            );
        }
    }
    let mut source =
        include_str!("client.sl.in").replace("__OPERATIONS__", &literal(&metadata.to_string()));
    source += &methods;
    source += "end\n";
    Ok(source)
}

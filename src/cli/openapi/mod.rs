//! Offline tools for the OpenAPI 3.1 documents served by Soli.
mod normalize;
mod references;
mod soli;
mod typescript;
pub use references::References;
use serde_json::{json, Value};
use std::fs;

pub fn dispatch() {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() != Some(std::ffi::OsStr::new("openapi")) {
        return;
    }
    let args: Vec<_> = args.map(|arg| arg.to_string_lossy().into_owned()).collect();
    match run(&args) {
        Ok(()) => std::process::exit(0),
        Err(e) => {
            eprintln!("openapi: {e}");
            std::process::exit(1)
        }
    }
}

fn read(path: &str) -> Result<Value, String> {
    let spec: Value = serde_json::from_slice(&fs::read(path).map_err(|e| format!("{path}: {e}"))?)
        .map_err(|e| format!("{path}: {e}"))?;
    if !spec["paths"].is_object()
        || !spec["openapi"]
            .as_str()
            .is_some_and(|s| s.starts_with("3."))
    {
        return Err(format!("{path}: expected an OpenAPI 3 document"));
    }
    normalize::document(&spec)
}
fn run(args: &[String]) -> Result<(), String> {
    match args {
        [cmd, file] if cmd == "--soli" => print!("{}", soli::generate(&read(file)?)?),
        [cmd, file] if cmd == "--typescript" => print!("{}", typescript::generate(&read(file)?)?),
        [cmd, base, current] if cmd == "--check" => compare(&read(base)?, &read(current)?)?,
        _ => {
            eprintln!(
                "Usage: soli openapi --soli SPEC.json | --typescript SPEC.json | --check BASE.json CURRENT.json"
            );
            if args != ["--help"] {
                return Err("invalid arguments".into());
            }
        }
    }
    Ok(())
}

fn entries(v: &Value) -> impl Iterator<Item = (&String, &Value)> {
    v.as_object().into_iter().flat_map(|m| m.iter())
}

fn is_method(method: &str) -> bool {
    matches!(
        method,
        "get" | "post" | "put" | "patch" | "delete" | "head" | "options"
    )
}

fn operations(spec: &Value) -> impl Iterator<Item = (&String, &String, &Value)> {
    entries(&spec["paths"])
        .filter(|(path, _)| !path.starts_with("x-"))
        .flat_map(|(path, item)| {
            entries(item)
                .filter(|(method, _)| is_method(method))
                .map(move |(method, op)| (path, method, op))
        })
}
fn schema(payload: &Value) -> &Value {
    &payload["content"]["application/json"]["schema"]
}

// Keep arbitrary user field names, even "description" or "examples".
fn shape(s: &Value) -> Value {
    let mut result = s.clone();
    if let Some(obj) = result.as_object_mut() {
        for key in ["description", "example", "examples", "title"] {
            obj.remove(key);
        }
        for key in ["items", "additionalProperties"] {
            if let Some(child) = obj.get_mut(key) {
                *child = shape(child);
            }
        }
        if let Some(props) = obj.get_mut("properties").and_then(Value::as_object_mut) {
            for child in props.values_mut() {
                *child = shape(child);
            }
        }
        if let Some(list) = obj.get_mut("required").and_then(Value::as_array_mut) {
            list.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
        }
    }
    result
}
fn params(op: &Value) -> Value {
    let mut result = json!({});
    for p in op["parameters"].as_array().into_iter().flatten() {
        result[format!("{}:{}", p["in"], p["name"])] = json!([
            p["required"],
            shape(&p["schema"]),
            p["style"],
            p["explode"],
            p["allowReserved"]
        ]);
    }
    result
}
fn compare(old: &Value, new: &Value) -> Result<(), String> {
    let mut issues = vec![];
    for (name, def) in entries(&old["components"]["schemas"]) {
        if shape(def) != shape(&new["components"]["schemas"][name]) {
            issues.push(format!("schema {name} changed or removed"))
        }
    }
    for (path, method, op) in operations(old) {
        let now = &new["paths"][path][method];
        let at = format!("{method} {path}");
        if now.is_null() {
            issues.push(format!("{at} removed"));
            continue;
        }
        if params(op) != params(now) || op["operationId"] != now["operationId"] {
            issues.push(format!("{at} parameters or operationId changed"))
        }
        if shape(schema(&op["requestBody"])) != shape(schema(&now["requestBody"]))
            || op["requestBody"]["required"] != now["requestBody"]["required"]
        {
            issues.push(format!("{at} request changed"))
        }
        for (code, r) in entries(&op["responses"]) {
            let next = &now["responses"][code];
            if next.is_null() || shape(schema(r)) != shape(schema(next)) {
                issues.push(format!("{at} response {code} changed or removed"))
            }
        }
    }
    if issues.is_empty() {
        println!("OpenAPI contracts unchanged");
        Ok(())
    } else {
        Err(issues.join("\n"))
    }
}

//! Per-worker contract schemas, populated at boot and rebuilt on model reload.
use super::DocPayload;
use crate::ast::{ClassDecl, Program, StmtKind};
use serde_json::{json, Map, Value};
use std::{cell::RefCell, path::Path};

thread_local! {
    static SCHEMAS: RefCell<Map<String,Value>> = RefCell::default();
}

pub(super) fn payload(body: &DocPayload) -> Option<Value> {
    let (name, list) = reference(body.description.as_deref()?)?;
    SCHEMAS
        .with_borrow(|schemas| schemas.contains_key(name))
        .then(|| {
            let schema = json!({"$ref":format!("#/components/schemas/{name}")});
            if list {
                json!({"type":"array","items":schema})
            } else {
                schema
            }
        })
}

/// A syntactic candidate. Existing free-text descriptions are preserved
/// unless they actually resolve to a contract.
pub fn reference(text: &str) -> Option<(&str, bool)> {
    let inner = text
        .strip_prefix("Array<")
        .and_then(|s| s.strip_suffix('>'))
        .or_else(|| text.strip_suffix("[]"));
    let name = inner.unwrap_or(text);
    (name.starts_with(char::is_uppercase)
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
    .then_some((name, inner.is_some()))
}

pub(crate) fn clear() {
    SCHEMAS.with_borrow_mut(Map::clear)
}

pub fn declarations(program: &Program) -> impl Iterator<Item = &ClassDecl> {
    program.statements.iter().filter_map(|s| {
        let stmt = match &s.kind {
            StmtKind::Export(inner) => inner.as_ref(),
            _ => s,
        };
        match &stmt.kind {
            StmtKind::Class(c) if c.is_struct => Some(c.as_ref()),
            _ => None,
        }
    })
}

pub(crate) fn register(program: &Program, path: &Path) {
    let mut classes = declarations(program).peekable();
    if classes.peek().is_none() {
        return;
    }
    let source = super::super::vfs_read_to_string(&path.to_string_lossy()).unwrap_or_default();
    let lines: Vec<_> = source.lines().collect();
    SCHEMAS.with_borrow_mut(|schemas| {
        for class in classes {
            let Ok(raw) = crate::parser::contract_schema(&class.fields) else {
                continue;
            };
            let Ok(mut schema) = serde_json::from_str::<Value>(&raw) else {
                continue;
            };
            for field in &class.fields {
                let Some(before) = lines.get(..(field.span.line as usize).saturating_sub(1)) else {
                    continue;
                };
                let prop = &mut schema["properties"][&field.name];
                for line in before.iter().rev() {
                    let Some(comment) = line.trim().strip_prefix('#') else {
                        break;
                    };
                    let text = comment.trim();
                    if let Some(desc) = text.strip_prefix("@description ") {
                        prop["description"] = json!(desc.trim());
                    } else if let Some(raw) = text.strip_prefix("@example ") {
                        if let Ok(example) = serde_json::from_str::<Value>(raw) {
                            prop["examples"] = Value::Array(vec![example]);
                        }
                    }
                }
            }
            schemas.insert(class.name.clone(), schema);
        }
    })
}

// Traverse only schema keywords. Examples and arbitrary JSON payloads must
// never cause internal types to be included in a public document.
fn refs(schema: &Value, pending: &mut Vec<String>) {
    if let Some(name) = schema["$ref"]
        .as_str()
        .and_then(|s| s.strip_prefix("#/components/schemas/"))
    {
        pending.push(name.to_string());
    }
    for key in ["items", "additionalProperties"] {
        if let Some(inner) = schema.get(key) {
            refs(inner, pending)
        }
    }
    if let Some(items) = schema["anyOf"].as_array() {
        for item in items {
            refs(item, pending)
        }
    }
    if let Some(props) = schema["properties"].as_object() {
        for item in props.values() {
            refs(item, pending)
        }
    }
}

pub(super) fn attach(spec: &mut Value) {
    let mut pending = Vec::new();
    for path in spec["paths"]
        .as_object()
        .into_iter()
        .flat_map(|m| m.values())
    {
        for op in path.as_object().into_iter().flat_map(|m| m.values()) {
            for payload in op.get("requestBody").into_iter().chain(
                op["responses"]
                    .as_object()
                    .into_iter()
                    .flat_map(|m| m.values()),
            ) {
                refs(
                    &payload["content"]["application/json"]["schema"],
                    &mut pending,
                );
            }
        }
    }
    let mut selected = Map::new();
    SCHEMAS.with_borrow(|schemas| {
        while let Some(name) = pending.pop() {
            if selected.contains_key(&name) {
                continue;
            }
            if let Some(schema) = schemas.get(&name) {
                refs(schema, &mut pending);
                selected.insert(name, schema.clone());
            }
        }
    });
    if !selected.is_empty() {
        spec["components"] = json!({"schemas":selected});
    }
}

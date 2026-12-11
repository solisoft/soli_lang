//! Literal expression evaluation.

use crate::interpreter::value::Value;
use crate::span::Span;

use super::{Interpreter, RuntimeResult};

impl Interpreter {
    /// `value` as text is written from it: an instance by its class's own
    /// `to_s`, anything else as it is.
    pub(crate) fn text_of(&mut self, value: Value, span: Span) -> RuntimeResult<Value> {
        if !value.has_user_to_s() {
            return Ok(value);
        }
        self.call_member(value, "to_s", span)
    }

    /// [`Self::text_of`] each of `items`.
    pub(crate) fn items_as_text(
        &mut self,
        items: &[Value],
        span: Span,
    ) -> RuntimeResult<Vec<Value>> {
        items
            .iter()
            .map(|item| self.text_of(item.clone(), span))
            .collect()
    }
}

/// Execute an `@sdbql{ ... }` block. Shared by the tree-walking interpreter
/// (`evaluate_sdql_block`) and the VM's `__sdql_exec` builtin so both runtimes
/// behave identically. `binds` maps each bare interpolation variable name to
/// its runtime value; every `#{name}` placeholder in `query` is rewritten to a
/// `@name` AQL bind param. SoliDB binds no collection, so a collection is
/// written into the query, checked first to be a plain name: `@#{name}` takes
/// a string or a model class, and `#{Post}` — a model class — is its
/// collection. Empty binds → no-bind execution. On a query error the result
/// is a `"Error: ..."` string (callers guard with `type(rows)`).
///
/// A `tenant_owned` model's collection scanned without a FILTER on its tenant
/// field is refused before the query runs (`tenant_guard::check_raw_sdbql`).
pub(crate) fn run_sdql_block(query: &str, binds: &[(String, Value)]) -> Result<Value, String> {
    use crate::interpreter::builtins::model::crud::{
        exec_async_query, exec_async_query_with_binds, json_to_value,
    };
    use std::cell::RefCell;
    use std::rc::Rc;

    let mut processed_query = query.to_string();
    let mut bind_vars = std::collections::HashMap::new();
    for (var_name, value) in binds {
        let placeholder = format!("#{{{}}}", var_name);
        let collection_placeholder = format!("@{placeholder}");
        let class_collection = match value {
            Value::Class(class) => Some(
                crate::interpreter::builtins::model::core::class_name_to_collection(&class.name),
            ),
            _ => None,
        };
        if processed_query.contains(&collection_placeholder) {
            let collection = match (&class_collection, value) {
                (Some(name), _) => name.clone(),
                (None, Value::String(name)) if is_collection_name(name) => name.to_string(),
                (None, other) => {
                    return Err(format!(
                        "@sdbql: `@#{{{var_name}}}` names a collection: a model class or a \
                         name of letters, digits and `_`, got {}",
                        match other {
                            Value::String(name) => format!("{name:?}"),
                            other => other.type_name().to_string(),
                        }
                    ))
                }
            };
            processed_query = processed_query.replace(&collection_placeholder, &collection);
        }
        if !processed_query.contains(&placeholder) {
            // A query written with its bind params already in place
            // (`FILTER d.id == @id`, as `__sdql_exec` callers pass them)
            // still gets the value: 3.2.4 to 3.3.3 dropped it (#1352).
            if class_collection.is_none() && names_bind_param(&processed_query, var_name) {
                bind_vars.insert(var_name.clone(), value_to_json(value));
            }
            continue;
        }
        match &class_collection {
            Some(collection) => {
                processed_query = processed_query.replace(&placeholder, collection);
            }
            None => {
                bind_vars.insert(var_name.clone(), value_to_json(value));
                let sdbql_var = format!("@{}", var_name);
                processed_query = processed_query.replace(&placeholder, &sdbql_var);
            }
        }
    }

    if crate::interpreter::builtins::model::tenant_guard::any_declared() {
        crate::interpreter::builtins::model::tenant_guard::check_raw_sdbql(
            &processed_query,
            &|name: &str| bind_vars.get(name).cloned(),
        )?;
    }

    let rows = if bind_vars.is_empty() {
        exec_async_query(processed_query)
    } else {
        exec_async_query_with_binds(processed_query, Some(bind_vars)).map(|results| {
            let values: Vec<Value> = results.iter().map(json_to_value).collect();
            Value::Array(Rc::new(RefCell::new(values)))
        })
    };
    // The one read that still answers a failure in band: documented, and
    // callers guard with `type(rows)`.
    Ok(rows.unwrap_or_else(|e| Value::String(format!("Error: {}", e).into())))
}

/// A collection name written into a query: letters, digits and `_`, not
/// starting with a digit — nothing that could end the name and add SDBQL.
fn is_collection_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Whether `query` names the bind param `@name`: `@name` not followed by a
/// name character (so `@id` is not read in `@ids`) and not a `@@name`.
fn names_bind_param(query: &str, name: &str) -> bool {
    let needle = format!("@{name}");
    let bytes = query.as_bytes();
    query.match_indices(&needle).any(|(at, _)| {
        let end = at + needle.len();
        let before_ok = at == 0 || bytes[at - 1] != b'@';
        let after_ok = bytes
            .get(end)
            .is_none_or(|&b| !(b.is_ascii_alphanumeric() || b == b'_'));
        before_ok && after_ok
    })
}

/// Convert a Value to serde_json::Value for bind vars.
fn value_to_json(value: &Value) -> serde_json::Value {
    crate::interpreter::value::value_to_json(value)
        .unwrap_or_else(|_| serde_json::Value::String(value.to_string()))
}

#[cfg(test)]
mod tests {
    use super::names_bind_param;

    #[test]
    fn a_bind_param_is_its_whole_name() {
        assert!(names_bind_param("FILTER d.id == @id RETURN d", "id"));
        assert!(names_bind_param("FILTER d.id == @id", "id"));
        assert!(names_bind_param("FILTER d.id IN [@id]", "id"));
        assert!(!names_bind_param("FILTER d.id IN @ids", "id"));
        assert!(!names_bind_param("FOR d IN @@id RETURN d", "id"));
        assert!(!names_bind_param("FILTER d.mail == 'a@b.c'", "id"));
        assert!(names_bind_param("@ids == @id", "id"));
    }
}

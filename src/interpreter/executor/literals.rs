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
/// `@name` AQL bind param. Empty binds → no-bind execution. On a query error
/// the result is a `"Error: ..."` string (callers guard with `type(rows)`).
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
        bind_vars.insert(var_name.clone(), value_to_json(value));
        let placeholder = format!("#{{{}}}", var_name);
        let sdbql_var = format!("@{}", var_name);
        processed_query = processed_query.replace(&placeholder, &sdbql_var);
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

/// Convert a Value to serde_json::Value for bind vars.
fn value_to_json(value: &Value) -> serde_json::Value {
    crate::interpreter::value::value_to_json(value)
        .unwrap_or_else(|_| serde_json::Value::String(value.to_string()))
}

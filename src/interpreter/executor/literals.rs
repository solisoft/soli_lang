//! Literal expression evaluation.

use crate::ast::ExprKind;
use crate::interpreter::value::{build_interpolated, Value};
use crate::span::Span;

use super::{Interpreter, RuntimeResult};
use crate::error::RuntimeError;

impl Interpreter {
    /// Evaluate an SDBQL query block with interpolations.
    pub(crate) fn evaluate_sdql_block(
        &mut self,
        query: &str,
        interpolations: &Vec<crate::ast::expr::SdqlInterpolation>,
        span: Span,
    ) -> RuntimeResult<Value> {
        // Resolve each `#{var}` interpolation to its current value. Only
        // variables that actually exist in scope are bound (matching the
        // original behavior); a missing one leaves its placeholder in the
        // query, which the store rejects.
        let mut binds: Vec<(String, Value)> = Vec::new();
        for interp in interpolations {
            let expr_str = interp.expr.trim_start_matches('{').trim_end_matches('}');
            let var_name = expr_str.trim();
            if let Some(value) = self.environment.borrow().get(var_name) {
                binds.push((var_name.to_string(), value));
            }
        }
        run_sdql_block(query, &binds).map_err(|message| RuntimeError::General { message, span })
    }

    /// Evaluate an interpolated string expression.
    pub(crate) fn evaluate_interpolated_string(
        &mut self,
        parts: &Vec<crate::ast::expr::InterpolatedPart>,
        _span: Span,
    ) -> RuntimeResult<Value> {
        use crate::ast::expr::InterpolatedPart;

        if let [only] = parts.as_slice() {
            return Ok(match only {
                InterpolatedPart::Literal(s) => Value::String(s.as_str().into()),
                // `"#{s}"` of a string is the string itself — share it.
                InterpolatedPart::Expression(expr) => match self.evaluate(expr)? {
                    string @ Value::String(_) => string,
                    other if other.has_user_to_s() => self.text_of(other, expr.span)?,
                    other => Value::String(build_interpolated(std::slice::from_ref(&other))),
                },
            });
        }

        // Parts are only known once evaluated, so size from the literal text
        // plus a guess per expression and copy once into the `SoliStr`.
        let capacity: usize = parts
            .iter()
            .map(|part| match part {
                InterpolatedPart::Literal(s) => s.len(),
                InterpolatedPart::Expression(_) => 16,
            })
            .sum();
        let mut buf = String::with_capacity(capacity);
        for part in parts {
            match part {
                InterpolatedPart::Literal(s) => buf.push_str(s),
                InterpolatedPart::Expression(expr) => {
                    let value = self.evaluate(expr)?;
                    self.text_of(value, expr.span)?.append_to(&mut buf);
                }
            }
        }
        Ok(Value::String(buf.as_str().into()))
    }

    /// `value` as text is written from it: an instance by its class's own
    /// `to_s`, anything else as it is.
    pub(crate) fn text_of(&mut self, value: Value, span: Span) -> RuntimeResult<Value> {
        if !value.has_user_to_s() {
            return Ok(value);
        }
        self.call_member(value, "to_s", &[], span)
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

    /// `left + right`: an instance added to a string is its text.
    pub(crate) fn add_operands(
        &mut self,
        left: Value,
        right: Value,
        span: Span,
    ) -> RuntimeResult<Value> {
        let (left, right) = match (left, right) {
            (left @ Value::String(_), right) => (left, self.text_of(right, span)?),
            (left, right @ Value::String(_)) => (self.text_of(left, span)?, right),
            pair => pair,
        };
        Self::eval_add(&left, &right, span)
    }

    /// Evaluate a literal value from an expression kind.
    /// Used for pattern matching.
    pub(crate) fn evaluate_literal(&self, literal: &ExprKind) -> RuntimeResult<Value> {
        match literal {
            ExprKind::IntLiteral(n) => Ok(Value::Int(*n)),
            ExprKind::FloatLiteral(n) => Ok(Value::Float(*n)),
            ExprKind::DecimalLiteral(s) => crate::interpreter::value::DecimalValue::from_literal(s)
                .map(Value::Decimal)
                .ok_or_else(|| {
                    RuntimeError::type_error("invalid decimal literal", Span::default())
                }),
            ExprKind::StringLiteral(s) => Ok(Value::String(s.clone().into())),
            ExprKind::BoolLiteral(b) => Ok(Value::Bool(*b)),
            ExprKind::Null => Ok(Value::Null),
            _ => Err(RuntimeError::type_error(
                "expected literal expression",
                Span::default(),
            )),
        }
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

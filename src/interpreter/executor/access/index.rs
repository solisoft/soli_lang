//! Index access evaluation (array[index], hash[key]).

use crate::ast::Expr;
use crate::error::RuntimeError;
use crate::interpreter::executor::{Interpreter, RuntimeResult};
use crate::interpreter::value::{hash_get_value, hash_set_value, Value};
use crate::span::Span;

impl Interpreter {
    /// Evaluate index access expression: object[index]
    pub(crate) fn evaluate_index(
        &mut self,
        object: &Expr,
        index: &Expr,
        span: Span,
    ) -> RuntimeResult<Value> {
        let obj_val = self.evaluate(object)?;
        let idx_val = self.evaluate(index)?;

        // Auto-resolve Futures before indexing
        let obj_val = obj_val.resolve().map_err(|e| RuntimeError::new(e, span))?;

        // QueryBuilder indexing materializes the rows once, then indexes
        // into the resulting array. Lets users write user.posts[0].
        let obj_val = match obj_val {
            Value::QueryBuilder(qb) => {
                crate::interpreter::builtins::model::execute_query_builder(
                    &qb.borrow_as::<crate::interpreter::builtins::model::QueryBuilder>(),
                )
                    .force_checked()
                    .and_then(crate::interpreter::builtins::model::raise_if_error_value)
            }
            .map_err(|e| RuntimeError::new(e, span))?,
            other => other,
        };

        match (&obj_val, &idx_val) {
            (Value::Array(arr), Value::Int(idx)) => {
                let arr = arr.borrow();
                let original_idx = *idx;
                let idx_usize = if *idx < 0 {
                    (arr.len() as i64 + idx) as usize
                } else {
                    *idx as usize
                };
                arr.get(idx_usize)
                    .cloned()
                    .ok_or_else(|| RuntimeError::IndexOutOfBounds {
                        index: original_idx,
                        length: arr.len(),
                        span,
                    })
            }
            // By character, negative from the end — the helper the VM's
            // GetIndex uses, so both engines answer and fail alike. This
            // used to offset a negative index from the byte length, so on
            // non-ASCII text `"héllo"[-1]` raised and the error reported
            // bytes where the VM reported characters.
            (Value::String(s), Value::Int(idx)) => {
                crate::interpreter::executor::calls::string_methods::string_char_at(s, *idx)
                    .ok_or_else(|| RuntimeError::IndexOutOfBounds {
                        index: *idx,
                        // Counted only on a miss: the hit path never needs it.
                        length: s.chars().count(),
                        span,
                    })
            }
            (Value::Hash(hash), key) => {
                let hash = hash.borrow();
                Ok(hash_get_value(&hash, key).cloned().unwrap_or(Value::Null))
            }
            // Instance indexing with a string is dynamic field access — same
            // result as `instance.<key>` but with a runtime-computed name.
            // Used by generic helpers (e.g. uploader prelude) that need to
            // read fields like `<field>_blob_id` where `<field>` is a param.
            (Value::Instance(inst), Value::String(key)) => {
                // `node["id"]`: an XML node's attribute, never a field.
                if let Some(attr) =
                    crate::interpreter::builtins::xml::value::index_get(&inst.borrow(), key)
                {
                    return Ok(attr);
                }
                self.check_private_access(object, &obj_val, key, span)?;
                Ok(inst.borrow().get(key).unwrap_or(Value::Null))
            }
            _ => Err(RuntimeError::type_error(
                format!(
                    "cannot index {} with {}",
                    obj_val.type_name(),
                    idx_val.type_name()
                ),
                span,
            )),
        }
    }

    /// Evaluate index assignment: object[index] = value
    pub(crate) fn evaluate_index_assign(
        &mut self,
        object: &Expr,
        index: &Expr,
        new_value: Value,
        span: Span,
    ) -> RuntimeResult<Value> {
        let obj_val = self.evaluate(object)?;
        let idx_val = self.evaluate(index)?;

        match (&obj_val, &idx_val) {
            (Value::Array(arr), Value::Int(idx)) => {
                let mut arr = arr.borrow_mut();
                let original_idx = *idx;
                let idx_usize = if *idx < 0 {
                    (arr.len() as i64 + idx) as usize
                } else {
                    *idx as usize
                };
                if idx_usize >= arr.len() {
                    return Err(RuntimeError::IndexOutOfBounds {
                        index: original_idx,
                        length: arr.len(),
                        span,
                    });
                }
                arr[idx_usize] = new_value.clone();
                Ok(new_value)
            }
            // `record[field] = value` with a runtime-computed name: the same
            // write as `record.<field> = value` (private/protected, const,
            // model read-only metadata and translated fields included). It
            // used to be "invalid assignment target".
            (Value::Instance(inst), Value::String(key)) => {
                // `node["id"] = v`: an XML node's attribute, never a field.
                let xml = crate::interpreter::builtins::xml::value::index_set(
                    &inst.borrow(),
                    key,
                    &new_value,
                );
                if let Some(result) = xml {
                    result.map_err(|message| RuntimeError::type_error(message, span))?;
                    return Ok(new_value);
                }
                self.check_private_access(object, &obj_val, key, span)?;
                crate::interpreter::executor::expressions::set_instance_field(
                    inst,
                    key,
                    new_value.clone(),
                )
                .map_err(|message| RuntimeError::type_error(message, span))?;
                Ok(new_value)
            }
            (Value::Hash(hash), key) => {
                if !hash_set_value(&mut hash.borrow_mut(), key, new_value.clone()) {
                    return Err(RuntimeError::type_error(
                        format!("Cannot use {} as hash key", key.type_name()),
                        index.span,
                    ));
                }
                Ok(new_value)
            }
            _ => Err(RuntimeError::type_error("invalid assignment target", span)),
        }
    }
}

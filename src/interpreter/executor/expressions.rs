//! Expression evaluation.
//!
//! This module has been refactored into focused submodules.

use crate::interpreter::builtins::model::is_translated_field;
use crate::interpreter::value::Value;
use crate::span::Span;

use std::cell::RefCell;
use std::rc::Rc;

use super::{Interpreter, RuntimeResult};

// Pattern matching is still in the main module as it's a cross-cutting concern
impl Interpreter {
    /// Auto-invoke a zero-argument member read without parentheses: a class
    /// method (`is_method`), never a lambda stored in a field.
    fn try_auto_invoke(&mut self, val: Value, span: Span) -> RuntimeResult<Value> {
        // Check built-in type methods (Value::Method)
        if let Value::Method(ref method) = val {
            if is_zero_arg_builtin_method(&method.method_name, &method.receiver) {
                // `method` is already an `Rc<ValueMethod>` — clone the Rc
                // (cheap) instead of deep-copying receiver + name.
                return self.call_method(method.clone(), vec![], span);
            }
            return Ok(val);
        }
        // Check user-defined functions/methods and native functions with 0 required params.
        // Use call_value to properly handle default parameter values.
        let should_auto_invoke = match &val {
            // A lambda is a value: a variable that holds one hands it over, as
            // on the VM (`auto_invocable`). Only a `def` is called by its name.
            Value::Function(func) if func.name == "<lambda>" && !func.is_method => false,
            // For member access, only auto-invoke class methods, not lambda fields
            Value::Function(func) => func.is_method && can_auto_invoke_with_no_args(&val),
            _ => can_auto_invoke_with_no_args(&val),
        };
        if should_auto_invoke {
            return self.call_value(val, vec![], span);
        }
        Ok(val)
    }

    /// Auto-invoke a value read as a member (`builder.count`), with the
    /// member-access rules: for the VM, which resolves some members through
    /// the tree-walker and must then apply the same paren-free convention.
    pub(crate) fn auto_invoke_member(&mut self, val: Value, span: Span) -> RuntimeResult<Value> {
        self.try_auto_invoke(val, span)
    }
}

/// Check if a built-in method can be called with zero arguments.
/// Write field `name` of an instance: what `inst.name = value` and
/// `inst[name] = value` do, on both engines. Refuses a `const` field and, on
/// a model, the `_`-prefixed metadata (`_key`, `_id`, …; `_errors` excepted);
/// a translated field is staged in `_pending_translations` instead of the raw
/// field. The caller checks private/protected access first.
pub(crate) fn set_instance_field(
    inst: &Rc<RefCell<crate::interpreter::value::Instance>>,
    name: &str,
    value: Value,
) -> Result<(), String> {
    // An XML handle has no fields to write: `node.text = s` and
    // `node.name = s` edit the tree, anything else is refused. Both engines
    // reach this (the handle's `const` field keeps the VM off its fast path).
    if let Some(result) =
        crate::interpreter::builtins::xml::value::field_write(&inst.borrow(), name, &value)
    {
        return result;
    }
    if crate::interpreter::domain::value_objects_declared() {
        let inst_ref = inst.borrow();
        crate::interpreter::domain::check_writable(inst, &inst_ref.class, name)?;
    }
    if inst.borrow().class.const_fields.borrow().contains(name) {
        return Err(format!("cannot reassign const field '{}'", name));
    }
    if name.starts_with('_') && name != "_errors" && inst.borrow().class.is_model_subclass() {
        return Err(format!("cannot assign to read-only field '{}'", name));
    }
    let class_name = inst.borrow().class.name.clone();
    if is_translated_field(&class_name, name) {
        // Staged as `_pending_translations.{field}.{locale}`, the locale of
        // the write — not of the later `save`, which may run in another one.
        let locale = crate::interpreter::builtins::i18n::helpers::get_locale();
        crate::interpreter::builtins::model::translated::stage_translation(
            &mut inst.borrow_mut(),
            name,
            &locale,
            value,
        );
        return Ok(());
    }
    let value =
        crate::interpreter::builtins::model::attributes::cast_field(&class_name, name, value);
    inst.borrow_mut().set(name.to_string(), value);
    Ok(())
}

fn is_zero_arg_builtin_method(method_name: &str, receiver: &Value) -> bool {
    super::calls::method_registry::is_zero_arg_method(method_name, receiver)
}

/// Whether `value` is a callable that can be invoked with **no arguments** —
/// the paren-free `<%= now.to_iso %>` / bare-name form.
///
/// A variadic native (`arity: None`) is deliberately *not* included: variadic
/// only means "the runtime does not check the count", and most such natives
/// read `args[0]` directly, so calling one with an empty slice panics. The
/// template renderer used to auto-call every callable unconditionally, which is
/// how `<%= patch %>` reached `patch`'s body with zero arguments and indexed
/// out of bounds. Keep this the single definition of the rule so the renderer
/// and [`Interpreter::try_auto_invoke`] cannot drift apart.
pub(crate) fn can_auto_invoke_with_no_args(value: &Value) -> bool {
    match value {
        Value::Method(method) => is_zero_arg_builtin_method(&method.method_name, &method.receiver),
        Value::Function(func) => func.arity() == 0,
        Value::NativeFunction(func) => func.is_auto_invocable || func.arity == Some(0),
        _ => false,
    }
}

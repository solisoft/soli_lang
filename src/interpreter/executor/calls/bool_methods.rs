//! Bool method call implementations.
//!
//! All bool methods are pure, so the dispatch lives in
//! `call_bool_method_impl`, shared by the tree-walker and the VM
//! (`vm_primitive_methods.rs`).

use crate::error::RuntimeError;
use crate::interpreter::executor::{Interpreter, RuntimeResult};
use crate::interpreter::value::Value;
use crate::span::Span;

impl Interpreter {
    /// Handle bool methods that require arguments.
    pub(crate) fn call_bool_method(
        &mut self,
        b: bool,
        method_name: &str,
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        call_bool_method_impl(b, method_name, &arguments, span)
    }
}

/// Bool method dispatch shared by the tree-walker and the VM.
pub(crate) fn call_bool_method_impl(
    _b: bool,
    method_name: &str,
    arguments: &[Value],
    span: Span,
) -> RuntimeResult<Value> {
    match method_name {
        "is_a?" => is_a(arguments, "bool", span),
        _ => Err(RuntimeError::no_such_property(
            "bool".to_string(),
            method_name.to_string(),
            span,
        )),
    }
}

/// `:name.is_a?("symbol")`, on both engines.
pub(crate) fn call_symbol_method_impl(
    method_name: &str,
    arguments: &[Value],
    span: Span,
) -> RuntimeResult<Value> {
    match method_name {
        "is_a?" => is_a(arguments, "symbol", span),
        _ => Err(RuntimeError::no_such_property(
            "symbol".to_string(),
            method_name.to_string(),
            span,
        )),
    }
}

fn is_a(arguments: &[Value], type_name: &str, span: Span) -> RuntimeResult<Value> {
    if arguments.len() != 1 {
        return Err(RuntimeError::wrong_arity(1, arguments.len(), span));
    }
    let class_name = match &arguments[0] {
        Value::String(s) => s.as_ref(),
        _ => {
            return Err(RuntimeError::type_error(
                "is_a? expects a string argument",
                span,
            ))
        }
    };
    Ok(Value::Bool(
        class_name == type_name || class_name == "object",
    ))
}

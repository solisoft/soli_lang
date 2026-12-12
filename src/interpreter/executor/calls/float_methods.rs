//! Float method call implementations.
//!
//! All float methods are pure, so the dispatch lives in
//! `call_float_method_impl`, shared by the tree-walker and the VM
//! (`vm_primitive_methods.rs`).

use std::cell::RefCell;
use std::rc::Rc;

use crate::error::RuntimeError;
use crate::interpreter::executor::{Interpreter, RuntimeResult};
use crate::interpreter::value::Value;
use crate::span::Span;

impl Interpreter {
    /// Handle float methods that require arguments.
    pub(crate) fn call_float_method(
        &mut self,
        n: f64,
        method_name: &str,
        arguments: Vec<Value>,
        span: Span,
    ) -> RuntimeResult<Value> {
        call_float_method_impl(n, method_name, &arguments, span)
    }
}

/// Float method dispatch shared by the tree-walker and the VM.
pub(crate) fn call_float_method_impl(
    n: f64,
    method_name: &str,
    arguments: &[Value],
    span: Span,
) -> RuntimeResult<Value> {
    match method_name {
        "round" => float_round(n, arguments, span),
        "between?" => float_between(n, arguments, span),
        "clamp" => float_clamp(n, arguments, span),
        "is_a?" => float_is_a(arguments, span),
        "divmod" => {
            if arguments.len() != 1 {
                return Err(RuntimeError::wrong_arity(1, arguments.len(), span));
            }
            let divisor = match &arguments[0] {
                Value::Int(d) if *d != 0 => *d as f64,
                Value::Float(d) if *d != 0.0 => *d,
                Value::Int(_) | Value::Float(_) => {
                    return Err(RuntimeError::type_error("divmod: division by zero", span))
                }
                other => {
                    return Err(RuntimeError::type_error(
                        format!("divmod expects numeric, got {}", other.type_name()),
                        span,
                    ))
                }
            };
            let quotient = (n / divisor).floor();
            Ok(Value::Array(Rc::new(RefCell::new(vec![
                Value::Float(quotient),
                Value::Float(n - quotient * divisor),
            ]))))
        }
        _ => Err(RuntimeError::no_such_property(
            "float".to_string(),
            method_name.to_string(),
            span,
        )),
    }
}

fn float_round(n: f64, arguments: &[Value], span: Span) -> RuntimeResult<Value> {
    if arguments.is_empty() {
        return Ok(Value::Int(n.round() as i64));
    }
    if arguments.len() != 1 {
        return Err(RuntimeError::wrong_arity(1, arguments.len(), span));
    }
    let digits = match &arguments[0] {
        Value::Int(d) => *d,
        _ => {
            return Err(RuntimeError::type_error(
                "round expects an integer argument",
                span,
            ))
        }
    };

    if !n.is_finite() {
        return Ok(Value::Float(n));
    }

    // Round the shortest decimal representation, including subnormals. A
    // fixed-scale Decimal would erase tiny values before rounding. Scientific
    // notation keeps the coefficient to at most 17 digits for every f64.
    let scientific = format!("{:e}", n.abs());
    let Some((mantissa, exponent)) = scientific.split_once('e') else {
        return Ok(Value::Float(n));
    };
    let coefficient = mantissa.replace('.', "");
    let keep = digits.saturating_add(i64::from(exponent.parse::<i32>().unwrap_or_default()) + 1);
    if keep >= coefficient.len() as i64 {
        return Ok(Value::Float(n));
    }
    if keep < 0 {
        return Ok(Value::Float(0.0_f64.copysign(n)));
    }
    let keep = keep as usize;
    let whole = coefficient[..keep].parse::<u64>().unwrap_or(0);
    let rounded = whole + u64::from(coefficient.as_bytes()[keep] >= b'5');
    let value = format!("{rounded}e{}", -digits).parse::<f64>().unwrap_or(n);
    Ok(Value::Float(value.copysign(n)))
}

fn float_between(n: f64, arguments: &[Value], span: Span) -> RuntimeResult<Value> {
    super::int_methods::numeric_between(Value::Float(n), arguments, span)
}

fn float_clamp(n: f64, arguments: &[Value], span: Span) -> RuntimeResult<Value> {
    if arguments.len() != 2 {
        return Err(RuntimeError::wrong_arity(2, arguments.len(), span));
    }
    let min = match &arguments[0] {
        Value::Int(m) => *m as f64,
        Value::Float(m) => *m,
        _ => {
            return Err(RuntimeError::type_error(
                "clamp expects numeric arguments",
                span,
            ))
        }
    };
    let max = match &arguments[1] {
        Value::Int(m) => *m as f64,
        Value::Float(m) => *m,
        _ => {
            return Err(RuntimeError::type_error(
                "clamp expects numeric arguments",
                span,
            ))
        }
    };
    Ok(Value::Float(n.max(min).min(max)))
}

fn float_is_a(arguments: &[Value], span: Span) -> RuntimeResult<Value> {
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
        class_name == "float" || class_name == "numeric" || class_name == "object",
    ))
}

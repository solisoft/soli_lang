//! Binary and unary operator evaluation.
//!
//! The rules of `+ - * / %` and of the four orderings are defined once, by
//! the associated functions [`Interpreter::eval_add`] … [`Interpreter::eval_modulo`]
//! and [`Interpreter::compare_ordered`], which read no interpreter state. Both
//! engines call them: the tree-walker from `evaluate_binary_values`, the VM
//! from the slow arm of each operator (`Vm::op_add` … `op_compare_less_equal`)
//! once its inline Int and Float cases do not apply. So a Decimal, an
//! `Array - Array`, an overflow or a division by zero cannot come out
//! differently on the two engines.

use std::cell::RefCell;
use std::rc::Rc;

use rust_decimal::prelude::ToPrimitive;

use crate::error::RuntimeError;
use crate::interpreter::value::{compare_int_float, Value};
use crate::span::Span;

use super::{Interpreter, RuntimeResult};

/// Compare the exact binary value of a Float with the decimal coefficient.
/// Cross-multiplication also covers subnormals and Decimals outside i64.
pub(crate) fn compare_decimal_float(
    d: rust_decimal::Decimal,
    f: f64,
) -> Option<std::cmp::Ordering> {
    use num_bigint::BigInt;
    if !f.is_finite() {
        return 0.0_f64.partial_cmp(&f);
    }
    if f == 0.0 {
        return Some(d.mantissa().cmp(&0));
    }
    if d.is_zero() {
        return 0.0_f64.partial_cmp(&f);
    }
    let (significand, shift) = finite_float_parts(f);
    let left = BigInt::from(d.mantissa()) << (-shift).max(0) as usize;
    let right = (BigInt::from(significand) * 10_i128.pow(d.scale())) << shift.max(0) as usize;
    Some(left.cmp(&right))
}

/// Exact signed significand and binary exponent, including subnormal values.
pub(crate) fn finite_float_parts(f: f64) -> (i64, i32) {
    debug_assert!(f.is_finite());
    let bits = f.to_bits();
    let exponent = ((bits >> 52) & 0x7ff) as i32;
    let mut significand = (bits & ((1 << 52) - 1)) as i64;
    if exponent != 0 {
        significand |= 1 << 52;
    }
    if f.is_sign_negative() {
        significand = -significand;
    }
    // f = significand * 2^shift.
    let shift = exponent.max(1) - 1023 - 52;
    (significand, shift)
}

/// An ordering operator, as [`Interpreter::compare_ordered`] applies it.
#[derive(Debug, Clone, Copy)]
pub(crate) enum OrdOp {
    Less,
    LessEqual,
}

/// Integer arithmetic that reports overflow instead of wrapping or panicking.
///
/// The release profile does not enable `overflow-checks`, so `+ - *` on `Int`
/// silently **wrapped** in production while panicking in a dev build — the two
/// disagreed, and a quantity or price computed from request data could come out
/// negative with nothing logged. Division was worse: `i64::MIN / -1` panics
/// regardless of profile, because only the zero divisor was checked, and
/// reaching `i64::MIN` takes nothing more than `params["a"] + params["b"]`.
///
/// Every one of these is now an ordinary catchable Soli error.
/// Decimal arithmetic that reports overflow instead of panicking.
///
/// `rust_decimal`'s operators panic on overflow ("Multiplication overflowed").
/// `Money` already used the checked forms; bare `Decimal` did not, so
/// `10000000000.0D * params["qty"]` took the handler down with a panic instead
/// of raising. Same treatment as the Int operators above.
pub(crate) fn decimal_op(
    a: rust_decimal::Decimal,
    op: &str,
    b: rust_decimal::Decimal,
    span: Span,
) -> RuntimeResult<rust_decimal::Decimal> {
    let result = match op {
        "+" => a.checked_add(b),
        "-" => a.checked_sub(b),
        "*" => a.checked_mul(b),
        "/" => a.checked_div(b),
        "%" => a.checked_rem(b),
        _ => None,
    };
    result.ok_or_else(|| RuntimeError::General {
        message: format!("decimal overflow: {a} {op} {b} is out of range for a Decimal"),
        span,
    })
}

pub(crate) fn int_overflow(a: i64, op: &str, b: i64, span: Span) -> RuntimeError {
    RuntimeError::General {
        message: format!(
            "integer overflow: {a} {op} {b} does not fit in an Int (range {}..{})",
            i64::MIN,
            i64::MAX
        ),
        span,
    }
}

/// `-i64::MIN` has no Int either. Unchecked, it came back as `i64::MIN` in a
/// release build and aborted a debug one.
pub(crate) fn int_negate_overflow(n: i64, span: Span) -> RuntimeError {
    RuntimeError::General {
        message: format!(
            "integer overflow: -({n}) does not fit in an Int (range {}..{})",
            i64::MIN,
            i64::MAX
        ),
        span,
    }
}

/// `a..b` whose bounds are not both integers, built or counted through.
pub(crate) fn range_operands_error(
    left: &Value,
    right: &Value,
    excludes_end: bool,
    span: Span,
) -> RuntimeError {
    RuntimeError::type_error(
        format!(
            "{} expects two integers, got {} and {}",
            range_name(excludes_end),
            left.type_name(),
            right.type_name()
        ),
        span,
    )
}

/// How a range is named in an error.
pub(crate) fn range_name(excludes_end: bool) -> &'static str {
    if excludes_end {
        "range (...)"
    } else {
        "range (..)"
    }
}

/// The first integer of `left..right` (or of `left...right`, which leaves its
/// end out) and the one after its last, on both engines.
pub(crate) fn range_bounds(
    left: &Value,
    right: &Value,
    excludes_end: bool,
    span: Span,
) -> RuntimeResult<(i64, i64)> {
    let (Value::Int(start), Value::Int(end)) = (left, right) else {
        return Err(range_operands_error(left, right, excludes_end, span));
    };
    let past_end = if excludes_end {
        *end
    } else {
        end.checked_add(1).ok_or_else(|| {
            RuntimeError::new(
                format!("range (..) cannot include {end}, the largest integer: write `...`"),
                span,
            )
        })?
    };
    Ok((*start, past_end))
}

/// Whether `owner.name << value` writes an association of `owner` rather
/// than pushing onto what `owner.name` reads as.
pub(crate) fn shovels_into_association(
    owner: &Rc<RefCell<crate::interpreter::value::Instance>>,
    name: &str,
) -> bool {
    use crate::interpreter::builtins::model::{get_relation, habtm, RelationType};
    let class = owner.borrow().class.clone();
    if !class.is_model_subclass() {
        return false;
    }
    let add = habtm::to_singular_method_name("add", name);
    habtm::match_habtm_method(&class.name, &add).is_some()
        || get_relation(&class.name, name).is_some_and(|relation| {
            relation.through.is_some() || relation.relation_type == RelationType::HasMany
        })
}

impl Interpreter {
    /// `owner.relation << value`, for an `owner` and a name that
    /// [`shovels_into_association`] accepts: the join row of a HABTM, the
    /// join record of a through relation (counter caches bumped), or the
    /// foreign key of a has_many (incl. `as:` inverses) stamped onto the
    /// record, which is saved. Both engines write through here.
    pub(crate) fn shovel_into_association(
        &mut self,
        inst: &std::rc::Rc<std::cell::RefCell<crate::interpreter::value::Instance>>,
        name: &str,
        right: &Value,
        span: Span,
    ) -> RuntimeResult<()> {
        use crate::interpreter::builtins::model::{get_relation, habtm};
        let class_name = inst.borrow().class.name.clone();
        let method_name = habtm::to_singular_method_name("add", name);
        if let Some(matched) = habtm::match_habtm_method(&class_name, &method_name) {
            return habtm::habtm_add(inst, &matched.relation, std::slice::from_ref(right))
                .map(|_| ())
                .map_err(|e| RuntimeError::new(e, span));
        }
        match get_relation(&class_name, name) {
            Some(relation) if relation.through.is_some() => {
                habtm::through_add(inst, &class_name, &relation, std::slice::from_ref(right))
                    .map(|_| ())
                    .map_err(|e| RuntimeError::new(e, span))
            }
            Some(relation) => self.push_to_has_many(inst, &relation, right, span),
            None => Ok(()),
        }
    }

    /// `owner.posts << post` (has_many, incl. `as:` inverses): stamp the FK
    /// — plus the polymorphic type pair — onto each pushed record and save
    /// it through the regular persist path (validations, callbacks, counter
    /// caches, dirty tracking). Accepts a model instance or an array of
    /// them; a save that fails (validation veto) raises so the push can't
    /// silently no-op.
    fn push_to_has_many(
        &mut self,
        owner: &std::rc::Rc<std::cell::RefCell<crate::interpreter::value::Instance>>,
        relation: &crate::interpreter::builtins::model::RelationDef,
        right: &Value,
        span: Span,
    ) -> RuntimeResult<()> {
        let owner_key = match owner.borrow().get("_key") {
            Some(Value::String(s)) => s.to_string(),
            Some(Value::Int(n)) => n.to_string(),
            _ => {
                return Err(RuntimeError::new(
                    format!(
                        "cannot push to \"{}\": save the owner record first",
                        relation.name
                    ),
                    span,
                ))
            }
        };

        let children: Vec<Value> = match right {
            Value::Array(arr) => arr.borrow().clone(),
            other => vec![other.clone()],
        };

        for child in children {
            let Value::Instance(child_inst) = &child else {
                return Err(RuntimeError::new(
                    format!(
                        "\"{}\" << expects a model instance (or an array of them), got {} — \
create the record first, or use {}.create({{...}})",
                        relation.name,
                        child.type_name(),
                        relation.name
                    ),
                    span,
                ));
            };
            {
                let mut child_mut = child_inst.borrow_mut();
                child_mut.set(
                    relation.foreign_key.clone(),
                    Value::String(owner_key.as_str().into()),
                );
                if let (Some(field), Some(value)) = (
                    &relation.polymorphic_type_field,
                    &relation.polymorphic_type_value,
                ) {
                    child_mut.set(field.clone(), Value::String(value.as_str().into()));
                }
            }
            let result = self.save_model_instance(&child, span)?;
            if matches!(result, Value::Bool(false)) {
                return Err(RuntimeError::new(
                    format!(
                        "\"{}\" << failed: the record did not save (check its _errors)",
                        relation.name
                    ),
                    span,
                ));
            }
        }
        Ok(())
    }

    /// `left + right`, on both engines (see the module docs).
    pub(crate) fn eval_add(left: &Value, right: &Value, span: Span) -> RuntimeResult<Value> {
        match (left, right) {
            (Value::Array(a), Value::Array(b)) => {
                let a = a.borrow();
                let b = b.borrow();
                let mut result = Vec::with_capacity(a.len() + b.len());
                result.extend_from_slice(&a);
                result.extend_from_slice(&b);
                Ok(Value::Array(Rc::new(RefCell::new(result))))
            }
            (Value::Int(a), Value::Int(b)) => match a.checked_add(*b) {
                Some(sum) => Ok(Value::Int(sum)),
                None => Err(int_overflow(*a, "+", *b, span)),
            },
            (Value::Float(a), Value::Float(b)) => Ok(Value::Float(a + b)),
            (Value::Int(a), Value::Float(b)) => Ok(Value::Float(*a as f64 + b)),
            (Value::Float(a), Value::Int(b)) => Ok(Value::Float(a + *b as f64)),
            (Value::Decimal(a), Value::Decimal(b)) => {
                use crate::interpreter::value::DecimalValue;
                Ok(Value::Decimal(DecimalValue(
                    decimal_op(a.0, "+", b.0, span)?,
                    std::cmp::max(a.1, b.1),
                )))
            }
            (Value::Decimal(a), Value::Int(b)) => {
                use crate::interpreter::value::DecimalValue;
                let b_dec = rust_decimal::Decimal::from(*b);
                Ok(Value::Decimal(DecimalValue(
                    decimal_op(a.0, "+", b_dec, span)?,
                    a.1,
                )))
            }
            (Value::Int(b), Value::Decimal(a)) => {
                use crate::interpreter::value::DecimalValue;
                let b_dec = rust_decimal::Decimal::from(*b);
                Ok(Value::Decimal(DecimalValue(
                    decimal_op(b_dec, "+", a.0, span)?,
                    a.1,
                )))
            }
            (Value::Decimal(a), Value::Float(b)) => {
                Ok(Value::Float(a.value().to_f64().unwrap_or(0.0) + b))
            }
            (Value::Float(a), Value::Decimal(b)) => {
                Ok(Value::Float(a + b.value().to_f64().unwrap_or(0.0)))
            }
            // eco_format! writes straight into a SoliStr (inline for short
            // results) — no intermediate String allocation + copy.
            (Value::String(a), Value::String(b)) => {
                Ok(Value::String(ecow::eco_format!("{}{}", a, b)))
            }
            // A string and anything else: the other side as `Display` writes
            // it, built like an interpolation (itoa/ryu into a sized buffer).
            (Value::String(_), _) | (_, Value::String(_)) => Ok(Value::String(
                crate::interpreter::value::concat_display(left, right),
            )),
            _ => Err(RuntimeError::type_error(
                format!("Cannot add {} and {}", left.type_name(), right.type_name()),
                span,
            )),
        }
    }

    /// `left - right`, on both engines. An array minus an array keeps the
    /// elements of `left` equal to none of `right`'s, by `PartialEq`: an
    /// instance (an enum payload variant too) only matches itself.
    pub(crate) fn eval_subtract(left: &Value, right: &Value, span: Span) -> RuntimeResult<Value> {
        match (left, right) {
            (Value::Array(arr), Value::Array(to_remove)) => {
                let arr = arr.borrow();
                let to_remove = to_remove.borrow();
                let result: Vec<Value> = arr
                    .iter()
                    .filter(|item| !to_remove.contains(item))
                    .cloned()
                    .collect();
                Ok(Value::Array(Rc::new(RefCell::new(result))))
            }
            (Value::Int(a), Value::Int(b)) => match a.checked_sub(*b) {
                Some(diff) => Ok(Value::Int(diff)),
                None => Err(int_overflow(*a, "-", *b, span)),
            },
            (Value::Float(a), Value::Float(b)) => Ok(Value::Float(a - b)),
            (Value::Int(a), Value::Float(b)) => Ok(Value::Float(*a as f64 - b)),
            (Value::Float(a), Value::Int(b)) => Ok(Value::Float(a - *b as f64)),
            (Value::Decimal(a), Value::Decimal(b)) => {
                use crate::interpreter::value::DecimalValue;
                Ok(Value::Decimal(DecimalValue(
                    decimal_op(a.0, "-", b.0, span)?,
                    std::cmp::max(a.1, b.1),
                )))
            }
            (Value::Decimal(a), Value::Int(b)) => {
                use crate::interpreter::value::DecimalValue;
                let b_dec = rust_decimal::Decimal::from(*b);
                Ok(Value::Decimal(DecimalValue(
                    decimal_op(a.0, "-", b_dec, span)?,
                    a.1,
                )))
            }
            (Value::Int(b), Value::Decimal(a)) => {
                use crate::interpreter::value::DecimalValue;
                let b_dec = rust_decimal::Decimal::from(*b);
                Ok(Value::Decimal(DecimalValue(
                    decimal_op(b_dec, "-", a.0, span)?,
                    a.1,
                )))
            }
            (Value::Decimal(a), Value::Float(b)) => {
                Ok(Value::Float(a.value().to_f64().unwrap_or(0.0) - b))
            }
            (Value::Float(a), Value::Decimal(b)) => {
                Ok(Value::Float(a - b.value().to_f64().unwrap_or(0.0)))
            }
            _ => Err(RuntimeError::type_error(
                format!(
                    "Cannot subtract {} from {}",
                    right.type_name(),
                    left.type_name()
                ),
                span,
            )),
        }
    }

    /// `left * right`, on both engines.
    pub(crate) fn eval_multiply(left: &Value, right: &Value, span: Span) -> RuntimeResult<Value> {
        match (left, right) {
            (Value::Int(a), Value::Int(b)) => match a.checked_mul(*b) {
                Some(product) => Ok(Value::Int(product)),
                None => Err(int_overflow(*a, "*", *b, span)),
            },
            (Value::Float(a), Value::Float(b)) => Ok(Value::Float(a * b)),
            (Value::Int(a), Value::Float(b)) => Ok(Value::Float(*a as f64 * b)),
            (Value::Float(a), Value::Int(b)) => Ok(Value::Float(a * *b as f64)),
            (Value::Decimal(a), Value::Decimal(b)) => {
                use crate::interpreter::value::DecimalValue;
                Ok(Value::Decimal(DecimalValue(
                    decimal_op(a.0, "*", b.0, span)?,
                    a.1 + b.1,
                )))
            }
            (Value::Decimal(a), Value::Int(b)) => {
                use crate::interpreter::value::DecimalValue;
                let b_dec = rust_decimal::Decimal::from(*b);
                Ok(Value::Decimal(DecimalValue(
                    decimal_op(a.0, "*", b_dec, span)?,
                    a.1,
                )))
            }
            (Value::Int(b), Value::Decimal(a)) => {
                use crate::interpreter::value::DecimalValue;
                let b_dec = rust_decimal::Decimal::from(*b);
                Ok(Value::Decimal(DecimalValue(
                    decimal_op(b_dec, "*", a.0, span)?,
                    a.1,
                )))
            }
            (Value::Decimal(a), Value::Float(b)) => {
                Ok(Value::Float(a.value().to_f64().unwrap_or(0.0) * b))
            }
            (Value::Float(a), Value::Decimal(b)) => {
                Ok(Value::Float(a * b.value().to_f64().unwrap_or(0.0)))
            }
            (Value::String(s), Value::Int(n)) | (Value::Int(n), Value::String(s)) => {
                // `*n as usize` turned a negative count into `usize::MAX` and a
                // large one into a multi-gigabyte allocation; both took the
                // process down rather than the request.
                let repeated = crate::interpreter::limits::repeat_string(s, *n, "string * count")
                    .map_err(|message| RuntimeError::General { message, span })?;
                Ok(Value::String(repeated.into()))
            }
            _ => Err(RuntimeError::type_error(
                format!(
                    "Cannot multiply {} and {}",
                    left.type_name(),
                    right.type_name()
                ),
                span,
            )),
        }
    }

    /// `left / right`, on both engines. A zero divisor raises only between
    /// numbers; any other pair is the type error.
    pub(crate) fn eval_divide(left: &Value, right: &Value, span: Span) -> RuntimeResult<Value> {
        match (left, right) {
            (Value::Int(a), Value::Int(b)) => {
                if *b == 0 {
                    Err(RuntimeError::division_by_zero(span))
                } else {
                    // `i64::MIN / -1` has no representable result and panics
                    // even with overflow checks off.
                    match a.checked_div(*b) {
                        Some(quotient) => Ok(Value::Int(quotient)),
                        None => Err(int_overflow(*a, "/", *b, span)),
                    }
                }
            }
            (Value::Float(a), Value::Float(b)) => {
                if *b == 0.0 {
                    Err(RuntimeError::division_by_zero(span))
                } else {
                    Ok(Value::Float(a / b))
                }
            }
            (Value::Int(a), Value::Float(b)) => {
                if *b == 0.0 {
                    Err(RuntimeError::division_by_zero(span))
                } else {
                    Ok(Value::Float(*a as f64 / b))
                }
            }
            (Value::Float(a), Value::Int(b)) => {
                if *b == 0 {
                    Err(RuntimeError::division_by_zero(span))
                } else {
                    Ok(Value::Float(a / *b as f64))
                }
            }
            (Value::Decimal(a), Value::Decimal(b)) => {
                use crate::interpreter::value::DecimalValue;
                if b.0.is_zero() {
                    Err(RuntimeError::division_by_zero(span))
                } else {
                    Ok(Value::Decimal(DecimalValue(
                        decimal_op(a.0, "/", b.0, span)?,
                        std::cmp::max(a.1, b.1),
                    )))
                }
            }
            (Value::Decimal(a), Value::Int(b)) => {
                use crate::interpreter::value::DecimalValue;
                if *b == 0 {
                    Err(RuntimeError::division_by_zero(span))
                } else {
                    let b_dec = rust_decimal::Decimal::from(*b);
                    Ok(Value::Decimal(DecimalValue(
                        decimal_op(a.0, "/", b_dec, span)?,
                        a.1,
                    )))
                }
            }
            (Value::Int(b), Value::Decimal(a)) => {
                use crate::interpreter::value::DecimalValue;
                if a.0.is_zero() {
                    Err(RuntimeError::division_by_zero(span))
                } else {
                    let b_dec = rust_decimal::Decimal::from(*b);
                    Ok(Value::Decimal(DecimalValue(
                        decimal_op(b_dec, "/", a.0, span)?,
                        a.1,
                    )))
                }
            }
            _ => Err(RuntimeError::type_error(
                format!(
                    "Cannot divide {} by {}",
                    left.type_name(),
                    right.type_name()
                ),
                span,
            )),
        }
    }

    /// `left % right`, on both engines. A Float remainder by zero, Int or
    /// Float, is NaN, as the native kernels compute it.
    pub(crate) fn eval_modulo(left: &Value, right: &Value, span: Span) -> RuntimeResult<Value> {
        match (left, right) {
            (Value::Int(a), Value::Int(b)) => {
                if *b == 0 {
                    Err(RuntimeError::division_by_zero(span))
                } else {
                    match a.checked_rem(*b) {
                        Some(remainder) => Ok(Value::Int(remainder)),
                        None => Err(int_overflow(*a, "%", *b, span)),
                    }
                }
            }
            (Value::Float(a), Value::Float(b)) => Ok(Value::Float(a % b)),
            (Value::Int(a), Value::Float(b)) => Ok(Value::Float(*a as f64 % b)),
            (Value::Float(a), Value::Int(b)) => Ok(Value::Float(a % *b as f64)),
            (Value::Decimal(a), Value::Decimal(b)) => {
                use crate::interpreter::value::DecimalValue;
                if b.0.is_zero() {
                    Err(RuntimeError::division_by_zero(span))
                } else {
                    // Checked: rust_decimal's `%` panics where `checked_rem`
                    // gives up ("Division overflowed").
                    Ok(Value::Decimal(DecimalValue(
                        decimal_op(a.0, "%", b.0, span)?,
                        std::cmp::max(a.1, b.1),
                    )))
                }
            }
            _ => Err(RuntimeError::type_error(
                format!(
                    "Cannot modulo {} by {}",
                    left.type_name(),
                    right.type_name()
                ),
                span,
            )),
        }
    }

    /// `left <op> right` for `<`, `<=`, `>` and `>=`, on both engines: the VM's
    /// `op_compare_less` / `op_compare_less_equal` call it for whatever their
    /// inline Int and Float arms leave.
    ///
    /// Ints compare exactly (past 2^53 two different Ints round to the same
    /// f64), strings byte by byte, DateTimes by their nanosecond timestamp,
    /// exactly too (as `f64` it rounds to 256 ns, so `a < b`, `a == b` and
    /// `a > b` could all be false). Decimals compare exactly with Ints and other Decimals.
    /// Int/Float comparisons preserve the integer. A NaN orders
    /// with nothing, so every comparison with one is false.
    pub(crate) fn compare_ordered(
        left: &Value,
        op: OrdOp,
        right: &Value,
        span: Span,
    ) -> RuntimeResult<bool> {
        let ordering = match (left, right) {
            (Value::Int(a), Value::Int(b)) => Some(a.cmp(b)),
            (Value::Float(a), Value::Float(b)) => a.partial_cmp(b),
            (Value::Int(a), Value::Float(b)) => compare_int_float(*a, *b),
            (Value::Float(a), Value::Int(b)) => {
                compare_int_float(*b, *a).map(std::cmp::Ordering::reverse)
            }
            // Exactly: through f64, two decimals past ~15 digits were neither
            // < nor > each other (#639).
            (Value::Decimal(a), Value::Decimal(b)) => Some(a.0.cmp(&b.0)),
            (Value::Decimal(a), Value::Int(b)) => Some(a.0.cmp(&(*b).into())),
            (Value::Int(a), Value::Decimal(b)) => Some(b.0.cmp(&(*a).into()).reverse()),
            (Value::Decimal(a), Value::Float(b)) => compare_decimal_float(a.0, *b),
            (Value::Float(a), Value::Decimal(b)) => {
                compare_decimal_float(b.0, *a).map(std::cmp::Ordering::reverse)
            }
            (Value::String(a), Value::String(b)) => Some(a.as_str().cmp(b.as_str())),
            _ => match (left.datetime_ts(), right.datetime_ts()) {
                (Some(a), Some(b)) => Some(a.cmp(&b)),
                _ => {
                    return Err(RuntimeError::type_error(
                        format!(
                            "Cannot compare {} and {}",
                            left.type_name(),
                            right.type_name()
                        ),
                        span,
                    ))
                }
            },
        };
        Ok(ordering.is_some_and(|ordering| match op {
            OrdOp::Less => ordering.is_lt(),
            OrdOp::LessEqual => ordering.is_le(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::interpreter::value::DecimalValue;

    /// `<`, `<=`, `>` and `>=` of `left` against `right` (`a > b` is `b < a`).
    fn order(left: &Value, right: &Value) -> [bool; 4] {
        let cmp =
            |a, op, b| Interpreter::compare_ordered(a, op, b, Span::default()).expect("comparable");
        [
            cmp(left, OrdOp::Less, right),
            cmp(left, OrdOp::LessEqual, right),
            cmp(right, OrdOp::Less, left),
            cmp(right, OrdOp::LessEqual, left),
        ]
    }

    /// Two instants 10 ns apart, 2026-01-01T00:00:00.000000100Z and …110Z.
    /// As `f64` nanoseconds both round to the same value (the step is 256 ns
    /// at this epoch), so the old comparator found `early < late` false and
    /// `early >= late` true while `==` said they differ. The VM always
    /// compared the `i64`.
    #[test]
    fn datetime_ordering_is_exact() {
        let early = Value::DateTime(
            1_767_225_600_000_000_100,
            crate::interpreter::value::DtZone::UTC,
        );
        let late = Value::DateTime(
            1_767_225_600_000_000_110,
            crate::interpreter::value::DtZone::UTC,
        );
        assert_eq!(order(&early, &late), [true, true, false, false]);
        assert_eq!(order(&late, &early), [false, false, true, true]);
        assert_eq!(order(&early, &early), [false, true, false, true]);
    }

    #[test]
    fn nan_compares_false_and_mismatches_raise() {
        let nan = Value::Float(f64::NAN);
        assert_eq!(order(&nan, &Value::Float(1.0)), [false; 4]);
        assert_eq!(order(&Value::Int(1), &nan), [false; 4]);
        let one = Value::Decimal(DecimalValue(rust_decimal::Decimal::ONE, 0));
        assert_eq!(order(&one, &nan), [false; 4]);
        assert_eq!(order(&one, &Value::Int(1)), [false, true, false, true]);
        // 2^53 and 2^53 + 1 are one f64; as Ints they still order.
        let (low, high) = (Value::Int(1 << 53), Value::Int((1 << 53) + 1));
        assert_eq!(order(&low, &high), [true, true, false, false]);
        let (a, b) = (Value::String("a".into()), Value::String("b".into()));
        assert_eq!(order(&a, &b), [true, true, false, false]);

        let array = Value::Array(Rc::new(RefCell::new(vec![Value::Int(1)])));
        let err =
            Interpreter::compare_ordered(&array, OrdOp::Less, &Value::Int(1), Span::default())
                .expect_err("an array does not order against an int");
        assert!(
            err.to_string().contains("Cannot compare array and int"),
            "{err}"
        );
    }
}

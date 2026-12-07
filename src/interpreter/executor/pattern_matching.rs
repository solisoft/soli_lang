//! Pattern matching evaluation.

use crate::interpreter::value::{Instance, StrKey, Value};

use super::Interpreter;

impl Interpreter {}

/// The `index`-th payload field of an enum instance of `variant`, by the
/// variant's declared field order in the synthesized `__enum_variants`
/// static-const metadata map. `None` when the class isn't an enum, the variant
/// carries no such field, or the instance lacks it.
///
/// Shared by the tree-walker and the VM's `EnumPayload`, so both bind the same
/// value. Everything is borrowed: this runs once per bound payload field, and
/// it used to build a `HashKey`, then a `Vec<String>` of every field name, to
/// read one of them.
pub(crate) fn enum_variant_payload(inst: &Instance, variant: &str, index: usize) -> Option<Value> {
    let statics = inst.class.static_fields.borrow();
    let Some(Value::Hash(meta)) = statics.get("__enum_variants") else {
        return None;
    };
    let meta = meta.borrow();
    let Some(Value::Array(fields)) = meta.get(&StrKey(variant)) else {
        return None;
    };
    let fields = fields.borrow();
    // Non-string entries are skipped before indexing, as they always were.
    let name = fields
        .iter()
        .filter_map(|v| match v {
            Value::String(s) => Some(s),
            _ => None,
        })
        .nth(index)?;
    inst.fields.get(name.as_str()).cloned()
}

/// Whether a literal arm (`1 =>`, `"x" =>`, `1.5D =>`) matches `value`, on
/// both engines: the same kind and the same value. `1` does not match `1.0`
/// (the VM compared loosely, so it did there, #639), and a Decimal arm
/// matches an equal Decimal (the tree-walker never matched one).
pub(crate) fn literal_pattern_equal(literal: &Value, value: &Value) -> bool {
    match (literal, value) {
        (Value::Int(a), Value::Int(b)) => a == b,
        (Value::Float(a), Value::Float(b)) => a == b,
        (Value::Int(a), Value::Float(b)) | (Value::Float(b), Value::Int(a)) => *a as f64 == *b,
        (Value::String(a), Value::String(b)) => a == b,
        (Value::Bool(a), Value::Bool(b)) => a == b,
        (Value::Null, Value::Null) => true,
        (Value::Decimal(a), Value::Decimal(b)) => a.0 == b.0,
        _ => false,
    }
}

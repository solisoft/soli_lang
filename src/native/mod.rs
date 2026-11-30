//! Native typed kernels: bridge between `soli-native` (Cranelift) and
//! `solilang`'s `Value` type and `MAX_CALL_DEPTH`.

pub use soli_native::{
    eligibility, enabled, ir, log_level, set_enabled, Decline, KernelId, KernelRef, KernelSet,
    NativeValue,
};

use crate::ast::Program;
use crate::interpreter::value::Value;
use soli_native::ir::Ty;

#[cfg(all(test, feature = "native"))]
mod tests;

impl NativeValue for Value {
    #[inline]
    fn to_native_bits(&self, ty: Ty) -> Option<u64> {
        match (self, ty) {
            (Value::Int(n), Ty::Int) => Some(*n as u64),
            (Value::Float(f), Ty::Float) => Some(f.to_bits()),
            (Value::Bool(b), Ty::Bool) => Some(*b as u64),
            _ => None,
        }
    }

    #[inline]
    fn from_native_bits(ty: Ty, bits: u64) -> Self {
        match ty {
            Ty::Int => Value::Int(bits as i64),
            Ty::Float => Value::Float(f64::from_bits(bits)),
            Ty::Bool => Value::Bool(bits & 0xff != 0),
        }
    }
}

/// Analyse `program` and compile its kernels using the interpreter's
/// `MAX_CALL_DEPTH`.
pub fn analyze_and_compile(
    program: &Program,
    is_builtin: &dyn Fn(&str) -> bool,
) -> Option<KernelSet> {
    soli_native::analyze_and_compile_with_depth(
        program,
        is_builtin,
        crate::interpreter::executor::MAX_CALL_DEPTH as i64,
    )
}

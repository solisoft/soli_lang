//! Native typed kernels: bridge between `soli-native` (Cranelift) and
//! `solilang`'s `Value` type and `MAX_CALL_DEPTH`.

pub use soli_native::{
    eligibility, enabled, ir, log_level, set_enabled, Decline, KernelId, KernelRef, KernelSet,
    NativeValue,
};

use crate::ast::Program;

#[cfg(all(test, feature = "native"))]
mod tests;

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

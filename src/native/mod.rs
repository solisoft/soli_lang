//! Native typed kernels: bridge between `soli-native` (Cranelift) and
//! `solilang`'s `Value` type and `MAX_CALL_DEPTH`.

pub use soli_native::{
    eligibility, enabled, ir, log_level, set_enabled, Decline, KernelId, KernelRef, KernelSet,
    Limits, NativeValue, Receiver,
};

use crate::ast::Program;
use crate::interpreter::value::Value;

#[cfg(all(test, feature = "native"))]
mod tests;

/// Analyse `program` and compile its kernels, which enforce the limits the
/// VM does.
pub fn analyze_and_compile(
    program: &Program,
    is_builtin: &dyn Fn(&str) -> bool,
) -> Option<KernelSet> {
    let limits = Limits {
        max_depth: crate::interpreter::executor::MAX_CALL_DEPTH as i64,
        max_range: i64::try_from(crate::interpreter::limits::max_range_len()).unwrap_or(i64::MAX),
        cells: Value::CELLS,
    };
    soli_native::analyze_and_compile_with_limits(program, is_builtin, limits)
}

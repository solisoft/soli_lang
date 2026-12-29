//! Native typed kernels: bridge between `soli-native` (Cranelift) and
//! `solilang`'s `Value` type, call depth and handler budget.

pub use soli_native::{
    eligibility, enabled, ir, log_level, set_enabled, Bindings, Decline, KernelId, KernelRef,
    KernelSet, Limits, Names, NativeValue, Receiver,
};

use crate::ast::Program;
use crate::interpreter::value::Value;

#[cfg(all(test, feature = "native"))]
mod tests;

/// What every engine enforces, and its kernels with it.
fn limits() -> Limits {
    Limits {
        max_depth: crate::interpreter::executor::MAX_CALL_DEPTH as i64,
        max_range: i64::try_from(crate::interpreter::limits::max_range_len()).unwrap_or(i64::MAX),
        cells: Value::CELLS,
        out_of_time: None,
    }
}

/// Analyse the script `program` and compile its kernels, which enforce the
/// limits the VM does.
pub fn analyze_and_compile(
    program: &Program,
    is_builtin: &dyn Fn(&str) -> bool,
) -> Option<KernelSet> {
    let names = Names {
        is_bound: is_builtin,
        is_assigned: &|_| false,
    };
    soli_native::analyze_and_compile_with_limits(program, &names, limits())
}

/// [`analyze_and_compile`] for a file of an application, whose code runs with
/// a handler budget (`interpreter::deadline`): its kernels keep to it.
/// `is_bound` tells the globals the file finds when it is loaded; assigning
/// one that is not a builtin writes that global.
pub fn analyze_and_compile_app_file(
    program: &Program,
    is_bound: &dyn Fn(&str) -> bool,
) -> Option<KernelSet> {
    let names = Names {
        is_bound,
        is_assigned: &|name| {
            is_bound(name) && !crate::types::runtime_globals::is_shadowable_builtin(name)
        },
    };
    let limits = Limits {
        out_of_time: Some(out_of_time),
        ..limits()
    };
    soli_native::analyze_and_compile_with_limits(program, &names, limits)
}

/// Whether the files of an application get kernels in this process. Not under
/// `soli test` nor for the servers it starts, which record the lines that run
/// and stub methods, nor with a step debugger attached: neither sees inside
/// machine code.
pub fn enabled_for_apps() -> bool {
    enabled()
        && !crate::interpreter::builtins::test_server::is_test_runner_process()
        && !crate::coverage::global_coverage_tracker_installed()
        && !crate::debug::session::attached()
}

/// Asked by a kernel every few thousand turns of its loops.
extern "C" fn out_of_time() -> u32 {
    u32::from(crate::interpreter::deadline::expired_now())
}

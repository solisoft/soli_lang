//! Bytecode VM for Soli — compiles AST to bytecode and executes via a stack-based VM.
//!
//! Used as the default execution engine in `soli serve` production mode.
//! Tree-walking interpreter remains for `--dev` mode and REPL.

pub use soli_core::vm::chunk;
pub(crate) mod ambient;
pub mod compiler;
pub mod compiler_classes;
pub mod compiler_exprs;
pub mod compiler_fold;
pub mod compiler_hoist;
pub mod compiler_literal_arrays;
pub mod compiler_patterns;
pub mod compiler_script_locals;
pub mod compiler_stmts;
pub mod disassembler;
pub mod field_cache;
pub mod global_cache;
pub mod literal_list;
pub mod method_cache;
pub mod method_table;
pub use soli_core::vm::opcode;
pub use soli_core::vm::upvalue;
#[allow(clippy::module_inception)]
pub mod vm;
pub mod vm_array_methods;
pub mod vm_callback_loop;
pub mod vm_calls;
pub mod vm_classes;
mod vm_contracts;
mod vm_debugger;
pub mod vm_domain;
pub mod vm_exceptions;
pub mod vm_hash_methods;
pub mod vm_int_methods;
pub mod vm_primitive_methods;
pub mod vm_string_methods;
pub mod vm_upvalues;
pub mod vm_view_helpers;

#[cfg(test)]
mod deadline_tests;
#[cfg(test)]
mod limits_tests;

pub use chunk::{CompiledModule, FunctionProto};
pub use compiler::Compiler;
pub use disassembler::disassemble;
pub use opcode::Op;
pub use upvalue::VmClosure;
pub use vm::Vm;

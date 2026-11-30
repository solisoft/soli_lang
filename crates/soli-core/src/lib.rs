//! Core runtime types for Solilang: `Value`, `Environment`, `RuntimeError`,
//! diagnostics, bytecode IR (`opcode`, `chunk`, `upvalue`), profiler/debug
//! hooks, redaction, regex cache, and inflection helpers.

pub(crate) use soli_ctx::request_local;
pub(crate) use soli_metrics as metrics;
pub(crate) use soli_native as native;
pub(crate) use soli_platform as platform;
pub(crate) use soli_syntax::{ast, span};
#[cfg(test)]
pub(crate) use soli_syntax::{lexer, parser};

pub mod debug;
pub mod error;
pub mod hooks;
pub mod inflect;
pub mod interpreter;
pub mod local_zone;
pub mod opaque;
pub mod redaction;
pub mod regex_cache;
pub mod vm;

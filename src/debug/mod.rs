//! Engine hooks re-exported from `soli-core`, plus the interactive step-debugger
//! [`session`] bridge.

pub use soli_core::debug::*;

#[cfg(test)]
mod engine_tests;
pub mod retained;
pub mod session;

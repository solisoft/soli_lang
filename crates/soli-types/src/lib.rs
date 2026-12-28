//! Static type checker, generics, type environment, and XML class typing for Solilang.

pub(crate) use soli_core::error;
pub(crate) use soli_syntax::{ast, span};
#[cfg(test)]
pub(crate) use soli_syntax::{lexer, parser};
pub(crate) use soli_xml as xml;

pub mod checker;
pub mod environment;
pub mod generics;
pub mod hooks;
pub mod layered;
pub mod type_repr;
pub mod xml_classes;

pub use checker::TypeChecker;
pub use hooks::RuntimeGlobal;
pub use type_repr::Type;

//! Interpreter module for Solilang.

pub mod adapters;
pub mod builtins;
pub mod domain;
pub mod events;
pub mod executor;

pub use soli_core::interpreter::{
    call_shape, deadline, environment, floats, hidden_class, inline_cache, jsonp, limits,
    mixin_registry, replace, small_map, symbol, taint, value, value_json, value_stringify,
};

pub use environment::Environment;
pub use executor::Interpreter;
pub use hidden_class::{
    HiddenClass, HiddenClassObject, HiddenClassRegistry, HIDDEN_CLASS_REGISTRY,
};
pub use inline_cache::{HiddenClassId, INLINE_CACHE};
pub use symbol::{get_symbol, symbol_string, SymbolId};
pub use value::{unwrap_value, Value};

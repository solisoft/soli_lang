//! Core runtime data structures for the Solilang interpreter and VM.

pub mod call_shape;
pub mod deadline;
pub mod environment;
pub mod floats;
pub mod hidden_class;
pub mod inline_cache;
pub mod jsonp;
pub mod limits;
pub mod mixin_registry;
pub mod replace;
pub mod small_map;
pub mod symbol;
pub mod taint;
pub mod value;
pub mod value_json;
pub mod value_stringify;

pub use environment::Environment;
pub use hidden_class::{
    HiddenClass, HiddenClassObject, HiddenClassRegistry, HIDDEN_CLASS_REGISTRY,
};
pub use inline_cache::{HiddenClassId, INLINE_CACHE};
pub use small_map::SmallMap;
pub use symbol::{get_symbol, symbol_string, SymbolId};
pub use value::{unwrap_value, Value};

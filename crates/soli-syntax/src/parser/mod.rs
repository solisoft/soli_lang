//! Parser module for Solilang.

mod class_constants;
mod contracts;
mod core;
mod declarations;
pub mod expressions;
mod precedence;
mod statements;
mod types;

#[cfg(test)]
mod tests;

pub use self::core::Parser;

pub use contracts::contract_schema;

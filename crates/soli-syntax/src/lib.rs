//! Solilang syntax frontend: source spans, AST, lexer, parser, and syntax errors.

pub mod ast;
pub mod error;
pub mod lexer;
pub mod metrics_hooks;
pub mod parser;
pub mod span;

pub use error::{LexerError, ParserError};
pub use span::Span;

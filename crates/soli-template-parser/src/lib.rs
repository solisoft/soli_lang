//! SLV/ERB template parser, instance-variable analyzer, and declared-props
//! tracking for Solilang.

pub(crate) use soli_ctx::request_local;
pub(crate) use soli_syntax::{ast, lexer};

pub mod declared_props;
pub mod ivars;
pub mod parser;

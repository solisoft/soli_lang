//! Soli source formatter (`soli fmt`).
//!
//! Parses the source into an AST and re-emits it with canonical formatting:
//!   - 2-space indent
//!   - Ruby-style `class X < Y ... end`, `if cond ... end`, `def name ... end`
//!   - Operator spacing normalized (`a + b`, `a == b`)
//!   - Comments preserved at their original line positions
//!
//! **Coverage**: this is Phase 1. Common nodes (let/const/fn/class/if/while/
//! for/return/throw/try/import/export/literals/binary/unary/call/member/
//! array/hash/lambda/match/pipeline/assign/grouping) are canonically
//! formatted. For nodes the printer hasn't learned yet (SDBQL blocks,
//! comprehensions, complex match patterns), we fall back to copying the
//! original source bytes via the AST span — semantics preserved, formatting
//! left untouched on those specific nodes.

pub(crate) use soli_syntax::{ast, lexer, parser, span};

use crate::lexer::Scanner;
use crate::parser::Parser;

mod comments;
mod expressions;
mod migrate;
mod printer;
mod same_program;
mod statements;

#[cfg(test)]
mod tests;

pub use migrate::migrate_legacy_raw_strings;
pub use printer::{Printer, MAX_LINE_LENGTH};

#[derive(Debug)]
pub enum FmtError {
    Lex(String),
    Parse(String),
    /// The formatted text would not be the same program: a formatter bug. The
    /// source must be left as it is.
    Changed(String),
}

impl std::fmt::Display for FmtError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FmtError::Lex(s) => write!(f, "lex error: {}", s),
            FmtError::Parse(s) => write!(f, "parse error: {}", s),
            FmtError::Changed(s) => write!(
                f,
                "not formatted: {} (a `soli fmt` bug; the source is left as it was)",
                s
            ),
        }
    }
}

impl std::error::Error for FmtError {}

/// Format a Soli source string. Returns the canonical formatting.
///
/// The result is parsed again and compared with the source: text that would be
/// another program is an error ([`FmtError::Changed`]), never a result, so no
/// caller can write it over a file.
pub fn format_source(source: &str) -> Result<String, FmtError> {
    let program = parse(source)?;
    let formatted = print(source, &program);
    same_program::check(source, &program, &formatted).map_err(FmtError::Changed)?;
    Ok(formatted)
}

fn parse(source: &str) -> Result<ast::Program, FmtError> {
    let tokens = Scanner::new(source)
        .scan_tokens()
        .map_err(|e| FmtError::Lex(format!("{:?}", e)))?;
    Parser::as_written(tokens)
        .parse()
        .map_err(|e| FmtError::Parse(format!("{:?}", e)))
}

fn print(source: &str, program: &ast::Program) -> String {
    let comments = comments::extract_comments(source);
    let mut printer = Printer::new(source, comments);
    printer.print_program(program);
    printer.finish()
}

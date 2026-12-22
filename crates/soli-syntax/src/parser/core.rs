//! Core parser struct and helper methods.

use crate::ast::*;
use crate::error::ParserError;
use crate::lexer::{Token, TokenKind};
use crate::metrics_hooks;
use crate::span::Span;
use web_time::Instant;

pub type ParseResult<T> = Result<T, ParserError>;

/// Maximum nesting depth for recursively-parsed constructs (expressions,
/// statements, patterns, types). Recursive descent on adversarial input
/// (`((((((...))))))`) would otherwise overflow the stack — which panics
/// without unwinding, so `catch_unwind` fault isolation cannot contain it.
/// 64 leaves headroom below the measured overflow threshold on 2 MB stacks
/// in debug builds (where per-level frames are largest); real-world source
/// nests well under half that.
pub(crate) const MAX_PARSE_DEPTH: usize = 64;

/// The tallest expression or `elsif` chain a program may hold. `1 + 1 + …`,
/// `a.b.c…`, `a ? b : c ? …` and `elsif` nest one level of the tree per term
/// though the source nests nothing, and every walk of the tree (types,
/// compiler, formatter, its drop) recurses once per level: 5,000 terms
/// overflowed an 8 MB stack, which aborts the process. A long list of pieces
/// goes in an array (`parts.join`) and a long chain of tests in a `case` or a
/// hash.
pub(crate) const MAX_TREE_HEIGHT: usize = 1000;

/// The parser for Solilang.
pub struct Parser {
    /// Current construct-nesting depth, guarded by [`MAX_PARSE_DEPTH`].
    pub(crate) depth: usize,
    /// How many links of a chain are being parsed inside one another, guarded
    /// by [`MAX_TREE_HEIGHT`].
    pub(crate) links: usize,
    /// The height of the tallest tree parsed so far in the construct being
    /// parsed (see [`Parser::measured`]).
    pub(crate) height: usize,
    pub(crate) tokens: Vec<Token>,
    pub(crate) current: usize,
    /// When true, trailing `{` blocks are NOT consumed after call expressions.
    /// Set while parsing if/while/for conditions to avoid stealing the statement body.
    pub(crate) no_trailing_brace: bool,
    /// Set while parsing an `if`/`while`/`elsif`/postfix condition. A condition
    /// ends at the end of its line: without this, `if (x < 0)` followed by a body
    /// line beginning `-x` parses as `if ((x < 0) - x)`. (Ruby's rule, and the
    /// same shape as the `rescue` and `[` line checks in `parse_precedence`.)
    pub(crate) condition_context: bool,
    /// When true, a trailing `do … end` block is NOT consumed by a call/member
    /// expression. Set while parsing command-style argument values so the block
    /// binds to the outer command call (`after_transition to: X do … end`)
    /// rather than the argument value (`X`).
    pub(crate) no_trailing_do: bool,
    /// When true, a `rescue` opening a new line ends the current statement so the
    /// enclosing `try`/`begin` body can treat it as a block-form catch clause rather
    /// than a postfix `rescue` modifier. Set only while parsing an end-form try body.
    pub(crate) in_try_body: bool,
    /// How many `class`/`module` declarations enclose the token being parsed;
    /// the outermost one resolves its constants (`class_constants`).
    pub(crate) class_nesting: usize,
    /// Set while parsing the types of `|x: Int|` block and lambda
    /// parameters, whose closing `|` would otherwise read as a union:
    /// there a union is written in parentheses (`|x: (Int | String)|`).
    pub(crate) no_union_type: bool,
    /// The type parameters in scope — of the enclosing `class Box<T>` and
    /// `def f<U>` — so `T` in an annotation parses as `TypeKind::Param`.
    pub(crate) type_params: Vec<String>,
    /// Whether the outermost class resolves its constants (`class_constants`).
    /// Off in [`Parser::as_written`]: `soli fmt` and the editor's symbols
    /// want the source as written, not the tree the engines run.
    pub(crate) resolve_class_constants: bool,
}

impl Parser {
    pub fn new(tokens: Vec<Token>) -> Self {
        Self {
            tokens,
            current: 0,
            depth: 0,
            links: 0,
            height: 0,
            no_trailing_brace: false,
            condition_context: false,
            no_trailing_do: false,
            in_try_body: false,
            class_nesting: 0,
            no_union_type: false,
            type_params: Vec::new(),
            resolve_class_constants: true,
        }
    }

    /// A parser that keeps the tree as written: no class-constant rewriting.
    /// For `soli fmt`, which prints the tree back, and the editor's symbol
    /// table, which points at what the file says — with the rewriting, a
    /// `const SIZE` came out followed by a `static const SIZE` and every bare
    /// `SIZE` as `Box.SIZE`.
    pub fn as_written(tokens: Vec<Token>) -> Self {
        Self {
            resolve_class_constants: false,
            ..Self::new(tokens)
        }
    }

    /// Enter a nesting level for a recursive construct. Errors once
    /// [`MAX_PARSE_DEPTH`] is exceeded instead of overflowing the stack.
    /// Pair with [`Parser::exit_depth`] after the recursive call returns.
    pub(crate) fn enter_depth(&mut self, what: &str) -> ParseResult<()> {
        self.depth += 1;
        if self.depth > MAX_PARSE_DEPTH {
            self.depth -= 1;
            return Err(ParserError::general(
                format!("{what} nested too deeply (max depth {MAX_PARSE_DEPTH})"),
                self.current_span(),
            ));
        }
        Ok(())
    }

    pub(crate) fn exit_depth(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }

    /// Run `parse` with a height of its own, then keep the taller of its tree
    /// and those parsed before it: siblings do not add up. `parse` calls
    /// [`Parser::grow`] for each level it puts on top of what it parsed.
    pub(crate) fn measured<T>(
        &mut self,
        parse: impl FnOnce(&mut Self) -> ParseResult<T>,
    ) -> ParseResult<T> {
        if self.links >= MAX_TREE_HEIGHT {
            return Err(self.too_tall());
        }
        self.links += 1;
        let siblings = std::mem::take(&mut self.height);
        let parsed = parse(self);
        self.links -= 1;
        self.height = self.height.max(siblings);
        parsed
    }

    /// One more level on top of the tree just parsed.
    pub(crate) fn grow(&mut self) -> ParseResult<()> {
        self.height += 1;
        if self.height > MAX_TREE_HEIGHT {
            return Err(self.too_tall());
        }
        Ok(())
    }

    fn too_tall(&self) -> ParserError {
        ParserError::general(
            format!(
                "expression or elsif chain too long (max {MAX_TREE_HEIGHT} links): \
                 build it from an array, a hash or a `case`"
            ),
            self.current_span(),
        )
    }

    /// Parse an expression with trailing brace blocks suppressed.
    /// Used for if/while/for conditions where `{` starts the statement body.
    pub(crate) fn expression_no_trailing_brace(&mut self) -> ParseResult<Expr> {
        let old = self.no_trailing_brace;
        self.no_trailing_brace = true;
        let result = self.expression();
        self.no_trailing_brace = old;
        result
    }

    /// Whether the `{` at the cursor opens a trailing block for the call just
    /// parsed. Inside a condition (`if`/`while`/`for`/`match` head) a bare `{`
    /// is the statement's brace body, but `{ |x| … }` still binds to the call:
    /// a body never starts with `|`, so `if xs.any? { |x| x.done }` is a block.
    pub(crate) fn trailing_brace_block_ahead(&self) -> bool {
        self.check(&TokenKind::LeftBrace)
            && (!self.no_trailing_brace || matches!(self.peek_nth(1).kind, TokenKind::Pipe))
            && !self.looks_like_hash_literal()
    }

    /// Parse a condition: no trailing brace (that is the body), and no operator
    /// continuation onto the next line (that is the body too).
    pub(crate) fn expression_condition(&mut self) -> ParseResult<Expr> {
        let old_brace = self.no_trailing_brace;
        let old_cond = self.condition_context;
        self.no_trailing_brace = true;
        self.condition_context = true;
        let result = self.expression();
        self.no_trailing_brace = old_brace;
        self.condition_context = old_cond;
        result
    }

    /// Parse a condition that may span lines because a delimiter closes it —
    /// the postfix modifiers, where `stmt if cond` has no body to confuse it.
    pub(crate) fn expression_condition_inline(&mut self) -> ParseResult<Expr> {
        let old_cond = self.condition_context;
        self.condition_context = true;
        let result = self.expression();
        self.condition_context = old_cond;
        result
    }

    /// Parse a complete program.
    pub fn parse(&mut self) -> ParseResult<Program> {
        let start = metrics_hooks::enabled().then(Instant::now);
        let mut statements = Vec::new();

        while !self.is_at_end() {
            statements.push(self.declaration()?);
        }

        if let Some(start) = start {
            metrics_hooks::record_parsing(start.elapsed());
        }
        Ok(Program::new(statements))
    }

    // ===== Token manipulation =====

    pub(crate) fn advance(&mut self) -> Token {
        if !self.is_at_end() {
            self.current += 1;
        }
        // `saturating_sub`, because `current` can still be 0 here: at EOF the
        // cursor does not move, so a caller that reaches `advance()` while the
        // stream is already at its Eof token computes `0 - 1`. That underflow
        // panicked the parser on hostile input (found by the `parse_program`
        // fuzz target). The scanner always emits a trailing Eof, so index 0 is
        // always a real token to hand back.
        self.tokens[self.current.saturating_sub(1)].clone()
    }

    pub(crate) fn peek(&self) -> &Token {
        &self.tokens[self.current]
    }

    pub(crate) fn previous(&self) -> &Token {
        // Same underflow as `advance`: nothing precedes the first token.
        &self.tokens[self.current.saturating_sub(1)]
    }

    pub(crate) fn peek_nth(&self, n: usize) -> &Token {
        let index = if self.current + n < self.tokens.len() {
            self.current + n
        } else {
            self.tokens.len() - 1
        };
        &self.tokens[index]
    }

    pub(crate) fn is_at_end(&self) -> bool {
        self.peek().kind == TokenKind::Eof
    }

    pub(crate) fn check(&self, kind: &TokenKind) -> bool {
        if self.is_at_end() {
            false
        } else {
            std::mem::discriminant(&self.peek().kind) == std::mem::discriminant(kind)
        }
    }

    pub(crate) fn check_identifier(&self) -> bool {
        matches!(self.peek().kind, TokenKind::Identifier(_))
    }

    pub(crate) fn match_token(&mut self, kind: &TokenKind) -> bool {
        if self.check(kind) {
            self.advance();
            true
        } else {
            false
        }
    }

    pub(crate) fn expect(&mut self, kind: &TokenKind) -> ParseResult<Token> {
        if self.check(kind) {
            Ok(self.advance())
        } else {
            Err(ParserError::unexpected_token(
                format!("{}", kind),
                format!("{}", self.peek().kind),
                self.current_span(),
            ))
        }
    }

    pub(crate) fn expect_identifier(&mut self) -> ParseResult<String> {
        match &self.peek().kind {
            TokenKind::Identifier(name) => {
                let name = name.clone();
                self.advance();
                Ok(name)
            }
            TokenKind::New => {
                self.advance();
                Ok("new".to_string())
            }
            TokenKind::Match => {
                self.advance();
                Ok("match".to_string())
            }
            TokenKind::Class => {
                self.advance();
                Ok("class".to_string())
            }
            // A keyword only in `import … from "path"` (#813).
            TokenKind::From => {
                self.advance();
                Ok("from".to_string())
            }
            _ => Err(ParserError::unexpected_token(
                "identifier",
                format!("{}", self.peek().kind),
                self.current_span(),
            )),
        }
    }

    pub(crate) fn current_span(&self) -> Span {
        self.peek().span
    }

    pub(crate) fn previous_span(&self) -> Span {
        self.previous().span
    }
}

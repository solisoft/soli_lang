//! Statement parsing: if, while, for, return, blocks.

use crate::ast::*;
use crate::lexer::TokenKind;

use super::core::{ParseResult, Parser};

impl Parser {
    pub(crate) fn statement(&mut self) -> ParseResult<Stmt> {
        self.enter_depth("block")?;
        let result = self.statement_inner();
        self.exit_depth();
        result
    }

    fn statement_inner(&mut self) -> ParseResult<Stmt> {
        if self.at_struct() || self.check(&TokenKind::Class) || self.check(&TokenKind::Module) {
            self.class_declaration()
        } else if self.check(&TokenKind::Fn) && !self.at_lambda() {
            self.function_declaration()
        } else if self.check(&TokenKind::Let) {
            self.let_declaration()
        } else if self.check(&TokenKind::Const) {
            self.const_declaration()
        } else if self.check(&TokenKind::If) {
            self.if_statement()
        } else if self.check(&TokenKind::Unless) {
            self.unless_statement()
        } else if self.check(&TokenKind::Case) {
            self.case_statement()
        } else if self.check(&TokenKind::While) {
            self.while_statement()
        } else if self.check(&TokenKind::For) {
            self.for_statement()
        } else if matches!(&self.peek().kind, TokenKind::Identifier(name) if name == "defer")
            && self.peek_nth(1).span.line == self.current_span().line
            && matches!(
                self.peek_nth(1).kind,
                TokenKind::Do
                    | TokenKind::Identifier(_)
                    | TokenKind::This
                    | TokenKind::Super
                    | TokenKind::SelfKeyword
            )
        {
            self.defer_statement()
        } else if self.check(&TokenKind::Return) {
            self.return_statement()
        } else if self.check(&TokenKind::Break) {
            self.break_statement()
        } else if self.check(&TokenKind::Throw) {
            self.throw_statement()
        } else if self.check(&TokenKind::Try) {
            self.try_statement()
        } else if self.check(&TokenKind::LeftBrace) {
            if self.looks_like_hash_literal() {
                self.expression_statement()
            } else {
                self.block_statement()
            }
        } else if self.check(&TokenKind::Interface) {
            self.interface_declaration()
        } else {
            self.expression_statement()
        }
    }

    pub(super) fn if_statement(&mut self) -> ParseResult<Stmt> {
        let start_span = self.current_span();
        self.expect(&TokenKind::If)?;

        // Parse the whole condition as one expression. Consuming a leading `(`
        // as "parentheses around the condition" instead made the parser stop at
        // the matching `)`, so `if (a ?? "") == ""` reported `Unexpected token
        // '=='` — a guard that reads perfectly and parses fine on the right-hand
        // side of an assignment. `(...)` is just a primary here, so the optional
        // `if (cond)` form still works and can now be followed by an operator.
        let condition = self.expression_condition()?;

        // Optional 'then' keyword
        self.match_token(&TokenKind::Then);

        let then_branch = self.parse_branch_body()?;

        let else_branch = if self.match_token(&TokenKind::End) {
            None
        } else if self.match_token(&TokenKind::Else) {
            Some(self.parse_else_body()?)
        } else if self.check(&TokenKind::Elsif) {
            // Handle elsif as else { if ... }
            Some(Box::new(self.elsif_statement()?))
        } else {
            None
        };

        let span = start_span.merge(&self.previous_span());

        Ok(Stmt::new(
            StmtKind::If {
                condition,
                then_branch,
                else_branch,
            },
            span,
            None,
        ))
    }

    /// `case [subject] (when value[, value…] [then] body)+ [else body] end`.
    /// A `case` followed straight by `when` has no subject; a `when` list
    /// ends at `then` or where its last value ends.
    pub(super) fn case_statement(&mut self) -> ParseResult<Stmt> {
        let start_span = self.current_span();
        self.expect(&TokenKind::Case)?;

        let subject = if self.check(&TokenKind::When) {
            None
        } else {
            Some(self.expression()?)
        };

        let mut whens = Vec::new();
        while self.check(&TokenKind::When) {
            let when_span = self.current_span();
            self.advance();
            let mut patterns = vec![self.expression()?];
            while self.match_token(&TokenKind::Comma) {
                patterns.push(self.expression()?);
            }
            self.match_token(&TokenKind::Then);
            let body = self.case_branch_body()?;
            whens.push(WhenClause {
                patterns,
                body,
                span: when_span.merge(&self.previous_span()),
            });
        }
        if whens.is_empty() {
            return Err(crate::error::ParserError::unexpected_token(
                "`when` after `case`",
                format!("{}", self.peek().kind),
                self.current_span(),
            ));
        }

        let else_branch = if self.match_token(&TokenKind::Else) {
            Some(self.case_branch_body()?)
        } else {
            None
        };
        self.expect(&TokenKind::End)?;

        Ok(Stmt::new(
            StmtKind::Case {
                subject,
                whens,
                else_branch,
            },
            start_span.merge(&self.previous_span()),
            None,
        ))
    }

    /// The statements of a `when` or a `case`'s `else`, up to the next `when`,
    /// `else` or `end` (which the caller reads).
    fn case_branch_body(&mut self) -> ParseResult<Box<Stmt>> {
        let start_span = self.current_span();
        let mut statements = Vec::new();
        while !self.check(&TokenKind::When)
            && !self.check(&TokenKind::Else)
            && !self.check(&TokenKind::End)
            && !self.is_at_end()
        {
            statements.push(self.statement()?);
        }
        Ok(Box::new(Stmt::new(
            StmtKind::Block(statements),
            start_span.merge(&self.previous_span()),
            None,
        )))
    }

    /// Block-form `unless cond ... end`. First-class `StmtKind::Unless`
    /// (the inverse of `if`): the body runs when `cond` is falsy.
    ///
    /// `else` is accepted for symmetry with `if`; `elsif` is not, because
    /// "unless A, else if B" reads as a puzzle rather than a guard — Ruby
    /// rejects `elsif` after `unless` for the same reason.
    pub(super) fn unless_statement(&mut self) -> ParseResult<Stmt> {
        let start_span = self.current_span();
        self.expect(&TokenKind::Unless)?;

        let condition = self.expression_condition()?;

        self.match_token(&TokenKind::Then);
        let then_branch = self.parse_branch_body()?;

        let else_branch = if self.match_token(&TokenKind::End) {
            None
        } else if self.match_token(&TokenKind::Else) {
            Some(self.parse_else_body()?)
        } else {
            None
        };

        let span = start_span.merge(&self.previous_span());

        Ok(Stmt::new(
            StmtKind::Unless {
                condition,
                then_branch,
                else_branch,
            },
            span,
            None,
        ))
    }

    fn elsif_statement(&mut self) -> ParseResult<Stmt> {
        self.measured(|parser| {
            let elsif = parser.elsif_statement_inner()?;
            parser.grow()?;
            Ok(elsif)
        })
    }

    fn elsif_statement_inner(&mut self) -> ParseResult<Stmt> {
        let start_span = self.current_span();
        self.expect(&TokenKind::Elsif)?;

        // Parse the whole condition as one expression. Consuming a leading `(`
        // as "parentheses around the condition" instead made the parser stop at
        // the matching `)`, so `if (a ?? "") == ""` reported `Unexpected token
        // '=='` — a guard that reads perfectly and parses fine on the right-hand
        // side of an assignment. `(...)` is just a primary here, so the optional
        // `if (cond)` form still works and can now be followed by an operator.
        let condition = self.expression_condition()?;

        // Optional 'then' keyword
        self.match_token(&TokenKind::Then);

        let then_branch = self.parse_branch_body()?;

        let else_branch = if self.match_token(&TokenKind::End) {
            None
        } else if self.match_token(&TokenKind::Else) {
            Some(self.parse_else_body()?)
        } else if self.check(&TokenKind::Elsif) {
            // Handle chained elsif
            Some(Box::new(self.elsif_statement()?))
        } else {
            None
        };

        let span = start_span.merge(&self.previous_span());

        Ok(Stmt::new(
            StmtKind::If {
                condition,
                then_branch,
                else_branch,
            },
            span,
            None,
        ))
    }

    fn while_statement(&mut self) -> ParseResult<Stmt> {
        let start_span = self.current_span();
        self.expect(&TokenKind::While)?;

        // Parse the whole condition as one expression. Consuming a leading `(`
        // as "parentheses around the condition" instead made the parser stop at
        // the matching `)`, so `if (a ?? "") == ""` reported `Unexpected token
        // '=='` — a guard that reads perfectly and parses fine on the right-hand
        // side of an assignment. `(...)` is just a primary here, so the optional
        // `if (cond)` form still works and can now be followed by an operator.
        let condition = self.expression_condition()?;

        let body = self.parse_block_body()?;
        let span = start_span.merge(&self.previous_span());

        Ok(Stmt::new(StmtKind::While { condition, body }, span, None))
    }

    fn for_statement(&mut self) -> ParseResult<Stmt> {
        let start_span = self.current_span();
        self.expect(&TokenKind::For)?;

        // Parentheses are optional around the for clause
        let has_paren = self.match_token(&TokenKind::LeftParen);
        let variable = self.expect_identifier()?;

        // Check for optional index variable: "x, i in iter"
        let index_variable = if self.match_token(&TokenKind::Comma) {
            Some(self.expect_identifier()?)
        } else {
            None
        };

        self.expect(&TokenKind::In)?;
        let iterable = if has_paren {
            self.expression()?
        } else {
            self.expression_no_trailing_brace()?
        };
        if has_paren {
            self.expect(&TokenKind::RightParen)?;
        }

        let body = self.parse_block_body()?;
        let span = start_span.merge(&self.previous_span());

        Ok(Stmt::new(
            StmtKind::For {
                variable,
                index_variable,
                iterable,
                body,
            },
            span,
            None,
        ))
    }

    fn break_statement(&mut self) -> ParseResult<Stmt> {
        let start_span = self.current_span();
        self.expect(&TokenKind::Break)?;
        let break_end_line = self.previous_span().line;

        let break_stmt = Stmt::new(
            StmtKind::Break,
            start_span.merge(&self.previous_span()),
            None,
        );

        // Postfix `break if cond` / `break unless cond`, mirroring `return`.
        // Same-line check keeps `break` followed by a block-`if` on the next
        // line from being swallowed as a postfix condition.
        let negate = if self.check(&TokenKind::If) && self.peek().span.line == break_end_line {
            false
        } else if self.check(&TokenKind::Unless) && self.peek().span.line == break_end_line {
            true
        } else {
            self.match_token(&TokenKind::Semicolon);
            return Ok(break_stmt);
        };

        self.advance();
        let has_paren = self.match_token(&TokenKind::LeftParen);
        let cond = self.expression()?;
        if has_paren {
            self.expect(&TokenKind::RightParen)?;
        }
        self.match_token(&TokenKind::Semicolon);
        let span = start_span.merge(&self.previous_span());
        let condition = if negate {
            Expr::new(
                ExprKind::Unary {
                    operator: crate::ast::expr::UnaryOp::Not,
                    operand: Box::new(cond),
                },
                span,
            )
        } else {
            cond
        };

        Ok(Stmt::new(
            StmtKind::If {
                condition,
                then_branch: Box::new(break_stmt),
                else_branch: None,
            },
            span,
            None,
        ))
    }

    fn return_statement(&mut self) -> ParseResult<Stmt> {
        let start_span = self.current_span();
        self.expect(&TokenKind::Return)?;

        // Bare `return` terminates at semicolon, postfix `if`/`unless`, or
        // any token that can't start an expression: `end`, `}`, `else`,
        // `elsif`, `catch`, `finally`, EOF. Otherwise we try to parse a
        // return value. Without this, `return\nend` (a common pattern after
        // dropped semicolons) fails to parse.
        let value = if matches!(
            self.peek().kind,
            TokenKind::Semicolon
                | TokenKind::If
                | TokenKind::Unless
                | TokenKind::End
                | TokenKind::RightBrace
                | TokenKind::Else
                | TokenKind::Elsif
                | TokenKind::When
                | TokenKind::Catch
                | TokenKind::Finally
                | TokenKind::Eof
        ) {
            None
        } else {
            Some(self.expression()?)
        };

        let return_end_line = self.previous_span().line;
        let return_stmt = Stmt::new(
            StmtKind::Return(value),
            start_span.merge(&self.previous_span()),
            None,
        );

        // Check for postfix if: return expr if cond
        if self.check(&TokenKind::If) && self.peek().span.line == return_end_line {
            self.advance();
            // One expression, no leading-paren special case — see `if_statement`.
            // Consuming the `(` here stopped `stmt if (a + 1) == 2` at the `)`.
            let cond = self.expression_condition_inline()?;
            self.match_token(&TokenKind::Semicolon);
            let span = start_span.merge(&self.previous_span());
            return Ok(Stmt::new(
                StmtKind::If {
                    condition: cond,
                    then_branch: Box::new(return_stmt),
                    else_branch: None,
                },
                span,
                None,
            ));
        }

        // Check for postfix unless: return expr unless cond
        if self.check(&TokenKind::Unless) && self.peek().span.line == return_end_line {
            self.advance();
            // One expression, no leading-paren special case — see `if_statement`.
            // Consuming the `(` here stopped `stmt if (a + 1) == 2` at the `)`.
            let cond = self.expression_condition_inline()?;
            self.match_token(&TokenKind::Semicolon);
            let condition_expr = Expr::new(
                ExprKind::Unary {
                    operator: crate::ast::expr::UnaryOp::Not,
                    operand: Box::new(cond),
                },
                start_span.merge(&self.previous_span()),
            );
            let span = start_span.merge(&self.previous_span());
            return Ok(Stmt::new(
                StmtKind::If {
                    condition: condition_expr,
                    then_branch: Box::new(return_stmt),
                    else_branch: None,
                },
                span,
                None,
            ));
        }

        self.match_token(&TokenKind::Semicolon);
        Ok(return_stmt)
    }

    fn throw_statement(&mut self) -> ParseResult<Stmt> {
        let start_span = self.current_span();
        self.expect(&TokenKind::Throw)?;

        let value = self.expression()?;
        let throw_end_line = self.previous_span().line;
        let throw_stmt = Stmt::new(
            StmtKind::Throw(value),
            start_span.merge(&self.previous_span()),
            None,
        );

        if self.check(&TokenKind::If) && self.peek().span.line == throw_end_line {
            self.advance();
            // One expression, no leading-paren special case — see `if_statement`.
            // Consuming the `(` here stopped `stmt if (a + 1) == 2` at the `)`.
            let cond = self.expression_condition_inline()?;
            self.match_token(&TokenKind::Semicolon);
            let span = start_span.merge(&self.previous_span());
            return Ok(Stmt::new(
                StmtKind::If {
                    condition: cond,
                    then_branch: Box::new(throw_stmt),
                    else_branch: None,
                },
                span,
                None,
            ));
        }

        if self.check(&TokenKind::Unless) && self.peek().span.line == throw_end_line {
            self.advance();
            // One expression, no leading-paren special case — see `if_statement`.
            // Consuming the `(` here stopped `stmt if (a + 1) == 2` at the `)`.
            let cond = self.expression_condition_inline()?;
            self.match_token(&TokenKind::Semicolon);
            let condition_expr = Expr::new(
                ExprKind::Unary {
                    operator: crate::ast::expr::UnaryOp::Not,
                    operand: Box::new(cond),
                },
                start_span.merge(&self.previous_span()),
            );
            let span = start_span.merge(&self.previous_span());
            return Ok(Stmt::new(
                StmtKind::If {
                    condition: condition_expr,
                    then_branch: Box::new(throw_stmt),
                    else_branch: None,
                },
                span,
                None,
            ));
        }

        self.match_token(&TokenKind::Semicolon);
        Ok(throw_stmt)
    }

    pub(crate) fn try_statement(&mut self) -> ParseResult<Stmt> {
        use crate::ast::stmt::CatchClause;

        let start_span = self.current_span();
        self.expect(&TokenKind::Try)?;

        // After `try`, a `{` always starts a block body, never a hash literal.
        let uses_braces = self.check(&TokenKind::LeftBrace);

        if uses_braces {
            // Brace syntax: try { ... } catch (TypeName e) { ... } finally { ... }
            let try_block = Box::new(self.block_statement()?);

            let mut catch_clauses = Vec::new();
            while self.match_token(&TokenKind::Catch) || self.match_token(&TokenKind::Rescue) {
                let (type_name, var_name) = self.parse_catch_clause_header()?;
                let body = Box::new(self.block_statement()?);
                catch_clauses.push(CatchClause {
                    type_name,
                    var_name,
                    body,
                });
            }

            let finally_block = if self.match_token(&TokenKind::Finally) {
                Some(Box::new(self.block_statement()?))
            } else {
                None
            };

            let span = start_span.merge(&self.previous_span());
            Ok(Stmt::new(
                StmtKind::Try {
                    try_block,
                    catch_clauses,
                    finally_block,
                },
                span,
                None,
            ))
        } else {
            // End syntax: try ... catch TypeName e ... finally ... end
            // While collecting body statements, a `rescue` that opens a new line is a
            // catch clause, not a postfix modifier on the trailing statement.
            let outer_in_try_body = self.in_try_body;
            self.in_try_body = true;
            let body_start = self.current_span();
            let mut try_stmts = Vec::new();
            while !self.check(&TokenKind::Catch)
                && !self.check(&TokenKind::Rescue)
                && !self.check(&TokenKind::Finally)
                && !self.check(&TokenKind::End)
                && !self.is_at_end()
            {
                try_stmts.push(self.statement()?);
            }
            let try_block = Box::new(Stmt::new(
                StmtKind::Block(try_stmts),
                body_start.merge(&self.previous_span()),
                None,
            ));

            let mut catch_clauses = Vec::new();
            while self.match_token(&TokenKind::Catch) || self.match_token(&TokenKind::Rescue) {
                let (type_name, var_name) = self.parse_catch_clause_header()?;
                let catch_start = self.current_span();
                let mut catch_stmts = Vec::new();
                while !self.check(&TokenKind::Catch)
                    && !self.check(&TokenKind::Rescue)
                    && !self.check(&TokenKind::Finally)
                    && !self.check(&TokenKind::End)
                    && !self.is_at_end()
                {
                    catch_stmts.push(self.statement()?);
                }
                let body = Box::new(Stmt::new(
                    StmtKind::Block(catch_stmts),
                    catch_start.merge(&self.previous_span()),
                    None,
                ));
                catch_clauses.push(CatchClause {
                    type_name,
                    var_name,
                    body,
                });
            }

            let finally_block = if self.match_token(&TokenKind::Finally) {
                let finally_start = self.current_span();
                let mut finally_stmts = Vec::new();
                while !self.check(&TokenKind::End) && !self.is_at_end() {
                    finally_stmts.push(self.statement()?);
                }
                Some(Box::new(Stmt::new(
                    StmtKind::Block(finally_stmts),
                    finally_start.merge(&self.previous_span()),
                    None,
                )))
            } else {
                None
            };

            self.in_try_body = outer_in_try_body;
            self.expect(&TokenKind::End)?;
            let span = start_span.merge(&self.previous_span());
            Ok(Stmt::new(
                StmtKind::Try {
                    try_block,
                    catch_clauses,
                    finally_block,
                },
                span,
                None,
            ))
        }
    }

    /// Parse a catch clause header: `TypeName varName`, `(TypeName varName)`, `varName`, `(varName)`, or nothing.
    /// Returns (type_name, var_name).
    fn parse_catch_clause_header(&mut self) -> ParseResult<(Option<String>, Option<String>)> {
        if self.match_token(&TokenKind::LeftParen) {
            // Paren syntax: (TypeName varName) or (varName)
            let first = self.expect_identifier()?;
            if self.check_identifier() && !self.check(&TokenKind::RightParen) {
                // Two identifiers: (TypeName varName)
                let second = self.expect_identifier()?;
                self.expect(&TokenKind::RightParen)?;
                Ok((Some(first), Some(second)))
            } else {
                // One identifier: (varName)
                self.expect(&TokenKind::RightParen)?;
                Ok((None, Some(first)))
            }
        } else {
            // Bare syntax: must be on the same line as catch
            let catch_line = self.previous_span().line;
            let next_line = self.current_span().line;
            if catch_line == next_line
                && self.check_identifier()
                && !self.check(&TokenKind::LeftBrace)
                && !self.check(&TokenKind::End)
                && !self.check(&TokenKind::Finally)
                && !self.check(&TokenKind::Catch)
                && !self.is_at_end()
            {
                let first = self.expect_identifier()?;
                // Check if there's a second identifier on the same line
                let next_line2 = self.current_span().line;
                if catch_line == next_line2
                    && self.check_identifier()
                    && !self.check(&TokenKind::LeftBrace)
                    && !self.check(&TokenKind::End)
                    && !self.check(&TokenKind::Finally)
                    && !self.check(&TokenKind::Catch)
                    && !self.is_at_end()
                {
                    let second = self.expect_identifier()?;
                    Ok((Some(first), Some(second)))
                } else {
                    Ok((None, Some(first)))
                }
            } else {
                Ok((None, None))
            }
        }
    }

    /// Check if a `{` at statement position starts a hash literal rather than a block.
    /// Peeks ahead without consuming tokens.
    pub(crate) fn looks_like_hash_literal(&self) -> bool {
        match &self.peek_nth(1).kind {
            // {} is empty hash
            TokenKind::RightBrace => true,
            // { "key": ... } — string key followed by colon/arrow starts a hash
            TokenKind::StringLiteral(_) => matches!(
                &self.peek_nth(2).kind,
                TokenKind::Colon | TokenKind::FatArrow
            ),
            // { 42: ... } — number key followed by colon/arrow starts a hash
            TokenKind::IntLiteral(_) | TokenKind::FloatLiteral(_) => matches!(
                &self.peek_nth(2).kind,
                TokenKind::Colon | TokenKind::FatArrow
            ),
            // { name: ... } or { name => ... } — identifier followed by hash separator
            TokenKind::Identifier(_) => matches!(
                &self.peek_nth(2).kind,
                TokenKind::Colon | TokenKind::FatArrow
            ),
            // Anything else (keywords, nested {, etc.) → block
            _ => false,
        }
    }

    fn block_statement(&mut self) -> ParseResult<Stmt> {
        let start_span = self.current_span();
        let statements = self.block_statements()?;
        let span = start_span.merge(&self.previous_span());

        Ok(Stmt::new(StmtKind::Block(statements), span, None))
    }

    pub(crate) fn block_statements(&mut self) -> ParseResult<Vec<Stmt>> {
        // Exact capacity: the AST outlives the parse — shared by every
        // worker for the process's life — so growth slack would be kept.
        self.block_statements_grown().map(|mut list| {
            list.shrink_to_fit();
            list
        })
    }

    fn block_statements_grown(&mut self) -> ParseResult<Vec<Stmt>> {
        self.expect(&TokenKind::LeftBrace)?;

        // A braced block is its own statement scope; the enclosing `begin` body's
        // newline-`rescue` rule must not leak into it (e.g. a nested fn literal).
        let outer_in_try_body = self.in_try_body;
        self.in_try_body = false;

        let mut statements = Vec::new();
        while !self.check(&TokenKind::RightBrace) && !self.is_at_end() {
            statements.push(self.statement()?);
        }

        self.in_try_body = outer_in_try_body;
        self.expect(&TokenKind::RightBrace)?;
        Ok(statements)
    }

    /// Parse an else body, consuming 'end' for multi-line indentation-style bodies.
    /// One-liner else (body on same line as 'else') does NOT consume 'end'.
    fn parse_else_body(&mut self) -> ParseResult<Box<Stmt>> {
        let else_line = self.previous_span().line; // line of the 'else' keyword
        let body_line = self.current_span().line; // line of the first body token
        let is_multiline = body_line != else_line;
        // `else end`: an empty body closed on the same line.
        let empty = self.check(&TokenKind::End);

        let branch = self.parse_branch_body()?;

        // For multi-line else bodies (indentation-style), consume the closing 'end'
        if (is_multiline || empty)
            && !self.check(&TokenKind::Else)
            && !self.check(&TokenKind::Elsif)
        {
            self.match_token(&TokenKind::End);
        }

        Ok(branch)
    }

    /// The body of an `if`/`elsif`/`else`/`unless` branch. An indentation-style
    /// body stops *before* its `end`, `else` or `elsif`, empty or not: the
    /// caller consumes the one `end` that closes the statement. An empty body
    /// used to consume its `end` here, and the caller then took a second one —
    /// the `end` of the enclosing `def` or `for` (an `<% else %>` followed only
    /// by markup, in a view, broke the template's parse). The one `end` it
    /// still takes is the legacy `if c end else …`.
    fn parse_branch_body(&mut self) -> ParseResult<Box<Stmt>> {
        // `if c end else { … }`: an `end` straight after the condition, on its
        // line, is an empty `then`, and the `else`/`elsif` after it belongs to
        // this `if`. On a line of its own the `end` closes this `if`, and an
        // `else` after it is the enclosing `if`'s.
        if self.check(&TokenKind::End)
            && self.peek().span.line == self.previous_span().line
            && matches!(self.peek_nth(1).kind, TokenKind::Else | TokenKind::Elsif)
        {
            self.advance();
            return Ok(Box::new(Stmt::new(
                StmtKind::Block(Vec::new()),
                self.previous_span(),
                None,
            )));
        }
        if self.check(&TokenKind::LeftBrace) && !self.looks_like_hash_literal() {
            self.advance(); // consume {
            let mut statements = Vec::new();
            while !self.check(&TokenKind::RightBrace) && !self.is_at_end() {
                statements.push(self.statement()?);
            }
            self.expect(&TokenKind::RightBrace)?;
            Ok(Box::new(Stmt::new(
                StmtKind::Block(statements),
                self.previous_span(),
                None,
            )))
        } else {
            let mut statements = Vec::new();
            while !self.check(&TokenKind::End)
                && !self.check(&TokenKind::Else)
                && !self.check(&TokenKind::Elsif)
                && !self.is_at_end()
            {
                statements.push(self.statement()?);
            }
            if statements.is_empty() {
                Ok(Box::new(Stmt::new(
                    StmtKind::Block(Vec::new()),
                    self.previous_span(),
                    None,
                )))
            } else {
                Ok(Box::new(Stmt::new(
                    StmtKind::Block(statements),
                    self.previous_span(),
                    None,
                )))
            }
        }
    }

    /// Parse a block body for `for`/`while` loops.
    /// Unlike `parse_branch_body`, this always consumes the closing `end`
    /// for indentation-style blocks. (`if` needs `parse_branch_body` because
    /// it must inspect `else`/`elsif` before consuming `end`.)
    fn parse_block_body(&mut self) -> ParseResult<Box<Stmt>> {
        if self.check(&TokenKind::LeftBrace) && !self.looks_like_hash_literal() {
            self.advance(); // consume {
            let start_span = self.previous_span();
            let mut statements = Vec::new();
            while !self.check(&TokenKind::RightBrace) && !self.is_at_end() {
                statements.push(self.statement()?);
            }
            self.expect(&TokenKind::RightBrace)?;
            Ok(Box::new(Stmt::new(
                StmtKind::Block(statements),
                start_span.merge(&self.previous_span()),
                None,
            )))
        } else {
            let start_span = self.current_span();
            let mut statements = Vec::new();
            while !self.check(&TokenKind::End) && !self.is_at_end() {
                statements.push(self.statement()?);
            }
            self.expect(&TokenKind::End)?;
            Ok(Box::new(Stmt::new(
                StmtKind::Block(statements),
                start_span.merge(&self.previous_span()),
                None,
            )))
        }
    }

    // Contextual so existing calls to defer(...) and properties named
    // defer keep their meaning.
    fn defer_statement(&mut self) -> ParseResult<Stmt> {
        let start = self.advance().span;
        let block = self.match_token(&TokenKind::Do);
        let mut body = Vec::new();
        if block {
            while !self.check(&TokenKind::End) && !self.is_at_end() {
                body.push(self.statement()?);
            }
            self.expect(&TokenKind::End)?;
        } else {
            let expr = self.expression()?;
            let span = expr.span;
            body.push(Stmt::new(StmtKind::Expression(expr), span, None));
        }
        let span = start.merge(&self.previous_span());
        self.match_token(&TokenKind::Semicolon);
        let action = Expr::new(
            ExprKind::Lambda {
                params: Vec::new(),
                return_type: None,
                body: body.into(),
            },
            span,
        );
        Ok(Stmt::new(StmtKind::Defer { action, block }, span, None))
    }

    fn expression_statement(&mut self) -> ParseResult<Stmt> {
        let start_span = self.current_span();
        let expr = self.expression()?;

        // Line of the last token consumed by the expression.
        // Postfix if/unless must be on the same line to avoid stealing
        // a block-level `if`/`unless` from the next line.
        let expr_end_line = self.previous_span().line;

        // Check for postfix if: expr if cond (parentheses optional)
        if self.check(&TokenKind::If) && self.peek().span.line == expr_end_line {
            self.advance(); // consume if
                            // One expression, no leading-paren special case — see `if_statement`.
                            // Consuming the `(` here stopped `stmt if (a + 1) == 2` at the `)`.
            let cond = self.expression()?;

            // Consume optional semicolon for postfix if
            if self.check(&TokenKind::Semicolon) {
                self.advance();
            }

            let span = start_span.merge(&self.previous_span());

            return Ok(Stmt::new(
                StmtKind::If {
                    condition: cond,
                    then_branch: Box::new(Stmt::new(
                        StmtKind::Expression(expr.clone()),
                        expr.span,
                        None,
                    )),
                    else_branch: None,
                },
                span,
                None,
            ));
        }

        // Check for postfix unless: expr unless cond (parentheses optional)
        if self.check(&TokenKind::Unless) && self.peek().span.line == expr_end_line {
            self.advance(); // consume unless
                            // One expression, no leading-paren special case — see `if_statement`.
                            // Consuming the `(` here stopped `stmt if (a + 1) == 2` at the `)`.
            let cond = self.expression()?;

            // Consume optional semicolon for postfix unless
            if self.check(&TokenKind::Semicolon) {
                self.advance();
            }

            let condition_expr = Expr::new(
                ExprKind::Unary {
                    operator: crate::ast::expr::UnaryOp::Not,
                    operand: Box::new(cond),
                },
                start_span.merge(&self.previous_span()),
            );

            let span = start_span.merge(&self.previous_span());

            return Ok(Stmt::new(
                StmtKind::If {
                    condition: condition_expr,
                    then_branch: Box::new(Stmt::new(
                        StmtKind::Expression(expr.clone()),
                        expr.span,
                        None,
                    )),
                    else_branch: None,
                },
                span,
                None,
            ));
        }

        self.match_token(&TokenKind::Semicolon);
        let span = start_span.merge(&self.previous_span());

        Ok(Stmt::new(StmtKind::Expression(expr), span, None))
    }
}

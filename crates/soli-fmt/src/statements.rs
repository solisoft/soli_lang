//! Statement printer.

use crate::ast::expr::{Argument, Expr, ExprKind, InterpolatedPart};

use super::layout::{Layout, Part};
use super::printer::MAX_LINE_LENGTH;

#[derive(Clone, Copy)]
pub(super) enum PostfixIfKind {
    If,
    Unless,
}

/// Decide whether the source bytes at `start` introduce a *block* `if` or a
/// *postfix* `if`/`unless`. We look at the first non-whitespace token: if it
/// is the keyword `if` we're in block form; otherwise the statement begins
/// with an expression and a postfix keyword appears later — find it.
pub(super) fn detect_postfix_if_kind(source: &str, start: usize) -> Option<PostfixIfKind> {
    let bytes = source.as_bytes();
    let len = bytes.len();
    let mut i = start.min(len);
    while i < len && (bytes[i] == b' ' || bytes[i] == b'\t') {
        i += 1;
    }
    if starts_with_keyword(bytes, i, b"if") {
        return None; // block form
    }
    // Postfix form. Walk forward looking for ` if ` / ` unless ` at the top
    // level (depth 0) of brackets/parens/braces — the keyword that turns the
    // expression into the conditional is unbracketed.
    let mut depth: i32 = 0;
    let mut j = i;
    let mut quote: Option<u8> = None;
    while j < len {
        let c = bytes[j];
        if let Some(q) = quote {
            if c == b'\\' && j + 1 < len {
                j += 2;
                continue;
            }
            if c == q {
                quote = None;
            }
            j += 1;
            continue;
        }
        match c {
            b'"' | b'\'' | b'`' => quote = Some(c),
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth -= 1,
            // A comment can say "if" without meaning it. `#{` between braces
            // is a value of an `@sdbql{ … }` block, not a comment.
            b'#' if depth <= 0 || bytes.get(j + 1) != Some(&b'{') => {
                while j < len && bytes[j] != b'\n' {
                    j += 1;
                }
                continue; // let the newline arm below decide
            }
            // A newline ends the statement only where nothing is still
            // open. Inside brackets it is the value wrapping, and the
            // keyword that makes the statement conditional is on the line
            // that closes them:
            //
            //     parts = parts.concat([
            //       muted(extra)
            //     ]) if chosen.length() > shown
            //
            // Stopping at the first newline made that read as a block `if`,
            // which pass 2 then collapsed back to a postfix guard because
            // the printed value fits on one line — `fmt(fmt(x)) != fmt(x)`,
            // and the EUI catalogue failed `fmt_corpus_test` on it.
            b'\n' if depth <= 0 => break,
            b'i' | b'u' if depth == 0 => {
                if starts_with_keyword(bytes, j, b"if") {
                    // Make sure the preceding char is whitespace — avoid
                    // matching identifiers like `i` or `notify`.
                    if j > start && bytes[j - 1].is_ascii_whitespace() {
                        return Some(PostfixIfKind::If);
                    }
                }
                if starts_with_keyword(bytes, j, b"unless")
                    && j > start
                    && bytes[j - 1].is_ascii_whitespace()
                {
                    return Some(PostfixIfKind::Unless);
                }
            }
            _ => {}
        }
        j += 1;
    }
    None
}

fn starts_with_keyword(bytes: &[u8], at: usize, kw: &[u8]) -> bool {
    if at + kw.len() > bytes.len() {
        return false;
    }
    if &bytes[at..at + kw.len()] != kw {
        return false;
    }
    // Word boundary: next byte (if any) must NOT be an identifier char.
    let next = bytes.get(at + kw.len()).copied();
    match next {
        Some(c) => !(c.is_ascii_alphanumeric() || c == b'_'),
        None => true,
    }
}

use crate::ast::stmt::{
    CatchClause, ClassDecl, ConstructorDecl, EnumDecl, FieldDecl, FunctionDecl, ImportDecl,
    ImportSpecifier, InterfaceDecl, MethodDecl, Parameter, Stmt, StmtKind, Visibility, WhenClause,
};

use super::printer::Printer;

impl Printer<'_> {
    pub(super) fn print_stmt(&mut self, stmt: &Stmt) {
        self.flush_comments_before(stmt.span.line_usize());
        // A trailing `# soli-lint-disable-line` would be detached from its
        // target line whenever the formatter alters layout (e.g. breaking a
        // long expression across lines), silently disabling the suppression.
        // Rewrite it as `# soli-lint-disable-next-line` placed just above the
        // statement — same effect, robust against line splits.
        self.rewrite_trailing_lint_disable(stmt.span.line_usize());
        // Reset the postfix-rewrite flag; the if-branch below sets it back
        // to true when we actually rewrite a block-if to postfix form.
        self.last_stmt_rewrote_to_postfix = false;
        // Record this statement's opener line now that its own leading comments
        // are flushed. For a block-bodied statement (`if`/`while`/`for`/`def`/
        // `class`/…) whose body starts with a comment, this keeps
        // `emit_comment`'s blank-line-preservation check measuring the gap from
        // the opener line rather than from the statement *before* the block —
        // otherwise a comment adjacent to the opener spuriously gains a blank
        // line above it. The end line is still recorded after the body prints.
        self.record_emitted_line(stmt.span.line_usize());
        self.print_stmt_kind(stmt);
        self.flush_trailing_comments_on(stmt.span.line_usize());
        let end_line = super::printer::source_end_line(self.source, stmt.span);
        self.record_emitted_line(end_line);
    }

    /// Print the statement without the comment at the end of its line. One of
    /// its lines too long is laid out again, see [`super::layout`]: the whole
    /// of a simple statement, the header of one that has a body.
    fn print_stmt_kind(&mut self, stmt: &Stmt) {
        let comment = self.trailing_comment_width(stmt.span.line_usize());
        match &stmt.kind {
            StmtKind::Expression(expr) => {
                // At statement position, `fn` is a function declaration and
                // requires a name — so a bare `fn(...) { ... }` lambda
                // expression-statement is illegal. Wrap it in parens to keep
                // it an expression. (Common case: implicit-return of an inner
                // lambda from the last statement of an outer lambda body.)
                let wrap = matches!(expr.kind, ExprKind::Lambda { .. });
                self.fit_lines(comment, &mut |p| {
                    if wrap {
                        p.write("(");
                    }
                    p.print_expr(expr);
                    if wrap {
                        p.write(")");
                    }
                });
                self.newline();
            }
            StmtKind::Let {
                name,
                type_annotation,
                initializer,
            } => {
                self.fit_lines(comment, &mut |p| {
                    p.write("let ");
                    p.write(name);
                    if let Some(ty) = type_annotation {
                        p.write(": ");
                        p.write(&format_type(ty));
                    }
                    if let Some(init) = initializer {
                        p.write(" =");
                        p.print_value(init);
                    }
                });
                self.newline();
            }
            StmtKind::Const {
                name,
                type_annotation,
                initializer,
            } => {
                self.fit_lines(comment, &mut |p| {
                    p.write("const ");
                    p.write(name);
                    if let Some(ty) = type_annotation {
                        p.write(": ");
                        p.write(&format_type(ty));
                    }
                    p.write(" =");
                    p.print_value(initializer);
                });
                self.newline();
            }
            StmtKind::Block(stmts) => {
                // Bare blocks `{ ... }` introduce a nested scope (e.g. for
                // variable shadowing). Preserve the braces or the nested
                // scope collapses into the enclosing one.
                self.write("{");
                self.newline();
                self.print_block_body(stmts);
                self.write("}");
                self.newline();
            }
            StmtKind::If {
                condition,
                then_branch,
                else_branch,
            } => {
                // Postfix `expr if cond` / `expr unless cond` lowers to the
                // same StmtKind::If as block `if cond ... end`. Inspect the
                // source bytes at the statement's start to recover the form.
                if let Some(kw) = detect_postfix_if_kind(self.source, stmt.span.start_usize()) {
                    // The source said postfix, but a value that wraps — a
                    // collection the printer breaks, or a line past
                    // MAX_LINE_LENGTH it splits at an operator — strands the
                    // keyword on a later line. Print the block form the
                    // *next* pass would produce anyway. See
                    // `postfix_payload_breaks`.
                    if !postfix_payload_breaks(then_branch)
                        && !self.fits_as_a_block_only(condition, then_branch, kw)
                        && self.try_single_line(|p| {
                            p.print_postfix_if(condition, then_branch, kw, true)
                        })
                    {
                        self.newline();
                    } else {
                        match kw {
                            PostfixIfKind::If => {
                                self.print_if(condition, then_branch, None);
                            }
                            PostfixIfKind::Unless => {
                                let cond = without_desugared_not(condition);
                                self.print_unless(cond, then_branch, None);
                            }
                        }
                        self.maybe_blank_line_after_guard(then_branch, None);
                    }
                } else if self
                    .guard_clause_to_rewrite(stmt, condition, then_branch, else_branch.is_some())
                    .is_some_and(|inner| {
                        // The width estimate can miss a condition the printer
                        // splits; a postfix that wraps would be expanded back
                        // by the next pass, so keep it only on one line.
                        self.try_single_line_within(MAX_LINE_LENGTH, |p| {
                            p.print_postfix_if(condition, inner, PostfixIfKind::If, false)
                        })
                    })
                {
                    // Block form `if cond ... end` with a single guard-style
                    // body collapses to idiomatic postfix `expr if cond`
                    // (already printed by the single-line trial above).
                    self.newline();
                    self.last_stmt_rewrote_to_postfix = true;
                } else {
                    self.print_if(condition, then_branch, else_branch.as_deref());
                    self.maybe_blank_line_after_guard(then_branch, else_branch.as_deref());
                }
            }
            StmtKind::Unless {
                condition,
                then_branch,
                else_branch,
            } => {
                if self
                    .guard_clause_to_rewrite(stmt, condition, then_branch, else_branch.is_some())
                    .is_some_and(|inner| {
                        self.try_single_line_within(MAX_LINE_LENGTH, |p| {
                            p.print_postfix_if(condition, inner, PostfixIfKind::Unless, false)
                        })
                    })
                {
                    self.newline();
                    self.last_stmt_rewrote_to_postfix = true;
                } else {
                    self.print_unless(condition, then_branch, else_branch.as_deref());
                    self.maybe_blank_line_after_guard(then_branch, else_branch.as_deref());
                }
            }
            StmtKind::Case {
                subject,
                whens,
                else_branch,
            } => {
                self.print_case(subject.as_ref(), whens, else_branch.as_deref());
            }
            StmtKind::While { condition, body } => {
                self.print_condition("while", condition);
                self.print_block_or_stmt(body);
                self.write("end");
                self.newline();
            }
            StmtKind::For {
                variable,
                index_variable,
                iterable,
                body,
            } => {
                self.fit_lines(0, &mut |p| {
                    p.write("for ");
                    p.write(variable);
                    if let Some(idx) = index_variable {
                        p.write(", ");
                        p.write(idx);
                    }
                    p.write(" in ");
                    p.without_do_blocks(|p| p.print_expr(iterable));
                });
                self.newline();
                self.print_block_or_stmt(body);
                self.write("end");
                self.newline();
            }
            StmtKind::Return(expr) => {
                self.fit_lines(comment, &mut |p| {
                    p.write("return");
                    if let Some(e) = expr {
                        p.write(" ");
                        p.print_expr(e);
                    }
                });
                self.newline();
            }
            StmtKind::Break => {
                self.write("break");
                self.newline();
            }
            StmtKind::Throw(expr) => {
                self.fit_lines(comment, &mut |p| {
                    p.write("throw ");
                    p.print_expr(expr);
                });
                self.newline();
            }
            StmtKind::Defer { action, block } => {
                if let ExprKind::Lambda { body, .. } = &action.kind {
                    if *block {
                        self.write("defer do");
                        self.newline();
                        self.record_emitted_line(stmt.span.line_usize());
                        let end = super::printer::source_end_line(self.source, stmt.span);
                        self.print_block_body_through(body, Some(end));
                        self.write("end");
                    } else if let StmtKind::Expression(expr) = &body[0].kind {
                        self.fit_lines(comment, &mut |p| {
                            p.write("defer ");
                            p.print_expr(expr);
                        });
                    }
                    self.newline();
                }
            }
            StmtKind::Try {
                try_block,
                catch_clauses,
                finally_block,
            } => {
                self.write("try");
                self.newline();
                self.print_block_or_stmt(try_block);
                for clause in catch_clauses {
                    self.print_catch_clause(clause);
                }
                if let Some(fb) = finally_block {
                    self.write("finally");
                    self.newline();
                    self.print_block_or_stmt(fb);
                }
                self.write("end");
                self.newline();
            }
            StmtKind::Function(decl) => self.print_function_decl(decl, false),
            StmtKind::Class(decl) => self.print_class_decl(decl),
            StmtKind::Enum(decl) => self.print_enum_decl(decl),
            StmtKind::Interface(decl) => self.print_interface_decl(decl),
            StmtKind::Import(decl) => self.print_import_decl(decl),
            StmtKind::Export(inner) => {
                self.write("export ");
                self.print_stmt(inner);
            }
        }
    }

    /// `if cond`, `unless cond`, `while cond`, and the end of its line.
    fn print_condition(&mut self, keyword: &str, condition: &Expr) {
        self.fit_lines(0, &mut |p| {
            p.write(keyword);
            p.write(" ");
            p.in_condition(|p| p.without_do_blocks(|p| p.print_expr(condition)));
        });
        self.newline();
    }

    fn print_elsif(&mut self, condition: &Expr) {
        self.fit_lines(0, &mut |p| {
            p.write("elsif ");
            p.in_condition(|p| p.print_expr(condition));
        });
        self.newline();
    }

    /// Whether `expr if cond` is too long for a line, and `if cond … end` has
    /// no line that is.
    fn fits_as_a_block_only(
        &mut self,
        condition: &Expr,
        then_branch: &Stmt,
        kind: PostfixIfKind,
    ) -> bool {
        if !self.fit.allowed || self.follows("soli-lint-disable-next-line") {
            return false;
        }
        let (keyword, header) = match kind {
            PostfixIfKind::If => ("if", condition),
            PostfixIfKind::Unless => ("unless", without_desugared_not(condition)),
        };
        let moves = self.rehearse(0, |p| {
            p.print_postfix_if(condition, then_branch, kind, true)
        }) > 0
            && self.rehearse(0, |p| {
                p.print_condition(keyword, header);
                p.with_indent(|p| p.print_stmt_kind(then_branch));
            }) == 0;
        self.fit.relaid |= moves;
        moves
    }

    /// Decide whether a block-form `if cond ... end` should be rewritten as
    /// the idiomatic postfix `expr if cond`. Returns the inner statement to
    /// emit on the postfix line, or `None` to keep the block form.
    ///
    /// Conditions for rewrite:
    /// - No `else` / `elsif` branch (postfix has no else form)
    /// - Body is a single Return / Throw / Expression statement
    /// - No comments anywhere inside the block (they'd be detached)
    /// - The resulting postfix line fits within `MAX_LINE_LENGTH`
    fn guard_clause_to_rewrite<'s>(
        &self,
        if_stmt: &Stmt,
        condition: &Expr,
        then_branch: &'s Stmt,
        else_present: bool,
    ) -> Option<&'s Stmt> {
        if else_present {
            return None;
        }
        let inner = match &then_branch.kind {
            StmtKind::Block(stmts) if stmts.len() == 1 => &stmts[0],
            _ => return None,
        };
        if !matches!(
            inner.kind,
            StmtKind::Return(_) | StmtKind::Throw(_) | StmtKind::Expression(_)
        ) {
            return None;
        }
        let start_line = if_stmt.span.line_usize();
        let end_line = super::printer::source_end_line(self.source, if_stmt.span);
        if self.has_comments_in_lines(start_line, end_line + 1) {
            return None;
        }
        // The printer's break heuristics may multi-line a hash/array value
        // (e.g. a 2-pair hash whose value is a `+` concat is forced
        // multi-line). Don't rewrite then — the postfix would degrade to
        // multi-line output. This check is layout-independent so it gives
        // the same answer regardless of whether the source currently has
        // the inner expression collapsed or expanded; using raw source-line
        // counts here would break idempotency (the first pass collapses
        // the inner via hash-inlining, then the second pass would flip
        // to postfix).
        if expr_in_stmt_likely_breaks(inner) {
            return None;
        }
        if expr_likely_breaks(condition) {
            return None;
        }
        // A value printed verbatim across lines strands the postfix keyword
        // after its closing delimiter, producing source that does not parse.
        if stmt_prints_verbatim_newline(inner) || expr_prints_verbatim_newline(condition) {
            return None;
        }
        // Layout-independent width: the inner stmt's span may contain
        // newlines+continuation indent in pass-1 source but be collapsed
        // to one line in pass-2 source. Raw byte width disagrees between
        // passes and breaks idempotency.
        //
        // Cover child spans too: a desugared `unless a || b` is `Not(Or)`,
        // and after the first pass the `!` node's own span is just the
        // bang. Using only `condition.span` then underestimates the line
        // and the second pass rewrites a block the first pass left
        // alone (`google_oauth_service.sl`).
        let cond_w = expr_print_width(condition);
        let inner_w = match &inner.kind {
            StmtKind::Throw(e) => 6 + expr_print_width(e),
            StmtKind::Return(Some(e)) => 7 + expr_print_width(e),
            StmtKind::Return(None) => 6,
            StmtKind::Expression(e) => expr_print_width(e),
            _ => super::expressions::span_inline_width(self.source, stmt_layout_span(inner)),
        };
        let total = self.pending_column() + inner_w + 4 /* " if " */ + cond_w;
        if total > MAX_LINE_LENGTH {
            return None;
        }
        Some(inner)
    }

    /// Emit `expr if cond` / `expr unless cond`. The condition stored on the
    /// AST for `unless` form is `Unary{Not, inner}` (the parser desugars
    /// `expr unless cond` to `if !cond`); we strip that wrapper so the
    /// printed condition is the original `cond`. The caller ends the line.
    fn print_postfix_if(
        &mut self,
        condition: &Expr,
        then_branch: &Stmt,
        kind: PostfixIfKind,
        strip_desugared_not: bool,
    ) {
        // The then_branch is `Stmt::Expression(expr)` — print the inner expr
        // directly (no trailing newline yet), then the keyword and condition.
        match &then_branch.kind {
            StmtKind::Expression(e) => self.print_expr(e),
            StmtKind::Return(opt) => {
                self.write("return");
                if let Some(e) = opt {
                    self.write(" ");
                    self.print_expr(e);
                }
            }
            StmtKind::Throw(e) => {
                self.write("throw ");
                self.print_expr(e);
            }
            StmtKind::Break => self.write("break"),
            // Block-bodied postfix should not exist (parser wraps a single
            // statement in Expression/Return/Throw). Fall back to recursing
            // through `print_stmt` to be safe.
            _ => self.print_stmt(then_branch),
        }
        match kind {
            PostfixIfKind::If => {
                self.write(" if ");
                self.without_do_blocks(|p| p.print_expr(condition));
            }
            PostfixIfKind::Unless => {
                self.write(" unless ");
                // Postfix `expr unless cond` desugars to `If { !cond }`.
                // Block `unless` stores the raw condition — do not strip.
                let cond = if strip_desugared_not {
                    without_desugared_not(condition)
                } else {
                    condition
                };
                self.without_do_blocks(|p| p.print_expr(cond));
            }
        }
    }

    /// `case [subject]`, then each `when` as written: on one line
    /// (`when a, b then value`) when the source has it so and its body is one
    /// expression that fits, else the body indented under it; `else`
    /// likewise; `end`. A `when` with a comment in it keeps the block form: a
    /// one-line trial cannot carry the comment.
    fn print_case(
        &mut self,
        subject: Option<&Expr>,
        whens: &[WhenClause],
        else_branch: Option<&Stmt>,
    ) {
        self.fit_lines(0, &mut |p| {
            p.write("case");
            if let Some(subject) = subject {
                p.write(" ");
                p.without_do_blocks(|p| p.print_expr(subject));
            }
        });
        self.newline();
        for when in whens {
            let source = self.source;
            let inline = single_expression(&when.body).filter(|_| {
                written_on_one_line(source, when.span) && !span_has_comment(source, when.span)
            });
            if inline.is_some_and(|value| {
                self.try_single_line_within(MAX_LINE_LENGTH, |p| {
                    p.print_when_head(&when.patterns);
                    p.write(" then ");
                    p.print_expr(value);
                })
            }) {
                self.newline();
            } else {
                self.fit_lines(0, &mut |p| p.print_when_head(&when.patterns));
                self.newline();
                self.print_block_or_stmt(&when.body);
            }
        }
        if let Some(else_stmt) = else_branch {
            let source = self.source;
            let inline = single_expression(else_stmt).filter(|_| {
                else_on_body_line(source, else_stmt.span)
                    && !span_has_comment(source, else_stmt.span)
            });
            if inline.is_some_and(|value| {
                self.try_single_line_within(MAX_LINE_LENGTH, |p| {
                    p.write("else ");
                    p.print_expr(value);
                })
            }) {
                self.newline();
            } else {
                self.write("else");
                self.newline();
                self.print_block_or_stmt(else_stmt);
            }
        }
        self.write("end");
        self.newline();
    }

    fn print_when_head(&mut self, patterns: &[Expr]) {
        self.write("when ");
        for (i, pattern) in patterns.iter().enumerate() {
            if i > 0 {
                self.write(", ");
            }
            self.without_do_blocks(|p| p.print_expr(pattern));
        }
    }

    fn print_unless(&mut self, condition: &Expr, then_branch: &Stmt, else_branch: Option<&Stmt>) {
        self.print_condition("unless", condition);
        self.print_block_or_stmt(then_branch);
        match else_branch {
            None => {
                self.write("end");
                self.newline();
            }
            Some(else_stmt) => {
                self.write("else");
                self.newline();
                self.print_block_or_stmt(else_stmt);
                self.write("end");
                self.newline();
            }
        }
    }

    fn print_if(&mut self, condition: &Expr, then_branch: &Stmt, else_branch: Option<&Stmt>) {
        // No paren guard here any more. This used to wrap the condition when the
        // body's first statement began with `-`, `+`, `[`, `(` or `.`, because
        // the parser would otherwise continue the condition onto that line and
        // `if x < 0\n  -x\n end` reparsed as `if (x < 0 - x) end`. The parser now
        // ends a condition with its line, so the wrapping is unnecessary — and it
        // was the reason `fmt` was not idempotent: the added parens parsed back as
        // a grouping node, which printed as parens, which got wrapped again.
        self.print_condition("if", condition);
        self.print_block_or_stmt(then_branch);
        match else_branch {
            None => {
                self.write("end");
                self.newline();
            }
            Some(else_stmt) => {
                // `elsif` chain: an `else { if ... }` collapses to `elsif ...`.
                if let StmtKind::If {
                    condition: c2,
                    then_branch: t2,
                    else_branch: e2,
                } = &else_stmt.kind
                {
                    self.print_elsif(c2);
                    self.print_block_or_stmt(t2);
                    self.print_if_tail(e2.as_deref());
                } else {
                    self.write("else");
                    self.newline();
                    self.print_block_or_stmt(else_stmt);
                    self.write("end");
                    self.newline();
                }
            }
        }
    }

    fn print_if_tail(&mut self, else_branch: Option<&Stmt>) {
        match else_branch {
            None => {
                self.write("end");
                self.newline();
            }
            Some(else_stmt) => {
                if let StmtKind::If {
                    condition: c2,
                    then_branch: t2,
                    else_branch: e2,
                } = &else_stmt.kind
                {
                    self.print_elsif(c2);
                    self.print_block_or_stmt(t2);
                    self.print_if_tail(e2.as_deref());
                } else {
                    self.write("else");
                    self.newline();
                    self.print_block_or_stmt(else_stmt);
                    self.write("end");
                    self.newline();
                }
            }
        }
    }

    /// If `then_branch` is a guard clause (one statement that's a `return`,
    /// `throw`, or unconditional flow exit) and there's no `else`, emit a
    /// blank line after the `end` to separate the guard from the rest of
    /// the method body — Ruby/Rails style.
    fn maybe_blank_line_after_guard(&mut self, then_branch: &Stmt, else_branch: Option<&Stmt>) {
        if else_branch.is_some() {
            return;
        }
        if !is_guard_body(then_branch) {
            return;
        }
        self.blank_line();
    }

    fn print_block_or_stmt(&mut self, stmt: &Stmt) {
        if let StmtKind::Block(stmts) = &stmt.kind {
            // Pass the block's own closing line so a comment sitting after the
            // last statement — or a comment that is the *whole* body, as in
            // `rescue` / `# already exists` / `end` — is emitted inside the
            // block instead of escaping past the `end` on the next flush.
            // Record the block's opening line first. The keyword that opens it
            // (`catch e`, `else`) is written by the caller and never recorded,
            // so without this a body-leading comment measures its gap from the
            // statement *above* the keyword and looks like a new paragraph —
            // gaining a blank line on the second pass, i.e. not idempotent.
            //
            // Clamp to the first statement's line: a block's opening can never
            // come *after* its first statement, but the parser does not give
            // every block a span starting at its opening — an `if` body's span
            // line is its *last* statement, where `for` / `while` use the first.
            // Recording the raw value there set `last_emitted_line` past the
            // body, so `comment_fills_gap` saw a phantom comment above every
            // statement and swallowed the author's blank lines inside `if`
            // bodies (`a()` / blank / `b()` came back with the blank deleted).
            let opening_line = stmts.first().map_or(stmt.span.line_usize(), |first| {
                stmt.span.line_usize().min(first.span.line_usize())
            });
            self.record_emitted_line(opening_line);
            let close_line = super::printer::source_end_line(self.source, stmt.span);
            self.print_block_body_through(stmts, Some(close_line));
        } else {
            // Single statement: still indent it as a block body.
            self.with_indent(|p| {
                p.print_stmt(stmt);
                if !p.is_at_line_start() {
                    p.newline();
                }
            });
        }
    }

    fn print_catch_clause(&mut self, clause: &CatchClause) {
        self.write("catch");
        if let Some(ty) = &clause.type_name {
            self.write(" ");
            self.write(ty);
        }
        if let Some(v) = &clause.var_name {
            self.write(" ");
            self.write(v);
        }
        self.newline();
        self.print_block_or_stmt(&clause.body);
    }

    pub(super) fn print_function_decl(&mut self, decl: &FunctionDecl, is_method: bool) {
        // `def` for every *named* function, free-standing or not. `fn` is the
        // lambda keyword; using it for declarations fought the convention the
        // language docs set out (controllers are `def index(req)`) and rewrote
        // hundreds of `def`s in real apps. Interface members are the one
        // exception and the parser insists on `fn` there — see
        // `print_interface_decl`.
        let name = format!("def {}{}", decl.name, type_params(&decl.type_params));
        // Free-standing declarations may omit empty parens (Soli convention:
        // "Optional parentheses for no-param functions"). Methods keep
        // their parens to match the project's `def name() ... end` style.
        // Also keep empty parens when the body's first statement starts
        // with `(` — otherwise the parser would consume that `(` as the
        // parameter list (e.g. `def f` followed by `(x ?? "") == "y"`).
        let parens = !decl.params.is_empty() || is_method || body_starts_with_paren(&decl.body);
        self.print_signature(&name, &decl.params, parens, decl.return_type.as_ref());
        self.newline();
        let close_line = super::printer::source_end_line(self.source, decl.span);
        self.print_block_body_through(&decl.body, Some(close_line));
        self.write("end");
        self.newline();
    }

    fn print_method_decl(&mut self, decl: &MethodDecl) {
        let keyword = if decl.is_static { "static def" } else { "def" };
        let name = format!("{keyword} {}{}", decl.name, type_params(&decl.type_params));
        // Drop empty parens (`def run()` -> `def run`), matching Soli's
        // optional-parens convention for no-arg definitions. Keep them when
        // the body's first statement starts with `(`, or the parser would
        // consume that `(` as the parameter list.
        let parens = !decl.params.is_empty() || body_starts_with_paren(&decl.body);
        self.print_signature(&name, &decl.params, parens, decl.return_type.as_ref());
        self.newline();
        let close_line = super::printer::source_end_line(self.source, decl.span);
        self.print_block_body_through(&decl.body, Some(close_line));
        self.write("end");
        self.newline();
    }

    /// `abstract def area -> Float`: the signature only — its body is the
    /// parser's `throw`, not source.
    fn print_abstract_method(&mut self, decl: &MethodDecl) {
        let name = format!("abstract def {}", decl.name);
        let parens = !decl.params.is_empty();
        self.print_signature(&name, &decl.params, parens, decl.return_type.as_ref());
        self.newline();
    }

    /// `name(params) -> Type`, the parameters a line each when it is too long.
    fn print_signature(
        &mut self,
        name: &str,
        params: &[Parameter],
        parens: bool,
        return_type: Option<&crate::ast::types::TypeAnnotation>,
    ) {
        let returns = return_type.map_or(String::new(), |ty| format!(" -> {}", format_type(ty)));
        self.fit_lines(0, &mut |p| {
            p.write(name);
            if parens {
                p.with_tail(returns.chars().count(), |p| p.print_param_list(params));
            }
            p.write(&returns);
        });
    }

    fn print_constructor_decl(&mut self, decl: &ConstructorDecl) {
        self.print_signature("new", &decl.params, true, None);
        self.newline();
        let close_line = super::printer::source_end_line(self.source, decl.span);
        self.print_block_body_through(&decl.body, Some(close_line));
        self.write("end");
        self.newline();
    }

    pub(super) fn print_param_list(&mut self, params: &[Parameter]) {
        if !self.choosing() || params.is_empty() {
            self.print_params_plain(params);
            return;
        }
        let node = params.as_ptr() as usize;
        let layouts = [Layout::Plain, Layout::List];
        self.choose((node, Part::Parameters), &layouts, &mut |p, layout| {
            if layout == Layout::Plain {
                p.plainly(|p| p.print_params_plain(params));
            } else {
                p.print_items(("(", ")"), params.len(), |p, i| {
                    let more = usize::from(i + 1 < params.len());
                    p.with_tail(more, |p| p.write_param(&params[i]))
                });
            }
        });
    }

    fn print_params_plain(&mut self, params: &[Parameter]) {
        // Estimate inline width and break to multi-line if it would exceed.
        // Mirror `write_param`'s output width — name, `: <Type>` annotation,
        // and ` = <default>` — so long typed signatures actually break instead
        // of overflowing the line-length limit the linter enforces.
        let est: usize = params
            .iter()
            .map(|p| {
                let mut w = p.name.len() + if p.is_block_param { 1 } else { 0 };
                let ty = format_type(&p.type_annotation);
                if !ty.is_empty() && (ty != "Any" || p.type_annotation.span.start != p.span.start) {
                    w += 2 + ty.len();
                }
                if let Some(def) = &p.default_value {
                    w += 3 + super::expressions::ast_inline_width(self.source, def);
                }
                w + 2 // ", " separator
            })
            .sum::<usize>()
            + 2;
        if params.len() > 1 && self.current_column() + est > MAX_LINE_LENGTH {
            self.print_items(("(", ")"), params.len(), |p, i| p.write_param(&params[i]));
        } else {
            self.write("(");
            for (i, p) in params.iter().enumerate() {
                if i > 0 {
                    self.write(", ");
                }
                self.write_param(p);
            }
            self.write(")");
        }
    }

    fn write_param(&mut self, p: &Parameter) {
        if p.is_block_param {
            self.write("&");
        }
        self.write(&p.name);
        let ty_str = format_type(&p.type_annotation);
        if !ty_str.is_empty() && (ty_str != "Any" || p.type_annotation.span.start != p.span.start) {
            self.write(": ");
            self.write(&ty_str);
        }
        if let Some(def) = &p.default_value {
            self.write(" = ");
            self.print_expr(def);
        }
    }

    fn print_class_decl(&mut self, decl: &ClassDecl) {
        if decl.is_abstract {
            self.write("abstract ");
        }
        if decl.is_struct {
            self.write("struct ");
        } else if decl.is_module {
            self.write("module ");
        } else {
            self.write("class ");
        }
        self.write(&decl.name);
        self.write(&type_params(&decl.type_params));
        if let Some(sup) = decl.superclass.as_ref().filter(|_| !decl.is_struct) {
            self.write(" < ");
            self.write(sup);
        }
        if !decl.interfaces.is_empty() {
            self.write(" implements ");
            for (i, iface) in decl.interfaces.iter().enumerate() {
                if i > 0 {
                    self.write(", ");
                }
                self.write(iface);
                // `implements Repo<String>`.
                if let Some(generic) = decl.interface_type_args.iter().find(|g| &g.name == iface) {
                    let args: Vec<String> = generic.args.iter().map(format_type).collect();
                    self.write(&format!("<{}>", args.join(", ")));
                }
            }
        }
        self.newline();
        self.with_indent(|p| {
            // Fields
            for field in &decl.fields {
                p.flush_comments_before(field.span.line_usize());
                p.print_field_decl(field);
            }
            if decl.is_struct {
                p.flush_comments_before(super::printer::source_end_line(p.source, decl.span));
                return;
            }
            if !decl.fields.is_empty() && (!decl.methods.is_empty() || decl.constructor.is_some()) {
                p.blank_line();
            }
            // Constructor
            if let Some(ctor) = &decl.constructor {
                p.flush_comments_before(ctor.span.line_usize());
                p.print_constructor_decl(ctor);
                if !decl.methods.is_empty() {
                    p.blank_line();
                }
            }
            for body in &decl.included_hooks {
                p.write("included do");
                p.newline();
                p.with_indent(|pp| {
                    for s in body {
                        pp.print_stmt(s);
                    }
                });
                p.write("end");
                p.newline();
            }
            for body in &decl.extended_hooks {
                p.write("extended do");
                p.newline();
                p.with_indent(|pp| {
                    for s in body {
                        pp.print_stmt(s);
                    }
                });
                p.write("end");
                p.newline();
            }
            if !decl.concern_class_methods.is_empty() {
                p.write("class_methods do");
                p.newline();
                p.with_indent(|pp| {
                    for m in &decl.concern_class_methods {
                        pp.print_method_decl(m);
                    }
                });
                p.write("end");
                p.newline();
            }
            for name in &decl.includes {
                p.write("include ");
                p.write(name);
                p.newline();
            }
            for name in &decl.extends {
                p.write("extend ");
                p.write(name);
                p.newline();
            }
            // Class-level statements (DSL: validates, before_save, etc.)
            for s in &decl.class_statements {
                p.print_stmt(s);
            }
            // Invariants, written back as the call they were parsed from.
            for invariant in &decl.invariants {
                p.flush_comments_before(invariant.span.line_usize());
                p.print_stmt(&invariant_call(invariant));
            }
            if (!decl.class_statements.is_empty() || !decl.invariants.is_empty())
                && !decl.methods.is_empty()
            {
                p.blank_line();
            }
            // Static block — parser requires `static { ... }` (braces, no
            // `end` form). See parser/declarations.rs::parse_static_block.
            if let Some(static_stmts) = &decl.static_block {
                p.write("static {");
                p.newline();
                p.with_indent(|pp| {
                    for s in static_stmts {
                        pp.print_stmt(s);
                    }
                });
                p.write("}");
                p.newline();
                if !decl.methods.is_empty() {
                    p.blank_line();
                }
            }
            // Methods. Visibility is written as Ruby-style sections: a
            // `private` / `protected` / `public` line wherever it changes, so
            // `private def x` and a `private` section both come out the same
            // way — and neither loses its meaning.
            let mut section = Visibility::Public;
            for (i, m) in decl.methods.iter().enumerate() {
                if i > 0 {
                    p.blank_line();
                }
                if m.visibility != section {
                    p.write(match m.visibility {
                        Visibility::Public => "public",
                        Visibility::Private => "private",
                        Visibility::Protected => "protected",
                    });
                    p.newline();
                    p.blank_line();
                    section = m.visibility;
                }
                // Flush comments that sit ABOVE this method declaration
                // so they're emitted as leading comments to the method,
                // not picked up later by `print_stmt` and dropped inside
                // the body before the first statement.
                p.flush_comments_before(m.span.line_usize());
                if decl.abstract_methods.contains(&m.name) {
                    p.print_abstract_method(m);
                } else {
                    p.print_method_decl(m);
                }
            }
            // Nested interfaces and classes, in the order written.
            enum Nested<'a> {
                Interface(&'a InterfaceDecl),
                Class(&'a ClassDecl),
            }
            let mut nested: Vec<(usize, Nested)> = decl
                .nested_interfaces
                .iter()
                .map(|i| (i.span.line_usize(), Nested::Interface(i)))
                .chain(
                    decl.nested_classes
                        .iter()
                        .map(|c| (c.span.line_usize(), Nested::Class(c))),
                )
                .collect();
            nested.sort_by_key(|(line, _)| *line);
            if !nested.is_empty() {
                p.blank_line();
                for (i, (line, item)) in nested.into_iter().enumerate() {
                    if i > 0 {
                        p.blank_line();
                    }
                    p.flush_comments_before(line);
                    match item {
                        Nested::Interface(interface) => p.print_interface_decl(interface),
                        Nested::Class(class) => {
                            if class.is_private {
                                p.write("private ");
                            }
                            p.print_class_decl(class);
                        }
                    }
                }
            }
            // A comment after the last member is still inside the class: flush
            // it here, indented, or it is written after `end` and belongs to
            // the code below on the next pass.
            p.flush_comments_before(super::printer::source_end_line(p.source, decl.span));
        });
        self.write("end");
        self.newline();
    }

    fn print_enum_decl(&mut self, decl: &EnumDecl) {
        self.write("enum ");
        self.write(&decl.name);
        self.newline();
        self.with_indent(|p| {
            let last = decl.variants.len().saturating_sub(1);
            for (i, variant) in decl.variants.iter().enumerate() {
                p.flush_comments_before(variant.span.line_usize());
                p.write(&variant.name);
                if !variant.payload.is_empty() {
                    p.write("(");
                    for (j, field) in variant.payload.iter().enumerate() {
                        if j > 0 {
                            p.write(", ");
                        }
                        p.write(&field.name);
                        if let Some(ty) = &field.type_annotation {
                            p.write(": ");
                            p.write(&ty.to_string());
                        }
                    }
                    p.write(")");
                }
                if i != last {
                    p.write(",");
                }
                p.newline();
            }
            // Methods (the "rich" scope).
            if !decl.methods.is_empty() {
                p.blank_line();
                for (i, m) in decl.methods.iter().enumerate() {
                    if i > 0 {
                        p.blank_line();
                    }
                    p.flush_comments_before(m.span.line_usize());
                    p.print_method_decl(m);
                }
            }
        });
        self.write("end");
        self.newline();
    }

    /// Whether the source spells `field` with the `const` keyword, as
    /// opposed to the bare `NAME = value` that is a constant too. With no
    /// source text to read, the keyword (which always re-parses).
    fn field_written_with_const(&self, field: &FieldDecl) -> bool {
        // The span starts at the name; the modifiers are before it, on its line.
        let Some(before) = self.source.get(..field.span.start_usize()) else {
            return true;
        };
        let line_start = before.rfind('\n').map_or(0, |at| at + 1);
        before[line_start..]
            .split_whitespace()
            .any(|word| word == "const")
    }

    fn print_field_decl(&mut self, field: &FieldDecl) {
        let comment = self.trailing_comment_width(field.span.line_usize());
        self.fit_lines(comment, &mut |p| p.print_field(field));
        self.newline();
    }

    fn print_field(&mut self, field: &FieldDecl) {
        match field.visibility {
            Visibility::Public => {}
            Visibility::Private => self.write("private "),
            Visibility::Protected => self.write("protected "),
        }
        if field.is_static {
            self.write("static ");
        }
        // `NAME = "k"` is a constant without the keyword (#813): keep the
        // spelling the source used.
        if field.is_const && self.field_written_with_const(field) {
            self.write("const ");
        }
        self.write(&field.name);
        // A bare declaration needs a `: Type` annotation (see
        // parser/declarations.rs::parse_field); a const field, or one given
        // its value, may omit it. Always emit the annotation if present,
        // even when it's `Any`, so the output re-parses.
        if let Some(ty) = &field.type_annotation {
            let ty_str = format_type(ty);
            if !ty_str.is_empty() {
                self.write(": ");
                self.write(&ty_str);
            }
        } else if !field.is_const && field.initializer.is_none() {
            // AST has no annotation but parser requires one — emit `Any`
            // as the safest default so the output still parses.
            self.write(": Any");
        }
        if let Some(init) = &field.initializer {
            self.write(" =");
            self.print_value(init);
        }
    }

    fn print_interface_decl(&mut self, decl: &InterfaceDecl) {
        // The `end` form, like a class: `def` signatures, no parentheses for
        // no parameters. The parser also reads `interface X { fn m() }`.
        self.write("interface ");
        self.write(&decl.name);
        self.write(&type_params(&decl.type_params));
        if !decl.extends.is_empty() {
            self.write(" extends ");
            self.write(&decl.extends.join(", "));
        }
        self.newline();
        self.with_indent(|p| {
            for m in &decl.methods {
                let name = format!("def {}", m.name);
                let parens = !m.params.is_empty();
                p.print_signature(&name, &m.params, parens, m.return_type.as_ref());
                p.newline();
            }
        });
        self.write("end");
        self.newline();
    }

    fn print_import_decl(&mut self, decl: &ImportDecl) {
        self.write("import ");
        match &decl.specifier {
            ImportSpecifier::All => {}
            ImportSpecifier::Named(items) => {
                self.write("{ ");
                for (i, it) in items.iter().enumerate() {
                    if i > 0 {
                        self.write(", ");
                    }
                    self.write(&it.name);
                    if let Some(alias) = &it.alias {
                        self.write(" as ");
                        self.write(alias);
                    }
                }
                self.write(" } from ");
            }
            ImportSpecifier::Namespace(name) => {
                self.write("* as ");
                self.write(name);
                self.write(" from ");
            }
        }
        self.write("\"");
        self.write(&decl.path);
        self.write("\"");
        self.newline();
    }
}

/// Heuristic: a body is a "guard clause" if it's a single `return` or `throw`,
/// or a Block containing exactly one such statement.
fn is_guard_body(stmt: &Stmt) -> bool {
    match &stmt.kind {
        StmtKind::Return(_) | StmtKind::Throw(_) => true,
        StmtKind::Block(stmts) => {
            stmts.len() == 1 && matches!(stmts[0].kind, StmtKind::Return(_) | StmtKind::Throw(_))
        }
        StmtKind::Expression(e) => matches!(e.kind, ExprKind::Throw(_)),
        _ => false,
    }
}

/// `<T>` / `<K, V>` after a class or `def` name, or nothing.
fn type_params(names: &[String]) -> String {
    if names.is_empty() {
        String::new()
    } else {
        format!("<{}>", names.join(", "))
    }
}

fn format_type(ty: &crate::ast::types::TypeAnnotation) -> String {
    ty.to_string()
}

/// The condition of a postfix `unless`, which desugars to `if !cond`.
fn without_desugared_not(condition: &Expr) -> &Expr {
    match &condition.kind {
        ExprKind::Unary {
            operator: crate::ast::expr::UnaryOp::Not,
            operand,
        } => operand,
        _ => condition,
    }
}

/// Printed width of `e` from the AST, not from source spans.
///
/// Spans on a desugared `unless` / a `!` token are often just the operator,
/// so `span_inline_width` underestimates and a later fmt pass rewrites a
/// block that the first pass left alone.
fn expr_print_width(e: &Expr) -> usize {
    use crate::ast::expr::UnaryOp;
    match &e.kind {
        ExprKind::StringLiteral(s) => s.len() + 2,
        // Without an arm of its own an interpolated string fell to the
        // `span_inline_width("", …).max(8)` fallback below, which measures
        // nothing (the source is empty there) and reported 8 for any length.
        // `guard_clause_to_rewrite` then thought a long postfix line would fit
        // and emitted one the linter rejects — `soli fmt` producing code that
        // fails `soli lint` on a freshly generated app.
        ExprKind::InterpolatedString(parts) => {
            // Two quotes, plus each literal run, plus `#{` + expr + `}`.
            2 + parts
                .iter()
                .map(|part| match part {
                    crate::ast::expr::InterpolatedPart::Literal(text) => text.len(),
                    crate::ast::expr::InterpolatedPart::Expression(inner) => {
                        3 + expr_print_width(inner)
                    }
                })
                .sum::<usize>()
        }
        ExprKind::IntLiteral(n) => n.to_string().len(),
        ExprKind::FloatLiteral(_) | ExprKind::DecimalLiteral(_) => 8,
        ExprKind::BoolLiteral(true) => 4,
        ExprKind::BoolLiteral(false) => 5,
        ExprKind::Null => 4,
        ExprKind::Variable(name) | ExprKind::Symbol(name) => name.len(),
        ExprKind::Unary {
            operator: UnaryOp::Not,
            operand,
        } => match &operand.kind {
            ExprKind::LogicalOr { .. } | ExprKind::LogicalAnd { .. } | ExprKind::Binary { .. } => {
                3 + expr_print_width(operand)
            }
            ExprKind::Grouping(_) => 1 + expr_print_width(operand),
            _ => 1 + expr_print_width(operand),
        },
        ExprKind::Unary { operand, .. } => 1 + expr_print_width(operand),
        ExprKind::Grouping(inner) => 2 + expr_print_width(inner),
        ExprKind::LogicalOr { left, right } | ExprKind::LogicalAnd { left, right } => {
            expr_print_width(left) + 4 + expr_print_width(right)
        }
        ExprKind::Binary {
            left,
            operator,
            right,
        } => expr_print_width(left) + 1 + operator.to_string().len() + 1 + expr_print_width(right),
        ExprKind::Index { object, index } => expr_print_width(object) + 2 + expr_print_width(index),
        ExprKind::Member { object, name, .. } | ExprKind::SafeMember { object, name, .. } => {
            expr_print_width(object) + 1 + name.len()
        }
        ExprKind::Hash(pairs) => {
            let inner: usize = pairs
                .iter()
                .map(|(k, v)| expr_print_width(k) + 2 + expr_print_width(v))
                .sum();
            let seps = pairs.len().saturating_sub(1) * 2;
            2 + inner + seps
        }
        ExprKind::Call { callee, arguments } => {
            let args: usize = arguments
                .iter()
                .map(|a| match a {
                    Argument::Positional(x) | Argument::Block(x) => expr_print_width(x),
                    Argument::Named(na) => na.name.len() + 2 + expr_print_width(&na.value),
                })
                .sum();
            let seps = arguments.len().saturating_sub(1) * 2;
            expr_print_width(callee) + 2 + args + seps
        }
        _ => super::expressions::span_inline_width("", e.span).max(8),
    }
}

/// Source span covering `e` and every child. The node's own span can be a
/// single operator token (`!` on a desugared `unless`); width checks must
/// count the printed operand too.
fn expr_layout_span(e: &Expr) -> crate::span::Span {
    let mut span = e.span;
    match &e.kind {
        ExprKind::Unary { operand, .. }
        | ExprKind::Grouping(operand)
        | ExprKind::Spread(operand)
        | ExprKind::Throw(operand)
        | ExprKind::Member {
            object: operand, ..
        }
        | ExprKind::SafeMember {
            object: operand, ..
        }
        | ExprKind::QualifiedName {
            qualifier: operand, ..
        } => {
            span = span.merge(&expr_layout_span(operand));
        }
        ExprKind::Binary { left, right, .. }
        | ExprKind::Pipeline { left, right }
        | ExprKind::LogicalAnd { left, right }
        | ExprKind::LogicalOr { left, right }
        | ExprKind::Assign {
            target: left,
            value: right,
        }
        | ExprKind::CompoundAssign {
            target: left,
            value: right,
            ..
        }
        | ExprKind::Rescue {
            expr: left,
            fallback: right,
        }
        | ExprKind::Index {
            object: left,
            index: right,
        } => {
            span = span
                .merge(&expr_layout_span(left))
                .merge(&expr_layout_span(right));
        }
        ExprKind::Call { callee, arguments }
        | ExprKind::New {
            class_expr: callee,
            arguments,
        } => {
            span = span.merge(&expr_layout_span(callee));
            for arg in arguments {
                match arg {
                    Argument::Positional(x) | Argument::Block(x) => {
                        span = span.merge(&expr_layout_span(x));
                    }
                    Argument::Named(na) => {
                        span = span.merge(&expr_layout_span(&na.value));
                    }
                }
            }
        }
        _ => {}
    }
    span
}

fn stmt_layout_span(s: &Stmt) -> crate::span::Span {
    match &s.kind {
        StmtKind::Return(Some(e)) | StmtKind::Throw(e) | StmtKind::Expression(e) => {
            s.span.merge(&expr_layout_span(e))
        }
        _ => s.span,
    }
}

/// True when a postfix guard's payload would be printed across lines.
///
/// Postfix `expr if cond` puts the keyword *after* the value, so a value that
/// wraps strands the `if` on the line following the closing delimiter. That
/// still parses, but [`detect_postfix_if_kind`] only scans the statement's
/// first line, so the next fmt pass no longer recognises the postfix and
/// expands it to a block `if` — `fmt(fmt(x)) != fmt(x)`.
///
/// `guard_clause_to_rewrite` already refuses to *create* one of these via
/// [`expr_likely_breaks`]; this applies the same policy to a postfix that was
/// already written that way in the source, so pass 1 emits what pass 2 would.
///
/// The converse case — a source postfix whose value wraps but which the
/// printer will collapse onto one line — is [`detect_postfix_if_kind`]'s to
/// recognise, and it now does: it reads past a newline while brackets are
/// still open.
pub(super) fn postfix_payload_breaks(then_branch: &Stmt) -> bool {
    match &then_branch.kind {
        StmtKind::Expression(e) | StmtKind::Throw(e) => expr_likely_breaks(e),
        StmtKind::Return(Some(e)) => expr_likely_breaks(e),
        _ => false,
    }
}

/// Mirror the printer's break heuristics for collection literals. Returns
/// true when `e` (or some sub-expression of `e`) is one the printer will
/// emit across multiple lines, regardless of the source's original layout.
/// Used by `guard_clause_to_rewrite` to avoid producing a multi-line postfix
/// `expr if cond` — which parses fine but breaks `detect_postfix_if_kind`'s
/// single-line lookahead on subsequent fmt passes.
pub(super) fn expr_likely_breaks(e: &Expr) -> bool {
    match &e.kind {
        // Matches `print_expr`'s Hash branch: a Hash with 2+ pairs may be
        // emitted multi-line — either unconditionally (> 2 pairs) or once
        // the formatter is past column 30 (the project's tightened
        // threshold). Since we can't predict the post-rewrite column here,
        // be conservative and flag any 2+ pair hash as likely to break.
        ExprKind::Hash(pairs) => {
            if pairs.len() > 1 {
                return true;
            }
            // A one-pair `{k: call(a, b, c)}` is printed across lines once
            // the call is wide. First pass used to keep the `if` block;
            // second pass then collapsed it to postfix (`oauth_tokens`).
            pairs.iter().any(|(k, v)| {
                expr_likely_breaks(k)
                    || expr_likely_breaks(v)
                    || matches!(
                        &v.kind,
                        ExprKind::Call { arguments, .. } if arguments.len() > 1
                    )
            })
        }
        // The Array branch forces multi-line when > 3 elements, or with 3+
        // elements once we're past column 20. Like the Hash case, we can't
        // predict the post-rewrite column from here, so conservatively
        // flag any 3+ element array as likely to break.
        ExprKind::Array(elements) => elements.len() > 2 || elements.iter().any(expr_likely_breaks),
        ExprKind::Block(_) | ExprKind::Lambda { .. } => true,
        ExprKind::Binary { left, right, .. } | ExprKind::Pipeline { left, right } => {
            expr_likely_breaks(left) || expr_likely_breaks(right)
        }
        ExprKind::LogicalAnd { left, right } | ExprKind::LogicalOr { left, right } => {
            expr_likely_breaks(left) || expr_likely_breaks(right)
        }
        ExprKind::Assign { target, value } | ExprKind::CompoundAssign { target, value, .. } => {
            expr_likely_breaks(target) || expr_likely_breaks(value)
        }
        ExprKind::Unary { operand, .. }
        | ExprKind::Grouping(operand)
        | ExprKind::Spread(operand)
        | ExprKind::Throw(operand)
        | ExprKind::Member {
            object: operand, ..
        }
        | ExprKind::SafeMember {
            object: operand, ..
        }
        | ExprKind::QualifiedName {
            qualifier: operand, ..
        } => expr_likely_breaks(operand),
        ExprKind::Index { object, index } => {
            expr_likely_breaks(object) || expr_likely_breaks(index)
        }
        ExprKind::Call { callee, arguments }
        | ExprKind::New {
            class_expr: callee,
            arguments,
        } => {
            expr_likely_breaks(callee)
                || arguments.iter().any(|a| match a {
                    Argument::Positional(x) => expr_likely_breaks(x),
                    Argument::Named(na) => expr_likely_breaks(&na.value),
                    Argument::Block(x) => expr_likely_breaks(x),
                })
        }
        ExprKind::Rescue { expr, fallback } => {
            expr_likely_breaks(expr) || expr_likely_breaks(fallback)
        }
        _ => false,
    }
}

/// True when printing `e` necessarily emits an embedded newline, whatever
/// layout the formatter picks, because it carries a construct copied verbatim
/// out of the source: an `@sdbql{ … }` block (`print_expr`'s `SdqlBlock`
/// branch) or a raw string literal `"""…"""` / `r"…"` (`raw_string_source`).
///
/// A guard-clause rewrite must refuse these. Postfix `expr if cond` puts the
/// keyword *after* the value, so a multi-line value strands the `if` on the
/// line following the closing delimiter — where it no longer parses:
///
/// ```text
/// rows = @sdbql{
///     FOR d IN docs RETURN d
///   } if keys.length() > 0        # Parser error
/// ```
///
/// Unlike a raw source-line count this is layout-independent, so it answers
/// the same on every pass and keeps `fmt` idempotent: verbatim content is by
/// definition unchanged by formatting.
///
/// `StringLiteral` deliberately over-approximates — whether a literal was
/// written raw needs the source, and a non-raw value holding a real newline
/// (`"a\nb"` escapes to one line) is rare. The only cost of a false positive
/// is keeping the block form, which is always valid.
fn expr_prints_verbatim_newline(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::SdqlBlock { query: text, .. } | ExprKind::ZeusBlock { source: text, .. } => {
            text.contains('\n')
        }
        ExprKind::StringLiteral(s) => s.contains('\n'),
        ExprKind::Hash(pairs) => pairs
            .iter()
            .any(|(k, v)| expr_prints_verbatim_newline(k) || expr_prints_verbatim_newline(v)),
        ExprKind::Array(elements) => elements.iter().any(expr_prints_verbatim_newline),
        ExprKind::Binary { left, right, .. }
        | ExprKind::Pipeline { left, right }
        | ExprKind::LogicalAnd { left, right }
        | ExprKind::LogicalOr { left, right } => {
            expr_prints_verbatim_newline(left) || expr_prints_verbatim_newline(right)
        }
        ExprKind::Assign { target, value } | ExprKind::CompoundAssign { target, value, .. } => {
            expr_prints_verbatim_newline(target) || expr_prints_verbatim_newline(value)
        }
        ExprKind::Unary { operand, .. }
        | ExprKind::Grouping(operand)
        | ExprKind::Spread(operand)
        | ExprKind::Throw(operand)
        | ExprKind::Member {
            object: operand, ..
        }
        | ExprKind::SafeMember {
            object: operand, ..
        }
        | ExprKind::QualifiedName {
            qualifier: operand, ..
        } => expr_prints_verbatim_newline(operand),
        ExprKind::Index { object, index } => {
            expr_prints_verbatim_newline(object) || expr_prints_verbatim_newline(index)
        }
        ExprKind::Call { callee, arguments }
        | ExprKind::New {
            class_expr: callee,
            arguments,
        } => {
            expr_prints_verbatim_newline(callee)
                || arguments.iter().any(|a| match a {
                    Argument::Positional(x) | Argument::Block(x) => expr_prints_verbatim_newline(x),
                    Argument::Named(na) => expr_prints_verbatim_newline(&na.value),
                })
        }
        ExprKind::Rescue { expr, fallback } => {
            expr_prints_verbatim_newline(expr) || expr_prints_verbatim_newline(fallback)
        }
        ExprKind::InterpolatedString(parts) => parts.iter().any(|p| match p {
            InterpolatedPart::Literal(s) => s.contains('\n'),
            InterpolatedPart::Expression(x) => expr_prints_verbatim_newline(x),
        }),
        _ => false,
    }
}

/// Same predicate, applied to the expression(s) carried by a guard-clause
/// inner statement.
fn stmt_prints_verbatim_newline(s: &Stmt) -> bool {
    match &s.kind {
        StmtKind::Return(Some(e)) | StmtKind::Throw(e) | StmtKind::Expression(e) => {
            expr_prints_verbatim_newline(e)
        }
        _ => false,
    }
}

/// Same predicate, applied to the expression(s) carried by a guard-clause
/// inner statement (`return`, `throw`, or a bare expression).
fn expr_in_stmt_likely_breaks(s: &Stmt) -> bool {
    match &s.kind {
        StmtKind::Return(Some(e)) | StmtKind::Throw(e) | StmtKind::Expression(e) => {
            expr_likely_breaks(e)
        }
        StmtKind::Return(None) => false,
        _ => true,
    }
}

fn body_starts_with_paren(body: &[Stmt]) -> bool {
    fn expr_starts_with_paren(e: &Expr) -> bool {
        match &e.kind {
            ExprKind::Grouping(_) => true,
            ExprKind::Binary { left, .. } | ExprKind::Pipeline { left, .. } => {
                expr_starts_with_paren(left)
            }
            ExprKind::Call { callee: inner, .. }
            | ExprKind::Member { object: inner, .. }
            | ExprKind::SafeMember { object: inner, .. }
            | ExprKind::Index { object: inner, .. }
            | ExprKind::QualifiedName {
                qualifier: inner, ..
            } => expr_starts_with_paren(inner),
            ExprKind::Assign { target, .. } | ExprKind::CompoundAssign { target, .. } => {
                expr_starts_with_paren(target)
            }
            ExprKind::Rescue { expr, .. } => expr_starts_with_paren(expr),
            _ => false,
        }
    }
    match body.first().map(|s| &s.kind) {
        Some(StmtKind::Expression(e)) => expr_starts_with_paren(e),
        _ => false,
    }
}

/// `invariant(:field, "message") { body }` as the statement it was written as.
fn invariant_call(invariant: &crate::ast::stmt::InvariantDecl) -> Stmt {
    let span = invariant.span;
    let mut arguments = Vec::new();
    if let Some(field) = &invariant.field {
        arguments.push(Argument::Positional(Expr::new(
            ExprKind::Symbol(field.clone()),
            span,
        )));
    }
    arguments.push(Argument::Positional(Expr::new(
        ExprKind::StringLiteral(invariant.message.clone()),
        span,
    )));
    arguments.push(Argument::Block(Expr::new(
        ExprKind::Lambda {
            params: Vec::new(),
            return_type: None,
            body: invariant.body.clone(),
        },
        span,
    )));
    let call = Expr::new(
        ExprKind::Call {
            callee: Box::new(Expr::new(ExprKind::Variable("invariant".to_string()), span)),
            arguments,
        },
        span,
    );
    Stmt::new(StmtKind::Expression(call), span, None)
}

/// The one expression a `when`/`else` body holds, if that is all it holds.
fn single_expression(body: &Stmt) -> Option<&Expr> {
    match &body.kind {
        StmtKind::Block(stmts) if stmts.len() == 1 => match &stmts[0].kind {
            StmtKind::Expression(expr) => Some(expr),
            _ => None,
        },
        _ => None,
    }
}

/// Whether the source of `span` holds a `#` comment (a `#` outside a string
/// literal, `#{` excepted, counts: the check errs towards the block form).
fn span_has_comment(source: &str, span: crate::span::Span) -> bool {
    let end = span.end_usize().min(source.len());
    let start = span.start_usize().min(end);
    let text = &source[start..end];
    text.match_indices('#')
        .any(|(i, _)| !text[i + 1..].starts_with('{'))
}

/// Whether the source of `span` (a `when` and its body) is on one line.
fn written_on_one_line(source: &str, span: crate::span::Span) -> bool {
    let end = span.end_usize().min(source.len());
    let start = span.start_usize().min(end);
    !source[start..end].contains('\n')
}

/// Whether an `else` body starting at `span` follows its `else` on that line.
fn else_on_body_line(source: &str, span: crate::span::Span) -> bool {
    let start = span.start_usize().min(source.len());
    let line_start = source[..start].rfind('\n').map_or(0, |i| i + 1);
    let before = source[line_start..start].trim_start();
    before.starts_with("else")
        && !before["else".len()..].starts_with(|c: char| c.is_alphanumeric() || c == '_')
}

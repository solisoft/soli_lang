//! Low-level output primitives for the formatter.
//!
//! The Printer keeps a String buffer plus an indent counter (in *levels*, not
//! spaces — we multiply by 2 on emit). It tracks whether we're at the start of
//! a line so callers can emit `write("foo")` without worrying about the
//! leading indent — `write` inserts it automatically the first time per line.
//!
//! Column tracking enables line-length-aware formatting: the printer tracks
//! the current column position so expression printers can break long lines.

use crate::ast::stmt::{Program, Stmt};

use super::comments::{Comment, CommentKind};
use super::layout::Fit;

const INDENT_WIDTH: usize = 2;

/// Maximum line length the formatter will produce. Lines exceeding this
/// trigger `style/line-length` in `soli lint`, so the formatter must stay
/// under it — it is the lint rule's own constant, not a copy of it.
pub const MAX_LINE_LENGTH: usize = 120;

pub struct Printer<'a> {
    pub(super) source: &'a str,
    out: String,
    indent: usize,
    at_line_start: bool,
    /// Current column position (0-indexed). Reset to `indent * INDENT_WIDTH`
    /// after `newline()`, updated on every `write()`.
    column: usize,
    /// Next comment to emit (index into `comments`).
    comment_cursor: usize,
    comments: Vec<Comment>,
    /// Source line of the last node we emitted — used to decide whether to
    /// flush a blank line between top-level statements.
    pub(super) last_emitted_line: usize,
    /// True when the most recently printed statement was a block-form
    /// `if cond ... end` collapsed to postfix `expr if cond`. The AST is
    /// still block-form so `ends_in_expression` returns false, but the
    /// printed line ends with the condition expression and needs `;`
    /// disambiguation against a `.`-led next statement.
    pub(super) last_stmt_rewrote_to_postfix: bool,
    /// Mirrors the parser's own `no_trailing_do`. Set while printing anything
    /// whose grammar would swallow a trailing `do` — an `if`/`while` condition,
    /// a `for` iterable, the value of a named argument. A block argument
    /// emitted there falls back to the `&{ ... }` form, which is unambiguous
    /// in every position.
    pub(super) suppress_do_block: bool,
    /// Set while a statement is printed again because a kept one-line
    /// `{ |x| … }` block left a line over the limit: every block is then
    /// `do … end` (see [`super::layout`]).
    pub(super) no_brace_blocks: bool,
    /// How the lines that are too long are laid out.
    pub(crate) fit: Fit,
    /// Set while the expression of a `#{…}` is printed: its spans count from
    /// the start of its own text, so no comment's offset compares with them.
    pub(super) in_interpolation: bool,
}

/// Where the printer stood, to take back what was printed since. The comments
/// themselves are not kept: a nested statement may rewrite one, and is only
/// printed for good.
pub(super) struct Position {
    /// The output without the spaces it ended with, and how many: a new line
    /// strips them.
    written: usize,
    spaces: usize,
    indent: usize,
    at_line_start: bool,
    column: usize,
    comment_cursor: usize,
    last_emitted_line: usize,
    last_stmt_rewrote_to_postfix: bool,
    suppress_do_block: bool,
}

impl<'a> Printer<'a> {
    pub fn new(source: &'a str, comments: Vec<Comment>) -> Self {
        Self {
            source,
            out: String::with_capacity(source.len()),
            indent: 0,
            at_line_start: true,
            column: 0,
            comment_cursor: 0,
            comments,
            last_emitted_line: 0,
            last_stmt_rewrote_to_postfix: false,
            suppress_do_block: false,
            no_brace_blocks: false,
            fit: Fit::default(),
            in_interpolation: false,
        }
    }

    pub(super) fn position(&self) -> Position {
        let written = self.out.trim_end_matches(' ').len();
        Position {
            written,
            spaces: self.out.len() - written,
            indent: self.indent,
            at_line_start: self.at_line_start,
            column: self.column,
            comment_cursor: self.comment_cursor,
            last_emitted_line: self.last_emitted_line,
            last_stmt_rewrote_to_postfix: self.last_stmt_rewrote_to_postfix,
            suppress_do_block: self.suppress_do_block,
        }
    }

    pub(super) fn go_back_to(&mut self, position: Position) {
        self.out.truncate(position.written);
        self.out.extend(std::iter::repeat_n(' ', position.spaces));
        self.indent = position.indent;
        self.at_line_start = position.at_line_start;
        self.column = position.column;
        self.comment_cursor = position.comment_cursor;
        self.last_emitted_line = position.last_emitted_line;
        self.last_stmt_rewrote_to_postfix = position.last_stmt_rewrote_to_postfix;
        self.suppress_do_block = position.suppress_do_block;
    }

    /// How many lines printed since `position` — counting the start of the
    /// line it is on — are longer than [`MAX_LINE_LENGTH`], when `tail` more
    /// characters follow on the last one.
    pub(super) fn long_lines_since(&self, position: &Position, tail: usize) -> usize {
        let line_start = self.out[..position.written]
            .rfind('\n')
            .map_or(0, |at| at + 1);
        let lines = &self.out[line_start..];
        let last = lines.matches('\n').count();
        lines
            .split('\n')
            .enumerate()
            .filter(|(i, line)| {
                let more = if *i == last { tail } else { 0 };
                line.chars().count() + more > MAX_LINE_LENGTH
            })
            .count()
    }

    /// Whether the line above the one to print holds `directive`.
    pub(super) fn follows(&self, directive: &str) -> bool {
        self.at_line_start
            && self
                .out
                .lines()
                .next_back()
                .is_some_and(|line| line.contains(directive))
    }

    /// The width of the comment that ends the source line `line`, spaces
    /// before it included, when it is still to print.
    pub(super) fn trailing_comment_width(&self, line: usize) -> usize {
        self.comments[self.comment_cursor..]
            .iter()
            .skip_while(|c| c.line < line)
            .take_while(|c| c.line == line)
            .filter(|c| !c.text.is_empty())
            .map(|c| 2 + c.text.chars().count())
            .sum()
    }

    /// Print with `f`, and keep the output only if it stays on one line;
    /// otherwise roll the printer back as if `f` never ran and return false.
    ///
    /// For text that cannot span lines in the source, like a `"…"` literal,
    /// where a multi-line rendering would not even lex.
    pub(super) fn try_single_line(&mut self, f: impl FnOnce(&mut Self)) -> bool {
        self.try_single_line_within(usize::MAX, f)
    }

    /// [`Self::try_single_line`], and the line must also end at or before
    /// column `max_width`. For a rewrite the formatter chooses on its own —
    /// folding a block `if … end` into a postfix guard — where producing a
    /// line `soli lint` then rejects (`style/line-length`) is worse than
    /// keeping the block the author wrote. The width estimate that gates the
    /// fold can undershoot; this measures what was actually printed.
    pub(super) fn try_single_line_within(
        &mut self,
        max_width: usize,
        f: impl FnOnce(&mut Self),
    ) -> bool {
        let start = self.position();
        let line = self.out.len();
        f(self);
        if !self.out[line..].contains('\n') && self.column <= max_width {
            return true;
        }
        self.go_back_to(start);
        false
    }

    /// Run `f` with trailing `do … end` blocks suppressed, restoring the
    /// previous setting afterwards (the contexts nest).
    pub(super) fn without_do_blocks(&mut self, f: impl FnOnce(&mut Self)) {
        let prev = self.suppress_do_block;
        self.suppress_do_block = true;
        f(self);
        self.suppress_do_block = prev;
    }

    pub fn current_column(&self) -> usize {
        self.column
    }

    /// Column the next `write` will start at, including pending indent.
    /// `current_column` is 0 while `at_line_start` — using that for a
    /// line-length check underestimates every statement that hasn't
    /// printed yet (the postfix-if rewrite).
    pub fn pending_column(&self) -> usize {
        if self.at_line_start {
            self.indent * INDENT_WIDTH
        } else {
            self.column
        }
    }

    /// True if any source comment falls on a line strictly between `start` and
    /// `end` (exclusive). Used by guard-clause rewriting to keep a `# note`
    /// inside an `if cond ... end` from being detached when the block is
    /// rewritten to a postfix conditional.
    pub(super) fn has_comments_in_lines(&self, start: usize, end: usize) -> bool {
        self.comments
            .iter()
            .any(|c| c.line > start && c.line < end && !c.text.is_empty())
    }

    /// The indentation of the lines being printed, in levels.
    pub(super) fn indent_level(&self) -> usize {
        self.indent
    }

    pub fn finish(mut self) -> String {
        // Emit any comments that came after the last statement.
        let total_lines = self.source.lines().count().max(1);
        self.flush_comments_before(total_lines + 1);
        // Ensure trailing newline.
        if !self.out.ends_with('\n') {
            self.out.push('\n');
        }
        self.out
    }

    // ---------- low-level emit ----------

    pub(super) fn write(&mut self, s: &str) {
        if self.at_line_start {
            let indent_spaces = self.indent * INDENT_WIDTH;
            for _ in 0..indent_spaces {
                self.out.push(' ');
            }
            self.at_line_start = false;
            self.column = indent_spaces;
        }
        self.out.push_str(s);
        // Update column: find the last newline in s, count from there
        if let Some(pos) = s.rfind('\n') {
            self.column = s.len() - pos - 1;
        } else {
            self.column += s.len();
        }
    }

    pub(super) fn newline(&mut self) {
        // Strip any trailing spaces from the line we just finished.
        while self.out.ends_with(' ') {
            self.out.pop();
        }
        self.out.push('\n');
        self.at_line_start = true;
        self.column = self.indent * INDENT_WIDTH;
    }

    pub(super) fn blank_line(&mut self) {
        if !self.at_line_start {
            self.newline();
        }
        // Avoid emitting more than one blank in a row.
        if self.out.ends_with("\n\n") || self.out.is_empty() {
            return;
        }
        self.out.push('\n');
    }

    pub(super) fn indent(&mut self) {
        self.indent += 1;
    }

    pub(super) fn dedent(&mut self) {
        if self.indent > 0 {
            self.indent -= 1;
        }
    }

    pub(super) fn with_indent(&mut self, f: impl FnOnce(&mut Self)) {
        self.indent();
        f(self);
        self.dedent();
    }

    pub(super) fn is_at_line_start(&self) -> bool {
        self.at_line_start
    }

    /// If the output buffer ends with a single `\n`, remove it and return true.
    /// Used to "back up" so a caller can append something (like a `;`) just
    /// before the newline that `print_stmt` already emitted.
    pub(super) fn pop_trailing_newline(&mut self) -> bool {
        if self.out.ends_with('\n') {
            self.out.pop();
            self.at_line_start = false;
            true
        } else {
            false
        }
    }

    /// Copy raw source bytes for a span. Fallback for AST nodes the printer
    /// doesn't model yet — semantics preserved at the cost of formatting.
    pub(super) fn write_source_span(&mut self, start: usize, end: usize) {
        let slice = &self.source[start.min(self.source.len())..end.min(self.source.len())];
        self.write(slice);
    }

    /// Mark the comments up to and including `line` as written: a span copied
    /// from the source with `write_source_span` already carries them.
    pub(super) fn skip_comments_through(&mut self, line: usize) {
        while self.comment_cursor < self.comments.len()
            && self.comments[self.comment_cursor].line <= line
        {
            self.comment_cursor += 1;
        }
    }

    // ---------- comment interleaving ----------

    /// Emit any comments whose source line is strictly before `line`. Inserts
    /// blank lines between the previous emission and the comment block to
    /// preserve the user's intentional spacing. Returns true if at least one
    /// comment was emitted, so a caller with no preceding statement to measure
    /// from can still tell that `last_emitted_line` now refers to a comment.
    pub(super) fn flush_comments_before(&mut self, line: usize) -> bool {
        let mut emitted = false;
        while self.comment_cursor < self.comments.len()
            && self.comments[self.comment_cursor].line < line
        {
            let c = self.comments[self.comment_cursor].clone();
            self.emit_comment(&c);
            self.comment_cursor += 1;
            emitted = !c.text.is_empty() || emitted;
        }
        emitted
    }

    /// Preserve a blank line the author left between a leading comment block
    /// and the *first* statement of a scope. The paragraph check in the two
    /// body loops measures the gap from the previous statement, so with no
    /// previous statement it never runs — which silently deleted the blank
    /// under a file header (`# Migration: …` + blank + `def up(db)`) while
    /// keeping it for every comment further down the file.
    fn blank_line_after_leading_comment(&mut self, flushed_comment: bool, stmt_line: usize) {
        if flushed_comment && stmt_line > self.last_emitted_line + 1 {
            self.blank_line();
        }
    }

    /// Emit comments on the same source line as `line` as trailing comments
    /// on the current output line (joined with a single space). Comments
    /// already consumed by `rewrite_trailing_lint_disable` (empty text) are
    /// skipped without emission.
    pub(super) fn flush_trailing_comments_on(&mut self, line: usize) {
        // Skip past any already-consumed comments at the cursor.
        while self.comment_cursor < self.comments.len()
            && self.comments[self.comment_cursor].line == line
            && self.comments[self.comment_cursor].text.is_empty()
        {
            self.comment_cursor += 1;
        }
        // `print_stmt` always emits `newline()` before calling us, so by
        // default we'd be at line-start with a `\n` at the end of `out`.
        // Pop that newline so the trailing comment attaches to the
        // statement's line.
        let has_trailing = self.comment_cursor < self.comments.len()
            && self.comments[self.comment_cursor].line == line;
        let popped = has_trailing && self.at_line_start && self.pop_trailing_newline();

        while self.comment_cursor < self.comments.len()
            && self.comments[self.comment_cursor].line == line
        {
            let c = self.comments[self.comment_cursor].clone();
            if c.text.is_empty() {
                self.comment_cursor += 1;
                continue;
            }
            // Only treat as trailing if we haven't just started a line.
            if !self.at_line_start {
                self.write("  ");
                self.write(&c.text);
                self.comment_cursor += 1;
            } else {
                self.emit_comment(&c);
                self.comment_cursor += 1;
            }
        }

        if popped {
            self.newline();
        }
    }

    /// If a trailing comment on `stmt_line` is `# soli-lint-disable-line …`,
    /// emit it now (above the statement) as `# soli-lint-disable-next-line …`
    /// and mark the original as consumed so `flush_trailing_comments_on`
    /// won't re-emit it. The two directive forms have identical semantics in
    /// `lint::suppress`, but the next-line form survives any line-splitting
    /// the formatter might apply to the statement.
    pub(super) fn rewrite_trailing_lint_disable(&mut self, stmt_line: usize) {
        let idx = self.comments[self.comment_cursor..]
            .iter()
            .take_while(|c| c.line <= stmt_line)
            .position(|c| c.line == stmt_line && c.text.contains("soli-lint-disable-line"))
            .map(|offset| self.comment_cursor + offset);
        let Some(i) = idx else { return };
        let new_text = self.comments[i]
            .text
            .replace("soli-lint-disable-line", "soli-lint-disable-next-line");
        // Consume the original (empty text → skipped by flush_*).
        self.comments[i].text.clear();
        if !self.at_line_start {
            self.newline();
        }
        self.write(&new_text);
        self.newline();
    }

    fn emit_comment(&mut self, c: &Comment) {
        if !self.at_line_start {
            self.newline();
        }
        // Preserve user's intentional blank line *before* the comment.
        if c.line > self.last_emitted_line + 1 && self.last_emitted_line != 0 {
            self.blank_line();
        }
        match c.kind {
            CommentKind::Line => {
                self.write(&line_comment_text(&c.text));
                self.newline();
            }
            CommentKind::Block => {
                // Block comments preserve formatting verbatim (they may span
                // multiple lines with their own internal indent).
                self.write(&c.text);
                self.newline();
            }
        }
        self.last_emitted_line = c.line;
    }

    // ---------- comments inside a bracketed list ----------

    /// Whether a comment still to print sits between the items of the list
    /// written in `bounds` (byte offsets) — not inside one of the `items`,
    /// which print their own.
    pub(super) fn has_comment_between(
        &self,
        bounds: (usize, usize),
        items: &[(usize, usize)],
    ) -> bool {
        !self.in_interpolation
            && self.comments[self.comment_cursor..]
                .iter()
                .take_while(|c| c.offset < bounds.1)
                .any(|c| {
                    !c.text.is_empty()
                        && c.offset >= bounds.0
                        && !items
                            .iter()
                            .any(|(start, end)| (*start..*end).contains(&c.offset))
                })
    }

    /// Print a bracketed list one item per line, each comment written between
    /// the items kept where it is: at the end of its line, or on a line of its
    /// own above the item it precedes. On one line, a list has no place for a
    /// `#` comment, and it used to come out after the whole statement.
    pub(super) fn print_list_with_comments(
        &mut self,
        (open, close): (&str, &str),
        bounds: (usize, usize),
        items: &[(usize, usize)],
        mut print_item: impl FnMut(&mut Self, usize),
    ) {
        self.write(open);
        let mut line = self.source_line_at(bounds.0);
        self.with_indent(|p| {
            for (i, (start, end)) in items.iter().enumerate() {
                p.flush_list_comments(*start, line);
                if !p.at_line_start {
                    p.newline();
                }
                let more = usize::from(i + 1 < items.len());
                p.with_tail(more, |p| print_item(p, i));
                if more > 0 {
                    p.write(",");
                }
                line = p.source_line_at(*end);
            }
            p.flush_list_comments(bounds.1, line);
        });
        if !self.at_line_start {
            self.newline();
        }
        self.write(close);
    }

    /// Print the comments that start before `limit`. One on `line`, the source
    /// line of what was just printed, stays at the end of that line.
    fn flush_list_comments(&mut self, limit: usize, line: usize) {
        while let Some(comment) = self.comments.get(self.comment_cursor) {
            if comment.offset >= limit {
                break;
            }
            let comment = comment.clone();
            self.comment_cursor += 1;
            if comment.text.is_empty() {
                continue;
            }
            if !self.at_line_start {
                if comment.line == line {
                    self.write("  ");
                } else {
                    self.newline();
                }
            }
            match comment.kind {
                CommentKind::Line => self.write(&line_comment_text(&comment.text)),
                CommentKind::Block => self.write(&comment.text),
            }
            self.newline();
            self.record_emitted_line(comment.line);
        }
    }

    /// The source line (from 1) of the byte at `offset`.
    pub(super) fn source_line_at(&self, offset: usize) -> usize {
        let end = offset.min(self.source.len());
        1 + self.source.as_bytes()[..end]
            .iter()
            .filter(|b| **b == b'\n')
            .count()
    }

    /// The offset of the first `)` at or after `from` that no comment holds.
    pub(super) fn closing_paren_from(&self, from: usize) -> usize {
        let bytes = self.source.as_bytes();
        let mut at = from;
        while at < bytes.len() {
            if let Some(comment) = self.comments[self.comment_cursor..]
                .iter()
                .find(|c| c.offset == at)
            {
                at += comment.text.len().max(1);
                continue;
            }
            if bytes[at] == b')' {
                return at;
            }
            at += 1;
        }
        bytes.len()
    }

    // ---------- top-level dispatch ----------

    pub fn print_program(&mut self, program: &Program) {
        // Track the previous statement's SOURCE end-line (not the emitted
        // line) so multi-line expansion of compact one-liners doesn't
        // spuriously insert blank lines on second-pass formatting.
        let mut prev_source_end: usize = 0;
        for (idx, stmt) in program.statements.iter().enumerate() {
            let flushed = self.flush_comments_before(stmt.span.line_usize());
            if idx == 0 {
                self.blank_line_after_leading_comment(flushed, stmt.span.line_usize());
            }
            if idx > 0
                && stmt.span.line_usize() > prev_source_end + 1
                && !comment_fills_gap(
                    self.last_emitted_line,
                    prev_source_end,
                    stmt.span.line_usize(),
                )
            {
                self.blank_line();
            }
            self.print_stmt(stmt);
            // Disambiguate against a following `[`/`(`/`.`-led line.
            if let Some(next) = program.statements.get(idx + 1) {
                if needs_disambiguating_semicolon(self.source, stmt, next)
                    || (self.last_stmt_rewrote_to_postfix
                        && starts_with_continuation_char(self.source, next.span.start_usize()))
                {
                    let had_newline = self.pop_trailing_newline();
                    self.write(";");
                    if had_newline {
                        self.newline();
                    }
                }
            }
            if !self.at_line_start {
                self.newline();
            }
            self.maybe_blank_line_after_return(stmt, program.statements.get(idx + 1));
            prev_source_end = source_end_line(self.source, stmt.span);
        }
    }

    /// Ruby-style breathing room after a `return`: an early return — almost
    /// always a postfix `return … if cond` guard, since a plain `return`
    /// followed by more code is unreachable — is separated from the body that
    /// follows by a blank line. Two exceptions, both cases where the blank
    /// would only add noise: consecutive returns (a run of guards reads as one
    /// paragraph) and a return that closes the block, where the next line is
    /// the `end`.
    fn maybe_blank_line_after_return(&mut self, current: &Stmt, next: Option<&Stmt>) {
        // No next statement in this block ⇒ an `end` follows.
        let Some(next) = next else { return };
        if !is_return_stmt(current) || is_return_stmt(next) {
            return;
        }
        self.blank_line();
    }

    pub(super) fn record_emitted_line(&mut self, line: usize) {
        if line > self.last_emitted_line {
            self.last_emitted_line = line;
        }
    }

    /// Print a vec of statements as an indented block body (used by fn/class/
    /// if/while/for bodies). Caller emits the surrounding keyword/`end`.
    pub(super) fn print_block_body(&mut self, stmts: &[Stmt]) {
        self.print_block_body_through(stmts, None)
    }

    /// Variant of [`print_block_body`] that also flushes any pending comments
    /// whose source line falls *inside* the enclosing block but *after* the
    /// last statement, before returning. Pass the source line of the closing
    /// delimiter (`}` or `end`) so trailing in-body comments don't escape
    /// the block and re-attach to outer code on the next fmt pass.
    pub(super) fn print_block_body_through(&mut self, stmts: &[Stmt], close_line: Option<usize>) {
        if self.fit.rehearsing {
            // The statements of the body choose their own layout, when they
            // are printed: here, only their comments are behind.
            let last = stmts.last().map(|s| source_end_line(self.source, s.span));
            if let Some(line) = close_line.map(|line| line.saturating_sub(1)).or(last) {
                self.skip_comments_through(line);
            }
            return;
        }
        self.with_indent(|p| {
            // Same source-end-line tracking as in `print_program` — see
            // there for why this matters for idempotency.
            let mut prev_source_end: usize = 0;
            for (idx, stmt) in stmts.iter().enumerate() {
                let flushed = p.flush_comments_before(stmt.span.line_usize());
                if idx == 0 {
                    p.blank_line_after_leading_comment(flushed, stmt.span.line_usize());
                }
                if idx > 0
                    && stmt.span.line_usize() > prev_source_end + 1
                    && !comment_fills_gap(
                        p.last_emitted_line,
                        prev_source_end,
                        stmt.span.line_usize(),
                    )
                {
                    p.blank_line();
                }
                p.print_stmt(stmt);
                // Disambiguate against a following continuation-token line.
                if let Some(next) = stmts.get(idx + 1) {
                    if needs_disambiguating_semicolon(p.source, stmt, next)
                        || (p.last_stmt_rewrote_to_postfix
                            && starts_with_continuation_char(p.source, next.span.start_usize()))
                    {
                        let had_newline = p.pop_trailing_newline();
                        p.write(";");
                        if had_newline {
                            p.newline();
                        }
                    }
                }
                if !p.at_line_start {
                    p.newline();
                }
                p.maybe_blank_line_after_return(stmt, stmts.get(idx + 1));
                prev_source_end = source_end_line(p.source, stmt.span);
            }
            if let Some(line) = close_line {
                p.flush_comments_before(line);
            }
        });
    }
}

/// A line comment as printed: `//` becomes `#`, the project's style.
fn line_comment_text(text: &str) -> String {
    match text.strip_prefix("//") {
        Some(rest) => format!("#{rest}"),
        None => text.to_string(),
    }
}

/// True when a comment was emitted on the line immediately above the upcoming
/// statement (i.e. attached as its leading comment). In that case the blank-
/// line-paragraph-preservation check must NOT insert a blank between the
/// comment and the statement — that would detach directives like
/// `# soli-lint-disable-next-line` from their target on subsequent fmt passes.
fn comment_fills_gap(last_emitted_line: usize, prev_source_end: usize, stmt_line: usize) -> bool {
    last_emitted_line > prev_source_end && last_emitted_line + 1 >= stmt_line
}

/// True for a statement the formatter prints as a `return` line: a bare
/// `return`, or a conditional whose only branch returns — postfix
/// `return x if cond` and the block `if cond … end` that
/// `guard_clause_to_rewrite` collapses into it both lower to that shape.
fn is_return_stmt(stmt: &Stmt) -> bool {
    use crate::ast::stmt::StmtKind;
    match &stmt.kind {
        StmtKind::Return(_) => true,
        StmtKind::If {
            then_branch,
            else_branch: None,
            ..
        }
        | StmtKind::Unless {
            then_branch,
            else_branch: None,
            ..
        } => match &then_branch.kind {
            StmtKind::Return(_) => true,
            StmtKind::Block(stmts) => {
                stmts.len() == 1 && matches!(stmts[0].kind, StmtKind::Return(_))
            }
            _ => false,
        },
        _ => false,
    }
}

/// Return the source line number that contains the last byte of `span`.
pub(super) fn source_end_line(source: &str, span: crate::span::Span) -> usize {
    let end = span.end_usize().min(source.len());
    let start = span.start_usize().min(end);
    span.line_usize() + source[start..end].matches('\n').count()
}

/// A line that begins with `.` continues the previous expression (a
/// multi-line method chain). After an expression-ending statement we must
/// emit a `;` if the next source line starts that way. A line opening with
/// `[` or `(` no longer needs one: the parser starts a new statement there
/// (see `parse_precedence`), so `let x = 0\n[1, 2, 3]` is two statements.
pub(super) fn needs_disambiguating_semicolon(source: &str, current: &Stmt, next: &Stmt) -> bool {
    if !ends_in_expression(current) {
        return false;
    }
    starts_with_continuation_char(source, next.span.start_usize())
}

fn ends_in_expression(stmt: &Stmt) -> bool {
    use crate::ast::stmt::StmtKind;
    match &stmt.kind {
        StmtKind::Expression(_) => true,
        StmtKind::Let { initializer, .. } => initializer.is_some(),
        StmtKind::Const { .. } => true,
        StmtKind::Return(opt) => opt.is_some(),
        StmtKind::Throw(_) => true,
        // Postfix `if`/`unless` lower to StmtKind::If but the printed form
        // ends with an expression too. Block-form `if/while/for/try/fn/class`
        // end with `end`, safe.
        StmtKind::If {
            else_branch: None,
            then_branch,
            ..
        }
        | StmtKind::Unless {
            else_branch: None,
            then_branch,
            ..
        } => {
            matches!(
                &then_branch.kind,
                StmtKind::Expression(_) | StmtKind::Return(_) | StmtKind::Throw(_)
            )
            // A postfix guard whose value will wrap is printed as a block
            // (`if cond … end`, see `postfix_payload_breaks`), which ends with
            // `end` like any other block: nothing to disambiguate. Asking for a
            // `;` anyway put it on a line of its own after the guard's blank
            // line, and `\n;` does not parse.
            && !super::statements::postfix_payload_breaks(then_branch)
        }
        _ => false,
    }
}

pub(super) fn starts_with_continuation_char(source: &str, start: usize) -> bool {
    let bytes = source.as_bytes();
    let mut i = start.min(bytes.len());
    while i < bytes.len() && (bytes[i] == b' ' || bytes[i] == b'\t') {
        i += 1;
    }
    bytes.get(i) == Some(&b'.')
}

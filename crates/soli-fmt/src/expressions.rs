//! Expression printer.

use crate::ast::expr::{
    Argument, BinaryOp, CompoundOp, Expr, ExprKind, InterpolatedPart, MatchArm, MatchPattern,
    UnaryOp,
};

use super::layout::{block_opening_width, opening_width, Layout, Part};
use super::printer::{Printer, MAX_LINE_LENGTH};

/// Return the source text for a span (used for width estimation).
fn span_source(source: &str, span: crate::span::Span) -> &str {
    let start = span.start_usize().min(source.len());
    let end = span.end_usize().min(source.len());
    &source[start..end]
}

/// Layout-independent width estimate for `span`. Approximates the width of
/// `span`'s source content re-flowed to a single line. Newlines and the
/// indent that follows each one are stripped, then a single ` ` is inserted
/// in their place when the surrounding tokens are ones that would have a
/// space between them inline (matching the printer's actual emission rules:
/// no space after `(`/`[`/`{`, no space before `)`/`]`/`}`, no space around
/// `.`). Without this normalization, break-decision heuristics see different
/// widths for the same AST node depending on whether the source currently
/// has it on one line or wrapped — and the formatter flips between layouts
/// on successive passes.
/// Layout- and formatter-rewrite-invariant inline width estimate for an
/// expression. Mirrors what the printer would emit if the expression were
/// rendered on a single line, stripping the tokens the printer would strip
/// (e.g. `return ` keyword inside a lambda body that gets inlined, trailing
/// `;`). Required for idempotency: source-based widths flip between passes
/// because the formatter strips those tokens on pass 1, so pass 2 sees a
/// narrower source and the break heuristic disagrees with pass 1.
pub(super) fn ast_inline_width(source: &str, e: &Expr) -> usize {
    match &e.kind {
        ExprKind::Lambda { params, body, .. } => {
            // `fn(p1, p2) { body }` or `fn(p1, p2) {  }` for empty body.
            let params_w: usize = params.iter().map(|p| p.name.len()).sum::<usize>()
                + params.len().saturating_sub(1) * 2;
            let envelope = 3 + params_w + 4; // `fn(` + params + `) { ` + ` }` overlap-counted
            if body.is_empty() {
                return 3 + params_w + 3; // `fn(...) {}` (with space-less close)
            }
            // Sum body statements' widths, with separator. For our purposes
            // the lambda inline check only fires on body.len() == 1, but
            // handle the multi-stmt case conservatively by overestimating.
            let body_w: usize = body
                .iter()
                .map(|s| stmt_inline_width(source, s))
                .sum::<usize>()
                + body.len().saturating_sub(1) * 2; // statement separators
            envelope + body_w
        }
        ExprKind::Call { callee, arguments } => {
            let mut w = ast_inline_width(source, callee) + 2; // `()`
            for (i, a) in arguments.iter().enumerate() {
                if i > 0 {
                    w += 2;
                }
                w += match a {
                    Argument::Positional(x) => ast_inline_width(source, x),
                    Argument::Named(na) => na.name.len() + 2 + ast_inline_width(source, &na.value),
                    Argument::Block(x) => 1 + ast_inline_width(source, x), // `&` prefix
                };
            }
            w
        }
        ExprKind::Member { object, name } => ast_inline_width(source, object) + 1 + name.len(),
        ExprKind::SafeMember { object, name } => ast_inline_width(source, object) + 2 + name.len(),
        ExprKind::Index { object, index } => {
            ast_inline_width(source, object) + 2 + ast_inline_width(source, index)
        }
        // Literals are computed exactly rather than measured off their span.
        // A string literal's span excludes its closing quote, so every
        // span-derived estimate was one byte short *per string* — enough,
        // once a few accumulated, to inline a call or array that then
        // printed past MAX_LINE_LENGTH and tripped `style/line-length`.
        ExprKind::StringLiteral(s) => 2 + escaped_literal_width(s),
        ExprKind::InterpolatedString(parts) => {
            2 + parts
                .iter()
                .map(|p| match p {
                    InterpolatedPart::Literal(s) => escaped_literal_width(s),
                    // `#{` + expr + `}`
                    InterpolatedPart::Expression(x) => 3 + ast_inline_width(source, x),
                })
                .sum::<usize>()
        }
        ExprKind::Array(elements) => {
            2 + elements
                .iter()
                .map(|x| ast_inline_width(source, x))
                .sum::<usize>()
                + elements.len().saturating_sub(1) * 2
        }
        ExprKind::Hash(pairs) => {
            // `{k: v, k: v}` — `: ` per pair, `, ` between.
            2 + pairs
                .iter()
                .map(|(k, v)| ast_inline_width(source, k) + 2 + ast_inline_width(source, v))
                .sum::<usize>()
                + pairs.len().saturating_sub(1) * 2
        }
        ExprKind::Grouping(inner) => 2 + ast_inline_width(source, inner),
        ExprKind::Variable(n) => n.len(),
        ExprKind::Symbol(n) => 1 + n.len(),
        ExprKind::BoolLiteral(true) => 4,
        ExprKind::BoolLiteral(false) => 5,
        ExprKind::Null => 4,
        ExprKind::This => 4,
        ExprKind::Super => 5,
        ExprKind::IntLiteral(n) => n.to_string().len(),
        // For everything else, fall back to the source-based estimate.
        _ => span_inline_width(source, e.span),
    }
}

/// The original source text of a *raw* string literal, when `expr` is one and
/// those bytes provably denote `value`. Raw forms carry their content
/// uninterpreted, so the source slice can be re-emitted as-is — which is the
/// point: `"""…"""` is how a multi-line SDBQL query is written, and `r"…"` is
/// how a Windows path or a regex is written. Returns `None` for anything not
/// recognised, leaving the caller on the escaping path.
///
/// Rather than trust the span's end offset, the closing delimiter is located
/// here and the candidate literal is checked against the lexed value — so a
/// mismatch falls back instead of emitting a literal that means something
/// else.
fn raw_string_source<'s>(source: &'s str, expr: &Expr, value: &str) -> Option<&'s str> {
    let start = expr.span.start_usize();
    if let Some(literal) = triple_quoted_source(source, start, value) {
        return Some(literal);
    }
    if source.get(start.checked_sub(2)?..start) == Some("r\"") {
        let close = source.get(start..)?.find('"')? + start;
        if source.get(start..close)? == value {
            return source.get(start - 2..close + 1);
        }
    }
    None
}

/// The source text of a `"""…"""` literal whose span starts at `start` (at
/// its opening quotes, or just past them), when it lexes to `value`. Each
/// `"""` after the opening is tried as the close, longest run of quotes
/// first, and the candidate is re-lexed: the triple-quote closing rules (a
/// fourth quote, trailing whitespace) are the scanner's to decide.
fn triple_quoted_source<'s>(source: &'s str, start: usize, value: &str) -> Option<&'s str> {
    let open = if source.get(start..)?.starts_with("\"\"\"") {
        start
    } else if source.get(start.checked_sub(3)?..start) == Some("\"\"\"") {
        start - 3
    } else {
        return None;
    };
    let body = open + 3;
    let rest = source.get(body..)?;
    let mut from = 0;
    while let Some(found) = rest.get(from..)?.find("\"\"\"") {
        let mut end = body + from + found + 3;
        while source.as_bytes().get(end) == Some(&b'"') {
            end += 1;
        }
        let candidate = source.get(open..end)?;
        if let Ok(tokens) = crate::lexer::Scanner::new(candidate).scan_tokens() {
            if let [token, eof] = tokens.as_slice() {
                if matches!(eof.kind, crate::lexer::TokenKind::Eof)
                    && matches!(&token.kind, crate::lexer::TokenKind::StringLiteral(s) if s.as_str() == value)
                {
                    return Some(candidate);
                }
            }
        }
        from += found + 3;
    }
    None
}

/// The source text of a double-quoted literal written with a `\u`, `\e` or
/// `\0` escape, when re-lexing those bytes gives back `value`. The printer
/// re-escapes only `\\ \" \n \r \t`, so it turned `"\u00a0"` into an
/// invisible no-break space and `"\e[1m"` into a raw ESC byte in the file;
/// such a literal is kept as the author wrote it. `None` leaves the caller on
/// the escaping path.
fn escaped_string_source<'s>(source: &'s str, expr: &Expr, value: &str) -> Option<&'s str> {
    let start = expr.span.start_usize();
    let open = if source.get(start..)?.starts_with('"') {
        start
    } else if source.get(start.checked_sub(1)?..start) == Some("\"") {
        start - 1
    } else {
        return None;
    };
    let mut escaped = false;
    let mut close = None;
    for (i, c) in source.get(open + 1..)?.char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            '"' => {
                close = Some(open + 1 + i);
                break;
            }
            _ => {}
        }
    }
    let literal = source.get(open..=close?)?;
    if !(literal.contains("\\u") || literal.contains("\\e") || literal.contains("\\0")) {
        return None;
    }
    let tokens = crate::lexer::Scanner::new(literal).scan_tokens().ok()?;
    match &tokens.first()?.kind {
        crate::lexer::TokenKind::StringLiteral(lexed) if lexed.as_str() == value => Some(literal),
        _ => None,
    }
}

/// How the printer writes one character of a string literal's value, when it
/// needs more than the character itself: the usual escapes, and control or
/// invisible characters (NBSP, zero-width, BOM, bidi controls) as `\e`, `\0`
/// or `\u{…}`, so the formatted file never carries an unprintable byte.
fn escape_literal_char(c: char) -> Option<std::borrow::Cow<'static, str>> {
    use std::borrow::Cow;
    Some(match c {
        '\\' => Cow::Borrowed("\\\\"),
        '"' => Cow::Borrowed("\\\""),
        '\n' => Cow::Borrowed("\\n"),
        '\r' => Cow::Borrowed("\\r"),
        '\t' => Cow::Borrowed("\\t"),
        '\0' => Cow::Borrowed("\\0"),
        '\u{1b}' => Cow::Borrowed("\\e"),
        c if c.is_control()
            || matches!(
                c,
                '\u{a0}'
                    | '\u{ad}'
                    | '\u{200b}'..='\u{200f}'
                    | '\u{2028}'..='\u{202e}'
                    | '\u{2060}'..='\u{2064}'
                    | '\u{2066}'..='\u{2069}'
                    | '\u{feff}'
            ) =>
        {
            Cow::Owned(format!("\\u{{{:x}}}", c as u32))
        }
        _ => return None,
    })
}

/// Byte width of `s` once the printer's string escaping is applied, matching
/// `print_plain`'s `StringLiteral` arm. Bytes, as the printer's column is:
/// never less than the characters `style/line-length` counts, so an estimate
/// may break an accented line early but never leaves one too long.
fn escaped_literal_width(s: &str) -> usize {
    s.bytes()
        .map(|b| match b {
            b'\\' | b'"' | b'\n' | b'\r' | b'\t' | b'\0' | 0x1b => 2,
            _ => 1,
        })
        .sum()
}

fn stmt_inline_width(source: &str, s: &crate::ast::Stmt) -> usize {
    use crate::ast::stmt::StmtKind;
    match &s.kind {
        // `return X` strips to just `X` when inlined as a lambda body.
        StmtKind::Return(Some(e)) => ast_inline_width(source, e),
        StmtKind::Return(None) => 6, // `return`
        StmtKind::Expression(e) => ast_inline_width(source, e),
        _ => span_inline_width(source, s.span),
    }
}

/// Recognise the parser's `&:name` lowering — a lambda of exactly one
/// parameter named `__it` whose whole body is `__it.name`. Without this the
/// formatter printed the lowered form back out (`&{ |__it| __it.total }`),
/// losing a shorthand the source had. `__it` is synthetic, and re-emitting
/// `&:name` for a hand-written `|__it| __it.name` is the same expression
/// anyway, so the match needs no further guard.
fn symbol_to_proc_name(e: &Expr) -> Option<&str> {
    use crate::ast::stmt::StmtKind;
    let ExprKind::Lambda { params, body, .. } = &e.kind else {
        return None;
    };
    if params.len() != 1 || params[0].name != "__it" || body.len() != 1 {
        return None;
    }
    let StmtKind::Expression(inner) = &body[0].kind else {
        return None;
    };
    let ExprKind::Member { object, name } = &inner.kind else {
        return None;
    };
    match &object.kind {
        ExprKind::Variable(v) if v == "__it" => Some(name.as_str()),
        _ => None,
    }
}

/// Estimated width an arg contributes to the call's opening line when its
/// own emission spans multiple lines (e.g. `f(g, fn() {\n  ...\n})` — the
/// lambda only adds `fn() {` to the call's first line). Used by the
/// arg-list break heuristic so a multi-line lambda doesn't push the call
/// over MAX_LINE_LENGTH and force the args to break too.
pub(super) fn arg_opening_width(e: &Expr) -> usize {
    match &e.kind {
        ExprKind::Lambda { params, .. } => {
            // `fn(` + params + `) {`
            let params_w: usize = params.iter().map(|p| p.name.len()).sum::<usize>()
                + params.len().saturating_sub(1) * 2;
            3 + params_w + 3
        }
        ExprKind::Hash(_) => 1,
        ExprKind::Array(_) => 1,
        _ => 6,
    }
}

pub(super) fn span_inline_width(source: &str, span: crate::span::Span) -> usize {
    let s = span_source(source, span);
    let mut count = 0usize;
    let mut at_continuation = false;
    // `pending_space` holds whether we'd emit a space if the next non-ws
    // char isn't a "no-space-before" token. This lets us drop spaces that
    // sit immediately before a closer (`)`, `]`, `}`, `.`) — the printer
    // doesn't emit those either.
    let mut pending_space = false;
    let mut last_non_ws: Option<char> = None;
    for c in s.chars() {
        if c == '\n' {
            at_continuation = true;
        } else if at_continuation && (c == ' ' || c == '\t') {
            // Skip indent run on continuation lines.
        } else if c == ' ' || c == '\t' {
            // Inline whitespace inside a line: collapse runs to at most a
            // single space, and only emit it if surrounded by tokens the
            // printer would also separate (i.e. not after an opener and
            // not before a closer — checked when we see the next non-ws).
            let suppress = matches!(last_non_ws, Some('(' | '[' | '{' | '.'));
            if !suppress {
                pending_space = true;
            }
        } else {
            if at_continuation {
                if let Some(prev) = last_non_ws {
                    let needs_space = !matches!(prev, '(' | '[' | '{' | '.')
                        && !matches!(c, ')' | ']' | '}' | '.');
                    if needs_space {
                        pending_space = true;
                    }
                }
            }
            if pending_space {
                let suppress_before = matches!(c, ')' | ']' | '}' | '.');
                if !suppress_before {
                    count += 1;
                }
                pending_space = false;
            }
            at_continuation = false;
            count += 1;
            last_non_ws = Some(c);
        }
    }
    count
}

/// Check whether a logical operator (&&/||) chain would exceed MAX_LINE_LENGTH.
fn should_logical_break(p: &Printer, left: &Expr, right: &Expr, op: &str) -> bool {
    let _col = p.current_column();
    let left_src = span_inline_width(p.source, left.span).min(120);
    let right_src = span_inline_width(p.source, right.span).min(80);
    // Add 4 safety margin to account for underestimates (e.g., quoted strings
    // re-printed with different escaping than the source span suggests).
    p.current_column() + left_src + op.len() + right_src + 8 > MAX_LINE_LENGTH
}

impl Printer<'_> {
    pub(super) fn print_expr(&mut self, expr: &Expr) {
        if self.choosing() {
            self.fit_expr(expr);
        } else {
            self.print_plain(expr);
        }
    }

    /// Whether `expr` is copied from the source, line breaks and all:
    /// `x = try … end` / `x = if … end`, which reach us as a lambda called on
    /// the spot (parser `statement_as_value`).
    pub(super) fn is_copied(&self, expr: &Expr) -> bool {
        matches!(&expr.kind, ExprKind::Call { callee, arguments }
            if is_try_expression(self.source, expr.span, callee, arguments))
    }

    /// Whether `expr` was written `callee(args) = value`.
    pub(super) fn is_assignment_call(&self, expr: &Expr) -> bool {
        matches!(&expr.kind, ExprKind::Call { callee, arguments }
            if self.call_written_as_assignment(callee, arguments).is_some())
    }

    /// Whether `object` is the `@` of an `@name`: `@title` desugars to
    /// `Member { This, "title" }` in the AST, the same node as `this.title`,
    /// so the form the user wrote is read at the object's start byte.
    pub(super) fn is_at_name(&self, object: &Expr) -> bool {
        matches!(object.kind, ExprKind::This)
            && source_starts_with_at(self.source, object.span.start_usize())
    }

    /// Whether a comment sits between the items of the array or hash `expr`.
    pub(super) fn has_comment_in(&self, expr: &Expr) -> bool {
        let bounds = (expr.span.start_usize(), expr.span.end_usize());
        self.has_comment_between(bounds, &item_bounds(expr))
    }

    /// The layout made from the widths estimated here. What it leaves too
    /// long is laid out again by [`super::layout`].
    pub(super) fn print_plain(&mut self, expr: &Expr) {
        match &expr.kind {
            ExprKind::IntLiteral(n) => self.write(&n.to_string()),
            ExprKind::FloatLiteral(n) => {
                let s = format!("{}", n);
                self.write(&s);
                if !s.contains('.') && !s.contains('e') && !s.contains('E') {
                    self.write(".0");
                }
            }
            ExprKind::DecimalLiteral(s) => {
                self.write(s);
                if !s.ends_with('D') && !s.ends_with('d') {
                    self.write("D");
                }
            }
            ExprKind::StringLiteral(s) => {
                // A raw literal is re-emitted from its source bytes. Escaping it
                // is semantics-preserving but destroys what it was for: a
                // multi-line `"""…"""` SDBQL query collapses to one 200-plus
                // char line of `\n`s, which `style/line-length` then rejects.
                if let Some(raw) = raw_string_source(self.source, expr, s)
                    .or_else(|| escaped_string_source(self.source, expr, s))
                {
                    self.write(raw);
                    return;
                }
                self.write("\"");
                let mut chars = s.chars().peekable();
                while let Some(c) = chars.next() {
                    // A `#{` that is text — a word of `%w[…]`, a raw string —
                    // would open an interpolation here.
                    if c == '#' && chars.peek() == Some(&'{') {
                        self.write("\\u{23}");
                        continue;
                    }
                    match escape_literal_char(c) {
                        Some(escaped) => self.write(&escaped),
                        None => {
                            let mut buf = [0u8; 4];
                            self.write(c.encode_utf8(&mut buf));
                        }
                    }
                }
                self.write("\"");
            }
            ExprKind::InterpolatedString(parts) => {
                // A `"…"` literal cannot span lines, but an expression inside
                // `#{…}` can print as several — a block call does — and the
                // result no longer lexed. Such a string keeps its source text.
                let span = expr.span;
                let printed = self.try_single_line(|p| p.print_interpolated_string(span, parts));
                if !printed {
                    self.write_string_literal_source(expr.span);
                }
            }
            ExprKind::CommandSubstitution(s) => {
                self.write("`");
                self.write(s);
                self.write("`");
            }
            // Not yet specially formatted — copy the original source bytes
            // verbatim so semantics are preserved. The lint/runtime layers
            // round-trip these correctly.
            ExprKind::SdqlBlock { .. } | ExprKind::ZeusBlock { .. } => {
                self.write_source_span(expr.span.start_usize(), expr.span.end_usize());
            }
            ExprKind::BoolLiteral(b) => self.write(if *b { "true" } else { "false" }),
            ExprKind::Symbol(name) => {
                self.write(":");
                self.write(name);
            }
            ExprKind::Null => {
                // Preserve the user's choice of `nil` vs `null` (Soli accepts
                // both as synonyms). Falls back to `null` for synthesized
                // Null AST nodes that aren't tied to source text.
                if source_starts_with_nil(self.source, expr.span.start_usize()) {
                    self.write("nil");
                } else {
                    self.write("null");
                }
            }
            ExprKind::Variable(name) => self.write(name),
            ExprKind::This => self.write("this"),
            ExprKind::Super => self.write("super"),
            ExprKind::Binary {
                left,
                operator,
                right,
            } => {
                self.print_binary_op(left, *operator, right);
            }
            ExprKind::Unary { operator, operand } => {
                let op = match operator {
                    UnaryOp::Negate => "-",
                    UnaryOp::Not => "!",
                };
                self.write(op);
                // Parenthesise an operand that binds looser than the unary
                // operator, or the output reparses with the wrong shape:
                // `Not(n > 10)` printed bare is `!n > 10`, which is `(!n) > 10`
                // and fails to even type-check. Source that was written with
                // parens carries a `Grouping` node and prints correctly either
                // way; an AST built without one — a desugared `unless`, say —
                // did not.
                //
                // This must list *every* operator looser than unary. Omitting
                // `&&`/`||` silently changed behaviour: block `unless a || b`
                // desugars to `Not(Or(a, b))` and printed as `!a || b`, i.e.
                // `(!a) || b` — a different program.
                let needs_parens = matches!(
                    operand.kind,
                    ExprKind::Binary { .. }
                        | ExprKind::LogicalAnd { .. }
                        | ExprKind::LogicalOr { .. }
                        | ExprKind::NullishCoalescing { .. }
                        | ExprKind::Assign { .. }
                        | ExprKind::CompoundAssign { .. }
                        | ExprKind::Pipeline { .. }
                        | ExprKind::Rescue { .. }
                        | ExprKind::If { .. }
                        | ExprKind::Match { .. }
                        | ExprKind::Spread(_)
                        | ExprKind::Throw(_)
                ) || (*operator == UnaryOp::Negate
                    && starts_with_minus(operand));
                if needs_parens {
                    self.write("(");
                }
                self.print_expr(operand);
                if needs_parens {
                    self.write(")");
                }
            }
            ExprKind::Grouping(inner) => {
                self.write("(");
                self.print_expr(inner);
                self.write(")");
            }
            ExprKind::Call { callee, arguments } => {
                // `foo(args) = value` is desugared by the parser into
                // `foo(args…, value)` (parser/expressions.rs). Both spellings
                // reach us as the same node, but they are NOT interchangeable
                // downstream: the controller hook registry scans raw source
                // for `") = "` followed by `fn`, so printing the call form for
                // source that was written as an assignment silently
                // deregisters the hook. Recover the original spelling from the
                // source and print it back.
                if self.is_copied(expr) {
                    self.write_source_span(expr.span.start_usize(), expr.span.end_usize());
                    // Its comments were copied with it; a trailing one on the
                    // `end` line is not part of the span and stays pending.
                    let end_line = super::printer::source_end_line(self.source, expr.span);
                    self.skip_comments_through(end_line.saturating_sub(1));
                    return;
                }
                if let Some(rest) = self.call_written_as_assignment(callee, arguments) {
                    let Some(Argument::Positional(value)) = arguments.last() else {
                        unreachable!("call_written_as_assignment checked the last argument")
                    };
                    self.print_expr(callee);
                    let after = " = ".len() + opening_width(self.source, value);
                    self.with_tail(after, |p| {
                        p.print_arg_list_inner(rest, callee.span.end_usize())
                    });
                    self.write(" = ");
                    self.print_expr(value);
                    return;
                }
                self.print_expr(callee);
                self.print_link(expr);
            }
            ExprKind::Pipeline { left, right } => {
                self.print_expr(left);
                self.write(" |> ");
                self.print_expr(right);
            }
            ExprKind::Member { object, name } if self.is_at_name(object) => {
                self.write("@");
                self.write(name);
            }
            ExprKind::Member { object, .. }
            | ExprKind::SafeMember { object, .. }
            | ExprKind::Index { object, .. } => {
                self.print_expr(object);
                self.print_link(expr);
            }
            ExprKind::QualifiedName { qualifier, name } => {
                self.print_expr(qualifier);
                self.write("::");
                self.write(name);
            }
            ExprKind::New {
                class_expr,
                arguments,
            } => {
                self.write("new ");
                self.print_expr(class_expr);
                self.print_arg_list(arguments, class_expr.span.end_usize());
            }
            ExprKind::Array(elements) => {
                let bounds = (expr.span.start_usize(), expr.span.end_usize());
                let items = item_bounds(expr);
                if self.has_comment_between(bounds, &items) {
                    self.print_list_with_comments(("[", "]"), bounds, &items, |p, i| {
                        p.print_expr(&elements[i])
                    });
                    return;
                }
                // Estimate inline width and break long arrays across lines.
                // No `.min(40)` clamp per element: it under-estimated arrays
                // of long strings badly enough that they printed past the
                // limit and `soli lint` flagged style/line-length.
                let est: usize = elements
                    .iter()
                    .map(|e| ast_inline_width(self.source, e))
                    .sum::<usize>()
                    + 2 // "[]"
                    + (elements.len().saturating_sub(1)) * 2; // ", "
                let overflows = self.current_column() + est > MAX_LINE_LENGTH;
                // Break long arrays across lines if:
                // - The line would overflow and there is somewhere to break, or
                // - More than 3 elements at any column, or
                // - 3+ elements when already past 20 chars
                //
                // The overflow clause is first and independent of the element
                // count: the count-based rules alone let a 2- or 3-element
                // array of long strings sitting at a low column print past
                // MAX_LINE_LENGTH, because neither count rule fired.
                if (elements.len() > 1 && overflows)
                    || ((elements.len() > 3 || (elements.len() > 2 && self.current_column() > 20))
                        && (overflows || self.current_column() > 20))
                {
                    self.print_items(("[", "]"), elements.len(), |p, i| {
                        p.print_expr(&elements[i])
                    });
                } else {
                    self.write("[");
                    for (i, e) in elements.iter().enumerate() {
                        if i > 0 {
                            self.write(", ");
                        }
                        self.print_expr(e);
                    }
                    self.write("]");
                }
            }
            ExprKind::Hash(pairs) => {
                let bounds = (expr.span.start_usize(), expr.span.end_usize());
                let items = item_bounds(expr);
                if self.has_comment_between(bounds, &items) {
                    self.print_list_with_comments(("{", "}"), bounds, &items, |p, i| {
                        let (key, value) = &pairs[i];
                        p.print_expr(key);
                        p.write(":");
                        p.print_value(value);
                    });
                    return;
                }
                if pairs.is_empty() {
                    self.write("{}");
                } else if pairs.len() > 2
                    || (pairs.len() > 1 && pairs.iter().any(|(_, v)| {
                        // Break 2-pair hashes if a value is a long expression
                        // (concat, function call, or column past 30)
                        self.current_column() > 30
                            || matches!(&v.kind,
                                ExprKind::Binary { operator, .. } if binary_op_str(*operator) == "+"
                            )
                    }))
                {
                    // Multi-line for hashes with more than 2 entries, or
                    // 2 entries when already past 30 chars.
                    self.print_items(("{", "}"), pairs.len(), |p, i| {
                        let (key, value) = &pairs[i];
                        p.print_expr(key);
                        p.write(": ");
                        p.print_expr(value);
                    });
                } else {
                    self.write("{");
                    for (i, (k, v)) in pairs.iter().enumerate() {
                        if i > 0 {
                            self.write(", ");
                        }
                        self.print_expr(k);
                        self.write(": ");
                        self.print_expr(v);
                    }
                    self.write("}");
                }
            }
            ExprKind::Block(stmts) => {
                self.write("{");
                self.newline();
                self.print_block_body(stmts);
                self.write("}");
            }
            ExprKind::Assign { target, value } => {
                self.print_expr(target);
                self.write(" =");
                self.print_value(value);
            }
            ExprKind::CompoundAssign {
                target,
                operator,
                value,
            } => {
                self.print_expr(target);
                self.write(" ");
                self.write(&compound_op_str(*operator));
                self.print_value(value);
            }
            ExprKind::PostfixIncrement(inner) => {
                self.print_expr(inner);
                self.write("++");
            }
            ExprKind::PostfixDecrement(inner) => {
                self.print_expr(inner);
                self.write("--");
            }
            ExprKind::LogicalAnd { left, right } => {
                if should_logical_break(self, left, right, " && ") {
                    self.print_wrapped_logical(left, right, "&&");
                } else {
                    self.print_expr(left);
                    self.write(" && ");
                    self.print_expr(right);
                }
            }
            ExprKind::LogicalOr { left, right } => {
                if should_logical_break(self, left, right, " || ") {
                    self.print_wrapped_logical(left, right, "||");
                } else {
                    self.print_expr(left);
                    self.write(" || ");
                    self.print_expr(right);
                }
            }
            ExprKind::NullishCoalescing { left, right } => {
                self.print_expr(left);
                self.write(" ?? ");
                self.print_expr(right);
            }
            ExprKind::Lambda { .. } => self.print_lambda(expr, true),
            ExprKind::If {
                condition,
                then_branch,
                else_branch,
            } => {
                // Ternary `cond ? then : else` — the only surface syntax
                // that produces ExprKind::If (see parser/expressions.rs).
                self.print_expr(condition);
                self.write(" ? ");
                self.print_expr(then_branch);
                self.write(" : ");
                if let Some(eb) = else_branch {
                    self.print_expr(eb);
                } else {
                    self.write("null");
                }
            }
            ExprKind::Match { expression, arms } => {
                self.write("match ");
                self.print_expr(expression);
                self.write(" {");
                self.newline();
                self.with_indent(|p| {
                    for arm in arms {
                        p.print_match_arm(arm);
                    }
                });
                self.write("}");
            }
            ExprKind::ListComprehension { .. } | ExprKind::HashComprehension { .. } => {
                self.write_source_span(expr.span.start_usize(), expr.span.end_usize());
            }
            ExprKind::Spread(inner) => {
                self.write("...");
                self.print_expr(inner);
            }
            ExprKind::Throw(inner) => {
                self.write("throw ");
                self.print_expr(inner);
            }
            ExprKind::Rescue { expr, fallback } => {
                // Never break before `rescue`, however long the line: inside a
                // `try`/`begin` body a `rescue` that opens a line is the
                // block's catch clause, so the modifier silently stopped
                // applying to its expression. The expression can still wrap
                // its own arguments.
                self.print_expr(expr);
                self.write(" rescue ");
                self.print_expr(fallback);
            }
        }
    }

    /// `fn(x) { … }`, on one line when `inline` lets it and its body is one
    /// expression that fits.
    pub(super) fn print_lambda(&mut self, expr: &Expr, inline: bool) {
        let ExprKind::Lambda {
            params,
            return_type,
            body,
        } = &expr.kind
        else {
            return;
        };
        // Prefer `fn(params) { body }` for non-block-param lambdas.
        self.write("fn");
        let opening = return_type
            .as_ref()
            .map_or(0, |ret| 4 + ret.to_string().len())
            + " {".len();
        self.with_tail(opening, |p| p.print_param_list(params));
        if let Some(ret) = return_type {
            self.write(" -> ");
            self.write(&ret.to_string());
        }
        self.write(" {");
        if inline && body.len() == 1 {
            // Inline single-expression bodies: `fn(x) { x * 2 }`. We
            // skip the inline form when the inner expression is
            // itself a Lambda — at statement position inside the
            // outer body, an implicit `fn(...)` would be parsed as a
            // function declaration (which needs a name) and fail.
            // Fall through to the multi-line form, which keeps the
            // `return` keyword and prints via `print_block_body`.
            // Also skip inline when it would exceed MAX_LINE_LENGTH.
            let inner_is_lambda = match &body[0].kind {
                crate::ast::stmt::StmtKind::Expression(e)
                | crate::ast::stmt::StmtKind::Return(Some(e)) => {
                    // Through parentheses too: the multi-line form
                    // prints the inner lambda as `(fn(b) { … })`,
                    // and the next pass must keep that form.
                    matches!(e.without_parens().kind, ExprKind::Lambda { .. })
                }
                _ => false,
            };
            let block_end_line = super::printer::source_end_line(self.source, expr.span);
            let has_inside_comment =
                self.has_comments_in_lines(expr.span.line_usize(), block_end_line + 1);
            if !inner_is_lambda && !has_inside_comment {
                // Width estimate must be source-layout independent (use
                // `span_inline_width`, not raw `.len()` on the source
                // span — the latter includes newlines+continuation
                // indent and so disagrees with the second-pass span,
                // breaking idempotency). The `+9` slack covers the
                // emitted `" { " + " }"` envelope (5 chars) plus enough
                // headroom to ensure any inner Call body the lambda
                // promises to inline can ALSO fit inline at its own
                // print_arg_list check — otherwise the call breaks
                // mid-args and we get an ugly `fn() { f(\n  a,\n  b\n) }`
                // hybrid that the next pass keeps reformatting.
                if let crate::ast::stmt::StmtKind::Expression(e) = &body[0].kind {
                    let body_w = ast_inline_width(self.source, e);
                    let est = self.current_column() + 9 + body_w;
                    if est <= MAX_LINE_LENGTH {
                        self.write(" ");
                        self.print_expr(e);
                        self.write(" }");
                        return;
                    }
                }
                let returned = match &body[0].kind {
                    // `return begin … end` keeps its `return`: a bare
                    // `begin … end` is a statement, not this value.
                    crate::ast::stmt::StmtKind::Return(Some(e))
                        if !is_statement_value(self.source, e) =>
                    {
                        Some(e)
                    }
                    _ => None,
                };
                if let Some(e) = returned {
                    // `return` is stripped on inline emission, so the
                    // envelope size matches the Expression case.
                    let body_w = ast_inline_width(self.source, e);
                    let est = self.current_column() + 9 + body_w;
                    if est <= MAX_LINE_LENGTH {
                        self.write(" ");
                        self.print_expr(e);
                        self.write(" }");
                        return;
                    }
                }
            }
        }
        self.newline();
        let close_line = super::printer::source_end_line(self.source, expr.span);
        self.print_block_body_through(body, Some(close_line));
        self.write("}");
    }

    /// What `expr` adds to the expression it continues: `.name`, `&.name`,
    /// `[index]`, or the arguments of a call.
    pub(super) fn print_link(&mut self, expr: &Expr) {
        match &expr.kind {
            ExprKind::Member { name, .. } => {
                self.write(".");
                self.write(name);
            }
            ExprKind::SafeMember { name, .. } => {
                self.write("&.");
                self.write(name);
            }
            ExprKind::Index { index, .. } => {
                self.write("[");
                self.with_more_tail(1, |p| p.print_expr(index));
                self.write("]");
            }
            ExprKind::Call { callee, arguments } => self.print_call_arguments(callee, arguments),
            _ => {}
        }
    }

    fn print_call_arguments(&mut self, callee: &Expr, arguments: &[Argument]) {
        // `obj.method do … end` needs no empty parens — the parser
        // takes a trailing `do` straight off a member access. Only for
        // a `Member` callee: a bare-identifier callee followed by `do`
        // is DSL-only grammar, so those keep their `()` — except the
        // block-only builtins the parser reads bare (`after_commit do`).
        let bare_do_ok = match &callee.kind {
            ExprKind::Member { .. } => true,
            ExprKind::Variable(name) => {
                crate::parser::expressions::BARE_BLOCK_CALLS.contains(&name.as_str())
            }
            _ => false,
        };
        // `next value` as it is written: like `return`, without parentheses.
        if let (ExprKind::Variable(name), [Argument::Positional(value)]) = (&callee.kind, arguments)
        {
            if name == "next" && !source_has_parens_after(self.source, callee.span.end_usize()) {
                self.write(" ");
                self.print_expr(value);
                return;
            }
        }
        // Preserve () for zero-arg calls so the linter can distinguish
        // function calls (.all(), .keys()) from variable reads (.all).
        // But don't ADD parens to bare DSL forms like `soft_delete`
        // that were written without them in the source.
        if arguments.is_empty() && !source_has_parens_after(self.source, callee.span.end_usize()) {
            // bare call, no source parens — skip "()"
        } else {
            self.print_arg_list_with_callee(arguments, bare_do_ok, callee.span.end_usize());
        }
    }

    /// Wrap a long `&&`/`||` chain across two lines.
    ///
    /// The operator MUST stay at the end of the first line. A Soli statement
    /// ends at its line break, so a continuation line opening with `&&`/`||`
    /// is a parse error ("Unexpected token '&&', expected expression") — the
    /// formatter used to emit exactly that and break the files it touched.
    /// A trailing operator makes the lexer continue onto the next line.
    ///
    /// The continuation gets two indent levels so it stays visually distinct
    /// from the block body one level in:
    ///
    /// ```text
    /// if attrs.keys().includes?("title") &&
    ///     ProductList.title_taken?(pos, title, key)
    ///   return unprocessable()
    /// end
    /// ```
    fn print_wrapped_logical(&mut self, left: &Expr, right: &Expr, op: &str) {
        self.print_expr(left);
        self.write(" ");
        self.write(op);
        self.newline();
        self.with_indent(|p| {
            p.with_indent(|p| {
                p.print_expr(right);
            })
        });
    }

    /// `open` is the offset just past the callee, where the list starts.
    fn print_arg_list(&mut self, args: &[Argument], open: usize) {
        self.print_arg_list_with_callee(args, false, open);
    }

    /// `bare_do_ok` says the callee can carry a trailing `do` with no parens
    /// in front of it (a member access — `items.each do |x| … end`).
    /// Detect a call the user actually wrote as `callee(args) = value`.
    ///
    /// The parser desugars that form by appending `value` as a trailing
    /// positional argument, so the AST is indistinguishable from a plain
    /// call. The source is not: in the assignment form the text between the
    /// last written argument (or the callee, when none were written) and the
    /// value reads `") = "`, where a plain call has `", "`.
    ///
    /// Returns the leading arguments — those inside the parentheses — leaving
    /// the last one to be printed as the assigned value.
    fn call_written_as_assignment<'a>(
        &self,
        callee: &Expr,
        arguments: &'a [Argument],
    ) -> Option<&'a [Argument]> {
        // The desugar always appends a *positional* argument.
        let (Argument::Positional(value), rest) = arguments.split_last()? else {
            return None;
        };
        // With no leading argument the gap starts after the callee, which is
        // where `foo() = value` puts its empty parens.
        let gap_start = match rest.last() {
            Some(prev) => argument_end(prev),
            None => callee.span.end_usize(),
        };
        let gap = self.source.get(gap_start..value.span.start_usize())?;
        gap_is_assignment(gap).then_some(rest)
    }

    fn print_arg_list_with_callee(&mut self, args: &[Argument], bare_do_ok: bool, open: usize) {
        // A block argument in final position prints as Ruby-style
        // `f(a, b) do |x| … end` rather than `f(a, b, &{ … })`. `do … end` and
        // `&{ … }` parse to the same `Lambda`, so the formatter has to pick a
        // canonical spelling, and `do … end` is the one the language docs use.
        // Only the *last* argument can be spelled this way — `do` binds to the
        // end of the call — and not while a surrounding condition or argument
        // value would swallow the `do`.
        if !self.suppress_do_block {
            if let Some((Argument::Block(block), rest)) = args.split_last() {
                // `&:name` stays shorthand — expanding it to `do |__it| … end`
                // would be a step backwards.
                if matches!(block.kind, ExprKind::Lambda { .. })
                    && symbol_to_proc_name(block).is_none()
                    && !rest.iter().any(|a| matches!(a, Argument::Block(_)))
                {
                    if !(rest.is_empty() && bare_do_ok) {
                        self.with_tail(block_opening_width(block), |p| {
                            p.print_arg_list_inner(rest, open)
                        });
                    }
                    // The block opens on the line of the closing paren: a
                    // comment that starts its body follows that line, not the
                    // one the call started on.
                    let last = rest.last().filter(|_| !self.in_interpolation);
                    if let Some(paren) = last.and_then(|last| self.list_paren(open, last)) {
                        self.record_emitted_line(self.source_line_at(paren));
                    }
                    self.print_do_block(block);
                    return;
                }
            }
        }
        self.print_arg_list_inner(args, open);
    }

    /// Emit ` do |params| … end` for a trailing block argument — or keep
    /// ` { |params| expr }` when the source wrote it that way (see
    /// [`Self::try_print_brace_block`]).
    fn print_do_block(&mut self, block: &Expr) {
        let ExprKind::Lambda { params, body, .. } = &block.kind else {
            return;
        };
        if self.try_print_brace_block(block, params, body) {
            return;
        }
        self.write(" do");
        if !params.is_empty() {
            self.write(" |");
            for (i, p) in params.iter().enumerate() {
                if i > 0 {
                    self.write(", ");
                }
                if p.is_block_param {
                    self.write("&");
                }
                self.write(&p.name);
            }
            self.write("|");
        }
        self.newline();
        self.print_block_body(body);
        self.write("end");
    }

    /// A block the source wrote as `{ |x| … }` on one line, whose body is a
    /// single expression, keeps that spelling while it still fits on the line:
    /// `xs.map { |x| x * 2 }`, the form the language docs use for a one-liner.
    /// Every block used to become a three-line `do … end`.
    ///
    /// Only a block written on one line qualifies, so no comment can sit
    /// inside it; a body that prints on several lines (a nested `do` block,
    /// a long hash) falls back to `do … end`, as does a line over the limit.
    fn try_print_brace_block(
        &mut self,
        block: &Expr,
        params: &[crate::ast::Parameter],
        body: &[crate::ast::Stmt],
    ) -> bool {
        if self.no_brace_blocks {
            return false;
        }
        let [stmt] = body else {
            return false;
        };
        let crate::ast::StmtKind::Expression(expr) = &stmt.kind else {
            return false;
        };
        let written = self
            .source
            .get(block.span.start_usize()..block.span.end_usize())
            .unwrap_or("");
        if !written.starts_with('{') || written.contains('\n') {
            return false;
        }
        self.try_single_line_within(self.room(), |p| {
            p.write(" {");
            if !params.is_empty() {
                p.write(" |");
                for (i, param) in params.iter().enumerate() {
                    if i > 0 {
                        p.write(", ");
                    }
                    if param.is_block_param {
                        p.write("&");
                    }
                    p.write(&param.name);
                }
                p.write("|");
            }
            p.write(" ");
            p.plainly(|p| p.print_expr(expr));
            p.write(" }");
        })
    }

    /// Where the `)` of the list opened at `open` is. `None` for a call written
    /// without parentheses (`belongs_to :user`), or not written as a call at
    /// all (an `invariant`): the next `)` of the file is another call's, and
    /// the comments up to it moved into the arguments.
    fn list_paren(&self, open: usize, last: &Argument) -> Option<usize> {
        (self.source.as_bytes().get(open) == Some(&b'('))
            .then(|| self.closing_paren_from(argument_end(last)))
    }

    fn print_arg_list_inner(&mut self, args: &[Argument], open: usize) {
        let arg_count = args.len();
        if let Some(last) = args.last() {
            let end = argument_end(last);
            let bounds = (open, self.list_paren(open, last).unwrap_or(end));
            let items: Vec<_> = args
                .iter()
                .map(|a| (argument_start(a), argument_end(a)))
                .collect();
            if self.has_comment_between(bounds, &items) {
                self.print_list_with_comments(("(", ")"), bounds, &items, |p, i| {
                    p.print_arg(&args[i])
                });
                return;
            }
        }
        if !self.choosing() || args.is_empty() {
            self.print_args_plain(args);
            return;
        }
        // What the last brackets hold may open alone, `f(a, fn(x) {` … `})`:
        // worth it for a body or a long list, not for a word or two.
        let (opens, large) = match args.last() {
            Some(Argument::Positional(e) | Argument::Block(e)) => self.opening(e),
            Some(Argument::Named(named)) => self.opening(&named.value),
            None => (false, false),
        };
        let layouts: &[Layout] = if arg_count == 1 {
            &[Layout::Plain, Layout::Hug, Layout::List]
        } else if !opens {
            &[Layout::Plain, Layout::List]
        } else if large && !has_pair_with_hash(args) {
            &[Layout::Plain, Layout::Hug, Layout::List]
        } else {
            &[Layout::Plain, Layout::List, Layout::Hug]
        };
        let node = args.as_ptr() as usize;
        self.choose(
            (node, Part::Arguments),
            layouts,
            &mut |p, layout| match layout {
                Layout::Plain => p.plainly(|p| p.print_args_plain(args)),
                Layout::Hug => {
                    p.write("(");
                    for (i, arg) in args.iter().enumerate() {
                        if i + 1 < arg_count {
                            p.plainly(|p| p.print_arg(arg));
                            p.write(", ");
                        } else {
                            p.with_more_tail(1, |p| p.print_arg(arg));
                        }
                    }
                    p.write(")");
                }
                _ => p.print_items(("(", ")"), arg_count, |p, i| {
                    p.with_tail(usize::from(i + 1 < arg_count), |p| p.print_arg(&args[i]))
                }),
            },
        );
    }

    /// Whether `expr` has brackets to open, and enough in them.
    fn opening(&self, expr: &Expr) -> (bool, bool) {
        match &expr.kind {
            ExprKind::Lambda { .. } => (true, true),
            ExprKind::Hash(_) | ExprKind::Array(_) => {
                (true, ast_inline_width(self.source, expr) > 40)
            }
            _ => (false, false),
        }
    }

    fn print_args_plain(&mut self, args: &[Argument]) {
        let arg_count = args.len();
        // If the estimated inline width exceeds MAX_LINE_LENGTH, break
        // arguments across multiple lines so the formatter doesn't produce
        // lines the linter will flag as style/line-length violations.
        let multi_line = (|| {
            if arg_count <= 1 {
                return false; // Single-arg calls break via their internal formatting
            }
            // For 2-arg calls: break if the total would exceed the limit,
            // or if any argument is a hash with more than 1 pair.
            if has_pair_with_hash(args) {
                return true;
            }
            // For args that are themselves multi-line-prone (lambdas with
            // statement-blocks, 2+ pair hashes, 3+ element arrays), only
            // count their opening token — the body multi-lines on its own
            // and contributes only the opening to the current line.
            // Source-derived widths must collapse to the *same* value
            // regardless of whether the source currently has the arg
            // expanded or compact; otherwise fmt oscillates between
            // wrapping and inlining the call. We use `span_inline_width`
            // (layout-independent) and treat multi-line-prone args as
            // fixed-size openings (~6 chars for `fn() {`, 1 for `[`/`{`).
            let args_w: usize = args.iter().map(|a| {
                // Count the `name: ` / `&` prefix too — omitting it lets wide
                // named-argument calls slip under the limit and overflow.
                let (prefix, expr) = match a {
                    Argument::Positional(e) => (0, e),
                    Argument::Named(na) => (na.name.len() + 2, &na.value),
                    Argument::Block(e) => (1, e),
                };
                prefix
                    + if super::statements::expr_likely_breaks(expr) {
                        arg_opening_width(expr)
                    } else {
                        // No clamp here. A `.min(60)` used to cap each arg's
                        // contribution, so a call with one wide argument (a
                        // long string literal, say) was estimated 30+ chars
                        // narrower than it prints and got inlined past the
                        // limit — `soli fmt` then emitted lines `soli lint`
                        // rejected with style/line-length.
                        ast_inline_width(self.source, expr)
                    }
            }).sum::<usize>()
                + 2 // "()"
                + (arg_count.saturating_sub(1)) * 2; // ", "
                                                     // +2 slack absorbs minor byte/char drift (multi-byte chars
                                                     // push emission past the char-count estimate by a couple bytes)
                                                     // and any trailing `;`/` }` the caller appends.
            self.current_column() + args_w + 2 > MAX_LINE_LENGTH
        })();

        if multi_line {
            self.print_items(("(", ")"), arg_count, |p, i| p.print_arg(&args[i]));
        } else {
            self.write("(");
            for (i, a) in args.iter().enumerate() {
                if i > 0 {
                    self.write(", ");
                }
                self.print_arg(a);
            }
            self.write(")");
        }
    }

    fn print_arg(&mut self, a: &Argument) {
        // Anything printed *inside* the parens is an argument value, and a
        // `do` there would bind to the enclosing call rather than the nested
        // one (the parser guards the same case with `no_trailing_do`). Nested
        // block arguments therefore keep the unambiguous `&{ … }` spelling;
        // only the call's own trailing block becomes `do … end`.
        match a {
            Argument::Positional(e) => self.without_do_blocks(|p| p.print_expr(e)),
            Argument::Named(na) => {
                self.write(&na.name);
                self.write(":");
                self.without_do_blocks(|p| p.print_value(&na.value));
            }
            Argument::Block(e) => {
                if let Some(name) = symbol_to_proc_name(e) {
                    self.write("&:");
                    self.write(name);
                } else {
                    self.write("&");
                    self.without_do_blocks(|p| p.print_block_arg_expr(e));
                }
            }
        }
    }

    fn print_block_arg_expr(&mut self, e: &Expr) {
        match &e.kind {
            ExprKind::Lambda { params, body, .. } => {
                self.write("{");
                if !params.is_empty() {
                    self.write(" |");
                    for (i, p) in params.iter().enumerate() {
                        if i > 0 {
                            self.write(", ");
                        }
                        if p.is_block_param {
                            self.write("&");
                        }
                        self.write(&p.name);
                    }
                    self.write("|");
                }
                if body.is_empty() {
                    self.write(" }");
                } else {
                    self.newline();
                    self.print_block_body(body);
                    self.write("}");
                }
            }
            _ => self.print_expr(e),
        }
    }

    /// Print a binary operation. For string concatenation (`+`), estimate the
    /// total width before printing and break the chain into continuation lines
    /// when it would exceed MAX_LINE_LENGTH.
    fn print_binary_op(&mut self, left: &Expr, operator: BinaryOp, right: &Expr) {
        let op_str = binary_op_str(operator);

        // For + concatenation: estimate total width and break across lines
        // if it would exceed the limit. Use `span_inline_width` so the same
        // expression produces the same width regardless of whether the
        // source currently has it inline or wrapped — required for fmt
        // idempotency.
        if op_str == "+" || op_str == "||" || op_str == "&&" {
            let left_src = span_inline_width(self.source, left.span);
            let right_src = span_inline_width(self.source, right.span);
            let total = self.current_column() + left_src + 3 + right_src.min(80);

            if total + 12 > MAX_LINE_LENGTH {
                // Recursive multi-line: print left inline (which may itself
                // trigger this check at inner levels), then break right.
                self.print_expr(left);
                if self.fit.in_condition {
                    // A line of a condition may not start with `+`.
                    self.write(" +");
                    self.newline();
                    self.with_indent(|p| p.with_indent(|p| p.print_expr(right)));
                } else {
                    self.newline();
                    self.write("+ ");
                    self.print_expr(right);
                }
                return;
            }
        }

        self.print_expr(left);
        self.write(" ");
        self.write(&op_str);
        self.write(" ");
        self.print_expr(right);
    }

    fn print_match_arm(&mut self, arm: &MatchArm) {
        self.print_match_pattern(&arm.pattern);
        if let Some(g) = &arm.guard {
            self.write(" if ");
            self.print_expr(g);
        }
        self.write(" => ");
        self.with_tail(1, |p| p.print_expr(&arm.body));
        self.write(",");
        self.newline();
    }

    fn print_interpolated_string(&mut self, span: crate::span::Span, parts: &[InterpolatedPart]) {
        // Each `#{…}` was parsed on its own, so its spans count from the start
        // of its text, not of the file. Printing it against the file read the
        // wrong byte for `@x` (whose node is `this.x`) and wrote `this.x`.
        // Print each one against its own text, recovered from the source.
        let expr_count = parts
            .iter()
            .filter(|p| matches!(p, InterpolatedPart::Expression(_)))
            .count();
        let sources = interpolation_sources(self.source, span)
            .filter(|found| found.len() == expr_count)
            .unwrap_or_default();
        let mut sources = sources.into_iter();

        self.write("\"");
        for part in parts {
            match part {
                InterpolatedPart::Literal(s) => {
                    for c in s.chars() {
                        match escape_literal_char(c) {
                            Some(escaped) => self.write(&escaped),
                            None => {
                                let mut buf = [0u8; 4];
                                self.write(c.encode_utf8(&mut buf));
                            }
                        }
                    }
                }
                InterpolatedPart::Expression(e) => {
                    self.write("#{");
                    match sources.next() {
                        Some(own) => {
                            let file = std::mem::replace(&mut self.source, own);
                            let nested = std::mem::replace(&mut self.in_interpolation, true);
                            self.print_expr(e);
                            self.in_interpolation = nested;
                            self.source = file;
                        }
                        None => self.print_expr(e),
                    }
                    self.write("}");
                }
            }
        }
        self.write("\"");
    }

    /// Copy a string literal from the source, quotes included (a string's
    /// span stops short of both).
    fn write_string_literal_source(&mut self, span: crate::span::Span) {
        let mut start = span.start_usize().min(self.source.len());
        if start > 0
            && self.source.as_bytes()[start] != b'"'
            && self.source.as_bytes()[start - 1] == b'"'
        {
            start -= 1;
        }
        let mut end = span.end_usize().min(self.source.len());
        if self.source.as_bytes().get(end) == Some(&b'"') {
            end += 1;
        }
        self.write_source_span(start, end);
    }

    fn print_match_pattern(&mut self, p: &MatchPattern) {
        match p {
            MatchPattern::Wildcard => self.write("_"),
            MatchPattern::Variable(name) => self.write(name),
            // The type-first spelling, `Int: n`.
            MatchPattern::Typed { name, type_name } => {
                self.write(type_name);
                self.write(": ");
                self.write(name);
            }
            // `nil` and `null` are one value; a pattern has no source span to
            // read the author's spelling from, so write the house one.
            MatchPattern::Literal(ExprKind::Null) => self.write("nil"),
            MatchPattern::Literal(kind) => {
                // Re-wrap into a temporary Expr to reuse the literal printer.
                let tmp_expr = Expr {
                    kind: kind.clone(),
                    span: crate::span::Span::new(0, 0, 0, 0),
                };
                self.print_expr(&tmp_expr);
            }
            MatchPattern::Array { elements, rest } => {
                self.write("[");
                for (i, el) in elements.iter().enumerate() {
                    if i > 0 {
                        self.write(", ");
                    }
                    self.print_match_pattern(el);
                }
                if let Some(rest_name) = rest {
                    if !elements.is_empty() {
                        self.write(", ");
                    }
                    self.write("...");
                    self.write(rest_name);
                }
                self.write("]");
            }
            MatchPattern::Hash { fields, rest } => {
                self.write("{");
                for (i, (name, pat)) in fields.iter().enumerate() {
                    if i > 0 {
                        self.write(", ");
                    }
                    self.write(name);
                    self.write(": ");
                    self.print_match_pattern(pat);
                }
                if let Some(rest_name) = rest {
                    if !fields.is_empty() {
                        self.write(", ");
                    }
                    self.write("...");
                    self.write(rest_name);
                }
                self.write("}");
            }
            // `v: Type`, printed back with the author's name: `_: Type`
            // does not parse, `_` being the wildcard.
            MatchPattern::Destructuring { name, type_name } => {
                self.write(name);
                self.write(": ");
                self.write(type_name);
            }
            MatchPattern::EnumVariant {
                enum_name,
                variant_name,
                bindings,
            } => {
                self.write(enum_name);
                self.write(".");
                self.write(variant_name);
                if !bindings.is_empty() {
                    self.write("(");
                    for (i, pat) in bindings.iter().enumerate() {
                        if i > 0 {
                            self.write(", ");
                        }
                        self.print_match_pattern(pat);
                    }
                    self.write(")");
                }
            }
        }
    }
}

fn binary_op_str(op: BinaryOp) -> String {
    op.to_string()
}

fn compound_op_str(op: CompoundOp) -> String {
    op.to_string()
}

/// Inspect source bytes starting at `at` (the position right after a call's
/// callee). Returns true if the first non-whitespace byte is `(` — i.e., the
/// source spelled the call with parens. Used to preserve paren-less DSL forms
/// like `class TestSoft < Model\n  soft_delete\nend` that the parser rejects
/// when surrounded by parens.
pub(super) fn source_has_parens_after(source: &str, at: usize) -> bool {
    let bytes = source.as_bytes();
    let mut i = at.min(bytes.len());
    while i < bytes.len() && (bytes[i] == b' ' || bytes[i] == b'\t') {
        i += 1;
    }
    bytes.get(i) == Some(&b'(')
}

/// Whether `args` is two arguments, one of them a hash of several pairs.
fn has_pair_with_hash(args: &[Argument]) -> bool {
    args.len() == 2
        && args.iter().any(|a| {
            matches!(a, Argument::Positional(e)
                if matches!(&e.kind, ExprKind::Hash(pairs) if pairs.len() > 1))
        })
}

/// Where each item of an array or a hash starts and ends in the source.
fn item_bounds(expr: &Expr) -> Vec<(usize, usize)> {
    match &expr.kind {
        ExprKind::Array(items) => items
            .iter()
            .map(|e| (e.span.start_usize(), e.span.end_usize()))
            .collect(),
        ExprKind::Hash(pairs) => pairs
            .iter()
            .map(|(k, v)| (k.span.start_usize(), v.span.end_usize()))
            .collect(),
        _ => Vec::new(),
    }
}

/// Byte offset of an argument's first character in the source.
fn argument_start(arg: &Argument) -> usize {
    match arg {
        Argument::Positional(e) | Argument::Block(e) => e.span.start_usize(),
        Argument::Named(na) => na.span.start_usize(),
    }
}

/// Whether `e` prints with a leading `-`: after a unary minus, `--1` is no
/// longer a negated number and does not parse.
fn starts_with_minus(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Unary {
            operator: UnaryOp::Negate,
            ..
        } => true,
        ExprKind::IntLiteral(n) => *n < 0,
        ExprKind::FloatLiteral(n) => n.is_sign_negative(),
        ExprKind::DecimalLiteral(s) => s.starts_with('-'),
        _ => false,
    }
}

/// [`is_try_expression`], for any expression.
fn is_statement_value(source: &str, e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Call { callee, arguments } => {
            is_try_expression(source, e.span, callee, arguments)
        }
        _ => false,
    }
}

/// Byte offset just past an argument in the source.
fn argument_end(arg: &Argument) -> usize {
    match arg {
        Argument::Positional(e) | Argument::Block(e) => e.span.end_usize(),
        Argument::Named(na) => na.value.span.end_usize(),
    }
}

/// True when the text separating a call's last written argument from its
/// trailing one spells the `) = ` of an assignment rather than the `, ` of
/// another argument.
///
/// Requires a closing paren so a bare `foo = value` can't reach here, and a
/// trailing `=` that is not part of `==`, `!=`, `<=`, `>=` or `=>`.
fn gap_is_assignment(gap: &str) -> bool {
    if !gap.contains(')') {
        return false;
    }
    let trimmed = gap.trim_end();
    let Some(before_eq) = trimmed.strip_suffix('=') else {
        return false;
    };
    !before_eq.ends_with(['=', '!', '<', '>'])
}

/// The node `statement_as_value` builds for a `try`, `if` or `unless` used as
/// a value: a call, with no argument, of a parameterless lambda whose only
/// statement is that statement, at a span the source spells with its keyword.
fn is_try_expression(
    source: &str,
    span: crate::span::Span,
    callee: &Expr,
    arguments: &[crate::ast::expr::Argument],
) -> bool {
    let ExprKind::Lambda { params, body, .. } = &callee.kind else {
        return false;
    };
    arguments.is_empty()
        && params.is_empty()
        && body.len() == 1
        && source.get(span.start_usize()..).is_some_and(|rest| {
            // `begin` is `try` to the lexer: both spell the same statement.
            let keywords: &[&str] = match body[0].kind {
                crate::ast::stmt::StmtKind::Try { .. } => &["try", "begin"],
                crate::ast::stmt::StmtKind::If { .. } => &["if"],
                crate::ast::stmt::StmtKind::Unless { .. } => &["unless"],
                crate::ast::stmt::StmtKind::Case { .. } => &["case"],
                _ => return false,
            };
            keywords.iter().any(|keyword| {
                rest.strip_prefix(keyword).is_some_and(|after| {
                    !after.starts_with(|c: char| c.is_alphanumeric() || c == '_')
                })
            })
        })
}

/// The text inside each `#{…}` of the string literal at `span`, in order, as
/// slices of `source`. `None` when the bytes there are not a string literal.
fn interpolation_sources(source: &str, span: crate::span::Span) -> Option<Vec<&str>> {
    let bytes = source.as_bytes();
    let mut start = span.start_usize().min(bytes.len());
    // A string's span may start after its opening quote.
    if !matches!(bytes.get(start), Some(b'"' | b'\'')) && start > 0 {
        start -= 1;
    }
    let quote = *bytes.get(start)?;
    if quote != b'"' && quote != b'\'' {
        return None;
    }
    let mut found = Vec::new();
    skip_string(bytes, start + 1, quote, &mut Some(&mut found))?;
    Some(found.into_iter().map(|(a, b)| &source[a..b]).collect())
}

/// Walk a string body from `i` (just past its opening `quote`) to the byte
/// after its closing quote, recording the `(start, end)` of each top-level
/// `#{…}` body in `found`. Nested strings and braces inside `#{…}` are skipped.
fn skip_string(
    bytes: &[u8],
    mut i: usize,
    quote: u8,
    found: &mut Option<&mut Vec<(usize, usize)>>,
) -> Option<usize> {
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 2,
            c if c == quote => return Some(i + 1),
            b'#' if bytes.get(i + 1) == Some(&b'{') => {
                let body = i + 2;
                let end = skip_interpolation(bytes, body)?;
                if let Some(found) = found.as_deref_mut() {
                    found.push((body, end));
                }
                i = end + 1;
            }
            _ => i += 1,
        }
    }
    None
}

/// From the first byte of a `#{…}` body, the index of its closing `}`.
fn skip_interpolation(bytes: &[u8], mut i: usize) -> Option<usize> {
    let mut depth = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'"' | b'\'' => i = skip_string(bytes, i + 1, bytes[i], &mut None)?,
            b'{' => {
                depth += 1;
                i += 1;
            }
            b'}' if depth == 0 => return Some(i),
            b'}' => {
                depth -= 1;
                i += 1;
            }
            _ => i += 1,
        }
    }
    None
}

/// True when the source byte at `at` is `@` — used to distinguish the
/// `@name` instance-var sigil from `this.name` (they share an AST node).
fn source_starts_with_at(source: &str, at: usize) -> bool {
    source.as_bytes().get(at) == Some(&b'@')
}

/// True when the source bytes starting at `at` spell `nil` (Soli accepts
/// `nil` and `null` interchangeably). Lets the formatter preserve the
/// user's choice rather than normalizing all null literals to `null`.
fn source_starts_with_nil(source: &str, at: usize) -> bool {
    let bytes = source.as_bytes();
    if bytes.get(at..at + 3) == Some(b"nil") {
        // Word boundary: next byte (if any) must not be an identifier char.
        match bytes.get(at + 3).copied() {
            Some(c) => !(c.is_ascii_alphanumeric() || c == b'_'),
            None => true,
        }
    } else {
        false
    }
}

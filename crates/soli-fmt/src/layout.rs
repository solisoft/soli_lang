//! Where a statement breaks when one of its lines is too long.
//!
//! `Printer::print_plain` decides from estimates, and has no place to break
//! some code at all (a chain, a ternary): what it leaves over
//! [`MAX_LINE_LENGTH`] is what `soli lint` refuses. So each statement is
//! rehearsed — printed, measured, taken back — and one with a line too long
//! is laid out again, each expression that does not fit taking the first of
//! its [`Layout`]s that does.
//!
//! When none does, the one with the fewest long lines is kept, the earliest
//! on a tie: a line nothing can shorten, one long string, moves nothing
//! around it. A nested statement chooses for itself, so a rehearsal leaves the
//! bodies of blocks out.

use std::collections::HashMap;

use crate::ast::expr::{Argument, Expr, ExprKind};

use super::expressions::{arg_opening_width, ast_inline_width, source_has_parens_after};
use super::printer::{Printer, MAX_LINE_LENGTH};

/// The nesting past which an expression is printed as `print_plain` does: the
/// trials recurse several frames per level, and `"a" + "b" + …` may be a
/// thousand levels deep.
const MAX_DEPTH: usize = 60;

/// What may follow an operator on the line where its left side ends.
const SHORT_OPERAND: usize = 20;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Layout {
    /// What `print_plain` does, inside and out.
    Plain,
    /// The same shape, each part choosing its own layout.
    Inner,
    /// Only the last brackets open: `Post.where(a).update({` … `})`.
    Hug,
    /// One item per line, between the brackets.
    List,
    /// One `.call(…)` per line.
    Chain,
    /// A new line at the operator.
    Break,
    /// The value on the line after its `=` or its `:`.
    Next,
    /// A lambda's body on lines of its own.
    Block,
}

use Layout::*;

/// What a choice is about: an expression has its arguments, and its place
/// after `=`, to lay out as well.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Part {
    Expression,
    Arguments,
    Parameters,
    Value,
}

/// All a choice depends on, so it is made once however often its line is
/// rehearsed: without it, nested brackets take exponential time.
#[derive(PartialEq, Eq, Hash)]
struct Place {
    node: usize,
    part: Part,
    column: usize,
    indent: usize,
    tail: usize,
    in_condition: bool,
    suppress_do_block: bool,
    no_brace_blocks: bool,
}

/// The state of the printer that lays long lines out.
#[derive(Default)]
pub(crate) struct Fit {
    /// Off for the second try of a file whose long lines, broken, would not
    /// give the same program.
    pub(crate) allowed: bool,
    /// The statement being printed is laid out again.
    wrapping: bool,
    /// Its expressions choose their layout, where `wrapping` lets them.
    choosing: bool,
    /// What is printed is measured, then taken back.
    pub(super) rehearsing: bool,
    /// How much has to follow on the line where the expression ends.
    tail: usize,
    /// Inside an `if`, `elsif`, `unless` or `while` condition, where no line
    /// may start with `.`, `?` or an operator — not even between brackets.
    pub(super) in_condition: bool,
    depth: usize,
    choices: HashMap<Place, Layout>,
    /// A statement was laid out again, so the text may still move when it is
    /// formatted once more.
    pub(crate) relaid: bool,
}

impl Printer<'_> {
    // ---------- a statement ----------

    /// Print the lines `print` writes (a statement, or the header of one) in
    /// the first layout that leaves none too long. `comment` is the width of
    /// the comment that follows on the last of them.
    pub(super) fn fit_lines(&mut self, comment: usize, print: &mut dyn FnMut(&mut Self)) {
        let outer = std::mem::take(&mut self.fit.choices);
        let nested = (self.fit.wrapping, self.fit.choosing, self.fit.tail);
        let depth = std::mem::take(&mut self.fit.depth);
        let braces = std::mem::take(&mut self.no_brace_blocks);

        let (wrap, no_braces) = self.statement_layout(comment, print);
        self.fit.relaid |= (wrap || no_braces) && !self.fit.rehearsing;
        self.print_statement(wrap, no_braces, print);

        self.no_brace_blocks = braces;
        self.fit.depth = depth;
        (self.fit.wrapping, self.fit.choosing, self.fit.tail) = nested;
        self.fit.choices = outer;
    }

    /// Whether to lay the statement out again, and whether to write its
    /// one-line `{ |x| … }` blocks as `do … end`, which breaks the line.
    fn statement_layout(
        &mut self,
        comment: usize,
        print: &mut dyn FnMut(&mut Self),
    ) -> (bool, bool) {
        const PLAIN: (bool, bool) = (false, false);
        const NO_BRACES: (bool, bool) = (false, true);
        let mut long = |p: &mut Self, (wrap, no_braces), comment| {
            p.rehearse(comment, |p| p.print_statement(wrap, no_braces, print))
        };
        if long(self, PLAIN, comment) == 0 {
            return PLAIN;
        }
        let fewest = long(self, PLAIN, 0);
        if fewest == 0 {
            // Only its comment is too long, and no layout shortens that.
            let moved = long(self, NO_BRACES, comment) == 0;
            return if moved { NO_BRACES } else { PLAIN };
        }
        // A `# soli-lint-disable-next-line` is about the line under it, where
        // what it silences has to stay.
        let layouts: &[(bool, bool)] =
            if self.fit.allowed && !self.follows("soli-lint-disable-next-line") {
                &[(true, false), NO_BRACES, (true, true)]
            } else {
                &[NO_BRACES]
            };
        let mut best = (fewest, PLAIN);
        for layout in layouts {
            let long = long(self, *layout, 0);
            if long < best.0 {
                best = (long, *layout);
            }
            if long == 0 {
                break;
            }
        }
        best.1
    }

    fn print_statement(&mut self, wrap: bool, no_braces: bool, print: &mut dyn FnMut(&mut Self)) {
        self.fit.wrapping = wrap;
        self.fit.choosing = wrap;
        self.fit.tail = 0;
        self.no_brace_blocks = no_braces;
        print(self);
    }

    /// Run `print`, take back what it wrote, and count the lines it left too
    /// long, `tail` more characters following on the last one.
    pub(super) fn rehearse(&mut self, tail: usize, print: impl FnOnce(&mut Self)) -> usize {
        let start = self.position();
        let outer = std::mem::replace(&mut self.fit.rehearsing, true);
        print(self);
        self.fit.rehearsing = outer;
        let long = self.long_lines_since(&start, tail);
        self.go_back_to(start);
        long
    }

    // ---------- an expression ----------

    /// Whether the expressions of the statement choose their layout.
    pub(super) fn choosing(&self) -> bool {
        self.fit.choosing
    }

    /// The last column a one-line `{ |x| … }` block may end at.
    pub(super) fn room(&self) -> usize {
        let tail = if self.fit.wrapping { self.fit.tail } else { 0 };
        MAX_LINE_LENGTH.saturating_sub(tail)
    }

    /// Print with `print` as `print_plain` does, whatever is around.
    pub(super) fn plainly(&mut self, print: impl FnOnce(&mut Self)) {
        let outer = std::mem::replace(&mut self.fit.choosing, false);
        print(self);
        self.fit.choosing = outer;
    }

    /// Print with `print` something `tail` more characters follow on its line.
    pub(super) fn with_tail(&mut self, tail: usize, print: impl FnOnce(&mut Self)) {
        let outer = std::mem::replace(&mut self.fit.tail, tail);
        print(self);
        self.fit.tail = outer;
    }

    /// The same, after which comes what follows the expression it ends.
    pub(super) fn with_more_tail(&mut self, more: usize, print: impl FnOnce(&mut Self)) {
        self.with_tail(self.fit.tail + more, print);
    }

    /// Print a condition: see [`Fit::in_condition`].
    pub(super) fn in_condition(&mut self, print: impl FnOnce(&mut Self)) {
        let outer = std::mem::replace(&mut self.fit.in_condition, true);
        print(self);
        self.fit.in_condition = outer;
    }

    /// Print `node` in the first of `layouts` that leaves no line too long,
    /// else in the one that leaves the fewest.
    pub(super) fn choose(
        &mut self,
        (node, part): (usize, Part),
        layouts: &[Layout],
        print: &mut dyn FnMut(&mut Self, Layout),
    ) {
        if let [only] = layouts {
            print(self, *only);
            return;
        }
        let place = Place {
            node,
            part,
            column: self.pending_column(),
            indent: self.indent_level(),
            tail: self.fit.tail,
            in_condition: self.fit.in_condition,
            suppress_do_block: self.suppress_do_block,
            no_brace_blocks: self.no_brace_blocks,
        };
        self.fit.depth += 1;
        let chosen = match self.fit.choices.get(&place) {
            Some(layout) => *layout,
            None => {
                let mut best = (usize::MAX, Plain);
                for layout in layouts {
                    let long = self.rehearse(self.fit.tail, |p| print(p, *layout));
                    if long < best.0 {
                        best = (long, *layout);
                    }
                    if long == 0 {
                        break;
                    }
                }
                self.fit.choices.insert(place, best.1);
                best.1
            }
        };
        print(self, chosen);
        self.fit.depth -= 1;
    }

    pub(super) fn fit_expr(&mut self, expr: &Expr) {
        let layouts = self.layouts_of(expr);
        let node = std::ptr::from_ref(expr) as usize;
        self.choose((node, Part::Expression), layouts, &mut |p, layout| {
            p.print_as(expr, layout)
        });
    }

    fn layouts_of(&self, expr: &Expr) -> &'static [Layout] {
        const PARTS: &[Layout] = &[Plain, Inner];
        const OPERATOR: &[Layout] = &[Plain, Break, Inner];
        if self.fit.depth > MAX_DEPTH {
            return &[Plain];
        }
        match &expr.kind {
            ExprKind::Call { .. }
            | ExprKind::Member { .. }
            | ExprKind::SafeMember { .. }
            | ExprKind::Index { .. } => {
                if self.is_copied(expr) {
                    &[Plain]
                } else if self.is_assignment_call(expr) {
                    PARTS
                } else {
                    self.chain_layouts(expr)
                }
            }
            ExprKind::Binary { left, right, .. } | ExprKind::NullishCoalescing { left, right } => {
                // `rows.filter(…).length > 0` breaks in its left side.
                let after = ast_inline_width(self.source, right) <= SHORT_OPERAND;
                if after && self.layouts_of(left).len() > 1 {
                    &[Plain, Inner, Break]
                } else {
                    OPERATOR
                }
            }
            ExprKind::LogicalAnd { .. }
            | ExprKind::LogicalOr { .. }
            | ExprKind::Pipeline { .. } => OPERATOR,
            ExprKind::If { .. } if !self.fit.in_condition => OPERATOR,
            ExprKind::Lambda { body, .. } if !body.is_empty() => &[Plain, Block],
            ExprKind::Array(items) => match (items.as_slice(), self.has_comment_in(expr)) {
                ([], _) => &[Plain],
                (_, true) => PARTS,
                ([_], _) => &[Plain, Inner, List],
                _ => &[Plain, List],
            },
            ExprKind::Hash(pairs) => match (pairs.as_slice(), self.has_comment_in(expr)) {
                ([], _) => &[Plain],
                (_, true) => PARTS,
                _ => &[Plain, List],
            },
            ExprKind::If { .. }
            | ExprKind::Lambda { .. }
            | ExprKind::New { .. }
            | ExprKind::Grouping(_)
            | ExprKind::Unary { .. }
            | ExprKind::Spread(_)
            | ExprKind::Throw(_)
            | ExprKind::Assign { .. }
            | ExprKind::CompoundAssign { .. }
            | ExprKind::Rescue { .. }
            | ExprKind::Match { .. }
            | ExprKind::Block(_) => PARTS,
            _ => &[Plain],
        }
    }

    fn print_as(&mut self, expr: &Expr, layout: Layout) {
        if layout == Plain {
            self.plainly(|p| p.print_plain(expr));
            return;
        }
        match &expr.kind {
            ExprKind::Call { .. }
            | ExprKind::Member { .. }
            | ExprKind::SafeMember { .. }
            | ExprKind::Index { .. }
                if !self.is_assignment_call(expr) =>
            {
                self.print_chain(expr, layout)
            }
            ExprKind::Binary {
                left,
                operator,
                right,
            } => self.print_operator(left, &operator.to_string(), right, layout),
            ExprKind::LogicalAnd { left, right } => self.print_operator(left, "&&", right, layout),
            ExprKind::LogicalOr { left, right } => self.print_operator(left, "||", right, layout),
            ExprKind::NullishCoalescing { left, right } => {
                self.print_operator(left, "??", right, layout)
            }
            ExprKind::Pipeline { left, right } => self.print_operator(left, "|>", right, layout),
            ExprKind::If {
                condition,
                then_branch,
                else_branch: Some(else_branch),
            } => self.print_ternary(condition, then_branch, else_branch, layout),
            ExprKind::Lambda { .. } if layout == Block => self.print_lambda(expr, false),
            ExprKind::Array(items) => {
                let last = items.len() - 1;
                if layout == List {
                    self.print_items(("[", "]"), items.len(), |p, i| {
                        p.with_tail(usize::from(i < last), |p| p.print_expr(&items[i]))
                    });
                } else if let ([only], false) = (items.as_slice(), self.has_comment_in(expr)) {
                    self.write("[");
                    self.with_more_tail(1, |p| p.print_expr(only));
                    self.write("]");
                } else {
                    self.print_plain(expr);
                }
            }
            ExprKind::Hash(pairs) if layout == List => {
                let last = pairs.len() - 1;
                self.print_items(("{", "}"), pairs.len(), |p, i| {
                    let (key, value) = &pairs[i];
                    p.with_tail(1, |p| p.print_expr(key));
                    p.write(":");
                    p.with_tail(usize::from(i < last), |p| p.print_value(value));
                });
            }
            ExprKind::Grouping(inner) => {
                self.write("(");
                self.with_more_tail(1, |p| p.print_expr(inner));
                self.write(")");
            }
            ExprKind::Rescue { expr, fallback } => {
                let after = " rescue ".len() + ast_inline_width(self.source, fallback);
                self.with_more_tail(after, |p| p.print_expr(expr));
                self.write(" rescue ");
                self.print_expr(fallback);
            }
            // The shape is the plain one: its parts choose.
            _ => self.print_plain(expr),
        }
    }

    /// A list between brackets, one item per line.
    pub(super) fn print_items(
        &mut self,
        (open, close): (&str, &str),
        count: usize,
        mut print: impl FnMut(&mut Self, usize),
    ) {
        self.write(open);
        self.newline();
        self.with_indent(|p| {
            for i in 0..count {
                if i > 0 {
                    p.write(",");
                    p.newline();
                }
                print(p, i);
            }
        });
        self.newline();
        self.write(close);
    }

    /// The value after an `=` or a `:` already printed: on that line, or on
    /// the next one when that alone makes it fit.
    pub(super) fn print_value(&mut self, value: &Expr) {
        let opens_line = !matches!(
            value.kind,
            ExprKind::Lambda { .. }
                | ExprKind::Hash(_)
                | ExprKind::Array(_)
                | ExprKind::Match { .. }
                | ExprKind::Block(_)
                | ExprKind::SdqlBlock { .. }
                | ExprKind::ZeusBlock { .. }
        ) && !matches!(&value.kind, ExprKind::StringLiteral(s) if s.contains('\n'))
            && !self.is_copied(value);
        let layouts: &[Layout] = if self.choosing() && opens_line && !self.fit.in_condition {
            &[Inner, Next]
        } else {
            &[Inner]
        };
        let node = std::ptr::from_ref(value) as usize;
        self.choose((node, Part::Value), layouts, &mut |p, layout| {
            if layout == Next {
                p.newline();
                p.with_indent(|p| p.print_expr(value));
            } else {
                p.write(" ");
                p.print_expr(value);
            }
        });
    }

    fn print_operator(&mut self, left: &Expr, op: &str, right: &Expr, layout: Layout) {
        let logical = matches!(op, "&&" | "||");
        if layout != Break {
            let width = ast_inline_width(self.source, right);
            let after = if width <= SHORT_OPERAND {
                width + self.fit.tail
            } else {
                0
            };
            self.with_tail(op.len() + 2 + after, |p| p.print_expr(left));
            self.write(&format!(" {op} "));
            self.print_expr(right);
        } else if matches!(op, "+" | "|>") && !self.fit.in_condition {
            self.with_tail(0, |p| p.print_expr(left));
            self.newline();
            let print = |p: &mut Self| {
                p.write(&format!("{op} "));
                p.print_expr(right);
            };
            // `+` stays under the value it adds to, as `print_plain` has it.
            if op == "+" {
                print(self);
            } else {
                self.with_indent(print);
            }
        } else {
            self.with_tail(op.len() + 1, |p| p.print_expr(left));
            self.write(&format!(" {op}"));
            self.newline();
            // Two levels in a condition: one is where the body starts.
            let print = |p: &mut Self| p.print_expr(right);
            if logical || self.fit.in_condition {
                self.with_indent(|p| p.with_indent(print));
            } else {
                self.with_indent(print);
            }
        }
    }

    fn print_ternary(&mut self, condition: &Expr, yes: &Expr, no: &Expr, layout: Layout) {
        if layout == Break {
            self.with_tail(0, |p| p.print_expr(condition));
            self.with_indent(|p| {
                p.newline();
                p.write("? ");
                p.with_tail(0, |p| p.print_expr(yes));
                p.newline();
                p.write(": ");
                p.print_expr(no);
            });
        } else {
            self.with_tail(3, |p| p.print_expr(condition));
            self.write(" ? ");
            self.with_tail(3, |p| p.print_expr(yes));
            self.write(" : ");
            self.print_expr(no);
        }
    }

    // ---------- a chain: `Post.where(…).order(…).first["title"]` ----------

    fn chain_layouts(&self, expr: &Expr) -> &'static [Layout] {
        let (base, links) = self.chain(expr);
        let mut brackets = links.iter().filter(|link| has_brackets(link));
        let last = brackets.next_back();
        let several = brackets.next().is_some();
        let calls = segment_starts(base, &links).len();
        if calls == 0 || self.fit.in_condition {
            let breaks_inside = !links.is_empty() && self.layouts_of(base).len() > 1;
            match last {
                Some(_) if several => &[Plain, Hug, Inner],
                Some(_) => &[Plain, Inner],
                None if breaks_inside => &[Plain, Inner],
                None => &[Plain],
            }
        } else if calls == 1 && last.is_some_and(|link| holds_a_collection(link)) {
            &[Plain, Hug, Chain, Inner]
        } else {
            &[Plain, Chain, Inner]
        }
    }

    /// What `expr` starts from, and the `.name`, `[…]` and `(…)` after it, in
    /// order, each as the expression it ends.
    fn chain<'e>(&self, expr: &'e Expr) -> (&'e Expr, Vec<&'e Expr>) {
        let mut links = Vec::new();
        let mut at = expr;
        loop {
            let before = match &at.kind {
                // `@name` is one word.
                ExprKind::Member { object, .. } if !self.is_at_name(object) => object,
                ExprKind::SafeMember { object, .. } | ExprKind::Index { object, .. } => object,
                ExprKind::Call { callee, .. }
                    if !self.is_copied(at) && !self.is_assignment_call(at) =>
                {
                    callee
                }
                _ => break,
            };
            links.push(at);
            at = before;
        }
        links.reverse();
        (at, links)
    }

    fn print_chain(&mut self, expr: &Expr, layout: Layout) {
        let (base, links) = self.chain(expr);
        let starts = if layout == Chain {
            segment_starts(base, &links)
        } else {
            Vec::new()
        };
        let hugged = links.iter().rposition(|link| has_brackets(link));
        let first_end = starts.first().copied().unwrap_or(links.len());
        let tail = self.tail_after(&links[..first_end], first_end == links.len());
        self.with_tail(tail, |p| {
            if layout == Hug {
                p.plainly(|p| p.print_expr(base));
            } else {
                p.print_expr(base);
            }
        });
        for (i, link) in links.iter().enumerate() {
            let end = starts.iter().copied().find(|start| *start > i);
            let end = end.unwrap_or(links.len());
            let tail = self.tail_after(&links[i + 1..end], end == links.len());
            let print = |p: &mut Self| {
                if starts.contains(&i) {
                    p.newline();
                }
                p.with_tail(tail, |p| {
                    if layout == Hug && Some(i) != hugged {
                        p.plainly(|p| p.print_link(link));
                    } else {
                        p.print_link(link);
                    }
                });
            };
            if i >= first_end {
                self.with_indent(print);
            } else {
                print(self);
            }
        }
    }

    /// How much of `links` follows on the line before one opens its brackets,
    /// and what follows the chain when none does and it ends there.
    fn tail_after(&self, links: &[&Expr], last: bool) -> usize {
        let mut width = 0;
        for link in links {
            match &link.kind {
                ExprKind::Member { name, .. } => width += 1 + name.chars().count(),
                ExprKind::SafeMember { name, .. } => width += 2 + name.chars().count(),
                ExprKind::Call { callee, arguments } => match arguments.as_slice() {
                    [] if source_has_parens_after(self.source, callee.span.end_usize()) => {
                        width += 2
                    }
                    [] => {}
                    [Argument::Block(block)] => return width + block_opening_width(block),
                    _ => return width + 1,
                },
                ExprKind::Index { index, .. } if !has_brackets(link) => {
                    width += 2 + ast_inline_width(self.source, index)
                }
                _ => return width + 1,
            }
        }
        width + if last { self.fit.tail } else { 0 }
    }
}

/// The width of ` do |a, b|`, which opens a block after its call.
pub(super) fn block_opening_width(block: &Expr) -> usize {
    match &block.kind {
        ExprKind::Lambda { params, .. } if !params.is_empty() => {
            let names: usize = params.iter().map(|p| p.name.chars().count() + 2).sum();
            " do |".len() + names - 1
        }
        _ => " do".len(),
    }
}

/// What `value` needs on the line where it starts.
pub(super) fn opening_width(source: &str, value: &Expr) -> usize {
    match &value.kind {
        ExprKind::Lambda { .. } | ExprKind::Hash(_) | ExprKind::Array(_) => {
            arg_opening_width(value)
        }
        _ => ast_inline_width(source, value),
    }
}

/// Whether `link` has brackets that opening could shorten the line: `(…)` with
/// arguments, `[…]` around more than a word.
fn has_brackets(link: &Expr) -> bool {
    match &link.kind {
        ExprKind::Call { arguments, .. } => !arguments.is_empty(),
        ExprKind::Index { index, .. } => !matches!(
            index.kind,
            ExprKind::IntLiteral(_)
                | ExprKind::StringLiteral(_)
                | ExprKind::Symbol(_)
                | ExprKind::Variable(_)
        ),
        _ => false,
    }
}

/// `update({…})`: opened in place, the brackets read better than a chain.
fn holds_a_collection(link: &Expr) -> bool {
    let ExprKind::Call { arguments, .. } = &link.kind else {
        return false;
    };
    matches!(
        arguments.as_slice(),
        [Argument::Positional(only)] if matches!(only.kind, ExprKind::Hash(_) | ExprKind::Array(_))
    )
}

/// The links that open a line in a [`Layout::Chain`]: each `.name(…)` after
/// the first call. What is not called stays with what is before it, and `&.`
/// cannot open a line.
fn segment_starts(base: &Expr, links: &[&Expr]) -> Vec<usize> {
    let mut called = matches!(base.kind, ExprKind::New { .. });
    let mut starts = Vec::new();
    for (i, link) in links.iter().enumerate() {
        let is_called = links
            .get(i + 1)
            .is_some_and(|next| matches!(next.kind, ExprKind::Call { .. }));
        match link.kind {
            ExprKind::Member { .. } if called && is_called => starts.push(i),
            ExprKind::Call { .. } => called = true,
            _ => {}
        }
    }
    starts
}

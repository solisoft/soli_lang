//! Source-level lexical bindings. Byte offsets are relative to the original
//! buffer. Slots are local to one analysis, never persisted across edits.
mod hoist;
mod interpolation;
#[cfg(test)]
mod tests;
pub(crate) use hoist::collect_hoisted_locals;
pub(crate) use interpolation::interpolation_bodies;

use crate::ast::{walk::Visitor, Expr, ExprKind, MatchPattern, Parameter, Program, Stmt, StmtKind};
use crate::lexer::{Scanner, TokenKind};
use crate::parser::Parser;
use std::collections::BTreeMap;

/// Both the VM and the source resolver search active slots from inside out.
/// A slot still being initialized can be hidden by returning None.
pub(crate) fn nearest<'a, T>(
    slots: &'a [T],
    name: &str,
    visible: impl Fn(&'a T) -> Option<&'a str>,
) -> Option<usize> {
    slots.iter().rposition(|slot| visible(slot) == Some(name))
}

pub fn valid_identifier(name: &str) -> bool {
    let mut chars = name.strip_suffix(['?', '!']).unwrap_or(name).chars();
    matches!(chars.next(),Some(c) if c.is_alphabetic()||c=='_')
        && chars.all(|c| c.is_alphanumeric() || c == '_')
        && TokenKind::keyword(name).is_none()
}

#[derive(Debug, Clone)]
pub struct Binding {
    pub name: String,
    pub kind: &'static str,
    pub declaration: usize,
    pub occurrences: Vec<usize>,
}

#[derive(Default, Debug, Clone)]
pub struct Index {
    bindings: Vec<Binding>,
    // Unresolved reads matter too: a rename must never capture one.
    sites: BTreeMap<usize, Option<usize>>,
    incomplete: bool,
}

impl Index {
    pub fn parse(source: &str) -> Option<Self> {
        let tokens = Scanner::new(source).scan_tokens().ok()?;
        let program = Parser::as_written(tokens).parse().ok()?;
        Some(Self::build(source, &program))
    }

    pub fn build(source: &str, program: &Program) -> Self {
        let mut builder = Builder {
            source,
            base: 0,
            depth: 0,
            level: 0,
            active: vec![],
            labels: vec![],
            scope: 0,
            index: Self::default(),
        };
        builder.stmts(&program.statements);
        let mut index = builder.index;
        // Resolve forward calls only after the parameter slots are known.
        // Never infer a receiver for a method or choose between overloads.
        if !builder.labels.is_empty() {
            let mut functions = BTreeMap::new();
            for statement in &program.statements {
                if let StmtKind::Function(f) = &statement.kind {
                    functions
                        .entry(f.name.as_str())
                        .and_modify(|params| *params = None)
                        .or_insert(Some(&f.params));
                }
            }
            for (function, label, offset) in builder.labels {
                let Some(Some(params)) = functions.get(function.as_str()) else {
                    continue;
                };
                let slot = params.iter().find(|p| p.name == label).and_then(|param| {
                    index
                        .sites
                        .range(param.span.start_usize()..param.span.end_usize())
                        .find_map(|(_, id)| {
                            id.filter(|&i| {
                                index.bindings[i].name == label
                                    && index.bindings[i].kind == "parameter"
                            })
                        })
                });
                index.sites.insert(offset, slot);
            }
        }
        for (&offset, &slot) in &index.sites {
            if let Some(id) = slot {
                index.bindings[id].occurrences.push(offset);
            }
        }
        index
    }

    pub fn at(&self, start: usize) -> Option<&Binding> {
        let id = self.sites.get(&start).copied().flatten()?;
        let b = &self.bindings[id];
        (b.declaration != usize::MAX).then_some(b)
    }

    pub fn containing(&self, offset: usize) -> Option<&Binding> {
        let (&start, _) = self.sites.range(..=offset).next_back()?;
        self.at(start).filter(|b| offset < start + b.name.len())
    }

    pub fn can_rename(&self, source: &str, start: usize, new_name: &str) -> bool {
        let Some(binding) = self.at(start) else {
            return false;
        };
        if self.incomplete || !valid_identifier(new_name) {
            return false;
        }
        self.preview(source, &binding.name, &binding.occurrences, new_name)
            .and_then(|after| after.at(binding.occurrences[0]).map(|b| b.name == new_name))
            .unwrap_or(false)
    }

    /// Check nonlocal edits too. A renamed call can become a read of a local.
    #[cfg(feature = "lsp")]
    pub(crate) fn preserves_bindings(
        &self,
        source: &str,
        name: &str,
        offsets: &[usize],
        new_name: &str,
    ) -> bool {
        self.preview(source, name, offsets, new_name).is_some()
    }

    fn preview(&self, source: &str, name: &str, offsets: &[usize], new_name: &str) -> Option<Self> {
        let mut edited = String::with_capacity(source.len());
        let mut cursor = 0;
        for &offset in offsets {
            let prefix = source.get(cursor..offset)?;
            if source.get(offset..offset + name.len()) != Some(name) {
                return None;
            }
            edited.push_str(prefix);
            edited.push_str(new_name);
            cursor = offset + name.len();
        }
        edited.push_str(source.get(cursor..)?);
        let after = Self::parse(&edited)?;
        // Declaration order and every binding edge must survive the proposed
        // change, even for nested closures and references to other names.
        (!self.incomplete
            && !after.incomplete
            && self.bindings.len() == after.bindings.len()
            && self.sites.values().eq(after.sites.values()))
        .then_some(after)
    }
}

struct Builder<'a> {
    source: &'a str,
    base: usize,
    depth: usize,
    level: usize,
    active: Vec<usize>,
    labels: Vec<(String, String, usize)>,
    scope: usize,
    index: Index,
}

impl Builder<'_> {
    fn nested(&mut self, visit: impl FnOnce(&mut Self)) {
        let outer = std::mem::replace(&mut self.scope, self.active.len());
        self.level += 1;
        visit(self);
        self.level -= 1;
        self.active.truncate(self.scope);
        self.scope = outer;
    }

    fn lookup(&self, name: &str) -> Option<usize> {
        nearest(&self.active, name, |&id| {
            Some(self.index.bindings[id].name.as_str())
        })
        .map(|i| self.active[i])
    }

    fn allocate(&mut self, name: &str, kind: &'static str) -> usize {
        let id = self.index.bindings.len();
        self.index.bindings.push(Binding {
            name: name.into(),
            kind,
            declaration: usize::MAX,
            occurrences: vec![],
        });
        self.active.push(id);
        id
    }

    fn define(&mut self, name: &str, kind: &'static str, pos: usize) {
        let id = self
            .lookup(name)
            .filter(|id| self.active[self.scope..].contains(id))
            .unwrap_or_else(|| self.allocate(name, kind));
        if self.index.bindings[id].declaration == usize::MAX {
            self.index.bindings[id].kind = kind;
        }
        self.write(id, pos);
    }

    fn write(&mut self, id: usize, pos: usize) {
        let binding = &mut self.index.bindings[id];
        if binding.declaration == usize::MAX {
            binding.declaration = pos;
        }
        self.index.sites.insert(pos, Some(id));
    }

    // Some declaration spans include the introducer, annotation or initializer.
    // Scan the small header only, so comments never supply the binding name.
    fn declare(&mut self, name: &str, kind: &'static str, start: usize, end: usize, last: bool) {
        let Some(text) = self.source.get(self.base + start..self.base + end) else {
            self.index.incomplete = true;
            return;
        };
        let tokens = Scanner::new(text).scan_tokens().unwrap_or_default();
        let mut matches = tokens
            .iter()
            .filter(|t| matches!(&t.kind,TokenKind::Identifier(n) if n==name));
        if let Some(t) = if last {
            matches.next_back()
        } else {
            matches.next()
        } {
            self.define(name, kind, self.base + start + t.span.start_usize());
        } else if !(kind == "parameter" && name == "__it" && text == "&") {
            // The parser synthesizes an unspellable parameter for &:method.
            self.index.incomplete = true;
        }
    }

    fn variable(&mut self, expr: &Expr, name: &str, write: bool) {
        let mut start = self.base + expr.span.start_usize();
        let end = self.base + expr.span.end_usize();
        if let Some(raw) = self.source.get(start..end) {
            if raw.starts_with('&') && raw.ends_with(name) {
                start = end - name.len();
            }
        }
        if self.source.get(start..start + name.len()) != Some(name) {
            return;
        }
        let slot = self.lookup(name);
        if write {
            let id = slot.unwrap_or_else(|| self.allocate(name, "assignment"));
            self.write(id, start);
        } else {
            self.index.sites.insert(start, slot);
        }
    }

    fn interpolations(&mut self, expr: &Expr) {
        let start = self.base + expr.span.start_usize();
        let Some(raw) = self.source.get(start..self.base + expr.span.end_usize()) else {
            return;
        };
        if self.depth >= 16 {
            self.index.incomplete = true;
            return;
        }
        for (offset, body) in interpolation_bodies(raw) {
            let program = Scanner::new(body)
                .scan_tokens()
                .ok()
                .and_then(|tokens| Parser::as_written(tokens).parse().ok());
            if let Some(program) = program {
                let old = std::mem::replace(&mut self.base, start + offset);
                self.depth += 1;
                self.stmts(&program.statements);
                self.depth -= 1;
                self.base = old;
            } else {
                self.index.incomplete = true;
            }
        }
    }

    fn pattern(&mut self, pattern: &MatchPattern, start: usize, end: usize) {
        match pattern {
            MatchPattern::Variable(n) | MatchPattern::Typed { name: n, .. } => {
                self.declare(n, "pattern", start, end, true)
            }
            MatchPattern::Array { elements, rest } => {
                for item in elements {
                    self.pattern(item, start, end)
                }
                if let Some(n) = rest {
                    self.declare(n, "pattern", start, end, true)
                }
            }
            MatchPattern::Hash { fields, rest } => {
                for (_, item) in fields {
                    self.pattern(item, start, end)
                }
                if let Some(n) = rest {
                    self.declare(n, "pattern", start, end, true)
                }
            }
            MatchPattern::EnumVariant { bindings, .. } => {
                for item in bindings {
                    self.pattern(item, start, end)
                }
            }
            _ => {}
        }
    }
}

impl Visitor for Builder<'_> {
    fn function(&mut self, params: &[Parameter], body: &[Stmt]) {
        self.nested(|b| {
            for param in params {
                if let Some(default) = &param.default_value {
                    b.expr(default)
                }
                b.declare(
                    &param.name,
                    "parameter",
                    param.span.start_usize(),
                    param.span.end_usize(),
                    false,
                );
            }
            for name in collect_hoisted_locals(body).0 {
                if b.lookup(&name).is_none() {
                    b.allocate(&name, "assignment");
                }
            }
            b.stmts(body);
        });
    }

    fn stmt(&mut self, stmt: &Stmt) {
        let start = stmt.span.start_usize();
        let end = stmt.span.end_usize();
        match &stmt.kind {
            StmtKind::Let {
                name, initializer, ..
            } => {
                if let Some(expr) = initializer {
                    self.expr(expr)
                }
                self.declare(
                    name,
                    "local",
                    start,
                    initializer.as_ref().map_or(end, |e| e.span.start_usize()),
                    false,
                );
            }
            StmtKind::Const {
                name, initializer, ..
            } if self.level > 0 => {
                self.expr(initializer);
                self.declare(
                    name,
                    "constant",
                    start,
                    initializer.span.start_usize(),
                    false,
                );
            }
            StmtKind::Block(body) => self.nested(|b| b.stmts(body)),
            StmtKind::For {
                variable,
                index_variable,
                iterable,
                body,
            } => {
                self.expr(iterable);
                self.nested(|b| {
                    for name in std::iter::once(variable).chain(index_variable) {
                        b.declare(name, "loop", start, iterable.span.start_usize(), false);
                    }
                    b.stmt(body);
                });
            }
            StmtKind::Try {
                try_block,
                catch_clauses,
                finally_block,
            } => {
                self.stmt(try_block);
                let mut from = try_block.span.end_usize();
                for clause in catch_clauses {
                    self.nested(|b| {
                        if let Some(name) = &clause.var_name {
                            b.declare(name, "catch", from, clause.body.span.start_usize(), true)
                        }
                        b.stmt(&clause.body);
                    });
                    from = clause.body.span.end_usize();
                }
                if let Some(block) = finally_block {
                    self.stmt(block)
                }
            }
            StmtKind::Class(_) | StmtKind::Enum(_) => self.nested(|b| b.stmt_children(stmt)),
            _ => self.stmt_children(stmt),
        }
    }

    fn expr(&mut self, expr: &Expr) {
        match &expr.kind {
            ExprKind::Call { callee, arguments } => {
                if let ExprKind::Variable(function) = &callee.kind {
                    if self.lookup(function).is_none() {
                        for arg in arguments {
                            if let crate::ast::expr::Argument::Named(n) = arg {
                                self.labels.push((
                                    function.clone(),
                                    n.name.clone(),
                                    self.base + n.span.start_usize(),
                                ));
                            }
                        }
                    }
                }
                self.expr_children(expr);
            }
            ExprKind::Variable(name) => self.variable(expr, name, false),
            ExprKind::Assign { target, value } if matches!(target.kind, ExprKind::Variable(_)) => {
                if let ExprKind::Variable(name) = &target.kind {
                    self.variable(target, name, true)
                }
                self.expr(value);
            }
            ExprKind::Block(stmts) => self.nested(|b| b.stmts(stmts)),
            ExprKind::InterpolatedString(_) | ExprKind::SdqlBlock { .. } => {
                self.interpolations(expr)
            }
            ExprKind::Match { expression, arms } => {
                self.expr(expression);
                for arm in arms {
                    self.nested(|b| {
                        let end = arm.guard.as_ref().unwrap_or(&arm.body).span.start_usize();
                        b.pattern(&arm.pattern, arm.span.start_usize(), end);
                        if let Some(e) = &arm.guard {
                            b.expr(e)
                        }
                        b.expr(&arm.body);
                    });
                }
            }
            ExprKind::ListComprehension {
                element,
                variable,
                iterable,
                condition,
            }
            | ExprKind::HashComprehension {
                key: element,
                variable,
                iterable,
                condition,
                ..
            } => {
                self.expr(iterable);
                self.nested(|b| {
                    b.declare(
                        variable,
                        "comprehension",
                        expr.span.start_usize(),
                        iterable.span.start_usize(),
                        true,
                    );
                    b.expr(element);
                    if let ExprKind::HashComprehension { value, .. } = &expr.kind {
                        b.expr(value)
                    }
                    if let Some(e) = condition {
                        b.expr(e)
                    }
                })
            }
            _ => self.expr_children(expr),
        }
    }
}

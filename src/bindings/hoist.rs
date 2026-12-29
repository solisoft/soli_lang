//! Shared function-local discovery for the VM and source tools.
use crate::ast::expr::{Argument, Expr, ExprKind, InterpolatedPart};
use crate::ast::{Stmt, StmtKind};
use std::collections::HashSet;

/// Collect names that should be declared as function-scoped locals because a
/// bare `name = value` assignment introduces them in `body` — including names
/// the body also binds with `let`/`const`, a loop, a `catch` or a
/// comprehension (see the module docs).
pub(crate) fn collect_hoisted_locals(body: &[Stmt]) -> (Vec<String>, bool) {
    let mut scan = Scan::default();
    for stmt in body {
        scan.stmt(stmt);
    }
    (scan.assigned, scan.has_defer)
}

#[derive(Default)]
struct Scan {
    /// Plain-assignment targets, in first-seen order, deduped via `seen`.
    assigned: Vec<String>,
    has_defer: bool,
    seen: HashSet<String>,
}

impl Scan {
    fn record_assigned(&mut self, name: &str) {
        if self.seen.insert(name.to_string()) {
            self.assigned.push(name.to_string());
        }
    }

    fn stmt(&mut self, stmt: &Stmt) {
        match &stmt.kind {
            StmtKind::Expression(e) => self.expr(e),
            StmtKind::Let { initializer, .. } => {
                if let Some(init) = initializer {
                    self.expr(init);
                }
            }
            StmtKind::Break => {}
            StmtKind::Const { initializer, .. } => {
                self.expr(initializer);
            }
            StmtKind::Block(stmts) => {
                // Same function scope — block boundaries don't matter here.
                for s in stmts {
                    self.stmt(s);
                }
            }
            StmtKind::If {
                condition,
                then_branch,
                else_branch,
            }
            | StmtKind::Unless {
                condition,
                then_branch,
                else_branch,
            } => {
                self.expr(condition);
                self.stmt(then_branch);
                if let Some(eb) = else_branch {
                    self.stmt(eb);
                }
            }
            StmtKind::Case {
                subject,
                whens,
                else_branch,
            } => {
                if let Some(e) = subject {
                    self.expr(e);
                }
                for when in whens {
                    for pattern in &when.patterns {
                        self.expr(pattern);
                    }
                    self.stmt(&when.body);
                }
                if let Some(eb) = else_branch {
                    self.stmt(eb);
                }
            }
            StmtKind::While { condition, body } => {
                self.expr(condition);
                self.stmt(body);
            }
            StmtKind::For { iterable, body, .. } => {
                self.expr(iterable);
                self.stmt(body);
            }
            StmtKind::Return(Some(e)) => self.expr(e),
            StmtKind::Return(None) => {}
            StmtKind::Defer { .. } => self.has_defer = true,
            StmtKind::Throw(e) => self.expr(e),
            StmtKind::Try {
                try_block,
                catch_clauses,
                finally_block,
            } => {
                self.stmt(try_block);
                for clause in catch_clauses {
                    self.stmt(&clause.body);
                }
                if let Some(fb) = finally_block {
                    self.stmt(fb);
                }
            }
            StmtKind::Export(inner) => self.stmt(inner),
            // Separate scopes / no in-scope expressions to scan.
            StmtKind::Function(_)
            | StmtKind::Class(_)
            | StmtKind::Enum(_)
            | StmtKind::Interface(_)
            | StmtKind::Import(_) => {}
        }
    }

    fn expr(&mut self, expr: &Expr) {
        match &expr.kind {
            ExprKind::Assign { target, value } => {
                if let ExprKind::Variable(name) = &target.kind {
                    self.record_assigned(name);
                } else {
                    // obj.field = / arr[i] = : the target has sub-expressions
                    // to scan, but introduces no new local binding.
                    self.expr(target);
                }
                self.expr(value);
            }
            ExprKind::CompoundAssign { target, value, .. } => {
                // Compound assignment requires an existing binding (it reads
                // first), so it never introduces a new local. Scan operands.
                self.expr(target);
                self.expr(value);
            }
            ExprKind::PostfixIncrement(e) | ExprKind::PostfixDecrement(e) => self.expr(e),
            ExprKind::Binary { left, right, .. }
            | ExprKind::Pipeline { left, right }
            | ExprKind::LogicalAnd { left, right }
            | ExprKind::LogicalOr { left, right }
            | ExprKind::NullishCoalescing { left, right } => {
                self.expr(left);
                self.expr(right);
            }
            ExprKind::Unary { operand, .. } => self.expr(operand),
            ExprKind::Grouping(e) | ExprKind::Spread(e) | ExprKind::Throw(e) => self.expr(e),
            ExprKind::Call { callee, arguments } => {
                self.expr(callee);
                self.arguments(arguments);
            }
            ExprKind::New {
                class_expr,
                arguments,
            } => {
                self.expr(class_expr);
                self.arguments(arguments);
            }
            ExprKind::Member { object, .. } | ExprKind::SafeMember { object, .. } => {
                self.expr(object)
            }
            ExprKind::QualifiedName { qualifier, .. } => self.expr(qualifier),
            ExprKind::Index { object, index } => {
                self.expr(object);
                self.expr(index);
            }
            ExprKind::Array(elems) => {
                for e in elems {
                    self.expr(e);
                }
            }
            ExprKind::Hash(pairs) => {
                for (k, v) in pairs {
                    self.expr(k);
                    self.expr(v);
                }
            }
            ExprKind::Block(stmts) => {
                for s in stmts {
                    self.stmt(s);
                }
            }
            ExprKind::If {
                condition,
                then_branch,
                else_branch,
            } => {
                self.expr(condition);
                self.expr(then_branch);
                if let Some(eb) = else_branch {
                    self.expr(eb);
                }
            }
            ExprKind::Match { expression, arms } => {
                self.expr(expression);
                for arm in arms {
                    if let Some(guard) = &arm.guard {
                        self.expr(guard);
                    }
                    self.expr(&arm.body);
                }
            }
            ExprKind::ListComprehension {
                element,
                iterable,
                condition,
                ..
            } => {
                self.expr(element);
                self.expr(iterable);
                if let Some(c) = condition {
                    self.expr(c);
                }
            }
            ExprKind::HashComprehension {
                key,
                value,
                iterable,
                condition,
                ..
            } => {
                self.expr(key);
                self.expr(value);
                self.expr(iterable);
                if let Some(c) = condition {
                    self.expr(c);
                }
            }
            ExprKind::Rescue { expr, fallback } => {
                self.expr(expr);
                self.expr(fallback);
            }
            ExprKind::InterpolatedString(parts) => {
                for part in parts {
                    if let InterpolatedPart::Expression(e) = part {
                        self.expr(e);
                    }
                }
            }
            // Separate scope — not scanned (lambdas hoist their own locals).
            ExprKind::Lambda { .. } => {}
            // Leaves / nothing to scan.
            ExprKind::IntLiteral(_)
            | ExprKind::FloatLiteral(_)
            | ExprKind::DecimalLiteral(_)
            | ExprKind::StringLiteral(_)
            | ExprKind::CommandSubstitution(_)
            | ExprKind::SdqlBlock { .. }
            | ExprKind::ZeusBlock { .. }
            | ExprKind::BoolLiteral(_)
            | ExprKind::Symbol(_)
            | ExprKind::Null
            | ExprKind::Variable(_)
            | ExprKind::This
            | ExprKind::Super => {}
        }
    }

    fn arguments(&mut self, arguments: &[Argument]) {
        for arg in arguments {
            match arg {
                Argument::Positional(e) | Argument::Block(e) => self.expr(e),
                Argument::Named(named) => self.expr(&named.value),
            }
        }
    }
}

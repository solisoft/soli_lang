use soli_syntax::ast::expr::{Argument, Expr, ExprKind, InterpolatedPart};

use super::rules;
use super::Linter;

impl Linter {
    pub(crate) fn lint_expr(&mut self, expr: &Expr) {
        // SEC-085: catch dangerous-builtin calls in request-handling code
        // before recursing — the helper inspects the immediate node only,
        // so we still walk into call arguments / subexpressions below.
        rules::security::check_dangerous_server_builtin(
            expr,
            self.file_path.as_deref(),
            &mut self.diagnostics,
        );
        rules::security::check_unfiltered_mass_assignment(
            expr,
            self.file_path.as_deref(),
            &mut self.diagnostics,
        );

        match &expr.kind {
            ExprKind::IntLiteral(_)
            | ExprKind::FloatLiteral(_)
            | ExprKind::DecimalLiteral(_)
            | ExprKind::StringLiteral(_)
            | ExprKind::BoolLiteral(_)
            | ExprKind::Symbol(_)
            | ExprKind::Null
            | ExprKind::This
            | ExprKind::Super
            | ExprKind::Variable(_)
            | ExprKind::CommandSubstitution(_)
            | ExprKind::SdqlBlock { .. }
            | ExprKind::ZeusBlock { .. } => {}

            ExprKind::InterpolatedString(parts) => {
                for part in parts {
                    if let InterpolatedPart::Expression(inner) = part {
                        self.lint_expr(inner);
                    }
                }
            }

            ExprKind::Binary {
                left,
                operator,
                right,
            } => {
                rules::idiom::check_nil_comparison(
                    left,
                    *operator,
                    right,
                    expr.span,
                    &mut self.diagnostics,
                );
                rules::idiom::check_prefer_blank(
                    left,
                    *operator,
                    right,
                    expr.span,
                    &mut self.diagnostics,
                );
                if let Some(excludes_end) = operator.range_excludes_end() {
                    rules::reflex::check_range_end(
                        left,
                        right,
                        excludes_end,
                        expr.span,
                        &mut self.diagnostics,
                    );
                }
                self.lint_expr(left);
                self.lint_expr(right);
            }

            ExprKind::Unary { operand, .. } => self.lint_expr(operand),

            ExprKind::Grouping(inner) => self.lint_expr(inner),

            ExprKind::Call { callee, arguments } => {
                rules::reflex::check_return_in_block(callee, arguments, &mut self.diagnostics);
                self.lint_expr(callee);
                self.lint_arguments(arguments);
            }

            ExprKind::Pipeline { left, right } => {
                self.lint_expr(left);
                self.lint_expr(right);
            }

            ExprKind::Member { object, .. }
            | ExprKind::SafeMember { object, .. }
            | ExprKind::QualifiedName {
                qualifier: object, ..
            } => self.lint_expr(object),

            ExprKind::Index { object, index } => {
                self.lint_expr(object);
                self.lint_expr(index);
            }

            ExprKind::New {
                class_expr,
                arguments,
            } => {
                self.lint_expr(class_expr);
                self.lint_arguments(arguments);
            }

            ExprKind::Array(elements) => {
                for elem in elements {
                    self.lint_expr(elem);
                }
            }

            ExprKind::Hash(pairs) => {
                for (key, value) in pairs {
                    self.lint_expr(key);
                    self.lint_expr(value);
                }
            }

            ExprKind::Block(stmts) => {
                if stmts.is_empty() {
                    rules::style::check_empty_block(expr.span, &mut self.diagnostics);
                } else {
                    rules::smell::check_unreachable_code(stmts, &mut self.diagnostics);
                    rules::reflex::check_create_guard(stmts, &mut self.diagnostics);
                    for s in stmts {
                        self.lint_stmt(s);
                    }
                }
            }

            ExprKind::Assign { target, value } => {
                if !self.class_level_this {
                    rules::smell::check_closure_cycle(
                        target,
                        value,
                        expr.span,
                        &self.instance_scope,
                        &self.program_names,
                        &mut self.diagnostics,
                    );
                }
                self.lint_expr(target);
                self.lint_expr(value);
            }

            ExprKind::LogicalOr { .. } | ExprKind::LogicalAnd { .. } => {
                // Flatten the chain to its leaf operands so the includes check
                // sees the whole `a || b || c` (or `a && b && c`) at once and
                // fires exactly once, at the chain root. We then lint each leaf
                // directly rather than recursing through the nested logical
                // nodes (which would re-run the check on every sub-chain).
                let is_or = matches!(expr.kind, ExprKind::LogicalOr { .. });
                let mut operands = Vec::new();
                flatten_logical(expr, is_or, &mut operands);
                rules::idiom::check_prefer_includes(
                    &operands,
                    is_or,
                    expr.span,
                    &mut self.diagnostics,
                );
                for operand in operands {
                    self.lint_expr(operand);
                }
            }

            ExprKind::NullishCoalescing { left, right } => {
                rules::idiom::check_prefer_to_s(right, expr.span, &mut self.diagnostics);
                self.lint_expr(left);
                self.lint_expr(right);
            }

            ExprKind::Lambda {
                params,
                return_type: _,
                body,
            } => {
                self.depth += 1;
                rules::smell::check_deep_nesting(self.depth, expr.span, &mut self.diagnostics);
                for param in params {
                    rules::naming::check_variable_name(
                        &param.name,
                        param.span,
                        &mut self.diagnostics,
                    );
                }
                let class_level_this = std::mem::replace(&mut self.class_level_this, false);
                let outer_scope = self.instance_scope.clone();
                self.instance_scope.declare(params, body);
                self.lint_body(body);
                self.instance_scope = outer_scope;
                self.class_level_this = class_level_this;
                self.depth -= 1;
            }

            ExprKind::If {
                condition,
                then_branch,
                else_branch,
            } => {
                self.depth += 1;
                rules::smell::check_deep_nesting(self.depth, expr.span, &mut self.diagnostics);
                rules::reflex::check_create_condition(condition, &mut self.diagnostics);
                rules::reflex::check_always_true(condition, &mut self.diagnostics);
                self.lint_expr(condition);
                self.lint_expr(then_branch);
                if let Some(else_b) = else_branch {
                    self.lint_expr(else_b);
                }
                self.depth -= 1;
            }

            ExprKind::Match { expression, arms } => {
                self.depth += 1;
                rules::smell::check_deep_nesting(self.depth, expr.span, &mut self.diagnostics);
                self.lint_expr(expression);
                for arm in arms {
                    if let Some(guard) = &arm.guard {
                        self.lint_expr(guard);
                    }
                    self.lint_expr(&arm.body);
                }
                self.depth -= 1;
            }

            ExprKind::ListComprehension {
                element,
                variable,
                iterable,
                condition,
            } => {
                rules::naming::check_variable_name(variable, expr.span, &mut self.diagnostics);
                self.lint_expr(element);
                self.lint_expr(iterable);
                if let Some(cond) = condition {
                    self.lint_expr(cond);
                }
            }

            ExprKind::HashComprehension {
                key,
                value,
                variable,
                iterable,
                condition,
            } => {
                rules::naming::check_variable_name(variable, expr.span, &mut self.diagnostics);
                self.lint_expr(key);
                self.lint_expr(value);
                self.lint_expr(iterable);
                if let Some(cond) = condition {
                    self.lint_expr(cond);
                }
            }

            ExprKind::Spread(inner) | ExprKind::Throw(inner) => {
                self.lint_expr(inner);
            }

            ExprKind::Rescue { expr, fallback } => {
                self.lint_expr(expr);
                self.lint_expr(fallback);
            }

            ExprKind::CompoundAssign { target, value, .. } => {
                if !self.class_level_this {
                    rules::smell::check_closure_cycle(
                        target,
                        value,
                        expr.span,
                        &self.instance_scope,
                        &self.program_names,
                        &mut self.diagnostics,
                    );
                }
                self.lint_expr(target);
                self.lint_expr(value);
            }

            ExprKind::PostfixIncrement(target) | ExprKind::PostfixDecrement(target) => {
                self.lint_expr(target);
            }
        }
    }

    fn lint_arguments(&mut self, arguments: &[Argument]) {
        for arg in arguments {
            match arg {
                Argument::Positional(expr) => self.lint_expr(expr),
                Argument::Named(named) => self.lint_expr(&named.value),
                Argument::Block(expr) => self.lint_expr(expr),
            }
        }
    }
}

/// Flatten a left-associative `||` (or `&&`) chain into its leaf operands.
/// `is_or` selects which logical node to descend through; a node of the other
/// kind is treated as an opaque leaf so we never mix `&&` and `||` levels.
fn flatten_logical<'a>(expr: &'a Expr, is_or: bool, out: &mut Vec<&'a Expr>) {
    match &expr.kind {
        ExprKind::LogicalOr { left, right } if is_or => {
            flatten_logical(left, is_or, out);
            flatten_logical(right, is_or, out);
        }
        ExprKind::LogicalAnd { left, right } if !is_or => {
            flatten_logical(left, is_or, out);
            flatten_logical(right, is_or, out);
        }
        _ => out.push(expr),
    }
}

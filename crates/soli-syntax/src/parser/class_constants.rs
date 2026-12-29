//! Class constants read by their bare name.
//!
//! ```soli
//! class Foo
//!   const MAX = 10
//!   def get
//!     MAX            # → Foo.MAX
//!   end
//! end
//! Foo::MAX           # 10
//! ```
//!
//! A `const` in a class body was an instance field only: `@MAX` and
//! `Foo.new().MAX` read it, but `Foo.MAX`, `Foo::MAX` and a bare `MAX` in a
//! method did not — the bare name failed as an undefined variable. Two
//! desugarings, made once on the outermost class so a nested class knows its
//! full name:
//!
//! * every instance `const` with a value also becomes a `static const` of the
//!   same name (unless one is declared), so the class reads it;
//! * in the class's methods, constructor, invariants, field defaults and
//!   `static { … }`, a bare read of one of its constants becomes `Class.NAME`
//!   (`Outer::Inner.NAME` when nested). A name the method binds itself — a
//!   parameter, a local, a loop or catch variable — keeps its local meaning,
//!   and so does a call `NAME(...)`. What runs as the class is defined
//!   (`static LIST = KINDS`, `validates("kind", {"inclusion": KINDS})`) reads
//!   the class being built instead (`Compiler::class_body_consts`), except in
//!   the lambdas it makes, which may run later.
//!
//! Both engines, the type checker and the linter see the rewritten tree, so
//! none of them needs a lookup rule of its own.

use std::collections::HashSet;

use crate::ast::expr::{Argument, Expr, ExprKind, InterpolatedPart};
use crate::ast::stmt::{ClassDecl, MethodDecl, Parameter, Stmt, StmtKind};

/// Apply both desugarings to `class` and, with their qualified names, to the
/// classes nested in it.
pub(crate) fn resolve(class: &mut ClassDecl) {
    let span = class.span;
    resolve_with(
        class,
        Expr::new(ExprKind::Variable(class.name.clone()), span),
        0,
    );
}

fn resolve_with(class: &mut ClassDecl, qualifier: Expr, depth: usize) {
    const MAX_CLASS_DEPTH: usize = 64;
    if depth >= MAX_CLASS_DEPTH {
        return;
    }
    for nested in &mut class.nested_classes {
        let span = nested.span;
        let nested_qualifier = Expr::new(
            ExprKind::QualifiedName {
                qualifier: Box::new(qualifier.clone()),
                name: nested.name.clone(),
            },
            span,
        );
        resolve_with(nested, nested_qualifier, depth + 1);
    }

    let constants: HashSet<String> = class
        .fields
        .iter()
        .filter(|f| f.is_const)
        .map(|f| f.name.clone())
        .collect();
    if constants.is_empty() {
        return;
    }

    let statics: HashSet<String> = class
        .fields
        .iter()
        .filter(|f| f.is_static)
        .map(|f| f.name.clone())
        .collect();
    // Each right after its `const`: a later `static LIST = KINDS` reads it.
    let fields = std::mem::take(&mut class.fields);
    for field in fields {
        let promoted = (field.is_const
            && !field.is_static
            && field.initializer.is_some()
            && !statics.contains(&field.name))
        .then(|| {
            let mut constant = field.clone();
            constant.is_static = true;
            constant
        });
        class.fields.push(field);
        class.fields.extend(promoted);
    }

    let own = Own {
        constants: &constants,
        qualifier: &qualifier,
    };
    for method in class
        .methods
        .iter_mut()
        .chain(class.concern_class_methods.iter_mut())
    {
        rewrite_method(method, &own);
    }
    if let Some(ctor) = &mut class.constructor {
        own.rewrite_body(&ctor.params, ctor.body.make_mut());
    }
    for invariant in &mut class.invariants {
        own.rewrite_body(&[], invariant.body.make_mut());
    }
    if let Some(block) = &mut class.static_block {
        own.rewrite_body(&[], block);
    }
    for hook in class
        .included_hooks
        .iter_mut()
        .chain(class.extended_hooks.iter_mut())
    {
        own.rewrite_body(&[], hook);
    }
    for field in &mut class.fields {
        let Some(initializer) = &mut field.initializer else {
            continue;
        };
        let bound = bound_in(&[], &mut |on_stmt, on_expr| {
            crate::ast::walk::walk_expr(initializer, on_stmt, on_expr)
        });
        // An instance field's default runs for each `new`, a static one's as
        // the class is defined.
        rewrite_expr(initializer, &own.reads(&bound, field.is_static));
    }
    let bound = bound_names(&[], &class.class_statements);
    rewrite_stmts(&mut class.class_statements, &own.reads(&bound, true));
}

/// A class's constants and the name that reaches it.
struct Own<'a> {
    constants: &'a HashSet<String>,
    qualifier: &'a Expr,
}

impl<'a> Own<'a> {
    fn reads(&self, bound: &'a HashSet<String>, in_class_body: bool) -> Reads<'a> {
        Reads {
            constants: self.constants,
            bound,
            qualifier: self.qualifier,
            in_class_body,
        }
    }

    fn rewrite_body(&self, params: &[Parameter], body: &mut [Stmt]) {
        let bound = bound_names(params, body);
        rewrite_stmts(body, &self.reads(&bound, false));
    }
}

/// Which bare names to rewrite, and into what.
#[derive(Clone, Copy)]
struct Reads<'a> {
    constants: &'a HashSet<String>,
    /// The names the code binds itself.
    bound: &'a HashSet<String>,
    qualifier: &'a Expr,
    /// Code that runs as the class is defined, where the compiler reads the
    /// constant from the class being built: only the lambdas in it, which may
    /// run later, are rewritten.
    in_class_body: bool,
}

fn rewrite_method(method: &mut MethodDecl, own: &Own<'_>) {
    let bound = bound_names(&method.params, method.body.make_mut());
    let reads = &own.reads(&bound, false);
    for param in &mut method.params {
        if let Some(default) = &mut param.default_value {
            rewrite_expr(default, reads);
        }
    }
    rewrite_stmts(method.body.make_mut(), reads);
}

type Walk<'a> = dyn FnMut(&mut dyn FnMut(&Stmt), &mut dyn FnMut(&Expr)) + 'a;

/// Every name a body binds: parameters (its own and its lambdas'), locals,
/// assignment targets, loop, comprehension and catch variables.
fn bound_names(params: &[Parameter], body: &[Stmt]) -> HashSet<String> {
    bound_in(params, &mut |on_stmt, on_expr| {
        crate::ast::walk::walk_stmts(body, on_stmt, on_expr)
    })
}

/// [`bound_names`] of the code `walk` goes through.
fn bound_in(params: &[Parameter], walk: &mut Walk<'_>) -> HashSet<String> {
    // Both callbacks add to it, so it is shared through a `RefCell`.
    let bound: std::cell::RefCell<HashSet<String>> =
        std::cell::RefCell::new(params.iter().map(|p| p.name.clone()).collect());
    walk(
        &mut |stmt| match &stmt.kind {
            StmtKind::Let { name, .. } | StmtKind::Const { name, .. } => {
                bound.borrow_mut().insert(name.clone());
            }
            StmtKind::For {
                variable,
                index_variable,
                ..
            } => {
                bound.borrow_mut().insert(variable.clone());
                if let Some(index) = index_variable {
                    bound.borrow_mut().insert(index.clone());
                }
            }
            StmtKind::Try { catch_clauses, .. } => {
                for clause in catch_clauses {
                    if let Some(var) = &clause.var_name {
                        bound.borrow_mut().insert(var.clone());
                    }
                }
            }
            _ => {}
        },
        &mut |expr| match &expr.kind {
            ExprKind::Assign { target, .. } | ExprKind::CompoundAssign { target, .. } => {
                if let ExprKind::Variable(name) = &target.kind {
                    bound.borrow_mut().insert(name.clone());
                }
            }
            ExprKind::Lambda { params, .. } => {
                bound
                    .borrow_mut()
                    .extend(params.iter().map(|p| p.name.clone()));
            }
            ExprKind::ListComprehension { variable, .. }
            | ExprKind::HashComprehension { variable, .. } => {
                bound.borrow_mut().insert(variable.clone());
            }
            _ => {}
        },
    );
    bound.into_inner()
}

fn rewrite_stmts(stmts: &mut [Stmt], reads: &Reads<'_>) {
    for stmt in stmts {
        rewrite_stmt(stmt, reads);
    }
}

fn rewrite_stmt(stmt: &mut Stmt, reads: &Reads<'_>) {
    let expr = |e: &mut Expr| rewrite_expr(e, reads);
    match &mut stmt.kind {
        StmtKind::Expression(e) | StmtKind::Defer { action: e, .. } | StmtKind::Throw(e) => expr(e),
        StmtKind::Let { initializer, .. } => {
            if let Some(e) = initializer {
                expr(e);
            }
        }
        StmtKind::Const { initializer, .. } => expr(initializer),
        StmtKind::Block(stmts) => rewrite_stmts(stmts, reads),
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
            expr(condition);
            rewrite_stmt(then_branch, reads);
            if let Some(other) = else_branch {
                rewrite_stmt(other, reads);
            }
        }
        StmtKind::Case {
            subject,
            whens,
            else_branch,
        } => {
            if let Some(e) = subject {
                expr(e);
            }
            for when in whens {
                for pattern in &mut when.patterns {
                    expr(pattern);
                }
                rewrite_stmt(&mut when.body, reads);
            }
            if let Some(other) = else_branch {
                rewrite_stmt(other, reads);
            }
        }
        StmtKind::While { condition, body } => {
            expr(condition);
            rewrite_stmt(body, reads);
        }
        StmtKind::For { iterable, body, .. } => {
            expr(iterable);
            rewrite_stmt(body, reads);
        }
        StmtKind::Return(value) => {
            if let Some(e) = value {
                expr(e);
            }
        }
        StmtKind::Try {
            try_block,
            catch_clauses,
            finally_block,
        } => {
            rewrite_stmt(try_block, reads);
            for clause in catch_clauses {
                rewrite_stmt(&mut clause.body, reads);
            }
            if let Some(finally) = finally_block {
                rewrite_stmt(finally, reads);
            }
        }
        // A function, class or enum declared inside a method is a scope of
        // its own; it keeps reading names as it did.
        StmtKind::Function(_)
        | StmtKind::Class(_)
        | StmtKind::Enum(_)
        | StmtKind::Export(_)
        | StmtKind::Break
        | StmtKind::Interface(_)
        | StmtKind::Import(_) => {}
    }
}

fn rewrite_args(arguments: &mut [Argument], reads: &Reads<'_>) {
    for arg in arguments {
        match arg {
            Argument::Positional(e) | Argument::Block(e) => rewrite_expr(e, reads),
            Argument::Named(named) => rewrite_expr(&mut named.value, reads),
        }
    }
}

fn rewrite_expr(expr: &mut Expr, reads: &Reads<'_>) {
    let sub = |e: &mut Expr| rewrite_expr(e, reads);
    match &mut expr.kind {
        ExprKind::Variable(name) => {
            if !reads.in_class_body
                && reads.constants.contains(name.as_str())
                && !reads.bound.contains(name.as_str())
            {
                let name = std::mem::take(name);
                let mut object = reads.qualifier.clone();
                object.span = expr.span;
                expr.kind = ExprKind::Member {
                    object: Box::new(object),
                    name,
                };
            }
        }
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
        | ExprKind::This
        | ExprKind::Super => {}
        ExprKind::InterpolatedString(parts) => {
            for part in parts {
                if let InterpolatedPart::Expression(e) = part {
                    sub(e);
                }
            }
        }
        ExprKind::Binary { left, right, .. }
        | ExprKind::Pipeline { left, right }
        | ExprKind::LogicalAnd { left, right }
        | ExprKind::LogicalOr { left, right }
        | ExprKind::NullishCoalescing { left, right } => {
            sub(left);
            sub(right);
        }
        ExprKind::Unary { operand: inner, .. }
        | ExprKind::Grouping(inner)
        | ExprKind::Member { object: inner, .. }
        | ExprKind::SafeMember { object: inner, .. }
        | ExprKind::QualifiedName {
            qualifier: inner, ..
        }
        | ExprKind::PostfixIncrement(inner)
        | ExprKind::PostfixDecrement(inner)
        | ExprKind::Spread(inner)
        | ExprKind::Throw(inner) => sub(inner),
        ExprKind::Call { callee, arguments } => {
            // `NAME(...)` calls whatever `NAME` meant before: a constant
            // holding a lambda is rare, a function of that name is not ours.
            if !matches!(callee.kind, ExprKind::Variable(_)) {
                sub(callee);
            }
            rewrite_args(arguments, reads);
        }
        ExprKind::New {
            class_expr,
            arguments,
        } => {
            sub(class_expr);
            rewrite_args(arguments, reads);
        }
        ExprKind::Index { object, index } => {
            sub(object);
            sub(index);
        }
        ExprKind::Array(items) => {
            for item in items {
                sub(item);
            }
        }
        ExprKind::Hash(pairs) => {
            for (k, v) in pairs {
                sub(k);
                sub(v);
            }
        }
        ExprKind::Block(stmts) => rewrite_stmts(stmts, reads),
        ExprKind::Assign { target, value } | ExprKind::CompoundAssign { target, value, .. } => {
            sub(target);
            sub(value);
        }
        ExprKind::Lambda { params, body, .. } => {
            let reads = &Reads {
                in_class_body: false,
                ..*reads
            };
            for param in params.iter_mut() {
                if let Some(default) = &mut param.default_value {
                    rewrite_expr(default, reads);
                }
            }
            rewrite_stmts(body.make_mut(), reads);
        }
        ExprKind::If {
            condition,
            then_branch,
            else_branch,
        } => {
            sub(condition);
            sub(then_branch);
            if let Some(other) = else_branch {
                sub(other);
            }
        }
        ExprKind::Match { expression, arms } => {
            sub(expression);
            for arm in arms {
                if let Some(guard) = &mut arm.guard {
                    sub(guard);
                }
                sub(&mut arm.body);
            }
        }
        ExprKind::ListComprehension {
            element,
            iterable,
            condition,
            ..
        } => {
            sub(element);
            sub(iterable);
            if let Some(c) = condition {
                sub(c);
            }
        }
        ExprKind::HashComprehension {
            key,
            value,
            iterable,
            condition,
            ..
        } => {
            sub(key);
            sub(value);
            sub(iterable);
            if let Some(c) = condition {
                sub(c);
            }
        }
        ExprKind::Rescue {
            expr: inner,
            fallback,
        } => {
            sub(inner);
            sub(fallback);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lexer::Scanner;
    use crate::parser::Parser;

    /// The bare `KINDS` and the `Top.KINDS` the code of the class holds.
    fn reads_of(body: &str) -> Result<(usize, usize), String> {
        let source = format!("class Top\n  const KINDS = [1]\n{body}\nend");
        let tokens = Scanner::new(&source)
            .scan_tokens()
            .map_err(|e| e.to_string())?;
        let program = Parser::new(tokens).parse().map_err(|e| e.to_string())?;
        let (mut bare, mut qualified) = (0, 0);
        crate::ast::walk::walk_stmts(
            &program.statements,
            &mut |_| {},
            &mut |expr| match &expr.kind {
                ExprKind::Variable(name) if name == "KINDS" => bare += 1,
                ExprKind::Member { name, .. } if name == "KINDS" => qualified += 1,
                _ => {}
            },
        );
        Ok((bare, qualified))
    }

    #[test]
    fn what_runs_with_the_class_defined_names_the_class() -> Result<(), String> {
        for body in [
            "  def get\n    KINDS\n  end",
            "  size: Int = KINDS",
            "  static {\n    this.other = KINDS\n  }",
            "  static later = fn() { KINDS }",
            "  scope(\"s\", fn() { KINDS })",
        ] {
            assert_eq!(reads_of(body)?, (0, 1), "{body}");
        }
        Ok(())
    }

    #[test]
    fn what_runs_in_the_class_body_keeps_the_bare_name() -> Result<(), String> {
        for body in [
            "  static LIST = KINDS",
            "  validates(\"k\", {\"inclusion\": KINDS})",
        ] {
            assert_eq!(reads_of(body)?, (1, 0), "{body}");
        }
        assert_eq!(reads_of("  static LIST = KINDS.map { |k| KINDS }")?, (1, 1));
        Ok(())
    }

    #[test]
    fn a_name_the_code_binds_is_its_own() -> Result<(), String> {
        assert_eq!(reads_of("  static f = fn(KINDS) { KINDS }")?, (1, 0));
        Ok(())
    }

    #[test]
    fn a_constant_is_on_the_class_right_after_its_line() -> Result<(), String> {
        let source = "class Top\n  const A = 1\n  static B = A\n  const C = 2\nend";
        let tokens = Scanner::new(source)
            .scan_tokens()
            .map_err(|e| e.to_string())?;
        let program = Parser::new(tokens).parse().map_err(|e| e.to_string())?;
        let [Stmt {
            kind: StmtKind::Class(class),
            ..
        }] = program.statements.as_slice()
        else {
            return Err(format!("{:?}", program.statements));
        };
        let statics: Vec<&str> = class
            .fields
            .iter()
            .filter(|field| field.is_static)
            .map(|field| field.name.as_str())
            .collect();
        assert_eq!(statics, ["A", "B", "C"]);
        Ok(())
    }
}

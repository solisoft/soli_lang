//! Habits from Ruby and JavaScript that run without an error in Soli and do
//! something else: `0` is falsy, a range stops before its end, and
//! `Model.create` returns a record whether or not it was saved.
//!
//! Each rule keeps to shapes whose result is wrong or lossy as written. An
//! exclusive range over literals (`1..51`) or an emptiness test on a string
//! or an array is ordinary Soli and is never flagged.

use crate::{LintDiagnostic, Severity};
use soli_syntax::ast::expr::{Argument, BinaryOp, Expr, ExprKind, UnaryOp};
use soli_syntax::ast::stmt::{Parameter, Stmt, StmtKind};
use soli_syntax::ast::types::{TypeAnnotation, TypeKind};
use soli_syntax::span::Span;

pub const ZERO_IS_FALSY: &str = "smell/zero-is-falsy";
pub const RANGE_END: &str = "smell/range-end";
pub const CREATE_IS_TRUTHY: &str = "smell/create-is-truthy";

fn warn(rule: &'static str, message: String, span: Span, out: &mut Vec<LintDiagnostic>) {
    out.push(LintDiagnostic {
        rule,
        message,
        span,
        severity: Severity::Warning,
    });
}

/// `quantity || 10`: the default also replaces 0. Only a whole number other
/// than zero counts (`x || 0` changes nothing, and `0.0` is truthy), and not
/// after `params["page"]`, text whose blank is meant to take the default.
pub fn check_number_default(operands: &[&Expr], span: Span, out: &mut Vec<LintDiagnostic>) {
    let [values @ .., default] = operands else {
        return;
    };
    let Some(number) = nonzero_number(default) else {
        return;
    };
    if values.iter().any(|value| reads_text(value)) {
        return;
    }
    warn(
        ZERO_IS_FALSY,
        format!(
            "`|| {number}` also replaces 0, which is falsy in Soli — `?? {number}` replaces \
             only nil"
        ),
        span,
        out,
    );
}

fn nonzero_number(expr: &Expr) -> Option<i64> {
    match expr.kind {
        ExprKind::IntLiteral(n) if n != 0 => Some(n),
        _ => None,
    }
}

/// A value that is text as it stands: a request parameter or a variable of
/// the environment.
fn reads_text(expr: &Expr) -> bool {
    match &expr.kind {
        ExprKind::Grouping(inner) => reads_text(inner),
        ExprKind::Index { object, .. } => text_source(object),
        ExprKind::Call { callee, .. } => {
            matches!(&callee.kind, ExprKind::Variable(name) if name == "getenv" || name == "env")
                || matches!(&callee.kind, ExprKind::Member { object, name }
                    if matches!(name.as_str(), "get" | "dig" | "fetch") && text_source(object))
        }
        ExprKind::Member { object, .. } | ExprKind::SafeMember { object, .. } => {
            text_source(object)
        }
        _ => false,
    }
}

fn text_source(expr: &Expr) -> bool {
    match &expr.kind {
        ExprKind::Variable(name) => matches!(name.as_str(), "params" | "req" | "ENV"),
        ExprKind::Index { object, .. }
        | ExprKind::Member { object, .. }
        | ExprKind::SafeMember { object, .. }
        | ExprKind::Grouping(object) => text_source(object),
        ExprKind::Call { callee, .. } => text_source(callee),
        _ => false,
    }
}

/// `0..xs.length - 1` skips the last element; `1..pages` stops one short of
/// the count it names.
pub fn check_range_end(start: &Expr, end: &Expr, span: Span, out: &mut Vec<LintDiagnostic>) {
    let end = ungrouped(end);
    if let ExprKind::Binary {
        left,
        operator: BinaryOp::Subtract,
        right,
    } = &end.kind
    {
        if matches!(right.kind, ExprKind::IntLiteral(1)) && is_count(ungrouped(left)) {
            warn(
                RANGE_END,
                "a range stops before its end, so this one skips the last element — drop the \
                 `- 1`"
                    .to_string(),
                span,
                out,
            );
        }
        return;
    }
    // `1..xs.length` is left alone: it walks the indexes after the first.
    let names_a_count = matches!(end.kind, ExprKind::Variable(_))
        || matches!(&end.kind, ExprKind::Member { object, .. }
            if matches!(object.kind, ExprKind::This));
    if matches!(ungrouped(start).kind, ExprKind::IntLiteral(1)) && names_a_count {
        warn(
            RANGE_END,
            "a range stops before its end, so this one never reaches it — write `+ 1` after \
             it, or `1.upto(…)` which includes it"
                .to_string(),
            span,
            out,
        );
    }
}

fn is_count(expr: &Expr) -> bool {
    match &expr.kind {
        ExprKind::Member { name, .. } => matches!(name.as_str(), "length" | "size" | "count"),
        ExprKind::Call { callee, arguments } => arguments.is_empty() && is_count(callee),
        _ => false,
    }
}

/// `if post` right after `post = Post.create(...)`, or `if Post.create(...)`:
/// `create` returns the record whether or not it was saved.
pub fn check_create_guard(stmts: &[Stmt], out: &mut Vec<LintDiagnostic>) {
    for pair in stmts.windows(2) {
        let Some(bound) = bound_from_create(&pair[0]) else {
            continue;
        };
        let Some(condition) = condition_of(&pair[1]) else {
            continue;
        };
        if matches!(&subject(condition).kind, ExprKind::Variable(name) if name == bound) {
            flag_create(subject(condition).span, out);
        }
    }
}

/// The direct form, on any condition.
pub fn check_create_condition(condition: &Expr, out: &mut Vec<LintDiagnostic>) {
    let tested = subject(condition);
    if is_create_call(tested) {
        flag_create(tested.span, out);
    }
}

fn flag_create(span: Span, out: &mut Vec<LintDiagnostic>) {
    warn(
        CREATE_IS_TRUTHY,
        "`create` returns the record even when validation refused it, so this is always true \
         — test `record.errors.empty?`"
            .to_string(),
        span,
        out,
    );
}

fn bound_from_create(stmt: &Stmt) -> Option<&str> {
    let (name, value) = match &stmt.kind {
        StmtKind::Let {
            name,
            initializer: Some(value),
            ..
        } => (name.as_str(), value),
        StmtKind::Expression(expr) => match &expr.kind {
            ExprKind::Assign { target, value } => match &target.kind {
                ExprKind::Variable(name) => (name.as_str(), value.as_ref()),
                _ => return None,
            },
            _ => return None,
        },
        _ => return None,
    };
    is_create_call(value).then_some(name)
}

fn condition_of(stmt: &Stmt) -> Option<&Expr> {
    match &stmt.kind {
        StmtKind::If { condition, .. } | StmtKind::Unless { condition, .. } => Some(condition),
        StmtKind::Expression(expr) => match &expr.kind {
            ExprKind::If { condition, .. } => Some(condition),
            _ => None,
        },
        _ => None,
    }
}

/// `Post.create(hash)`: a class, and the one argument a model's takes.
fn is_create_call(expr: &Expr) -> bool {
    let ExprKind::Call { callee, arguments } = &expr.kind else {
        return false;
    };
    matches!(&callee.kind, ExprKind::Member { object, name }
        if name == "create" && super::idiom::is_class_name(object))
        && matches!(arguments.as_slice(), [Argument::Positional(_)])
}

/// A condition on a parameter declared `Int`: `return unless count` also
/// returns for 0. `x.nil?` says what was meant, `x == 0` the other.
pub fn check_number_conditions(params: &[Parameter], body: &[Stmt], out: &mut Vec<LintDiagnostic>) {
    let numbers: Vec<&str> = params
        .iter()
        .filter(|p| is_number(&p.type_annotation))
        .map(|p| p.name.as_str())
        .collect();
    if numbers.is_empty() {
        return;
    }
    for stmt in body {
        check_number_stmt(&numbers, stmt, out);
    }
}

fn check_number_stmt(numbers: &[&str], stmt: &Stmt, out: &mut Vec<LintDiagnostic>) {
    if let Some(condition) = condition_of(stmt) {
        let tested = subject(condition);
        if let ExprKind::Variable(name) = &tested.kind {
            if numbers.contains(&name.as_str()) {
                warn(
                    ZERO_IS_FALSY,
                    format!(
                        "`{name}` is an Int, and 0 is falsy in Soli — test `{name}.nil?` or \
                         `{name} == 0`"
                    ),
                    tested.span,
                    out,
                );
            }
        }
    }
    match &stmt.kind {
        StmtKind::Block(stmts) => stmts
            .iter()
            .for_each(|stmt| check_number_stmt(numbers, stmt, out)),
        StmtKind::If {
            then_branch,
            else_branch,
            ..
        }
        | StmtKind::Unless {
            then_branch,
            else_branch,
            ..
        } => {
            check_number_stmt(numbers, then_branch, out);
            if let Some(else_branch) = else_branch {
                check_number_stmt(numbers, else_branch, out);
            }
        }
        StmtKind::While { body, .. } | StmtKind::For { body, .. } => {
            check_number_stmt(numbers, body, out)
        }
        _ => {}
    }
}

fn is_number(annotation: &TypeAnnotation) -> bool {
    match &annotation.kind {
        TypeKind::Named(name) => name == "Int",
        TypeKind::Nullable(inner) => is_number(inner),
        _ => false,
    }
}

/// What a condition tests the truth of: `!x`, `not x` and `(x)` test `x`.
fn subject(condition: &Expr) -> &Expr {
    match &condition.kind {
        ExprKind::Grouping(inner) => subject(inner),
        ExprKind::Unary {
            operator: UnaryOp::Not,
            operand,
        } => subject(operand),
        _ => condition,
    }
}

fn ungrouped(expr: &Expr) -> &Expr {
    match &expr.kind {
        ExprKind::Grouping(inner) => ungrouped(inner),
        _ => expr,
    }
}

#[cfg(test)]
mod tests {
    use crate::Linter;
    use soli_syntax::lexer::Scanner;
    use soli_syntax::parser::Parser;

    fn lines(rule: &str, src: &str) -> Result<Vec<u32>, String> {
        let tokens = Scanner::new(src).scan_tokens().map_err(|e| e.to_string())?;
        let program = Parser::new(tokens).parse().map_err(|e| e.to_string())?;
        Ok(Linter::new(src)
            .lint(&program)
            .into_iter()
            .filter(|d| d.rule == rule)
            .map(|d| d.span.line)
            .collect())
    }

    #[test]
    fn a_number_default_that_swallows_zero_is_flagged() -> Result<(), String> {
        let src = r#"
def f(opts, post)
  a = opts["limit"] || 10
  b = post.views || 1
  c = opts["a"] || opts["b"] || 3
  d = opts["limit"] ?? 10
  e = post.views || 0
  g = params["page"] || 1
  h = post.title || "none"
  i = params.get("per") || post.per || 25
  j = post.get("per") || 25
  [a, b, c, d, e, g, h, i, j]
end
"#;
        assert_eq!(lines(super::ZERO_IS_FALSY, src)?, [3, 4, 5, 11]);
        Ok(())
    }

    #[test]
    fn a_condition_on_a_number_parameter_is_flagged() -> Result<(), String> {
        let src = r#"
def f(count: Int, pages: Int?, rate: Float, xs: Array, name: String)
  return 1 unless count

  if !pages
    return 2
  end
  return 3 if xs && rate

  return 4 unless name

  return 5 if count == 0

  for x in xs
    print(x) if pages
  end
end
"#;
        assert_eq!(lines(super::ZERO_IS_FALSY, src)?, [3, 5, 15]);
        Ok(())
    }

    #[test]
    fn a_range_one_short_of_its_count_is_flagged() -> Result<(), String> {
        let src = r#"
def f(xs, pages)
  for i in 0..xs.length - 1
    print(i)
  end
  for i in 1..xs.size
    print(i)
  end
  for i in 1..pages
    print(i)
  end
  for i in 0..xs.length
    print(i)
  end
  for i in 1..pages + 1
    print(i)
  end
  (1..51).map { |i| i }
  (0..pages).map { |i| i }
end
"#;
        assert_eq!(lines(super::RANGE_END, src)?, [3, 9]);
        Ok(())
    }

    #[test]
    fn a_truth_test_on_create_is_flagged() -> Result<(), String> {
        let src = r##"
def f(attrs)
  post = Post.create(attrs)
  if post
    return "/posts"
  end
  return "x" unless Post.create(attrs)

  other = Post.create(attrs)
  return "y" if other.errors.empty?

  found = Post.find_by("slug", "a")
  return "z" unless found

  "w"
end
"##;
        assert_eq!(lines(super::CREATE_IS_TRUTHY, src)?, [4, 7]);
        Ok(())
    }
}

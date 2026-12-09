//! Habits from Ruby and JavaScript that run without an error in Soli and do
//! something else: a condition on a value that is always true, a range one
//! off its collection's length, `Model.create`, which returns a record whether or
//! not it was saved, and a `return` that leaves a block, not its method.
//!
//! Each rule keeps to shapes whose result is wrong as written.

use crate::{LintDiagnostic, Severity};
use soli_syntax::ast::expr::{Argument, BinaryOp, Expr, ExprKind, UnaryOp};
use soli_syntax::ast::stmt::{Parameter, Stmt, StmtKind};
use soli_syntax::ast::types::TypeKind;
use soli_syntax::span::Span;

pub const ALWAYS_TRUE: &str = "smell/always-true";
pub const RANGE_END: &str = "smell/range-end";
pub const CREATE_IS_TRUTHY: &str = "smell/create-is-truthy";
pub const RETURN_IN_BLOCK: &str = "smell/return-in-block";

/// The calls that drop what their block answers.
const DROPS_ITS_BLOCK: [&str; 8] = [
    "each",
    "each_key",
    "each_value",
    "each_with_index",
    "find_each",
    "times",
    "upto",
    "downto",
];

fn warn(rule: &'static str, message: String, span: Span, out: &mut Vec<LintDiagnostic>) {
    out.push(LintDiagnostic {
        rule,
        message,
        span,
        severity: Severity::Warning,
    });
}

/// `if xs.length`: a number is true, 0 included. Each side of `&&`, `||` and
/// `!` is tested for itself.
pub fn check_always_true(condition: &Expr, out: &mut Vec<LintDiagnostic>) {
    for tested in tested_values(condition) {
        if is_count(tested) {
            warn(
                ALWAYS_TRUE,
                "a number is always true in a condition, 0 included — write `> 0`, or \
                 `.any?` / `.empty?` on the collection"
                    .to_string(),
                tested.span,
                out,
            );
        }
    }
}

/// `xs.each do |x| return x if … end`: the value goes nowhere, and the loop
/// goes on. A bare `return` is left alone: it is how some write `next`.
pub fn check_return_in_block(callee: &Expr, arguments: &[Argument], out: &mut Vec<LintDiagnostic>) {
    let (ExprKind::Member { name, .. } | ExprKind::SafeMember { name, .. }) = &callee.kind else {
        return;
    };
    if !DROPS_ITS_BLOCK.contains(&name.as_str()) {
        return;
    }
    let block = arguments.iter().rev().find_map(|argument| match argument {
        Argument::Positional(e) | Argument::Block(e) => match &e.kind {
            ExprKind::Lambda { body, .. } => Some(body),
            _ => None,
        },
        _ => None,
    });
    let Some(body) = block else { return };
    for stmt in body.iter() {
        check_returns(name, stmt, out);
    }
}

fn check_returns(call: &str, stmt: &Stmt, out: &mut Vec<LintDiagnostic>) {
    match &stmt.kind {
        StmtKind::Return(Some(_)) => warn(
            RETURN_IN_BLOCK,
            format!(
                "this `return` leaves the block, not the method, and `{call}` goes on — write \
                 a `for` loop, or `.find` / `.any?`"
            ),
            stmt.span,
            out,
        ),
        StmtKind::Block(stmts) => stmts.iter().for_each(|s| check_returns(call, s, out)),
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
            check_returns(call, then_branch, out);
            if let Some(branch) = else_branch {
                check_returns(call, branch, out);
            }
        }
        StmtKind::Case {
            whens, else_branch, ..
        } => {
            for when in whens {
                check_returns(call, &when.body, out);
            }
            if let Some(branch) = else_branch {
                check_returns(call, branch, out);
            }
        }
        StmtKind::While { body, .. } | StmtKind::For { body, .. } => check_returns(call, body, out),
        StmtKind::Try {
            try_block,
            catch_clauses,
            finally_block,
        } => {
            check_returns(call, try_block, out);
            for clause in catch_clauses {
                check_returns(call, &clause.body, out);
            }
            if let Some(block) = finally_block {
                check_returns(call, block, out);
            }
        }
        _ => {}
    }
}

/// `0..xs.length` goes one past the last element; `0...xs.length - 1` skips
/// it.
pub fn check_range_end(
    start: &Expr,
    end: &Expr,
    excludes_end: bool,
    span: Span,
    out: &mut Vec<LintDiagnostic>,
) {
    let end = ungrouped(end);
    if excludes_end {
        let ExprKind::Binary {
            left,
            operator: BinaryOp::Subtract,
            right,
        } = &end.kind
        else {
            return;
        };
        if matches!(right.kind, ExprKind::IntLiteral(1)) && is_count(ungrouped(left)) {
            warn(
                RANGE_END,
                "`...` leaves its end out, so this range skips the last element — drop the \
                 `- 1`, or write `..`"
                    .to_string(),
                span,
                out,
            );
        }
        return;
    }
    // `1..xs.length` is left alone: it counts the elements.
    if matches!(ungrouped(start).kind, ExprKind::IntLiteral(0)) && is_count(end) {
        warn(
            RANGE_END,
            "`..` includes its end, so this range goes one past the last element — write \
             `...`"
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
        StmtKind::If { condition, .. }
        | StmtKind::Unless { condition, .. }
        | StmtKind::While { condition, .. } => Some(condition),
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

/// A condition on a parameter declared `Int`, `String`, `Array`…: 0, `""`,
/// `[]` and `{}` are true, so the test never fails. A nullable parameter is
/// tested for nil, and left alone.
pub fn check_typed_conditions(params: &[Parameter], body: &[Stmt], out: &mut Vec<LintDiagnostic>) {
    let always_true: Vec<&Parameter> = params
        .iter()
        .filter(|p| is_never_nil(p) && emptiness_test(&p.type_annotation.kind).is_some())
        .collect();
    if always_true.is_empty() {
        return;
    }
    for stmt in body {
        check_typed_stmt(&always_true, stmt, out);
    }
}

fn check_typed_stmt(params: &[&Parameter], stmt: &Stmt, out: &mut Vec<LintDiagnostic>) {
    for tested in condition_of(stmt).map(tested_values).unwrap_or_default() {
        let ExprKind::Variable(name) = &tested.kind else {
            continue;
        };
        let Some(param) = params.iter().find(|p| &p.name == name) else {
            continue;
        };
        let Some(test) = emptiness_test(&param.type_annotation.kind) else {
            continue;
        };
        warn(
            ALWAYS_TRUE,
            format!(
                "`{name}` is declared `{}`, always true in a condition: only nil and false \
                 are falsy — test `{name}{test}`",
                param.type_annotation
            ),
            tested.span,
            out,
        );
    }
    match &stmt.kind {
        StmtKind::Block(stmts) => stmts
            .iter()
            .for_each(|stmt| check_typed_stmt(params, stmt, out)),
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
            check_typed_stmt(params, then_branch, out);
            if let Some(else_branch) = else_branch {
                check_typed_stmt(params, else_branch, out);
            }
        }
        StmtKind::Case {
            whens, else_branch, ..
        } => {
            for when in whens {
                check_typed_stmt(params, &when.body, out);
            }
            if let Some(else_branch) = else_branch {
                check_typed_stmt(params, else_branch, out);
            }
        }
        StmtKind::While { body, .. } | StmtKind::For { body, .. } => {
            check_typed_stmt(params, body, out)
        }
        _ => {}
    }
}

fn is_never_nil(param: &Parameter) -> bool {
    !matches!(
        param.default_value.as_ref().map(|value| &value.kind),
        Some(ExprKind::Null)
    )
}

/// What to write instead of testing a value of this type, whose values are
/// all true. `None` for a type with a falsy value, or one not known.
fn emptiness_test(kind: &TypeKind) -> Option<&'static str> {
    match kind {
        TypeKind::Named(name) => match name.as_str() {
            "Int" | "Float" | "Decimal" => Some(" != 0"),
            "String" => Some(".present?"),
            "Array" | "Hash" => Some(".any?"),
            _ => None,
        },
        TypeKind::Array(_) | TypeKind::Hash { .. } => Some(".any?"),
        _ => None,
    }
}

/// The values a condition tests the truth of: `a && !b` tests `a` and `b`.
fn tested_values(condition: &Expr) -> Vec<&Expr> {
    let tested = subject(condition);
    match &tested.kind {
        ExprKind::LogicalAnd { left, right } | ExprKind::LogicalOr { left, right } => {
            let mut values = tested_values(left);
            values.extend(tested_values(right));
            values
        }
        _ => vec![tested],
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
    fn a_condition_on_a_count_is_flagged() -> Result<(), String> {
        let src = r#"
def f(xs, post)
  return 1 if xs.length

  return 2 unless post && post.comments.count

  while xs.size
    xs.pop
  end
  a = xs.length ? 1 : 2
  return 3 if xs.length > 0

  return 4 if xs.count { |x| x > 1 } == 0

  return 5 if xs.any? && !xs.size

  a
end
"#;
        assert_eq!(lines(super::ALWAYS_TRUE, src)?, [3, 5, 7, 10, 15]);
        Ok(())
    }

    #[test]
    fn a_condition_on_a_parameter_that_is_never_falsy_is_flagged() -> Result<(), String> {
        let src = r#"
def f(count: Int, pages: Int?, ok: Bool, xs: Array, name: String, opts: Hash = nil)
  return 1 unless count

  if !pages
    return 2
  end
  return 3 if xs && ok

  return 4 unless name

  return 5 if count == 0 || opts

  for x in xs
    print(x) if name
  end
end
"#;
        assert_eq!(lines(super::ALWAYS_TRUE, src)?, [3, 8, 10, 15]);
        Ok(())
    }

    #[test]
    fn a_range_one_off_its_count_is_flagged() -> Result<(), String> {
        let src = r#"
def f(xs, pages)
  for i in 0..xs.length
    print(i)
  end
  for i in 0...xs.size - 1
    print(i)
  end
  (0..(xs.count)).map { |i| i }
  for i in 1..xs.size
    print(i)
  end
  for i in 0..xs.length - 1
    print(i)
  end
  for i in 0...xs.length
    print(i)
  end
  for i in 1..pages
    print(i)
  end
  (1..50).map { |i| i }
  (0...pages).map { |i| i }
  (0...pages - 1).map { |i| i }
end
"#;
        assert_eq!(lines(super::RANGE_END, src)?, [3, 6, 9]);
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

    #[test]
    fn a_value_returned_from_a_block_that_drops_it_is_flagged() -> Result<(), String> {
        let src = r##"
def f(xs, h)
  xs.each do |x|
    return "early" if x == 1
  end
  xs.each { |x| return x unless x > 2 }
  h.each do |k, v|
    if k == "a"
      v.times { |i| print(i) }
    else
      while true
        return v
      end
    end
    begin
      risky(k)
    rescue e
      return e
    ensure
      return 1
    end
    for i in v
      return i
    end
  end
  xs.each(fn(x) { return x })
  3&.times() { |i| return i }
  nil
end

def fine(xs)
  for x in xs
    return x if x > 1
  end
  xs.each do |x|
    return if x > 1
    g = fn(y) { return y }
    xs.map { |z| return z }
  end
  xs.map { |x| return 1 if x > 1; 2 }
  xs.find { |x| return true }
  xs.each
  each { |x| return x }
end
"##;
        assert_eq!(
            lines(super::RETURN_IN_BLOCK, src)?,
            [4, 6, 12, 18, 20, 23, 26, 27]
        );
        Ok(())
    }
}

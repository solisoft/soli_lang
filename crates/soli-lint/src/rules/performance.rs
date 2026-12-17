//! Suggestions only. A capitalized receiver could implement a non-ORM
//! method, and a custom scope may itself already impose a limit.
use super::chain::{chain, Link};
use crate::{LintDiagnostic, Severity};
use soli_syntax::ast::{
    expr::{Argument, Expr, ExprKind},
    stmt::{Program, Stmt, StmtKind},
    walk::walk_program,
};
use soli_syntax::span::Span;
use std::collections::HashSet;

fn warn(out: &mut Vec<LintDiagnostic>, span: Span, rule: &'static str, advice: &str) {
    out.push(LintDiagnostic {
        rule,
        span,
        severity: Severity::Warning,
        message: advice.to_owned(),
    });
}

fn model(name: &str) -> bool {
    name.starts_with(char::is_uppercase)
        && !matches!(
            name,
            "Array"
                | "Hash"
                | "String"
                | "File"
                | "Dir"
                | "Math"
                | "Time"
                | "Date"
                | "HTTP"
                | "JSON"
                | "Set"
                | "Promise"
                | "ENV"
        )
}

fn unbounded(links: &[Link<'_>]) -> Option<usize> {
    let i = links.iter().position(|l| l.name == "all")?;
    (!links[..i].iter().any(|l| {
        matches!(
            l.name,
            "limit" | "paginate" | "page" | "first" | "take" | "find" | "new"
        )
    }))
    .then_some(i)
}

fn after_load(links: &[Link<'_>], out: &mut Vec<LintDiagnostic>) {
    for link in links {
        let (rule, advice) = match link.name {
            "filter" | "select" | "reject" => (
                "performance/in-memory-filter",
                "For a predicate on a stored field, apply .where({ ... }) before .all.",
            ),
            "sort" | "sort_by" => (
                "performance/in-memory-sort",
                "Consider .order(:field) before .all. Check collation and null ordering.",
            ),
            "take" | "drop" | "slice" => (
                "performance/in-memory-pagination",
                "Apply .offset(n).limit(size) before .all with a stable order.",
            ),
            "first" => (
                "performance/unnecessary-hydration",
                "Consider .first instead of loading the entire result with .all.first.",
            ),
            "length" | "size" | "count" => (
                "performance/unnecessary-hydration",
                "For the number of matching rows, consider .count without .all.",
            ),
            "map" => (
                "performance/unnecessary-hydration",
                "For stored fields without a transformation, consider .pluck(:field) without .all.",
            ),
            _ => break,
        };
        warn(out, link.span, rule, advice);
        if !matches!(
            link.name,
            "filter" | "reject" | "select" | "sort" | "sort_by"
        ) {
            break;
        }
    }
}

pub(crate) fn check(program: &Program, out: &mut Vec<LintDiagnostic>) {
    let mut handled = HashSet::new();
    let mut loops = Vec::new();
    walk_program(
        program,
        &mut |stmt| {
            if let StmtKind::For { body, .. } | StmtKind::While { body, .. } = &stmt.kind {
                loops.push(body.span);
            }
        },
        &mut |_| {},
    );
    walk_program(program, &mut |_| {}, &mut |expr| {
        let Some((root, links)) = chain(expr, &mut handled) else {
            return;
        };
        for link in &links {
            if matches!(
                link.name,
                "each" | "map" | "filter" | "select" | "times" | "reduce" | "each_with_index"
            ) {
                for arg in link.arguments.unwrap_or_default() {
                    if let Argument::Block(block) | Argument::Positional(block) = arg {
                        if matches!(block.kind, ExprKind::Lambda { .. }) {
                            loops.push(block.span);
                        }
                    }
                }
            }
        }
        let ExprKind::Variable(name) = &root.kind else {
            return;
        };
        if !model(name) {
            return;
        }
        if let Some(i) = unbounded(&links) {
            let span = links[i].span;
            let previous = out.len();
            after_load(&links[i + 1..], out);
            if out.len() == previous {
                warn(
                    out,
                    span,
                    "performance/unbounded-query",
                    "No visible limit on .all. Check the scope and consider .limit(n) or batching.",
                );
            }
        }
        if links.iter().any(|l| {
            matches!(
                l.name,
                "all" | "find" | "find_by" | "count" | "pluck" | "first" | "exists?"
            )
        }) && loops
            .iter()
            .any(|s| root.span.start >= s.start && root.span.end <= s.end)
        {
            warn(
                out,
                expr.span,
                "performance/query-in-loop",
                "Possible query per iteration. Consider bulk lookup or preloading associations.",
            );
        }
    });
}

fn binding(stmt: &Stmt) -> Option<(&str, &Expr)> {
    match &stmt.kind {
        StmtKind::Let {
            name,
            initializer: Some(value),
            ..
        }
        | StmtKind::Const {
            name,
            initializer: value,
            ..
        } => Some((name, value)),
        StmtKind::Expression(Expr {
            kind: ExprKind::Assign { target, value },
            ..
        }) => {
            if let ExprKind::Variable(name) = &target.kind {
                Some((name, value))
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Follow a local only into the immediately following statement. Do not
/// assume two branches or two calls with computed arguments are equivalent.
pub(crate) fn body(stmts: &[Stmt], out: &mut Vec<LintDiagnostic>) {
    for pair in stmts.windows(2) {
        let Some((name, init)) = binding(&pair[0]) else {
            continue;
        };
        let Some((root, first)) = chain(init, &mut HashSet::new()) else {
            continue;
        };
        let ExprKind::Variable(class) = &root.kind else {
            continue;
        };
        if !model(class) || unbounded(&first) != first.len().checked_sub(1) || first.is_empty() {
            continue;
        }
        let next = match (&pair[1].kind, binding(&pair[1])) {
            (_, Some((_, value))) => value,
            (StmtKind::Expression(value) | StmtKind::Return(Some(value)), _) => value,
            _ => continue,
        };
        let Some((root, second)) = chain(next, &mut HashSet::new()) else {
            continue;
        };
        let ExprKind::Variable(receiver) = &root.kind else {
            continue;
        };
        if receiver == name {
            after_load(&second, out);
        }
        if receiver == class
            && first.len() == 1
            && second.len() == 1
            && second[0].name == "all"
            && first[0].arguments.unwrap_or_default().is_empty()
            && second[0].arguments.unwrap_or_default().is_empty()
        {
            warn(
                out,
                next.span,
                "performance/repeated-query",
                "Two adjacent reads of the same model. Reuse the first result if freshness allows.",
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use soli_syntax::{lexer::Scanner, parser::Parser};
    fn rules(source: &str) -> Vec<&'static str> {
        let program = Parser::new(Scanner::new(source).scan_tokens().unwrap())
            .parse()
            .unwrap();
        crate::Linter::new(source)
            .lint(&program)
            .into_iter()
            .filter(|d| d.rule.starts_with("performance/"))
            .map(|d| d.rule)
            .collect()
    }
    #[test]
    fn performance_explicit_materialization() {
        assert_eq!(
            rules("User.all.to_json"),
            vec!["performance/unbounded-query"]
        );
        for expr in ["User.all.length", "User.all.first", "User.all.map(&:email)"] {
            assert_eq!(rules(expr), vec!["performance/unnecessary-hydration"]);
        }
        assert_eq!(
            rules("User.all.sort_by(&:name)"),
            vec!["performance/in-memory-sort"]
        );
        let findings = rules(
            "users = User.for_customer(id).all\nusers.filter { |user| user.active }.take(20)",
        );
        for rule in [
            "unbounded-query",
            "in-memory-filter",
            "in-memory-pagination",
        ] {
            assert!(findings.iter().any(|s| s.ends_with(rule)), "{findings:?}");
        }
    }
    #[test]
    fn performance_avoids_bounded_and_plain_arrays() {
        assert!(
            rules("User.limit(20).all.map(&:email)\nitems.filter { |v| v }.take(2)").is_empty()
        );
        assert!(rules("x = User.all\nx = []\nx.take(1)")
            .iter()
            .all(|rule| !rule.ends_with("pagination")));
        assert!(rules("a = User.all\nb = User.all").contains(&"performance/repeated-query"));
        assert!(rules("for id in ids\n User.find(id)\nend").contains(&"performance/query-in-loop"));
    }
}

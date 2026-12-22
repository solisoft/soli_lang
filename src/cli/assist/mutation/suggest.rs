//! Generate reviewable examples only for predicates with a known return value.
use super::*;
use solilang::ast::{Expr, Parameter, Program, StmtKind, TypeKind, UnaryOp};

fn context<'a>(program: &'a Program, expr: &Expr) -> Option<(String, &'a [Parameter], bool)> {
    let end = program
        .statements
        .partition_point(|s| s.span.start <= expr.span.start);
    let stmt = program.statements.get(..end)?.last()?;
    let kind = match &stmt.kind {
        StmtKind::Export(inner) => &inner.kind,
        kind => kind,
    };
    match kind {
        StmtKind::Function(f) if f.span.end >= expr.span.end => {
            let direct = f.type_params.is_empty()
                && matches!(&f.body[..], [stmt]
                if matches!(&stmt.kind, StmtKind::Return(Some(value)) if std::ptr::eq(value.without_parens(), expr)));
            Some((f.name.clone(), &f.params, direct))
        }
        StmtKind::Class(c) => {
            let m = c
                .methods
                .iter()
                .find(|m| m.span.start <= expr.span.start && m.span.end >= expr.span.end)?;
            Some((format!("{}#{}", c.name, m.name), &m.params, false))
        }
        _ => None,
    }
}

fn parameter<'a>(expr: &'a Expr, params: &[Parameter], ty: &str) -> Option<&'a str> {
    let ExprKind::Variable(name) = &expr.without_parens().kind else {
        return None;
    };
    params
        .iter()
        .any(|p| {
            !p.is_block_param
                && p.name == *name
                && matches!(&p.type_annotation.kind, TypeKind::Named(t) if t == ty)
        })
        .then_some(name)
}

fn boundary<'a>(var: &'a Expr, literal: &Expr, params: &[Parameter]) -> Option<(&'a str, i64)> {
    let name = parameter(var, params, "Int")?;
    let n = match &literal.without_parens().kind {
        ExprKind::IntLiteral(n) => *n,
        ExprKind::Unary {
            operator: UnaryOp::Negate,
            operand,
        } => {
            let ExprKind::IntLiteral(n) = &operand.kind else {
                return None;
            };
            n.checked_neg()?
        }
        _ => return None,
    };
    (-1_000_000..=1_000_000).contains(&n).then_some((name, n))
}

pub(super) fn build(program: &Program, expr: &Expr, from: &str) -> Value {
    let (symbol, params, direct) = context(program, expr).unwrap_or_default();
    let mut example = None;
    let mut hint = match &expr.kind {
        ExprKind::Binary { left, right, .. } => {
            if let Some((name, n)) =
                boundary(left, right, params).or_else(|| boundary(right, left, params))
            {
                if direct && params.len() == 1 {
                    example = Some((n.to_string(), matches!(from, ">=" | "<=" | "==")));
                }
                json!({"kind":"boundary","message":format!("Set {name} to {n} and check the result at equality.")})
            } else if matches!(from, "==" | "!=") {
                json!({"kind":"equality","message":"Check the result for equal and unequal operands."})
            } else {
                json!({"kind":"boundary","message":"Make both operands equal and check the result at the boundary."})
            }
        }
        ExprKind::LogicalAnd { left, right } | ExprKind::LogicalOr { left, right } => {
            if direct && params.len() == 2 {
                if let (Some(a), Some(b)) = (
                    parameter(left, params, "Bool"),
                    parameter(right, params, "Bool"),
                ) {
                    if a != b {
                        example = Some(("true, false".into(), matches!(from, "||" | "or")));
                    }
                }
            }
            json!({"kind":"logical","message":"Make one condition true and the other false. Swap them and check both outcomes."})
        }
        ExprKind::BoolLiteral(value) => {
            if direct && params.is_empty() {
                example = Some((String::new(), *value));
            }
            json!({"kind":"boolean","message":format!("Exercise the path using {value} and check its observable effect.")})
        }
        _ => unreachable!(),
    };
    if !symbol.is_empty() {
        if let Some((args, expected)) = example {
            let assertion = format!("assert_eq({symbol}({args}), {expected})");
            if solilang::parse(&assertion).is_ok() {
                hint["assertion"] = json!(assertion);
            }
        }
        hint["symbol"] = json!(symbol);
    }
    hint
}

pub(super) fn attach(root: &Path, plan: &mut [Mutation], rows: &mut [Value]) {
    let names = plan
        .iter()
        .zip(rows.iter())
        .filter(|(_, r)| r["status"] == "survived")
        .filter_map(|(m, _)| Some(m.hint.as_ref()?["symbol"].as_str()?.to_owned()))
        .collect();
    let sites = test_map::call_sites(root, names).unwrap_or_default();
    for (change, row) in plan.iter_mut().zip(rows) {
        if row["status"] == "survived" {
            if let Some(mut hint) = change.hint.take() {
                hint["test_sites"] = json!(hint["symbol"]
                    .as_str()
                    .and_then(|s| sites.get(s))
                    .map(Vec::as_slice)
                    .unwrap_or_default());
                row["suggestion"] = hint;
            }
        }
    }
}

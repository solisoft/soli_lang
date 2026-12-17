//! Syntactic method chains shared by the tenant and performance checks.
use soli_syntax::ast::expr::{Argument, Expr, ExprKind};
use soli_syntax::span::Span;
use std::collections::HashSet;

/// One `.name` or `.name(args)` of a method chain.
pub(super) struct Link<'a> {
    pub name: &'a str,
    pub arguments: Option<&'a [Argument]>,
    pub span: Span,
}

fn address(expr: &Expr) -> usize {
    expr as *const Expr as usize
}

pub(super) fn chain<'a>(
    expr: &'a Expr,
    handled: &mut HashSet<usize>,
) -> Option<(&'a Expr, Vec<Link<'a>>)> {
    if !matches!(
        expr.kind,
        ExprKind::Call { .. } | ExprKind::Member { .. } | ExprKind::SafeMember { .. }
    ) || handled.contains(&address(expr))
    {
        return None;
    }

    // Walk down the chain from its outermost link (the walk visits
    // parents first), marking every node of its spine as judged.
    let mut links = Vec::new();
    let mut node = expr;
    loop {
        handled.insert(address(node));
        match &node.kind {
            ExprKind::Call { callee, arguments } => match &callee.kind {
                ExprKind::Member { object, name } | ExprKind::SafeMember { object, name } => {
                    handled.insert(address(callee));
                    links.push(Link {
                        name,
                        arguments: Some(arguments),
                        span: node.span,
                    });
                    node = object;
                }
                _ => break,
            },
            ExprKind::Member { object, name } | ExprKind::SafeMember { object, name } => {
                links.push(Link {
                    name,
                    arguments: None,
                    span: node.span,
                });
                node = object;
            }
            _ => break,
        }
    }
    links.reverse();
    Some((node, links))
}

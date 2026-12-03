//! A controller's configuration, read from its syntax tree: the hooks and the
//! layouts its `static { … }` block declares.
//!
//! A hook is a guard. One that is written here and cannot be read is an error,
//! never a controller without it.

use super::controller::{AfterAction, BeforeAction, ControllerInfo, LayoutRule};
use crate::ast::expr::Argument;
use crate::ast::stmt::{ClassDecl, Program, StmtKind};
use crate::ast::walk::walk_stmts;
use crate::ast::{Expr, ExprKind};
use crate::span::Span;

/// The class of a controller file: the one its name announces, or else its
/// last controller, or its last class. `module Admin … end` is looked into.
pub(super) fn controller_class<'a>(program: &'a Program, expected: &str) -> Option<&'a ClassDecl> {
    fn gather<'a>(class: &'a ClassDecl, out: &mut Vec<&'a ClassDecl>) {
        if !class.is_module {
            out.push(class);
        }
        for nested in &class.nested_classes {
            gather(nested, out);
        }
    }
    let mut classes = Vec::new();
    for mut stmt in &program.statements {
        while let StmtKind::Export(inner) = &stmt.kind {
            stmt = inner;
        }
        if let StmtKind::Class(class) = &stmt.kind {
            gather(class, &mut classes);
        }
    }
    let named = |test: &dyn Fn(&str) -> bool| classes.iter().rfind(|c| test(&c.name)).copied();
    named(&|name| name == expected)
        .or_else(|| named(&|name| name.ends_with("Controller")))
        .or_else(|| classes.last().copied())
}

/// Read what `class` declares into `info`.
pub(super) fn read(
    source: &str,
    class: &ClassDecl,
    info: &mut ControllerInfo,
) -> Result<(), String> {
    let mut declared = Declared::default();
    let statements = class.static_block.as_deref().unwrap_or_default();
    walk_stmts(statements, &mut |_| {}, &mut |expr| {
        declared.expr(source, expr)
    });
    if let Some(error) = declared.error {
        return Err(error);
    }
    // A hook of every action runs before one of some.
    for named in [false, true] {
        for hook in declared
            .hooks
            .iter()
            .filter(|h| h.actions.is_empty() != named)
        {
            let Hook {
                before,
                actions,
                handler_source,
                source_line,
            } = hook.clone();
            if before {
                info.before_actions.push(BeforeAction {
                    actions,
                    handler_source,
                    source_line,
                });
            } else {
                info.after_actions.push(AfterAction {
                    actions,
                    handler_source,
                    source_line,
                });
            }
        }
    }
    info.layout = declared.layout;
    info.action_layouts = declared.layouts;
    Ok(())
}

#[derive(Clone)]
struct Hook {
    before: bool,
    /// Empty: every action.
    actions: Vec<String>,
    handler_source: String,
    source_line: usize,
}

#[derive(Default)]
struct Declared {
    hooks: Vec<Hook>,
    layout: Option<String>,
    layouts: Vec<LayoutRule>,
    error: Option<String>,
}

impl Declared {
    fn expr(&mut self, source: &str, expr: &Expr) {
        let read = match &expr.kind {
            ExprKind::Assign { target, value } => match own_member(target) {
                Some("layout") => {
                    if let ExprKind::StringLiteral(name) = &value.kind {
                        self.layout = Some(name.clone());
                    }
                    Ok(())
                }
                Some(kind) => hook(source, kind, &[], Some(value), expr.span).map(|h| self.keep(h)),
                None => Ok(()),
            },
            ExprKind::Call { callee, arguments } => match own_member(callee) {
                Some("layout") => {
                    self.layouts.extend(layout_rule(arguments));
                    Ok(())
                }
                Some(kind) => {
                    let (names, handler) = match arguments.split_last() {
                        Some((Argument::Positional(e) | Argument::Block(e), names)) => {
                            (names, Some(e))
                        }
                        _ => (arguments.as_slice(), None),
                    };
                    hook(source, kind, names, handler, expr.span).map(|h| self.keep(h))
                }
                None => Ok(()),
            },
            _ => Ok(()),
        };
        if let Err(error) = read {
            self.error.get_or_insert(error);
        }
    }

    fn keep(&mut self, hook: Hook) {
        self.hooks.push(hook);
    }
}

/// `this.before_action`, `@layout`… : the name, when it configures a controller.
fn own_member(expr: &Expr) -> Option<&str> {
    let ExprKind::Member { object, name } = &expr.kind else {
        return None;
    };
    (matches!(object.kind, ExprKind::This)
        && matches!(name.as_str(), "before_action" | "after_action" | "layout"))
    .then_some(name)
}

fn hook(
    source: &str,
    kind: &str,
    names: &[Argument],
    handler: Option<&Expr>,
    span: Span,
) -> Result<Hook, String> {
    let refused = |why: &str| {
        Err(format!(
            "line {}: {why} — write `this.{kind} = fn(req) {{ … }}`, or \
             `this.{kind}(:show, :edit) = fn(req) {{ … }}` for some actions",
            span.line
        ))
    };
    let mut handler = handler;
    while let Some(Expr {
        kind: ExprKind::Grouping(inner),
        ..
    }) = handler
    {
        handler = Some(inner);
    }
    let Some(lambda) = handler else {
        return refused(&format!("this `{kind}` has no function"));
    };
    let ExprKind::Lambda { params, body, .. } = &lambda.kind else {
        return refused(&format!("the handler of this `{kind}` is not a function"));
    };
    let mut actions = Vec::new();
    for name in names {
        let Argument::Positional(name) = name else {
            return refused(&format!("`{kind}` takes action names"));
        };
        if !action_names(name, &mut actions) {
            return refused(&format!("`{kind}` takes action names, as symbols"));
        }
    }
    if actions.is_empty() && !names.is_empty() {
        return refused(&format!("this `{kind}` names no action"));
    }
    let slice = source.get(lambda.span.start_usize()..lambda.span.end_usize());
    let handler_source = slice.unwrap_or_default().to_string();
    let source_line = lambda.span.line_usize();
    // The hook runs from its text: it must be the function that was read.
    let built = super::registry::build_hook_function(&handler_source, source_line);
    if !built.is_ok_and(|f| f.params.len() == params.len() && f.body.len() == body.len().max(1)) {
        return refused(&format!("the handler of this `{kind}` cannot be read"));
    }
    Ok(Hook {
        before: kind == "before_action",
        actions,
        handler_source,
        source_line,
    })
}

/// The names in `:show`, `"show"` or `[:show, :edit]`; false for anything else.
fn action_names(expr: &Expr, out: &mut Vec<String>) -> bool {
    match &expr.kind {
        ExprKind::Symbol(name) | ExprKind::StringLiteral(name) => {
            out.push(name.clone());
            true
        }
        ExprKind::Array(names) => names.iter().all(|name| action_names(name, out)),
        _ => false,
    }
}

/// `this.layout("print", only: [:invoice])`. A call without a name is none.
fn layout_rule(arguments: &[Argument]) -> Option<LayoutRule> {
    let mut layout = None;
    let (mut only, mut except) = (Vec::new(), Vec::new());
    for argument in arguments {
        match argument {
            Argument::Positional(e) => {
                if let ExprKind::StringLiteral(name) = &e.kind {
                    layout = layout.or_else(|| Some(name.clone()));
                }
            }
            Argument::Named(named) => {
                match named.name.as_str() {
                    "only" => action_names(&named.value, &mut only),
                    "except" => action_names(&named.value, &mut except),
                    _ => true,
                };
            }
            Argument::Block(_) => {}
        }
    }
    Some(LayoutRule {
        layout: layout?,
        only,
        except,
    })
}

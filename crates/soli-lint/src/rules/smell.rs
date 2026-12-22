use std::collections::HashSet;

use crate::{LintDiagnostic, Severity};
use soli_syntax::ast::expr::{Expr, ExprKind};
use soli_syntax::ast::stmt::{ClassDecl, Parameter, Stmt, StmtKind};
use soli_syntax::ast::walk::walk_expr;
use soli_syntax::span::Span;

pub fn check_unreachable_code(stmts: &[Stmt], diagnostics: &mut Vec<LintDiagnostic>) {
    let mut found_return = false;
    for stmt in stmts {
        if found_return {
            diagnostics.push(LintDiagnostic {
                rule: "smell/unreachable-code",
                message: "unreachable code after return statement".to_string(),
                span: stmt.span,
                severity: Severity::Warning,
            });
            break; // Only report once per block
        }
        if matches!(stmt.kind, StmtKind::Return(_)) {
            found_return = true;
        }
    }
}

pub fn check_empty_catch(catch_block: &Stmt, diagnostics: &mut Vec<LintDiagnostic>) {
    if let StmtKind::Block(stmts) = &catch_block.kind {
        if stmts.is_empty() {
            diagnostics.push(LintDiagnostic {
                rule: "smell/empty-catch",
                message: "empty catch block".to_string(),
                span: catch_block.span,
                severity: Severity::Warning,
            });
        }
    }
}

/// `smell/duplicate-methods`: two methods of one class with the same name.
///
/// An instance method and a `static def` of the same name live in different
/// tables at runtime (`Post.kind_label` vs `post.kind_label`), so they are
/// keyed apart: only a second instance method, or a second static one, is a
/// duplicate.
pub fn check_duplicate_methods(class: &ClassDecl, diagnostics: &mut Vec<LintDiagnostic>) {
    let mut seen = HashSet::new();
    for method in &class.methods {
        if !seen.insert((&method.name, method.is_static)) {
            let kind = if method.is_static {
                "static method"
            } else {
                "method"
            };
            diagnostics.push(LintDiagnostic {
                rule: "smell/duplicate-methods",
                message: format!(
                    "duplicate {} '{}' in class '{}'",
                    kind, method.name, class.name
                ),
                span: method.span,
                severity: Severity::Warning,
            });
        }
    }
}

pub fn check_deep_nesting(depth: usize, span: Span, diagnostics: &mut Vec<LintDiagnostic>) {
    if depth > 4 {
        diagnostics.push(LintDiagnostic {
            rule: "smell/deep-nesting",
            message: format!("nesting depth {} exceeds maximum of 4", depth),
            span,
            severity: Severity::Warning,
        });
    }
}

/// What the bare names of an instance method can refer to, for
/// [`check_closure_cycle`].
#[derive(Debug, Clone, Default)]
pub struct InstanceScope {
    /// The instance methods the enclosing class declares.
    pub methods: HashSet<String>,
    /// Parameters and locals of the method, and of the lambdas around the
    /// code being linted.
    pub locals: HashSet<String>,
}

impl InstanceScope {
    pub fn declare(&mut self, params: &[Parameter], body: &[Stmt]) {
        self.locals.extend(params.iter().map(|p| p.name.clone()));
        super::scope::collect_assigned_in_stmts(body, &mut self.locals);
    }
}

/// `smell/closure-cycle`: a closure that captures `this`, stored on `this`
/// (`this.x = fn() { @y }`, `@x = |y| @log(y)`, `this.handlers["k"] = fn...`,
/// also inside an array or hash literal).
///
/// A closure keeps the variables it uses alive. When `this` is one of them and
/// the closure is stored on the instance, the two hold each other, and without
/// a cycle collector neither is ever freed — per call, in a long-lived server.
/// A closure that never uses `this` captures nothing of the instance and is
/// not reported.
///
/// The caller skips this check where `this` is the class rather than an
/// instance (`static { this.before_action = fn(req) {…} }`, a `static def`,
/// class-level statements): the class lives for the whole process, so a
/// closure it holds is a one-off, not a per-call leak.
pub fn check_closure_cycle(
    target: &Expr,
    value: &Expr,
    span: Span,
    scope: &InstanceScope,
    program_names: &HashSet<String>,
    diagnostics: &mut Vec<LintDiagnostic>,
) {
    if is_rooted_at_this(target) && holds_cyclic_closure(value, scope, program_names) {
        diagnostics.push(LintDiagnostic {
            rule: "smell/closure-cycle",
            message: "a closure stored on `this` uses `this`: the instance and the closure keep \
                      each other alive and are never freed; store a method name or pass the \
                      closure per call"
                .to_string(),
            span,
            severity: Severity::Warning,
        });
    }
}

fn holds_cyclic_closure(
    value: &Expr,
    scope: &InstanceScope,
    program_names: &HashSet<String>,
) -> bool {
    let holds = |e: &Expr| holds_cyclic_closure(e, scope, program_names);
    match &value.kind {
        ExprKind::Grouping(inner) => holds(inner),
        ExprKind::Array(items) => items.iter().any(holds),
        ExprKind::Hash(pairs) => pairs.iter().any(|(_, v)| holds(v)),
        ExprKind::Lambda { .. } => captures_this(value, scope, program_names),
        _ => false,
    }
}

/// Whether the VM gives `lambda` a reference to `this`: it names `this`
/// (`@x` included) or `super`, or a bare name in it is a method of the
/// instance (`log(x)` for `@log(x)`).
fn captures_this(lambda: &Expr, scope: &InstanceScope, program_names: &HashSet<String>) -> bool {
    let mut names_this = false;
    let mut read: HashSet<String> = HashSet::new();
    let mut called: HashSet<String> = HashSet::new();
    let mut bound = InstanceScope::default();
    walk_expr(lambda, &mut |_| {}, &mut |e| match &e.kind {
        ExprKind::This | ExprKind::Super => names_this = true,
        ExprKind::SdqlBlock { interpolations, .. } => {
            names_this |= interpolations
                .iter()
                .any(|part| part.expr.contains('@') || part.expr.contains("this"));
        }
        ExprKind::Variable(name) => {
            read.insert(name.clone());
        }
        ExprKind::Call { callee, .. } => {
            if let ExprKind::Variable(name) = &callee.kind {
                called.insert(name.clone());
            }
        }
        ExprKind::Lambda { params, body, .. } => bound.declare(params, body),
        _ => {}
    });
    let is_local = |name: &String| scope.locals.contains(name) || bound.locals.contains(name);
    let is_global = |name: &String| {
        program_names.contains(name)
            || super::scope::is_likely_global(name)
            || soli_types::hooks::is_runtime_global(name)
    };
    names_this
        || read
            .iter()
            .any(|name| scope.methods.contains(name) && !is_local(name))
        // `reads_undeclared_name` leaves call targets out: an inherited method.
        || called
            .iter()
            .any(|name| !is_local(name) && !is_global(name))
        || super::scope::reads_undeclared_name(lambda, &scope.locals, program_names)
}

fn is_rooted_at_this(expr: &Expr) -> bool {
    match &expr.kind {
        ExprKind::Member { object, .. }
        | ExprKind::SafeMember { object, .. }
        | ExprKind::Index { object, .. } => {
            matches!(object.kind, ExprKind::This) || is_rooted_at_this(object)
        }
        _ => false,
    }
}

#[cfg(test)]
mod closure_cycle_tests {
    use crate::Linter;
    use soli_syntax::lexer::Scanner;
    use soli_syntax::parser::Parser;

    fn lines(src: &str) -> Vec<u32> {
        let tokens = Scanner::new(src).scan_tokens().expect("lex");
        let program = Parser::new(tokens).parse().expect("parse");
        Linter::new(src)
            .lint(&program)
            .into_iter()
            .filter(|d| d.rule == "smell/closure-cycle")
            .map(|d| d.span.line)
            .collect()
    }

    fn count(src: &str) -> usize {
        lines(src).len()
    }

    #[test]
    fn a_closure_stored_on_this_is_flagged() {
        let src = r#"
class Counter {
    new() {
        this.on_tick = fn() { this.count = 1; };
        @formatter = |x| { x * @unit };
        this.handlers["k"] = (fn(y) @total + y);
    }
}
"#;
        assert_eq!(count(src), 3);
    }

    #[test]
    fn plain_values_and_local_closures_are_not_flagged() {
        let src = r#"
class Counter {
    new() {
        this.count = 0;
        let double = fn(x) { x * 2 };
        this.total = [1, 2].map(fn(x) { x * 2 });
    }
}
"#;
        assert_eq!(count(src), 0);
    }

    /// The documented controller hook syntax stores a closure on the class
    /// (`this` in `static { … }` is the class), which lives for the whole
    /// process: no cycle worth reporting. The instance method in the same
    /// class is still flagged.
    #[test]
    fn closures_stored_on_the_class_are_not_flagged() {
        let src = r#"
class PostsController < Controller
  static {
    this.layout = "application"
    this.before_action = fn(req) {
      nil
    }
    this.after_action = fn(req, response) {
      response
    }
  }

  static def configure
    this.hook = fn(x) { x }
  end

  def index(req)
    @handler = fn(x) { @layout }
  end
end
"#;
        assert_eq!(count(src), 1);
    }

    /// The VM captures the variables a closure uses, not its whole scope.
    #[test]
    fn a_closure_that_does_not_use_this_is_not_flagged() {
        let src = r#"
class Report
  new(rate)
    rows = [1, 2]
    @convert = fn(x) { x * rate }
    @all = |x| { rows.map { |r| r * x } }
    @say = fn(x) { print(x) }
    @lazy = [1].map { |x|
      @last = fn() { x }
      x
    }
  end
end
"#;
        assert_eq!(count(src), 0);
    }

    /// `ping(x)` is `@ping(x)` when nothing else has the name: declared here,
    /// private, or inherited.
    #[test]
    fn a_bare_call_to_a_method_uses_this() {
        let src = r#"
class Notifier < Base
  new(ping)
    @a = fn(x) { log(x) }
    @b = fn(x) { _deliver(x) }
    @c = fn(x) { inherited_method(x) }
    @d = fn(x) { super.log(x) }
    @e = fn(x) { ping(x) }
    @f = fn(log) { log(1) }
  end

  def log(x)
    x
  end

  def ping(x)
    x
  end

  def _deliver(x)
    x
  end
end
"#;
        assert_eq!(lines(src), [4, 5, 6, 7]);
    }

    #[test]
    fn a_closure_inside_a_stored_literal_is_flagged() {
        let src = r#"
class Notifier
  new()
    @list = [fn(x) { @log(x) }]
    @table = {"a": {"b": fn(x) { @log(x) }}, "c": 1}
    @plain = [fn(x) { x }]
  end
end
"#;
        assert_eq!(count(src), 2);
    }

    /// A lambda body inside a static block gets its `this` from whoever
    /// calls it (a hook runs per request), so the exemption stops there; a
    /// class nested after a static block starts again from instance code.
    #[test]
    fn the_class_level_exemption_does_not_leak_into_lambdas_or_nested_classes() {
        let src = r#"
class PostsController < Controller
  static {
    this.before_action = fn(req) {
      this.on_done = fn() { this }
      nil
    }
  }
end

class Widget
  new()
    @render = fn() { this }
  end
end
"#;
        assert_eq!(count(src), 2);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use soli_syntax::ast::expr::{Expr, ExprKind};
    use soli_syntax::ast::stmt::{MethodDecl, Visibility};

    fn span() -> Span {
        Span::new(0, 0, 1, 1)
    }

    #[test]
    fn test_unreachable_code_detected() {
        let stmts = vec![
            Stmt::new(StmtKind::Return(None), span(), None),
            Stmt::new(
                StmtKind::Expression(Expr::new(ExprKind::IntLiteral(1), span())),
                span(),
                None,
            ),
        ];
        let mut d = Vec::new();
        check_unreachable_code(&stmts, &mut d);
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].rule, "smell/unreachable-code");
    }

    #[test]
    fn test_no_unreachable_code() {
        let stmts = vec![
            Stmt::new(
                StmtKind::Expression(Expr::new(ExprKind::IntLiteral(1), span())),
                span(),
                None,
            ),
            Stmt::new(StmtKind::Return(None), span(), None),
        ];
        let mut d = Vec::new();
        check_unreachable_code(&stmts, &mut d);
        assert!(d.is_empty());
    }

    #[test]
    fn test_unreachable_reports_only_once() {
        let stmts = vec![
            Stmt::new(StmtKind::Return(None), span(), None),
            Stmt::new(
                StmtKind::Expression(Expr::new(ExprKind::IntLiteral(1), span())),
                span(),
                None,
            ),
            Stmt::new(
                StmtKind::Expression(Expr::new(ExprKind::IntLiteral(2), span())),
                span(),
                None,
            ),
        ];
        let mut d = Vec::new();
        check_unreachable_code(&stmts, &mut d);
        assert_eq!(d.len(), 1);
    }

    #[test]
    fn test_empty_catch_detected() {
        let catch = Stmt::new(StmtKind::Block(vec![]), span(), None);
        let mut d = Vec::new();
        check_empty_catch(&catch, &mut d);
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].rule, "smell/empty-catch");
    }

    #[test]
    fn test_non_empty_catch() {
        let catch = Stmt::new(
            StmtKind::Block(vec![Stmt::new(StmtKind::Return(None), span(), None)]),
            span(),
            None,
        );
        let mut d = Vec::new();
        check_empty_catch(&catch, &mut d);
        assert!(d.is_empty());
    }

    #[test]
    fn test_duplicate_methods_detected() {
        let class = ClassDecl {
            type_params: Vec::new(),
            name: "Foo".to_string(),
            superclass: None,
            interfaces: vec![],
            fields: vec![],
            methods: vec![
                MethodDecl {
                    type_params: Vec::new(),
                    visibility: Visibility::Public,
                    is_static: false,
                    name: "bar".to_string(),
                    params: vec![],
                    return_type: None,
                    body: Default::default(),
                    span: span(),
                },
                MethodDecl {
                    type_params: Vec::new(),
                    visibility: Visibility::Public,
                    is_static: false,
                    name: "bar".to_string(),
                    params: vec![],
                    return_type: None,
                    body: Default::default(),
                    span: Span::new(0, 0, 5, 1),
                },
            ],
            constructor: None,
            static_block: None,
            class_statements: vec![],
            nested_classes: vec![],
            is_module: false,
            is_struct: false,
            is_abstract: false,
            abstract_methods: Vec::new(),
            interface_type_args: Vec::new(),
            includes: vec![],
            extends: vec![],
            included_hooks: vec![],
            extended_hooks: vec![],
            concern_class_methods: vec![],
            invariants: Vec::new(),
            is_private: false,
            nested_interfaces: Vec::new(),
            is_interface: false,
            span: span(),
        };
        let mut d = Vec::new();
        check_duplicate_methods(&class, &mut d);
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].rule, "smell/duplicate-methods");
    }

    #[test]
    fn test_no_duplicate_methods() {
        let class = ClassDecl {
            type_params: Vec::new(),
            name: "Foo".to_string(),
            superclass: None,
            interfaces: vec![],
            fields: vec![],
            methods: vec![
                MethodDecl {
                    type_params: Vec::new(),
                    visibility: Visibility::Public,
                    is_static: false,
                    name: "bar".to_string(),
                    params: vec![],
                    return_type: None,
                    body: Default::default(),
                    span: span(),
                },
                MethodDecl {
                    type_params: Vec::new(),
                    visibility: Visibility::Public,
                    is_static: false,
                    name: "baz".to_string(),
                    params: vec![],
                    return_type: None,
                    body: Default::default(),
                    span: span(),
                },
            ],
            constructor: None,
            static_block: None,
            class_statements: vec![],
            nested_classes: vec![],
            is_module: false,
            is_struct: false,
            is_abstract: false,
            abstract_methods: Vec::new(),
            interface_type_args: Vec::new(),
            includes: vec![],
            extends: vec![],
            included_hooks: vec![],
            extended_hooks: vec![],
            concern_class_methods: vec![],
            invariants: Vec::new(),
            is_private: false,
            nested_interfaces: Vec::new(),
            is_interface: false,
            span: span(),
        };
        let mut d = Vec::new();
        check_duplicate_methods(&class, &mut d);
        assert!(d.is_empty());
    }

    #[test]
    fn test_deep_nesting_within_limit() {
        let mut d = Vec::new();
        check_deep_nesting(4, span(), &mut d);
        assert!(d.is_empty());
    }

    #[test]
    fn test_deep_nesting_exceeds_limit() {
        let mut d = Vec::new();
        check_deep_nesting(5, span(), &mut d);
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].rule, "smell/deep-nesting");
    }
}

#[cfg(test)]
mod duplicate_methods_tests {
    use crate::Linter;
    use soli_syntax::lexer::Scanner;
    use soli_syntax::parser::Parser;

    fn messages(src: &str) -> Vec<String> {
        let tokens = Scanner::new(src).scan_tokens().expect("lex");
        let program = Parser::new(tokens).parse().expect("parse");
        Linter::new(src)
            .lint(&program)
            .into_iter()
            .filter(|d| d.rule == "smell/duplicate-methods")
            .map(|d| d.message)
            .collect()
    }

    #[test]
    fn an_instance_method_and_a_static_def_of_one_name_are_distinct() {
        let src = "class Probe\n  def kind_label\n    \"x\"\n  end\n\n  static def kind_label(kind)\n    kind\n  end\nend\n";
        assert!(messages(src).is_empty(), "{:?}", messages(src));
    }

    #[test]
    fn two_instance_methods_of_one_name_are_flagged() {
        let src = "class Probe\n  def kind_label\n    \"x\"\n  end\n\n  def kind_label\n    \"y\"\n  end\nend\n";
        assert_eq!(
            messages(src),
            vec!["duplicate method 'kind_label' in class 'Probe'"]
        );
    }

    #[test]
    fn two_static_methods_of_one_name_are_flagged() {
        let src = "class Probe\n  static def kind_label\n    \"x\"\n  end\n\n  static def kind_label\n    \"y\"\n  end\nend\n";
        assert_eq!(
            messages(src),
            vec!["duplicate static method 'kind_label' in class 'Probe'"]
        );
    }
}

/// The domain classes `smell/impure-domain` holds to: no I/O in them.
const DOMAIN_BASES: &[&str] = &["ValueObject", "DomainEvent", "DomainError"];

/// What a domain class may not reach, by capability: a global it names, or
/// `Receiver.method` / `.method` it calls. One table, read by
/// [`check_impure_domain`].
fn capability_of(expr: &Expr) -> Option<(&'static str, String)> {
    const GLOBALS: &[(&str, &str)] = &[
        ("db", "db"),
        ("Solidb", "db"),
        ("HTTP", "http"),
        ("Mailer", "mail"),
        ("getenv", "env"),
        ("File", "fs"),
        ("KV", "kv"),
        ("Cache", "kv"),
        ("S3", "fs"),
        ("clock", "clock"),
        ("uuid_v4", "random"),
        ("broadcast", "broadcast"),
        ("adapter", "adapter"),
    ];
    const CALLS: &[(&str, &str, &str)] = &[
        ("DateTime", "now", "clock"),
        ("DateTime", "utc", "clock"),
        ("DateTime", "today", "clock"),
        ("Date", "today", "clock"),
        ("Crypto", "random_hex", "random"),
        ("Crypto", "random_token", "random"),
        ("Crypto", "random_bytes", "random"),
    ];
    // A query on a model (`Invoice.find(...)`): a capitalized receiver.
    const QUERIES: &[&str] = &[
        "find",
        "find_by",
        "first_by",
        "where",
        "all",
        "create",
        "find_or_create_by",
    ];
    const ANY_RECEIVER: &[(&str, &str)] = &[
        ("deliver_later", "mail"),
        ("deliver_now", "mail"),
        ("perform_later", "jobs"),
        ("perform_in", "jobs"),
        ("perform_at", "jobs"),
        ("enqueue", "jobs"),
    ];
    match &expr.kind {
        ExprKind::Variable(name) => GLOBALS
            .iter()
            .find(|(global, _)| global == name)
            .map(|(global, what)| (*what, global.to_string())),
        ExprKind::SdqlBlock { .. } => Some(("db", "@sdbql".to_string())),
        ExprKind::Member { object, name } | ExprKind::SafeMember { object, name } => {
            if let Some((_, what)) = ANY_RECEIVER.iter().find(|(m, _)| m == name) {
                return Some((*what, format!(".{name}")));
            }
            let ExprKind::Variable(receiver) = &object.kind else {
                return None;
            };
            if let Some((_, _, what)) = CALLS.iter().find(|(r, m, _)| r == receiver && m == name) {
                return Some((*what, format!("{receiver}.{name}")));
            }
            let is_class = receiver.starts_with(|c: char| c.is_ascii_uppercase())
                && !GLOBALS.iter().any(|(global, _)| global == receiver)
                && !["DateTime", "Date", "Crypto"].contains(&receiver.as_str());
            (is_class && QUERIES.contains(&name.as_str()))
                .then(|| ("db", format!("{receiver}.{name}")))
        }
        _ => None,
    }
}

/// `smell/impure-domain`: a `ValueObject`, `DomainEvent` or `DomainError`
/// subclass — or an `invariant` of any class — that reaches I/O: the
/// database, HTTP, mail, the environment, files, the clock, randomness, jobs,
/// broadcasts or an adapter. A domain object computes from what it is given;
/// it is tested without a database or a clock. The way out: pass the value in
/// (a time, an id), or go through a port.
pub fn check_impure_domain(class: &ClassDecl, diagnostics: &mut Vec<LintDiagnostic>) {
    let domain_base = class
        .superclass
        .as_deref()
        .filter(|base| DOMAIN_BASES.contains(base));
    let report = |owner: String, expr: &Expr, diagnostics: &mut Vec<LintDiagnostic>| {
        let Some((what, used)) = capability_of(expr) else {
            return;
        };
        diagnostics.push(LintDiagnostic {
            rule: "smell/impure-domain",
            message: format!(
                "{owner} uses `{used}` ({what}): domain code stays free of I/O — pass the value as a parameter, or go through a port"
            ),
            span: expr.span,
            severity: Severity::Warning,
        });
    };
    let walk = |owner: &str, stmts: &[Stmt], diagnostics: &mut Vec<LintDiagnostic>| {
        let mut found: Vec<Expr> = Vec::new();
        soli_syntax::ast::walk::walk_stmts(stmts, &mut |_| {}, &mut |expr| {
            if capability_of(expr).is_some() {
                found.push(expr.clone());
            }
        });
        for expr in &found {
            report(owner.to_string(), expr, diagnostics);
        }
    };
    for invariant in &class.invariants {
        walk(
            &format!("an invariant of `{}`", class.name),
            &invariant.body,
            diagnostics,
        );
    }
    let Some(base) = domain_base else {
        return;
    };
    let owner = format!("`{}` (a {base})", class.name);
    if let Some(constructor) = &class.constructor {
        walk(&owner, &constructor.body, diagnostics);
    }
    for method in &class.methods {
        walk(&owner, &method.body, diagnostics);
    }
    for field in &class.fields {
        if let Some(initializer) = &field.initializer {
            let mut found: Vec<Expr> = Vec::new();
            soli_syntax::ast::walk::walk_expr(initializer, &mut |_| {}, &mut |expr| {
                if capability_of(expr).is_some() {
                    found.push(expr.clone());
                }
            });
            for expr in &found {
                report(owner.clone(), expr, diagnostics);
            }
        }
    }
}

#[cfg(test)]
mod impure_domain_tests {
    use crate::Linter;
    use soli_syntax::lexer::Scanner;
    use soli_syntax::parser::Parser;

    fn messages(src: &str) -> Result<Vec<String>, String> {
        let tokens = Scanner::new(src).scan_tokens().map_err(|e| e.to_string())?;
        let program = Parser::new(tokens).parse().map_err(|e| e.to_string())?;
        Ok(Linter::new(src)
            .lint(&program)
            .into_iter()
            .filter(|d| d.rule == "smell/impure-domain")
            .map(|d| format!("{}: {}", d.span.line, d.message))
            .collect())
    }

    #[test]
    fn a_value_object_reaching_io_is_reported() -> Result<(), String> {
        let found = messages(
            r#"class Money < ValueObject
  amount: Int

  def converted(to)
    rate = HTTP.get("https://rates.example/" + to)
    Rate.find_by("code", to)
    @amount * rate
  end

  def stamped
    {"at": DateTime.now, "id": uuid_v4()}
  end
end
"#,
        )?;
        let lines: Vec<&str> = found
            .iter()
            .map(|m| m.split(':').next().unwrap_or(""))
            .collect();
        assert_eq!(lines, vec!["5", "6", "11", "11"], "{found:?}");
        assert!(
            found[0].contains("`Money` (a ValueObject) uses `HTTP` (http)"),
            "{found:?}"
        );
        assert!(found[2].contains("`DateTime.now` (clock)"), "{found:?}");
        Ok(())
    }

    #[test]
    fn pure_domain_code_and_other_classes_are_free() -> Result<(), String> {
        let found = messages(
            r#"class Money < ValueObject
  amount: Int

  def plus(other)
    Money.new(@amount + other.amount)
  end

  def at(time)
    DateTime.parse(time)
  end
end

class InvoicesController < Controller
  def index
    Invoice.all
  end
end
"#,
        )?;
        assert!(found.is_empty(), "{found:?}");
        Ok(())
    }
}

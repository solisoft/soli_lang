//! Ports the application asks an adapter for, and none is bound to (#1300).
//!
//! `adapter(Billing::PaymentGateway)` raises when no `adapt(...)` bound the
//! port, and it is called on the request path: the first customer to pay
//! would find out. This reads the application's files and the adapter files
//! of this environment (`app_loader::adapter_files`) before anything runs, so
//! `soli serve` refuses to boot with the port and the call named.
//!
//! A port is named as an interface is: `adapter(PaymentGateway)` written in
//! `module Billing` is `Billing::PaymentGateway` when the module declares
//! that interface (as the engines resolve it). A call whose argument is not
//! a declared interface — a variable, an interface of a library — is left to
//! the run time, which says what is wrong with it.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::ast::expr::{Argument, Expr, ExprKind};
use crate::ast::stmt::{ClassDecl, Program, Stmt, StmtKind};

/// A call to `adapter(Port)` with no `adapt(Port)` for this environment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unbound {
    pub port: String,
    pub file: PathBuf,
    pub line: u32,
}

impl Unbound {
    /// The explanation, with the call's place relative to `root`.
    pub fn message(&self, root: &Path) -> String {
        let place = self
            .file
            .strip_prefix(root)
            .unwrap_or(&self.file)
            .to_string_lossy()
            .replace('\\', "/");
        let env = match crate::platform::env::var("APP_ENV") {
            Ok(env) if !env.is_empty() => format!(" (or config/adapters/{env}.sl)"),
            _ => String::new(),
        };
        format!(
            "adapter({port}) ({place}:{line}) has no adapter: bind one in config/adapters.sl{env} — adapt({port}) {{ … }}",
            port = self.port,
            line = self.line,
        )
    }
}

/// The text of a name expression: `PaymentGateway`, `Billing::PaymentGateway`.
fn name_of(expr: &Expr) -> Option<String> {
    match &expr.kind {
        ExprKind::Variable(name) => Some(name.clone()),
        ExprKind::QualifiedName { qualifier, name } => {
            Some(format!("{}::{name}", name_of(qualifier)?))
        }
        _ => None,
    }
}

fn namespace_of(name: &str) -> &str {
    name.rsplit_once("::")
        .map_or("", |(namespace, _)| namespace)
}

/// The interface `name`, written in `namespace`, means — as
/// `value::resolve_interface_name` resolves it at run time.
fn resolve(namespace: &str, name: &str, interfaces: &HashSet<String>) -> String {
    let mut scope = namespace;
    while !scope.is_empty() {
        let candidate = format!("{scope}::{name}");
        if interfaces.contains(&candidate) {
            return candidate;
        }
        scope = namespace_of(scope);
    }
    name.to_string()
}

/// Every interface of `files`, by full name.
fn interfaces_of(files: &[(PathBuf, Program, bool)]) -> HashSet<String> {
    fn add(decl: &ClassDecl, qualified: &str, out: &mut HashSet<String>) {
        for interface in &decl.nested_interfaces {
            out.insert(format!("{qualified}::{}", interface.name));
        }
        for nested in &decl.nested_classes {
            add(nested, &format!("{qualified}::{}", nested.name), out);
        }
    }
    let mut out = HashSet::new();
    for (_, program, _) in files {
        for stmt in &program.statements {
            match &stmt.kind {
                StmtKind::Interface(decl) => {
                    out.insert(decl.name.clone());
                }
                StmtKind::Class(decl) => add(decl, &decl.name, &mut out),
                _ => {}
            }
        }
    }
    out
}

/// The `function(X)` calls in `stmts`, with the namespace each is written
/// in: `(X as written, namespace, line)`. A class's own members are read in
/// its namespace, its nested classes in theirs.
fn calls_of(stmts: &[Stmt], function: &str, namespace: &str, out: &mut Vec<(String, String, u32)>) {
    for stmt in stmts {
        if let StmtKind::Class(decl) = &stmt.kind {
            calls_in_class(decl, function, &qualify(namespace, &decl.name), out);
            continue;
        }
        let mut on_expr = |expr: &Expr| note_call(expr, function, namespace, out);
        crate::ast::walk::walk_stmt(stmt, &mut |_| {}, &mut on_expr);
    }
}

fn qualify(namespace: &str, name: &str) -> String {
    if namespace.is_empty() {
        name.to_string()
    } else {
        format!("{namespace}::{name}")
    }
}

fn calls_in_class(
    decl: &ClassDecl,
    function: &str,
    qualified: &str,
    out: &mut Vec<(String, String, u32)>,
) {
    // The class without its nested classes, which are read in their own
    // namespace below.
    let mut own = decl.clone();
    own.nested_classes.clear();
    let stmt = Stmt::new(StmtKind::class(own), decl.span, None);
    let mut on_expr = |expr: &Expr| note_call(expr, function, qualified, out);
    crate::ast::walk::walk_stmt(&stmt, &mut |_| {}, &mut on_expr);
    for nested in &decl.nested_classes {
        calls_in_class(nested, function, &qualify(qualified, &nested.name), out);
    }
}

fn note_call(expr: &Expr, function: &str, namespace: &str, out: &mut Vec<(String, String, u32)>) {
    let ExprKind::Call { callee, arguments } = &expr.kind else {
        return;
    };
    if !matches!(&callee.kind, ExprKind::Variable(name) if name == function) {
        return;
    }
    if let Some(Argument::Positional(port)) = arguments.first() {
        if let Some(name) = name_of(port) {
            out.push((name, namespace.to_string(), expr.span.line));
        }
    }
}

/// Every `adapter(Port)` of `application` whose port is a declared interface
/// that no `adapt(Port)` of `adapter_files` binds, in file order.
pub fn find(
    application: &[(PathBuf, Program, bool)],
    adapter_files: &[(PathBuf, Program, bool)],
) -> Vec<Unbound> {
    let interfaces = interfaces_of(application);
    let mut bound = HashSet::new();
    for (_, program, _) in adapter_files {
        let mut found = Vec::new();
        calls_of(&program.statements, "adapt", "", &mut found);
        for (name, namespace, _) in found {
            bound.insert(resolve(&namespace, &name, &interfaces));
        }
    }
    let mut out = Vec::new();
    for (file, program, _) in application.iter().chain(adapter_files) {
        let mut found = Vec::new();
        calls_of(&program.statements, "adapter", "", &mut found);
        for (name, namespace, line) in found {
            let port = resolve(&namespace, &name, &interfaces);
            if interfaces.contains(&port) && !bound.contains(&port) {
                out.push(Unbound {
                    port,
                    file: file.clone(),
                    line,
                });
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(source: &str, file: &str) -> Result<(PathBuf, Program, bool), String> {
        let tokens = crate::lexer::Scanner::new(source)
            .scan_tokens()
            .map_err(|e| e.to_string())?;
        let program = crate::parser::Parser::new(tokens)
            .parse()
            .map_err(|e| e.to_string())?;
        Ok((PathBuf::from(file), program, false))
    }

    const PORT: &str = "module Billing\n  interface PaymentGateway\n    def charge(cents: Int) -> String\n  end\n\n  class PayInvoice\n    static def call\n      adapter(PaymentGateway).charge(1)\n    end\n  end\nend\n";

    #[test]
    fn a_port_asked_for_and_never_bound_is_named_with_its_call() -> Result<(), String> {
        let application = vec![parsed(PORT, "app/services/billing.sl")?];
        let found = find(&application, &[]);
        assert_eq!(
            found,
            vec![Unbound {
                port: "Billing::PaymentGateway".to_string(),
                file: PathBuf::from("app/services/billing.sl"),
                line: 8,
            }]
        );
        Ok(())
    }

    #[test]
    fn a_port_bound_in_full_is_not_reported() -> Result<(), String> {
        let application = vec![parsed(PORT, "app/services/billing.sl")?];
        let adapters = vec![parsed(
            "adapt(Billing::PaymentGateway) do\n  Billing::Fake.new\nend\n",
            "config/adapters.sl",
        )?];
        assert!(find(&application, &adapters).is_empty());
        Ok(())
    }

    #[test]
    fn a_name_that_is_no_declared_interface_is_left_to_the_run_time() -> Result<(), String> {
        let application = vec![parsed(
            "class Mailer\n  def deliver\n    adapter(@port)\n    adapter(Library::Port)\n  end\nend\n",
            "app/services/mailer.sl",
        )?];
        assert!(find(&application, &[]).is_empty());
        Ok(())
    }
}

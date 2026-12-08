//! Slice coupling: a feature slice does not reach into another slice (#1299).
//!
//! A slice is a folder `app/features/<context>/<slice>/` (`billing/pay_invoice`).
//! What a slice declares — its use case, controller or `Action`, local
//! services — is its own: another slice that names one of those classes is
//! coupled to it, and the two can no longer change apart. What slices share
//! lives outside them: the models, value objects, events and services of the
//! application or of the context (a file right in `app/features/billing/`).
//!
//! Opt-in, like `[contexts]`: without a `[slices]` table in `soli.toml`
//! nothing is checked. The table lists the exceptions, slice → the slices it
//! may use:
//!
//! ```toml
//! [slices]
//! "billing/refund" = ["billing/pay_invoice"]
//! ```
//!
//! A use is a name of the slice's code (`Billing::PayInvoiceUseCase`, or
//! `PayInvoiceUseCase` inside `module Billing`) or a string naming the class
//! (`class_name:`). `soli lint` reports each one as `smell/slice-coupling`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::ast::expr::ExprKind;
use crate::ast::stmt::{ClassDecl, Program, StmtKind};

pub use crate::serve::context_map::Crossing;

/// Slice → the slices it may use.
type Exceptions = HashMap<String, HashSet<String>>;

/// `[slices]` of `root/soli.toml`; `None` when the file or the table is absent.
fn read_exceptions(root: &Path) -> Option<Result<Exceptions, String>> {
    let text = crate::platform::fs::read(root.join("soli.toml")).ok()?;
    let parsed: toml::Value = match String::from_utf8_lossy(&text).parse() {
        Ok(value) => value,
        Err(e) => return Some(Err(format!("soli.toml does not parse: {e}"))),
    };
    let table = parsed.get("slices")?.as_table()?;
    let mut out = HashMap::new();
    for (slice, uses) in table {
        let list = uses.as_array().and_then(|list| {
            list.iter()
                .map(|entry| entry.as_str().map(str::to_string))
                .collect::<Option<HashSet<String>>>()
        });
        let Some(list) = list else {
            return Some(Err(format!(
                "soli.toml [slices] \"{slice}\" must be a list of slices, like [\"billing/pay_invoice\"]"
            )));
        };
        out.insert(slice.clone(), list);
    }
    Some(Ok(out))
}

/// The slice of a file of `app/features/`: `billing/pay_invoice` for
/// `app/features/billing/pay_invoice/…`; `None` for a file of a context
/// (`app/features/billing/rules.sl`) or right in `app/features/`.
fn slice_of(features: &Path, path: &Path) -> Option<String> {
    let relative = path.strip_prefix(features).ok()?;
    let parts: Vec<&str> = relative
        .components()
        .filter_map(|c| c.as_os_str().to_str())
        .collect();
    (parts.len() >= 3).then(|| format!("{}/{}", parts[0], parts[1]))
}

/// The top-level module of a statement, if it is one.
fn module_of(kind: &StmtKind) -> Option<&ClassDecl> {
    match kind {
        StmtKind::Class(decl) if decl.is_module => Some(decl),
        StmtKind::Export(inner) => module_of(&inner.kind),
        _ => None,
    }
}

/// Every use of another slice's classes in `app/features/` of the
/// application at `root`; empty without a `[slices]` table.
pub fn find_in_app(root: &Path) -> Vec<Crossing> {
    let exceptions = match read_exceptions(root) {
        None => return Vec::new(),
        Some(Err(message)) => {
            return vec![Crossing {
                file: root.join("soli.toml"),
                line: 1,
                message,
            }]
        }
        Some(Ok(exceptions)) => exceptions,
    };
    let files = crate::serve::global_names::parsed_under(root, &["app/features"]);
    find_in_files(&exceptions, &files, &root.join("app").join("features"))
}

fn find_in_files(
    exceptions: &Exceptions,
    files: &[(PathBuf, Program, bool)],
    features: &Path,
) -> Vec<Crossing> {
    // Qualified class name → the slice declaring it.
    let mut owner: HashMap<String, String> = HashMap::new();
    fn add(decl: &ClassDecl, qualified: String, slice: &str, owner: &mut HashMap<String, String>) {
        for nested in &decl.nested_classes {
            add(
                nested,
                format!("{qualified}::{}", nested.name),
                slice,
                owner,
            );
        }
        // A module only groups: `Billing` is not the slice's own.
        if !decl.is_module {
            owner.entry(qualified).or_insert_with(|| slice.to_string());
        }
    }
    for (path, program, _) in files {
        let Some(slice) = slice_of(features, path) else {
            continue;
        };
        for stmt in &program.statements {
            let mut kind = &stmt.kind;
            while let StmtKind::Export(inner) = kind {
                kind = &inner.kind;
            }
            if let StmtKind::Class(decl) = kind {
                add(decl, decl.name.clone(), &slice, &mut owner);
            }
        }
    }

    let mut found = Vec::new();
    for (path, program, _) in files {
        let Some(slice) = slice_of(features, path) else {
            continue;
        };
        let allowed = exceptions.get(&slice);
        let mut reported: HashSet<(u32, String)> = HashSet::new();
        for stmt in &program.statements {
            let module = module_of(&stmt.kind).map(|decl| decl.name.clone());
            let mut uses: Vec<(u32, String)> = Vec::new();
            crate::ast::walk::walk_stmt(stmt, &mut |_| {}, &mut |expr| match &expr.kind {
                ExprKind::Variable(name) => uses.push((expr.span.line, name.clone())),
                ExprKind::QualifiedName { qualifier, name } => {
                    if let ExprKind::Variable(root) = &qualifier.kind {
                        uses.push((expr.span.line, format!("{root}::{name}")));
                    }
                }
                ExprKind::StringLiteral(text) if text.contains("::") => {
                    uses.push((expr.span.line, text.clone()));
                }
                _ => {}
            });
            for (line, used) in uses {
                // `PayInvoiceUseCase` inside `module Billing` is
                // `Billing::PayInvoiceUseCase` first.
                let resolved = module
                    .as_ref()
                    .map(|m| format!("{m}::{used}"))
                    .filter(|q| owner.contains_key(q))
                    .unwrap_or(used);
                let Some(other) = owner.get(&resolved) else {
                    continue;
                };
                if *other == slice || allowed.is_some_and(|a| a.contains(other)) {
                    continue;
                }
                if reported.insert((line, resolved.clone())) {
                    found.push(Crossing {
                        file: path.clone(),
                        line,
                        message: format!(
                            "slice `{slice}` uses `{resolved}`, which slice `{other}` declares — \
                             move it into the context (app/features/{context}/ or app/models) or publish an event; \
                             or allow it in soli.toml [slices]: \"{slice}\" = [\"{other}\"]",
                            context = other.split('/').next().unwrap_or(other.as_str()),
                        ),
                    });
                }
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(sources: &[(&str, &str)]) -> Result<Vec<(PathBuf, Program, bool)>, String> {
        sources
            .iter()
            .map(|(path, source)| {
                let tokens = crate::lexer::Scanner::new(source)
                    .scan_tokens()
                    .map_err(|e| e.to_string())?;
                let program = crate::parser::Parser::new(tokens)
                    .parse()
                    .map_err(|e| e.to_string())?;
                Ok((PathBuf::from(path), program, false))
            })
            .collect()
    }

    const PAY: (&str, &str) = (
        "app/features/billing/pay_invoice/pay_invoice_use_case.sl",
        "module Billing\n  class PayInvoiceUseCase\n    static def call(id)\n      id\n    end\n  end\nend\n",
    );
    const RULES: (&str, &str) = (
        "app/features/billing/rules.sl",
        "module Billing\n  class Rules\n  end\nend\n",
    );

    fn messages(found: &[Crossing]) -> Vec<String> {
        found
            .iter()
            .map(|c| format!("{}:{} {}", c.file.display(), c.line, c.message))
            .collect()
    }

    #[test]
    fn a_slice_naming_another_slices_class_is_reported() -> Result<(), String> {
        let refund = (
            "app/features/billing/refund/refund.sl",
            "module Billing\n  class Refund < Action\n    post \"/refunds\"\n\n    def call(req)\n      PayInvoiceUseCase.call(1)\n      Billing::PayInvoiceUseCase.call(2)\n      Rules.new\n      {\"class_name\": \"Billing::PayInvoiceUseCase\"}\n    end\n  end\nend\n",
        );
        let found = find_in_files(
            &HashMap::new(),
            &files(&[PAY, RULES, refund])?,
            Path::new("app/features"),
        );
        let lines: Vec<u32> = found.iter().map(|c| c.line).collect();
        assert_eq!(lines, vec![6, 7, 9], "{:?}", messages(&found));
        assert!(
            found[0].message.starts_with(
                "slice `billing/refund` uses `Billing::PayInvoiceUseCase`, which slice `billing/pay_invoice` declares"
            ),
            "{:?}",
            messages(&found)
        );
        Ok(())
    }

    #[test]
    fn an_exception_and_the_slice_itself_are_free() -> Result<(), String> {
        let refund = (
            "app/features/billing/refund/refund.sl",
            "module Billing\n  class Refund\n    def go\n      PayInvoiceUseCase.call(1)\n    end\n  end\nend\n",
        );
        let own = (
            "app/features/billing/pay_invoice/pay_invoice.sl",
            "module Billing\n  class PayInvoice < Action\n    post \"/pay\"\n\n    def call(req)\n      PayInvoiceUseCase.call(1)\n    end\n  end\nend\n",
        );
        let exceptions: Exceptions = HashMap::from([(
            "billing/refund".to_string(),
            HashSet::from(["billing/pay_invoice".to_string()]),
        )]);
        let found = find_in_files(
            &exceptions,
            &files(&[PAY, refund, own])?,
            Path::new("app/features"),
        );
        assert!(found.is_empty(), "{:?}", messages(&found));
        Ok(())
    }

    #[test]
    fn without_the_table_nothing_is_checked() -> Result<(), String> {
        let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
        let write = |rel: &str, text: &str| -> Result<(), String> {
            let path = dir.path().join(rel);
            std::fs::create_dir_all(path.parent().ok_or("no parent")?)
                .map_err(|e| e.to_string())?;
            std::fs::write(path, text).map_err(|e| e.to_string())
        };
        write(PAY.0, PAY.1)?;
        write(
            "app/features/billing/refund/refund.sl",
            "module Billing\n  class Refund\n    def go\n      PayInvoiceUseCase.call(1)\n    end\n  end\nend\n",
        )?;
        write("soli.toml", "[app]\nname = \"x\"\n")?;
        assert!(find_in_app(dir.path()).is_empty());
        write("soli.toml", "[slices]\n")?;
        assert_eq!(find_in_app(dir.path()).len(), 1);
        write(
            "soli.toml",
            "[slices]\n\"billing/refund\" = \"billing/pay_invoice\"\n",
        )?;
        let found = find_in_app(dir.path());
        assert!(
            found.len() == 1 && found[0].message.contains("must be a list"),
            "{:?}",
            messages(&found)
        );
        Ok(())
    }
}

//! `security/tenant-scope`: row-level multi-tenancy, checked before run time.
//!
//! A model that declares `tenant_owned("customer_id")` (in its class body, or
//! through a concern whose `included do … end` block declares it) refuses at
//! run time any query without an equality on that field. Two mistakes are
//! visible in the source, and this rule reports them:
//!
//! 1. `across_tenants(…)` / `Model.across_tenants(…)` with no reason, or a
//!    blank one: the escape hatch exists to say *why* a query crosses tenants.
//! 2. On a tenant-owned model, a query chain that starts with `Model.find(…)`,
//!    `Model.all`, `Model.count`, `Model.find_by("other_field", …)` or
//!    `Model.where({…})` / `Model.where("…")` whose literal never names the
//!    tenant field, and that nothing later in the chain scopes. A chain is
//!    scoped by `across_tenants(…)`, `find_in(…)`, a `where` / `find_by` on the
//!    tenant field, or any method the rule does not know (a scope such as
//!    `for_customer(id)`, an app method): only a chain made of known
//!    query-builder methods is judged. A non-literal argument
//!    (`where(conditions)`) is given the benefit of the doubt.
//!
//! Part 2 needs to know which models are tenant-owned. When the linted file
//! sits in an application (an `app/` ancestor), `app/models/**/*.sl` is read
//! for the declarations, concerns included; the file's own declarations always
//! count. It is skipped in spec files, and inside the block of
//! `across_tenants("reason") do … end`.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use crate::{LintDiagnostic, Severity};
use soli_syntax::ast::expr::{Argument, Expr, ExprKind};
use soli_syntax::ast::stmt::{ClassDecl, Program, Stmt, StmtKind};
use soli_syntax::span::Span;

const RULE: &str = "security/tenant-scope";

/// Where the models and their concerns live, under the application root.
const MODEL_DIR: &str = "app/models";

/// The tenant-ownership facts one file declares, before includes and
/// superclasses are resolved.
#[derive(Debug, Default, Clone)]
pub struct TenantFacts {
    /// `module M` whose `included do … end` declares `tenant_owned(field)`.
    modules: HashMap<String, String>,
    classes: HashMap<String, ClassFacts>,
}

#[derive(Debug, Default, Clone)]
struct ClassFacts {
    field: Option<String>,
    includes: Vec<String>,
    superclass: Option<String>,
}

impl TenantFacts {
    /// Record what `statements` declare. A later declaration of a name
    /// replaces an earlier one, as the later-loaded file does at run time.
    pub fn collect(&mut self, statements: &[Stmt]) {
        for stmt in statements {
            match &stmt.kind {
                StmtKind::Class(decl) => self.collect_class(decl),
                StmtKind::Export(inner) => self.collect(std::slice::from_ref(&**inner)),
                _ => {}
            }
        }
    }

    fn collect_class(&mut self, decl: &ClassDecl) {
        if decl.is_module {
            if let Some(field) = decl.included_hooks.iter().find_map(|h| tenant_field(h)) {
                self.modules.insert(decl.name.clone(), field);
            }
        } else {
            let field = tenant_field(&decl.class_statements)
                .or_else(|| decl.static_block.as_deref().and_then(tenant_field));
            self.classes.insert(
                decl.name.clone(),
                ClassFacts {
                    field,
                    includes: decl.includes.clone(),
                    superclass: decl.superclass.clone(),
                },
            );
        }
        for nested in &decl.nested_classes {
            self.collect_class(nested);
        }
    }

    /// Add what another file declared; its names replace these.
    fn merge(&mut self, other: &TenantFacts) {
        self.modules
            .extend(other.modules.iter().map(|(k, v)| (k.clone(), v.clone())));
        self.classes
            .extend(other.classes.iter().map(|(k, v)| (k.clone(), v.clone())));
    }

    /// Every tenant-owned class, with its tenant field.
    pub fn resolve(&self) -> HashMap<String, String> {
        self.classes
            .keys()
            .filter_map(|name| {
                self.field_of(name, &mut HashSet::new())
                    .map(|field| (name.clone(), field))
            })
            .collect()
    }

    fn field_of(&self, class: &str, seen: &mut HashSet<String>) -> Option<String> {
        if !seen.insert(class.to_string()) {
            return None;
        }
        let facts = self.classes.get(class)?;
        if let Some(field) = &facts.field {
            return Some(field.clone());
        }
        if let Some(field) = facts
            .includes
            .iter()
            .find_map(|module| self.modules.get(module))
        {
            return Some(field.clone());
        }
        let parent = facts.superclass.as_deref()?;
        self.field_of(parent, seen)
    }
}

/// The field of a `tenant_owned("field")` / `tenant_owned(:field)` among
/// `statements`.
fn tenant_field(statements: &[Stmt]) -> Option<String> {
    statements.iter().find_map(|stmt| {
        let StmtKind::Expression(expr) = &stmt.kind else {
            return None;
        };
        let ExprKind::Call { callee, arguments } = &expr.kind else {
            return None;
        };
        if !matches!(&callee.kind, ExprKind::Variable(name) if name == "tenant_owned") {
            return None;
        }
        first_positional(arguments).and_then(literal_name)
    })
}

/// The tenant-owned models visible from `file_path`: those declared under
/// `app/models` of `root` (the file itself left out, its declarations come
/// from `program`), resolved together with the ones `program` declares.
pub fn tenant_models(
    program: &Program,
    root: Option<&Path>,
    file_path: Option<&Path>,
) -> HashMap<String, String> {
    let mut facts = TenantFacts::default();
    if let Some(root) = root {
        for path in crate::app_layout::files_with_extension(&root.join(MODEL_DIR), "sl") {
            if file_path.is_some_and(|file| same_file(file, &path)) {
                continue;
            }
            if let Some(file_facts) = file_facts(&path) {
                facts.merge(&file_facts);
            }
        }
    }
    facts.collect(&program.statements);
    facts.resolve()
}

/// A model file's facts, with the modification time they were read at.
type CachedFacts = (Option<std::time::SystemTime>, std::rc::Rc<TenantFacts>);

thread_local! {
    /// What each model file declares, by path and modification time: `soli
    /// lint` checks every file of an app against the same `app/models`, which
    /// is parsed once per run rather than once per linted file.
    static FILE_FACTS: std::cell::RefCell<HashMap<std::path::PathBuf, CachedFacts>> =
        std::cell::RefCell::new(HashMap::new());
}

/// The facts `path` declares; `None` when it cannot be read or parsed.
fn file_facts(path: &Path) -> Option<std::rc::Rc<TenantFacts>> {
    let modified = std::fs::metadata(path).and_then(|m| m.modified()).ok();
    if let Some(cached) = FILE_FACTS.with(|cache| {
        cache
            .borrow()
            .get(path)
            .filter(|(at, _)| modified.is_some() && *at == modified)
            .map(|(_, facts)| facts.clone())
    }) {
        return Some(cached);
    }
    let source = std::fs::read_to_string(path).ok()?;
    let mut facts = TenantFacts::default();
    // A file that never names `tenant_owned` still says what it includes and
    // extends, which a declaring concern or parent needs: parse it all.
    let tokens = soli_syntax::lexer::Scanner::new(&source)
        .scan_tokens()
        .ok()?;
    let parsed = soli_syntax::parser::Parser::new(tokens).parse().ok()?;
    facts.collect(&parsed.statements);
    let facts = std::rc::Rc::new(facts);
    FILE_FACTS.with(|cache| {
        cache
            .borrow_mut()
            .insert(path.to_path_buf(), (modified, facts.clone()))
    });
    Some(facts)
}

fn same_file(a: &Path, b: &Path) -> bool {
    a == b
        || match (a.canonicalize(), b.canonicalize()) {
            (Ok(a), Ok(b)) => a == b,
            _ => false,
        }
}

/// Run both parts of the rule over `program`. `models` maps each tenant-owned
/// model to its tenant field; `test_file` turns part 2 off.
pub fn check_tenant_scope(
    program: &Program,
    models: &HashMap<String, String>,
    test_file: bool,
    diagnostics: &mut Vec<LintDiagnostic>,
) {
    let mut checker = Checker {
        models,
        check_queries: !test_file && !models.is_empty(),
        handled: HashSet::new(),
        exempt: Vec::new(),
        diagnostics,
    };
    soli_syntax::ast::walk::walk_program(program, &mut |_| {}, &mut |expr| checker.visit(expr));
}

struct Checker<'a> {
    models: &'a HashMap<String, String>,
    check_queries: bool,
    /// The nodes of a chain already judged from its outermost link (by
    /// address: the tree is borrowed for the whole walk).
    handled: HashSet<usize>,
    /// Byte ranges of `across_tenants(…) do … end` blocks.
    exempt: Vec<(u32, u32)>,
    diagnostics: &'a mut Vec<LintDiagnostic>,
}

/// One `.name` or `.name(args)` of a method chain.
struct Link<'a> {
    name: &'a str,
    arguments: Option<&'a [Argument]>,
    span: Span,
}

fn address(expr: &Expr) -> usize {
    expr as *const Expr as usize
}

impl Checker<'_> {
    fn visit(&mut self, expr: &Expr) {
        if !matches!(
            expr.kind,
            ExprKind::Call { .. } | ExprKind::Member { .. } | ExprKind::SafeMember { .. }
        ) || self.handled.contains(&address(expr))
        {
            return;
        }

        // Walk down the chain from its outermost link (the walk visits
        // parents first), marking every node of its spine as judged.
        let mut links = Vec::new();
        let mut node = expr;
        loop {
            self.handled.insert(address(node));
            match &node.kind {
                ExprKind::Call { callee, arguments } => match &callee.kind {
                    ExprKind::Member { object, name } | ExprKind::SafeMember { object, name } => {
                        self.handled.insert(address(callee));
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
        let root = node;

        // Part 1: a reason for every `across_tenants`.
        if let ExprKind::Call { callee, arguments } = &root.kind {
            if matches!(&callee.kind, ExprKind::Variable(name) if name == "across_tenants") {
                self.check_reason(Some(arguments), root.span);
            }
        }
        for link in links.iter().filter(|l| l.name == "across_tenants") {
            self.check_reason(link.arguments, link.span);
        }

        // Part 2: queries on a tenant-owned model.
        if !self.check_queries || self.is_exempt(root.span) {
            return;
        }
        let ExprKind::Variable(model) = &root.kind else {
            return;
        };
        let Some(field) = self.models.get(model) else {
            return;
        };
        let Some((first, rest)) = links.split_first() else {
            return;
        };
        if !unscoped_start(first, field) || rest.iter().any(|link| scopes(link, field)) {
            return;
        }
        let call = match first.arguments {
            Some(_) => format!("{model}.{}(…)", first.name),
            None => format!("{model}.{}", first.name),
        };
        self.diagnostics.push(LintDiagnostic {
            rule: RULE,
            message: format!(
                "`{model}` is tenant-owned (`{field}`) and `{call}` has no `{field}` equality, \
                 so it raises at run time: use `{model}.find_in({field}, key)`, scope it \
                 (`where({{\"{field}\": …}})` or a scope), or say why it crosses tenants with \
                 `{model}.across_tenants(\"reason\")`"
            ),
            span: first.span,
            severity: Severity::Warning,
        });
    }

    /// Flag a missing or blank reason; remember the block it guards.
    fn check_reason(&mut self, arguments: Option<&[Argument]>, span: Span) {
        let arguments = arguments.unwrap_or_default();
        for argument in arguments {
            let block = match argument {
                Argument::Block(block) | Argument::Positional(block) => block,
                Argument::Named(_) => continue,
            };
            if matches!(block.kind, ExprKind::Lambda { .. } | ExprKind::Block(_)) {
                self.exempt.push((block.span.start, block.span.end));
            }
        }
        let blank = match first_positional(arguments).map(|e| &e.kind) {
            None | Some(ExprKind::Null) => true,
            Some(ExprKind::Lambda { .. }) => true,
            Some(ExprKind::StringLiteral(reason)) => reason.trim().is_empty(),
            Some(_) => false,
        };
        if blank {
            self.diagnostics.push(LintDiagnostic {
                rule: RULE,
                message: "`across_tenants` needs a reason: give the reason this query crosses \
                          tenants, e.g. `across_tenants(\"nightly billing export\")`"
                    .to_string(),
                span,
                severity: Severity::Warning,
            });
        }
    }

    fn is_exempt(&self, span: Span) -> bool {
        self.exempt
            .iter()
            .any(|&(start, end)| span.start >= start && span.start < end)
    }
}

/// The first link of a chain on a tenant-owned model reads rows without an
/// equality on `field`.
fn unscoped_start(link: &Link, field: &str) -> bool {
    match link.name {
        "find" | "all" | "count" => true,
        "where" | "find_by" | "first_by" => {
            matches!(condition_names_field(link, field), Some(false))
        }
        _ => false,
    }
}

/// A later link of the chain may put the tenant equality in (or opts out):
/// anything but a known query-builder method, or a `where` / `find_by` that
/// names the field (or whose condition the linter cannot read).
fn scopes(link: &Link, field: &str) -> bool {
    match link.name {
        "where" | "find_by" | "first_by" => condition_names_field(link, field) != Some(false),
        name => !QUERY_BUILDER_METHODS.contains(&name),
    }
}

/// Query-builder methods that never add a condition on a field.
const QUERY_BUILDER_METHODS: &[&str] = &[
    "all", "count", "find", "first", "last", "order", "order_by", "limit", "offset", "skip",
    "pluck", "select", "includes", "preload", "sum", "min", "max", "avg", "average", "exists",
    "to_a", "each", "map", "distinct", "group_by", "to_query",
];

/// Whether the literal condition of a `where` / `find_by` names `field`:
/// `None` when it is not a literal the linter can read.
fn condition_names_field(link: &Link, field: &str) -> Option<bool> {
    let first = first_positional(link.arguments?)?;
    match &first.kind {
        ExprKind::Hash(pairs) => {
            let mut keys = Vec::new();
            for (key, _) in pairs {
                keys.push(literal_name(key)?);
            }
            Some(keys.iter().any(|key| key == field))
        }
        ExprKind::StringLiteral(text) => Some(text.contains(field)),
        ExprKind::Symbol(name) => Some(name == field),
        _ => None,
    }
}

fn first_positional(arguments: &[Argument]) -> Option<&Expr> {
    arguments.iter().find_map(|argument| match argument {
        Argument::Positional(expr) => Some(expr),
        _ => None,
    })
}

fn literal_name(expr: &Expr) -> Option<String> {
    match &expr.kind {
        ExprKind::StringLiteral(name) | ExprKind::Symbol(name) => {
            Some(name.trim_start_matches(':').to_string())
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use crate::Linter;
    use soli_syntax::lexer::Scanner;
    use soli_syntax::parser::Parser;
    use std::path::Path;

    const CONCERN: &str = r#"module TenantOwned
  included do
    tenant_owned("customer_id")
    validates("customer_id", {"presence": true})
    scope("for_customer", fn(customer_id) { this.where({"customer_id": customer_id}) })
  end
end

class Action < Model
  include TenantOwned
end
"#;

    fn lint_at(src: &str, path: Option<&str>) -> Result<Vec<(u32, String)>, String> {
        let tokens = Scanner::new(src).scan_tokens().map_err(|e| e.to_string())?;
        let program = Parser::new(tokens).parse().map_err(|e| e.to_string())?;
        let linter = Linter::new(src);
        let linter = match path {
            Some(path) => linter.with_file_path(path),
            None => linter,
        };
        Ok(linter
            .lint(&program)
            .into_iter()
            .filter(|d| d.rule == "security/tenant-scope")
            .map(|d| (d.span.line, d.message))
            .collect())
    }

    /// The lines flagged in `body`, linted after the concern and the model.
    fn flagged_lines(body: &str) -> Result<Vec<u32>, String> {
        let offset = CONCERN.lines().count() as u32;
        Ok(lint_at(&format!("{CONCERN}{body}"), None)?
            .into_iter()
            .map(|(line, _)| line.saturating_sub(offset))
            .collect())
    }

    #[test]
    fn a_missing_or_blank_reason_is_flagged() -> Result<(), String> {
        let src = "Action.across_tenants.find(k)\nAction.across_tenants(\"\").find(k)\n\
                   across_tenants(\"   \") do\n  1\nend\nacross_tenants(nil) do\n  1\nend\n\
                   across_tenants() do\n  1\nend\n";
        let found = lint_at(src, None)?;
        let lines: Vec<u32> = found.iter().map(|(line, _)| *line).collect();
        assert_eq!(lines, [1, 2, 3, 6, 9], "{found:?}");
        assert!(found[0].1.contains("give the reason"), "{found:?}");
        Ok(())
    }

    #[test]
    fn a_reason_is_enough() -> Result<(), String> {
        let src = "Action.across_tenants(\"support desk\").find(k)\n\
                   across_tenants(\"nightly export\") do\n  1\nend\n\
                   across_tenants(reason) do\n  1\nend\n";
        assert_eq!(lint_at(src, None)?, []);
        Ok(())
    }

    #[test]
    fn unscoped_queries_on_a_tenant_owned_model_are_flagged() -> Result<(), String> {
        let body = "Action.find(k)\n\
                    Action.all\n\
                    Action.count\n\
                    Action.where({\"status\": \"open\"}).order(\"title\").all\n\
                    Action.where(\"doc.status == @s\", {\"s\": s})\n\
                    Action.find_by(\"email\", e)\n\
                    Action.find_by(:email, e)\n";
        assert_eq!(flagged_lines(body)?, [1, 2, 3, 4, 5, 6, 7]);
        Ok(())
    }

    #[test]
    fn the_message_names_the_way_out() -> Result<(), String> {
        let found = lint_at(&format!("{CONCERN}Action.find(k)\n"), None)?;
        let message = &found.first().ok_or("no diagnostic")?.1;
        assert!(
            message.contains("`Action` is tenant-owned (`customer_id`)"),
            "{message}"
        );
        assert!(
            message.contains("Action.find_in(customer_id, key)"),
            "{message}"
        );
        assert!(message.contains("across_tenants(\"reason\")"), "{message}");
        Ok(())
    }

    #[test]
    fn scoped_queries_are_not_flagged() -> Result<(), String> {
        let body = "Action.where({\"customer_id\": id})\n\
                    Action.where({\"customer_id\": id, \"status\": \"open\"}).order(\"title\").all\n\
                    Action.for_customer(id).where({\"status\": \"open\"})\n\
                    Action.where({\"status\": \"open\"}).for_customer(id).all\n\
                    Action.where({\"status\": \"open\"}).where({\"customer_id\": id})\n\
                    Action.where(\"doc.customer_id == @c AND doc.done == false\", {\"c\": c})\n\
                    Action.where(conditions)\n\
                    Action.find_by(\"customer_id\", id)\n\
                    Action.find_in(customer_id, key)\n\
                    Action.across_tenants(\"support desk\").find(key)\n\
                    Action.across_tenants(\"stats\").count\n\
                    Action.new\n\
                    Action.create({\"customer_id\": id})\n";
        assert_eq!(flagged_lines(body)?, Vec::<u32>::new());
        Ok(())
    }

    #[test]
    fn queries_inside_an_across_tenants_block_are_not_flagged() -> Result<(), String> {
        let body = "across_tenants(\"nightly export\") do\n  Action.all\n  Action.find(k)\nend\nAction.all\n";
        assert_eq!(flagged_lines(body)?, [5]);
        Ok(())
    }

    #[test]
    fn a_model_that_is_not_tenant_owned_is_not_flagged() -> Result<(), String> {
        let body = "class User < Model\nend\nUser.find(k)\nUser.all\nUser.where({\"email\": e})\n";
        assert_eq!(flagged_lines(body)?, Vec::<u32>::new());
        Ok(())
    }

    #[test]
    fn a_subclass_of_a_tenant_owned_model_is_tenant_owned() -> Result<(), String> {
        let body = "class Task < Action\nend\nTask.find(k)\n";
        assert_eq!(flagged_lines(body)?, [3]);
        Ok(())
    }

    #[test]
    fn a_line_can_be_silenced() -> Result<(), String> {
        let body = "Action.all # soli-lint-disable-line security/tenant-scope\n\
                    # soli-lint-disable-next-line security/tenant-scope\n\
                    Action.count\n";
        assert_eq!(flagged_lines(body)?, Vec::<u32>::new());
        Ok(())
    }

    #[test]
    fn spec_files_are_not_checked_for_queries() -> Result<(), String> {
        let src = format!("{CONCERN}Action.all\nAction.across_tenants(\"\").all\n");
        let found = lint_at(&src, Some("tests/models/action_spec.sl"))?;
        let lines: Vec<u32> = found.iter().map(|(line, _)| *line).collect();
        // The blank reason is still reported; the query is not.
        assert_eq!(lines, [CONCERN.lines().count() as u32 + 2], "{found:?}");
        Ok(())
    }

    #[test]
    fn a_declaration_in_the_class_body_counts() -> Result<(), String> {
        let src = "class Invoice < Model\n  tenant_owned(:account_id)\nend\n\
                   Invoice.all\nInvoice.where({\"account_id\": a})\n";
        let lines: Vec<u32> = lint_at(src, None)?.iter().map(|(line, _)| *line).collect();
        assert_eq!(lines, [4]);
        Ok(())
    }

    fn write(root: &Path, rel: &str, contents: &str) -> Result<(), String> {
        let path = root.join(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        std::fs::write(path, contents).map_err(|e| e.to_string())
    }

    #[test]
    fn models_and_concerns_of_the_app_are_read_from_disk() -> Result<(), String> {
        let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
        let root = dir.path();
        write(root, "config/routes.sl", "")?;
        write(
            root,
            "app/models/concerns/tenant_owned.sl",
            "module TenantOwned\n  included do\n    tenant_owned(\"customer_id\")\n  end\nend\n",
        )?;
        write(
            root,
            "app/models/action.sl",
            "class Action < Model\n  include TenantOwned\nend\n",
        )?;
        write(root, "app/models/user.sl", "class User < Model\nend\n")?;
        let controller = "class ActionsController < Controller\n  \
                          # GET /actions\n  def index\n    @actions = Action.all\n    \
                          @users = User.all\n    @mine = Action.where({\"customer_id\": 1}).all\n  \
                          end\nend\n";
        let path = root.join("app/controllers/actions_controller.sl");
        write(root, "app/controllers/actions_controller.sl", controller)?;
        let found = lint_at(controller, Some(&path.to_string_lossy()))?;
        let lines: Vec<u32> = found.iter().map(|(line, _)| *line).collect();
        assert_eq!(lines, [4], "{found:?}");
        Ok(())
    }

    #[test]
    fn without_an_app_only_the_files_own_models_are_known() -> Result<(), String> {
        let src = "Action.all\n";
        assert_eq!(lint_at(src, Some("scripts/report.sl"))?, []);
        Ok(())
    }
}

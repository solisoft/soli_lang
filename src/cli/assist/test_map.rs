//! Static associations only. Test code is parsed, never loaded.
use super::*;
use solilang::ast::{
    expr::{Argument, BinaryOp, InterpolatedPart},
    walk, Expr, ExprKind, Program, StmtKind,
};
use solilang::{graph::ProjectGraph, lexer::Scanner, parser::Parser};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

type Evidence = BTreeMap<String, BTreeSet<(String, u32, &'static str)>>;

#[derive(Default)]
struct Index {
    routes: Evidence,
    calls: Evidence,
    models: Evidence,
    /// Where test files write a name the application declares.
    names: Evidence,
    /// Requests whose route is not known: a path helper, a variable.
    unresolved: BTreeSet<(String, u32, &'static str)>,
    files: BTreeSet<String>,
    failures: BTreeSet<String>,
    specs: BTreeSet<String>,
    dynamic: usize,
    ambiguous: usize,
    inferred: usize,
}

// Preserve separators without evaluating identifiers or string expressions.
// A placeholder may only fill one complete parameter segment.
fn path_shape(expr: &Expr, out: &mut String) {
    match &expr.kind {
        ExprKind::StringLiteral(s) => out.push_str(s),
        ExprKind::InterpolatedString(parts) => {
            for part in parts {
                match part {
                    InterpolatedPart::Literal(s) => out.push_str(s),
                    InterpolatedPart::Expression(_) => out.push('\0'),
                }
            }
        }
        ExprKind::Binary {
            left,
            operator: BinaryOp::Add,
            right,
        } => {
            path_shape(left, out);
            path_shape(right, out);
        }
        _ => out.push('\0'),
    }
}

fn matches_path(pattern: &str, path: &str) -> bool {
    segments_match(pattern, path, |segment, part| {
        segment == part || (segment.starts_with(':') && !part.is_empty())
    })
}

/// [`matches_path`], a segment the spec computes standing for any other.
fn may_match_path(pattern: &str, path: &str) -> bool {
    segments_match(pattern, path, |segment, part| {
        segment == part || part.contains('\0') || (segment.starts_with(':') && !part.is_empty())
    })
}

fn segments_match(pattern: &str, path: &str, same: impl Fn(&str, &str) -> bool) -> bool {
    let mut parts = path.split('/');
    pattern
        .split('/')
        .all(|segment| parts.next().is_some_and(|part| same(segment, part)))
        && parts.next().is_none()
}

/// How a test file writes the name `name`: `valid?` ends at its `?`, and
/// `Billing::Pay` at its last word.
fn word(name: &str) -> &str {
    name.rsplit("::")
        .next()
        .unwrap_or(name)
        .trim_end_matches(['?', '!'])
}

/// The names `program` declares for the rest of the application.
fn declared(program: &Program) -> BTreeSet<String> {
    program
        .statements
        .iter()
        .filter_map(|stmt| {
            let kind = match &stmt.kind {
                StmtKind::Export(inner) => &inner.kind,
                kind => kind,
            };
            match kind {
                StmtKind::Function(it) => Some(&it.name),
                StmtKind::Class(it) => Some(&it.name),
                StmtKind::Enum(it) => Some(&it.name),
                StmtKind::Interface(it) => Some(&it.name),
                StmtKind::Let { name, .. } | StmtKind::Const { name, .. } => Some(name),
                StmtKind::Expression(expr) => match &expr.kind {
                    ExprKind::Assign { target, .. } => match &target.kind {
                        ExprKind::Variable(name) => Some(name),
                        _ => None,
                    },
                    _ => None,
                },
                _ => None,
            }
        })
        .map(|name| word(name).to_owned())
        .collect()
}

/// Whether requests reach `file` through the router.
fn answers_requests(file: &str) -> bool {
    file.ends_with(".slv")
        || file.starts_with("app/controllers/")
        || file.starts_with("app/features/")
}

impl Index {
    fn observe(&mut self, file: &str, program: &Program) {
        walk::walk_program(program, &mut |_| {}, &mut |expr| {
            if !self.calls.is_empty() {
                if let ExprKind::Call { callee, .. } = &expr.kind {
                    let key = match &callee.kind {
                        ExprKind::Variable(name) => Some(name.clone()),
                        ExprKind::Member { object, name } => match &object.kind {
                            ExprKind::Variable(owner) => Some(format!("{owner}#{name}")),
                            _ => None,
                        },
                        _ => None,
                    };
                    if let Some(hits) = key.and_then(|k| self.calls.get_mut(&k)) {
                        hits.insert((file.to_owned(), expr.span.line, "call"));
                    }
                }
            }
            if let ExprKind::Member { object, .. } = &expr.kind {
                if let ExprKind::Variable(name) = &object.kind {
                    if let Some(hits) = self.models.get_mut(name) {
                        hits.insert((file.to_owned(), expr.span.line, "model_member"));
                    }
                }
            }
            if matches!(security::bare_call(expr), Some(("test" | "it", _))) {
                self.specs.insert(file.to_owned());
            }
            if let Some(("request" | "head" | "options", _)) = security::bare_call(expr) {
                self.unresolved
                    .insert((file.to_owned(), expr.span.line, "unresolved_path"));
            }
            let Some((verb @ ("get" | "post" | "put" | "patch" | "delete"), args)) =
                security::bare_call(expr)
            else {
                return;
            };
            let site = (file.to_owned(), expr.span.line, "unresolved_path");
            let Some(Argument::Positional(arg)) = args.first() else {
                self.unresolved.insert(site);
                return;
            };
            let mut shape = String::new();
            path_shape(arg, &mut shape);
            let path = shape.split(['?', '#']).next().unwrap_or_default();
            let inferred = path.contains('\0');
            if inferred {
                self.dynamic += 1;
                if path.split('/').any(|p| p.contains('\0') && p != "\0") {
                    self.unresolved.insert(site);
                    return;
                }
            }
            if !path.starts_with('/') {
                self.unresolved.insert(site);
                return;
            }
            let method = verb.to_ascii_uppercase();
            let possible = self.routes.keys().filter(|route| {
                route
                    .split_once(' ')
                    .is_some_and(|(m, p)| m == method && may_match_path(p, path))
            });
            if inferred && possible.count() != 1 {
                self.unresolved.insert(site);
            }
            let mut candidates = self.routes.iter_mut().filter(|(route, _)| {
                route
                    .split_once(' ')
                    .is_some_and(|(m, p)| m == method && matches_path(p, path))
            });
            if let Some((_, hits)) = candidates.next() {
                if candidates.next().is_none() {
                    let kind = if inferred {
                        self.inferred += 1;
                        "inferred_path"
                    } else {
                        "literal_path"
                    };
                    hits.insert((file.to_owned(), expr.span.line, kind));
                } else {
                    self.ambiguous += 1;
                    self.unresolved
                        .insert((file.to_owned(), expr.span.line, "unresolved_path"));
                }
            }
        });
    }

    /// Every word of the source, comments and strings included: a class named
    /// in a string or a superclass is a reference too, and one too many only
    /// runs a spec more.
    fn mentions(&mut self, file: &str, source: &str) {
        if self.names.is_empty() {
            return;
        }
        for (line, text) in (1..).zip(source.lines()) {
            for word in text.split(|c: char| !c.is_alphanumeric() && c != '_') {
                if let Some(hits) = self.names.get_mut(word) {
                    hits.insert((file.to_owned(), line, "name_reference"));
                }
            }
        }
    }

    fn discover(&mut self, root: &Path, links: &mut Vec<String>) -> Result<()> {
        for item in walkdir::WalkDir::new(root).into_iter().filter_entry(|e| {
            let p = e.path().strip_prefix(root).unwrap_or(e.path());
            allowed(p)
                && (e.depth() == 0
                    || p.starts_with("tests")
                    || p == Path::new("app")
                    || p.starts_with("app/features"))
                && !(e.file_type().is_dir() && e.file_name().to_string_lossy().starts_with('_'))
        }) {
            let entry = item.map_err(redact("unreadable_file"))?;
            let file = entry
                .path()
                .strip_prefix(root)
                .map_err(redact("invalid_path"))?
                .to_str()
                .ok_or("invalid_path")?
                .replace(std::path::MAIN_SEPARATOR, "/");
            if entry.file_type().is_symlink() {
                links.push(file);
                continue;
            }
            if !entry.file_type().is_file()
                || !file.ends_with(".sl")
                || (file.starts_with("app/") && !file.ends_with("_spec.sl"))
            {
                continue;
            }
            let source = std::fs::read_to_string(entry.path()).map_err(redact("invalid_source"))?;
            self.mentions(&file, &source);
            match Scanner::new(&source)
                .scan_tokens()
                .ok()
                .and_then(|tokens| Parser::new(tokens).parse().ok())
            {
                Some(program) => self.observe(&file, &program),
                None => {
                    self.failures.insert(file.clone());
                }
            }
            self.files.insert(file);
        }
        Ok(())
    }
}

fn details(map: &Evidence) -> Value {
    Value::Object(
        map.iter()
            .map(|(name, hits)| {
                (
                    name.clone(),
                    Value::Array(
                        hits.iter()
                            .map(|(file, line, kind)| json!({"file":file,"line":line,"kind":kind}))
                            .collect(),
                    ),
                )
            })
            .collect(),
    )
}

struct Inventory {
    index: Index,
    graph: ProjectGraph,
    links: Vec<String>,
    model_files: BTreeMap<String, String>,
    duplicates: BTreeSet<String>,
    /// What each source declares.
    declared: BTreeMap<String, BTreeSet<String>>,
    /// Sources holding a route that is not in the graph.
    hidden_routes: BTreeSet<String>,
}

fn inventory(required: Option<&str>, allow_tests_only: bool) -> Result<Inventory> {
    let mut index = Index::default();
    let mut duplicates = BTreeSet::new();
    let mut declarations = BTreeMap::new();
    let mut hidden_routes = BTreeSet::new();
    let mut known_lines = BTreeSet::new();
    let mut route_calls = BTreeSet::new();
    let (graph, mut links) = local_graph(
        required,
        &mut |file, _, program| {
            if file == "config/routes.sl" {
                route_calls = review::route_calls(program);
            }
            if review::declares_action(program) {
                hidden_routes.insert(file.to_owned());
            }
            declarations.insert(file.to_owned(), declared(program));
        },
        &mut |r, line| {
            known_lines.insert(line);
            let name = format!("{} {}", r.method, r.path);
            if index.routes.insert(name.clone(), BTreeSet::new()).is_some() {
                duplicates.insert(name);
            }
        },
    )?;
    if !route_calls.is_subset(&known_lines) {
        hidden_routes.insert("config/routes.sl".to_owned());
    }
    index.names = declarations
        .values()
        .flatten()
        .map(|name| (name.clone(), BTreeSet::new()))
        .collect();
    if graph.file_hashes.is_empty() && !allow_tests_only {
        return Err("no_project_sources");
    }
    let stored: BTreeSet<_> = graph
        .edges
        .iter()
        .filter(|e| e.edge_kind == "stored_in")
        .map(|e| &e.from)
        .collect();
    let mut model_files = BTreeMap::new();
    for n in graph.nodes.iter().filter(|n| stored.contains(&n.key)) {
        if model_files
            .insert(n.qualified_name.clone(), n.file.clone())
            .is_some()
        {
            duplicates.insert(n.qualified_name.clone());
        }
        index.models.entry(n.qualified_name.clone()).or_default();
    }
    // Resolve against all declarations before narrowing the report.
    index.discover(Path::new("."), &mut links)?;
    for name in &duplicates {
        index.routes.remove(name);
        index.models.remove(name);
    }
    Ok(Inventory {
        index,
        graph,
        links,
        model_files,
        duplicates,
        declared: declarations,
        hidden_routes,
    })
}

fn route_chain(visits: &[impact::Visit<'_>], mut pos: usize) -> String {
    let mut parts = vec![visits[pos].node.name.clone()];
    while let Some((_, parent)) = visits[pos].via {
        let n = visits[parent].node;
        parts.push(format!("{}:{} ({})", n.file, n.line, n.qualified_name));
        pos = parent;
    }
    parts.reverse();
    parts.join(" -> ")
}

// Check each source separately. A hit for one file must never hide an
// unrelated change with no test evidence.
pub(in crate::cli) fn affected_tests(
    base: Option<&str>,
    explain: bool,
    details: &mut Vec<String>,
    revision: &mut Option<String>,
) -> Result<BTreeMap<PathBuf, BTreeSet<String>>> {
    let (commit, changes) = git::changes(base)?;
    *revision = commit;
    if explain && base.is_some() {
        if let Some(hash) = revision.as_deref() {
            details.push(format!(
                "Comparing HEAD with merge base {hash} and including local changes"
            ));
        }
    }
    let mut fallback = |reason: &'static str, file: &str| {
        if explain {
            details.push(format!("{reason} in {}", file.escape_debug()));
        }
        reason
    };
    if changes.is_empty() {
        return Err("no_changes");
    }
    let mut paths = BTreeSet::new();
    for change in &changes {
        if !matches!(change["kind"].as_str(), Some("M" | "A" | "?")) {
            return Err(fallback(
                "unsupported_git_change",
                change["file"].as_str().unwrap_or_default(),
            ));
        }
        let file = change["file"].as_str().ok_or("invalid_path")?;
        if !(impact::source(file) || (file.starts_with("tests/") && file.ends_with(".sl")))
            || file.starts_with("config/")
            || file.starts_with("app/middleware/")
        {
            return Err(fallback("unsupported_file", file));
        }
        paths.insert(file);
    }
    let Inventory {
        index,
        graph,
        links,
        model_files,
        duplicates,
        declared,
        hidden_routes,
    } = inventory(None, true)?;
    if !graph.parse_failures.is_empty()
        || !index.failures.is_empty()
        || !duplicates.is_empty()
        || !links.is_empty()
    {
        if explain {
            for file in graph.parse_failures.iter().chain(&index.failures) {
                details.push(format!("Parse failure in {}", file.escape_debug()));
            }
            for name in &duplicates {
                details.push(format!("Ambiguous declaration {}", name.escape_debug()));
            }
            for file in &links {
                details.push(format!("Skipped symbolic link {}", file.escape_debug()));
            }
        }
        return Err("incomplete_analysis");
    }
    let root = std::env::current_dir().map_err(redact("missing_project"))?;
    let mut files: BTreeMap<PathBuf, BTreeSet<String>> = BTreeMap::new();
    for path in paths {
        if index.files.contains(path) {
            if !index.specs.contains(path) {
                return Err(fallback("test_support_file", path));
            }
            let reasons = files.entry(root.join(path)).or_default();
            if explain {
                reasons.insert(format!("{} (changed spec)", path.escape_debug()));
            }
            continue;
        }
        let mut matched = false;
        // The specs this change selects, and the test files that are no spec
        // and reach it: which specs those serve is not known.
        let mut selected = BTreeSet::new();
        let mut support = BTreeSet::new();
        let mut record = |hits: &BTreeSet<(String, u32, &'static str)>, chain: Option<String>| {
            for (file, line, kind) in hits {
                if !index.specs.contains(file) {
                    support.insert(file.clone());
                } else {
                    matched = true;
                    selected.insert(file.clone());
                    let reasons = files.entry(root.join(file)).or_default();
                    if let Some(chain) = &chain {
                        reasons.insert(format!(
                            "{} -> {}:{line} ({kind})",
                            chain.escape_debug(),
                            file.escape_debug()
                        ));
                    }
                }
            }
        };
        let visits = impact::walk(&graph, |n| n.file == path);
        for (pos, visit) in visits.iter().enumerate() {
            if visit.node.kind == "route" {
                if let Some(hits) = index.routes.get(&visit.node.name) {
                    record(hits, explain.then(|| route_chain(&visits, pos)));
                }
            }
        }
        for (name, hits) in &index.models {
            if model_files[name] == path {
                record(hits, explain.then(|| format!("{path} -> model {name}")));
            }
        }
        if !matched {
            return Err(fallback("unmatched_source", path));
        }

        // Evidence that only adds to the selection. A spec may also call the
        // changed code itself, or something that depends on it.
        let reached: BTreeSet<&str> = std::iter::once(path)
            .chain(visits.iter().map(|visit| visit.node.file.as_str()))
            .collect();
        let mut others = Vec::new();
        for file in &reached {
            for name in declared.get(*file).into_iter().flatten() {
                others.push((&index.names[name], format!("{file} -> {name}")));
            }
        }
        if reached.iter().any(|file| answers_requests(file)) {
            let hidden = hidden_routes.iter().find(|file| {
                file.as_str() == "config/routes.sl" || reached.contains(file.as_str())
            });
            if let Some(file) = hidden {
                return Err(fallback("incomplete_routes", file));
            }
            others.push((&index.unresolved, format!("{path} -> a request")));
        }
        for (hits, chain) in others {
            for (file, line, kind) in hits {
                if !index.specs.contains(file) {
                    support.insert(file.clone());
                } else if !selected.contains(file) {
                    let reasons = files.entry(root.join(file)).or_default();
                    if explain {
                        reasons.insert(format!(
                            "{} -> {}:{line} ({kind})",
                            chain.escape_debug(),
                            file.escape_debug()
                        ));
                    }
                }
            }
        }
        if let Some(file) = support.first() {
            return Err(fallback("test_support_file", file));
        }
    }
    Ok(files)
}

pub(super) fn run(args: &[&str]) -> Result<Value> {
    let mut paths = BTreeSet::new();
    let mut revision = None;
    let required = match args {
        ["--file", file] => {
            let file = source_path(file)?;
            paths.insert(file.to_owned());
            Some(file)
        }
        ["--changed", rest @ ..] => {
            let base = match rest {
                [] => None,
                ["--base", rev] if !rev.is_empty() && !rev.starts_with('-') => Some(*rev),
                _ => return Err("invalid_base"),
            };
            let (commit, changes) = git::changes(base)?;
            revision = commit;
            paths.extend(
                changes
                    .iter()
                    .filter_map(|c| c["file"].as_str())
                    .filter(|p| impact::source(p) || p.starts_with("tests/") && p.ends_with(".sl"))
                    .map(str::to_owned),
            );
            None
        }
        [] | ["--summary"] | ["model", _] | ["route", _, _] => None,
        _ => return Err("invalid_tests_scope"),
    };
    let Inventory {
        mut index,
        graph,
        mut links,
        model_files,
        duplicates,
        ..
    } = inventory(required, false)?;
    let mut selected = paths
        .intersection(&index.files)
        .cloned()
        .collect::<BTreeSet<_>>();
    let mut missing = BTreeSet::new();
    match args {
        ["model", name] => {
            if !index.models.contains_key(*name) {
                return Err("unknown_or_ambiguous_model");
            }
            index.models.retain(|n, _| n == name);
            index.routes.clear();
        }
        ["route", method, path] => {
            let route = format!("{} {path}", method.to_ascii_uppercase());
            if !index.routes.contains_key(&route) {
                return Err("unknown_or_ambiguous_route");
            }
            index.routes.retain(|n, _| n == &route);
            index.models.clear();
        }
        ["--changed", ..] | ["--file", _] => {
            let impact = impact::trace(&graph, |n| paths.contains(&n.file));
            let routes: BTreeSet<_> = impact["routes"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            index
                .routes
                .retain(|name, _| routes.contains(name.as_str()));
            index
                .models
                .retain(|name, _| paths.contains(&model_files[name]));
            for path in &paths {
                if !index.files.contains(path) && !graph.file_hashes.contains_key(path) {
                    missing.insert(path);
                }
            }
        }
        _ => {}
    }
    for hits in index.routes.values().chain(index.models.values()) {
        selected.extend(hits.iter().map(|(file, _, _)| file.clone()));
    }
    links.sort();
    links.dedup();
    index.failures.extend(graph.parse_failures);
    let ok = index.failures.is_empty() && duplicates.is_empty() && missing.is_empty();
    let mut result = json!({"schema":1,"scope":"tests","analysis":"static_references",
        "status":if ok {"ok"} else {"incomplete"},"exit":if ok {0} else {2},
        "summary":{"test_files":index.files.len(),"selected_files":selected.len(),
            "routes":index.routes.len(),"models":index.models.len(),
            "routes_without_match":index.routes.values().filter(|h|h.is_empty()).count(),
            "models_without_match":index.models.values().filter(|h|h.is_empty()).count(),
            "dynamic_requests":index.dynamic,"inferred_requests":index.inferred,"ambiguous_requests":index.ambiguous},
        "parse_failures":index.failures,"skipped_links":links,"ambiguous_declarations":duplicates,
        "unindexed":missing,"sources":paths,"revision":revision});
    if args != ["--summary"] {
        result["test_files"] = json!(selected);
        result["routes"] = details(&index.routes);
        result["models"] = details(&index.models);
    }
    Ok(result)
}

/// Only inspect specs present in the failing revision. Evidence is advisory.
pub(super) fn related_specs(
    root: &Path,
    graph: &ProjectGraph,
    symbols: &BTreeSet<(String, String)>,
    changed: &BTreeSet<String>,
    failures: &mut BTreeSet<String>,
    tests: &mut BTreeMap<String, BTreeSet<String>>,
) -> Result<()> {
    let mut index = Index::default();
    let mut functions = BTreeMap::new();
    for node in &graph.nodes {
        match node.kind.as_str() {
            "function" => *functions.entry(&node.name).or_insert(0usize) += 1,
            "route" => {
                index.routes.entry(node.name.clone()).or_default();
            }
            "model" if changed.contains(&node.file) => {
                index.models.entry(node.qualified_name.clone()).or_default();
            }
            _ => {}
        }
    }
    let visits = impact::walk(graph, |n| {
        changed.contains(&n.file)
            && (symbols.contains(&(n.file.clone(), n.qualified_name.clone()))
                || !matches!(n.kind.as_str(), "function" | "method"))
    });
    let mut routes = BTreeSet::new();
    for visit in visits {
        let n = visit.node;
        match n.kind.as_str() {
            "function" if functions.get(&n.name) == Some(&1) => {
                index.calls.entry(n.name.clone()).or_default();
            }
            "method" => {
                index.calls.entry(n.qualified_name.clone()).or_default();
            }
            "route" => {
                routes.insert(&n.name);
            }
            _ => {}
        }
    }
    index.discover(root, &mut Vec::new())?;
    failures.extend(index.failures);
    for file in index.specs.intersection(changed) {
        tests
            .entry(file.clone())
            .or_default()
            .insert("changed_spec".into());
    }
    for (name, hits) in index
        .calls
        .iter()
        .chain(&index.models)
        .chain(index.routes.iter().filter(|(k, _)| routes.contains(k)))
    {
        for (file, line, kind) in hits {
            if index.specs.contains(file) {
                tests
                    .entry(file.clone())
                    .or_default()
                    .insert(format!("{kind} {name} at line {line}"));
            }
        }
    }
    Ok(())
}

pub(super) fn call_sites(
    root: &Path,
    names: BTreeSet<String>,
) -> Result<BTreeMap<String, Vec<Value>>> {
    let mut index = Index::default();
    for name in names {
        index.calls.entry(name).or_default();
    }
    if !index.calls.is_empty() {
        index.discover(root, &mut Vec::new())?;
    }
    Ok(index
        .calls
        .into_iter()
        .map(|(name, hits)| {
            let sites = hits
                .into_iter()
                .filter(|(file, _, _)| index.specs.contains(file))
                .take(3)
                .map(|(file, line, _)| json!({"file": file, "line": line}))
                .collect();
            (name, sites)
        })
        .collect())
}

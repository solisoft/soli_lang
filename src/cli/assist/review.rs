use super::*;
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet};

fn pattern(s: &str) -> Result<Regex> {
    Regex::new(s).map_err(redact("invalid_pattern"))
}

fn sources(root: &Path) -> Result<BTreeMap<String, String>> {
    snapshot(root, true)?
        .into_iter()
        .map(|file| {
            let text =
                std::fs::read_to_string(root.join(&file)).map_err(redact("invalid_source"))?;
            Ok((file, text))
        })
        .collect()
}

// Resolve literal route handlers without ever evaluating the project's router.
pub(super) fn routes(source: &str) -> Result<solilang::graph::RouteSnapshot> {
    routes_with_lines(source, &mut |_, _| {})
}

pub(super) fn routes_with_lines(
    source: &str,
    on_route: &mut dyn FnMut(&solilang::graph::RouteRef, usize),
) -> Result<solilang::graph::RouteSnapshot> {
    let route = pattern(
        r#"^\s*(get|post|put|delete|patch)\s*\(?\s*["']([/*:_a-zA-Z0-9.-]+)["']\s*,\s*["']([a-zA-Z0-9_/]+#[a-zA-Z0-9_]+)["']"#,
    )?;
    let routes = source
        .lines()
        .enumerate()
        .filter_map(|(index, line)| {
            let caps = route.captures(line)?;
            let entry = solilang::graph::RouteRef {
                method: caps[1].to_uppercase(),
                path: caps[2].to_owned(),
                handler: caps[3].to_owned(),
            };
            on_route(&entry, index + 1);
            Some(entry)
        })
        .collect();
    Ok(solilang::graph::RouteSnapshot {
        routes,
        websockets: vec![],
    })
}

/// The lines of `config/routes.sl` that declare a request's route, however it
/// is written: [`routes_with_lines`] reads the literal ones only. A line it
/// did not read, or read inside a block that changes the path, is a route the
/// graph does not have.
pub(super) fn route_calls(program: &solilang::ast::Program) -> BTreeSet<usize> {
    use solilang::ast::{walk, StmtKind};
    let mut lines = BTreeSet::new();
    let mut imports = false;
    walk::walk_program(
        program,
        &mut |stmt| imports |= matches!(stmt.kind, StmtKind::Import(_)),
        &mut |expr| match security::bare_call(expr) {
            Some(("get" | "post" | "put" | "patch" | "delete", _)) => {
                lines.insert(expr.span.line as usize);
            }
            // Line 0: never one that was read.
            Some(("resources" | "namespace" | "member" | "collection" | "uploads", _)) => {
                lines.insert(0);
            }
            _ => {}
        },
    );
    if imports {
        lines.insert(0);
    }
    lines
}

/// Whether `program` holds an `Action`, whose body declares its own route.
pub(super) fn declares_action(program: &solilang::ast::Program) -> bool {
    use solilang::ast::{walk, StmtKind};
    let mut found = false;
    walk::walk_program(
        program,
        &mut |stmt| {
            if let StmtKind::Class(class) = &stmt.kind {
                found |= class.superclass.as_deref() == Some("Action");
            }
        },
        &mut |_| {},
    );
    found
}

pub fn context(args: &[&str]) -> Result<Value> {
    let (symbol, budget) = match args {
        [symbol] => (*symbol, 2000),
        [symbol, "--budget", size] | ["--budget", size, symbol] => (
            *symbol,
            size.parse::<usize>().map_err(redact("invalid_budget"))?,
        ),
        _ => return Err("expected_symbol"),
    };
    if !(256..=1000000).contains(&budget) {
        return Err("invalid_budget");
    }
    if symbol.is_empty()
        || symbol.starts_with('-')
        || symbol.len() > 256
        || !allowed(Path::new(symbol))
    {
        return Err("invalid_symbol");
    }
    let tmp = tempfile::tempdir().map_err(redact("no_tempdir"))?;
    let root = tmp.path().join("sources");
    let files = sources(&root)?;
    let graph = solilang::graph::build_graph_with_routes(
        &root,
        &routes(files.get("config/routes.sl").map_or("", String::as_str))?,
        &mut |_, _| {},
    );
    let mut ranked = Vec::new();
    let mut names = BTreeSet::new();
    if let Ok(ref g) = graph {
        let selected: BTreeSet<_> = g
            .nodes
            .iter()
            .filter(|n| n.name == symbol || n.qualified_name == symbol || n.file == symbol)
            .map(|n| n.key.as_str())
            .collect();
        let nodes: BTreeMap<_, _> = g.nodes.iter().map(|n| (n.key.as_str(), n)).collect();
        for n in g
            .nodes
            .iter()
            .filter(|n| selected.contains(n.key.as_str()) && !n.file.is_empty())
        {
            names.insert(n.name.clone());
            ranked.push((0,json!({"kind":n.kind,"symbol":n.qualified_name,"signature":n.signature,"file":n.file,"line":n.line,"evidence":"declaration"})));
        }
        for edge in &g.edges {
            let incoming = selected.contains(edge.to.as_str());
            if !incoming && !selected.contains(edge.from.as_str()) {
                continue;
            }
            let key = if incoming { &edge.from } else { &edge.to };
            if let Some(n) = nodes.get(key.as_str()) {
                let rank = match edge.edge_kind.as_str() {
                    "calls" | "routes_to" => 1,
                    "defines" => 3,
                    _ => 2,
                };
                ranked.push((rank,json!({"kind":edge.edge_kind,"symbol":n.qualified_name,"file":n.file,"line":n.line,
                    "site":{"file":edge.file,"line":edge.line},"incoming":incoming,"evidence":"graph"})));
            }
        }
    }
    if names.is_empty() {
        names.insert(symbol.to_owned());
    }
    // Fallback evidence includes loose scripts and specs absent from the graph.
    // Send source coordinates, never raw lines, literals, comments or runtime data.
    let literals = pattern(r#""(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|#.*$"#)?;
    let decl = pattern(r"^\s*(?:static\s+)?(?:def|class|module)\s+([\w:!?]+)")?;
    for (file, text) in &files {
        let mut owner = String::new();
        let test = file.starts_with("tests/") || file.ends_with("_spec.sl");
        let mut refusal = false;
        for (i, line) in text.lines().enumerate() {
            let code = literals.replace_all(line, " ");
            if code.trim_start().starts_with("test(") {
                refusal = [
                    "refus", "denied", "reject", "invalid", "forbid", "unauthor", "missing",
                ]
                .iter()
                .any(|k| line.to_lowercase().contains(k));
            }
            if let Some(c) = decl.captures(&code) {
                owner = c[1].to_owned();
            }
            if !code
                .split(|c: char| !c.is_alphanumeric() && c != '_')
                .any(|word| names.contains(word))
                && !(file == symbol && decl.is_match(&code))
            {
                continue;
            }
            let (rank, kind) = if test && (refusal || code.contains("assert_raises")) {
                (1, "refusal_test")
            } else if test {
                (2, "example")
            } else if file.contains("/policies/") {
                (1, "policy")
            } else if file.contains("/models/") {
                (2, "model")
            } else {
                (4, "reference")
            };
            ranked.push((
                rank,
                json!({"kind":kind,"file":file,"line":i+1,"owner":owner,"evidence":"inferred"}),
            ));
        }
    }
    ranked.sort_by_cached_key(|(rank, item)| (*rank, item.to_string()));
    ranked.dedup();
    let total = ranked.len();
    let mut report = json!({"schema":1,"exit":0,"status":if total==0{"no_matches"}else{"ok"},"budget_bytes":budget,"freshness":"local_snapshot","graph":if graph.is_ok(){"rebuilt"}else{"unavailable"},"omitted":total,"facts":[]});
    let mut used = report.to_string().len() + 1;
    let mut count = 0;
    for (_, item) in ranked {
        let size = item.to_string().len() + 1;
        if used + size > budget {
            continue;
        }
        report["facts"].as_array_mut().ok_or("internal")?.push(item);
        used += size;
        count += 1;
    }
    report["omitted"] = json!(total - count);
    Ok(report)
}

pub fn doctor() -> Result<Value> {
    let tmp = tempfile::tempdir().map_err(redact("no_tempdir"))?;
    let files = sources(&tmp.path().join("sources"))?;
    let class = pattern(r"^\s*class\s+([\w:]+)\s*<\s*Model\b")?;
    let uploader = pattern(r"^\s*(?:uploader|has_one_attached|has_many_attached)\b")?;
    let mut models = BTreeSet::new();
    for text in files.values() {
        let mut current = None;
        for line in text.lines() {
            if line.trim_start().starts_with("class ") {
                current = class.captures(line).map(|c| c[1].to_string());
            }
            if uploader.is_match(line) {
                if let Some(name) = &current {
                    models.insert(name.clone());
                }
            }
        }
    }
    let rescued = pattern(r"\.deliver_now(?:\(\))?\s+rescue\s+(?:nil|null)\s*$")?;
    let inc = pattern(
        r"^\s*(@?(?:sent|delivered|success(?:es)?|accepted)(?:_count)?)\s*(?:\+=\s*1|=\s*(@?\w+)\s*\+\s*1)\s*$",
    )?;
    let bulk = pattern(r"\b([A-Z][\w:]*)\.(?:[\w]+\([^;]*?\)\.)*delete_all\b")?;
    let stage = pattern(r"\b(?:File\.write|file_write_base64|barf)\s*\(\s*([\w]+)")?;
    let def = pattern(r"^\s*(?:static\s+)?def\s")?;
    let mut findings = vec![];
    for (file, text) in &files {
        let lines: Vec<_> = text.lines().collect();
        let mut begin = 0;
        for (i, line) in lines.iter().enumerate() {
            if def.is_match(line) {
                begin = i;
            }
            if line.trim_start().starts_with('#') {
                continue;
            }
            let mut add = |rule, confidence, why, fix, test| {
                findings.push(json!({"code":rule,"file":file,"line":i+1,"confidence":confidence,"reason":why,"remedy":fix,"test":test}));
            };
            if rescued.is_match(line) {
                if let Some(c) = lines[i + 1..]
                    .iter()
                    .find(|l| !l.trim().is_empty() && !l.trim_start().starts_with('#'))
                    .and_then(|l| inc.captures(l))
                {
                    if c.get(2).is_none_or(|rhs| rhs.as_str() == &c[1]) {
                        add(
                            "mail_false_success",
                            "high",
                            "A rescued delivery is followed by a success increment.",
                            "Increment only after transport acceptance.",
                            "Reject one of two deliveries in both orders and check both totals.",
                        );
                    }
                }
            }
            if let Some(c) = bulk.captures(line) {
                if models.contains(&c[1])
                    && !lines[begin..i]
                        .iter()
                        .any(|l| l.contains("Purge.create(") || l.contains("Purge.enqueue("))
                {
                    add("bulk_attachment_cleanup","medium","Bulk deletion bypasses an uploader on this model.","Delete per record or persist a scoped purge request in the same transaction.","Interrupt cleanup before acknowledgement and retry. Check the other tenant.");
                }
            }
            if let Some(c) = stage.captures(line) {
                let end = lines[i + 1..]
                    .iter()
                    .position(|l| def.is_match(l))
                    .map_or(lines.len(), |n| i + n + 1);
                let body = lines[begin..end].join("\n");
                let temp = body.contains("PDF.render")
                    || body.contains("XLSX")
                    || body.contains("/tmp/")
                    || c[1].contains("temp");
                if temp
                    && !body.contains("with_tempdir")
                    && !body.contains("finally")
                    && (!body.contains("defer ")
                        || body
                            .find(".each do")
                            .zip(body.find("defer "))
                            .is_some_and(|(a, b)| a < b))
                {
                    add("temporary_file_lifetime","medium","A staged file may survive failure or be cleaned up inside a lambda.","Register cleanup in the enclosing function and handle each removal failure.","Fail the second read and check the directory and original error.");
                }
            }
        }
    }
    Ok(json!({"schema":1,"status":"advisory","exit":0,"findings":findings,"files":files.len()}))
}

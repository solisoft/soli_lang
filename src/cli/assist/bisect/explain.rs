//! Compare two immutable snapshots. Only return locations and identifiers.
use super::*;
use solilang::{
    ast::{Program, StmtKind},
    graph::ProjectGraph,
};
use std::collections::{BTreeMap, BTreeSet};

type Symbols = BTreeMap<(String, String), (u32, String)>;

fn analyze(
    root: &Path,
    revision: &str,
    changed: &BTreeSet<String>,
) -> Result<(ProjectGraph, Symbols)> {
    git::snapshot_project(root, revision)?;
    let mut bodies = BTreeMap::new();
    let mut observe = |file: &str, source: &str, program: &Program| {
        if !changed.contains(file) {
            return;
        }
        let mut spans = Vec::new();
        let mut classes = Vec::new();
        for stmt in &program.statements {
            match &stmt.kind {
                StmtKind::Function(f) => spans.push((f.name.as_str(), f.span)),
                StmtKind::Class(c) => classes.push(c.as_ref()),
                _ => {}
            }
        }
        while let Some(c) = classes.pop() {
            classes.extend(&c.nested_classes);
            for m in &c.methods {
                spans.push((m.name.as_str(), m.span));
            }
            if let Some(ctor) = &c.constructor {
                spans.push(("new", ctor.span));
            }
        }
        for (name, span) in spans {
            if let Some(text) = source.get(span.start_usize()..span.end_usize()) {
                bodies.insert(
                    (file.to_owned(), span.line, name.to_owned()),
                    text.to_owned(),
                );
            }
        }
    };
    let (graph, _) = graph_at(root, None, &mut observe, &mut |_, _| {})?;
    let mut symbols = BTreeMap::new();
    for n in &graph.nodes {
        if matches!(n.kind.as_str(), "function" | "method") && changed.contains(&n.file) {
            if let Some(body) = bodies.remove(&(n.file.clone(), n.line, n.name.clone())) {
                symbols.insert((n.file.clone(), n.qualified_name.clone()), (n.line, body));
            }
        }
    }
    Ok((graph, symbols))
}

pub(super) fn compare(good: &str, bad: &str, failed: &BTreeSet<String>) -> Result<Value> {
    let diff = git::git(&[
        "diff",
        "--relative",
        "--name-status",
        "--no-renames",
        "--no-ext-diff",
        "--no-textconv",
        "-z",
        good,
        bad,
        "--",
        ".",
    ])?;
    let mut changed = BTreeSet::new();
    let mut changes = Vec::new();
    let mut entries = diff.split_terminator('\0');
    while let Some(kind) = entries.next() {
        let path = entries.next().ok_or("invalid_diff")?;
        if allowed(Path::new(path)) {
            changes.push(json!({"file":path,"kind":kind}));
            changed.insert(path.to_owned());
        }
    }
    let tmp = tempfile::tempdir().map_err(redact("no_tempdir"))?;
    let (before, old) = analyze(&tmp.path().join("before"), good, &changed)?;
    let root = tmp.path().join("after");
    let (after, new) = analyze(&root, bad, &changed)?;
    let mut symbols = Vec::new();
    let mut seeds = BTreeSet::new();
    for key in old.keys().chain(new.keys()).collect::<BTreeSet<_>>() {
        let a = old.get(key);
        let b = new.get(key);
        let kind = match (a, b) {
            (Some((_, left)), Some((_, right))) if left == right => continue,
            (Some(_), Some(_)) => "modified",
            (None, _) => "added",
            _ => "removed",
        };
        symbols.push(json!({"file":key.0,"symbol":key.1,"kind":kind,
            "old_line":a.map(|v|v.0),"line":b.map(|v|v.0)}));
        seeds.insert(key.clone());
    }
    let mut failures: BTreeSet<_> = before
        .parse_failures
        .into_iter()
        .chain(after.parse_failures.iter().cloned())
        .collect();
    let mut tests = BTreeMap::new();
    for file in failed {
        tests.insert(file.clone(), BTreeSet::from(["failed".to_owned()]));
    }
    test_map::related_specs(&root, &after, &seeds, &changed, &mut failures, &mut tests)?;
    let mut tests: Vec<_> = tests.into_iter().map(|(file,reasons)| {
        json!({"file":file,"reasons":reasons,"failed":failed.contains(&file)})
    }).collect();
    tests.sort_by_key(|test| test["failed"] != true);
    Ok(
        json!({"status":if failures.is_empty(){"ok"}else{"incomplete"},
        "changes":changes,"symbols":symbols,"tests":tests,"parse_failures":failures}),
    )
}

pub(super) fn display(data: &Value) {
    for change in data["changes"].as_array().into_iter().flatten() {
        println!(
            "  {}  {}",
            change["kind"].as_str().unwrap_or_default(),
            change["file"]
        );
    }
    for symbol in data["symbols"].as_array().into_iter().flatten() {
        let line = symbol["line"]
            .as_u64()
            .or_else(|| symbol["old_line"].as_u64())
            .unwrap_or_default();
        println!(
            "  {} {}  {}:{line}",
            symbol["kind"].as_str().unwrap_or_default(),
            symbol["symbol"],
            symbol["file"]
        );
    }
    for test in data["tests"].as_array().into_iter().flatten() {
        let label = if test["failed"] == true {
            "Failed"
        } else {
            "Inspect"
        };
        let reasons = test["reasons"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter(|s| *s != "failed")
            .map(|s| s.escape_debug().to_string())
            .collect::<Vec<_>>()
            .join(", ");
        println!("  {label} {}  {reasons}", test["file"]);
    }
    if data["status"] != "ok" {
        eprintln!(
            "  Partial analysis  {}",
            data["reason"].as_str().unwrap_or("parse failures")
        );
    }
}

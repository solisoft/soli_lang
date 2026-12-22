//! Static reverse reachability over the same isolated sources as soli context.
use super::*;
use solilang::graph::{Edge, Node, ProjectGraph};
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn run(args: &[&str]) -> Result<Value> {
    match args {
        ["--changed"] => return changed(None),
        ["--changed", "--base", rev] | ["--base", rev, "--changed"] if !rev.starts_with('-') => {
            return changed(Some(rev))
        }
        _ => {}
    }
    let [file] = args else {
        return Err("expected_file");
    };
    let file = source_path(file)?;
    let (graph, links) = current_graph(Some(file))?;
    let mut result = report(&graph, &BTreeSet::from([file]));
    if result["sources"].as_array().is_none_or(Vec::is_empty) {
        return Err("unindexed_source");
    }
    result["file"] = json!(file);
    result["skipped_links"] = json!(links);
    Ok(result)
}

pub(super) fn source(path: &str) -> bool {
    let path = Path::new(path);
    allowed(path)
        && path
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)))
        && ["app", "config", "lib"]
            .iter()
            .any(|dir| path.starts_with(dir))
        && matches!(
            path.extension().and_then(|s| s.to_str()),
            Some("sl" | "slv")
        )
}

fn changed(base: Option<&str>) -> Result<Value> {
    let (revision, changes) = git::changes(base)?;
    let paths: BTreeSet<_> = changes
        .iter()
        .flat_map(|change| ["file", "from"].map(|k| change[k].as_str()))
        .flatten()
        .filter(|p| source(p))
        .collect();
    let mut result = json!({"schema":1,"exit":0,"status":"unchanged","revision":revision,
        "changes":changes,"files":paths,"current":null,"previous":null});
    if paths.is_empty() {
        return Ok(result);
    }
    let mut missing = paths.clone();
    for (key, commit) in [("current", None), ("previous", revision.as_deref())] {
        let (graph, links) = if let Some(rev) = commit {
            let tmp = tempfile::tempdir().map_err(redact("no_tempdir"))?;
            let mut links = git::snapshot_revision(tmp.path(), rev)?;
            links.sort();
            (build_graph(tmp.path())?, links)
        } else if key == "current" {
            current_graph(None)?
        } else {
            continue;
        };
        for node in &graph.nodes {
            missing.remove(node.file.as_str());
        }
        let mut snapshot = report(&graph, &paths);
        snapshot["skipped_links"] = json!(links);
        if snapshot["exit"] != 0 {
            result["exit"] = json!(2);
        }
        result[key] = snapshot;
    }
    if !missing.is_empty() {
        result["exit"] = json!(2);
    }
    result["unindexed"] = json!(missing);
    result["status"] = json!(if result["exit"] == 0 {
        "ok"
    } else {
        "incomplete"
    });
    Ok(result)
}

fn report(graph: &ProjectGraph, paths: &BTreeSet<&str>) -> Value {
    trace(graph, |node| paths.contains(node.file.as_str()))
}

// Each predecessor points to an earlier entry in breadth-first order. Keep
// graph identity throughout the walk, even for overloaded method names.
pub(super) struct Visit<'a> {
    pub node: &'a Node,
    pub via: Option<(&'a Edge, usize)>,
    depth: usize,
}

pub(super) fn walk(graph: &ProjectGraph, seed: impl Fn(&Node) -> bool) -> Vec<Visit<'_>> {
    let nodes: BTreeMap<_, _> = graph.nodes.iter().map(|n| (&n.key, n)).collect();
    let mut visits = Vec::new();
    let mut seen = BTreeSet::new();
    for (&id, node) in &nodes {
        if seed(node) {
            seen.insert(id);
            visits.push(Visit {
                node,
                via: None,
                depth: 0,
            });
        }
    }

    // Containment is not a dependency. Following defines would for example
    // connect unrelated actions through their controller.
    let mut incoming: BTreeMap<_, Vec<&Edge>> = BTreeMap::new();
    for edge in &graph.edges {
        if edge.edge_kind != "defines" {
            incoming.entry(&edge.to).or_default().push(edge);
        }
    }
    for edges in incoming.values_mut() {
        edges.sort_by_key(|e| (&e.from, e.line, &e.edge_kind));
    }

    let mut parent = 0;
    while parent < visits.len() {
        let target = &visits[parent];
        let depth = target.depth + 1;
        for edge in incoming.get(&target.node.key).into_iter().flatten() {
            let Some(node) = nodes.get(&edge.from) else {
                continue;
            };
            if node.file.is_empty() || !seen.insert(&edge.from) {
                continue;
            }
            visits.push(Visit {
                node,
                via: Some((edge, parent)),
                depth,
            });
        }
        parent += 1;
    }
    visits
}

pub(super) fn trace(graph: &ProjectGraph, seed: impl Fn(&Node) -> bool) -> Value {
    let visits = walk(graph, seed);
    let mut sources = BTreeSet::new();
    let mut routes = BTreeSet::new();
    let mut dependents = Vec::new();
    for visit in &visits {
        let node = visit.node;
        if node.kind == "route" {
            routes.insert(&node.name);
        }
        if let Some((edge, parent)) = visit.via {
            let target = visits[parent].node;
            dependents.push(json!({
                "file":node.file, "line":node.line, "kind":node.kind,
                "symbol":node.qualified_name, "name":node.name, "depth":visit.depth,
                "via":{"kind":edge.edge_kind,"line":edge.line,
                       "file":target.file,"symbol":target.qualified_name,"name":target.name}
            }));
        } else {
            sources.insert(&node.file);
        }
    }
    let complete = graph.parse_failures.is_empty();
    json!({
        "schema":1,"sources":sources,"routes":routes,"status":if complete {"ok"} else {"incomplete"},
        "exit":if complete {0} else {2},"dependents":dependents,
        "parse_failures":graph.parse_failures,"unresolved_calls":graph.unresolved_calls
    })
}

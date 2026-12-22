//! A source-free projection of the local graph for development tools.
use super::*;
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn run(args: &[&str]) -> Result<Value> {
    let (scope, file) = match args {
        ["symbol", rest @ ..] => return symbol::run(rest),
        ["tests", rest @ ..] => return test_map::run(rest),
        ["security"] => return security::run(false),
        ["security", "--summary"] => return security::run(true),
        ["security", ..] => return Err("invalid_security_scope"),
        ["route", method, path] => return route::run(method, path),
        ["route", ..] => return Err("expected_method_and_path"),
        ["model", name] => return model::run(name),
        ["model", ..] => return Err("expected_model_name"),
        ["app"] => ("app", None),
        ["app", "--summary"] => ("summary", None),
        ["app", "--file", path] => ("file", Some(source_path(path)?)),
        _ => return Err("expected_app_or_scope"),
    };
    let (graph, links) = current_graph(file)?;
    if graph.file_hashes.is_empty() {
        return Err("no_project_sources");
    }
    let mut kinds = BTreeMap::new();
    let mut relations = BTreeMap::new();
    let mut roles = BTreeMap::new();
    let mut selected = BTreeSet::new();
    for node in &graph.nodes {
        *kinds.entry(&node.kind).or_insert(0usize) += 1;
        if matches!(node.kind.as_str(), "file" | "view") && !node.role.is_empty() {
            *roles.entry(&node.role).or_insert(0usize) += 1;
        }
        if file == Some(node.file.as_str()) {
            selected.insert(&node.key);
        }
    }
    if file.is_some() && selected.is_empty() {
        return Err("unindexed_source");
    }
    let mut included = selected.clone();
    let mut edges = Vec::new();
    for edge in &graph.edges {
        *relations.entry(&edge.edge_kind).or_insert(0usize) += 1;
        if scope == "app" || selected.contains(&edge.from) || selected.contains(&edge.to) {
            included.insert(&edge.from);
            included.insert(&edge.to);
            edges.push(edge);
        }
    }
    let complete = graph.parse_failures.is_empty();
    let mut report = json!({
        "schema":1,"scope":scope,"file":file,"exit":if complete {0} else {2},
        "status":if complete {"ok"} else {"incomplete"},
        "summary":{"files":graph.file_hashes.len(),"files_by_role":roles,
                   "nodes":graph.nodes.len(),"nodes_by_kind":kinds,
                   "edges":graph.edges.len(),"edges_by_kind":relations},
        "unresolved_calls":graph.unresolved_calls,"skipped_links":links,
        "parse_failures":graph.parse_failures
    });
    if scope != "summary" {
        let nodes: Vec<_> = graph
            .nodes
            .iter()
            .filter(|n| scope == "app" || included.contains(&n.key))
            .collect();
        attach_graph(&mut report, nodes, edges);
    }
    Ok(report)
}

pub(super) fn attach_graph(
    report: &mut Value,
    mut nodes: Vec<&solilang::graph::Node>,
    mut edges: Vec<&solilang::graph::Edge>,
) {
    edges.sort_by_key(|e| (&e.from, &e.to, &e.edge_kind, &e.relation, &e.file, e.line));
    nodes.sort_by_key(|n| &n.key);
    // Keep signatures, comments, snippets and embeddings out of the protocol.
    report["nodes"] = Value::Array(
        nodes
            .iter()
            .map(|n| {
                json!({
                    "key":n.key,"kind":n.kind,"name":n.name,"qualified_name":n.qualified_name,
                    "role":n.role,"file":n.file,"line":n.line
                })
            })
            .collect(),
    );
    report["edges"] = json!(edges);
}

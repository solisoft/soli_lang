//! Static reachability for a single literal HTTP route.
use super::*;
use solilang::graph::Edge;
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn run(method: &str, path: &str) -> Result<Value> {
    let method = method.to_ascii_uppercase();
    if !matches!(method.as_str(), "GET" | "POST" | "PUT" | "PATCH" | "DELETE") {
        return Err("unsupported_method");
    }
    if !path.starts_with('/') || path.contains(['?', '#']) {
        return Err("expected_route_pattern");
    }
    let mut lines = vec![];
    let (graph, links) = local_graph(None, &mut |_, _, _| {}, &mut |r, line| {
        if r.method == method && r.path == path {
            lines.push(line);
        }
    })?;
    let [line] = lines.as_slice() else {
        return Err(if lines.is_empty() {
            "route_not_found"
        } else {
            "ambiguous_route"
        });
    };
    let name = format!("{method} {path}");
    let root = graph
        .nodes
        .iter()
        .find(|n| n.kind == "route" && n.name == name)
        .ok_or("route_not_found")?;
    let nodes: BTreeMap<_, _> = graph.nodes.iter().map(|n| (&n.key, n)).collect();
    let mut outgoing: BTreeMap<_, Vec<&Edge>> = BTreeMap::new();
    let mut owners = BTreeMap::new();
    let mut models = BTreeSet::new();
    for edge in &graph.edges {
        match edge.edge_kind.as_str() {
            "defines" => {
                owners.insert(&edge.to, &edge.from);
            }
            "stored_in" => {
                models.insert(&edge.from);
            }
            "routes_to" | "calls" | "instantiates" | "renders" | "reads" | "writes"
            | "redirects" => {
                outgoing.entry(&edge.from).or_default().push(edge);
            }
            _ => {}
        }
    }

    // The builder falls back to the controller itself for a missing action.
    // Do not mistake this for a resolved request handler.
    let action = outgoing
        .get(&root.key)
        .into_iter()
        .flatten()
        .find(|e| e.edge_kind == "routes_to")
        .map(|e| nodes[&e.to])
        .filter(|n| matches!(n.kind.as_str(), "function" | "method"));
    let mut stack = vec![&root.key];
    let mut reached = BTreeSet::new();
    let mut edges = Vec::new();
    let mut used_models = BTreeSet::new();
    let mut views = BTreeSet::new();
    let mut reads = BTreeSet::new();
    let mut writes = BTreeSet::new();
    let mut redirects = BTreeSet::new();
    while let Some(key) = stack.pop() {
        if !reached.insert(key) {
            continue;
        }
        let node = nodes[key];
        if node.kind == "view" {
            views.insert(&node.qualified_name);
        }
        let owner = owners.get(key).copied().unwrap_or(key);
        if models.contains(key) {
            used_models.insert(&node.qualified_name);
        } else if models.contains(owner) {
            used_models.insert(&nodes[owner].qualified_name);
        }
        // A redirect is a new request. Show its destination only.
        if node.kind == "route" && key != &root.key {
            continue;
        }
        for &edge in outgoing.get(key).into_iter().flatten() {
            let target = nodes[&edge.to];
            match edge.edge_kind.as_str() {
                "reads" => {
                    reads.insert(&target.name);
                }
                "writes" => {
                    writes.insert(&target.name);
                }
                "redirects" => {
                    redirects.insert(&target.name);
                }
                _ => {}
            }
            edges.push(edge);
            stack.push(&edge.to);
        }
    }
    let complete = action.is_some() && graph.parse_failures.is_empty();
    let mut report = json!({
        "schema":1,"scope":"route","status":if complete {"ok"} else {"incomplete"},
        "exit":if complete {0} else {2},
        "route":{"method":method,"path":path,"handler":root.qualified_name,"file":root.file,"line":line},
        "action":action.map(|a|json!({"key":a.key,"symbol":a.qualified_name,"file":a.file,"line":a.line})),
        "models":used_models,"views":views,"reads":reads,"writes":writes,"redirects":redirects,
        "parse_failures":graph.parse_failures,"unresolved_calls":graph.unresolved_calls,"skipped_links":links
    });
    if action.is_none() {
        report["reason"] = json!("unresolved_action");
    }
    inspect::attach_graph(
        &mut report,
        reached.into_iter().map(|id| nodes[id]).collect(),
        edges,
    );
    Ok(report)
}

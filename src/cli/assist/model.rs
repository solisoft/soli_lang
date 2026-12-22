//! Model declarations and graph evidence, without loading the application.
use super::*;
use solilang::ast::{expr::Argument, ClassDecl, Expr, ExprKind, StmtKind};
use solilang::graph::builder::{association_target, literal_options};
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn run(name: &str) -> Result<Value> {
    if name
        .split("::")
        .any(|s| s.is_empty() || !s.chars().all(|c| c.is_alphanumeric() || c == '_'))
    {
        return Err("invalid_model_name");
    }
    let mut matches = Vec::new();
    let (graph, links) = graph_with_programs(None, &mut |file, _, program| {
        for stmt in &program.statements {
            let stmt = match &stmt.kind {
                StmtKind::Export(inner) => inner.as_ref(),
                _ => stmt,
            };
            let StmtKind::Class(class) = &stmt.kind else {
                continue;
            };
            let mut parts = name.split("::");
            if parts.next() != Some(class.name.as_str()) {
                continue;
            }
            if let Some(decl) = parts.try_fold(class.as_ref(), |parent, part| {
                parent.nested_classes.iter().find(|c| c.name == part)
            }) {
                matches.push((file.to_owned(), decl.clone()));
            }
        }
    })?;
    let [(file, decl)] = matches.as_slice() else {
        return Err(if matches.is_empty() {
            "model_not_found"
        } else {
            "ambiguous_model"
        });
    };
    let nodes: BTreeMap<_, _> = graph.nodes.iter().map(|n| (&n.key, n)).collect();
    let model = graph
        .nodes
        .iter()
        .find(|n| {
            n.file == *file
                && n.qualified_name == name
                && matches!(n.kind.as_str(), "model" | "class")
        })
        .ok_or("not_a_model")?;
    let mut owned = BTreeSet::from([&model.key]);
    let mut collection = None;
    for edge in graph.edges.iter().filter(|e| e.from == model.key) {
        match edge.edge_kind.as_str() {
            "stored_in" => collection = Some(&nodes[&edge.to].name),
            "defines" => {
                owned.insert(&edge.to);
            }
            _ => {}
        }
    }
    let collection = collection.ok_or("not_a_model")?;
    let mut report = impact::trace(&graph, |n| owned.contains(&n.key));
    let mut outgoing = Vec::new();
    for edge in &graph.edges {
        if owned.contains(&edge.from)
            && !owned.contains(&edge.to)
            && !matches!(edge.edge_kind.as_str(), "stored_in" | "inherits")
        {
            let target = nodes[&edge.to];
            outgoing.push(
                json!({"from":nodes[&edge.from].qualified_name,"kind":edge.edge_kind,
                "target":target.qualified_name,"file":target.file,"line":edge.line}),
            );
        }
    }
    outgoing.sort_by_cached_key(Value::to_string);
    report["model"] = metadata(decl, name, file, collection);
    report["dependencies"] = json!(outgoing);
    report["skipped_links"] = json!(links);
    Ok(report)
}

pub(super) fn literal(expr: &Expr) -> Option<&str> {
    match &expr.kind {
        ExprKind::StringLiteral(s) | ExprKind::Symbol(s) => Some(s),
        _ => None,
    }
}

fn metadata(decl: &ClassDecl, name: &str, file: &str, collection: &str) -> Value {
    let mut attributes = BTreeMap::new();
    let mut callbacks = vec![];
    let mut associations = vec![];
    let mut validations = vec![];
    let mut methods = vec![];
    let mut table = None;
    for f in decl.fields.iter().filter(|f| !f.is_static && !f.is_const) {
        attributes.insert(f.name.clone(),json!({"evidence":"declared","line":f.span.line,
            "type":f.type_annotation.as_ref().map(ToString::to_string),"has_default":f.initializer.is_some()}));
    }
    for stmt in &decl.class_statements {
        let StmtKind::Expression(expr) = &stmt.kind else {
            continue;
        };
        let ExprKind::Call { callee, arguments } = &expr.kind else {
            continue;
        };
        let ExprKind::Variable(kind) = &callee.kind else {
            continue;
        };
        let first = match arguments.first() {
            Some(Argument::Positional(e)) => literal(e),
            _ => None,
        };
        let line = expr.span.line;
        match kind.as_str() {
            "table" => table = first,
            "validates" => {
                let rules: BTreeSet<_> = literal_options(arguments).map(|(key, _)| key).collect();
                validations.push(json!({"attribute":first,"rules":rules,"line":line}));
                if let Some(field) = first {
                    attributes
                        .entry(field.to_owned())
                        .or_insert_with(|| json!({"evidence":"validated","line":line}));
                }
            }
            "has_many" | "belongs_to" | "has_one" | "has_and_belongs_to_many" => {
                let target = first.and_then(|assoc| association_target(assoc, arguments));
                let options: BTreeMap<_, _> = literal_options(arguments)
                    .filter(|(k, _)| {
                        matches!(
                            *k,
                            "foreign_key"
                                | "through"
                                | "source"
                                | "dependent"
                                | "as"
                                | "polymorphic"
                        )
                    })
                    .filter_map(|(k, v)| match v.kind {
                        ExprKind::BoolLiteral(b) => Some((k, json!(b))),
                        _ => literal(v).map(|s| (k, json!(s))),
                    })
                    .collect();
                associations.push(
                    json!({"kind":kind,"name":first,"target":target,"options":options,"line":line}),
                );
            }
            "before_save" | "after_save" | "before_create" | "after_create" | "before_update"
            | "after_update" | "before_delete" | "after_delete" | "after_commit" => {
                callbacks.push(json!({"event":kind,"method":first,"line":line}));
            }
            _ => {}
        }
    }
    for m in &decl.methods {
        methods.push(json!({"name":m.name,"static":m.is_static,"line":m.span.line}));
    }
    let bodies = decl.constructor.iter().map(|c| &c.body).chain(
        decl.methods
            .iter()
            .filter(|m| !m.is_static)
            .map(|m| &m.body),
    );
    for body in bodies {
        solilang::ast::walk::walk_stmts(body, &mut |_| {}, &mut |e| {
            let mut record = |name: &str| {
                attributes
                    .entry(name.to_owned())
                    .or_insert_with(|| json!({"evidence":"assigned","line":e.span.line}));
            };
            match &e.kind {
                ExprKind::Assign { target, .. } | ExprKind::CompoundAssign { target, .. } => {
                    if let ExprKind::Member { object, name } = &target.kind {
                        if matches!(object.kind, ExprKind::This) {
                            record(name);
                        }
                    }
                }
                ExprKind::Call { callee, arguments } => {
                    let ExprKind::Member { object, name } = &callee.kind else {
                        return;
                    };
                    if matches!(object.kind, ExprKind::This)
                        && matches!(name.as_str(), "save" | "update")
                        && matches!(arguments.as_slice(), [Argument::Positional(_)])
                    {
                        for (field, _) in literal_options(arguments) {
                            record(field);
                        }
                    }
                }
                _ => {}
            }
        });
    }
    json!({"name":name,"file":file,"line":decl.span.line,"superclass":decl.superclass,
        "collection":collection,"table":table,"attributes":attributes,"methods":methods,
        "callbacks":callbacks,"associations":associations,"validations":validations})
}

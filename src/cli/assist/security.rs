//! Local declaration inventory. No policy, middleware or application code is run.
use super::{model::literal, *};
use solilang::ast::{expr::Argument, walk, ClassDecl, Expr, ExprKind, Program, Stmt, StmtKind};
use solilang::graph::{Edge, ProjectGraph};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default)]
struct Inventory {
    middleware: Vec<Value>,
    policies: Vec<Value>,
    hooks: Vec<Value>,
    hook_calls: usize,
    protections: BTreeMap<String, Value>,
    // Key by source location so same-named actions in other files stay separate.
    calls: BTreeMap<(String, u32), Vec<Value>>,
    scopes: BTreeMap<usize, BTreeSet<String>>,
    dynamic_scopes: BTreeSet<u32>,
}

pub(super) fn bare_call(e: &Expr) -> Option<(&str, &[Argument])> {
    let ExprKind::Call { callee, arguments } = &e.kind else {
        return None;
    };
    let ExprKind::Variable(name) = &callee.kind else {
        return None;
    };
    Some((name, arguments))
}

// Never serialize arbitrary expressions, messages, credentials or defaults.
fn identifier(e: &Expr) -> Option<&str> {
    literal(e).filter(|s| !s.is_empty() && s.chars().all(|c| c.is_alphanumeric() || c == '_'))
}

impl Inventory {
    fn program(&mut self, file: &str, source: &str, program: &Program) {
        if file == "config/routes.sl" {
            walk::walk_program(program, &mut |_| {}, &mut |e| self.scope(e));
            return;
        }
        if Path::new(file).parent() == Some(Path::new("app/middleware")) {
            for (name, order, global_only, scope_only) in
                solilang::serve::extract_middleware_functions(source)
            {
                self.middleware
                    .push(json!({"name":name,"order":order,"global_only":global_only,
                    "scope_only":scope_only,"file":file}));
            }
        }
        for stmt in &program.statements {
            let stmt = match &stmt.kind {
                StmtKind::Export(inner) => inner.as_ref(),
                _ => stmt,
            };
            match &stmt.kind {
                StmtKind::Class(class) => self.class(file, &class.name, class),
                StmtKind::Function(f) => self.body(file, f.span.line, &f.body),
                _ => {}
            }
        }
    }

    fn scope(&mut self, expr: &Expr) {
        let Some(("middleware", args)) = bare_call(expr) else {
            return;
        };
        let Some(Argument::Positional(arg)) = args.first() else {
            return;
        };
        let names = match &arg.kind {
            ExprKind::Array(items) => items.as_slice(),
            _ => std::slice::from_ref(arg),
        };
        let known: BTreeSet<_> = names
            .iter()
            .filter_map(identifier)
            .map(str::to_owned)
            .collect();
        if names.iter().any(|e| identifier(e).is_none()) {
            self.dynamic_scopes.insert(expr.span.line);
        }
        for block in &args[1..] {
            let (Argument::Positional(body) | Argument::Block(body)) = block else {
                continue;
            };
            let ExprKind::Lambda { body, .. } = &body.kind else {
                continue;
            };
            walk::walk_stmts(body, &mut |_| {}, &mut |call| {
                if matches!(
                    bare_call(call),
                    Some(("get" | "post" | "put" | "patch" | "delete", _))
                ) {
                    self.scopes
                        .entry(call.span.line as usize)
                        .or_default()
                        .extend(known.iter().cloned());
                }
            });
        }
    }

    // Filtered hooks are desugared into calls with the lambda as the last
    // argument. An unfiltered hook is an assignment to this.before_action.
    fn hook(&mut self, file: &str, controller: &str, expr: &Expr) {
        let (target, filters, body) = match &expr.kind {
            ExprKind::Assign { target, value } => (target.as_ref(), &[][..], value.as_ref()),
            ExprKind::Call { callee, arguments } => {
                let Some((Argument::Positional(body), filters)) = arguments.split_last() else {
                    return;
                };
                (callee.as_ref(), filters, body)
            }
            _ => return,
        };
        let ExprKind::Member { object, name } = &target.kind else {
            return;
        };
        if name != "before_action" || !matches!(object.kind, ExprKind::This) {
            return;
        }
        let actions: Option<Vec<_>> = filters
            .iter()
            .map(|arg| match arg {
                Argument::Positional(e) => identifier(e),
                _ => None,
            })
            .collect();
        let calls = match &body.kind {
            ExprKind::Lambda { body, .. } => Some(helper_calls(file, body)),
            _ => None,
        };
        self.hook_calls += calls.as_ref().map_or(0, Vec::len);
        self.hooks.push(
            json!({"controller":controller,"file":file,"line":expr.span.line,
            "actions":actions,"helper_calls":calls}),
        );
    }

    fn class(&mut self, file: &str, name: &str, class: &ClassDecl) {
        if file.starts_with("app/controllers/") {
            if let Some(block) = &class.static_block {
                for stmt in block {
                    if let StmtKind::Expression(expr) = &stmt.kind {
                        self.hook(file, name, expr);
                    }
                }
            }
        }
        if file.starts_with("app/policies/") || class.superclass.as_deref() == Some("Policy") {
            let predicates: Vec<_> = class
                .methods
                .iter()
                .filter(|m| m.name.ends_with('?'))
                .map(|m| &m.name)
                .collect();
            self.policies.push(
                json!({"name":name,"file":file,"line":class.span.line,"predicates":predicates}),
            );
        }
        let mut encrypted = BTreeSet::new();
        let mut redacted = BTreeSet::new();
        for stmt in &class.class_statements {
            if let StmtKind::Expression(expr) = &stmt.kind {
                if let Some(("encrypts", args)) = bare_call(expr) {
                    for arg in args {
                        if let Argument::Positional(e) = arg {
                            encrypted.extend(identifier(e));
                        }
                    }
                }
            }
        }
        for m in &class.methods {
            self.body(file, m.span.line, &m.body);
            if m.is_static && m.name == "audit_redacted" {
                if let Some(StmtKind::Return(Some(e)) | StmtKind::Expression(e)) =
                    m.body.last().map(|s| &s.kind)
                {
                    if let ExprKind::Array(items) = &e.kind {
                        redacted.extend(items.iter().filter_map(identifier));
                    }
                }
            }
        }
        if !encrypted.is_empty() || !redacted.is_empty() {
            self.protections.insert(
                name.to_owned(),
                json!({"file":file,"line":class.span.line,
                "encrypts":encrypted,"audit_redacted":redacted}),
            );
        }
        for nested in &class.nested_classes {
            self.class(file, &format!("{name}::{}", nested.name), nested);
        }
    }

    fn body(&mut self, file: &str, line: u32, body: &[Stmt]) {
        let calls = helper_calls(file, body);
        if !calls.is_empty() {
            self.calls.insert((file.to_owned(), line), calls);
        }
    }
}

fn helper_calls(file: &str, body: &[Stmt]) -> Vec<Value> {
    let mut calls = Vec::new();
    walk::walk_stmts(body, &mut |_| {}, &mut |e| {
        let Some((helper, _)) = bare_call(e) else {
            return;
        };
        if matches!(
            helper,
            "authorize"
                | "policy_for"
                | "forbidden"
                | "signed_in?"
                | "current_user"
                | "authenticate"
                | "authenticate_api_token"
                | "require_second_factor"
        ) {
            calls.push(json!({"helper":helper,"file":file,"line":e.span.line}));
        }
    });
    calls
}

pub(super) fn run(summary: bool) -> Result<Value> {
    let mut inventory = Inventory::default();
    let mut declarations = Vec::new();
    let (graph, links) = local_graph(
        None,
        &mut |file, source, p| inventory.program(file, source, p),
        &mut |route, line| declarations.push((format!("{} {}", route.method, route.path), line)),
    )?;
    if graph.file_hashes.is_empty() {
        return Err("no_project_sources");
    }
    // Route nodes are interned by method and path. Never merge evidence
    // from two declarations into a single apparent control.
    let mut unique = BTreeSet::new();
    let mut duplicates = BTreeSet::new();
    for (name, _) in &declarations {
        if !unique.insert(name) {
            duplicates.insert(name.clone());
        }
    }
    let complete = graph.parse_failures.is_empty() && duplicates.is_empty();
    let mut result = json!({"schema":1,"scope":"security","analysis":"static_declarations",
        "status":if complete {"ok"} else {"incomplete"},"exit":if complete {0} else {2},
        "summary":{"routes":declarations.len(),"middleware":inventory.middleware.len(),
        "before_actions":inventory.hooks.len(),"policies":inventory.policies.len(),"models_with_protections":inventory.protections.len(),
        "helper_calls":inventory.hook_calls + inventory.calls.values().map(Vec::len).sum::<usize>()},
        "ambiguous_routes":duplicates,"parse_failures":graph.parse_failures,"skipped_links":links,
        "dynamic_middleware_lines":inventory.dynamic_scopes,"unresolved_calls":graph.unresolved_calls});
    if !summary {
        declarations.retain(|(name, _)| !duplicates.contains(name));
        result["routes"] = route_reports(&graph, &inventory, &declarations);
        result["function_calls"] = json!(inventory.calls.values().flatten().collect::<Vec<_>>());
        result["middleware"] = json!(inventory.middleware);
        result["before_actions"] = json!(inventory.hooks);
        result["policies"] = json!(inventory.policies);
        result["model_protections"] = json!(inventory.protections);
    }
    Ok(result)
}

fn route_reports(
    graph: &ProjectGraph,
    inventory: &Inventory,
    declarations: &[(String, usize)],
) -> Value {
    let nodes: BTreeMap<_, _> = graph.nodes.iter().map(|n| (&n.key, n)).collect();
    let routes: BTreeMap<_, _> = graph
        .nodes
        .iter()
        .filter(|n| n.kind == "route")
        .map(|n| (&n.name, n))
        .collect();
    let mut outgoing: BTreeMap<_, Vec<&Edge>> = BTreeMap::new();
    let mut protected = BTreeSet::new();
    for e in &graph.edges {
        if e.edge_kind == "stored_in"
            && inventory
                .protections
                .contains_key(&nodes[&e.from].qualified_name)
        {
            protected.insert(&e.to);
        }
        if matches!(
            e.edge_kind.as_str(),
            "routes_to" | "calls" | "reads" | "writes"
        ) {
            outgoing.entry(&e.from).or_default().push(e);
        }
    }
    let mut reports = vec![];
    for (name, line) in declarations {
        let Some(route) = routes.get(name) else {
            continue;
        };
        let action_resolved = outgoing.get(&route.key).into_iter().flatten().any(|e| {
            e.edge_kind == "routes_to"
                && matches!(nodes[&e.to].kind.as_str(), "function" | "method")
        });
        let mut stack = vec![&route.key];
        let mut seen = BTreeSet::new();
        let mut calls: Vec<&Value> = vec![];
        let mut reads = BTreeSet::new();
        let mut writes = BTreeSet::new();
        while let Some(key) = stack.pop() {
            if !seen.insert(key) {
                continue;
            }
            let node = nodes[key];
            if matches!(node.kind.as_str(), "method" | "function") {
                if let Some(found) = inventory.calls.get(&(node.file.clone(), node.line)) {
                    calls.extend(found);
                }
            }
            for e in outgoing.get(key).into_iter().flatten() {
                match e.edge_kind.as_str() {
                    "calls" | "routes_to" => stack.push(&e.to),
                    "reads" if protected.contains(&e.to) => {
                        reads.insert(&nodes[&e.to].name);
                    }
                    "writes" if protected.contains(&e.to) => {
                        writes.insert(&nodes[&e.to].name);
                    }
                    _ => {}
                }
            }
        }
        reports.push(json!({"route":name,"handler":route.qualified_name,"line":line,"action_resolved":action_resolved,
            "scoped_middleware":inventory.scopes.get(line).cloned().unwrap_or_default(),
            "helper_calls":calls,"protected_collection_reads":reads,"protected_collection_writes":writes}));
    }
    Value::Array(reports)
}

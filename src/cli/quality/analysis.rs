use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use solilang::ast::{Body, ClassDecl, ExprKind, Parameter, StmtKind};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

type Graph = BTreeMap<String, BTreeSet<String>>;

// An active vertex is on the current DFS path. Iterate explicitly so deep
// dependency chains don't consume the application's call stack.
pub fn cycles(graph: &Graph) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut active = BTreeMap::new();
    let mut errors = vec![];
    for root in graph.keys() {
        if !seen.insert(root) {
            continue;
        }
        let mut path = vec![(root, graph[root].iter())];
        active.insert(root, 0);
        while let Some((node, edges)) = path.last_mut() {
            if let Some(next) = edges.next() {
                if let Some(&start) = active.get(next) {
                    let mut trace: Vec<_> = path[start..].iter().map(|(n, _)| n.as_str()).collect();
                    trace.push(next);
                    errors.push(format!("domain cycle: {}", trace.join(" -> ")));
                } else if seen.insert(next) {
                    active.insert(next, path.len());
                    path.push((next, graph[next].iter()));
                }
            } else {
                active.remove(node);
                path.pop();
            }
        }
    }
    errors
}

#[derive(Default)]
pub struct Audit {
    pub contracts: BTreeMap<String, Value>,
    pub duplicates: Vec<String>,
    pub complexity: Vec<String>,
    pub functions: usize,
    mirrors: HashMap<String, String>,
    signatures: HashMap<String, (usize, [u8; 32])>,
    seen: HashMap<[u8; 32], String>,
    blocks: HashMap<[u8; 32], String>,
}

// Keep literal values, member names and operators. Only rename local bindings
// and their variable references, preserving the relationships between them.
fn normalize(v: &mut Value, locals: &HashMap<String, String>, depth: usize) {
    match v {
        Value::Array(values) => {
            for x in values {
                normalize(x, locals, depth)
            }
        }
        Value::Object(obj) => {
            obj.remove("span");
            obj.remove("source_path");
            // The iterable sees the enclosing bindings. The loop variables
            // shadow them only in the body, even in nested loops.
            if let Some(Value::Object(fields)) = obj.get_mut("For") {
                if let Some(iterable) = fields.get_mut("iterable") {
                    normalize(iterable, locals, depth)
                }
                let mut scope = locals.clone();
                for key in ["variable", "index_variable"] {
                    if let Some(Value::String(id)) = fields.get_mut(key) {
                        let slot = format!("#loop{depth}.{key}");
                        scope.insert(std::mem::replace(id, slot.clone()), slot);
                    }
                }
                if let Some(body) = fields.get_mut("body") {
                    normalize(body, &scope, depth + 1)
                }
                return;
            }
            for key in ["Let", "Const", "Variable"] {
                if let Some(item) = obj.get_mut(key) {
                    let name = if key == "Variable" {
                        Some(item)
                    } else {
                        item.get_mut("name")
                    };
                    if let Some(Value::String(id)) = name {
                        if let Some(alias) = locals.get(id) {
                            id.clone_from(alias);
                        }
                    }
                }
            }
            for child in obj.values_mut() {
                normalize(child, locals, depth)
            }
        }
        _ => {}
    }
}

impl Audit {
    pub fn new(settings: &super::Quality) -> super::Result<Self> {
        let mut audit = Self::default();
        for [left, right] in &settings.mirrored_functions {
            for (id, peer) in [(left, right), (right, left)] {
                if audit.mirrors.insert(id.clone(), peer.clone()).is_some() {
                    return Err(format!("mirrored_functions: {id} appears more than once").into());
                }
            }
        }
        Ok(audit)
    }

    pub fn mirror_issues(&self, settings: &super::Quality) -> Vec<String> {
        let mut issues = Vec::new();
        for [left, right] in &settings.mirrored_functions {
            match (self.signatures.get(left), self.signatures.get(right)) {
                (Some(a), Some(b)) if a != b => {
                    issues.push(format!("mirrored functions differ: {left} and {right}"))
                }
                (Some(_), Some(_)) => {}
                _ => {
                    for id in [left, right] {
                        if !self.signatures.contains_key(id) {
                            issues.push(format!("mirrored function not found: {id}"))
                        }
                    }
                }
            }
        }
        issues
    }

    pub fn file(
        &mut self,
        path: &Path,
        program: &solilang::ast::Program,
        settings: &super::Quality,
    ) -> super::Result<()> {
        for stmt in &program.statements {
            let stmt = match &stmt.kind {
                StmtKind::Export(inner) => inner.as_ref(),
                _ => stmt,
            };
            match &stmt.kind {
                StmtKind::Class(class) => self.class(path, class, &class.name, settings)?,
                StmtKind::Function(f) => {
                    self.function(path, f.span.line, &f.name, &f.params, &f.body, settings)?
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn class(
        &mut self,
        path: &Path,
        c: &ClassDecl,
        name: &str,
        settings: &super::Quality,
    ) -> super::Result<()> {
        if c.is_struct {
            let mut fields = BTreeMap::new();
            for f in &c.fields {
                let ty = f
                    .type_annotation
                    .as_ref()
                    .ok_or("missing struct field type")?;
                let required = f.initializer.is_none()
                    && !matches!(ty.kind, solilang::ast::TypeKind::Nullable(_));
                fields.insert(&f.name, json!({"type":ty.to_string(),"required":required}));
            }
            if self.contracts.insert(name.into(), json!(fields)).is_some() {
                return Err(format!("duplicate contract {name}").into());
            }
            return Ok(());
        }
        for m in &c.methods {
            self.function(
                path,
                m.span.line,
                &format!("{name}.{}", m.name),
                &m.params,
                &m.body,
                settings,
            )?;
        }
        for nested in &c.nested_classes {
            self.class(path, nested, &format!("{name}::{}", nested.name), settings)?;
        }
        Ok(())
    }

    fn function(
        &mut self,
        path: &Path,
        line: u32,
        name: &str,
        params: &[Parameter],
        body: &Body,
        settings: &super::Quality,
    ) -> super::Result<()> {
        self.functions += 1;
        let location = format!("{}:{line} {name}", path.display());
        let id = format!("{}#{name}", path.to_string_lossy().replace('\\', "/"));
        let peer = self.mirrors.get(&id);
        let width = settings.min_duplicate_statements;
        let min_body = settings.min_duplicate_body_statements.unwrap_or(width);
        let mut locals = HashMap::new();
        let mut bind = |id: &str| {
            let i = locals.len();
            locals
                .entry(id.to_owned())
                .or_insert_with(|| format!("#{i}"));
        };
        for param in params {
            bind(&param.name)
        }
        let mut score = 1;
        let mut size = 0;
        solilang::ast::walk::walk_stmts(
            body,
            &mut |s| {
                size += 1;
                match &s.kind {
                    StmtKind::Let { name, .. } | StmtKind::Const { name, .. } => bind(name),
                    StmtKind::If { .. }
                    | StmtKind::Unless { .. }
                    | StmtKind::While { .. }
                    | StmtKind::For { .. }
                    | StmtKind::Try { .. }
                    | StmtKind::Case { .. } => score += 1,
                    _ => {}
                }
            },
            &mut |_| {},
        );
        if score > settings.max_complexity {
            self.complexity.push(format!(
                "{location}: complexity {score} exceeds {}",
                settings.max_complexity
            ))
        }
        if peer.is_none() && size < min_body && body.len() < width {
            return Ok(());
        }
        // Soli also introduces locals by assignment without a let keyword.
        solilang::ast::walk::walk_stmts(body, &mut |_| {}, &mut |e| {
            if let ExprKind::Assign { target, .. } = &e.kind {
                if let ExprKind::Variable(id) = &target.kind {
                    bind(id)
                }
            }
        });
        let mut value = serde_json::to_value(body)?;
        normalize(&mut value, &locals, 0);
        let key: [u8; 32] = Sha256::digest(serde_json::to_vec(&value)?).into();
        if let Some(peer) = peer {
            let signature = (params.len(), key);
            if self.signatures.insert(id.clone(), signature).is_some() {
                return Err(format!("ambiguous mirrored function: {id}").into());
            }
            // Index the first copy normally. Only its exact partner is
            // exempt, so a third copy still produces a diagnostic.
            if self.signatures.get(peer) == Some(&signature) {
                return Ok(());
            }
        }
        if size >= min_body {
            if let Some(first) = self.seen.get(&key) {
                self.duplicates
                    .push(format!("{location}: duplicate body of {first}"));
                return Ok(());
            }
            self.seen.insert(key, location.clone());
        }
        // Fingerprint contiguous statement runs even when the enclosing
        // methods differ. Hash each subtree only once.
        if let Some(statements) = value.as_array().filter(|s| s.len() >= width) {
            let hashes = statements
                .iter()
                .map(|stmt| serde_json::to_vec(stmt).map(Sha256::digest))
                .collect::<std::result::Result<Vec<_>, _>>()?;
            let mut last_match = None;
            for (offset, block) in hashes.windows(width).enumerate() {
                let mut digest = Sha256::new();
                for hash in block {
                    digest.update(hash)
                }
                let here = format!("{location} at line {}", body[offset].span.line);
                let key: [u8; 32] = digest.finalize().into();
                if let Some(first) = self.blocks.get(&key) {
                    if last_match.is_none_or(|end| offset >= end) {
                        self.duplicates
                            .push(format!("{here}: duplicate block of {first}"));
                    }
                    last_match = Some(offset + width);
                } else {
                    self.blocks.insert(key, here);
                }
            }
        }
        Ok(())
    }
}

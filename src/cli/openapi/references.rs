use solilang::{
    ast::{Program, TypeAnnotation, TypeKind},
    serve::openapi::contracts,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

#[derive(Default)]
pub struct References {
    names: BTreeSet<String>,
    uses: Vec<(PathBuf, usize, String)>,
    actions: BTreeMap<String, serde_json::Value>,
}

impl References {
    pub fn file(&mut self, path: &Path, source: &str, program: &Program) {
        for c in contracts::declarations(program) {
            self.names.insert(c.name.clone());
            for field in &c.fields {
                if let Some(ty) = &field.type_annotation {
                    self.field(path, ty)
                }
            }
        }
        if !path.components().any(|c| c.as_os_str() == "controllers") {
            return;
        }
        let mut lines = BTreeMap::new();
        for (i, line) in source.lines().enumerate() {
            if let Some(comment) = line.trim_start().strip_prefix('#') {
                let mut words = comment.split_whitespace();
                let tag = match words.next() {
                    Some("@body") => "body",
                    Some("@response") => words.next().unwrap_or_default(),
                    _ => continue,
                };
                if let Some(text) = words.next() {
                    lines.insert((tag, text), i + 1);
                }
            }
        }
        for (action, doc) in solilang::lint::api_docs::extract_action_docs(source) {
            if doc.hidden {
                continue;
            }
            for (tag, payload) in doc
                .body
                .iter()
                .map(|p| ("body", p))
                .chain(doc.responses.iter().map(|r| (r.code.as_str(), &r.payload)))
            {
                let Some(text) = payload.description.as_deref() else {
                    continue;
                };
                let Some((name, list)) = contracts::reference(text) else {
                    continue;
                };
                let key = format!(
                    "@{}/{}:{tag}",
                    path.to_string_lossy().replace('\\', "/"),
                    action
                );
                self.actions
                    .insert(key, serde_json::json!({"struct":name,"array":list}));
                // Keep standard HTTP descriptions like "Created" and "OK".
                let reason = tag
                    .parse::<u16>()
                    .ok()
                    .and_then(|code| hyper::StatusCode::from_u16(code).ok())
                    .and_then(|status| status.canonical_reason());
                if list
                    || reason != Some(name)
                        && !matches!(
                            name,
                            "JSON" | "String" | "Int" | "Bool" | "Float" | "Array" | "Hash"
                        )
                {
                    let line = lines.get(&(tag, text)).copied().unwrap_or(1);
                    self.uses.push((path.to_owned(), line, name.to_owned()));
                }
            }
        }
    }
    fn field(&mut self, path: &Path, ty: &TypeAnnotation) {
        match &ty.kind {
            TypeKind::Named(n)
                if !matches!(
                    n.as_str(),
                    "String" | "Int" | "Bool" | "Float" | "Hash" | "Array"
                ) =>
            {
                self.uses
                    .push((path.to_owned(), ty.span.line as usize, n.clone()))
            }
            TypeKind::Array(t) | TypeKind::Nullable(t) | TypeKind::Hash { value_type: t, .. } => {
                self.field(path, t)
            }
            TypeKind::Constrained(ty) => self.field(path, &ty.base),
            _ => {}
        }
    }
    pub fn unknown(&self) -> Vec<(PathBuf, usize, String)> {
        let mut issues: Vec<_> = self
            .uses
            .iter()
            .filter(|(_, _, name)| !self.names.contains(name))
            .cloned()
            .collect();
        issues.sort();
        issues.dedup();
        issues
    }
    pub fn in_app(root: &Path) -> Self {
        let mut index = Self::default();
        for path in solilang::check::source_files(&root.join("app")) {
            if solilang::app_layout::is_slice_spec(&path) {
                continue;
            }
            let Ok(source) = std::fs::read_to_string(&path) else {
                continue;
            };
            if !["struct ", "@body", "@response"]
                .iter()
                .any(|s| source.contains(s))
            {
                continue;
            }
            let Ok(tokens) = solilang::lexer::Scanner::new(&source).scan_tokens() else {
                continue;
            };
            if let Ok(program) = solilang::parser::Parser::new(tokens).parse() {
                index.file(&path, &source, &program)
            }
        }
        index
    }
    pub fn bindings(&self) -> impl Iterator<Item = (String, serde_json::Value)> + '_ {
        self.actions
            .iter()
            .filter(|(_, v)| v["struct"].as_str().is_some_and(|n| self.names.contains(n)))
            .map(|(k, v)| (k.clone(), v.clone()))
    }
}

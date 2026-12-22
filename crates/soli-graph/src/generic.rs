//! Generic file-chunk extractor for `soli graph build --ext …`: walks a
//! repository by file extension and chunk-embeds matched files into a
//! [`ProjectGraph`], reusing the same sync, embedding, and query machinery as
//! the Soli extractor.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::builder::md5_hex;
use crate::config::GraphConfig;
use crate::model::{sanitize_key, Edge, Node, ProjectGraph};

const MAX_SNIPPET: usize = 1200;
const MAX_TEXT: usize = 2000;

/// Build a chunk-indexed graph for arbitrary files matching `config`.
pub fn build_generic_graph(
    dir: &Path,
    config: &GraphConfig,
    on_progress: &mut dyn FnMut(usize, usize),
) -> Result<ProjectGraph, String> {
    if !dir.is_dir() {
        return Err(format!("Folder '{}' does not exist", dir.display()));
    }
    let mut files = Vec::new();
    gather(dir, dir, config, &mut files);
    files.sort();

    let mut builder = GenericBuilder::default();
    let total = files.len();
    for (index, path) in files.iter().enumerate() {
        on_progress(index + 1, total);
        let rel = relpath(dir, path);
        let Ok(source) = std::fs::read_to_string(path) else {
            continue;
        };
        builder.file_hashes.insert(rel.clone(), md5_hex(&source));
        builder.add_file(&rel, &source);
        builder.add_chunks(&rel, &source, config.chunk_lines);
    }

    Ok(builder.into_graph())
}

#[derive(Default)]
struct GenericBuilder {
    nodes: Vec<Node>,
    edges: Vec<Edge>,
    node_ids: HashSet<String>,
    id_to_key: HashMap<String, String>,
    used_keys: HashSet<String>,
    file_hashes: HashMap<String, String>,
}

impl GenericBuilder {
    fn intern(&mut self, id: &str, mut node: Node) {
        if self.node_ids.contains(id) {
            return;
        }
        let mut key = sanitize_key(id);
        if self.used_keys.contains(&key) {
            let base = key.clone();
            let mut n = 2;
            while self.used_keys.contains(&key) {
                key = format!("{}_{}", base, n);
                n += 1;
            }
        }
        node.key = key.clone();
        self.used_keys.insert(key.clone());
        self.node_ids.insert(id.to_string());
        self.id_to_key.insert(id.to_string(), key);
        self.nodes.push(node);
    }

    fn push_edge(
        &mut self,
        from_id: &str,
        to_id: &str,
        kind: &str,
        relation: &str,
        file: &str,
        line: u32,
    ) {
        let (Some(from), Some(to)) = (self.id_to_key.get(from_id), self.id_to_key.get(to_id))
        else {
            return;
        };
        self.edges.push(Edge {
            from: from.clone(),
            to: to.clone(),
            edge_kind: kind.to_string(),
            relation: relation.to_string(),
            file: file.to_string(),
            line,
        });
    }

    fn add_file(&mut self, rel: &str, source: &str) {
        let id = format!("file:{}", rel);
        let name = rel.rsplit('/').next().unwrap_or(rel).to_string();
        let text = compose_text("file", rel, "", &snippet(source, 0, source.len()));
        self.intern(&id, node("file", &name, rel, rel, 0, "", None, &text));
    }

    fn add_chunks(&mut self, rel: &str, source: &str, chunk_lines: usize) {
        let file_id = format!("file:{}", rel);
        let lines: Vec<&str> = source.lines().collect();
        if lines.is_empty() {
            return;
        }
        let step = chunk_lines.max(1);
        let mut start = 0usize;
        while start < lines.len() {
            let end = (start + step).min(lines.len());
            let body = lines[start..end].join("\n");
            let start_line = start as u32 + 1;
            let id = format!("chunk:{}#{}", rel, start_line);
            let qn = format!("{}:{}", rel, start_line);
            let text = compose_text("chunk", &qn, "", &truncate(&body, MAX_SNIPPET));
            self.intern(
                &id,
                node("chunk", &qn, &qn, rel, start_line, "", None, &text),
            );
            self.push_edge(&file_id, &id, "defines", "", rel, start_line);
            start = end;
        }
    }

    fn into_graph(self) -> ProjectGraph {
        ProjectGraph {
            nodes: self.nodes,
            edges: self.edges,
            parse_failures: Vec::new(),
            unresolved_calls: 0,
            resolved_imports: 0,
            file_hashes: self.file_hashes,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn node(
    kind: &str,
    name: &str,
    qualified_name: &str,
    file: &str,
    line: u32,
    signature: &str,
    superclass: Option<String>,
    text: &str,
) -> Node {
    Node {
        key: String::new(),
        kind: kind.to_string(),
        name: name.to_string(),
        qualified_name: qualified_name.to_string(),
        file: file.to_string(),
        line,
        signature: signature.to_string(),
        superclass,
        role: String::new(),
        doc: String::new(),
        text: text.to_string(),
        embedding: vec![],
    }
}

fn gather(root: &Path, dir: &Path, config: &GraphConfig, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if config.allows_dir(name) {
                gather(root, &path, config, out);
            }
        } else if path.is_file() {
            let rel = relpath(root, &path);
            if config.matches(&rel) {
                out.push(path);
            }
        }
    }
}

fn relpath(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .components()
        .filter_map(|c| match c {
            std::path::Component::Normal(s) => s.to_str(),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn snippet(source: &str, start: usize, end: usize) -> String {
    let end = end.min(source.len());
    let start = start.min(end);
    truncate(source.get(start..end).unwrap_or(""), MAX_SNIPPET)
}

fn compose_text(kind: &str, qualified: &str, signature: &str, snippet: &str) -> String {
    let mut parts = vec![format!("{} {}", kind, qualified)];
    if !signature.is_empty() {
        parts.push(signature.to_string());
    }
    if !snippet.is_empty() {
        parts.push(snippet.to_string());
    }
    truncate(&parts.join("\n"), MAX_TEXT)
}

fn truncate(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut end = max;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_string()
}

//! What the language server knows about the whole application, not only the
//! open file: the top-level declarations of every auto-loaded file, and the
//! members of every class, each with its owner and its class's superclass.
//!
//! The index is built once per application root, lazily, on the first request
//! that needs it; afterwards only the file that changed is parsed again (an
//! open buffer on each change, a file on disk on save or on a watched-file
//! event). A buffer that does not parse keeps its last good entry, so a
//! half-typed line does not make its classes disappear.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use tower_lsp_server::ls_types::Range;

use crate::app_layout::{APP_GLOBAL_DIRS, HELPER_DIRS};
use crate::ast::expr::{Argument, ExprKind};
use crate::ast::stmt::{ClassDecl, Stmt, StmtKind};
use crate::lexer::TokenKind;

use super::util::{doc_comment_above, range_of};

/// More files than this and the rest of the tree is left out: the index is
/// built on the server's single thread, and a monorepo under `app/` would
/// stall typing.
const MAX_FILES: usize = 5_000;

/// Which environment a file's top-level names live in at run time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Namespace {
    /// The application's shared global environment (models, controllers…).
    Global,
    /// The views' helper environment (`app/helpers`).
    Helper,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexedKind {
    Class,
    Module,
    Function,
    Constant,
    /// An instance method.
    Method,
    /// A `static def`.
    StaticMethod,
    /// A declared field (`title: String`).
    Field,
    /// A model scope: `scope("published", fn() { … })`, called on the class.
    Scope,
    /// A model relation: `has_many("comments")`, read on an instance.
    Relation,
}

impl IndexedKind {
    pub fn label(self) -> &'static str {
        match self {
            IndexedKind::Class => "class",
            IndexedKind::Module => "module",
            IndexedKind::Function => "function",
            IndexedKind::Constant => "constant",
            IndexedKind::Method => "method",
            IndexedKind::StaticMethod => "static method",
            IndexedKind::Field => "field",
            IndexedKind::Scope => "scope",
            IndexedKind::Relation => "relation",
        }
    }

    /// Reached on the class itself (`Post.published`) rather than on an
    /// instance (`post.title`).
    pub fn is_static_member(self) -> bool {
        matches!(self, IndexedKind::StaticMethod | IndexedKind::Scope)
    }
}

#[derive(Debug, Clone)]
pub struct IndexedSymbol {
    pub name: String,
    pub kind: IndexedKind,
    /// The class or module a member, or a nested class, belongs to.
    pub owner: Option<String>,
    /// A class's superclass (`Post < Model` → `Model`).
    pub superclass: Option<String>,
    pub path: PathBuf,
    /// The name itself, in the file.
    pub range: Range,
    /// `def title(width: Int) -> String`, for functions and methods.
    pub signature: Option<String>,
    /// The `#` comment lines right above the declaration, markers stripped.
    pub doc: Option<String>,
    /// The resolved type name a field, relation, or method evaluates to
    /// (e.g. `"Author"` for `belongs_to(:author)` or `author: Author`,
    /// `"String"` for `title: String`, `"Array"` for `has_many(:comments)`).
    /// Used by schema-aware chained receiver resolution (`post.author.`).
    pub target_type: Option<String>,
}

#[derive(Debug, Clone)]
pub struct FileIndex {
    pub namespace: Namespace,
    pub symbols: Vec<IndexedSymbol>,
    /// Every top-level name the file binds, as the linter counts them
    /// (`lint::rules::scope::collect_program_names`).
    pub program_names: HashSet<String>,
    /// A controller: its top-level `def`s are actions, not globals.
    pub controller: bool,
}

#[derive(Debug, Clone)]
pub struct ProjectIndex {
    pub root: PathBuf,
    pub files: HashMap<PathBuf, FileIndex>,
    /// Not an application: a directory of loose scripts. Nothing is scanned;
    /// only the open buffers in it are indexed, each on its own.
    pub loose: bool,
}

impl ProjectIndex {
    /// Index every `.sl` file in the application's auto-loaded and helper
    /// directories under `root`.
    pub fn scan(root: &Path) -> Self {
        let mut index = ProjectIndex {
            root: root.to_path_buf(),
            files: HashMap::new(),
            loose: false,
        };
        'dirs: for dir in APP_GLOBAL_DIRS.iter().chain(HELPER_DIRS) {
            for path in crate::app_layout::files_with_extension(&root.join(dir), "sl") {
                if index.files.len() >= MAX_FILES {
                    log::warn!("soli lsp: more than {MAX_FILES} files under app/, the rest are not indexed");
                    break 'dirs;
                }
                index.refresh_from_disk(&path);
            }
        }
        let routes_path = root.join("config/routes.sl");
        if routes_path.is_file() {
            index.refresh_from_disk(&routes_path);
        }
        index
    }

    /// The index of the loose scripts in `dir`, empty until one is opened.
    pub fn loose(dir: &Path) -> Self {
        ProjectIndex {
            root: dir.to_path_buf(),
            files: HashMap::new(),
            loose: true,
        }
    }

    /// Every file a project-wide reference or rename reads: the `.sl` code and
    /// `.slv` views under `app/`, plus `config/` and `tests/`. A directory of
    /// loose scripts has no project: only its indexed (open) scripts.
    pub fn source_files(&self) -> Vec<PathBuf> {
        if self.loose {
            let mut files: Vec<PathBuf> = self.files.keys().cloned().collect();
            files.sort();
            return files;
        }
        let mut files = Vec::new();
        for (dir, ext) in [
            ("app", "sl"),
            ("app", "slv"),
            ("config", "sl"),
            ("tests", "sl"),
        ] {
            files.extend(crate::app_layout::files_with_extension(
                &self.root.join(dir),
                ext,
            ));
        }
        files.truncate(MAX_FILES);
        files
    }

    /// The namespace `path` belongs to, or `None` when it is not an
    /// auto-loaded application file (or, loose, a script in the directory).
    pub fn namespace_of(&self, path: &Path) -> Option<Namespace> {
        let relative = path.strip_prefix(&self.root).ok()?;
        if !path.extension().is_some_and(|ext| ext == "sl") {
            return None;
        }
        if self.loose {
            return Some(Namespace::Global);
        }
        let under = |dirs: &[&str]| dirs.iter().any(|dir| relative.starts_with(dir));
        if under(HELPER_DIRS) {
            Some(Namespace::Helper)
        } else if under(APP_GLOBAL_DIRS) {
            Some(Namespace::Global)
        } else {
            None
        }
    }

    /// Re-index `path` from `source` (an open buffer). A source that does not
    /// parse keeps the file's previous entry.
    pub fn update_file(&mut self, path: &Path, source: &str) {
        if !self.loose
            && path
                .strip_prefix(&self.root)
                .is_ok_and(|rel| rel == Path::new("config/routes.sl"))
        {
            if let Some(file) = index_routes_source(path, source) {
                self.files.insert(path.to_path_buf(), file);
            }
            return;
        }
        let Some(namespace) = self.namespace_of(path) else {
            return;
        };
        let controller = path
            .strip_prefix(&self.root)
            .is_ok_and(|relative| relative.starts_with("app/controllers"));
        if let Some(file) = index_source(path, source, namespace, controller) {
            self.files.insert(path.to_path_buf(), file);
        }
    }

    /// Re-index `path` from disk; a file that is gone leaves the index.
    pub fn refresh_from_disk(&mut self, path: &Path) {
        match std::fs::read_to_string(path) {
            Ok(source) => self.update_file(path, &source),
            Err(_) => self.remove_file(path),
        }
    }

    pub fn remove_file(&mut self, path: &Path) {
        self.files.remove(path);
    }

    /// The names the auto-loaded neighbours of `path` declare, for the
    /// linter's `smell/undefined-local` (see `Linter::with_known_names`).
    /// Helpers are included, as the linter's own disk walk does.
    pub fn known_names(&self, path: &Path) -> HashSet<String> {
        self.files
            .iter()
            .filter(|(file, _)| file.as_path() != path)
            .flat_map(|(_, index)| index.program_names.iter().cloned())
            .collect()
    }

    fn symbols(&self) -> impl Iterator<Item = (&FileIndex, &IndexedSymbol)> {
        self.files
            .values()
            .flat_map(|file| file.symbols.iter().map(move |symbol| (file, symbol)))
    }

    /// The top-level declarations named `name` that code in `from` can reach.
    pub fn top_level(&self, name: &str, from: Option<Namespace>) -> Vec<&IndexedSymbol> {
        let mut found: Vec<&IndexedSymbol> = self
            .reachable_top_level(from)
            .into_iter()
            .filter(|symbol| symbol.name == name)
            .collect();
        sort_symbols(&mut found);
        found
    }

    /// Every top-level declaration code in `from` can reach: app-global names
    /// from an app file, helpers too from a helper, a view or any other file.
    /// A controller's top-level `def`s are its actions, not globals.
    pub fn reachable_top_level(&self, from: Option<Namespace>) -> Vec<&IndexedSymbol> {
        self.symbols()
            .filter(|(file, symbol)| {
                let declaration = match symbol.kind {
                    IndexedKind::Class | IndexedKind::Module => true,
                    IndexedKind::Function | IndexedKind::Constant => symbol.owner.is_none(),
                    _ => false,
                };
                declaration
                    && !(file.controller && symbol.kind == IndexedKind::Function)
                    && match file.namespace {
                        Namespace::Global => true,
                        Namespace::Helper => from != Some(Namespace::Global),
                    }
            })
            .map(|(_, symbol)| symbol)
            .collect()
    }

    /// The class or module called `name`.
    pub fn class(&self, name: &str) -> Option<&IndexedSymbol> {
        let mut classes: Vec<&IndexedSymbol> = self
            .symbols()
            .map(|(_, symbol)| symbol)
            .filter(|s| {
                s.name == name && matches!(s.kind, IndexedKind::Class | IndexedKind::Module)
            })
            .collect();
        sort_symbols(&mut classes);
        classes.into_iter().next()
    }

    /// `class` and its ancestors, nearest first, as far as the index knows
    /// them; the last element is the first ancestor it does not declare
    /// (`Model`, `Controller`…), if any.
    pub fn ancestry(&self, class: &str) -> Vec<String> {
        let mut chain = vec![class.to_string()];
        let mut current = class.to_string();
        while let Some(parent) = self.class(&current).and_then(|c| c.superclass.clone()) {
            if chain.contains(&parent) {
                break;
            }
            chain.push(parent.clone());
            current = parent;
        }
        chain
    }

    /// Whether `class` is a model: `Model` is among its ancestors.
    pub fn is_model(&self, class: &str) -> bool {
        self.ancestry(class).iter().any(|name| name == "Model")
    }

    /// The members of `class` and its project ancestors: the static side
    /// (`static def`s, scopes) or the instance side (methods, fields,
    /// relations). A member a subclass redefines is listed once, the
    /// subclass's.
    pub fn members(&self, class: &str, static_side: bool) -> Vec<&IndexedSymbol> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for owner in self.ancestry(class) {
            let mut own: Vec<&IndexedSymbol> = self
                .symbols()
                .map(|(_, symbol)| symbol)
                .filter(|s| {
                    s.owner.as_deref() == Some(owner.as_str())
                        && !matches!(s.kind, IndexedKind::Class | IndexedKind::Module)
                        && s.kind.is_static_member() == static_side
                })
                .collect();
            sort_symbols(&mut own);
            for symbol in own {
                if seen.insert(symbol.name.clone()) {
                    out.push(symbol);
                }
            }
        }
        out
    }

    /// Every member of `class` and its ancestors named `name`, either side.
    pub fn member(&self, class: &str, name: &str) -> Vec<&IndexedSymbol> {
        let mut out: Vec<&IndexedSymbol> = Vec::new();
        for static_side in [true, false] {
            out.extend(
                self.members(class, static_side)
                    .into_iter()
                    .filter(|s| s.name == name),
            );
        }
        out
    }

    /// Every method or scope in the project called `name`, any class.
    pub fn members_named(&self, name: &str) -> Vec<&IndexedSymbol> {
        let mut out: Vec<&IndexedSymbol> = self
            .symbols()
            .map(|(_, symbol)| symbol)
            .filter(|s| {
                s.name == name
                    && s.owner.is_some()
                    && !matches!(s.kind, IndexedKind::Class | IndexedKind::Module)
            })
            .collect();
        sort_symbols(&mut out);
        out
    }

    /// The distinct method names declared anywhere in the project, sorted: the
    /// completion offered when a receiver cannot be resolved.
    pub fn all_method_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .symbols()
            .map(|(_, symbol)| symbol)
            .filter(|s| {
                matches!(
                    s.kind,
                    IndexedKind::Method | IndexedKind::StaticMethod | IndexedKind::Scope
                )
            })
            .map(|s| s.name.clone())
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        names.sort();
        names
    }
}

fn sort_symbols(symbols: &mut [&IndexedSymbol]) {
    symbols.sort_by(|a, b| {
        (&a.path, a.range.start.line, a.range.start.character).cmp(&(
            &b.path,
            b.range.start.line,
            b.range.start.character,
        ))
    });
}

/// Index one file's source, or `None` when it does not lex or parse.
pub fn index_source(
    path: &Path,
    source: &str,
    namespace: Namespace,
    controller: bool,
) -> Option<FileIndex> {
    let tokens = crate::lexer::Scanner::new(source).scan_tokens().ok()?;
    let identifiers = identifier_offsets(&tokens);
    let program = crate::parser::Parser::new(tokens).parse().ok()?;
    let mut program_names = HashSet::new();
    crate::lint::rules::scope::collect_program_names(&program.statements, &mut program_names);
    let mut indexer = Indexer {
        path,
        source,
        identifiers,
        symbols: Vec::new(),
    };
    indexer.statements(&program.statements, None);
    Some(FileIndex {
        namespace,
        symbols: indexer.symbols,
        program_names,
        controller,
    })
}

/// Byte offsets of every identifier token, by spelling.
fn identifier_offsets(tokens: &[crate::lexer::Token]) -> HashMap<String, Vec<(usize, usize)>> {
    let mut offsets: HashMap<String, Vec<(usize, usize)>> = HashMap::new();
    for token in tokens {
        if let TokenKind::Identifier(name) = &token.kind {
            offsets
                .entry(name.clone())
                .or_default()
                .push((token.span.start as usize, token.span.end as usize));
        }
    }
    offsets
}

struct Indexer<'a> {
    path: &'a Path,
    source: &'a str,
    identifiers: HashMap<String, Vec<(usize, usize)>>,
    symbols: Vec<IndexedSymbol>,
}

impl Indexer<'_> {
    /// The range of `name` itself, the first time it is spelled at or after
    /// byte `from` (a declaration's start); the declaration's start if the
    /// lexer saw no such identifier (a keyword-like name).
    fn name_range(&self, name: &str, from: usize) -> Range {
        let (start, end) = self
            .identifiers
            .get(name)
            .and_then(|spans| spans.iter().find(|(start, _)| *start >= from).copied())
            .unwrap_or((from, from));
        range_of(self.source, start, end)
    }

    fn push(
        &mut self,
        name: &str,
        kind: IndexedKind,
        owner: Option<&str>,
        from: usize,
        signature: Option<String>,
        target_type: Option<String>,
    ) {
        let range = self.name_range(name, from);
        self.symbols.push(IndexedSymbol {
            name: name.to_string(),
            kind,
            owner: owner.map(str::to_string),
            superclass: None,
            path: self.path.to_path_buf(),
            doc: doc_comment_above(self.source, range.start.line),
            range,
            signature,
            target_type,
        });
    }

    fn has_member(&self, owner: &str, name: &str) -> bool {
        self.symbols
            .iter()
            .any(|s| s.owner.as_deref() == Some(owner) && s.name == name)
    }

    fn statements(&mut self, statements: &[Stmt], owner: Option<&str>) {
        for stmt in statements {
            let from = stmt.span.start_usize();
            match &stmt.kind {
                StmtKind::Class(decl) => self.class(decl, owner),
                StmtKind::Function(decl) => {
                    let signature =
                        signature("def", &decl.name, &decl.params, decl.return_type.as_ref());
                    let target_type = decl.return_type.as_ref().and_then(base_type_name);
                    self.push(
                        &decl.name,
                        IndexedKind::Function,
                        owner,
                        from,
                        Some(signature),
                        target_type,
                    );
                }
                StmtKind::Const { name, .. } => {
                    self.push(name, IndexedKind::Constant, owner, from, None, None);
                }
                StmtKind::Enum(decl) => {
                    self.push(&decl.name, IndexedKind::Class, owner, from, None, None);
                }
                StmtKind::Interface(decl) => {
                    self.push(&decl.name, IndexedKind::Class, owner, from, None, None);
                }
                StmtKind::Export(inner) => self.statements(std::slice::from_ref(inner), owner),
                _ => {}
            }
        }
    }

    fn class(&mut self, decl: &ClassDecl, owner: Option<&str>) {
        let from = decl.span.start_usize();
        let kind = if decl.is_module {
            IndexedKind::Module
        } else {
            IndexedKind::Class
        };
        let range = self.name_range(&decl.name, from);
        self.symbols.push(IndexedSymbol {
            name: decl.name.clone(),
            kind,
            owner: owner.map(str::to_string),
            superclass: decl.superclass.clone(),
            path: self.path.to_path_buf(),
            doc: doc_comment_above(self.source, range.start.line),
            range,
            signature: Some(match &decl.superclass {
                Some(parent) => format!("{} {} < {}", kind.label(), decl.name, parent),
                None => format!("{} {}", kind.label(), decl.name),
            }),
            target_type: None,
        });
        let class = decl.name.as_str();
        for field in &decl.fields {
            let signature = field
                .type_annotation
                .as_ref()
                .map(|t| format!("{}: {}", field.name, t));
            let target_type = field.type_annotation.as_ref().and_then(base_type_name);
            self.push(
                &field.name,
                IndexedKind::Field,
                Some(class),
                field.span.start_usize(),
                signature,
                target_type,
            );
        }
        for method in decl.methods.iter().chain(&decl.concern_class_methods) {
            let (kind, keyword) = if method.is_static {
                (IndexedKind::StaticMethod, "static def")
            } else {
                (IndexedKind::Method, "def")
            };
            let signature = signature(
                keyword,
                &method.name,
                &method.params,
                method.return_type.as_ref(),
            );
            let target_type = method.return_type.as_ref().and_then(base_type_name);
            self.push(
                &method.name,
                kind,
                Some(class),
                method.span.start_usize(),
                Some(signature),
                target_type,
            );
        }
        let declarations = decl
            .class_statements
            .iter()
            .chain(decl.static_block.iter().flatten());
        for stmt in declarations {
            self.dsl_declaration(stmt, class);
        }
        for nested in &decl.nested_classes {
            self.class(nested, Some(class));
        }
    }

    /// Model schema & class-body DSL declarations:
    /// - `scope("published", …)`
    /// - `has_many("comments")` / `has_one` / `belongs_to` / `has_and_belongs_to_many`
    /// - `has_one_attached` / `has_many_attached`
    /// - `column(:name, :type, …)`
    /// - `enum_field(:status, ["draft", "published"])` (+ generated `<val>?` predicates)
    /// - `translate(:title, :body)`
    /// - `validates(:email, …)` (adds field if not already declared)
    /// - `state_machine(:status) do … end` (+ generated events & state predicates)
    fn dsl_declaration(&mut self, stmt: &Stmt, class: &str) {
        let StmtKind::Expression(expr) = &stmt.kind else {
            return;
        };
        let ExprKind::Call { callee, arguments } = &expr.kind else {
            return;
        };
        let dsl = match &callee.kind {
            ExprKind::Variable(name) => name.as_str(),
            ExprKind::Member { object, name } if matches!(object.kind, ExprKind::This) => {
                name.as_str()
            }
            _ => return,
        };
        match dsl {
            "scope" => {
                if let Some((name, range)) = self.first_name_arg(arguments) {
                    self.symbols.push(IndexedSymbol {
                        signature: Some(format!("scope(\"{name}\")")),
                        name,
                        kind: IndexedKind::Scope,
                        owner: Some(class.to_string()),
                        superclass: None,
                        path: self.path.to_path_buf(),
                        doc: doc_comment_above(self.source, range.start.line),
                        range,
                        target_type: Some(class.to_string()),
                    });
                }
            }
            "has_many" | "has_and_belongs_to_many" | "has_many_attached" => {
                if let Some((name, range)) = self.first_name_arg(arguments) {
                    self.symbols.push(IndexedSymbol {
                        signature: Some(format!("{dsl}(\"{name}\")")),
                        name,
                        kind: IndexedKind::Relation,
                        owner: Some(class.to_string()),
                        superclass: None,
                        path: self.path.to_path_buf(),
                        doc: doc_comment_above(self.source, range.start.line),
                        range,
                        target_type: Some("Array".to_string()),
                    });
                }
            }
            "belongs_to" | "has_one" => {
                if let Some((name, range)) = self.first_name_arg(arguments) {
                    let target = named_string_arg(arguments, "class_name")
                        .unwrap_or_else(|| snake_to_pascal(&name));
                    self.symbols.push(IndexedSymbol {
                        signature: Some(format!("{dsl}(\"{name}\") -> {target}")),
                        name,
                        kind: IndexedKind::Relation,
                        owner: Some(class.to_string()),
                        superclass: None,
                        path: self.path.to_path_buf(),
                        doc: doc_comment_above(self.source, range.start.line),
                        range,
                        target_type: Some(target),
                    });
                }
            }
            "has_one_attached" => {
                if let Some((name, range)) = self.first_name_arg(arguments) {
                    self.symbols.push(IndexedSymbol {
                        signature: Some(format!("{dsl}(\"{name}\")")),
                        name,
                        kind: IndexedKind::Relation,
                        owner: Some(class.to_string()),
                        superclass: None,
                        path: self.path.to_path_buf(),
                        doc: doc_comment_above(self.source, range.start.line),
                        range,
                        target_type: None,
                    });
                }
            }
            "column" => {
                if let Some((name, range)) = self.first_name_arg(arguments) {
                    let col_type = positional_name_arg(arguments, 1);
                    let target_type = col_type.as_deref().and_then(column_type_to_soli);
                    let sig = match (&col_type, &target_type) {
                        (Some(raw), Some(ty)) => format!("column(:{name}, :{raw}) -> {ty}"),
                        (Some(raw), None) => format!("column(:{name}, :{raw})"),
                        _ => format!("column(:{name})"),
                    };
                    if !self.has_member(class, &name) {
                        self.symbols.push(IndexedSymbol {
                            signature: Some(sig),
                            name,
                            kind: IndexedKind::Field,
                            owner: Some(class.to_string()),
                            superclass: None,
                            path: self.path.to_path_buf(),
                            doc: doc_comment_above(self.source, range.start.line),
                            range,
                            target_type,
                        });
                    }
                }
            }
            "enum_field" => {
                if let Some((name, range)) = self.first_name_arg(arguments) {
                    if !self.has_member(class, &name) {
                        self.symbols.push(IndexedSymbol {
                            signature: Some(format!("enum_field(:{name}) -> String")),
                            name,
                            kind: IndexedKind::Field,
                            owner: Some(class.to_string()),
                            superclass: None,
                            path: self.path.to_path_buf(),
                            doc: doc_comment_above(self.source, range.start.line),
                            range,
                            target_type: Some("String".to_string()),
                        });
                    }
                    // Register generated `<value>?` predicates from a literal array (capped at 64).
                    if let Some(Argument::Positional(arr)) = arguments.get(1) {
                        if let ExprKind::Array(elements) = &arr.kind {
                            for elem in elements.iter().take(64) {
                                if let Some(val) = literal_name(elem) {
                                    let pred = format!("{val}?");
                                    if !self.has_member(class, &pred) {
                                        self.symbols.push(IndexedSymbol {
                                            signature: Some(format!("def {pred} -> Bool")),
                                            name: pred,
                                            kind: IndexedKind::Method,
                                            owner: Some(class.to_string()),
                                            superclass: None,
                                            path: self.path.to_path_buf(),
                                            doc: None,
                                            range,
                                            target_type: Some("Bool".to_string()),
                                        });
                                    }
                                }
                            }
                        }
                    }
                }
            }
            "translate" => {
                for arg in arguments.iter().take(64) {
                    if let Argument::Positional(expr) = arg {
                        if let Some((name, range)) = self.expr_name_and_range(expr) {
                            if !self.has_member(class, &name) {
                                self.symbols.push(IndexedSymbol {
                                    signature: Some(format!("translate(:{name}) -> String")),
                                    name,
                                    kind: IndexedKind::Field,
                                    owner: Some(class.to_string()),
                                    superclass: None,
                                    path: self.path.to_path_buf(),
                                    doc: doc_comment_above(self.source, range.start.line),
                                    range,
                                    target_type: Some("String".to_string()),
                                });
                            }
                        }
                    }
                }
            }
            "validates" => {
                if let Some((name, range)) = self.first_name_arg(arguments) {
                    if !self.has_member(class, &name) {
                        self.symbols.push(IndexedSymbol {
                            signature: Some(format!("validates(:{name})")),
                            name,
                            kind: IndexedKind::Field,
                            owner: Some(class.to_string()),
                            superclass: None,
                            path: self.path.to_path_buf(),
                            doc: doc_comment_above(self.source, range.start.line),
                            range,
                            target_type: None,
                        });
                    }
                }
            }
            "state_machine" => self.index_state_machine(arguments, stmt.span.start_usize(), class),
            _ => {}
        }
    }

    fn first_name_arg(&self, arguments: &[Argument]) -> Option<(String, Range)> {
        let Argument::Positional(first) = arguments.first()? else {
            return None;
        };
        self.expr_name_and_range(first)
    }

    fn expr_name_and_range(&self, expr: &crate::ast::Expr) -> Option<(String, Range)> {
        let name = literal_name(expr)?;
        let start = expr.span.start_usize();
        let end = expr.span.end_usize().min(self.source.len());
        let inner_start = self.source[start..end]
            .find(name.as_str())
            .map_or(start, |i| start + i);
        let range = range_of(self.source, inner_start, inner_start + name.len());
        Some((name, range))
    }

    fn index_state_machine(&mut self, arguments: &[Argument], from: usize, class: &str) {
        let (field_name, field_range) = self
            .first_name_arg(arguments)
            .unwrap_or_else(|| ("status".to_string(), self.name_range("state_machine", from)));
        if !self.has_member(class, &field_name) {
            self.symbols.push(IndexedSymbol {
                signature: Some(format!("state_machine(:{field_name}) -> String")),
                name: field_name,
                kind: IndexedKind::Field,
                owner: Some(class.to_string()),
                superclass: None,
                path: self.path.to_path_buf(),
                doc: doc_comment_above(self.source, field_range.start.line),
                range: field_range,
                target_type: Some("String".to_string()),
            });
        }
        let block = arguments.iter().find_map(|a| match a {
            Argument::Block(e) => Some(e),
            Argument::Positional(e) if matches!(e.kind, ExprKind::Lambda { .. }) => Some(e),
            _ => None,
        });
        let Some(block_expr) = block else {
            return;
        };
        let ExprKind::Lambda { body, .. } = &block_expr.kind else {
            return;
        };
        let mut states: Vec<(String, Range)> = Vec::new();
        for stmt in body.iter().take(128) {
            let StmtKind::Expression(expr) = &stmt.kind else {
                continue;
            };
            let ExprKind::Call { callee, arguments } = &expr.kind else {
                continue;
            };
            let ExprKind::Variable(call_name) = &callee.kind else {
                continue;
            };
            match call_name.as_str() {
                "initial" | "state" => {
                    if let Some(pair) = self.first_name_arg(arguments) {
                        states.push(pair);
                    }
                }
                "event" => {
                    if let Some((ev, ev_range)) = self.first_name_arg(arguments) {
                        for (method_name, sig) in [
                            (ev.clone(), format!("def {ev} -> Bool")),
                            (format!("{ev}!"), format!("def {ev}! -> Bool")),
                            (format!("can_{ev}?"), format!("def can_{ev}? -> Bool")),
                        ] {
                            if !self.has_member(class, &method_name) {
                                self.symbols.push(IndexedSymbol {
                                    signature: Some(sig),
                                    name: method_name,
                                    kind: IndexedKind::Method,
                                    owner: Some(class.to_string()),
                                    superclass: None,
                                    path: self.path.to_path_buf(),
                                    doc: None,
                                    range: ev_range,
                                    target_type: Some("Bool".to_string()),
                                });
                            }
                        }
                        // Collect state names from `transition(from: ..., to: ...)` inside event block.
                        if let Some(ev_block) = arguments.iter().find_map(|a| match a {
                            Argument::Block(e) => Some(e),
                            Argument::Positional(e)
                                if matches!(e.kind, ExprKind::Lambda { .. }) =>
                            {
                                Some(e)
                            }
                            _ => None,
                        }) {
                            if let ExprKind::Lambda { body: ev_body, .. } = &ev_block.kind {
                                for ev_stmt in ev_body.iter().take(32) {
                                    if let StmtKind::Expression(e) = &ev_stmt.kind {
                                        if let ExprKind::Call {
                                            callee: c,
                                            arguments: t_args,
                                        } = &e.kind
                                        {
                                            if matches!(&c.kind, ExprKind::Variable(n) if n == "transition")
                                            {
                                                for arg in t_args {
                                                    if let Argument::Named(n) = arg {
                                                        if n.name == "from" || n.name == "to" {
                                                            collect_state_names(
                                                                &n.value,
                                                                ev_range,
                                                                &mut states,
                                                            );
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        for (st, st_range) in states {
            let pred = format!("{st}?");
            if !self.has_member(class, &pred) {
                self.symbols.push(IndexedSymbol {
                    signature: Some(format!("def {pred} -> Bool")),
                    name: pred,
                    kind: IndexedKind::Method,
                    owner: Some(class.to_string()),
                    superclass: None,
                    path: self.path.to_path_buf(),
                    doc: None,
                    range: st_range,
                    target_type: Some("Bool".to_string()),
                });
            }
        }
    }
}

fn literal_name(expr: &crate::ast::Expr) -> Option<String> {
    match &expr.kind {
        ExprKind::StringLiteral(s) | ExprKind::Symbol(s) => Some(s.clone()),
        _ => None,
    }
}

fn positional_name_arg(arguments: &[Argument], idx: usize) -> Option<String> {
    let Argument::Positional(expr) = arguments.get(idx)? else {
        return None;
    };
    literal_name(expr)
}

fn named_string_arg(arguments: &[Argument], key: &str) -> Option<String> {
    arguments.iter().find_map(|arg| match arg {
        Argument::Named(n) if n.name == key => literal_name(&n.value),
        _ => None,
    })
}

/// Extract a route name from `name: "about"`, `as: "about"`, or a trailing
/// options hash `{"name": "about"}` / `{"as": "about"}`.
fn route_name_arg(arguments: &[Argument]) -> Option<String> {
    if let Some(name) =
        named_string_arg(arguments, "name").or_else(|| named_string_arg(arguments, "as"))
    {
        return Some(name);
    }
    for arg in arguments {
        if let Argument::Positional(expr) = arg {
            if let ExprKind::Hash(pairs) = &expr.kind {
                for (k, v) in pairs {
                    if matches!(literal_name(k).as_deref(), Some("name" | "as")) {
                        if let Some(val) = literal_name(v) {
                            return Some(val);
                        }
                    }
                }
            }
        }
    }
    None
}

fn collect_state_names(expr: &crate::ast::Expr, range: Range, out: &mut Vec<(String, Range)>) {
    if let Some(name) = literal_name(expr) {
        out.push((name, range));
    } else if let ExprKind::Array(elems) = &expr.kind {
        for elem in elems.iter().take(32) {
            if let Some(name) = literal_name(elem) {
                out.push((name, range));
            }
        }
    }
}

fn base_type_name(ty: &crate::ast::types::TypeAnnotation) -> Option<String> {
    let s = ty.to_string();
    let base = s.trim_end_matches('?').trim();
    if base.is_empty() || matches!(base, "Any" | "Void" | "Null" | "Nil") {
        return None;
    }
    // `Array<Comment>` → `"Array"`, `Hash<String, Any>` → `"Hash"`.
    let head = base.split('<').next().unwrap_or(base).trim();
    if head.is_empty() {
        None
    } else {
        Some(head.to_string())
    }
}

fn column_type_to_soli(raw: &str) -> Option<String> {
    match raw.to_ascii_lowercase().as_str() {
        "string" | "text" | "uuid" | "email" | "url" | "slug" => Some("String".to_string()),
        "int" | "integer" | "bigint" | "smallint" => Some("Int".to_string()),
        "float" | "double" | "real" => Some("Float".to_string()),
        "bool" | "boolean" => Some("Bool".to_string()),
        "decimal" | "numeric" | "money" => Some("Decimal".to_string()),
        "datetime" | "timestamp" | "date" => Some("DateTime".to_string()),
        "json" | "jsonb" | "hash" | "object" => Some("Hash".to_string()),
        "array" => Some("Array".to_string()),
        _ => None,
    }
}

fn snake_to_pascal(name: &str) -> String {
    name.split('_')
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                None => String::new(),
            }
        })
        .collect()
}

/// Index named route helpers (`*_path`, `*_url`) declared in `config/routes.sl`.
fn index_routes_source(path: &Path, source: &str) -> Option<FileIndex> {
    let tokens = crate::lexer::Scanner::new(source).scan_tokens().ok()?;
    let program = crate::parser::Parser::new(tokens).parse().ok()?;
    let mut symbols = Vec::new();
    let mut program_names = HashSet::new();
    collect_route_helpers(
        path,
        source,
        &program.statements,
        "",
        "",
        0,
        &mut symbols,
        &mut program_names,
    );
    Some(FileIndex {
        namespace: Namespace::Global,
        symbols,
        program_names,
        controller: false,
    })
}

#[allow(clippy::too_many_arguments)]
fn collect_route_helpers(
    path: &Path,
    source: &str,
    stmts: &[Stmt],
    ns_prefix: &str,
    path_prefix: &str,
    depth: usize,
    symbols: &mut Vec<IndexedSymbol>,
    program_names: &mut HashSet<String>,
) {
    const MAX_ROUTE_HELPERS: usize = 2_000;
    const MAX_ROUTE_DEPTH: usize = 8;
    if depth >= MAX_ROUTE_DEPTH {
        return;
    }
    let join_name = |name: &str| {
        if ns_prefix.is_empty() {
            name.to_string()
        } else {
            format!("{ns_prefix}_{name}")
        }
    };
    let join_path = |segment: &str| {
        let seg = segment.trim_start_matches('/');
        if path_prefix.is_empty() {
            format!("/{seg}")
        } else {
            format!("{path_prefix}/{seg}")
        }
    };
    for stmt in stmts {
        if symbols.len() >= MAX_ROUTE_HELPERS {
            break;
        }
        let StmtKind::Expression(expr) = &stmt.kind else {
            continue;
        };
        let ExprKind::Call { callee, arguments } = &expr.kind else {
            continue;
        };
        let ExprKind::Variable(verb) = &callee.kind else {
            continue;
        };
        let start = stmt.span.start_usize();
        let end = stmt.span.end_usize().min(source.len());
        let range = range_of(source, start, end.min(start + verb.len()));
        match verb.as_str() {
            "get" | "post" | "put" | "patch" | "delete" => {
                if let Some(route_name) = route_name_arg(arguments) {
                    let raw_path = positional_name_arg(arguments, 0).unwrap_or_default();
                    let full_path = join_path(&raw_path);
                    let target = positional_name_arg(arguments, 1).unwrap_or_default();
                    let verb_up = verb.to_ascii_uppercase();
                    let doc = Some(format!("Route `{verb_up} {full_path}` → `{target}`"));
                    push_route_pair(
                        path,
                        range,
                        &join_name(&route_name),
                        &full_path,
                        doc,
                        symbols,
                        program_names,
                    );
                }
            }
            "resources" => {
                if let Some(plural) = positional_name_arg(arguments, 0) {
                    let singular = soli_core::inflect::singularize(&plural);
                    let col_path = join_path(&plural);
                    let col_name = join_name(&plural);
                    let mem_name = join_name(&singular);
                    push_route_pair(
                        path,
                        range,
                        &col_name,
                        &col_path,
                        Some(format!("Collection route `{col_path}`")),
                        symbols,
                        program_names,
                    );
                    push_route_pair(
                        path,
                        range,
                        &mem_name,
                        &format!("{col_path}/:id"),
                        Some(format!("Member route `{col_path}/:id`")),
                        symbols,
                        program_names,
                    );
                    push_route_pair(
                        path,
                        range,
                        &format!("new_{mem_name}"),
                        &format!("{col_path}/new"),
                        Some(format!("New form route `{col_path}/new`")),
                        symbols,
                        program_names,
                    );
                    push_route_pair(
                        path,
                        range,
                        &format!("edit_{mem_name}"),
                        &format!("{col_path}/:id/edit"),
                        Some(format!("Edit form route `{col_path}/:id/edit`")),
                        symbols,
                        program_names,
                    );
                }
            }
            "resource" => {
                if let Some(name) = positional_name_arg(arguments, 0) {
                    let res_path = join_path(&name);
                    let res_name = join_name(&name);
                    push_route_pair(
                        path,
                        range,
                        &res_name,
                        &res_path,
                        Some(format!("Singular resource route `{res_path}`")),
                        symbols,
                        program_names,
                    );
                    push_route_pair(
                        path,
                        range,
                        &format!("new_{res_name}"),
                        &format!("{res_path}/new"),
                        Some(format!("New form route `{res_path}/new`")),
                        symbols,
                        program_names,
                    );
                    push_route_pair(
                        path,
                        range,
                        &format!("edit_{res_name}"),
                        &format!("{res_path}/edit"),
                        Some(format!("Edit form route `{res_path}/edit`")),
                        symbols,
                        program_names,
                    );
                }
            }
            "namespace" | "scope" => {
                let seg = positional_name_arg(arguments, 0).unwrap_or_default();
                let seg_clean = seg.trim_matches('/');
                let next_ns = if verb == "namespace" && !seg_clean.is_empty() {
                    join_name(&seg_clean.replace('/', "_"))
                } else {
                    ns_prefix.to_string()
                };
                let next_path = if !seg_clean.is_empty() {
                    join_path(seg_clean)
                } else {
                    path_prefix.to_string()
                };
                if let Some(block) = arguments.iter().find_map(|a| match a {
                    Argument::Block(e) => Some(e),
                    Argument::Positional(e) if matches!(e.kind, ExprKind::Lambda { .. }) => Some(e),
                    _ => None,
                }) {
                    if let ExprKind::Lambda { body, .. } = &block.kind {
                        collect_route_helpers(
                            path,
                            source,
                            body,
                            &next_ns,
                            &next_path,
                            depth + 1,
                            symbols,
                            program_names,
                        );
                    }
                }
            }
            _ => {}
        }
    }
}

fn push_route_pair(
    path: &Path,
    range: Range,
    base: &str,
    route_path: &str,
    doc: Option<String>,
    symbols: &mut Vec<IndexedSymbol>,
    program_names: &mut HashSet<String>,
) {
    let has_params = route_path.contains(':');
    let params = if has_params { "id, opts?" } else { "opts?" };
    for suffix in ["path", "url"] {
        let helper = format!("{base}_{suffix}");
        if program_names.insert(helper.clone()) {
            symbols.push(IndexedSymbol {
                name: helper.clone(),
                kind: IndexedKind::Function,
                owner: None,
                superclass: None,
                path: path.to_path_buf(),
                range,
                signature: Some(format!("def {helper}({params}) -> String")),
                doc: doc.clone(),
                target_type: Some("String".to_string()),
            });
        }
    }
}

/// `def name(a: Int, b) -> Ret`. An untyped parameter (its type is the
/// parser's implicit `Any`) shows bare.
fn signature(
    keyword: &str,
    name: &str,
    params: &[crate::ast::stmt::Parameter],
    return_type: Option<&crate::ast::types::TypeAnnotation>,
) -> String {
    let params: Vec<String> = params
        .iter()
        .map(|param| {
            let mut text = String::new();
            if param.is_block_param {
                text.push('&');
            }
            text.push_str(&param.name);
            let ty = param.type_annotation.to_string();
            if ty != "Any" {
                text.push_str(": ");
                text.push_str(&ty);
            }
            if param.default_value.is_some() {
                text.push_str(" = …");
            }
            text
        })
        .collect();
    let mut out = format!("{keyword} {name}({})", params.join(", "));
    if let Some(ret) = return_type {
        out.push_str(&format!(" -> {ret}"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, rel: &str, contents: &str) {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    }

    fn fixture() -> (tempfile::TempDir, ProjectIndex) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        write(&root, "config/routes.sl", "get(\"/\", \"posts#index\")\n");
        write(
            &root,
            "app/models/post.sl",
            "class Post < Model\n  title: String\n  scope(\"published\", fn() { this.where(\"doc.published == true\") })\n  has_many(\"comments\")\n\n  def summary(width: Int) -> String\n    @title\n  end\n\n  static def recent\n    Post.all\n  end\nend\n",
        );
        write(
            &root,
            "app/models/featured_post.sl",
            "class FeaturedPost < Post\n  def badge\n    \"*\"\n  end\nend\n",
        );
        write(
            &root,
            "app/helpers/format.sl",
            "def format_price(cents)\n  \"#{cents / 100}\"\nend\n",
        );
        write(
            &root,
            "app/controllers/posts_controller.sl",
            "def index(req)\n  1\nend\n",
        );
        let index = ProjectIndex::scan(&root);
        (dir, index)
    }

    #[test]
    fn a_class_is_found_at_its_name_with_its_superclass() {
        let (_dir, index) = fixture();
        let post = index.class("Post").unwrap();
        assert!(post.path.ends_with("app/models/post.sl"));
        assert_eq!(post.range.start.line, 0);
        assert_eq!(post.range.start.character, 6);
        assert_eq!(post.superclass.as_deref(), Some("Model"));
        assert!(index.is_model("FeaturedPost"));
        assert_eq!(
            index.ancestry("FeaturedPost"),
            vec!["FeaturedPost", "Post", "Model"]
        );
    }

    #[test]
    fn members_carry_their_owner_and_are_inherited() {
        let (_dir, index) = fixture();
        let names = |static_side| -> Vec<String> {
            index
                .members("FeaturedPost", static_side)
                .into_iter()
                .map(|s| s.name.clone())
                .collect()
        };
        assert_eq!(names(false), vec!["badge", "title", "comments", "summary"]);
        assert_eq!(names(true), vec!["published", "recent"]);
        let summary = &index.member("Post", "summary")[0];
        assert_eq!(
            summary.signature.as_deref(),
            Some("def summary(width: Int) -> String")
        );
        let scope = &index.member("Post", "published")[0];
        assert_eq!(scope.kind, IndexedKind::Scope);
        assert_eq!(scope.range.start.line, 2);
        assert_eq!(scope.range.start.character, 9);
    }

    #[test]
    fn helpers_and_actions_stay_in_their_namespace() {
        let (_dir, index) = fixture();
        assert_eq!(
            index
                .top_level("format_price", Some(Namespace::Helper))
                .len(),
            1
        );
        assert!(index
            .top_level("format_price", Some(Namespace::Global))
            .is_empty());
        assert!(index.top_level("index", None).is_empty());
    }

    #[test]
    fn a_buffer_that_does_not_parse_keeps_the_last_good_entry_and_a_deleted_file_leaves() {
        let (dir, mut index) = fixture();
        let root = dir.path().canonicalize().unwrap();
        let post = root.join("app/models/post.sl");
        index.update_file(&post, "class Post < Model\n  def broken(\n");
        assert!(index.class("Post").is_some());
        index.update_file(&post, "class Article < Model\nend\n");
        assert!(index.class("Post").is_none());
        assert!(index.class("Article").is_some());
        std::fs::remove_file(&post).unwrap();
        index.refresh_from_disk(&post);
        assert!(index.class("Article").is_none());
    }

    #[test]
    fn known_names_leave_out_the_file_itself() {
        let (dir, index) = fixture();
        let root = dir.path().canonicalize().unwrap();
        let names = index.known_names(&root.join("app/models/post.sl"));
        assert!(names.contains("FeaturedPost"));
        assert!(names.contains("format_price"));
        assert!(!names.contains("Post"));
    }

    #[test]
    fn indexes_model_schema_dsls_and_state_machine_members() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        write(
            &root,
            "app/models/order.sl",
            r#"class Order < Model
  column(:total, :decimal)
  enum_field(:priority, ["low", "high"])
  translate(:summary, :notes)
  validates(:customer_email, presence: true)
  belongs_to(:buyer, class_name: "User")
  has_many(:line_items)
  state_machine(:status) do
    initial(:draft)
    event(:pay) do
      transition(from: :draft, to: :paid)
    end
  end
end
"#,
        );
        let index = ProjectIndex::scan(&root);

        let total = &index.member("Order", "total")[0];
        assert_eq!(total.kind, IndexedKind::Field);
        assert_eq!(total.target_type.as_deref(), Some("Decimal"));

        assert_eq!(
            index.member("Order", "priority")[0].kind,
            IndexedKind::Field
        );
        assert_eq!(index.member("Order", "low?")[0].kind, IndexedKind::Method);
        assert_eq!(index.member("Order", "high?")[0].kind, IndexedKind::Method);

        assert_eq!(
            index.member("Order", "summary")[0].target_type.as_deref(),
            Some("String")
        );
        assert_eq!(
            index.member("Order", "notes")[0].target_type.as_deref(),
            Some("String")
        );
        assert_eq!(
            index.member("Order", "customer_email")[0].kind,
            IndexedKind::Field
        );

        let buyer = &index.member("Order", "buyer")[0];
        assert_eq!(buyer.kind, IndexedKind::Relation);
        assert_eq!(buyer.target_type.as_deref(), Some("User"));
        assert_eq!(
            index.member("Order", "line_items")[0]
                .target_type
                .as_deref(),
            Some("Array")
        );

        // State machine field, events, and state predicates
        assert_eq!(index.member("Order", "status")[0].kind, IndexedKind::Field);
        assert_eq!(index.member("Order", "pay")[0].kind, IndexedKind::Method);
        assert_eq!(index.member("Order", "pay!")[0].kind, IndexedKind::Method);
        assert_eq!(
            index.member("Order", "can_pay?")[0].kind,
            IndexedKind::Method
        );
        assert_eq!(index.member("Order", "draft?")[0].kind, IndexedKind::Method);
        assert_eq!(index.member("Order", "paid?")[0].kind, IndexedKind::Method);
    }

    #[test]
    fn indexes_named_route_helpers_and_resolves_chained_receivers() {
        use super::super::receiver::{member_access_with_project, Receiver};

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        write(
            &root,
            "config/routes.sl",
            r#"get("/dashboard", "dashboard#index", name: "dashboard")
resources("posts")
namespace("admin") do
  resources("users")
end
"#,
        );
        write(
            &root,
            "app/models/author.sl",
            "class Author < Model\n  name: String\nend\n",
        );
        write(
            &root,
            "app/models/post.sl",
            "class Post < Model\n  title: String\n  belongs_to(:author)\n  has_many(:comments)\n  scope(\"published\", fn() { this.where(\"doc.published == true\") })\nend\n",
        );
        let index = ProjectIndex::scan(&root);

        // Route helpers indexed globally
        assert_eq!(index.top_level("dashboard_path", None).len(), 1);
        assert_eq!(index.top_level("dashboard_url", None).len(), 1);
        assert_eq!(index.top_level("posts_path", None).len(), 1);
        assert_eq!(index.top_level("post_path", None).len(), 1);
        assert_eq!(index.top_level("edit_post_path", None).len(), 1);
        assert_eq!(index.top_level("admin_users_path", None).len(), 1);
        assert_eq!(index.top_level("edit_admin_user_path", None).len(), 1);

        // Chained relation: `let post = Post.find(1)\npost.author.` -> Instance("Author")
        let src = "let post = Post.find(1)\npost.author.na";
        let access = member_access_with_project(src, src.len(), Some(&index)).unwrap();
        assert_eq!(access.receiver, Receiver::Instance("Author".to_string()));
        assert_eq!(access.prefix, "na");

        // Chained typed field: `post.title.` -> Builtin("string")
        let src = "let post = Post.find(1)\npost.title.up";
        let access = member_access_with_project(src, src.len(), Some(&index)).unwrap();
        assert_eq!(access.receiver, Receiver::Builtin("string"));

        // Chained has_many: `post.comments.` -> Builtin("array")
        let src = "let post = Post.find(1)\npost.comments.len";
        let access = member_access_with_project(src, src.len(), Some(&index)).unwrap();
        assert_eq!(access.receiver, Receiver::Builtin("array"));

        // Chained model scope: `Post.published.` -> Class("Post")
        let src = "Post.published.fi";
        let access = member_access_with_project(src, src.len(), Some(&index)).unwrap();
        assert_eq!(access.receiver, Receiver::Class("Post".to_string()));

        // Static vs instance isolation: `Post.title.` is Unknown (instance field on class),
        // and `post.published.` is Unknown (static scope on instance).
        let src = "Post.title.up";
        assert_eq!(
            member_access_with_project(src, src.len(), Some(&index))
                .unwrap()
                .receiver,
            Receiver::Unknown
        );
        let src = "let post = Post.find(1)\npost.published.fi";
        assert_eq!(
            member_access_with_project(src, src.len(), Some(&index))
                .unwrap()
                .receiver,
            Receiver::Unknown
        );

        // Bare top-level helper call with return type: `post_path(1).` -> Builtin("string")
        let src = "post_path(1).up";
        assert_eq!(
            member_access_with_project(src, src.len(), Some(&index))
                .unwrap()
                .receiver,
            Receiver::Builtin("string")
        );
    }
}

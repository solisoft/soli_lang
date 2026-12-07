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
    /// `"Comment"` for `has_many(:comments)`, `"String"` for `title: String`).
    /// Used by schema-aware chained receiver resolution (`post.author.`).
    pub target_type: Option<String>,
    /// `true` for collection relations (`has_many`, `has_and_belongs_to_many`),
    /// whose accessor returns a chainable query on `target_type` (like a
    /// scope) rather than a single instance.
    pub collection_relation: bool,
    /// `true` for synthesized symbols that have no literal identifier
    /// declaration in source (`*_path` / `*_url` route helpers, state-machine
    /// events `pay`/`pay!`/`can_pay?` and `<state>?` predicates). Rename is
    /// refused on generated symbols so call sites are never rewritten out of
    /// sync with `routes.sl` or the model DSL.
    pub generated: bool,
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
                if crate::app_layout::is_slice_spec(&path) {
                    continue;
                }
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
        enums: HashMap::new(),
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
    /// Variants of enums declared in this file, so `enum_field(:status, OrderState)`
    /// + `state_machine(:status)` can generate `<variant>?` predicates in `snake_case`.
    enums: HashMap<String, Vec<(String, Range)>>,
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
        self.push_at(
            name.to_string(),
            kind,
            owner,
            None,
            range,
            signature,
            target_type,
            false,
            false,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn push_at(
        &mut self,
        name: String,
        kind: IndexedKind,
        owner: Option<&str>,
        superclass: Option<String>,
        range: Range,
        signature: Option<String>,
        target_type: Option<String>,
        collection_relation: bool,
        generated: bool,
    ) {
        let doc = if generated {
            None
        } else {
            doc_comment_above(self.source, range.start.line)
        };
        self.symbols.push(IndexedSymbol {
            name,
            kind,
            owner: owner.map(str::to_string),
            superclass,
            path: self.path.to_path_buf(),
            doc,
            range,
            signature,
            target_type,
            collection_relation,
            generated,
        });
    }

    /// Add a field on `owner`, or upgrade an untyped placeholder (e.g. from an
    /// earlier `validates(:total)`) when a richer declaration (`column`,
    /// `enum_field`, `value_field`, `translate`, `state_machine`) arrives later.
    fn upsert_field(
        &mut self,
        owner: &str,
        name: String,
        range: Range,
        signature: Option<String>,
        target_type: Option<String>,
    ) {
        if let Some(existing) = self
            .symbols
            .iter_mut()
            .find(|s| s.owner.as_deref() == Some(owner) && s.name == name)
        {
            if existing.target_type.is_none() && target_type.is_some() {
                existing.target_type = target_type;
                if signature.is_some() {
                    existing.signature = signature;
                }
            }
            return;
        }
        self.push_at(
            name,
            IndexedKind::Field,
            Some(owner),
            None,
            range,
            signature,
            target_type,
            false,
            false,
        );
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
                    let variants = decl
                        .variants
                        .iter()
                        .take(64)
                        .map(|v| {
                            let r = self.name_range(&v.name, v.span.start_usize());
                            (v.name.clone(), r)
                        })
                        .collect();
                    self.enums.insert(decl.name.clone(), variants);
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
        let sig = Some(match &decl.superclass {
            Some(parent) => format!("{} {} < {}", kind.label(), decl.name, parent),
            None => format!("{} {}", kind.label(), decl.name),
        });
        self.push_at(
            decl.name.clone(),
            kind,
            owner,
            decl.superclass.clone(),
            range,
            sig,
            None,
            false,
            false,
        );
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
        // A port of the module (`Billing::PaymentGateway`): found by name,
        // as a top-level interface is.
        for interface in &decl.nested_interfaces {
            self.push(
                &interface.name,
                IndexedKind::Class,
                Some(class),
                interface.span.start_usize(),
                Some(format!("interface {}", interface.name)),
                None,
            );
        }
        for nested in &decl.nested_classes {
            self.class(nested, Some(class));
        }
    }

    /// Model schema & class-body DSL declarations:
    /// - `scope("published", …)`
    /// - `has_many("comments")` / `has_one` / `belongs_to` / `has_and_belongs_to_many`
    /// - `has_one_attached` / `has_many_attached`
    /// - `column(:name, :type, …)` (validated against `columnar::COLUMN_TYPES`)
    /// - `enum_field(:status, Status)` / `value_field(:total, Amount)`
    /// - `translate(:title, :body)`
    /// - `validates(:email, …)` (adds untyped field if not already declared)
    /// - `state_machine(:status) do … end` (+ generated events & snake_case state predicates)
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
                    let sig = Some(format!("scope(\"{name}\")"));
                    self.push_at(
                        name,
                        IndexedKind::Scope,
                        Some(class),
                        None,
                        range,
                        sig,
                        Some(class.to_string()),
                        false,
                        false,
                    );
                }
            }
            "has_many" | "has_and_belongs_to_many" => {
                if let Some((name, range)) = self.first_name_arg(arguments) {
                    let target = named_string_arg(arguments, "class_name").unwrap_or_else(|| {
                        snake_to_pascal(&soli_core::inflect::singularize(&name))
                    });
                    let sig = Some(format!("{dsl}(\"{name}\") -> {target}"));
                    self.push_at(
                        name,
                        IndexedKind::Relation,
                        Some(class),
                        None,
                        range,
                        sig,
                        Some(target),
                        true,
                        false,
                    );
                }
            }
            "belongs_to" | "has_one" => {
                if let Some((name, range)) = self.first_name_arg(arguments) {
                    let target = named_string_arg(arguments, "class_name")
                        .unwrap_or_else(|| snake_to_pascal(&name));
                    let sig = Some(format!("{dsl}(\"{name}\") -> {target}"));
                    self.push_at(
                        name,
                        IndexedKind::Relation,
                        Some(class),
                        None,
                        range,
                        sig,
                        Some(target),
                        false,
                        false,
                    );
                }
            }
            "has_one_attached" | "has_many_attached" => {
                if let Some((name, range)) = self.first_name_arg(arguments) {
                    let target = (dsl == "has_many_attached").then(|| "Array".to_string());
                    let sig = Some(format!("{dsl}(\"{name}\")"));
                    self.push_at(
                        name,
                        IndexedKind::Relation,
                        Some(class),
                        None,
                        range,
                        sig,
                        target,
                        false,
                        false,
                    );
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
                    self.upsert_field(class, name, range, Some(sig), target_type);
                }
            }
            "enum_field" => {
                if let Some((name, range)) = self.first_name_arg(arguments) {
                    let enum_name = arguments.get(1).and_then(|arg| match arg {
                        Argument::Positional(expr) => match &expr.kind {
                            ExprKind::Variable(c) => Some(c.clone()),
                            _ => None,
                        },
                        _ => None,
                    });
                    let sig = match &enum_name {
                        Some(ty) => format!("enum_field(:{name}, {ty})"),
                        None => format!("enum_field(:{name})"),
                    };
                    self.upsert_field(class, name, range, Some(sig), enum_name);
                }
            }
            "value_field" => {
                if let Some((name, range)) = self.first_name_arg(arguments) {
                    let vo_name = arguments.get(1).and_then(|arg| match arg {
                        Argument::Positional(expr) => match &expr.kind {
                            ExprKind::Variable(c) => Some(c.clone()),
                            ExprKind::StringLiteral(s) => Some(s.clone()),
                            _ => None,
                        },
                        _ => None,
                    });
                    let sig = match &vo_name {
                        Some(ty) => format!("value_field(:{name}, {ty})"),
                        None => format!("value_field(:{name})"),
                    };
                    self.upsert_field(class, name, range, Some(sig), vo_name);
                }
            }
            "translate" => {
                for arg in arguments.iter().take(64) {
                    if let Argument::Positional(expr) = arg {
                        if let Some((name, range)) = self.expr_name_and_range(expr) {
                            let sig = Some(format!("translate(:{name}) -> String"));
                            self.upsert_field(class, name, range, sig, Some("String".to_string()));
                        }
                    }
                }
            }
            "validates" => {
                if let Some((name, range)) = self.first_name_arg(arguments) {
                    let sig = Some(format!("validates(:{name})"));
                    self.upsert_field(class, name, range, sig, None);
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
        let sig = Some(format!("state_machine(:{field_name}) -> String"));
        self.upsert_field(
            class,
            field_name.clone(),
            field_range,
            sig,
            Some("String".to_string()),
        );
        let mut states: Vec<(String, Range)> = Vec::new();
        // If `enum_field(:status, OrderState)` was declared on this class and
        // `OrderState` is an enum in this file, seed all of its variants.
        if let Some(enum_name) = self
            .symbols
            .iter()
            .find(|s| s.owner.as_deref() == Some(class) && s.name == field_name)
            .and_then(|s| s.target_type.as_deref())
        {
            if let Some(variants) = self.enums.get(enum_name) {
                states.extend(variants.iter().cloned());
            }
        }
        let block = find_block_arg(arguments);
        if let Some(block_expr) = block {
            if let ExprKind::Lambda { body, .. } = &block_expr.kind {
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
                            if let Some(Argument::Positional(first)) = arguments.first() {
                                collect_state_names(first, self.expr_range(first), &mut states);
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
                                        self.push_at(
                                            method_name,
                                            IndexedKind::Method,
                                            Some(class),
                                            None,
                                            ev_range,
                                            Some(sig),
                                            Some("Bool".to_string()),
                                            false,
                                            true,
                                        );
                                    }
                                }
                                if let Some(ev_block) = find_block_arg(arguments) {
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
                                                                if n.name == "from"
                                                                    || n.name == "to"
                                                                {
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
            }
        }
        for (st, st_range) in states {
            let pred = format!(
                "{}?",
                crate::interpreter::builtins::model::state_machine::snake_case(&st)
            );
            if !self.has_member(class, &pred) {
                self.push_at(
                    pred.clone(),
                    IndexedKind::Method,
                    Some(class),
                    None,
                    st_range,
                    Some(format!("def {pred} -> Bool")),
                    Some("Bool".to_string()),
                    false,
                    true,
                );
            }
        }
    }

    fn expr_range(&self, expr: &crate::ast::Expr) -> Range {
        let start = expr.span.start_usize();
        let end = expr.span.end_usize().min(self.source.len());
        range_of(self.source, start, end)
    }
}

fn find_block_arg(arguments: &[Argument]) -> Option<&crate::ast::Expr> {
    arguments.iter().find_map(|a| match a {
        Argument::Block(e) => Some(e),
        Argument::Positional(e) if matches!(e.kind, ExprKind::Lambda { .. }) => Some(e),
        _ => None,
    })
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

/// Extract the route name matching `fn get(path, action, name = null)`:
/// either `name: "about"` or the 3rd positional argument `get("/x", "a#b", "about")`.
fn route_name_arg(arguments: &[Argument]) -> Option<String> {
    named_string_arg(arguments, "name").or_else(|| positional_name_arg(arguments, 2))
}

fn state_variant_name(expr: &crate::ast::Expr) -> Option<String> {
    match &expr.kind {
        ExprKind::Member { name, .. } => Some(name.clone()),
        ExprKind::StringLiteral(s) | ExprKind::Symbol(s) => Some(s.clone()),
        _ => None,
    }
}

fn collect_state_names(expr: &crate::ast::Expr, range: Range, out: &mut Vec<(String, Range)>) {
    if let Some(name) = state_variant_name(expr) {
        out.push((name, range));
    } else if let ExprKind::Array(elems) = &expr.kind {
        for elem in elems.iter().take(32) {
            if let Some(name) = state_variant_name(elem) {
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
    let head = base.split('<').next().unwrap_or(base).trim();
    if head.is_empty() {
        None
    } else {
        Some(head.to_string())
    }
}

/// Map a runtime-valid `columnar::COLUMN_TYPES` name to its Soli type.
/// Rejects unknown strings so invalid `column` types are not misreported.
fn column_type_to_soli(raw: &str) -> Option<String> {
    let lower = raw.to_ascii_lowercase();
    if !crate::interpreter::builtins::model::columnar::COLUMN_TYPES.contains(&lower.as_str()) {
        return None;
    }
    match lower.as_str() {
        "int" | "integer" | "int64" | "bigint" => Some("Int".to_string()),
        "float" | "float64" | "double" | "number" => Some("Float".to_string()),
        "string" | "text" | "varchar" => Some("String".to_string()),
        "bool" | "boolean" => Some("Bool".to_string()),
        "timestamp" | "datetime" | "date" => Some("DateTime".to_string()),
        "json" | "object" => Some("Hash".to_string()),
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

/// Index named route helpers (`*_path`, `*_url`) declared in `config/routes.sl`,
/// matching `serve::app_loader::ROUTES_DSL_SOURCE` and `router_resource_enter`.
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
    name_prefix: &str,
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
        if name_prefix.is_empty() {
            name.to_string()
        } else {
            format!("{name_prefix}_{name}")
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
                // `router_match` registers explicit route names verbatim (no
                // namespace prefix), matching `fn get(path, action, name = null)`.
                if let Some(route_name) = route_name_arg(arguments) {
                    let raw_path = positional_name_arg(arguments, 0).unwrap_or_default();
                    let full_path = join_path(&raw_path);
                    let target = positional_name_arg(arguments, 1).unwrap_or_default();
                    let verb_up = verb.to_ascii_uppercase();
                    let doc = Some(format!("Route `{verb_up} {full_path}` → `{target}`"));
                    push_route_pair(
                        path,
                        range,
                        &route_name,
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
                    // Nested `resources("posts") do resources("comments") end`
                    // composes `mem_name` (`post`) as the child's name_prefix.
                    if let Some(block) = find_block_arg(arguments) {
                        if let ExprKind::Lambda { body, .. } = &block.kind {
                            let child_path = format!("{col_path}/:{singular}_id");
                            collect_route_helpers(
                                path,
                                source,
                                body,
                                &mem_name,
                                &child_path,
                                depth + 1,
                                symbols,
                                program_names,
                            );
                        }
                    }
                }
            }
            "namespace" => {
                let seg = positional_name_arg(arguments, 0).unwrap_or_default();
                let seg_clean = seg.trim_matches('/');
                let next_ns = if !seg_clean.is_empty() {
                    join_name(&seg_clean.replace('/', "_"))
                } else {
                    name_prefix.to_string()
                };
                let next_path = if !seg_clean.is_empty() {
                    join_path(seg_clean)
                } else {
                    path_prefix.to_string()
                };
                if let Some(block) = find_block_arg(arguments) {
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
            "middleware" | "member" | "collection" | "openapi" => {
                if let Some(block) = find_block_arg(arguments) {
                    if let ExprKind::Lambda { body, .. } = &block.kind {
                        collect_route_helpers(
                            path,
                            source,
                            body,
                            name_prefix,
                            path_prefix,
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
                collection_relation: false,
                generated: true,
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
            r#"enum Priority
  Low
  High
end

enum OrderState
  Pending
  InReview
  Paid
end

class Order < Model
  validates(:total, presence: true)
  column(:total, :int64)
  column(:label, :varchar)
  column(:bad_col, :not_a_column_type)
  enum_field(:priority, Priority)
  enum_field(:status, OrderState)
  value_field(:amount, Amount)
  translate(:summary, :notes)
  validates(:customer_email, presence: true)
  belongs_to(:buyer, class_name: "User")
  has_many(:line_items)
  state_machine(:status) do
    initial(OrderState.Pending)
    event(:submit) do
      transition(from: OrderState.Pending, to: OrderState.InReview)
    end
  end
end
"#,
        );
        let index = ProjectIndex::scan(&root);

        // `validates(:total)` before `column(:total, :int64)` still upgrades to the column's type.
        let total = &index.member("Order", "total")[0];
        assert_eq!(total.kind, IndexedKind::Field);
        assert_eq!(total.target_type.as_deref(), Some("Int"));

        assert_eq!(
            index.member("Order", "label")[0].target_type.as_deref(),
            Some("String")
        );
        assert_eq!(index.member("Order", "bad_col")[0].target_type, None);

        let priority = &index.member("Order", "priority")[0];
        assert_eq!(priority.kind, IndexedKind::Field);
        assert_eq!(priority.target_type.as_deref(), Some("Priority"));
        assert!(index.member("Order", "low?").is_empty());

        let amount = &index.member("Order", "amount")[0];
        assert_eq!(amount.kind, IndexedKind::Field);
        assert_eq!(amount.target_type.as_deref(), Some("Amount"));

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
        assert!(!buyer.collection_relation);

        let line_items = &index.member("Order", "line_items")[0];
        assert_eq!(line_items.kind, IndexedKind::Relation);
        assert_eq!(line_items.target_type.as_deref(), Some("LineItem"));
        assert!(line_items.collection_relation);

        // State machine field, generated events, and snake_case state predicates
        assert_eq!(index.member("Order", "status")[0].kind, IndexedKind::Field);
        let submit = &index.member("Order", "submit")[0];
        assert_eq!(submit.kind, IndexedKind::Method);
        assert!(submit.generated);
        assert!(index.member("Order", "submit!")[0].generated);
        assert!(index.member("Order", "can_submit?")[0].generated);
        assert!(index.member("Order", "pending?")[0].generated);
        assert!(index.member("Order", "in_review?")[0].generated);
        assert!(index.member("Order", "paid?")[0].generated);
        assert!(index.member("Order", "InReview?").is_empty());
    }

    #[test]
    fn indexes_named_route_helpers_resolves_chains_and_blocks_generated_rename() {
        use super::super::receiver::{member_access_with_project, Receiver};
        use super::super::references::Request;
        use super::super::rename::{rename_symbol, Refusal};
        use tower_lsp_server::ls_types::{Position, Uri};

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        write(
            &root,
            "config/routes.sl",
            r#"get("/about", "pages#about", "about")
middleware(["auth"]) do
  get("/dashboard", "dashboard#index", name: "dashboard")
  resources("posts") do
    resources("comments")
  end
end
namespace("admin") do
  get("/metrics", "metrics#index", name: "metrics")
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
            "app/models/comment.sl",
            "class Comment < Model\n  body: String\nend\n",
        );
        write(
            &root,
            "app/models/post.sl",
            "class Post < Model\n  title: String\n  published: Bool\n  belongs_to(:author)\n  has_many(:comments)\n  scope(\"featured\", fn() { this.where(\"doc.featured == true\") })\nend\n",
        );
        let index = ProjectIndex::scan(&root);

        assert_eq!(index.top_level("about_path", None).len(), 1);
        assert_eq!(index.top_level("dashboard_path", None).len(), 1);
        assert_eq!(index.top_level("dashboard_url", None).len(), 1);
        assert_eq!(index.top_level("posts_path", None).len(), 1);
        assert_eq!(index.top_level("post_path", None).len(), 1);
        assert_eq!(index.top_level("edit_post_path", None).len(), 1);
        assert_eq!(index.top_level("post_comments_path", None).len(), 1);
        assert_eq!(index.top_level("post_comment_path", None).len(), 1);
        assert_eq!(index.top_level("admin_users_path", None).len(), 1);
        assert_eq!(index.top_level("edit_admin_user_path", None).len(), 1);
        assert_eq!(index.top_level("metrics_path", None).len(), 1);
        assert!(index.top_level("admin_metrics_path", None).is_empty());

        let src = "let post = Post.find(1)\npost.author.na";
        let access = member_access_with_project(src, src.len(), Some(&index)).unwrap();
        assert_eq!(access.receiver, Receiver::Instance("Author".to_string()));
        assert_eq!(access.prefix, "na");

        let src = "let post = Post.find(1)\npost.title.up";
        assert_eq!(
            member_access_with_project(src, src.len(), Some(&index))
                .unwrap()
                .receiver,
            Receiver::Builtin("string")
        );
        let src = "let post = Post.find(1)\npost.published.to";
        assert_eq!(
            member_access_with_project(src, src.len(), Some(&index))
                .unwrap()
                .receiver,
            Receiver::Builtin("bool")
        );

        let src = "let post = Post.find(1)\npost.comments.wh";
        assert_eq!(
            member_access_with_project(src, src.len(), Some(&index))
                .unwrap()
                .receiver,
            Receiver::Class("Comment".to_string())
        );

        let src = "Post.featured.fi";
        assert_eq!(
            member_access_with_project(src, src.len(), Some(&index))
                .unwrap()
                .receiver,
            Receiver::Class("Post".to_string())
        );

        let src = "Post.title.up";
        assert_eq!(
            member_access_with_project(src, src.len(), Some(&index))
                .unwrap()
                .receiver,
            Receiver::Unknown
        );
        let src = "let post = Post.find(1)\npost.featured.fi";
        assert_eq!(
            member_access_with_project(src, src.len(), Some(&index))
                .unwrap()
                .receiver,
            Receiver::Unknown
        );

        // Multi-line file with dots earlier in the file: `post_path(1).` still resolves.
        let src = "let post = Post.find(1)\nlet url = post_path(1).up";
        assert_eq!(
            member_access_with_project(src, src.len(), Some(&index))
                .unwrap()
                .receiver,
            Receiver::Builtin("string")
        );

        // Renaming a generated route helper must be refused.
        let uri: Uri = "file:///app/controllers/posts_controller.sl"
            .parse()
            .unwrap();
        let ctrl = "def show(req)\n  post_path(1)\nend\n";
        let req = Request {
            uri: &uri,
            source: ctrl,
            position: Position::new(1, 4),
            template: false,
            table: None,
        };
        assert_eq!(
            rename_symbol(
                &req,
                "article_path",
                Some((&index, Some(Namespace::Global))),
                Vec::new
            ),
            Err(Refusal::GeneratedSymbol)
        );
    }
}

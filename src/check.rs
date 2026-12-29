//! The project view `soli check` reads each file against.
//!
//! The checker sees one file at a time; a running application does not. A
//! served app loads every auto-loaded directory into one environment, and a
//! script imported by an EUI window script runs in workers that load the widget
//! catalogue. This module gathers what a file can reach without naming it —
//! the library side of `soli check`, so the CLI and the corpus test
//! (`tests/check_corpus_test.rs`) read the same view.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::types::checker::ProjectBase;

/// The `.sl` files `soli check` takes from `target`: the file itself, or every
/// `.sl` file below a directory, hidden and `_`-prefixed directories skipped
/// (the rule `soli lint` walks by). Sorted, so reports come out in a stable
/// order.
pub fn source_files(target: &Path) -> Vec<PathBuf> {
    if target.is_file() {
        return vec![target.to_path_buf()];
    }
    let mut files = Vec::new();
    collect(target, &mut files);
    files.sort();
    files
}

fn collect(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if !name.starts_with('.') && !name.starts_with('_') {
                collect(&path, out);
            }
        } else if path.extension().and_then(|e| e.to_str()) == Some("sl") {
            out.push(path);
        }
    }
}

/// What an application's auto-loaded files declare at the top level, for
/// each of its files to be checked against: a served app loads them all
/// into one environment, so a name one of them declares is reachable from all
/// of them with no import.
#[derive(Debug, Default)]
pub struct Project {
    /// Every top-level name: classes, modules, `def`s, constants, variables.
    /// Declared `Any`, so a name is never undefined.
    pub names: Vec<String>,
    /// The classes, modules, enums, interfaces and `def`s declared by exactly
    /// one file, which the checker knows by their signatures. A name two files
    /// declare (`smell/duplicate-global`, or a controller's function-style
    /// action) stays a bare name: which one wins depends on load order.
    pub declarations: Vec<crate::ast::Stmt>,
    /// The classes of `app/jobs/*_job.sl`, which the loader gives
    /// `perform_later`, `perform_now` and the rest of the job facade.
    pub job_classes: Vec<String>,
    /// `level` under `[check]` in the application's `soli.toml`.
    pub level: Option<Level>,
    /// What views see on top: the `def`s of `app/helpers/` and the classes
    /// of `app/components/`, which the template engine loads.
    pub view_declarations: Vec<crate::ast::Stmt>,
    /// The top-level `def`s of `app/controllers/`: function-style actions,
    /// which a view does not call — a bare `docs_og` there is a local the
    /// action passed, not the action of that name.
    pub controller_functions: HashSet<String>,
    /// The checkers that have declared all this, one per kind of file: see
    /// [`Project::base`].
    bases: [std::sync::OnceLock<Option<ProjectBase>>; 4],
}

/// Which of the project's declarations a file sees.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sees {
    /// The auto-loaded files.
    Application,
    /// Those and the view helpers and components: a spec.
    Everything,
    /// The auto-loaded files and the view helpers: a component class.
    Helpers,
    /// `Everything` but the function-style actions: a view.
    View,
}

impl Project {
    /// What a file that sees `sees` is checked against.
    fn declarations_for(&self, sees: Sees) -> Vec<crate::ast::Stmt> {
        use crate::ast::stmt::StmtKind;
        let own = self.declarations.iter().filter(|stmt| match &stmt.kind {
            StmtKind::Function(decl) if sees == Sees::View => {
                !self.controller_functions.contains(&decl.name)
            }
            _ => true,
        });
        let views = self.view_declarations.iter().filter(|stmt| match sees {
            Sees::Application => false,
            Sees::Helpers => matches!(stmt.kind, StmtKind::Function(_)),
            Sees::Everything | Sees::View => true,
        });
        own.chain(views).cloned().collect()
    }

    /// The project declared once for every file that sees `sees`: declaring it
    /// for each file made `soli check` quadratic. `None` when a declaration is
    /// an error, which each file reports.
    fn base(&self, sees: Sees) -> Option<&ProjectBase> {
        self.bases[sees as usize]
            .get_or_init(|| {
                crate::install_runtime_hooks();
                crate::declare_scope(
                    self.job_classes.iter().cloned(),
                    &self.names,
                    &self.declarations_for(sees),
                )
                .into_base()
            })
            .as_ref()
    }
}

/// How much `soli check` reports for a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub enum Level {
    /// Not checked at all.
    Off,
    /// Only what certainly fails at run time: an undefined name or type, a
    /// member the class does not have, a call with the wrong number of
    /// arguments, calling what is not a function.
    Loose,
    /// Everything the checker knows: the default.
    #[default]
    Standard,
    /// `Standard`, and every parameter and return type must be written
    /// (`E0404`).
    Strict,
}

impl Level {
    pub fn parse(name: &str) -> Option<Self> {
        match name.trim() {
            "off" => Some(Self::Off),
            "loose" => Some(Self::Loose),
            "standard" => Some(Self::Standard),
            "strict" => Some(Self::Strict),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Loose => "loose",
            Self::Standard => "standard",
            Self::Strict => "strict",
        }
    }

    /// Whether `error` is reported at this level.
    pub fn reports(self, error: &crate::error::TypeError) -> bool {
        match self {
            Self::Off => false,
            Self::Loose => matches!(
                error.code(),
                Some("E0301" | "E0302" | "E0303" | "E0304" | "E0402" | "E0403" | "E0405")
            ),
            Self::Standard | Self::Strict => true,
        }
    }
}

/// The level a `# soli: <level>` line sets, among the comment lines at the
/// top of `source` (a shebang counts as one). Any other value is ignored.
pub fn directive(source: &str) -> Option<Level> {
    for line in source.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let comment = line.strip_prefix('#')?;
        if let Some(value) = comment.trim().strip_prefix("soli:") {
            return Level::parse(value);
        }
    }
    None
}

/// `level` under `[check]` in `root/soli.toml`.
fn configured_level(root: &Path) -> Option<Level> {
    let text = std::fs::read_to_string(root.join("soli.toml")).ok()?;
    let parsed: toml::Value = text.parse().ok()?;
    Level::parse(parsed.get("check")?.get("level")?.as_str()?)
}

/// The project around `targets`, or an empty one.
///
/// A target inside an application — `soli check app`, `soli check
/// app/controllers/posts_controller.sl` — is widened to that application's
/// root (see [`crate::app_layout::app_root`]): its auto-loaded set is what the
/// running server puts in scope, whichever subset of files is being checked.
///
/// Empty for a loose file or a directory that is not a project: the narrower
/// per-file view is right when there is no project to widen it to.
pub fn project(targets: &[PathBuf]) -> Project {
    use crate::ast::stmt::StmtKind;
    use std::collections::HashMap;

    let mut roots: Vec<PathBuf> = Vec::new();
    let mut seen_roots: HashSet<PathBuf> = HashSet::new();
    for target in targets {
        let candidates = [
            target.is_dir().then(|| target.clone()),
            crate::app_layout::app_root(target),
        ];
        // A directory of applications (`soli check examples`): each one's
        // models are declared under its own root, not the target's.
        let nested = if target.is_dir() && crate::app_layout::app_root(target).is_none() {
            crate::app_layout::nested_app_roots(target)
        } else {
            Vec::new()
        };
        for root in candidates.into_iter().flatten().chain(nested) {
            let key = root.canonicalize().unwrap_or_else(|_| root.clone());
            if seen_roots.insert(key) {
                roots.push(root);
            }
        }
    }

    let mut names: HashSet<String> = HashSet::new();
    let mut declarations: Vec<crate::ast::Stmt> = Vec::new();
    let mut seen_files: HashSet<PathBuf> = HashSet::new();
    let mut job_classes: Vec<String> = Vec::new();
    let mut controller_functions: HashSet<String> = HashSet::new();
    for target in &roots {
        for dir in crate::AUTOLOADED_DIRS {
            let dir = target.join(dir);
            if !dir.is_dir() {
                continue;
            }
            for path in source_files(&dir) {
                if crate::app_layout::is_slice_spec(&path) {
                    continue;
                }
                let key = path.canonicalize().unwrap_or_else(|_| path.clone());
                if !seen_files.insert(key) {
                    continue;
                }
                // Parse only. A neighbour that does not parse is its own error,
                // reported when its turn comes; it must not stop this file from
                // being checked.
                if let Some(class) = crate::job_class_of(&path) {
                    job_classes.push(class);
                }
                let Some(program) = parse_file(&path) else {
                    continue;
                };
                crate::lint::rules::scope::collect_program_names(&program.statements, &mut names);
                if dir.ends_with("app/controllers") || crate::is_feature_controller(&path) {
                    for stmt in &program.statements {
                        if let StmtKind::Function(decl) = &stmt.kind {
                            controller_functions.insert(decl.name.clone());
                        }
                    }
                }
                declarations.extend(program.statements.into_iter().filter(|stmt| {
                    matches!(
                        stmt.kind,
                        StmtKind::Class(_)
                            | StmtKind::Enum(_)
                            | StmtKind::Interface(_)
                            | StmtKind::Function(_)
                    ) || crate::types::checker::zeus_class_of(stmt).is_some()
                }));
            }
        }
    }

    let mut counts: HashMap<String, usize> = HashMap::new();
    for stmt in &declarations {
        if let Some(name) = declared_name(stmt) {
            *counts.entry(name.to_string()).or_default() += 1;
        }
    }
    declarations.retain(|stmt| declared_name(stmt).is_some_and(|name| counts[name] == 1));

    // A class known by its declaration must not also be bound as an `Any`
    // name: that binding would hide it, and `Pricing.new()` would build `Any`.
    for stmt in &declarations {
        if !matches!(stmt.kind, StmtKind::Function(_)) {
            if let Some(name) = declared_name(stmt) {
                names.remove(name);
            }
        }
    }
    let mut names: Vec<String> = names.into_iter().collect();
    names.sort();
    let level = roots.iter().find_map(|root| configured_level(root));
    let mut view_declarations = Vec::new();
    for root in &roots {
        for path in source_files(&root.join("app/helpers")) {
            if let Some(program) = parse_file(&path) {
                view_declarations.extend(
                    program
                        .statements
                        .into_iter()
                        .filter(|stmt| matches!(stmt.kind, StmtKind::Function(_))),
                );
            }
        }
        for path in source_files(&root.join("app/components")) {
            if let Some(program) = parse_file(&path) {
                view_declarations.extend(
                    program
                        .statements
                        .into_iter()
                        .filter(|stmt| matches!(stmt.kind, StmtKind::Class(_))),
                );
            }
        }
    }
    Project {
        names,
        declarations,
        job_classes,
        level,
        view_declarations,
        controller_functions,
        bases: Default::default(),
    }
}

fn declared_name(stmt: &crate::ast::Stmt) -> Option<&str> {
    use crate::ast::stmt::StmtKind;
    match &stmt.kind {
        StmtKind::Class(decl) => Some(&decl.name),
        StmtKind::Enum(decl) => Some(&decl.name),
        StmtKind::Interface(decl) => Some(&decl.name),
        StmtKind::Function(decl) => Some(&decl.name),
        _ => crate::types::checker::zeus_class_of(stmt).map(|(name, _)| name),
    }
}

/// The top-level names of the project around `targets` (see [`project`]).
pub fn ambient_names(targets: &[PathBuf]) -> Vec<String> {
    project(targets).names
}

/// The names `file` can reach without declaring them: the project's
/// (`project`, from [`ambient_names`]), plus the EUI widget catalogue when a
/// script of the same directory opens an `eui_window` and imports `file`,
/// directly or through another import. Such a module — a screen of
/// `examples/pocket-garden/` — runs in the window's workers, which load the
/// catalogue, but does not mention `eui_window` itself, so it read every
/// `button(…)` as undefined.
pub fn file_ambient(file: &Path, project: &[String]) -> Vec<String> {
    let mut names = project.to_vec();
    names.extend_from_slice(window_catalogue(file));
    names
}

/// The EUI widget catalogue when a window script imports `file`, else nothing.
fn window_catalogue(file: &Path) -> &'static [String] {
    #[cfg(feature = "eui")]
    if imported_by_a_window_script(file) {
        return crate::scaffold::templates::eui::catalogue_def_names();
    }
    #[cfg(not(feature = "eui"))]
    let _ = file;
    &[]
}

/// Read and check one file against `project` (see [`project`] and
/// [`file_ambient`]).
///
/// `level` is `soli check --level`; without it, the project's `soli.toml`
/// decides, and a file's own `# soli: <level>` line wins over both.
pub fn check_file(
    file: &Path,
    project: &Project,
    level: Option<Level>,
) -> std::io::Result<crate::CheckReport> {
    let source = std::fs::read_to_string(file)?;
    Ok(check_source(&source, Some(file), project, None, level))
}

/// Check an in-memory buffer `source` against `project` without touching disk
/// (used by `soli lsp` for live gradual type diagnostics and by [`check_file`]).
/// `extra_ambient` carries additional names in scope (e.g. named route helpers
/// from `config/routes.sl` or unsaved open buffers in the LSP index).
pub fn check_source(
    source: &str,
    file: Option<&Path>,
    project: &Project,
    extra_ambient: Option<&HashSet<String>>,
    level: Option<Level>,
) -> crate::CheckReport {
    // Component methods execute with the renderer's helper functions.
    // Keep ordinary application files (especially controllers) isolated.
    let component =
        file.is_some_and(|path| path.ancestors().any(|a| a.ends_with("app/components")));
    let spec = file.is_some_and(crate::is_test_path);
    let sees = match (spec, component) {
        (true, _) => Sees::Everything,
        (false, true) => Sees::Helpers,
        (false, false) => Sees::Application,
    };
    // A job file the project was not built with is not in the shared base.
    let known_job = file
        .and_then(crate::job_class_of)
        .is_none_or(|class| project.job_classes.contains(&class));
    let base = known_job.then(|| project.base(sees)).flatten();
    let (mut ambient, declarations) = match base {
        Some(_) => Default::default(),
        None => (project.names.clone(), project.declarations_for(sees)),
    };
    if let Some(file) = file {
        ambient.extend_from_slice(window_catalogue(file));
    }
    ambient.extend(extra_ambient.into_iter().flatten().cloned());
    let scope = crate::CheckScope {
        ambient: &ambient,
        declarations: &declarations,
        job_classes: &project.job_classes,
        level: level.or(project.level),
        view: false,
        base,
    };
    let mut report = crate::type_check_report_in_project(source, file, &scope);
    // Zeus says what is wrong in its own blocks, when it is installed.
    if directive(source).or(scope.level) != Some(Level::Off) {
        let mistakes = crate::interpreter::builtins::zeus_block::mistakes(source);
        report.errors.extend(mistakes.into_iter().map(Into::into));
    }
    report
}

/// The `.slv` views under `target` (or `target` itself), sorted.
pub fn view_files(target: &Path) -> Vec<PathBuf> {
    if target.is_file() {
        return if target.extension().and_then(|e| e.to_str()) == Some("slv") {
            vec![target.to_path_buf()]
        } else {
            Vec::new()
        };
    }
    let mut files = Vec::new();
    collect_ext(target, "slv", &mut files);
    files.sort();
    files
}

fn collect_ext(dir: &Path, ext: &str, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if !name.starts_with('.') && !name.starts_with('_') {
                collect_ext(&path, ext, out);
            }
        } else if path.extension().and_then(|e| e.to_str()) == Some(ext) {
            out.push(path);
        }
    }
}

/// Read and check one `.slv` view: the Soli code of its tags, as one program
/// with the template's line numbers, against the project, the view helpers,
/// `app/helpers/` and `app/components/` (see `TypeChecker::check_as_view`).
pub fn check_view(
    file: &Path,
    project: &Project,
    level: Option<Level>,
) -> std::io::Result<crate::CheckReport> {
    let template = std::fs::read_to_string(file)?;
    let code = match crate::template::parser::extract_lintable_code(&template) {
        Ok(code) => code,
        Err(message) => {
            let line = crate::template::parser::error_line(&message).unwrap_or(1);
            let span = crate::span::Span::new(0, 0, line, 1);
            return Ok(crate::CheckReport {
                errors: vec![crate::error::ParserError::general(message, span).into()],
                warnings: Vec::new(),
                sources: crate::error::source_map::SourceSet::new(&template, Some(file)),
            });
        }
    };
    let base = project.base(Sees::View);
    let declarations = match base {
        Some(_) => Vec::new(),
        None => project.declarations_for(Sees::View),
    };
    let scope = crate::CheckScope {
        ambient: &project.names,
        declarations: &declarations,
        job_classes: &project.job_classes,
        level: level.or(project.level),
        view: true,
        base,
    };
    Ok(crate::type_check_report_in_project(
        &code,
        Some(file),
        &scope,
    ))
}

fn parse_file(path: &Path) -> Option<crate::ast::Program> {
    parse_source(&std::fs::read_to_string(path).ok()?)
}

fn parse_source(source: &str) -> Option<crate::ast::Program> {
    let tokens = crate::lexer::Scanner::new(source).scan_tokens().ok()?;
    crate::parser::Parser::new(tokens).parse().ok()
}

#[cfg(feature = "eui")]
fn imported_by_a_window_script(file: &Path) -> bool {
    // An application's files get the catalogue through the project instead.
    if crate::app_layout::app_root(file).is_some() {
        return false;
    }
    let Some(dir) = file.parent() else {
        return false;
    };
    let Ok(target) = file.canonicalize() else {
        return false;
    };
    let dir = if dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        dir
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let script = entry.path();
        if script.extension().and_then(|e| e.to_str()) != Some("sl") {
            continue;
        }
        // Cheap test first: only a script naming the builtin can open a window.
        let Ok(source) = std::fs::read_to_string(&script) else {
            continue;
        };
        if !source.contains("eui_window") {
            continue;
        }
        let Some(program) = parse_file(&script) else {
            continue;
        };
        if !crate::serve::eui::script::mentions_eui_window(&program) {
            continue;
        }
        if imports_reach(&script, &program, &target) {
            return true;
        }
    }
    false
}

/// Whether `target` is among the files `script` imports by a relative path,
/// transitively.
#[cfg(feature = "eui")]
fn imports_reach(script: &Path, program: &crate::ast::Program, target: &Path) -> bool {
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut pending: Vec<(PathBuf, Vec<String>)> =
        vec![(script.to_path_buf(), relative_imports(program))];
    while let Some((from, imports)) = pending.pop() {
        let base = from.parent().map(Path::to_path_buf).unwrap_or_default();
        for import in imports {
            let Ok(path) = base.join(&import).canonicalize() else {
                continue;
            };
            if path == target {
                return true;
            }
            if seen.insert(path.clone()) {
                if let Some(program) = parse_file(&path) {
                    pending.push((path, relative_imports(&program)));
                }
            }
        }
    }
    false
}

#[cfg(feature = "eui")]
fn relative_imports(program: &crate::ast::Program) -> Vec<String> {
    use crate::ast::stmt::StmtKind;

    program
        .statements
        .iter()
        .filter_map(|stmt| match &stmt.kind {
            StmtKind::Import(decl) if decl.path.starts_with('.') => Some(decl.path.clone()),
            _ => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    type Done = Result<(), Box<dyn std::error::Error>>;

    const APP: &[(&str, &str)] = &[
        ("soli.toml", ""),
        ("config/routes.sl", "get(\"/\", \"posts#index\")\n"),
        (
            "app/models/post.sl",
            "class Post < Model\n  def title_of(n: Int) -> String\n    \"p#{n}\"\n  end\nend\n",
        ),
        (
            "app/services/pricing.sl",
            "interface Priced\n  def total(n: Int) -> Int\nend\n\nabstract class Base\n  abstract def total(n: Int) -> Int\nend\n\nclass Pricing < Base\n  def total(n: Int) -> Int\n    n * 2\n  end\nend\n",
        ),
        (
            "app/services/broken.sl",
            "class Late < Base\nend\n\nPricing.new().total(\"x\")\nPricing.new().totl(1)\nshout(1, 2)\nnowhere_at_all()\n",
        ),
        (
            "app/controllers/posts_controller.sl",
            "def shout(text: String) -> String\n  text.upcase\nend\n\nclass PostsController < Controller\n  # GET /\n  def index\n    @label = shout(3)\n    @price = Pricing.new().total(1) + \"x\"\n    euros(1)\n  end\nend\n",
        ),
        (
            "app/jobs/mail_job.sl",
            "class MailJob\n  def perform(id: Int)\n    MailJob.perform_later(id)\n    MailJob.perform_never(id)\n  end\nend\n",
        ),
        (
            "app/helpers/money.sl",
            "def euros(n: Int) -> String\n  \"#{n} EUR\"\nend\n",
        ),
        (
            "app/components/card_component.sl",
            "class CardComponent\n  def price\n    euros(\"1\") + shout(2)\n  end\nend\n",
        ),
        (
            "app/views/posts/index.html.slv",
            "<%= euros(\"x\") %><%= shout(\"a\") %><%= Pricing.new().totl(1) %>\n",
        ),
        (
            "tests/pricing_spec.sl",
            "describe(\"p\") do\n  test(\"t\") do\n    assert_eq(Pricing.new().total(\"1\"), euros(2, 3))\n    CardComponent.new().prce\n  end\nend\n",
        ),
    ];

    fn lines(report: &crate::CheckReport) -> Vec<String> {
        let errors = report.errors.iter().map(|e| format!("error {e}"));
        let warnings = report.warnings.iter().map(|w| format!("warning {w}"));
        errors.chain(warnings).collect()
    }

    /// Every file of an application gets the report it had when the whole
    /// project was declared again for it, whatever kind of file it is.
    #[test]
    fn a_shared_base_reports_what_declaring_the_project_again_does() -> Done {
        let dir = tempfile::tempdir()?;
        let root = dir.path().canonicalize()?;
        for (rel, contents) in APP {
            let path = root.join(rel);
            std::fs::create_dir_all(path.parent().ok_or("no parent")?)?;
            std::fs::write(path, contents)?;
        }
        let shared = project(std::slice::from_ref(&root));
        let again = project(std::slice::from_ref(&root));
        for base in &again.bases {
            base.set(None).map_err(|_| "a base was already there")?;
        }
        // Names only an editor knows: a route helper, and one the project
        // declares, whose signature must win.
        let editor: HashSet<String> = ["nowhere_at_all", "shout", "Pricing"]
            .map(String::from)
            .into();
        let mut reported = 0;
        for (rel, _) in &APP[2..] {
            let path = root.join(rel);
            let check = |project: &Project, extra: Option<&HashSet<String>>| {
                if rel.ends_with(".slv") {
                    return check_view(&path, project, None).map(|report| lines(&report));
                }
                let source = std::fs::read_to_string(&path)?;
                let report = check_source(&source, Some(&path), project, extra, None);
                Ok(lines(&report))
            };
            for extra in [None, Some(&editor)] {
                let expected = check(&again, extra)?;
                assert_eq!(check(&shared, extra)?, expected, "{rel}");
                // The first file's declarations must not reach the next one.
                assert_eq!(check(&shared, extra)?, expected, "{rel}, once more");
                reported += expected.len();
            }
        }
        assert!(shared
            .bases
            .iter()
            .all(|base| matches!(base.get(), Some(Some(_)))));
        assert!(
            reported >= 14,
            "only {reported} findings: the files check nothing"
        );
        Ok(())
    }

    /// A declaration that is itself an error is in the report of every file:
    /// no base is kept then.
    #[test]
    fn a_project_with_a_wrong_declaration_has_no_shared_base() -> Done {
        let source = "struct Order\n  code: String(format: \"[\")\nend\n";
        let program = parse_source(source).ok_or("the struct does not parse")?;
        let project = Project {
            declarations: program.statements,
            ..Project::default()
        };
        assert!(project.base(Sees::Application).is_none());
        assert!(!check_source("x = 1\n", None, &project, None, None)
            .errors
            .is_empty());
        Ok(())
    }
}

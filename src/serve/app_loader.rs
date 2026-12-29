//! Application Loader
//!
//! This module handles loading controllers, models, middleware, and executing files.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::error::RuntimeError;
use crate::interpreter::builtins::router::register_controller_action;
use crate::interpreter::{Interpreter, Value};
use crate::serve::middleware::{
    clear_middleware, extract_middleware_functions, register_middleware_with_options,
    scan_middleware_files,
};
use crate::serve::router::derive_routes_from_controller;
use crate::span::Span;

/// Scan for all controller files in the controllers directory, walking
/// subdirectories recursively. Returns files sorted so parent controllers are
/// loaded before children.
pub(crate) fn scan_controllers(controllers_dir: &Path) -> Result<Vec<PathBuf>, RuntimeError> {
    let mut controllers = Vec::new();
    collect_controllers_recursive(controllers_dir, &mut controllers).map_err(|e| {
        RuntimeError::General {
            message: format!("Failed to read controllers directory: {}", e),
            span: Span::default(),
        }
    })?;

    sort_controllers_by_dependency(&mut controllers);

    Ok(controllers)
}

fn collect_controllers_recursive(dir: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
    for entry in crate::platform::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            collect_controllers_recursive(&path, out)?;
        } else if path.extension().is_some_and(|ext| ext == "sl") {
            if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                if name.ends_with("_controller.sl") {
                    out.push(path);
                }
            }
        }
    }
    Ok(())
}

/// Derive a controller key from a controller file path relative to the
/// `app/controllers/` root. The trailing `_controller` is stripped and path
/// separators are normalized to `/`.
///
/// - `users_controller.sl` → `users`
/// - `admin/merchants_controller.sl` → `admin/merchants`
pub(crate) fn controller_key_from_path(controllers_dir: &Path, controller_path: &Path) -> String {
    let rel = controller_path
        .strip_prefix(controllers_dir)
        .unwrap_or(controller_path);
    let stem_path = rel.with_extension("");
    let key: String = stem_path
        .components()
        .filter_map(|c| match c {
            std::path::Component::Normal(s) => s.to_str(),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/");
    key.trim_end_matches("_controller").to_string()
}

/// Sort controller files so parent controllers are loaded before children.
/// Uses topological sort based on the `extends` declarations in each file.
/// Within each dependency level, files are sorted alphabetically for deterministic
/// ordering regardless of filesystem `read_dir` order.
pub(crate) fn sort_controllers_by_dependency(controllers: &mut Vec<PathBuf>) {
    if controllers.len() <= 1 {
        return;
    }

    // Sort input alphabetically first so each dependency round has deterministic order
    controllers.sort();

    // Parse each file to extract class name and superclass
    let metas: Vec<(PathBuf, Option<String>, Option<String>)> = controllers
        .drain(..)
        .map(|path| {
            let (class_name, superclass) = crate::platform::fs::read(&path)
                .ok()
                .map(|bytes| {
                    if crate::bundle::is_ast_blob(&bytes) {
                        crate::bundle::deserialize_program(&bytes)
                            .map(|p| {
                                (
                                    extract_class_name_from_program(&p),
                                    extract_superclass_from_program(&p),
                                )
                            })
                            .unwrap_or((None, None))
                    } else {
                        let source = String::from_utf8_lossy(&bytes);
                        (
                            extract_class_name_from_source(&source),
                            extract_superclass_from_source(&source),
                        )
                    }
                })
                .unwrap_or((None, None));
            (path, class_name, superclass)
        })
        .collect();

    // Topological sort: controllers whose superclass is already defined can be loaded
    let mut sorted = Vec::with_capacity(metas.len());
    let mut remaining: Vec<_> = metas;
    let mut defined: HashSet<String> = HashSet::new();
    defined.insert("Controller".to_string());

    let max_rounds = remaining.len() + 1;
    for _ in 0..max_rounds {
        if remaining.is_empty() {
            break;
        }

        let mut next_remaining = Vec::new();
        let mut made_progress = false;

        for (path, class_name, superclass) in remaining {
            let can_load = match &superclass {
                Some(parent) => defined.contains(parent.as_str()),
                None => true,
            };

            if can_load {
                if let Some(ref cn) = class_name {
                    defined.insert(cn.clone());
                }
                sorted.push(path);
                made_progress = true;
            } else {
                next_remaining.push((path, class_name, superclass));
            }
        }

        remaining = next_remaining;

        if !made_progress {
            // Circular dependency or missing parent — load remaining in any order
            for (path, _, _) in remaining {
                sorted.push(path);
            }
            break;
        }
    }

    *controllers = sorted;
}

/// Derive routes from a controller file that may be source text or a
/// serialized AST (protected bundle).
fn derive_routes_for_file(
    path: &Path,
    route_input: &str,
) -> Result<Vec<crate::serve::router::ControllerRoute>, RuntimeError> {
    let bytes = crate::platform::fs::read(path).map_err(|e| RuntimeError::General {
        message: format!("Failed to read controller file: {}", e),
        span: Span::default(),
    })?;
    if crate::bundle::is_ast_blob(&bytes) {
        let program =
            crate::bundle::deserialize_program(&bytes).map_err(|e| RuntimeError::General {
                message: format!("Failed to load '{}': {}", path.display(), e),
                span: Span::default(),
            })?;
        crate::serve::router::derive_routes_from_program(route_input, &program)
    } else {
        let source = String::from_utf8_lossy(&bytes);
        derive_routes_from_controller(route_input, &source)
    }
}

/// AST twin of `extract_class_name_from_source`, for protected bundles
/// whose `.sl` files are serialized ASTs.
fn extract_class_name_from_program(program: &crate::ast::Program) -> Option<String> {
    program.statements.iter().find_map(|stmt| match &stmt.kind {
        crate::ast::StmtKind::Class(decl) => Some(decl.name.clone()),
        _ => None,
    })
}

/// AST twin of `extract_superclass_from_source`.
fn extract_superclass_from_program(program: &crate::ast::Program) -> Option<String> {
    program.statements.iter().find_map(|stmt| match &stmt.kind {
        crate::ast::StmtKind::Class(decl) => decl.superclass.clone(),
        _ => None,
    })
}

/// Extract the class name from source (e.g., "class PostsController ..." -> "PostsController").
fn extract_class_name_from_source(source: &str) -> Option<String> {
    for line in source.lines() {
        let trimmed = line.trim();
        if let Some(after_class) = trimmed.strip_prefix("class ") {
            return after_class.split_whitespace().next().map(String::from);
        }
    }
    None
}

/// Extract the superclass name from source (e.g., "class X extends BaseController" -> "BaseController").
fn extract_superclass_from_source(source: &str) -> Option<String> {
    for line in source.lines() {
        let trimmed = line.trim();
        if let Some(after_class) = trimmed.strip_prefix("class ") {
            if let Some(pos) = after_class.find(" extends ") {
                let after_extends = &after_class[pos + 9..];
                return after_extends.split_whitespace().next().map(String::from);
            }
            if let Some(pos) = after_class.find(" < ") {
                let after_lt = &after_class[pos + 3..];
                return after_lt.split_whitespace().next().map(String::from);
            }
        }
    }
    None
}

/// Scan `app/jobs/` for `*_job.sl` files (recursive). Sorted alphabetically.
pub(crate) fn scan_jobs(jobs_dir: &Path) -> Result<Vec<PathBuf>, RuntimeError> {
    let mut out = Vec::new();
    if !crate::platform::fs::exists(jobs_dir) {
        return Ok(out);
    }
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
        for entry in crate::platform::fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            let file_type = entry.file_type()?;
            if file_type.is_dir() {
                walk(&path, out)?;
            } else if path.extension().is_some_and(|ext| ext == "sl") {
                if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                    if name.ends_with("_job.sl") {
                        out.push(path);
                    }
                }
            }
        }
        Ok(())
    }
    walk(jobs_dir, &mut out).map_err(|e| RuntimeError::General {
        message: format!("Failed to read jobs directory: {}", e),
        span: Span::default(),
    })?;
    out.sort();
    Ok(out)
}

/// Convert `email_job.sl` (a path under `app/jobs/`) to the expected class
/// name `EmailJob`. `subdir/email_job.sl` → `EmailJob` (subdirs are ignored
/// for class naming; users can namespace via subdirectories purely for
/// organization).
pub(crate) fn job_class_name_from_path(job_path: &Path) -> String {
    let stem = job_path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    let mut out = String::new();
    let mut capitalize_next = true;
    for ch in stem.chars() {
        if ch == '_' {
            capitalize_next = true;
        } else if capitalize_next {
            out.push(ch.to_ascii_uppercase());
            capitalize_next = false;
        } else {
            out.push(ch);
        }
    }
    out
}

/// Load all `app/jobs/*_job.sl` files for a worker. Each loaded class gets
/// facade methods (`perform_now`, `perform_later`, `perform_in`, `perform_at`,
/// `schedule_cron`) injected. When `worker_id == 0`, classes that declare
/// `static cron = "..."` are upserted into the cron registry (best effort;
/// failure is logged but does not abort startup).
///
/// Jobs are executed by the in-process job engine (`crate::jobs`), so there is
/// no inbound callback route to register.
pub(crate) fn load_jobs_in_worker(
    worker_id: usize,
    interpreter: &mut Interpreter,
    jobs_dir: &Path,
    // Whether this loader may upsert `static cron` schedules (only the
    // designated web worker 0 does). Background-pool loaders pass `false` so they
    // never duplicate the cron registration the web pool already performed.
    sync_cron: bool,
) {
    let mut job_files = match scan_jobs(jobs_dir) {
        Ok(files) => files,
        Err(e) => {
            eprintln!("Worker {}: Error scanning jobs directory: {}", worker_id, e);
            return;
        }
    };
    // The `*_job.sl` files of `app/features/`, after `app/jobs/`.
    if let Some(app_dir) = jobs_dir.parent() {
        job_files.extend(feature_files(app_dir).jobs);
    }

    // `static cron` schedules this loader upserts, written after the loop on a
    // thread of their own (see `sync_static_crons`).
    let mut static_crons: Vec<(String, String, String)> = Vec::new();

    for path in &job_files {
        let expected_class = job_class_name_from_path(path);
        if let Err(e) = execute_file(interpreter, path) {
            eprintln!(
                "Worker {}: Error loading {}: {}",
                worker_id,
                path.display(),
                e
            );
            continue;
        }

        let class_value = interpreter.environment.borrow().get(&expected_class);
        let Some(Value::Class(class_rc)) = class_value else {
            eprintln!(
                "Worker {}: expected class `{}` in {}",
                worker_id,
                expected_class,
                path.display()
            );
            continue;
        };

        // Inject facade methods (perform_now, perform_later, perform_in, ...).
        let new_class = crate::interpreter::builtins::jobs::inject_facade_methods(&class_rc);
        let class_value = Value::Class(std::rc::Rc::new(new_class));
        interpreter
            .environment
            .borrow_mut()
            .define(expected_class.clone(), class_value.clone());

        // Register in the mode-independent job registry so the pool's runner can
        // resolve it under the prod VM, which never populates the interpreter's
        // `CURRENT_ENV`.
        crate::interpreter::builtins::jobs::register_job_class_in_registry(
            &expected_class,
            class_value,
        );

        // Worker 0 only: upsert `static cron` schedules into the cron registry.
        if worker_id == 0 && sync_cron {
            if let Some(expr) = crate::interpreter::builtins::jobs::read_static_cron(&class_rc) {
                let cron_name =
                    crate::interpreter::builtins::jobs::class_name_to_snake(&expected_class);
                static_crons.push((cron_name, expr, expected_class.clone()));
            }
        }
    }
    sync_static_crons(worker_id, static_crons);
}

/// Upsert the `static cron` schedules off the boot path.
///
/// Each one is a database write, made synchronously while the server booted:
/// on an app with a few scheduled jobs, the writes and the HTTP client built
/// for them were a third of the time before the server listened, and a woken
/// app's first request waited on them. No request needs them — the job poller
/// reads the schedules on its own passes, and a cron's first firing is in the
/// future — so they are written by a thread of their own, bound to the
/// tenant that booted.
fn sync_static_crons(worker_id: usize, crons: Vec<(String, String, String)>) {
    if crons.is_empty() {
        return;
    }
    // A Worker fires no cron from the job table (and has no thread to write
    // them from): Cloudflare Cron Triggers run them (`jobs::edge_cron`). One
    // that needs seconds cannot be a trigger; say so at boot.
    if crate::jobs::edge_cron::enabled() {
        for (_, expr, class) in &crons {
            if let Err(e) = crate::jobs::edge_cron::trigger(expr) {
                eprintln!("static cron on {class} cannot run on the edge: {e}");
            }
        }
        crate::jobs::edge_cron::set(
            crons
                .into_iter()
                .map(
                    |(name, expression, class)| crate::jobs::edge_cron::EdgeCron {
                        name,
                        class,
                        expression,
                    },
                )
                .collect(),
        );
        return;
    }
    let tenant = crate::serve::tenant::current_id();
    let spawned = std::thread::Builder::new()
        .name("cron-sync".into())
        .spawn(move || {
            crate::serve::tenant::bind_current(tenant);
            for (cron_name, expr, class_name) in crons {
                if let Err(e) = crate::interpreter::builtins::jobs::register_static_cron(
                    &cron_name,
                    &expr,
                    &class_name,
                ) {
                    eprintln!(
                        "Worker {}: failed to register static cron for {}: {}",
                        worker_id, class_name, e
                    );
                }
            }
        });
    if let Err(e) = spawned {
        eprintln!("Worker {worker_id}: could not start the cron-sync thread: {e}");
    }
}

/// Load all model files.
pub(crate) fn load_models(
    interpreter: &mut Interpreter,
    models_dir: &Path,
) -> Result<(), RuntimeError> {
    load_sl_dir_recursive(interpreter, models_dir)
}

/// Execute every `.sl` file under `dir`, recursing into subdirectories so
/// nested layouts like `app/models/billing/invoice.sl` or
/// `app/services/payments/stripe.sl` are auto-loaded too (mirrors how
/// controllers already support nested namespaces).
///
/// Within each directory, files are loaded in sorted order and *before* its
/// subdirectories (top-down). Soli executes files eagerly, so a base class in
/// `models/base_model.sl` is defined before a `models/admin/user.sl` that
/// extends it; keep cross-file superclasses at an equal-or-shallower depth.
///
/// One exception: files that declare a value object (a domain event is one),
/// an enum or a mixin module (a `module` with no `class` in it — one that
/// wraps a class is a bounded context) load first, wherever they sit — `value_field
/// :price, Price` in `invoice.sl` names a class that `price.sl` (or
/// `values/price.sl`) would only define later, and `include Publishable` in
/// `post.sl` names the module of `concerns/publishable.sl`, a subdirectory.
fn load_sl_dir_recursive(interpreter: &mut Interpreter, dir: &Path) -> Result<(), RuntimeError> {
    for path in ordered_sl_files(dir)? {
        execute_file(interpreter, &path)?;
    }
    Ok(())
}

/// The `.sl` files under `dir` in the order [`load_sl_dir_recursive`] runs
/// them: value-object, domain-event and enum files first, then each
/// directory's files sorted, then its subdirectories.
fn ordered_sl_files(dir: &Path) -> Result<Vec<PathBuf>, RuntimeError> {
    let mut files = Vec::new();
    collect_sl_files(dir, &mut files)?;
    Ok(in_rank_order(files))
}

/// `files` (from [`collect_sl_files`]) by [`ValueRank`], each rank keeping
/// the folder order.
fn in_rank_order(mut files: Vec<(PathBuf, ValueRank)>) -> Vec<PathBuf> {
    files.sort_by_key(|(_, rank)| *rank);
    files.into_iter().map(|(path, _)| path).collect()
}

/// The order `soli serve` loads `app/models`, `app/services` and the other
/// auto-loaded folders in, subfolders included — for `soli test`, whose spec
/// process preloads the same files and must see the same classes: a model in
/// a bounded context (`app/models/billing/invoice.sl`) included. Empty when
/// the folder cannot be read.
pub fn sl_load_order(dir: &Path) -> Vec<PathBuf> {
    ordered_sl_files(dir).unwrap_or_default()
}

/// The `.sl` files of `app/controllers/` in the order `soli serve` loads
/// them: a parent controller before the ones that extend it, wherever each
/// sits in the tree (`account_controller.sl` extending the
/// `AccountDashboardController` of `account/dashboard_controller.sl`).
pub fn controller_load_order(dir: &Path) -> Vec<PathBuf> {
    let mut files = sl_load_order(dir);
    sort_controllers_by_dependency(&mut files);
    files
}

/// When a file loads among the others of its folder tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum ValueRank {
    /// Only value objects, domain events, enums or a mixin module: first,
    /// wherever it sits — the classes a `value_field` or an `include`
    /// elsewhere names when it loads.
    Values,
    /// A value object, event or enum beside other classes (an event declared
    /// next to the model that records it): after the files of values alone,
    /// whose classes its models may name — before, `value_field(:total,
    /// Amount)` in `billing/invoice.sl` beside `class InvoicePaid <
    /// DomainEvent` ran before `values/amount.sl` and the app did not boot.
    Mixed,
    /// Everything else, in folder order.
    Plain,
}

/// The [`ValueRank`] of a file's source — a textual look, before anything is
/// parsed. A protected bundle's serialized AST is never matched: it loads in
/// plain order.
fn value_rank(source: &[u8]) -> ValueRank {
    if crate::bundle::is_ast_blob(source) {
        return ValueRank::Plain;
    }
    let text = String::from_utf8_lossy(source);
    let lines = || text.lines().map(str::trim_start);
    let is_value_class = |line: &str| {
        line.split_once('<')
            .is_some_and(|(_, parent)| matches!(parent.trim(), "ValueObject" | "DomainEvent"))
    };
    // A module that holds a class is a bounded context (`module Care` around
    // `class Entry < Model`), not a mixin: it keeps the plain order, after the
    // folder's own files — a `const` of `app/models/_vocabulary.sl` that its
    // validations read must exist first (2.36.0 regression).
    let declares_class = lines().any(|line| line.starts_with("class "));
    let declares_values = lines().any(|line| {
        line.starts_with("enum ")
            || (line.starts_with("module ") && !declares_class)
            || (line.starts_with("class ") && is_value_class(line))
    });
    let declares_other_class =
        lines().any(|line| line.starts_with("class ") && !is_value_class(line));
    match (declares_values, declares_other_class) {
        (true, false) => ValueRank::Values,
        (true, true) => ValueRank::Mixed,
        (false, _) => ValueRank::Plain,
    }
}

/// The `.sl` files under `dir`, in load order — each directory's files
/// sorted, then its subdirectories — each with its [`ValueRank`].
fn collect_sl_files(dir: &Path, out: &mut Vec<(PathBuf, ValueRank)>) -> Result<(), RuntimeError> {
    let mut files: Vec<PathBuf> = Vec::new();
    let mut subdirs: Vec<PathBuf> = Vec::new();

    for entry in crate::platform::fs::read_dir(dir)
        .map_err(|e| RuntimeError::General {
            message: format!("Failed to read models directory: {}", e),
            span: Span::default(),
        })?
        .flatten()
    {
        let path = entry.path();
        // `file_type()` (unlike `crate::platform::fs::is_dir(&path)`) does not follow symlinks, so a
        // symlinked directory can't send the recursion into a loop — matching
        // the controller/job scanners.
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            subdirs.push(path);
        } else if path.extension().is_some_and(|ext| ext == "sl") {
            files.push(path);
        }
    }

    // Deterministic order: read_dir yields entries in arbitrary OS order.
    files.sort();
    subdirs.sort();

    for path in files {
        let rank = crate::platform::fs::read(&path)
            .map(|bytes| value_rank(&bytes))
            .unwrap_or(ValueRank::Plain);
        out.push((path, rank));
    }
    for subdir in &subdirs {
        collect_sl_files(subdir, out)?;
    }
    Ok(())
}

/// The `.sl` files of `app/features/`, one folder per use case
/// (`app/features/billing/pay_invoice/`), sorted by what loads them.
///
/// A slice holds every kind of file a use case needs, so the folder no longer
/// says what a file is: its name does, as everywhere else in an application —
/// `*_controller.sl` with the controllers, `*_job.sl` with the jobs,
/// `*_spec.sl` with the specs (never loaded by the server). A file calling
/// `subscribe(…)` at its top level registers subscribers, which run after
/// the jobs they name. Everything else (models, value objects, services,
/// policies, mailers) loads with the models, value objects and enums first,
/// as [`sl_load_order`] does.
#[derive(Debug, Default, PartialEq)]
pub struct FeatureFiles {
    pub code: Vec<PathBuf>,
    pub controllers: Vec<PathBuf>,
    pub jobs: Vec<PathBuf>,
    pub subscribers: Vec<PathBuf>,
}

/// [`FeatureFiles`] of the application whose `app/` is `app_dir`: empty
/// without `app/features/`, or when it cannot be read.
pub fn feature_files(app_dir: &Path) -> FeatureFiles {
    let dir = app_dir.join("features");
    let mut out = FeatureFiles::default();
    if !crate::platform::fs::is_dir(&dir) {
        return out;
    }
    let mut files = Vec::new();
    // ignored: an unreadable folder loads nothing, as for `app/models`.
    let _ = collect_sl_files(&dir, &mut files);
    for path in in_rank_order(files) {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if name.ends_with("_spec.sl") {
            continue;
        }
        let action = if name.ends_with("_controller.sl") {
            None
        } else {
            feature_action(&path)
        };
        if let Some(action) = &action {
            // Known before its file loads: the loader looks its class up by
            // key to tell a class-based controller from a function one.
            note_action(action);
        }
        if name.ends_with("_controller.sl") || action.is_some() {
            out.controllers.push(path);
        } else if name.ends_with("_job.sl") {
            out.jobs.push(path);
        } else if crate::platform::fs::read(&path).is_ok_and(|bytes| subscribes(&bytes)) {
            out.subscribers.push(path);
        } else {
            out.code.push(path);
        }
    }
    sort_controllers_by_dependency(&mut out.controllers);
    out.jobs.sort();
    out
}

/// The route key of a slice's controller, read from its class, since the
/// slice's folder is named after the use case: `Billing::PayInvoiceController`
/// → `billing/pay_invoice`, `InvoicesController` → `invoices` — the key under
/// which `config/routes.sl` names it (`"billing/pay_invoice#create"`) and
/// under which `app/controllers/billing/pay_invoice_controller.sl` would be
/// found. An error names the file when it declares no `…Controller` class.
pub fn feature_controller_key(path: &Path) -> Result<String, String> {
    let program = parse_app_file(path).map_err(|e| format!("{}: {}", path.display(), e))?;
    feature_controller_key_of(&program).ok_or_else(|| {
        format!(
            "{}: a controller in app/features/ declares a class named `…Controller`, which gives its route key",
            path.display()
        )
    })
}

/// [`feature_controller_key`] of a parsed file — a protected bundle's build
/// reads it from the source it is about to serialize.
pub(crate) fn feature_controller_key_of(program: &crate::ast::Program) -> Option<String> {
    if let Some(action) = action_of(program) {
        return Some(action.key);
    }
    fn find(class: &crate::ast::ClassDecl, modules: &mut Vec<String>) -> Option<String> {
        if !class.is_module && class.name.ends_with("Controller") {
            let stem = class.name.trim_end_matches("Controller");
            let mut parts: Vec<String> = modules
                .iter()
                .map(|m| crate::interpreter::builtins::jobs::class_name_to_snake(m))
                .collect();
            parts.push(crate::interpreter::builtins::jobs::class_name_to_snake(
                stem,
            ));
            return Some(parts.join("/"));
        }
        if class.is_module {
            modules.push(class.name.clone());
        }
        let found = class
            .nested_classes
            .iter()
            .find_map(|nested| find(nested, modules));
        if class.is_module {
            modules.pop();
        }
        found
    }
    program.statements.iter().find_map(|stmt| {
        let mut stmt = stmt;
        while let crate::ast::StmtKind::Export(inner) = &stmt.kind {
            stmt = inner;
        }
        match &stmt.kind {
            crate::ast::StmtKind::Class(class) => find(class, &mut Vec::new()),
            _ => None,
        }
    })
}

/// A slice's `class PayInvoice < Action` (#1298): a controller with one
/// action, `call`, that declares its routes in its body.
#[derive(Debug, Clone, PartialEq)]
pub struct FeatureAction {
    /// `billing/pay_invoice`, from `Billing::PayInvoice`: the route key.
    pub key: String,
    /// `Billing::PayInvoice`
    pub class_name: String,
    /// `("POST", "/invoices/:id/pay")`, in the order written.
    pub routes: Vec<(String, String)>,
}

/// The [`FeatureAction`] a file of `app/features/` declares, if it does. A
/// textual look first (`< Action`), so the other files are not parsed.
pub fn feature_action(path: &Path) -> Option<FeatureAction> {
    let bytes = crate::platform::fs::read(path).ok()?;
    if !crate::bundle::is_ast_blob(&bytes) && !String::from_utf8_lossy(&bytes).contains("< Action")
    {
        return None;
    }
    action_of(&parse_app_file(path).ok()?)
}

/// [`feature_action`] of a parsed file.
pub(crate) fn action_of(program: &crate::ast::Program) -> Option<FeatureAction> {
    fn find(class: &crate::ast::ClassDecl, modules: &mut Vec<String>) -> Option<FeatureAction> {
        if !class.is_module && class.superclass.as_deref() == Some("Action") {
            let mut parts: Vec<String> = modules
                .iter()
                .map(|m| crate::interpreter::builtins::jobs::class_name_to_snake(m))
                .collect();
            parts.push(crate::interpreter::builtins::jobs::class_name_to_snake(
                &class.name,
            ));
            let mut qualified = modules.clone();
            qualified.push(class.name.clone());
            let routes = class
                .class_statements
                .iter()
                .filter_map(|stmt| {
                    let crate::ast::StmtKind::Expression(expr) = &stmt.kind else {
                        return None;
                    };
                    let crate::ast::ExprKind::Call { callee, arguments } = &expr.kind else {
                        return None;
                    };
                    let crate::ast::ExprKind::Variable(verb) = &callee.kind else {
                        return None;
                    };
                    if !["get", "post", "put", "patch", "delete"].contains(&verb.as_str()) {
                        return None;
                    }
                    match arguments.first() {
                        Some(crate::ast::expr::Argument::Positional(path)) => match &path.kind {
                            crate::ast::ExprKind::StringLiteral(path) => {
                                Some((verb.to_uppercase(), path.clone()))
                            }
                            _ => None,
                        },
                        _ => None,
                    }
                })
                .collect();
            return Some(FeatureAction {
                key: parts.join("/"),
                class_name: qualified.join("::"),
                routes,
            });
        }
        if class.is_module {
            modules.push(class.name.clone());
        }
        let found = class
            .nested_classes
            .iter()
            .find_map(|nested| find(nested, modules));
        if class.is_module {
            modules.pop();
        }
        found
    }
    program.statements.iter().find_map(|stmt| {
        let mut stmt = stmt;
        while let crate::ast::StmtKind::Export(inner) = &stmt.kind {
            stmt = inner;
        }
        match &stmt.kind {
            crate::ast::StmtKind::Class(class) => find(class, &mut Vec::new()),
            _ => None,
        }
    })
}

/// The `Action`s the application declares, by route key (`billing/pay_invoice`
/// → `Billing::PayInvoice`): [`crate::serve::router::lookup_controller_class`]
/// reads it, since an Action's class name does not end in `Controller`.
static ACTIONS: std::sync::LazyLock<std::sync::RwLock<std::collections::HashMap<String, String>>> =
    std::sync::LazyLock::new(Default::default);

fn note_action(action: &FeatureAction) {
    if let Ok(mut known) = ACTIONS.write() {
        known.insert(action.key.clone(), action.class_name.clone());
    }
}

/// The class of the `Action` keyed `key`, if one is declared.
pub(crate) fn action_class_name(key: &str) -> Option<String> {
    ACTIONS.read().ok()?.get(key).cloned()
}

/// Register the routes the `Action`s of `app/features/` declare, after
/// `config/routes.sl`: `post "/invoices/:id/pay"` in `Billing::PayInvoice`
/// is `POST /invoices/:id/pay` → `billing/pay_invoice#call`, named
/// `billing_pay_invoice` (`billing_pay_invoice_path`). A route that
/// `config/routes.sl` or another Action already declares stops the boot,
/// naming both.
pub fn register_action_routes(app_dir: &Path) -> Result<(), String> {
    let actions: Vec<(PathBuf, FeatureAction)> = feature_files(app_dir)
        .controllers
        .into_iter()
        .filter_map(|path| feature_action(&path).map(|action| (path, action)))
        .collect();
    if let Ok(mut known) = ACTIONS.write() {
        known.clear();
        for (_, action) in &actions {
            known.insert(action.key.clone(), action.class_name.clone());
        }
    }
    let existing = crate::interpreter::builtins::server::get_routes();
    let mut declared: Vec<(String, String, String)> = Vec::new();
    for (path, action) in &actions {
        if action.routes.is_empty() {
            return Err(format!(
                "{}: {} is an Action with no route: declare one in its body, e.g. `post \"/{}\"`",
                path.display(),
                action.class_name,
                action.key
            ));
        }
        for (verb, route_path) in &action.routes {
            if let Some(route) = existing
                .iter()
                .find(|r| r.method.eq_ignore_ascii_case(verb) && r.path_pattern == *route_path)
            {
                return Err(format!(
                    "{verb} {route_path} is declared twice: by {} ({}) and by config/routes.sl (\"{}\")",
                    action.class_name,
                    path.display(),
                    route.handler_name
                ));
            }
            if let Some((_, _, other)) = declared
                .iter()
                .find(|(v, p, _)| v == verb && p == route_path)
            {
                return Err(format!(
                    "{verb} {route_path} is declared twice: by {} and by {other}",
                    action.class_name
                ));
            }
            declared.push((verb.clone(), route_path.clone(), action.class_name.clone()));
        }
    }
    for (_, action) in &actions {
        let name = action.key.replace('/', "_");
        for (index, (verb, route_path)) in action.routes.iter().enumerate() {
            crate::interpreter::builtins::server::register_route_with_name(
                verb,
                route_path,
                format!("{}#call", action.key),
                // The helper names the first route; a second verb on the
                // same path shares it, as resources do.
                (index == 0).then(|| name.clone()),
                Vec::new(),
                Vec::new(),
            );
        }
    }
    Ok(())
}

/// Whether a file calls `subscribe(…)` at its top level (column 0) — a
/// textual look, like [`value_rank`].
fn subscribes(source: &[u8]) -> bool {
    if crate::bundle::is_ast_blob(source) {
        return false;
    }
    String::from_utf8_lossy(source)
        .lines()
        .any(|line| line.starts_with("subscribe(") || line.starts_with("subscribe "))
}

/// Run the model-like files of `app/features/` (see [`FeatureFiles::code`]).
pub(crate) fn load_feature_code(
    interpreter: &mut Interpreter,
    app_dir: &Path,
) -> Result<(), RuntimeError> {
    for path in feature_files(app_dir).code {
        execute_file(interpreter, &path)?;
    }
    Ok(())
}

/// Load all middleware files and register middleware functions.
pub(crate) fn load_middleware(
    interpreter: &mut Interpreter,
    middleware_dir: &Path,
) -> Result<(), RuntimeError> {
    // Clear existing middleware
    clear_middleware();

    let middleware_files = scan_middleware_files(middleware_dir)?;

    if middleware_files.is_empty() {
        return Ok(());
    }

    for middleware_path in middleware_files {
        // Read source to extract function names and orders. The directives
        // (`# order:`, `# global_only:`, `# scope_only:`) live in comments,
        // which a protected bundle's serialized AST does not keep — for
        // those, the directives were precomputed at build time into the
        // bundle metadata, keyed by the entry path.
        let bytes =
            crate::platform::fs::read(&middleware_path).map_err(|e| RuntimeError::General {
                message: format!("Failed to read middleware file: {}", e),
                span: Span::default(),
            })?;

        let functions = if crate::bundle::is_ast_blob(&bytes) {
            let meta_key = middleware_path
                .file_name()
                .map(|n| format!("app/middleware/{}", n.to_string_lossy()))
                .unwrap_or_default();
            crate::bundle::bundle_meta()
                .and_then(|meta| meta.middleware.get(&meta_key).cloned())
                .unwrap_or_default()
        } else {
            extract_middleware_functions(&String::from_utf8_lossy(&bytes))
        };

        // Execute the middleware file to define functions
        execute_file(interpreter, &middleware_path)?;

        // Register each middleware function
        for (func_name, order, global_only, scope_only) in functions {
            let func_value = interpreter
                .environment
                .borrow()
                .get(&func_name)
                .ok_or_else(|| RuntimeError::General {
                    message: format!(
                        "Middleware function '{}' not found in {}",
                        func_name,
                        middleware_path.display()
                    ),
                    span: Span::default(),
                })?;

            register_middleware_with_options(
                &func_name,
                func_value,
                order,
                global_only,
                scope_only,
            );
        }
    }

    Ok(())
}

/// Load a controller file and register its routes.
///
/// `controllers_dir` is the application's `app/controllers/` root; it's used
/// to derive nested controller keys (e.g. `admin/merchants`) from the file's
/// path relative to that root.
pub(crate) fn load_controller(
    interpreter: &mut Interpreter,
    controllers_dir: &Path,
    controller_path: &Path,
) -> Result<(), RuntimeError> {
    let controller_key = controller_key_from_path(controllers_dir, controller_path);
    load_controller_keyed(interpreter, &controller_key, controller_path)
}

/// The controllers of the application's slices ([`FeatureFiles::controllers`]),
/// each under the route key its class gives it
/// ([`feature_controller_key`]), after `app/controllers/`.
pub(crate) fn load_feature_controllers(
    interpreter: &mut Interpreter,
    app_dir: &Path,
) -> Result<(), RuntimeError> {
    for path in feature_files(app_dir).controllers {
        let key = feature_controller_key(&path).map_err(|message| RuntimeError::General {
            message,
            span: Span::default(),
        })?;
        load_controller_keyed(interpreter, &key, &path)?;
    }
    Ok(())
}

/// [`load_controller`], under a route key already known.
fn load_controller_keyed(
    interpreter: &mut Interpreter,
    controller_key: &str,
    controller_path: &Path,
) -> Result<(), RuntimeError> {
    let controller_key = controller_key.to_string();

    // Derive routes from the controller (pass the full key so nested
    // controllers get a base path like `/admin/merchants`).
    let route_input = format!("{}_controller", controller_key);
    let routes = derive_routes_for_file(controller_path, &route_input)?;

    // Execute the controller file to define functions
    execute_file(interpreter, controller_path)?;

    // Check if this is an OOP controller (class-based): for
    // "dashboard/cluster", `DashboardClusterController`,
    // `Dashboard::ClusterController` or `ClusterController`.
    let is_oop_controller =
        crate::serve::router::lookup_controller_class(&controller_key, |name| {
            interpreter.environment.borrow().get(name)
        })
        .is_some();

    // Register routes using the interpreter's environment
    for route in routes {
        // Create full handler name: controller#action
        let full_handler_name = format!("{}#{}", controller_key, route.function_name);

        if is_oop_controller {
            // OOP controller: methods are inside the class, resolved at runtime
        } else {
            // Function-based controller: look up the function in the environment
            let func_value = interpreter
                .environment
                .borrow()
                .get(&route.function_name)
                .ok_or_else(|| RuntimeError::General {
                    message: format!(
                        "Function '{}' not found in controller {}",
                        route.function_name, controller_key
                    ),
                    span: Span::default(),
                })?;

            // Register action in global registry for DSL lookup
            register_controller_action(&controller_key, &route.function_name, func_value.clone());
        }

        crate::interpreter::builtins::server::register_route_with_handler(
            &route.method,
            &route.path,
            full_handler_name,
        );
    }

    Ok(())
}

thread_local! {
    /// Time this thread spent in `execute_file`, split into reading+parsing
    /// and running, plus the files it loaded — reported by `SOLI_TRACE_BOOT`.
    static LOAD_STATS: std::cell::Cell<(std::time::Duration, std::time::Duration, usize)> =
        const { std::cell::Cell::new((std::time::Duration::ZERO, std::time::Duration::ZERO, 0)) };
}

/// Take this thread's `execute_file` totals: `(parse, run, files)`.
pub(crate) fn take_load_stats() -> (std::time::Duration, std::time::Duration, usize) {
    LOAD_STATS
        .with(|stats| stats.replace((std::time::Duration::ZERO, std::time::Duration::ZERO, 0)))
}

/// Parsed application files, shared by every interpreter of the process.
///
/// The boot interpreter and then each worker load the whole application, and
/// each used to read, lex and parse every file itself: in an app of a few
/// hundred files that was most of a worker's start-up, repeated per worker. A
/// `Program` is plain owned data (`Send + Sync`), and running one only borrows
/// it — function bodies are copied into the worker's own `Rc`s — so one parse
/// serves them all.
///
/// Keyed by path, valid while the file's modification time and length are
/// unchanged, so a hot reload re-parses what changed. A file with imports is
/// not cached: its resolved program depends on the files it imports.
static PARSED_APP_FILES: std::sync::LazyLock<std::sync::Mutex<ParsedFiles>> =
    std::sync::LazyLock::new(Default::default);

/// Path → the stamp it was parsed at, and the file.
type ParsedFiles = std::collections::HashMap<PathBuf, (FileStamp, std::sync::Arc<AppFile>)>;

/// An application file: its parsed program, and the native kernels of its typed
/// functions, which are tied to that very program.
struct AppFile {
    program: crate::ast::Program,
    kernels: std::sync::Mutex<Option<AppKernels>>,
}

/// The kernels a file got, and what the analysis asked about the globals the
/// file found: every interpreter that would answer the same shares them.
struct AppKernels {
    /// `None` when the file has no function to compile.
    set: Option<crate::native::KernelSet>,
    asked: Vec<(String, bool)>,
}

impl AppFile {
    /// The file's kernels in an interpreter where `is_bound` tells the globals:
    /// compiled by the first one that loads it.
    fn kernels(&self, is_bound: &dyn Fn(&str) -> bool) -> Option<crate::native::KernelSet> {
        if !crate::native::enabled_for_apps() {
            return None;
        }
        let mut kept = self.kernels.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(kernels) = &*kept {
            if kernels
                .asked
                .iter()
                .all(|(name, bound)| is_bound(name) == *bound)
            {
                return kernels.set.clone();
            }
        }
        let asked = std::cell::RefCell::new(std::collections::HashMap::new());
        let set = crate::native::analyze_and_compile_app_file(&self.program, &|name| {
            let bound = is_bound(name);
            asked.borrow_mut().insert(name.to_string(), bound);
            bound
        });
        *kept = Some(AppKernels {
            set: set.clone(),
            asked: asked.into_inner().into_iter().collect(),
        });
        set
    }
}

/// What a cached parse is checked against: modification time and length.
type FileStamp = (Option<std::time::SystemTime>, u64);

const _: () = {
    const fn shareable<T: Send + Sync>() {}
    shareable::<AppFile>();
};

fn file_stamp(path: &Path) -> Option<FileStamp> {
    let metadata = std::fs::metadata(path).ok()?;
    Some((metadata.modified().ok(), metadata.len()))
}

/// The parsed program for `path`, from the shared cache when the file has not
/// changed since it was parsed.
fn cached_app_file(path: &Path) -> Result<std::sync::Arc<AppFile>, RuntimeError> {
    let stamp = file_stamp(path);
    if let Some(stamp) = stamp {
        let cache = PARSED_APP_FILES.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((cached_stamp, file)) = cache.get(path) {
            if *cached_stamp == stamp {
                return Ok(file.clone());
            }
        }
    }
    let file = std::sync::Arc::new(AppFile {
        program: parse_app_file(path)?,
        kernels: Default::default(),
    });
    if let Some(stamp) = stamp.filter(|_| !crate::has_imports(&file.program)) {
        PARSED_APP_FILES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(path.to_path_buf(), (stamp, file.clone()));
    }
    Ok(file)
}

/// Whether `a` and `b` are the same value: the same object for what is
/// shared by reference, equal otherwise.
fn same_value(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Class(a), Value::Class(b)) => std::rc::Rc::ptr_eq(a, b),
        (Value::Function(a), Value::Function(b)) => std::rc::Rc::ptr_eq(a, b),
        (Value::VmClosure(a), Value::VmClosure(b)) => std::rc::Rc::ptr_eq(a, b),
        (Value::Instance(a), Value::Instance(b)) => std::rc::Rc::ptr_eq(a, b),
        (Value::Array(a), Value::Array(b)) => std::rc::Rc::ptr_eq(a, b),
        (Value::Hash(a), Value::Hash(b)) => std::rc::Rc::ptr_eq(a, b),
        (Value::NativeFunction(_), Value::NativeFunction(_)) => true,
        _ => std::mem::discriminant(a) == std::mem::discriminant(b) && a == b,
    }
}

/// Run an app file on a VM that starts from `interpreter`'s globals, then
/// bind in its scope what the file defined or changed.
pub(crate) fn load_on_vm(
    interpreter: &mut Interpreter,
    program: &crate::ast::Program,
    path: &Path,
) -> Result<(), RuntimeError> {
    load_with_kernels(interpreter, program, path, |_| None)
}

/// [`load_on_vm`], with the native kernels of `program` that `kernels` answers
/// with, given whether a name is a global the file finds.
fn load_with_kernels(
    interpreter: &mut Interpreter,
    program: &crate::ast::Program,
    path: &Path,
    kernels: impl FnOnce(&dyn Fn(&str) -> bool) -> Option<crate::native::KernelSet>,
) -> Result<(), RuntimeError> {
    let before = interpreter.environment.borrow().get_all_bindings();
    let consts: std::collections::HashSet<String> = {
        let env = interpreter.environment.borrow();
        before
            .keys()
            .filter(|name| env.is_const(name))
            .cloned()
            .collect()
    };
    let consts = std::rc::Rc::new(std::cell::RefCell::new(consts));
    let module = match crate::vm::Compiler::compile_app_file(
        program,
        before.keys().cloned().collect::<Vec<_>>(),
        consts.clone(),
        Some(std::sync::Arc::new(path.to_path_buf())),
        kernels(&|name| before.contains_key(name)),
    ) {
        Ok(module) => module,
        Err(err) => {
            return Err(RuntimeError::General {
                message: format!("Compile error: {err}"),
                span: err.span(),
            })
        }
    };
    let mut vm = crate::vm::Vm::new();
    vm.check_return_types = true;
    for (name, value) in &before {
        vm.globals.insert(name.clone(), value.clone());
    }
    crate::interpreter::executor::debugger::unobserved(|| vm.execute(&module.main))?;
    super::openapi::contracts::register(program, path);
    let mut env = interpreter.environment.borrow_mut();
    let mut classes = Vec::new();
    for (name, value) in vm.globals.as_map() {
        if !before.get(name).is_some_and(|old| same_value(old, value)) {
            if consts.borrow().contains(name) {
                env.define_const(name.clone(), value.clone());
            } else {
                env.define(name.clone(), value.clone());
            }
            if let Value::Class(class) = value {
                classes.push(class.clone());
            }
        }
    }
    // Dated after the file's own globals, before the next file's: a hook of
    // a controller here assigns the former, not the latter.
    let loaded_at = crate::interpreter::environment::next_generation();
    crate::interpreter::builtins::controller::registry::set_hook_scope(
        interpreter.environment.clone(),
    );
    for class in classes {
        class.loaded_at.set(loaded_at);
    }
    Ok(())
}

/// Execute a Soli file with the given interpreter.
pub(crate) fn execute_file(interpreter: &mut Interpreter, path: &Path) -> Result<(), RuntimeError> {
    let parse_started = web_time::Instant::now();
    let file = cached_app_file(path)?;
    let run_started = web_time::Instant::now();
    interpreter.set_source_path(path.to_path_buf());
    let result = load_with_kernels(interpreter, &file.program, path, |is_bound| {
        file.kernels(is_bound)
    });
    let finished = web_time::Instant::now();
    LOAD_STATS.with(|stats| {
        let (parse, run, files) = stats.get();
        stats.set((
            parse + (run_started - parse_started),
            run + (finished - run_started),
            files + 1,
        ))
    });
    result
}

/// Unified non-server application boot: loads `.env` / `.env.{APP_ENV}`,
/// initializes the cached database configuration (`Model` layer), and boots
/// locale files + `config/application.sl` locale settings. Shared by
/// `soli runner`, `soli db:seed`, `soli db:indexes`, `soli graph`, and other
/// CLI commands that need the app context.
pub fn boot_app_env(app_path: &Path) {
    super::env_loader::load_env_files(app_path);
    crate::interpreter::builtins::model::init_db_config();
    boot_app_locales(app_path);
}

/// What a process that runs an application's code without serving it
/// (`soli test`, `soli jobs work`, `soli runner`, `soli db:seed`) needs to read
/// its texts as `soli serve` does: `config/locales/*`, the locale settings of
/// `config/application.sl`, and `SOLI_DEFAULT_LOCALE`, which wins.
///
/// Of `application.sl`, the top-level `I18n.set_default_locale` and
/// `I18n.set_fallbacks` calls only: the rest configures a server (routes it
/// skips, sessions) or acts (a cron it schedules).
pub fn boot_app_locales(app_path: &Path) {
    use crate::interpreter::builtins::i18n::helpers;

    let config_dir = app_path.join("config");
    helpers::load_locales_from_config_dir(&config_dir);
    let application = config_dir.join("application.sl");
    if crate::platform::fs::exists(&application) {
        if let Err(error) = run_locale_settings(&application) {
            eprintln!(
                "Warning: the locale settings of config/application.sl failed: {}",
                error
            );
        }
    }
    if let Ok(default) = crate::platform::env::var("SOLI_DEFAULT_LOCALE") {
        if !default.trim().is_empty() {
            helpers::set_default_locale(default.trim());
        }
    }
}

fn run_locale_settings(application: &Path) -> Result<(), RuntimeError> {
    let mut program = parse_app_file(application)?;
    program.statements.retain(sets_locale);
    if program.statements.is_empty() {
        return Ok(());
    }
    let interpreter = Interpreter::new();
    let entry_path = Some(std::sync::Arc::new(application.to_path_buf()));
    let bindings = interpreter.environment.borrow().get_all_bindings();
    let globals: Vec<String> = bindings.keys().cloned().collect();
    let module = crate::vm::Compiler::compile_with_globals_from(&program, globals, entry_path)
        .map_err(|err| RuntimeError::General {
            message: format!("Compile error: {err}"),
            span: err.span(),
        })?;
    let mut vm = crate::vm::Vm::new();
    for (name, value) in bindings {
        vm.globals.insert(name, value);
    }
    vm.execute(&module.main).map(|_| ())
}

/// `I18n.set_default_locale(…)` or `I18n.set_fallbacks(…)`, as a statement.
fn sets_locale(statement: &crate::ast::Stmt) -> bool {
    use crate::ast::{ExprKind, StmtKind};

    let StmtKind::Expression(expr) = &statement.kind else {
        return false;
    };
    let ExprKind::Call { callee, .. } = &expr.kind else {
        return false;
    };
    let ExprKind::Member { object, name } = &callee.kind else {
        return false;
    };
    matches!(name.as_str(), "set_default_locale" | "set_fallbacks")
        && matches!(&object.kind, ExprKind::Variable(class) if class == "I18n")
}

/// Read, parse and module-resolve one application file.
fn parse_app_file(path: &Path) -> Result<crate::ast::Program, RuntimeError> {
    let bytes = crate::platform::fs::read(path).map_err(|e| RuntimeError::General {
        message: format!("Failed to read file '{}': {}", path.display(), e),
        span: Span::default(),
    })?;

    let mut program = if crate::bundle::is_ast_blob(&bytes) {
        // Protected bundle: the `.sl` file is a serialized AST, not source.
        crate::bundle::deserialize_program(&bytes).map_err(|e| RuntimeError::General {
            message: format!("Failed to load '{}': {}", path.display(), e),
            span: Span::default(),
        })?
    } else {
        let source = String::from_utf8(bytes).map_err(|e| RuntimeError::General {
            message: format!("File '{}' is not valid UTF-8: {}", path.display(), e),
            span: Span::default(),
        })?;

        // Lex
        let tokens = crate::lexer::Scanner::new(&source)
            .scan_tokens()
            .map_err(|e| RuntimeError::General {
                message: format!("Lexer error in {}: {}", path.display(), e),
                span: Span::default(),
            })?;

        // Parse
        crate::parser::Parser::new(tokens)
            .parse()
            .map_err(|e| RuntimeError::General {
                message: format!("Parser error in {}: {}", path.display(), e),
                span: Span::default(),
            })?
    };

    // Module resolution (if the file has imports)
    if crate::has_imports(&program) {
        let base_dir = path.parent().unwrap_or(std::path::Path::new("."));
        let mut resolver = crate::module::ModuleResolver::new(base_dir);
        program = resolver
            .resolve(program, path)
            .map_err(|e| RuntimeError::General {
                message: format!("Module resolution error in {}: {}", path.display(), e),
                span: Span::default(),
            })?;
    }

    Ok(program)
}

/// Load all controllers in a worker thread, the mounted engines' included.
pub(crate) fn load_controllers_in_worker(
    worker_id: usize,
    interpreter: &mut Interpreter,
    controllers_dir: &Path,
) {
    load_controller_files(worker_id, interpreter, controllers_dir);
    load_feature_controllers_in_worker(worker_id, interpreter, controllers_dir);
    crate::serve::engine_loader::load_engines_in_worker(worker_id, interpreter);

    // Rescan controller metadata (before/after hooks, layout, inheritance) so
    // `--dev` hot-reload picks up edits to hook bodies and filter lists.
    // Without this, the registry keeps the stale ControllerInfo from startup
    // and edits to `this.before_action = fn(req) {...}` require a restart.
    if let Err(e) =
        crate::interpreter::builtins::controller::registry::scan_controllers(controllers_dir)
    {
        eprintln!(
            "Worker {}: Error rescanning controller metadata: {}",
            worker_id, e
        );
    }
}

/// The controllers of one directory, the application's or an engine's.
/// Files are sorted so parent controllers are loaded before children.
pub(crate) fn load_controller_files(
    worker_id: usize,
    interpreter: &mut Interpreter,
    controllers_dir: &Path,
) {
    // Walk subdirectories so nested controllers (e.g. `admin/merchants_controller.sl`)
    // are picked up too.
    let mut controller_files: Vec<PathBuf> = Vec::new();
    let mut other_files: Vec<PathBuf> = Vec::new();

    fn walk(
        dir: &Path,
        controller_files: &mut Vec<PathBuf>,
        other_files: &mut Vec<PathBuf>,
    ) -> std::io::Result<()> {
        for entry in crate::platform::fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            let file_type = entry.file_type()?;
            if file_type.is_dir() {
                walk(&path, controller_files, other_files)?;
            } else if path.extension().is_some_and(|ext| ext == "sl") {
                let is_controller = path
                    .file_stem()
                    .and_then(|n| n.to_str())
                    .is_some_and(|name| name.ends_with("_controller"));
                if is_controller {
                    controller_files.push(path);
                } else {
                    other_files.push(path);
                }
            }
        }
        Ok(())
    }

    if walk(controllers_dir, &mut controller_files, &mut other_files).is_err() {
        return;
    }

    // Load non-controller files first (helpers, etc.)
    for path in &other_files {
        if let Err(e) = execute_file(interpreter, path) {
            eprintln!(
                "Worker {}: Error loading {}: {}",
                worker_id,
                path.display(),
                e
            );
        }
    }

    // Sort controllers so parents are loaded before children.
    // sort_controllers_by_dependency sorts alphabetically within each dependency level
    // to ensure deterministic ordering regardless of read_dir order.
    sort_controllers_by_dependency(&mut controller_files);

    for path in &controller_files {
        let controller_key = controller_key_from_path(controllers_dir, path);
        load_worker_controller(worker_id, interpreter, &controller_key, path);
    }
}

/// One controller file in a worker, under `controller_key`: run it, then
/// register the actions of a function-based controller (a class-based one
/// has its methods resolved at request time). The worker's routes come from
/// the boot thread, so none is registered here.
fn load_worker_controller(
    worker_id: usize,
    interpreter: &mut Interpreter,
    controller_key: &str,
    path: &Path,
) {
    if let Err(e) = execute_file(interpreter, path) {
        // Nothing registered: the environment may hold stale functions from
        // a previous load, which would be registered as the wrong handlers.
        eprintln!(
            "Worker {}: Error loading {}: {}",
            worker_id,
            path.display(),
            e
        );
        return;
    }

    let is_oop_controller = crate::serve::router::lookup_controller_class(controller_key, |name| {
        interpreter.environment.borrow().get(name)
    })
    .is_some();
    if is_oop_controller {
        return;
    }
    let route_input = format!("{}_controller", controller_key);
    let routes = derive_routes_for_file(path, &route_input).unwrap_or_default();
    for route in routes {
        if let Some(func_value) = interpreter.environment.borrow().get(&route.function_name) {
            register_controller_action(controller_key, &route.function_name, func_value.clone());
        }
    }
}

/// The controllers of the application's slices, after `app/controllers/`
/// (whose `ApplicationController` they may extend). A file whose route key
/// cannot be read is reported and skipped.
fn load_feature_controllers_in_worker(
    worker_id: usize,
    interpreter: &mut Interpreter,
    controllers_dir: &Path,
) {
    let Some(app_dir) = controllers_dir.parent() else {
        return;
    };
    for path in feature_files(app_dir).controllers {
        match feature_controller_key(&path) {
            Ok(key) => load_worker_controller(worker_id, interpreter, &key, &path),
            Err(e) => eprintln!("Worker {}: {}", worker_id, e),
        }
    }
}

/// Soli source for the routing DSL prelude. Defines `get`/`post`/`resources`/
/// `namespace`/`uploads`/etc. as plain Soli functions that delegate to the
/// `router_*` natives. Sourced from one place so initial-load (in `mod.rs`)
/// and worker hot-reload (in `define_routes_dsl`) can never drift.
pub(crate) const ROUTES_DSL_SOURCE: &str = r#"
        fn resources(name: Any, block: Any = null) {
            router_resource_enter(name, null);
            if (block != null) { block(); }
            router_resource_exit();
        }

        fn namespace(name: Any, block: Any) {
            router_namespace_enter(name);
            if (block != null) { block(); }
            router_namespace_exit();
        }

        fn member(block: Any) {
            router_member_enter();
            if (block != null) { block(); }
            router_member_exit();
        }

        fn collection(block: Any) {
            router_collection_enter();
            if (block != null) { block(); }
            router_collection_exit();
        }

        fn middleware(mw_names: Any, block: Any) {
            router_middleware_scope(mw_names);
            if (block != null) { block(); }
            router_middleware_scope_exit();
        }

        // openapi(name, -> { … }) or openapi(name, {options}, -> { … }).
        fn openapi(name: Any, options: Any, block: Any = null) {
            router_openapi_enter(name);
            if (block == null) {
                options();
            } else {
                router_openapi_options(options);
                block();
            }
            router_openapi_exit();
        }

        fn get(path: Any, action: Any, name: Any = null) { router_match("GET", path, action, name); }
        fn post(path: Any, action: Any, name: Any = null) { router_match("POST", path, action, name); }
        fn put(path: Any, action: Any, name: Any = null) { router_match("PUT", path, action, name); }
        fn delete(path: Any, action: Any, name: Any = null) { router_match("DELETE", path, action, name); }
        fn patch(path: Any, action: Any, name: Any = null) { router_match("PATCH", path, action, name); }

        fn websocket(path: Any, action: Any) { router_websocket(path, action); }

        // `<field>.<ext>` is the same file with `fmt` taken from the
        // extension, so a CDN that caches by extension caches it. The
        // `:blob_id.:fmt` route goes first: `:blob_id` alone would take
        // `abc.webp` whole.
        fn uploads(resource: Any, field: Any) {
            router_match("GET", "/" + resource + "/:id/" + field, "attachments#show");
            router_match("GET", "/" + resource + "/:id/" + field + ".:fmt", "attachments#show");
            router_match("POST", "/" + resource + "/:id/" + field, "attachments#create");
            router_match("DELETE", "/" + resource + "/:id/" + field, "attachments#destroy");
            router_match("GET", "/" + resource + "/:id/" + field + "/:blob_id.:fmt", "attachments#show");
            router_match("GET", "/" + resource + "/:id/" + field + "/:blob_id", "attachments#show");
            router_match("DELETE", "/" + resource + "/:id/" + field + "/:blob_id", "attachments#destroy");
        }
    "#;

/// Define DSL helpers for routes in the interpreter.
/// This must be called before routes.sl can be executed.
pub(crate) fn define_routes_dsl(interpreter: &mut Interpreter) -> Result<(), RuntimeError> {
    let tokens = crate::lexer::Scanner::new(ROUTES_DSL_SOURCE)
        .scan_tokens()
        .map_err(|e| RuntimeError::General {
            message: format!("DSL Lexer error: {}", e),
            span: Span::default(),
        })?;
    let program =
        crate::parser::Parser::new(tokens)
            .parse()
            .map_err(|e| RuntimeError::General {
                message: format!("DSL Parser error: {}", e),
                span: Span::default(),
            })?;
    load_on_vm(interpreter, &program, Path::new("<routes DSL>"))
}

/// The folders of `app/` loaded after `app/models`, in this order.
///
/// - Services: integration classes — Stripe, etc. — visible to controllers
///   loaded later in this worker.
/// - Policies: `authorize(...)` and the `<Model>Policy` classes.
/// - Mailers: the `Mailer` base class they extend is defined by
///   `ensure_prelude` when the worker interpreter is built.
const MODEL_SIBLINGS: [&str; 3] = ["services", "policies", "mailers"];

/// The files [`load_models_and_siblings`] runs, in its order, then the
/// adapters: what code run outside the server (a migration, a seed, `soli
/// runner`) loads to find the application's classes.
pub fn model_code_files(root: &Path) -> Vec<PathBuf> {
    let app = root.join("app");
    let mut files = super::sl_load_order(&app.join("models"));
    for sibling in MODEL_SIBLINGS {
        files.extend(super::sl_load_order(&app.join(sibling)));
    }
    files.extend(feature_files(&app).code);
    // The ports a service asks `adapter(...)` for, bound as the server binds
    // them: an `adapt` only notes its block, so a migration pays nothing.
    files.extend(adapter_files(root, false));
    files
}

/// Load `app/models/` and the three sibling directories that load with it:
/// `app/services/`, `app/policies/`, `app/mailers/`.
///
/// One list, called both when a worker boots and when the models hot-reload
/// signal fires, because the file watcher treats all four directories as that
/// one signal — `file_watcher` bumps `models` for a change under any of them
/// and says so in a comment for each.
///
/// It had been written out twice, and the second copy was a directory short:
/// a worker booted with mailers loaded and then reloaded without them, so
/// editing `app/mailers/*.sl` under `--dev` bumped the signal, re-ran models,
/// services and policies, and left the old mailer resident. There is one copy
/// now, so a fourth sibling can only be forgotten in one place.
///
/// `verb` reads into the error lines as "Error loading …" / "Error
/// reloading …".
pub(crate) fn load_models_and_siblings(
    worker_id: usize,
    interpreter: &mut Interpreter,
    models_dir: &Path,
    verb: &str,
) {
    super::openapi::contracts::clear();
    // Models first: classes defined in the environment for everything below.
    if let Err(e) = load_models(interpreter, models_dir) {
        eprintln!("Worker {}: Error {} models: {}", worker_id, verb, e);
    }

    let Some(parent) = models_dir.parent() else {
        return;
    };
    for sibling in MODEL_SIBLINGS {
        let dir = parent.join(sibling);
        if !crate::platform::fs::exists(&dir) {
            continue;
        }
        if let Err(e) = load_models(interpreter, &dir) {
            eprintln!("Worker {}: Error {} {}: {}", worker_id, verb, sibling, e);
        }
    }
    // Features: the model-like files of `app/features/`, after the classic
    // folders whose classes they use.
    if let Err(e) = load_feature_code(interpreter, parent) {
        eprintln!("Worker {}: Error {} features: {}", worker_id, verb, e);
    }
}

/// `app/subscribers/`: the `subscribe(...)` calls of the application, run
/// after the models, services and jobs they name. The registry is emptied
/// first, so a reload does not subscribe a handler twice.
pub(crate) fn load_subscribers(worker_id: usize, interpreter: &mut Interpreter, app_dir: &Path) {
    crate::interpreter::events::clear_subscribers();
    let dir = app_dir.join("subscribers");
    if crate::platform::fs::exists(&dir) {
        if let Err(e) = load_models(interpreter, &dir) {
            eprintln!("Worker {}: Error loading subscribers: {}", worker_id, e);
        }
    }
    for path in feature_files(app_dir).subscribers {
        if let Err(e) = execute_file(interpreter, &path) {
            eprintln!(
                "Worker {}: Error loading subscribers {}: {}",
                worker_id,
                path.display(),
                e
            );
        }
    }
    // The adapters are wired with the subscribers: both name the classes of
    // the application, and both are loaded again on each reload.
    if let Some(root) = app_dir.parent() {
        if let Err(e) = load_adapters(interpreter, root, false) {
            eprintln!("Worker {}: Error loading adapters: {}", worker_id, e);
        }
    }
}

/// `config/adapters.sl`, then `config/adapters/edge.sl` on a Worker, then
/// `config/adapters/<APP_ENV>.sl`: each binds ports again for its target, the
/// last one winning. Without `APP_ENV` no environment's file is read: a
/// production that forgot it gets `config/adapters.sl`, never a fake of
/// `development.sl`.
pub fn adapter_files(root: &Path, edge: bool) -> Vec<PathBuf> {
    let config = root.join("config");
    let mut files = vec![config.join("adapters.sl")];
    if edge {
        files.push(config.join("adapters").join("edge.sl"));
    }
    if let Ok(env) = crate::platform::env::var("APP_ENV") {
        if !env.is_empty() && env != "edge" {
            files.push(config.join("adapters").join(format!("{env}.sl")));
        }
    }
    files
        .into_iter()
        .filter(|path| crate::platform::fs::exists(path))
        .collect()
}

/// Forget the bindings, then run [`adapter_files`].
pub(crate) fn load_adapters(
    interpreter: &mut Interpreter,
    root: &Path,
    edge: bool,
) -> Result<(), RuntimeError> {
    crate::interpreter::adapters::clear();
    for path in adapter_files(root, edge) {
        execute_file(interpreter, &path)?;
    }
    Ok(())
}

/// Load the application into a freshly built worker interpreter.
///
/// The initial-load counterpart to [`reload_controllers_in_worker`] and
/// [`reload_routes_in_worker`], which have always lived here while this half
/// sat inlined in `worker_loop` calling six functions from this module in a
/// particular order.
///
/// It has no outputs at all: every call defines something in `interpreter`'s
/// environment or in a thread-local the request path reads. The *order* is the
/// contract, and two steps of it are load-bearing enough that the comments
/// below say so — the framework's upload prelude goes in before user
/// controllers, so a user-defined `AttachmentsController` wins by being
/// defined later in the same environment; and the named-route helpers go in
/// before `worker_loop` copies the globals into the production VM.
///
/// Not called in file mode (`soli serve` on a plain directory): there is no
/// application to load, only templates the engine already points at.
pub(crate) fn load_app_in_worker(
    worker_id: usize,
    interpreter: &mut Interpreter,
    models_dir: &Path,
    middleware_dir: &Path,
    controllers_dir: &Path,
    jobs_dir: &Path,
) {
    // Load middleware in this worker (needed for scoped middleware resolution by name)
    {
        if let Err(e) = load_middleware(interpreter, middleware_dir) {
            eprintln!("Worker {}: Error loading middleware: {}", worker_id, e);
        }
    }

    load_models_and_siblings(worker_id, interpreter, models_dir, "loading");

    // Define DSL helpers for routes (needed for hot reload)
    if let Err(e) = define_routes_dsl(interpreter) {
        eprintln!("Worker {}: Error defining routes DSL: {}", worker_id, e);
    }

    // Ship the framework upload helpers + `AttachmentsController` class
    // BEFORE user controllers load, so a user-defined `AttachmentsController`
    // (or a user `attach_upload`/`detach_upload`/etc.) cleanly overrides the
    // default by being defined later in the same env.
    if let Err(e) = crate::serve::uploads_prelude::define_uploads_prelude(interpreter) {
        eprintln!("Worker {}: Error loading uploads prelude: {}", worker_id, e);
    }

    // Load controllers in this worker so functions are defined in environment.
    // Anything user-defined here shadows the framework prelude above.
    load_controllers_in_worker(worker_id, interpreter, controllers_dir);

    // Load app/jobs/*_job.sl in this worker so XJob classes are available
    // to the callback dispatcher and to controller code that calls
    // `XJob.perform_later(...)`. Worker 0 also syncs `static cron`
    // declarations to SolidB.
    load_jobs_in_worker(worker_id, interpreter, jobs_dir, true);
    if let Some(app_dir) = models_dir.parent() {
        load_subscribers(worker_id, interpreter, app_dir);
    }

    // Define `<name>_path` / `<name>_url` helpers in this worker's env from
    // the route table we just received. Must run BEFORE the VM globals copy
    // below so prod mode picks them up. Re-runs on hot reload via the same
    // call inside `reload_routes_in_worker`.
    {
        let mut env = interpreter.environment.borrow_mut();
        crate::interpreter::builtins::named_routes::register_named_route_helpers(&mut env);
    }
}

/// Reload all controllers in a worker thread.
/// This ensures OOP controllers are properly registered in the environment
/// before routes are reloaded.
pub(crate) fn reload_controllers_in_worker(
    worker_id: usize,
    interpreter: &mut Interpreter,
    controllers_dir: &Path,
) {
    let controller_files = match scan_controllers(controllers_dir) {
        Ok(files) => files,
        Err(e) => {
            eprintln!(
                "Worker {}: Error scanning controllers directory: {}",
                worker_id, e
            );
            return;
        }
    };

    for controller_path in &controller_files {
        if let Err(e) = load_controller(interpreter, controllers_dir, controller_path) {
            eprintln!(
                "Worker {}: Error reloading controller {}: {}",
                worker_id,
                controller_path.display(),
                e
            );
        }
    }
    if let Some(app_dir) = controllers_dir.parent() {
        if let Err(e) = load_feature_controllers(interpreter, app_dir) {
            eprintln!("Worker {}: Error reloading controller {}", worker_id, e);
        }
    }
    crate::serve::engine_loader::load_engines_in_worker(worker_id, interpreter);

    // Rescan controller metadata (before/after hooks, layout, inheritance) so
    // `--dev` hot-reload picks up changes to hook bodies and filter lists.
    // Without this, the registry keeps the stale ControllerInfo from startup
    // and edits to `this.before_action = fn(req) {...}` require a restart.
    if let Err(e) =
        crate::interpreter::builtins::controller::registry::scan_controllers(controllers_dir)
    {
        eprintln!(
            "Worker {}: Error rescanning controller metadata: {}",
            worker_id, e
        );
    }
}

/// Reload routes in a worker thread.
/// Clears existing routes, resets router context, reloads controllers, and re-executes routes.sl.
/// This ensures that OOP controllers are properly loaded before routes are registered.
pub(crate) fn reload_routes_in_worker(
    worker_id: usize,
    interpreter: &mut Interpreter,
    routes_file: &Path,
    controllers_dir: &Path,
) {
    // 1. Save current routes before clearing (for rollback on failure)
    let saved_routes = crate::interpreter::builtins::server::take_routes();
    let saved_ws_routes = crate::serve::websocket::take_websocket_routes();

    // 2. Reset router context and engine context
    crate::interpreter::builtins::router::reset_router_context();
    // The engines stay mounted: their routes are run again below.
    crate::interpreter::builtins::model::set_model_engine_context(None);

    // 3. Reload controllers to ensure OOP controller classes are available
    reload_controllers_in_worker(worker_id, interpreter, controllers_dir);

    // 4. Clear old routes and re-execute routes.sl
    crate::interpreter::builtins::server::clear_routes();
    crate::serve::websocket::clear_websocket_routes();

    // Define route DSL functions before executing routes.sl
    if let Err(e) = define_routes_dsl(interpreter) {
        eprintln!(
            "Worker {}: Error defining route DSL: {} - restoring previous routes",
            worker_id, e
        );
        crate::interpreter::builtins::server::restore_routes(saved_routes);
        crate::serve::websocket::restore_websocket_routes(saved_ws_routes);
        crate::interpreter::builtins::server::rebuild_route_index();
        return;
    }

    let reload_result = if crate::platform::fs::exists(routes_file) {
        execute_file(interpreter, routes_file)
    } else {
        Ok(())
    };
    // The slices' `Action`s declare theirs (#1298).
    let reload_result = reload_result.and_then(|()| match controllers_dir.parent() {
        Some(app_dir) => register_action_routes(app_dir).map_err(|message| RuntimeError::General {
            message,
            span: Span::default(),
        }),
        None => Ok(()),
    });

    // 5. Load engine routes (if engines are configured)
    if let Err(e) = crate::serve::engine_loader::load_engine_routes(interpreter) {
        eprintln!("Worker {}: Error loading engine routes: {}", worker_id, e);
    }

    // 6. Rebuild route index
    crate::interpreter::builtins::server::rebuild_route_index();

    // 7. If reload failed, restore previous routes
    if let Err(e) = reload_result {
        eprintln!(
            "Worker {}: Error reloading routes: {} - restoring previous routes",
            worker_id, e
        );
        crate::interpreter::builtins::server::restore_routes(saved_routes);
        crate::serve::websocket::restore_websocket_routes(saved_ws_routes);
        crate::interpreter::builtins::server::rebuild_route_index();
    }

    // 8. Re-register `<name>_path` / `<name>_url` helpers in this worker's
    // env from the (possibly different) route table. Idempotent: defining
    // the same helper twice just overwrites, which is what we want when a
    // route's pattern changes via hot reload.
    {
        let mut env = interpreter.environment.borrow_mut();
        crate::interpreter::builtins::named_routes::register_named_route_helpers(&mut env);
    }
}

#[cfg(test)]
mod controller_order_tests {
    use super::controller_load_order;

    /// A controller extending one that lives deeper in the tree loads after
    /// it, as `soli serve` loads them — `soli test` preloads controllers in
    /// this order too (Bonfire's specs all failed on the alphabetical one).
    #[test]
    fn a_parent_in_a_subfolder_loads_before_its_child() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("account")).unwrap();
        std::fs::write(
            root.join("account_controller.sl"),
            "class AccountController < AccountDashboardController\nend\n",
        )
        .unwrap();
        std::fs::write(
            root.join("account/dashboard_controller.sl"),
            "class AccountDashboardController < AccountSettingsController\nend\n",
        )
        .unwrap();
        std::fs::write(
            root.join("account/settings_controller.sl"),
            "class AccountSettingsController < Controller\nend\n",
        )
        .unwrap();
        let order: Vec<String> = controller_load_order(root)
            .iter()
            // Joined with `/` whatever the platform, so the expectation below
            // holds on Windows too.
            .map(|p| {
                p.strip_prefix(root)
                    .unwrap()
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join("/")
            })
            .collect();
        assert_eq!(
            order,
            [
                "account/settings_controller.sl",
                "account/dashboard_controller.sl",
                "account_controller.sl",
            ]
        );
    }
}

#[cfg(test)]
mod value_rank_tests {
    use super::sl_load_order;

    /// An event declared beside the model that records it does not pull the
    /// model ahead of the value objects it names: `billing/invoice.sl`
    /// (`InvoicePaid < DomainEvent` and `Invoice < Model`, with
    /// `value_field(:total, Amount)`) loads after `values/amount.sl`.
    #[test]
    fn a_file_mixing_an_event_and_a_model_loads_after_the_values() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        std::fs::create_dir_all(root.join("billing"))?;
        std::fs::create_dir_all(root.join("values"))?;
        std::fs::write(
            root.join("billing/invoice.sl"),
            "module Billing\n  class InvoicePaid < DomainEvent\n  end\n\n  class Invoice < Model\n    value_field(:total, Amount)\n  end\nend\n",
        )?;
        std::fs::write(
            root.join("values/amount.sl"),
            "class Amount < ValueObject\n  cents: Int\nend\n",
        )?;
        std::fs::write(root.join("post.sl"), "class Post < Model\nend\n")?;
        let order: Vec<String> = sl_load_order(root)
            .iter()
            .filter_map(|path| path.strip_prefix(root).ok())
            .map(|path| {
                path.components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join("/")
            })
            .collect();
        assert_eq!(order, ["values/amount.sl", "billing/invoice.sl", "post.sl"]);
        Ok(())
    }
}

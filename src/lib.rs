//! Solilang: A statically-typed, class-based OOP language with pipeline operators.
//!
//! This is the library root that exports all modules.
//!
//! # Execution
//!
//! Solilang uses a tree-walking interpreter for executing programs.

// The edge (wasm32) build compiles the whole library but reaches only the
// interpreter and the request path; the server, CLI and dev-tool code it leaves
// unused would bury real warnings. The native build keeps every lint.
#![cfg_attr(
    target_arch = "wasm32",
    allow(dead_code, unused_imports, unused_variables, unused_mut)
)]

// Std's go nowhere in a Worker.
#[cfg(target_arch = "wasm32")]
#[macro_use(println, eprintln)]
extern crate soli_platform;

pub use soli_lint::app_layout;
pub use soli_syntax::ast;
pub mod bundle;
pub use soli_cdp as cdp;
pub mod check;
pub mod cleanup;
pub mod compiled_cache;
pub use soli_coverage as coverage;
#[cfg(not(target_arch = "wasm32"))]
pub mod dap;
pub mod db;
pub mod debug;
#[cfg(not(target_arch = "wasm32"))]
pub mod desktop;
#[cfg(not(target_arch = "wasm32"))]
pub mod dev_agent;
#[cfg(not(target_arch = "wasm32"))]
pub mod edge_build;
pub use soli_ai::embedding;
pub use soli_ai::generation;
pub use soli_core::error;
pub use soli_core::inflect;
pub use soli_fmt as fmt;
pub use soli_graph as graph;
pub mod interpreter;
pub mod jobs;
pub use soli_lint as lint;
pub use soli_syntax::lexer;
pub mod live;
#[cfg(feature = "lsp")]
pub mod lsp;
pub use soli_metrics as metrics;
pub mod migration;
pub mod mobile;
pub use soli_module as module;
pub mod native;
pub use soli_syntax::parser;
pub mod platform;
pub use soli_core::redaction;
pub use soli_core::regex_cache;
pub mod repl_common;
#[cfg(not(target_arch = "wasm32"))]
pub mod repl_tui;
pub use soli_ctx::request_local;
pub mod scaffold;
pub mod serve;
#[cfg(feature = "solidb-driver")]
pub use soli_solidb::solidb_driver;
pub use soli_solidb::solidb_http;
pub use soli_syntax::span;
pub mod template;
pub mod tree_log;
pub mod types;
pub mod update;
pub mod virtual_fs;
pub mod vm;
pub use soli_xml as xml;

use ast::expr::Argument;
use error::SolilangError;
use interpreter::Value;

/// Install all host runtime hooks (`soli-core`, `soli-db`, `soli-metrics`).
/// Idempotent (first call wins).
pub fn install_runtime_hooks() {
    soli_core::hooks::set(soli_core::hooks::CoreHooks {
        is_shadowable_builtin: crate::types::runtime_globals::is_shadowable_builtin,
        xml_display: crate::interpreter::builtins::xml::value::display,
        xml_eq: crate::interpreter::builtins::xml::value::eq,
        xml_takes_block: crate::interpreter::builtins::xml::block::takes_block,
        domain_value_objects_declared: crate::interpreter::domain::value_objects_declared,
        domain_hydrate: crate::interpreter::domain::hydrate,
        domain_value_objects_equal: crate::interpreter::domain::value_objects_equal,
        domain_value_fields: crate::interpreter::domain::value_fields,
        batch_force: crate::interpreter::builtins::model::batch::force,
        batch_flush_current: crate::interpreter::builtins::model::batch::flush_current,
        model_registry_generation:
            crate::interpreter::builtins::model::registry::model_registry_generation,
        model_members_needing_resolution:
            crate::interpreter::builtins::model::registry::members_needing_model_resolution,
        known_primitive_methods:
            crate::interpreter::executor::calls::method_registry::known_methods,
        query_builder_display: |cell| {
            let qb = cell.borrow_as::<crate::interpreter::builtins::model::QueryBuilder>();
            if qb.filter.is_some() {
                format!("<QueryBuilder for {} with filter>", qb.class_name)
            } else {
                format!("<QueryBuilder for {}>", qb.class_name)
            }
        },
        image_plan_display: |cell| {
            let p = cell.borrow_as::<crate::interpreter::builtins::image::ImagePlan>();
            format!("<ImagePlan src=\"{}\" ops={}>", p.src, p.ops.len())
        },
    });
    crate::db::install_hooks();
    #[cfg(not(target_arch = "wasm32"))]
    soli_platform::coop::set_hooks(soli_platform::coop::CoopHooks {
        can_yield: crate::serve::coroutine::can_yield,
        note_blocking_wait: crate::serve::coroutine::note_blocking_wait,
        sleep: crate::serve::coroutine::sleep,
        run_blocking: crate::serve::coroutine::run_blocking_boxed,
    });
    soli_solidb::hooks::set(soli_solidb::hooks::SolidbHooks {
        block_on_unit: |fut| crate::interpreter::builtins::http_class::block_on_db(fut),
        db_http_client: crate::interpreter::builtins::http_class::db_http_client,
        is_loopback_host: crate::interpreter::builtins::model::db_config::is_loopback_host,
        current_db_timeout: crate::interpreter::builtins::model::crud::current_db_timeout,
        mark_durable_write: crate::interpreter::builtins::model::crud::mark_durable_write,
        mark_if_sdbql_writes: crate::interpreter::builtins::model::crud::mark_if_sdbql_writes,
        db_scheme_and_host: crate::interpreter::builtins::model::db_config::db_scheme_and_host,
        database_name: || crate::interpreter::builtins::model::db_config::database_name().ok(),
        normalize_key: |k| crate::interpreter::builtins::model::crud::normalize_key(k).to_string(),
    });
    soli_metrics::span_log::set_flame_listener_hook(|on| {
        crate::debug::set_thread_listener(crate::debug::FLAME, on);
    });
    // The lexer and parser report their timings through hooks that the first
    // `metrics_enabled()` call installs. Make that call now: `serve --dev`
    // skips it at boot, so the whole app was lexed and parsed unmeasured.
    soli_metrics::metrics_enabled();
    soli_types::hooks::set(soli_types::hooks::TypesHooks {
        runtime_globals: crate::types::runtime_globals::runtime_globals,
        is_builtin_name: crate::types::runtime_globals::is_builtin_name,
        is_shadowable_builtin: crate::types::runtime_globals::is_shadowable_builtin,
        is_runtime_class: crate::types::runtime_globals::is_runtime_class,
        is_runtime_global: crate::types::runtime_globals::is_runtime_global,
        runtime_calls_bare: crate::types::runtime_globals::runtime_calls_bare,
        view_globals: crate::types::runtime_globals::view_globals,
        test_dsl_globals: crate::types::runtime_globals::test_dsl_globals,
        request_scope_globals: crate::types::runtime_globals::request_scope_globals,
        migration_globals: crate::types::runtime_globals::migration_globals,
        is_bare_call_builtin: crate::interpreter::builtins::is_bare_call_builtin,
        eui_ambient_names: |program| {
            #[cfg(feature = "eui")]
            if crate::serve::eui::script::mentions_eui_window(program) {
                return crate::scaffold::templates::eui::catalogue_def_names();
            }
            let _ = program;
            &[]
        },
        es_methods: || {
            #[cfg(feature = "es")]
            {
                &crate::interpreter::builtins::es::ES_METHODS
            }
            #[cfg(not(feature = "es"))]
            {
                &[]
            }
        },
    });
    soli_graph::hooks::set(soli_graph::hooks::GraphHooks {
        collect_routes: |app_path| {
            let listing = {
                let _capture = crate::interpreter::builtins::StdoutCaptureGuard::start();
                crate::serve::route_listing::collect_routes(app_path)
            };
            listing.ok().map(|listing| soli_graph::RouteSnapshot {
                routes: listing
                    .routes
                    .into_iter()
                    .map(|r| soli_graph::RouteRef {
                        method: r.method,
                        path: r.path_pattern,
                        handler: r.handler_name,
                    })
                    .collect(),
                websockets: listing
                    .websockets
                    .into_iter()
                    .map(|w| soli_graph::RouteRef {
                        method: "WS".to_string(),
                        path: w.path_pattern,
                        handler: w.handler_name,
                    })
                    .collect(),
            })
        },
        class_name_to_collection: |name| {
            crate::interpreter::builtins::model::core::class_name_to_collection_with_engine(
                name, None,
            )
        },
        db_scheme_and_host: crate::interpreter::builtins::model::db_config::db_scheme_and_host,
        get_database_name: crate::interpreter::builtins::model::db_config::get_database_name,
        get_jwt_token: crate::interpreter::builtins::model::db_config::get_jwt_token,
        get_api_key: crate::interpreter::builtins::model::db_config::get_api_key,
    });
    soli_module::hooks::set(soli_module::hooks::ModuleHooks {
        is_blocked_ip: |ip| {
            #[cfg(not(target_arch = "wasm32"))]
            {
                crate::interpreter::builtins::http_class::is_blocked_ip(ip)
            }
            #[cfg(target_arch = "wasm32")]
            {
                ip.is_loopback() || ip.is_unspecified()
            }
        },
        vfs_read: crate::serve::vfs_read,
        vfs_exists: crate::serve::vfs_exists,
        is_ast_blob: crate::bundle::is_ast_blob,
        deserialize_program: crate::bundle::deserialize_program,
        soli_version: || env!("CARGO_PKG_VERSION"),
    });
    soli_crypto::set_deprecator(crate::interpreter::builtins::deprecate_builtin);
}

/// Run a Solilang program from source code.
pub fn run(source: &str) -> Result<(), SolilangError> {
    run_with_options(source, true)
}

/// Run a Solilang program with full control over execution options.
pub fn run_with_options(source: &str, type_check: bool) -> Result<(), SolilangError> {
    run_with_path(source, None, type_check)
}

/// Execute `preamble_files` in order against an existing interpreter, so the
/// names they define (model and service classes) are in scope for the program
/// that follows. Shared by the test runner, `db:seed`, and both migration
/// runners, which differ only in which interpreter they hand over.
fn run_preamble_files(
    interpreter: &mut interpreter::Interpreter,
    preamble_files: &[(std::path::PathBuf, String)],
    type_check: bool,
) -> Result<(), SolilangError> {
    for (preamble_path, preamble_source) in preamble_files {
        let tokens = lexer::Scanner::new(preamble_source).scan_tokens()?;
        let mut program = parser::Parser::new(tokens).parse()?;

        if has_imports(&program) {
            let base_dir = preamble_path
                .parent()
                .unwrap_or_else(|| std::path::Path::new("."));
            let mut resolver = module::ModuleResolver::new(base_dir);
            program = resolver
                .resolve(program, preamble_path)
                .map_err(module_resolution_error)?;
        }

        if type_check {
            let mut checker = types::TypeChecker::new();
            if let Err(errors) = checker.check(&program) {
                return Err(errors.into_iter().next().unwrap().into());
            }
        }

        interpreter.set_source_path(preamble_path.clone());
        // On the VM when the specs run there, as `soli serve` loads the same
        // files; with the tests on the interpreter (`--engine tree`, a
        // migration), on the interpreter too.
        let loaded = if interpreter::builtins::test_progress::on_vm() {
            serve::app_loader::load_on_vm(interpreter, &program, preamble_path)
        } else {
            None
        };
        match loaded {
            Some(result) => result?,
            None => interpreter.interpret(&program)?,
        }
        inject_job_facade(interpreter, preamble_path);
    }
    Ok(())
}

/// The class a `jobs/*_job.sl` file declares (`email_job.sl` → `EmailJob`),
/// which gets the job facade; `None` for any other file.
pub(crate) fn job_class_of(path: &std::path::Path) -> Option<String> {
    let in_jobs_dir = path
        .parent()
        .and_then(|dir| dir.file_name())
        .is_some_and(|dir| dir == "jobs");
    let is_job_file = path
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.ends_with("_job.sl"));
    (in_jobs_dir && is_job_file).then(|| serve::app_loader::job_class_name_from_path(path))
}

/// Give an `app/jobs/*_job.sl` class the facade the server injects when it
/// loads the app (`perform_later`, `perform_in`, `perform_at`, `perform_now`,
/// `schedule_cron`). Without it a spec — or a model callback or service a spec
/// drives — failed on `perform_later` while the same call worked in the app.
fn inject_job_facade(interpreter: &mut interpreter::Interpreter, path: &std::path::Path) {
    let Some(class_name) = job_class_of(path) else {
        return;
    };
    let Some(interpreter::value::Value::Class(class)) =
        interpreter.environment.borrow().get(&class_name)
    else {
        return;
    };
    let class_value = interpreter::value::Value::Class(std::rc::Rc::new(
        interpreter::builtins::jobs::inject_facade_methods(&class),
    ));
    interpreter
        .environment
        .borrow_mut()
        .define(class_name.clone(), class_value.clone());
    interpreter::builtins::jobs::register_job_class_in_registry(&class_name, class_value);
}

/// One interpreter for a whole `db:migrate` run, with `app/models` and
/// `app/services` loaded once.
///
/// Each migration used to get an interpreter of its own and re-run the whole
/// preamble before its body: on an app with ~50k lines of models and services
/// that was ~60ms per migration on a fast box and ~250ms on a slower one,
/// against ~2ms for the migration itself — 124 migrations took 7.9s, all of it
/// preamble. The preamble is application code the migrations only borrow, so
/// it is the same for every one of them.
///
/// Each migration still runs in a scope of its own, enclosing the preamble's:
/// its `up` / `down`, the `MigrationDb` helper class and any top-level helper
/// it declares are gone when it ends, so a migration cannot reach a function
/// an earlier one defined.
///
/// The interpreter also has the SQL schema helpers (`db.execute`,
/// `add_column`, …). Models load without type-checking: a model class is
/// application code the migration merely borrows, and `soli check` is where
/// it gets checked.
pub(crate) struct MigrationSession {
    interpreter: interpreter::Interpreter,
    preamble_globals: ahash::AHashMap<String, Value>,
}

impl MigrationSession {
    /// `preamble_files` are `app/models` / `app/services` (see
    /// [`crate::migration::collect_model_preamble_files`]).
    pub(crate) fn new(
        preamble_files: &[(std::path::PathBuf, String)],
    ) -> Result<Self, SolilangError> {
        let mut interpreter = interpreter::Interpreter::new_for_migrations();
        interpreter::builtins::mailer::ensure_prelude(&mut interpreter);
        crate::interpreter::events::ensure_prelude(&mut interpreter);
        interpreter::builtins::policy::ensure_prelude(&mut interpreter);
        // `app/subscribers/` is not part of this preamble, but a model may
        // subscribe at load time: start from an empty per-thread registry.
        crate::interpreter::events::clear_subscribers();
        run_preamble_files(&mut interpreter, preamble_files, false)?;
        let preamble_globals = interpreter
            .environment
            .borrow()
            .get_all_bindings()
            .into_iter()
            .collect();
        Ok(Self {
            interpreter,
            preamble_globals,
        })
    }

    /// Run one migration's source in a fresh scope over the preamble on the
    /// bytecode VM (falling back to the tree-walker only on compile refusal or
    /// `EngineFallback`). With a `source_path`, its `import`s resolve against
    /// the migration's directory.
    pub(crate) fn run(
        &mut self,
        source: &str,
        source_path: Option<&std::path::Path>,
    ) -> Result<(), SolilangError> {
        let tokens = lexer::Scanner::new(source).scan_tokens()?;
        let mut program = parser::Parser::new(tokens).parse()?;
        if let Some(path) = source_path.filter(|_| has_imports(&program)) {
            let mut resolver = module::ModuleResolver::new(import_base_dir(path));
            program = resolver
                .resolve(program, path)
                .map_err(module_resolution_error)?;
        }

        let entry_path = source_path.map(|p| std::sync::Arc::new(p.to_path_buf()));
        if let Ok(module) = vm::Compiler::compile_with_globals_from(
            &program,
            self.preamble_globals.keys().cloned(),
            entry_path,
        ) {
            let mut vm_instance = vm::Vm::new();
            vm_instance.check_return_types = true;
            vm_instance.globals = self.preamble_globals.clone().into();
            // Once bytecode execution has started, never rerun on the
            // tree-walker: non-model side effects (create_collection,
            // create_index, HTTP calls, file writes) would execute twice.
            vm_instance.execute(&module.main)?;
            return Ok(());
        }

        if let Some(path) = source_path {
            self.interpreter.set_source_path(path.to_path_buf());
        }

        let root = self.interpreter.environment.clone();
        let scope = interpreter::environment::Environment::with_enclosing(root.clone());
        self.interpreter.environment = std::rc::Rc::new(std::cell::RefCell::new(scope));
        let result = self.interpreter.interpret(&program);
        // Back on the preamble's scope whatever happened: a failed migration
        // must not leave its bindings visible to the next one.
        self.interpreter.environment = root;
        result?;
        Ok(())
    }
}

/// Run a Solilang program from a file path with module resolution.
pub fn run_file(path: &std::path::Path, type_check: bool) -> Result<(), SolilangError> {
    let source = std::fs::read_to_string(path).map_err(|e| error::RuntimeError::General {
        message: format!("Failed to read file '{}': {}", path.display(), e),
        span: span::Span::new(0, 0, 1, 1),
    })?;

    run_with_path(&source, Some(path), type_check)
}

/// Run a Solilang program with optional source path for module resolution.
pub fn run_with_path(
    source: &str,
    source_path: Option<&std::path::Path>,
    type_check: bool,
) -> Result<(), SolilangError> {
    let program = parse_resolve_check(source, source_path, type_check)?;
    execute_program_from(&program, Engine::Auto, source_path)
}

/// The error a failed module resolution raises: `Module resolution error:
/// …` at the `1:1` placeholder, as it always read. Where the failure is —
/// the `import` that failed, or the line of a module that does not parse —
/// is noted as the error's [`error::source_map::Origin`] for the code frame
/// `soli run` and `soli check` draw.
pub(crate) fn module_resolution_error(e: module::ResolveError) -> error::RuntimeError {
    let placeholder = span::Span::new(0, 0, 1, 1);
    let (file, location) = match e.location() {
        Some((file, span)) => (Some(file.to_path_buf()), span),
        None => (None, placeholder),
    };
    error::source_map::note_origin(error::source_map::Origin {
        error_span: placeholder,
        file,
        span: location,
        code: e.code(),
    });
    error::RuntimeError::General {
        message: format!("Module resolution error: {}", e),
        span: placeholder,
    }
}

/// Lex, parse, resolve imports (when there is a path to resolve them from)
/// and, if asked, type-check: everything before a program runs.
pub fn parse_resolve_check(
    source: &str,
    source_path: Option<&std::path::Path>,
    type_check: bool,
) -> Result<ast::Program, SolilangError> {
    let program = parse_and_resolve(source, source_path)?;
    if type_check {
        check_first_error(&program, check::directive(source).unwrap_or_default())?;
    }
    Ok(program)
}

/// Lex, parse and resolve imports (when there is a path to resolve them
/// from).
fn parse_and_resolve(
    source: &str,
    source_path: Option<&std::path::Path>,
) -> Result<ast::Program, SolilangError> {
    let tokens = lexer::Scanner::new(source).scan_tokens()?;
    let mut program = parser::Parser::new(tokens).parse()?;

    if let Some(path) = source_path.filter(|_| has_imports(&program)) {
        let base_dir = import_base_dir(path);
        let mut resolver = module::ModuleResolver::new(base_dir);
        program = resolver
            .resolve(program, path)
            .map_err(module_resolution_error)?;
    }
    Ok(program)
}

/// Type-check `program` at `level` (a script's `# soli: <level>` line),
/// failing on the first error that level reports.
fn check_first_error(program: &ast::Program, level: check::Level) -> Result<(), SolilangError> {
    if level == check::Level::Off {
        return Ok(());
    }
    install_runtime_hooks();
    let mut checker = types::TypeChecker::new();
    if level == check::Level::Strict {
        checker.require_annotations();
    }
    if let Err(errors) = checker.check(program) {
        if let Some(error) = errors.into_iter().find(|e| level.reports(e)) {
            return Err(error.into());
        }
    }
    Ok(())
}

/// A run that failed, with the sources it was built from: what a code frame
/// needs ([`error::Diagnostic::from_error`], [`error::render::frame`]).
#[derive(Debug)]
pub struct RunFailure {
    pub error: SolilangError,
    pub sources: error::source_map::SourceSet,
}

impl RunFailure {
    pub fn diagnostic(&self) -> error::Diagnostic {
        error::Diagnostic::from_error(&self.error, &self.sources)
    }
}

/// [`run_script_file`], keeping what is needed to draw the error's code
/// frame. Powers `soli script.sl`.
pub fn run_script_file_report(
    path: &std::path::Path,
    type_check: bool,
    engine: Engine,
) -> Result<(), Box<RunFailure>> {
    let source = std::fs::read_to_string(path).map_err(|e| {
        Box::new(RunFailure {
            error: error::RuntimeError::General {
                message: format!("Failed to read file '{}': {}", path.display(), e),
                span: span::Span::new(0, 0, 1, 1),
            }
            .into(),
            sources: error::source_map::SourceSet::new("", Some(path)),
        })
    })?;
    run_script_report(&source, Some(path), type_check, engine)
}

/// [`run_script`], keeping what is needed to draw the error's code frame.
/// Powers `soli script.sl` and `soli -e`.
pub fn run_script_report(
    source: &str,
    source_path: Option<&std::path::Path>,
    type_check: bool,
    engine: Engine,
) -> Result<(), Box<RunFailure>> {
    error::source_map::clear_origin();
    let mut sources = error::source_map::SourceSet::new(source, source_path);
    let result = match parse_and_resolve(source, source_path) {
        Ok(program) => {
            sources = sources.with_program(&program);
            if type_check {
                check_first_error(&program, check::directive(source).unwrap_or_default())
            } else {
                Ok(())
            }
            .and_then(|()| execute_program_from(&program, engine, source_path))
        }
        Err(e) => Err(e),
    };
    result.map_err(|error| {
        Box::new(RunFailure {
            error,
            sources: sources.with_origin(error::source_map::take_origin()),
        })
    })
}

/// Collect every identifier referenced by `program` so standalone scripts and
/// `soli -e` can skip heavy unused builtin classes and Soli preludes. Returns
/// `None` (load everything eagerly) when the program uses dynamic lookup
/// (`const_get`, `defined`).
fn collect_needed_builtins(program: &ast::Program) -> Option<std::collections::HashSet<String>> {
    use ast::expr::{ExprKind, MatchPattern};
    use ast::stmt::StmtKind;

    let idents: std::cell::RefCell<std::collections::HashSet<String>> = Default::default();
    let dynamic = std::cell::Cell::new(false);

    fn collect_class_refs(
        class: &ast::stmt::ClassDecl,
        out: &mut std::collections::HashSet<String>,
    ) {
        if let Some(superclass) = &class.superclass {
            out.insert(superclass.clone());
        }
        for nested in &class.nested_classes {
            collect_class_refs(nested, out);
        }
    }

    fn collect_pattern_refs(pattern: &MatchPattern, out: &mut std::collections::HashSet<String>) {
        match pattern {
            MatchPattern::Typed { type_name, .. }
            | MatchPattern::Destructuring { type_name, .. } => {
                out.insert(type_name.clone());
            }
            MatchPattern::EnumVariant { enum_name, .. } => {
                out.insert(enum_name.clone());
            }
            MatchPattern::Array { elements, .. } => {
                for elem in elements {
                    collect_pattern_refs(elem, out);
                }
            }
            MatchPattern::Hash { fields, .. } => {
                for (_, pat) in fields {
                    collect_pattern_refs(pat, out);
                }
            }
            _ => {}
        }
    }

    let mut on_stmt = |stmt: &ast::Stmt| match &stmt.kind {
        StmtKind::Class(class) => collect_class_refs(class, &mut idents.borrow_mut()),
        StmtKind::Try { catch_clauses, .. } => {
            for clause in catch_clauses {
                if let Some(type_name) = &clause.type_name {
                    idents.borrow_mut().insert(type_name.clone());
                }
            }
        }
        _ => {}
    };
    let mut on_expr = |expr: &ast::Expr| match &expr.kind {
        ExprKind::Variable(name) => {
            if name == "const_get" || name == "defined" {
                dynamic.set(true);
            } else {
                idents.borrow_mut().insert(name.clone());
            }
        }
        ExprKind::SdqlBlock { .. } => {
            idents.borrow_mut().insert("__sdql_exec".to_string());
        }
        ExprKind::Match { arms, .. } => {
            let mut set = idents.borrow_mut();
            for arm in arms {
                collect_pattern_refs(&arm.pattern, &mut set);
            }
        }
        _ => {}
    };
    ast::walk::walk_program(program, &mut on_stmt, &mut on_expr);

    if dynamic.get() {
        None
    } else {
        Some(idents.into_inner())
    }
}

/// A fresh interpreter with every builtin registered, as a script sees it.
fn script_interpreter() -> interpreter::Interpreter {
    let mut interpreter = interpreter::Interpreter::new();
    interpreter::builtins::mailer::ensure_prelude(&mut interpreter);
    crate::interpreter::events::ensure_prelude(&mut interpreter);
    interpreter::builtins::policy::ensure_prelude(&mut interpreter);
    interpreter
}

/// Like [`script_interpreter`], but skips heavy unused builtin modules and
/// Soli preludes (`Mailer`, `EventSourced`, `Policy`, `Retry`, `Metrics`, …)
/// when `program` never mentions them (and never calls `const_get`/`defined`).
fn script_interpreter_for(program: &ast::Program) -> interpreter::Interpreter {
    use interpreter::builtins::wants;

    const MAILER: &[&str] = &[
        "Mailer",
        "Message",
        "__MailDelivery",
        "__mailer_deliver_via_hook",
    ];
    const EVENTS: &[&str] = &["EventSourced", "SoliEventStoreRecord", "SoliEventSnapshot"];
    const POLICY: &[&str] = &["Policy"];

    let mut needed = collect_needed_builtins(program);
    // A prelude's methods run in the script's globals: what they call
    // (`EventSourced#save` calls `uuid_v4`) must be registered even when the
    // script never names it. Until no prelude adds a name (one may name
    // another's class).
    type PreludeProgram = fn() -> Result<&'static ast::Program, String>;
    let preludes: [(&[&str], PreludeProgram); 3] = [
        (MAILER, interpreter::builtins::mailer::mailer_program),
        (EVENTS, crate::interpreter::events::event_sourced_program),
        (POLICY, interpreter::builtins::policy::policy_program),
    ];
    let mut added = vec![false; preludes.len()];
    while let Some(names) = needed.as_mut() {
        let mut grew = false;
        for (i, (triggers, prelude)) in preludes.iter().enumerate() {
            if added[i] || !triggers.iter().any(|t| names.contains(*t)) {
                continue;
            }
            added[i] = true;
            grew = true;
            // A prelude that does not parse installs nothing: it needs nothing.
            let Ok(prelude) = prelude() else { continue };
            match collect_needed_builtins(prelude) {
                Some(more) => names.extend(more),
                None => {
                    needed = None;
                    break;
                }
            }
        }
        if !grew {
            break;
        }
    }

    let mut interpreter = interpreter::Interpreter::new_for_script(needed.as_ref());
    if wants(needed.as_ref(), MAILER) {
        interpreter::builtins::mailer::ensure_prelude(&mut interpreter);
    }
    if wants(needed.as_ref(), EVENTS) {
        crate::interpreter::events::ensure_prelude(&mut interpreter);
    }
    if wants(needed.as_ref(), POLICY) {
        interpreter::builtins::policy::ensure_prelude(&mut interpreter);
    }
    interpreter
}

/// Compile the native kernels of `program` (see [`native`]), given the
/// interpreter whose bindings say which names are builtins.
fn script_kernels(
    program: &ast::Program,
    interpreter: &interpreter::Interpreter,
) -> Option<native::KernelSet> {
    if !native::enabled() {
        return None;
    }
    let env = interpreter.environment.clone();
    let is_builtin = |name: &str| env.borrow().get(name).is_some();
    native::analyze_and_compile(program, &is_builtin)
}

/// Run a parsed, resolved and checked program on the tree-walking
/// interpreter, its typed numeric functions compiled to native kernels.
pub fn execute_program_tree(program: &ast::Program) -> Result<(), SolilangError> {
    #[cfg(feature = "eui")]
    serve::eui::script::remember_script(program);
    let mut interpreter = script_interpreter_for(program);
    let kernels = script_kernels(program, &interpreter);
    interpreter.set_kernels(kernels);
    interpreter.interpret(program)?;
    Ok(())
}

/// Run the script at `path` for the step debugger (`soli dap`): on the
/// tree-walker, with the script's path known to every statement (a
/// breakpoint is a file and a line), and without native kernels, whose
/// machine code no debugger can stop in.
///
/// `vm` runs it on the VM instead: compiled with a debugger attached, its
/// bytecode carries the statement markers and slot names the debugger needs.
#[cfg(not(target_arch = "wasm32"))]
pub fn debug_script_file(path: &std::path::Path, vm: bool) -> Result<(), String> {
    let source = std::fs::read_to_string(path)
        .map_err(|e| format!("Failed to read file '{}': {}", path.display(), e))?;
    let program = parse_resolve_check(&source, Some(path), false).map_err(|e| e.to_string())?;
    if vm {
        let entry = Some(std::sync::Arc::new(path.to_path_buf()));
        let interpreter = script_interpreter();
        let env = interpreter.environment.clone();
        let is_builtin = |name: &str| env.borrow().get(name).is_some();
        let module = vm::Compiler::compile_entry_script_from(&program, None, &is_builtin, entry)
            .map_err(|e| format!("the VM cannot compile it: {e}"))?;
        return run_compiled_on_vm(&module, &interpreter).map_err(|e| e.to_string());
    }
    let mut interpreter = script_interpreter();
    interpreter.set_source_path(path.to_path_buf());
    interpreter.interpret(&program).map_err(|e| e.to_string())
}

/// Which engine runs a script.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Engine {
    /// The bytecode VM, unless the script needs the tree-walker: it uses a
    /// construct the VM hands back at run time ([`tree_walker_reason`]), or it
    /// does not compile to bytecode. The default for `soli script.sl`.
    Auto,
    /// The tree-walking interpreter (`--tree`).
    Tree,
    /// The VM, and an error where it cannot run the script (`--vm`).
    Vm,
}

impl Engine {
    /// `SOLI_ENGINE=tree|vm|auto`, when set and valid.
    pub fn from_env() -> Option<Engine> {
        match crate::platform::env::var("SOLI_ENGINE")
            .ok()?
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "tree" | "interpreter" => Some(Engine::Tree),
            "vm" => Some(Engine::Vm),
            "auto" => Some(Engine::Auto),
            _ => None,
        }
    }
}

/// Run the script at `path` on `engine`.
pub fn run_script_file(
    path: &std::path::Path,
    type_check: bool,
    engine: Engine,
) -> Result<(), SolilangError> {
    let source = std::fs::read_to_string(path).map_err(|e| error::RuntimeError::General {
        message: format!("Failed to read file '{}': {}", path.display(), e),
        span: span::Span::new(0, 0, 1, 1),
    })?;
    run_script(&source, Some(path), type_check, engine)
}

/// Run `source` as a script on `engine`.
pub fn run_script(
    source: &str,
    source_path: Option<&std::path::Path>,
    type_check: bool,
    engine: Engine,
) -> Result<(), SolilangError> {
    let program = parse_resolve_check(source, source_path, type_check)?;
    execute_program(&program, engine)
}

/// Run a parsed, resolved and checked program on `engine`.
pub fn execute_program(program: &ast::Program, engine: Engine) -> Result<(), SolilangError> {
    execute_program_from(program, engine, None)
}

/// [`execute_program`] for a script read from `source_path`, which the VM
/// records as the file of the script's own code (for code frames).
pub fn execute_program_from(
    program: &ast::Program,
    engine: Engine,
    source_path: Option<&std::path::Path>,
) -> Result<(), SolilangError> {
    #[cfg(feature = "eui")]
    serve::eui::script::remember_script(program);
    let entry_path = source_path.map(|p| std::sync::Arc::new(p.to_path_buf()));
    match engine {
        Engine::Tree => execute_program_tree(program),
        Engine::Vm => execute_program_vm_from(program, entry_path),
        Engine::Auto => {
            if let Some(reason) = tree_walker_reason(program) {
                log_engine(&format!("tree-walker — the script uses {reason}"));
                return execute_program_tree(program);
            }
            let interpreter = script_interpreter_for(program);
            let kernels = script_kernels(program, &interpreter);
            let env = interpreter.environment.clone();
            let is_builtin = |name: &str| env.borrow().get(name).is_some();
            match vm::Compiler::compile_entry_script_from(program, kernels, &is_builtin, entry_path)
            {
                Ok(module) => {
                    log_engine("vm");
                    run_compiled_on_vm(&module, &interpreter)
                }
                // Nothing has run yet, so the tree-walker can take it whole.
                Err(e) => {
                    crate::tree_log::note("fallback", || {
                        format!("script: the VM cannot compile it ({e})")
                    });
                    log_engine(&format!("tree-walker — the VM cannot compile it ({e})"));
                    execute_program_tree(program)
                }
            }
        }
    }
}

/// [`bare_call_reason`] for a script about to run with `interpreter`'s
/// builtins. Because `Op::AutoInvoke` now calls zero-argument builtins read
/// bare on the VM just as the tree-walker does, no bare builtin read requires
/// falling back to the tree-walker.
pub fn script_bare_call_reason(
    _program: &ast::Program,
    _interpreter: &interpreter::Interpreter,
) -> Option<String> {
    None
}

/// `SOLI_ENGINE_LOG=1`: say which engine runs the script, and why.
fn log_engine(choice: &str) {
    if crate::platform::env::var("SOLI_ENGINE_LOG").is_ok_and(|v| !v.is_empty() && v != "0") {
        eprintln!("engine: {choice}");
    }
}

/// Why `program` must run on the tree-walker, if it must.
///
/// Every Soli construct — including class-body DSLs, `state_machine`,
/// `debug`, and `subscribe` with a block — now runs natively on the bytecode
/// VM, so this returns `None`.
pub fn tree_walker_reason(_program: &ast::Program) -> Option<String> {
    None
}

/// A bare name the tree-walker would call and the VM would not: a builtin
/// that takes no argument and is not called bare there (`x = session_id`). A
/// `def` read bare is called on both engines, a lambda kept in a variable on
/// neither.
///
/// Scripts were written against the tree-walker, so one that relies on this
/// keeps running there. Names the script binds as a variable or a parameter
/// are taken to be those, which misses a name used both ways; the cost of a
/// wrong guess the other way is only speed.
pub fn bare_call_reason(
    program: &ast::Program,
    zero_arg_builtin: &dyn Fn(&str) -> bool,
) -> Option<String> {
    use ast::expr::ExprKind;
    use ast::stmt::StmtKind;
    use std::collections::HashSet;

    // Names that are plainly variables.
    let variables: std::cell::RefCell<HashSet<String>> = Default::default();
    let mut on_stmt = |stmt: &ast::Stmt| match &stmt.kind {
        StmtKind::Function(decl) => {
            for p in &decl.params {
                variables.borrow_mut().insert(p.name.clone());
            }
        }
        StmtKind::Let { name, .. } => {
            variables.borrow_mut().insert(name.clone());
        }
        StmtKind::For {
            variable,
            index_variable,
            ..
        } => {
            variables.borrow_mut().insert(variable.clone());
            if let Some(index) = index_variable {
                variables.borrow_mut().insert(index.clone());
            }
        }
        StmtKind::Try { catch_clauses, .. } => {
            for clause in catch_clauses {
                if let Some(var) = &clause.var_name {
                    variables.borrow_mut().insert(var.clone());
                }
            }
        }
        _ => {}
    };
    // Where a name is the callee of a call or the target of an assignment,
    // it is not read bare.
    let mut not_bare: HashSet<*const ast::Expr> = HashSet::new();
    let mut bare: Vec<(*const ast::Expr, String)> = Vec::new();
    let mut on_expr = |expr: &ast::Expr| match &expr.kind {
        ExprKind::Call { callee, .. } => {
            not_bare.insert(&**callee as *const ast::Expr);
        }
        ExprKind::Assign { target, .. } => {
            not_bare.insert(&**target as *const ast::Expr);
            if let ExprKind::Variable(name) = &target.kind {
                variables.borrow_mut().insert(name.clone());
            }
        }
        ExprKind::CompoundAssign { target, .. } => {
            not_bare.insert(&**target as *const ast::Expr);
        }
        ExprKind::Lambda { params, .. } => {
            for p in params {
                variables.borrow_mut().insert(p.name.clone());
            }
        }
        ExprKind::Variable(name) => bare.push((expr as *const ast::Expr, name.clone())),
        _ => {}
    };
    ast::walk::walk_program(program, &mut on_stmt, &mut on_expr);

    bare.into_iter()
        .filter(|(ptr, _)| !not_bare.contains(ptr))
        .map(|(_, name)| name)
        .find(|name| !variables.borrow().contains(name) && zero_arg_builtin(name))
}

/// Run a parsed, resolved and checked program on the bytecode VM, its typed
/// numeric functions compiled to native kernels.
pub fn execute_program_vm(program: &ast::Program) -> Result<(), SolilangError> {
    #[cfg(feature = "eui")]
    serve::eui::script::remember_script(program);
    execute_program_vm_from(program, None)
}

/// [`execute_program_vm`], the script's own code compiled as `entry_path`'s.
fn execute_program_vm_from(
    program: &ast::Program,
    entry_path: Option<std::sync::Arc<std::path::PathBuf>>,
) -> Result<(), SolilangError> {
    let interpreter = script_interpreter_for(program);
    let kernels = script_kernels(program, &interpreter);
    let env = interpreter.environment.clone();
    let is_builtin = |name: &str| env.borrow().get(name).is_some();
    let module = vm::Compiler::compile_entry_script_from(program, kernels, &is_builtin, entry_path)
        .map_err(|e| error::RuntimeError::General {
            message: format!("Compile error: {}", e),
            span: span::Span::new(0, 0, 1, 1),
        })?;
    run_compiled_on_vm(&module, &interpreter)
}

/// Seed a VM with the full builtin environment, exactly like a production
/// serve worker: the interpreter registered every builtin function and
/// native class (DateTime, Duration, HTTP, …), and its globals are copied
/// across. Keeps `--vm` a faithful simulator of production-mode execution
/// instead of a hand-rolled subset.
fn run_compiled_on_vm(
    module: &vm::chunk::CompiledModule,
    interpreter: &interpreter::Interpreter,
) -> Result<(), SolilangError> {
    let mut vm_instance = vm::Vm::new();
    vm_instance.check_return_types = true;
    let all_globals = interpreter.environment.borrow().get_all_bindings();
    for (name, value) in all_globals {
        vm_instance.globals.insert(name, value);
    }
    vm_instance.execute(&module.main)?;
    Ok(())
}

/// Run an application script (`soli runner`, `soli db:seed`) on the bytecode
/// VM with the app's preloaded models, services, policies, mailers, jobs, and
/// subscribers seeded into the VM's globals.
pub fn run_app_script_on_vm(
    source: &str,
    source_path: Option<&std::path::Path>,
    preamble_files: &[(std::path::PathBuf, String)],
) -> Result<(), SolilangError> {
    let mut interpreter = interpreter::Interpreter::new();
    let result = run_app_script_on_vm_inner(&mut interpreter, source, source_path, preamble_files);
    interpreter::environment::release_global_scope(interpreter.global_env());
    drop(interpreter);
    result
}

fn run_app_script_on_vm_inner(
    interpreter: &mut interpreter::Interpreter,
    source: &str,
    source_path: Option<&std::path::Path>,
    preamble_files: &[(std::path::PathBuf, String)],
) -> Result<(), SolilangError> {
    interpreter::builtins::mailer::ensure_prelude(interpreter);
    crate::interpreter::events::ensure_prelude(interpreter);
    interpreter::builtins::policy::ensure_prelude(interpreter);
    crate::interpreter::events::clear_subscribers();

    run_preamble_files(interpreter, preamble_files, false)?;

    let tokens = lexer::Scanner::new(source).scan_tokens()?;
    let mut program = parser::Parser::new(tokens).parse()?;

    let has_imports = source_path.is_some() && has_imports(&program);
    if let Some(path) = source_path.filter(|_| has_imports) {
        let base_dir = import_base_dir(path);
        let mut resolver = module::ModuleResolver::new(base_dir);
        program = resolver
            .resolve(program, path)
            .map_err(module_resolution_error)?;
    }

    let entry_path = source_path.map(|p| std::sync::Arc::new(p.to_path_buf()));
    let kernels = script_kernels(&program, interpreter);
    let env = interpreter.environment.clone();
    let is_builtin = |name: &str| env.borrow().get(name).is_some();

    match vm::Compiler::compile_entry_script_from(&program, kernels, &is_builtin, entry_path) {
        Ok(module) => {
            let mut vm_instance = vm::Vm::new();
            vm_instance.check_return_types = true;
            for (name, value) in interpreter.environment.borrow().get_all_bindings() {
                vm_instance.globals.insert(name, value);
            }
            crate::template::vm_template::set_worker_globals(&vm_instance.globals);
            // Never rerun on the tree-walker after VM execution has started:
            // side effects (schema DDL, HTTP calls, file writes) would run twice.
            vm_instance.execute(&module.main)?;
            Ok(())
        }
        Err(_) => {
            if let Some(path) = source_path {
                interpreter.set_source_path(path.to_path_buf());
            }
            interpreter.interpret(&program)?;
            Ok(())
        }
    }
}

/// Type-check a program without executing it. Resolves imports (when a path is
/// given) and returns every type error, or any lex/parse/module-resolution
/// failure as a single-element vec. Powers `soli check`.
///
/// On success returns any non-blocking warning messages (e.g. enum match
/// non-exhaustiveness); these never fail the check.
pub fn type_check_source(
    source: &str,
    source_path: Option<&std::path::Path>,
) -> Result<Vec<String>, Vec<SolilangError>> {
    type_check_source_with_ambient(source, source_path, &[])
}

/// The directories a running server loads into **one** environment, so that a
/// declaration in any of them is reachable from all of them with no import.
///
/// `soli check` reads them to build its ambient name set; see
/// [`type_check_source_with_ambient`]. It is [`app_layout::APP_GLOBAL_DIRS`]
/// followed by [`app_layout::SUPPORT_DIRS`] (a test keeps them in step).
pub const AUTOLOADED_DIRS: &[&str] = &[
    "app/models",
    "app/services",
    "app/policies",
    "app/mailers",
    "app/controllers",
    "app/middleware",
    "app/jobs",
    "app/subscribers",
    "config",
    "stdlib",
];

/// Type-check one file, given the names its *neighbours* declare.
///
/// `serve` loads every auto-loaded directory into one environment, so a helper
/// declared in `app/controllers/a.sl` is callable from `app/controllers/b.sl`
/// with no import. The checker sees one file at a time, so without `ambient`
/// every such call reads as `Undefined variable` — a freshly scaffolded `--eui`
/// application reported 137 of them, all naming five functions declared in a
/// sibling file.
///
/// A project declaration **overrides a builtin of the same name**, because that
/// is what happens at run time: the scaffolded EUI catalogue defines its own
/// three-argument `input`, and the one-argument builtin's signature was
/// rejecting all nine of its call sites. A name the checked file declares
/// itself still wins over both.
pub fn type_check_source_with_ambient(
    source: &str,
    source_path: Option<&std::path::Path>,
    ambient: &[String],
) -> Result<Vec<String>, Vec<SolilangError>> {
    let report = type_check_report(source, source_path, ambient);
    if report.errors.is_empty() {
        Ok(report.warnings.iter().map(|w| w.to_string()).collect())
    } else {
        Err(report.errors)
    }
}

/// What `soli check` found in one file: every error, the warnings (reported
/// only when there is no error), and the sources a code frame is drawn from.
#[derive(Debug)]
pub struct CheckReport {
    pub errors: Vec<SolilangError>,
    pub warnings: Vec<error::TypeError>,
    pub sources: error::source_map::SourceSet,
}

impl CheckReport {
    /// One diagnostic per error, or per warning when there is no error.
    pub fn diagnostics(&self) -> Vec<error::Diagnostic> {
        if self.errors.is_empty() {
            self.warnings
                .iter()
                .map(|w| error::Diagnostic::from_type_warning(w, &self.sources))
                .collect()
        } else {
            self.errors
                .iter()
                .map(|e| error::Diagnostic::from_error(e, &self.sources))
                .collect()
        }
    }
}

/// [`type_check_source_with_ambient`], keeping what is needed for code frames.
pub fn type_check_report(
    source: &str,
    source_path: Option<&std::path::Path>,
    ambient: &[String],
) -> CheckReport {
    let scope = CheckScope {
        ambient,
        ..CheckScope::default()
    };
    type_check_report_in_project(source, source_path, &scope)
}

/// What a file is checked against besides itself: the project's names and
/// declarations (see `check::Project`), and the level asked for.
#[derive(Default)]
pub struct CheckScope<'a> {
    /// Names that exist but are not declared in the file, as `Any`.
    pub ambient: &'a [String],
    /// The project's top-level declarations, known by their signatures.
    pub declarations: &'a [ast::Stmt],
    /// The classes of `app/jobs/*_job.sl` (they get the job facade).
    pub job_classes: &'a [String],
    /// `soli check --level`, or else `[check] level` in `soli.toml`. A
    /// `# soli: <level>` line at the top of the file wins over both.
    pub level: Option<check::Level>,
    /// A view's code, checked as one (`TypeChecker::check_as_view`).
    pub view: bool,
}

/// [`type_check_report`], against a whole [`CheckScope`].
pub fn type_check_report_in_project(
    source: &str,
    source_path: Option<&std::path::Path>,
    scope: &CheckScope<'_>,
) -> CheckReport {
    error::source_map::clear_origin();
    let sources = error::source_map::SourceSet::new(source, source_path);
    let level = check::directive(source).or(scope.level).unwrap_or_default();
    if level == check::Level::Off {
        return CheckReport {
            errors: Vec::new(),
            warnings: Vec::new(),
            sources,
        };
    }
    match type_check_program(source, source_path, scope, level) {
        Ok((program, warnings, errors)) => CheckReport {
            errors,
            warnings,
            sources: sources.with_program(&program),
        },
        Err(error) => CheckReport {
            errors: vec![error],
            warnings: Vec::new(),
            sources: sources.with_origin(error::source_map::take_origin()),
        },
    }
}

/// Parse, resolve and type-check: the resolved program, its warnings and
/// its errors, or the lex/parse/resolution error that stopped it.
#[allow(clippy::type_complexity)]
fn type_check_program(
    source: &str,
    source_path: Option<&std::path::Path>,
    scope: &CheckScope<'_>,
    level: check::Level,
) -> Result<(ast::Program, Vec<error::TypeError>, Vec<SolilangError>), SolilangError> {
    install_runtime_hooks();
    let program = parse_and_resolve(source, source_path)?;

    let mut checker = types::TypeChecker::new();
    checker.declare_job_classes(
        scope
            .job_classes
            .iter()
            .cloned()
            .chain(source_path.and_then(job_class_of)),
    );
    checker.declare_ambient(scope.ambient);
    checker.declare_project(scope.declarations);
    if source_path.is_some_and(is_test_path) {
        checker.declare_test_dsl();
    }
    if source_path.is_some_and(|p| is_application_path(p) || is_test_path(p)) {
        checker.declare_request_scope();
    }
    if source_path.is_some_and(is_migration_path) {
        checker.declare_migration_scope();
    }
    if scope.view {
        checker.check_as_view();
    }
    if level == check::Level::Strict {
        checker.require_annotations();
    }
    let (result, warnings) = checker.check_collecting_warnings(&program);
    let errors = match result {
        Ok(()) => Vec::new(),
        Err(errs) => errs
            .into_iter()
            .filter(|e| level.reports(e))
            .map(Into::into)
            .collect(),
    };
    Ok((program, warnings, errors))
}

/// Whether a path belongs to an application rather than to a loose script.
///
/// `app/`, `config/` and `stdlib/` are what a server loads to answer requests
/// — see [`AUTOLOADED_DIRS`], plus `app/jobs` and `app/helpers`, which are
/// loaded by their own machinery and are just as much request-scope code. Only
/// there does `req` exist and `render` mean anything.
fn is_application_path(path: &std::path::Path) -> bool {
    path.components().any(|c| {
        matches!(
            c.as_os_str().to_str(),
            Some("app") | Some("config") | Some("stdlib")
        )
    })
}

/// Whether a path is under `db/migrations/`, whose files the migration
/// runner wraps in a prelude that opens `_db`.
fn is_migration_path(path: &std::path::Path) -> bool {
    path.components()
        .zip(path.components().skip(1))
        .any(|(a, b)| a.as_os_str() == "db" && b.as_os_str() == "migrations")
}

/// Whether a path is one `soli test` would run, and so may call the test DSL.
pub(crate) use soli_lint::app_layout::is_test_path;

/// Run a Solilang program through the bytecode VM.
pub fn run_vm(
    source: &str,
    source_path: Option<&std::path::Path>,
    type_check: bool,
) -> Result<(), SolilangError> {
    // Kernels are tied to the AST they were compiled from, which the module
    // cache does not keep; a script with kernels compiles afresh.
    if native::enabled() {
        let program = parse_resolve_check(source, source_path, type_check)?;
        return execute_program_vm(&program);
    }
    let module = compiled_cache::get_or_compile(source, source_path, type_check)?;
    run_compiled_on_vm(&module, &script_interpreter())
}

thread_local! {
    /// The spec file being run on this thread, for drawing a failing test's
    /// code frame (see [`take_test_failure_frames`]).
    static TEST_SOURCES: std::cell::RefCell<Option<error::source_map::SourceSet>> =
        const { std::cell::RefCell::new(None) };
    /// `(test name, code frame)` for each failing test of the spec file just
    /// run on this thread whose error has a location the frame can trust.
    static TEST_FAILURE_FRAMES: std::cell::RefCell<Vec<(String, String)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// The code frames of the tests that failed in the last
/// [`run_with_path_and_coverage`] on this thread, keyed by test name — what
/// `soli test` prints under each failure (#694). The failures' text is the
/// error's, unchanged; a test whose error has no trustworthy location has no
/// frame.
pub fn take_test_failure_frames() -> Vec<(String, String)> {
    TEST_FAILURE_FRAMES.with(|frames| std::mem::take(&mut *frames.borrow_mut()))
}

/// Note a failing test's frame, when the error points into a file the frame
/// can be drawn from, and return the error's text — the failure, unchanged.
fn note_test_failure_frame(test: &str, error: error::RuntimeError) -> String {
    let text = error.to_string();
    let error = SolilangError::Runtime(error);
    let frame = TEST_SOURCES.with(|sources| {
        let sources = sources.borrow();
        let sources = sources.as_ref()?;
        let diagnostic = error::Diagnostic::from_error(&error, sources);
        let options = error::render::RenderOptions {
            color: error::render::stdout_color(),
        };
        let frame = error::render::frame(&diagnostic, sources, options);
        (!frame.trim().is_empty()).then_some(frame)
    });
    if let Some(frame) = frame {
        TEST_FAILURE_FRAMES.with(|frames| frames.borrow_mut().push((test.to_string(), frame)));
    }
    text
}

/// Run a Solilang program with optional coverage tracking.
///
/// `preamble_files` is a list of `(path, source)` pairs that are loaded into the
/// interpreter in order before running `source`. Each preamble executes with its
/// own `current_source_path` so coverage hits are attributed back to that file.
///
/// Returns `(assertion_count, result)`. The assertion count reflects assertions that
/// succeeded during this file's test run, even if some tests failed afterwards — so
/// the caller can report meaningful totals regardless of pass/fail status.
pub fn run_with_path_and_coverage(
    source: &str,
    source_path: Option<&std::path::Path>,
    type_check: bool,
    coverage_tracker: Option<&std::sync::Arc<std::sync::Mutex<coverage::CoverageTracker>>>,
    source_file_path: Option<&std::path::Path>,
    preamble_files: &[(std::path::PathBuf, String)],
) -> (i64, Result<(), SolilangError>) {
    interpreter::builtins::test_dsl::clear_test_suites();
    let _ = interpreter::builtins::assertions::get_and_reset_assertion_count();
    TEST_FAILURE_FRAMES.with(|frames| frames.borrow_mut().clear());
    TEST_SOURCES.with(|sources| *sources.borrow_mut() = None);

    let mut interpreter = interpreter::Interpreter::new();
    let result = run_with_path_and_coverage_inner(
        &mut interpreter,
        source,
        source_path,
        type_check,
        coverage_tracker,
        source_file_path,
        preamble_files,
    );
    // The file's suites (their blocks close over these globals) go first,
    // then the globals themselves and the scopes of the classes they bind.
    // Without this every spec file leaked its interpreter: the app's classes
    // and the stdlib's keep the global scope alive through their methods'
    // closures, a `module`'s classes their own scope, and a suite of a few
    // hundred files grew the runner by gigabytes (11.7 GB in one app's CI).
    interpreter::builtins::test_dsl::clear_test_suites();
    interpreter::environment::release_global_scope(interpreter.global_env());
    drop(interpreter);

    let assertion_count = interpreter::builtins::assertions::get_and_reset_assertion_count();
    TEST_SOURCES.with(|sources| *sources.borrow_mut() = None);
    (assertion_count, result)
}

fn run_with_path_and_coverage_inner(
    interpreter: &mut interpreter::Interpreter,
    source: &str,
    source_path: Option<&std::path::Path>,
    type_check: bool,
    coverage_tracker: Option<&std::sync::Arc<std::sync::Mutex<coverage::CoverageTracker>>>,
    source_file_path: Option<&std::path::Path>,
    preamble_files: &[(std::path::PathBuf, String)],
) -> Result<(), SolilangError> {
    tree_log::mark_loading();
    if let Some(tracker) = coverage_tracker {
        interpreter.set_coverage_tracker(tracker.clone());
    }
    interpreter::builtins::mailer::ensure_prelude(interpreter);
    crate::interpreter::events::ensure_prelude(interpreter);
    interpreter::builtins::policy::ensure_prelude(interpreter);
    // `app/subscribers/` is part of the preamble, and the registry is per
    // thread: without this, every spec file a worker ran subscribed the
    // handlers again, holding closures of interpreters long gone.
    crate::interpreter::events::clear_subscribers();

    run_preamble_files(interpreter, preamble_files, type_check)?;

    let tokens = lexer::Scanner::new(source).scan_tokens()?;
    let mut program = parser::Parser::new(tokens).parse()?;

    let has_imports = source_path.is_some() && has_imports(&program);
    if let Some(path) = source_path.filter(|_| has_imports) {
        let base_dir = import_base_dir(path);
        let mut resolver = module::ModuleResolver::new(base_dir);
        program = resolver
            .resolve(program, path)
            .map_err(module_resolution_error)?;
    }

    if type_check {
        let mut checker = types::TypeChecker::new();
        if let Err(errors) = checker.check(&program) {
            return Err(errors.into_iter().next().unwrap().into());
        }
    }

    let test_suites =
        extract_test_definitions(&program).map_err(|problems| error::RuntimeError::General {
            message: describe_declaration_problems(&problems),
            span: span::Span::new(0, 0, 1, 1),
        })?;

    // Any `.sl` under `tests/` runs, a spec's own helpers and fixtures too:
    // only a file named as a spec has to hold one.
    let named_as_spec = source_path
        .and_then(|path| path.file_stem()?.to_str())
        .is_some_and(|stem| stem.ends_with("_spec") || stem.ends_with("_test"));
    if interpreter::builtins::test_progress::strict()
        && named_as_spec
        && !test_suites.iter().any(suite_declares_a_test)
    {
        return Err(SolilangError::Runtime(error::RuntimeError::General {
            message: "this spec file declares no test (--strict): write one, or delete the file"
                .to_string(),
            span: span::Span::new(0, 0, 1, 1),
        }));
    }

    if let Some(path) = source_file_path {
        interpreter.set_source_path(path.to_path_buf());
    }
    TEST_SOURCES.with(|sources| {
        *sources.borrow_mut() =
            Some(error::source_map::SourceSet::new(source, source_path).with_program(&program))
    });
    // On the VM, as the test bodies run (`--engine tree`: on the interpreter).
    let on_vm = interpreter::builtins::test_progress::on_vm();
    let loaded = match (on_vm, source_file_path) {
        (true, Some(path)) => serve::app_loader::load_on_vm(interpreter, &program, path),
        _ => None,
    };
    match loaded {
        Some(result) => result?,
        None => interpreter.interpret(&program)?,
    }

    let mut runner = SpecRunner::new(interpreter, source_path);
    let outcome = execute_test_suites(&mut runner, &test_suites);
    // The VM's copy of the globals goes before they are released.
    drop(runner);
    let (mut failed_count, mut failed_tests) = outcome?;
    for description in source_path
        .map(interpreter::builtins::test_progress::unmet_known_failures)
        .unwrap_or_default()
    {
        failed_count += 1;
        failed_tests.push(format!(
            "{description}: listed in --known-failures, but this file has no such test: \
remove the line"
        ));
    }

    if failed_count > 0 {
        let error_msg = if failed_tests.len() == 1 {
            format!("Test failed: {}", failed_tests[0])
        } else {
            format!(
                "{} tests failed:\n  - {}",
                failed_count,
                failed_tests.join("\n  - ")
            )
        };
        return Err(SolilangError::Runtime(error::RuntimeError::General {
            message: error_msg,
            span: span::Span::new(0, 0, 1, 1),
        }));
    }

    Ok(())
}

/// The calls the runner reads straight out of a `describe` body. The body is
/// walked, never executed, so anything else written there never runs.
const SUITE_BODY_CALLS: &[&str] = &[
    "test",
    "it",
    "specify",
    "scenario",
    "describe",
    "context",
    "feature",
    "before_each",
    "after_each",
    "before_all",
    "after_all",
    "viewport",
];

/// The name of the plain function a statement calls, as in `test(...)` or
/// `describe "x" do ... end`, if it is one.
fn dsl_call_name(stmt: &ast::Stmt) -> Option<(&str, &[Argument])> {
    let ast::StmtKind::Expression(expr) = &stmt.kind else {
        return None;
    };
    let ast::ExprKind::Call { callee, arguments } = &expr.kind else {
        return None;
    };
    let ast::ExprKind::Variable(name) = &callee.kind else {
        return None;
    };
    Some((name.as_str(), arguments.as_slice()))
}

/// Report every `describe`/`context`/`test` call buried in a top-level
/// statement — under an `if`, a loop, a `try`. The runner registers only the
/// ones it can see without running the file, so these were silently dropped:
/// a spec guarded by `if __db_available ... end` never ran, with or without a
/// database, and nothing said so.
fn report_buried_suites(stmt: &ast::Stmt, problems: &mut Vec<String>) {
    let mut nested: Vec<&ast::Stmt> = Vec::new();
    match &stmt.kind {
        ast::StmtKind::Block(stmts) => nested.extend(stmts),
        ast::StmtKind::If {
            then_branch,
            else_branch,
            ..
        }
        | ast::StmtKind::Unless {
            then_branch,
            else_branch,
            ..
        } => {
            nested.push(then_branch);
            nested.extend(else_branch.as_deref());
        }
        ast::StmtKind::While { body, .. } | ast::StmtKind::For { body, .. } => nested.push(body),
        ast::StmtKind::Try {
            try_block,
            catch_clauses,
            finally_block,
        } => {
            nested.push(try_block);
            nested.extend(catch_clauses.iter().map(|clause| clause.body.as_ref()));
            nested.extend(finally_block.as_deref());
        }
        _ => {}
    }
    for inner in nested {
        match dsl_call_name(inner) {
            Some((name, _))
                if matches!(
                    name,
                    "describe" | "context" | "feature" | "test" | "it" | "specify" | "scenario"
                ) =>
            {
                problems.push(format!(
                    "line {}: `{}` inside an `if`, loop or `try` is never registered",
                    inner.span.line, name
                ));
            }
            _ => report_buried_suites(inner, problems),
        }
    }
}

/// The message a spec file with declaration problems fails with: each
/// problem on its own line, then once each the fix for the kinds that occur.
fn describe_declaration_problems(problems: &[String]) -> String {
    let mut message = format!(
        "{} spec declaration problem(s):\n  - {}",
        problems.len(),
        problems.join("\n  - ")
    );
    if problems.iter().any(|p| p.contains("inside an `if`")) {
        message.push_str(
            "\nThe runner reads `describe`/`test` calls only at the top level of the file and \
directly in a `describe` body. Move the suite to the top level; to skip it when a service is \
missing, call `requires_solidb()` / `requires_solikv()` (or `skip(\"why\")`) in a `before_each`.",
        );
    }
    if problems
        .iter()
        .any(|p| p.contains("body is never executed"))
    {
        message.push_str(
            "\nA `describe` body only declares tests, nested suites and hooks. Move setup into a \
`before_each` (or to the top level of the file) and helper functions to the top level.",
        );
    }
    message
}

/// The suites of a spec file as the runner reads them, without running it:
/// what `/__soli/tests` lists. The errors are why some would never run.
pub fn spec_outline(
    source: &str,
) -> Result<Vec<interpreter::builtins::test_dsl::TestSuite>, Vec<String>> {
    let program = parse(source).map_err(|error| vec![error.to_string()])?;
    extract_test_definitions(&program)
}

/// Read the suites of a spec file out of its AST, or explain why some of them
/// would never run.
fn extract_test_definitions(
    program: &ast::Program,
) -> Result<Vec<interpreter::builtins::test_dsl::TestSuite>, Vec<String>> {
    let mut suites = Vec::new();
    let mut problems = Vec::new();
    for stmt in &program.statements {
        match dsl_call_name(stmt) {
            Some((name @ ("describe" | "context" | "feature"), arguments)) => {
                if let Some(mut suite) =
                    extract_suite_from_call(name, arguments, stmt.span, &mut problems)
                {
                    push_viewport_down(&mut suite);
                    suites.push(suite);
                }
            }
            Some((name @ ("test" | "it" | "specify" | "scenario"), _)) => problems.push(format!(
                "line {}: `{}` outside a `describe` is never run — wrap it in `describe(\"...\") do ... end`.",
                stmt.span.line, name
            )),
            _ => report_buried_suites(stmt, &mut problems),
        }
    }
    if problems.is_empty() {
        Ok(suites)
    } else {
        Err(problems)
    }
}

/// Hand each nested suite the viewport it did not declare for itself.
///
/// Top-down, and after the whole tree is built: `viewport(...)` can appear
/// anywhere in a `describe` body, including below the nested `describe`s it
/// applies to, and a spec author reading the file will expect it to cover them
/// either way.
fn push_viewport_down(suite: &mut interpreter::builtins::test_dsl::TestSuite) {
    for nested in &mut suite.nested_suites {
        if nested.viewport.is_none() {
            nested.viewport = suite.viewport;
        }
        push_viewport_down(nested);
    }
}

/// Read a `viewport(...)` declaration out of a suite body.
///
/// Only literals: the body of a `describe` is never executed — it is walked —
/// so there is nothing to evaluate an expression against. `viewport(width())`
/// is silently no viewport, which is the same deal `describe` itself makes
/// about its name.
fn extract_viewport(arguments: &[Argument]) -> Option<interpreter::builtins::browser::Viewport> {
    use interpreter::builtins::browser;

    let positional: Vec<&ast::Expr> = arguments
        .iter()
        .filter_map(|arg| match arg {
            Argument::Positional(expr) => Some(expr),
            _ => None,
        })
        .collect();

    let mut viewport = match (
        positional.first().map(|e| &e.kind),
        positional.get(1).map(|e| &e.kind),
    ) {
        (Some(ast::ExprKind::StringLiteral(name)), _) => browser::viewport_from_name(name).ok()?,
        (Some(ast::ExprKind::IntLiteral(width)), Some(ast::ExprKind::IntLiteral(height))) => {
            browser::viewport_size(*width as f64, *height as f64).ok()?
        }
        _ => return None,
    };

    // A trailing `{"scale": 3, "mobile": true}`, in literal form.
    if let Some(ast::ExprKind::Hash(pairs)) = positional.get(2).map(|e| &e.kind) {
        for (key, value) in pairs {
            let ast::ExprKind::StringLiteral(key) = &key.kind else {
                continue;
            };
            match (key.as_str(), &value.kind) {
                ("scale", ast::ExprKind::IntLiteral(n)) => viewport.scale = *n as f64,
                ("scale", ast::ExprKind::FloatLiteral(f)) => viewport.scale = *f,
                ("mobile", ast::ExprKind::BoolLiteral(b)) => viewport.mobile = *b,
                _ => {}
            }
        }
    }

    Some(viewport)
}

fn extract_suite_from_call(
    name: &str,
    arguments: &[Argument],
    span: span::Span,
    problems: &mut Vec<String>,
) -> Option<interpreter::builtins::test_dsl::TestSuite> {
    let (suite_name, suite_body, refs) = match dsl_name_and_body(arguments) {
        Ok(parts) => parts,
        Err(why) => {
            problems.push(format!("line {}: `{}` {}", span.line, name, why));
            return None;
        }
    };
    let ast::ExprKind::Lambda {
        body: suite_body, ..
    } = &suite_body.kind
    else {
        unreachable!("dsl_name_and_body only returns lambdas");
    };

    let mut suite = interpreter::builtins::test_dsl::TestSuite {
        name: suite_name,
        tests: Vec::new(),
        before_each: None,
        after_each: None,
        before_all: None,
        after_all: None,
        nested_suites: Vec::new(),
        viewport: None,
        refs,
        is_feature: name == "feature",
    };

    extract_tests_from_block(suite_body, &mut suite, problems);

    Some(suite)
}

/// The literal name and the body block of a `describe`/`test` call: either
/// `describe("X", fn() { ... })` or `describe("X") do ... end`, and the
/// references of an optional `ref: "PROJ-42"` (or `ref: ["A-1", "A-2"]`).
///
/// The name has to be a literal because the suite tree is read from the AST
/// before the file runs, so there is nothing to evaluate an expression with.
fn dsl_name_and_body(
    arguments: &[Argument],
) -> Result<(String, &ast::Expr, Vec<String>), &'static str> {
    let mut refs = Vec::new();
    let mut rest: Vec<&Argument> = Vec::with_capacity(arguments.len());
    for argument in arguments {
        match argument {
            Argument::Named(named) if named.name == "ref" => {
                refs = literal_refs(&named.value).ok_or(
                    "takes `ref:` as a string literal or an array of them: `ref: \"PROJ-42\"`",
                )?;
            }
            Argument::Named(_) => {
                return Err("takes a name, an optional `ref:` and a block, nothing else")
            }
            other => rest.push(other),
        }
    }
    let name = match rest.first() {
        Some(Argument::Positional(expr)) => match &expr.kind {
            ast::ExprKind::StringLiteral(name) => name.clone(),
            _ => return Err(
                "needs a string literal name: the spec tree is read before the file runs, so an \
interpolated or computed name is never registered",
            ),
        },
        _ => return Err("needs a name and a block: `(\"name\") do ... end`"),
    };
    let body = match rest.get(1) {
        Some(Argument::Positional(expr)) | Some(Argument::Block(expr))
            if matches!(expr.kind, ast::ExprKind::Lambda { .. }) =>
        {
            expr
        }
        _ => {
            return Err("needs a block body: `(\"name\") do ... end` or `(\"name\", fn() { ... })`")
        }
    };
    if rest.len() > 2 {
        return Err("takes a name and a block, nothing else");
    }
    Ok((name, body, refs))
}

/// `ref: "PROJ-42"` or `ref: ["PROJ-42", "PROJ-43"]`, literals only.
fn literal_refs(expr: &ast::Expr) -> Option<Vec<String>> {
    match &expr.kind {
        ast::ExprKind::StringLiteral(reference) => Some(vec![reference.clone()]),
        ast::ExprKind::Array(items) => items
            .iter()
            .map(|item| match &item.kind {
                ast::ExprKind::StringLiteral(reference) => Some(reference.clone()),
                _ => None,
            })
            .collect(),
        _ => None,
    }
}

/// The sentences of the `step("…")` calls written directly in a test body.
fn planned_steps(body: &[ast::Stmt]) -> Vec<String> {
    body.iter()
        .filter_map(|stmt| match dsl_call_name(stmt) {
            Some(("step", arguments)) => match arguments.first() {
                Some(Argument::Positional(expr)) => match &expr.kind {
                    ast::ExprKind::StringLiteral(text) => Some(text.clone()),
                    _ => None,
                },
                _ => None,
            },
            _ => None,
        })
        .collect()
}

/// Pull the first argument out of a `before_each`/`after_each`/`before_all`/
/// `after_all` call, accepting either a positional lambda
/// (`before_each(fn() { ... })`) or a trailing block (`before_each do ... end`).
fn first_callback_expr(arguments: &[Argument]) -> Option<&ast::Expr> {
    match arguments.first()? {
        Argument::Positional(expr) => Some(expr),
        Argument::Block(expr) => Some(expr),
        Argument::Named(_) => None,
    }
}

fn extract_tests_from_block(
    statements: &[ast::Stmt],
    suite: &mut interpreter::builtins::test_dsl::TestSuite,
    problems: &mut Vec<String>,
) {
    for stmt in statements {
        let Some((name, arguments)) =
            dsl_call_name(stmt).filter(|(name, _)| SUITE_BODY_CALLS.contains(name))
        else {
            problems.push(format!(
                "line {}: a `describe` body is never executed, so this statement never runs",
                stmt.span.line
            ));
            continue;
        };
        let line = stmt.span.line;
        match name {
            "test" | "it" | "specify" | "scenario" => match dsl_name_and_body(arguments) {
                Ok((test_name, body, refs)) => {
                    let ast::ExprKind::Lambda {
                        params,
                        return_type,
                        body,
                    } = &body.kind
                    else {
                        unreachable!("dsl_name_and_body only returns lambdas");
                    };
                    let steps = planned_steps(body);
                    suite
                        .tests
                        .push(interpreter::builtins::test_dsl::TestDefinition {
                            name: test_name,
                            body: create_function_value(
                                params.clone(),
                                return_type.as_deref().cloned(),
                                body.clone(),
                                stmt.span,
                            ),
                            refs,
                            steps,
                        });
                }
                Err(why) => problems.push(format!("line {line}: `{name}` {why}")),
            },
            "describe" | "context" | "feature" => {
                if let Some(nested) = extract_suite_from_call(name, arguments, stmt.span, problems)
                {
                    suite.nested_suites.push(nested);
                }
            }
            "before_each" => set_hook(name, arguments, line, &mut suite.before_each, problems),
            "after_each" => set_hook(name, arguments, line, &mut suite.after_each, problems),
            "before_all" => set_hook(name, arguments, line, &mut suite.before_all, problems),
            "after_all" => set_hook(name, arguments, line, &mut suite.after_all, problems),
            "viewport" => {
                if let Some(viewport) = extract_viewport(arguments) {
                    suite.viewport = Some(viewport);
                }
            }
            _ => unreachable!("filtered by SUITE_BODY_CALLS"),
        }
    }
}

/// Store a hook's block in its slot, or say why it cannot be.
fn set_hook(
    name: &str,
    arguments: &[Argument],
    line: u32,
    slot: &mut Option<Value>,
    problems: &mut Vec<String>,
) {
    match first_callback_expr(arguments) {
        Some(callback) if matches!(callback.kind, ast::ExprKind::Lambda { .. }) => {
            if slot.is_some() {
                problems.push(format!(
                    "line {line}: a second `{name}` in the same `describe` would replace the \
first — merge them into one."
                ));
            }
            *slot = Some(ast_expr_to_value(callback));
        }
        _ => problems.push(format!(
            "line {line}: `{name}` needs a block: `{name}() do ... end`"
        )),
    }
}

fn create_function_value(
    params: Vec<ast::stmt::Parameter>,
    return_type: Option<ast::types::TypeAnnotation>,
    body: ast::Body,
    span: span::Span,
) -> Value {
    use interpreter::value::Function;
    use std::cell::RefCell;
    use std::rc::Rc;

    // Create an environment with builtins registered
    let mut env = interpreter::environment::Environment::new();
    interpreter::builtins::register_builtins(&mut env, true);

    let decl = ast::FunctionDecl {
        type_params: Vec::new(),
        name: "test_fn".to_string(),
        params,
        return_type,
        body,
        span,
    };
    let closure = Rc::new(RefCell::new(env));
    let mut func = Function::from_decl(&decl, closure, None);
    // Written as a block (`test(…) do … end`): it assigns the spec file's
    // top-level variables, whenever they were bound.
    func.defined_at = Function::ANY_GLOBAL;
    Value::Function(Rc::new(func))
}

fn ast_expr_to_value(expr: &ast::Expr) -> Value {
    match &expr.kind {
        ast::ExprKind::Lambda {
            params,
            return_type,
            body,
        } => create_function_value(
            params.clone(),
            return_type.as_deref().cloned(),
            body.clone(),
            expr.span,
        ),
        _ => Value::Null,
    }
}

fn execute_test_suites(
    runner: &mut SpecRunner,
    suites: &[interpreter::builtins::test_dsl::TestSuite],
) -> Result<(i64, Vec<String>), error::RuntimeError> {
    execute_test_suites_in(runner, suites, "", &[], &[], &ReportTrail::default())
}

/// The suites around a test, and the references they carry, for the report.
#[derive(Clone, Default)]
struct ReportTrail {
    suites: Vec<String>,
    refs: Vec<String>,
    /// The outermost suite was declared with `feature`.
    feature: bool,
}

impl ReportTrail {
    fn entering(&self, suite: &interpreter::builtins::test_dsl::TestSuite) -> Self {
        let mut trail = self.clone();
        if trail.suites.is_empty() {
            trail.feature = suite.is_feature;
        }
        trail.suites.push(suite.name.clone());
        for reference in &suite.refs {
            if !trail.refs.contains(reference) {
                trail.refs.push(reference.clone());
            }
        }
        trail
    }
}

/// Keep a test's result for `soli test --reporter=…`. Free when no report was
/// asked for.
fn report_test(
    runner: &SpecRunner,
    trail: &ReportTrail,
    test: &interpreter::builtins::test_dsl::TestDefinition,
    status: interpreter::builtins::test_report::TestStatus,
    message: Option<&str>,
    started: std::time::Instant,
) {
    use interpreter::builtins::test_report;
    test_report::live_test_end(&status, message);
    if !test_report::enabled() {
        return;
    }
    let mut refs = trail.refs.clone();
    for reference in &test.refs {
        if !refs.contains(reference) {
            refs.push(reference.clone());
        }
    }
    let steps = test_report::take_steps();
    let steps = if status == test_report::TestStatus::Passed {
        steps
    } else {
        test_report::with_unreached(steps, &test.steps)
    };
    test_report::record(test_report::TestRecord {
        file: test_report::display_file(&runner.file),
        suites: trail.suites.clone(),
        name: test.name.clone(),
        refs,
        status,
        message: message.map(str::to_string),
        millis: started.elapsed().as_secs_f64() * 1000.0,
        steps,
        observed: interpreter::builtins::test_edges::take(),
        feature: trail.feature,
        index: REPORT_INDEX.with(|index| {
            let next = index.get();
            index.set(next + 1);
            next
        }),
    });
}

/// Where a suite's own failure (`before_all`, `after_all`) goes in the report.
fn report_suite_failure(runner: &SpecRunner, trail: &ReportTrail, what: &str, message: &str) {
    use interpreter::builtins::test_report;
    if !test_report::enabled() {
        return;
    }
    test_report::record(test_report::TestRecord {
        file: test_report::display_file(&runner.file),
        suites: trail.suites.clone(),
        name: format!("({what})"),
        refs: trail.refs.clone(),
        status: test_report::TestStatus::Failed,
        message: Some(message.to_string()),
        millis: 0.0,
        steps: Vec::new(),
        observed: Vec::new(),
        feature: trail.feature,
        index: REPORT_INDEX.with(|index| {
            let next = index.get();
            index.set(next + 1);
            next
        }),
    });
}

thread_local! {
    /// Declaration order of the tests a worker reported, across its files.
    static REPORT_INDEX: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The engine a spec file's hooks and test bodies run on.
struct SpecRunner<'a> {
    interpreter: &'a mut interpreter::Interpreter,
    /// `soli test --engine vm`: the VM, built as a production worker builds
    /// its own. The file and the application are loaded by the interpreter,
    /// and every block runs on bytecode against a copy of its globals.
    vm: Option<Box<vm::Vm>>,
    /// The spec file, for `--known-failures`.
    file: std::path::PathBuf,
}

impl<'a> SpecRunner<'a> {
    fn new(interpreter: &'a mut interpreter::Interpreter, file: Option<&std::path::Path>) -> Self {
        let vm = interpreter::builtins::test_progress::on_vm().then(|| {
            let mut vm = Box::new(vm::Vm::new());
            // `Mock` lives in an environment of its own, which a compiled
            // method does not read.
            for (name, value) in interpreter::builtins::mock::home_bindings() {
                vm.globals.insert(name, value);
            }
            for (name, value) in interpreter.global_env().borrow().get_all_bindings() {
                vm.globals.insert(name, value);
            }
            // Published as a served worker publishes its own: what the file
            // and the application loaded is then what a closure they made
            // reads when a builtin runs it on a pooled VM (a validation
            // condition, a mailer action), as in serve.
            crate::template::vm_template::set_worker_globals(vm.globals.as_map());
            vm
        });
        Self {
            interpreter,
            vm,
            file: file.map(std::path::Path::to_path_buf).unwrap_or_default(),
        }
    }

    /// Call a hook or a test body with the file's top-level environment in
    /// reach.
    fn call_block(&mut self, block: &Value) -> Result<Value, error::RuntimeError> {
        // What ran before the first hook or test was the file's loading.
        tree_log::mark_thread_running();
        let rebound = rebind_closure(block, &self.interpreter.environment);
        let span = span::Span::new(0, 0, 1, 1);
        let Some(vm) = self.vm.as_mut() else {
            return self.interpreter.call_value(rebound, Vec::new(), span);
        };
        let result = vm.call_value_direct(rebound, &[], span);
        vm.reset();
        if let Err(error::RuntimeError::EngineFallback(..)) = &result {
            interpreter::builtins::test_progress::record_vm_refusal();
        }
        result
    }
}

/// Whether a suite holds a test, whatever `--filter` lets through.
fn suite_declares_a_test(suite: &interpreter::builtins::test_dsl::TestSuite) -> bool {
    !suite.tests.is_empty() || suite.nested_suites.iter().any(suite_declares_a_test)
}

/// Whether `--filter` and `--only` let a test through: `description` is the
/// space-joined names `--filter` searches, `suites` the names around the test.
fn test_selected(description: &str, suites: &[String], name: &str) -> bool {
    use crate::interpreter::builtins::test_progress;
    if !test_progress::matches_name_filter(description) {
        return false;
    }
    let mut path: Vec<&str> = suites.iter().map(String::as_str).collect();
    path.push(name);
    test_progress::matches_only(&path)
}

/// How many tests a suite holds, nested suites included, among those
/// `--filter` and `--only` let through. `outer` names the suites around it.
fn count_selected_tests(
    suite: &interpreter::builtins::test_dsl::TestSuite,
    prefix: &str,
    outer: &[String],
) -> usize {
    let suite_path = format!("{} {}", prefix, suite.name).trim().to_string();
    let mut suites = outer.to_vec();
    suites.push(suite.name.clone());
    let own = suite
        .tests
        .iter()
        .filter(|test| {
            test_selected(
                &format!("{} {}", suite_path, test.name),
                &suites,
                &test.name,
            )
        })
        .count();
    own + suite
        .nested_suites
        .iter()
        .map(|nested| count_selected_tests(nested, &suite_path, &suites))
        .sum::<usize>()
}

/// Run suites, each test wrapped in the `before_each` hooks of every enclosing
/// suite (outermost first) and the `after_each` hooks (innermost first).
///
/// A hook that raises fails the test it wraps — before this, every hook error
/// was discarded, so a broken `before_each` left tests running against no
/// setup and passing anyway. `skip()`/`pending()` in a `before_each` marks the
/// test not run, which is how a suite skips itself when a service is missing.
fn execute_test_suites_in(
    runner: &mut SpecRunner,
    suites: &[interpreter::builtins::test_dsl::TestSuite],
    prefix: &str,
    outer_before_each: &[Value],
    outer_after_each: &[Value],
    outer_trail: &ReportTrail,
) -> Result<(i64, Vec<String>), error::RuntimeError> {
    use crate::interpreter::builtins::test_report::{self, TestStatus};
    use crate::interpreter::builtins::{assertions, request_helpers, test_dsl, test_progress};
    let mut failed_count = 0i64;
    let mut failed_tests = Vec::new();

    for suite in suites {
        if test_progress::fail_fast_tripped() {
            break;
        }
        let suite_path = format!("{} {}", prefix, suite.name).trim().to_string();
        if count_selected_tests(suite, prefix, &outer_trail.suites) == 0 {
            continue;
        }
        let stubs_outside_suite = crate::interpreter::builtins::mock::snapshot_stubs();
        let trail = outer_trail.entering(suite);

        if let Some(before_all) = &suite.before_all {
            test_dsl::clear_not_run();
            if let Err(error) = runner.call_block(before_all) {
                let skipped = count_selected_tests(suite, prefix, &outer_trail.suites);
                if let Some(reason) = test_dsl::take_not_run() {
                    test_progress::record_not_run(&reason, skipped);
                } else {
                    test_progress::record_test(false);
                    failed_count += 1;
                    report_suite_failure(runner, &trail, "before_all", &error.to_string());
                    failed_tests.push(format!(
                        "{} (before_all, {} test(s) not run): {}",
                        suite_path, skipped, error
                    ));
                }
                crate::interpreter::builtins::mock::restore_stubs(stubs_outside_suite);
                continue;
            }
        }
        // Stubs from `before_all` belong to the whole suite (nested ones included).
        let suite_stubs = crate::interpreter::builtins::mock::snapshot_stubs();

        let mut before_each: Vec<Value> = outer_before_each.to_vec();
        before_each.extend(suite.before_each.iter().cloned());
        let mut after_each: Vec<Value> = suite.after_each.iter().cloned().collect();
        after_each.extend(outer_after_each.iter().cloned());

        for test in &suite.tests {
            if test_progress::fail_fast_tripped()
                || !test_selected(
                    &format!("{} {}", suite_path, test.name),
                    &trail.suites,
                    &test.name,
                )
            {
                continue;
            }
            crate::interpreter::builtins::datetime::helpers::unfreeze_datetime();
            // The browser outlives a single test on purpose — relaunching one
            // per test would dominate the runtime — so the errors it collected
            // must be cleared, or the first failing page fails every test after
            // it. Setting the suite's viewport first means the reset restores
            // that rather than whatever the previous test resized to.
            crate::interpreter::builtins::browser::set_active_viewport(suite.viewport);
            crate::interpreter::builtins::browser::reset_browser_state();

            let assertions_before = assertions::assertion_count();
            let started = std::time::Instant::now();
            test_report::begin_test();
            crate::interpreter::builtins::test_edges::begin_test();
            test_report::live_test_start(&trail.suites, &test.name);
            // The body's error as the console prints it, and as the report
            // shows it: without its source position.
            let mut plain_failure: Option<(String, String)> = None;
            let mut failure: Option<String> = None;
            let mut not_run: Option<String> = None;

            test_dsl::clear_not_run();
            test_dsl::clear_open_expectations();
            request_helpers::start_test_requests();
            for hook in &before_each {
                if let Err(error) = runner.call_block(hook) {
                    not_run = test_dsl::take_not_run();
                    if not_run.is_none() {
                        failure = Some(format!("before_each: {}", error));
                    }
                    break;
                }
            }

            if failure.is_none() && not_run.is_none() {
                // Rebound to the interpreter's environment so top-level `def`
                // functions (e.g. register_test_user) are reachable.
                test_dsl::clear_not_run();
                let result = runner.call_block(&test.body);
                // `pending()` / `skip()` unwind the body with an error, but the
                // test is not a failure: it is counted apart and the file passes.
                not_run = test_dsl::take_not_run();
                if let (None, Err(error)) = (&not_run, result) {
                    plain_failure = Some((error.to_string(), test_report::error_text(&error)));
                    failure = Some(note_test_failure_frame(&test.name, error));
                }
            }

            // A stub set by the test or `before_each` is scoped to the test.
            crate::interpreter::builtins::mock::restore_stubs(suite_stubs.clone());

            // Teardown runs whatever happened above: it is what cleans up.
            for hook in after_each.iter() {
                if let Err(error) = runner.call_block(hook) {
                    let hook_skipped = test_dsl::take_not_run().is_some();
                    if failure.is_none() && not_run.is_none() && !hook_skipped {
                        failure = Some(format!("after_each: {}", error));
                    }
                }
            }

            // Nothing the next test does may join it.
            if crate::interpreter::builtins::model::crud::roll_back_unfinished()
                && failure.is_none()
                && not_run.is_none()
            {
                failure = Some(
                    "left a transaction open (rolled back): end a Model.transaction() handle \
with commit or rollback"
                        .to_string(),
                );
            }

            if let Some(reason) = not_run {
                test_progress::record_not_run(&reason, 1);
                report_test(
                    runner,
                    &trail,
                    test,
                    TestStatus::NotRun(reason),
                    None,
                    started,
                );
                continue;
            }
            if let Some((value, count)) = test_dsl::take_open_expectation() {
                if failure.is_none() && test_progress::strict() {
                    let others = match count {
                        1 => String::new(),
                        n => format!(" ({} like it)", n),
                    };
                    failure = Some(format!(
                        "expect({value}) has no matcher after it, so it checks nothing{others} \
(--strict): add one, such as .to_equal(...)"
                    ));
                }
            }
            if failure.is_none() && assertions::assertion_count() == assertions_before {
                test_progress::record_empty_test();
                if test_progress::require_assertions() {
                    failure = Some(
                        "made no assertions (--require-assertions): assert something, or call \
skip(\"why\") / pending(\"why\")"
                            .to_string(),
                    );
                }
            }
            if test_progress::has_known_failures() {
                let description = format!("{} {}", suite_path, test.name);
                let listed = test_progress::is_known_failure(&runner.file, &description);
                match (&mut failure, listed) {
                    (Some(text), true) => {
                        test_progress::record_not_run("known failure (--known-failures)", 1);
                        request_helpers::take_server_errors();
                        report_test(
                            runner,
                            &trail,
                            test,
                            TestStatus::NotRun("known failure (--known-failures)".to_string()),
                            Some(text.as_str()),
                            started,
                        );
                        continue;
                    }
                    (None, true) => {
                        failure = Some(
                            "listed in --known-failures, but it passes: remove the line"
                                .to_string(),
                        );
                    }
                    (Some(text), false) => {
                        let file = std::env::current_dir()
                            .ok()
                            .and_then(|dir| runner.file.strip_prefix(dir).ok())
                            .unwrap_or(&runner.file)
                            .display();
                        text.push_str(&format!("\n  as a known failure: {file} :: {description}"));
                    }
                    (None, false) => {}
                }
            }
            // The only place individual `test(...)` blocks are counted. The
            // runner's own tally is per file, so without this the suite could
            // report how many files ran and how many assertions fired, but
            // never how many tests.
            test_progress::record_test(failure.is_none());
            let server_errors = request_helpers::take_server_errors();
            if failure.is_none() {
                report_test(runner, &trail, test, TestStatus::Passed, None, started);
            }
            if let Some(mut failure) = failure {
                // Which sentence of the test it failed in, when it is written
                // in `step`s. Nothing is added to a test without them.
                if let Some(step) = test_report::failed_step() {
                    failure = format!("in step \"{step}\": {failure}");
                }
                failed_count += 1;
                // What the application raised while this test ran: the test
                // fails on a status or a missing element, and the reason is in
                // another process's log.
                for error in &server_errors {
                    if !failure.contains(error.as_str()) {
                        failure.push_str("\n  the application answered 500: ");
                        failure.push_str(&error.replace('\n', "\n    "));
                    }
                }
                let reported = match &plain_failure {
                    Some((raw, plain)) => failure.replacen(raw.as_str(), plain, 1),
                    None => failure.clone(),
                };
                report_test(
                    runner,
                    &trail,
                    test,
                    TestStatus::Failed,
                    Some(&reported),
                    started,
                );
                failed_tests.push(format!("{}: {}", test.name, failure));
            }
        }

        let (nested_failed, mut nested_errors) = execute_test_suites_in(
            runner,
            &suite.nested_suites,
            &suite_path,
            &before_each,
            &after_each,
            &trail,
        )?;
        failed_count += nested_failed;
        failed_tests.append(&mut nested_errors);

        if let Some(after_all) = &suite.after_all {
            test_dsl::clear_not_run();
            if let Err(error) = runner.call_block(after_all) {
                if test_dsl::take_not_run().is_none() {
                    test_progress::record_test(false);
                    failed_count += 1;
                    report_suite_failure(runner, &trail, "after_all", &error.to_string());
                    failed_tests.push(format!("{} (after_all): {}", suite_path, error));
                }
            }
        }
        crate::interpreter::builtins::mock::restore_stubs(stubs_outside_suite);
    }
    Ok((failed_count, failed_tests))
}

/// Rebind a test function's closure to use the interpreter's environment,
/// so that top-level definitions (def, let) are accessible inside tests.
fn rebind_closure(
    value: &interpreter::value::Value,
    env: &std::rc::Rc<std::cell::RefCell<interpreter::environment::Environment>>,
) -> interpreter::value::Value {
    use interpreter::value::{Function, Value};
    match value {
        Value::Function(func) => {
            let mut new_func = Function {
                name: func.name.clone(),
                params: func.params.clone(),
                body: func.body.clone(),
                closure: env.clone(),
                is_method: func.is_method,
                span: func.span,
                source_path: func.source_path.clone(),
                defining_superclass: func.defining_superclass.clone(),
                return_type: func.return_type.clone(),
                cached_env: std::cell::RefCell::new(None),
                jit_cache: std::cell::RefCell::new(None),
                jit_closure: std::cell::RefCell::new(None),
                binds_this: false,
                kernel: None,
                defined_at: func.defined_at,
            };
            new_func.closure = env.clone();
            Value::Function(std::rc::Rc::new(new_func))
        }
        other => other.clone(),
    }
}

/// Check if a program has any import statements.
/// The directory a script's relative imports resolve from. `Path::parent`
/// of a bare file name is `""`, not `.`, and resolving against `""` found
/// nothing: `soli tool.sl` failed on `import "./lib/math.sl"` that
/// `soli ./tool.sl` loaded.
pub(crate) fn import_base_dir(path: &std::path::Path) -> &std::path::Path {
    path.parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or(std::path::Path::new("."))
}

pub(crate) fn has_imports(program: &ast::Program) -> bool {
    program
        .statements
        .iter()
        .any(|stmt| matches!(stmt.kind, ast::StmtKind::Import(_)))
}

/// Parse source code into an AST without executing.
pub fn parse(source: &str) -> Result<ast::Program, SolilangError> {
    let tokens = lexer::Scanner::new(source).scan_tokens()?;
    let program = parser::Parser::new(tokens).parse()?;
    Ok(program)
}

/// Lint source code and return diagnostics.
pub fn lint(source: &str) -> Result<Vec<lint::LintDiagnostic>, SolilangError> {
    let tokens = lexer::Scanner::new(source).scan_tokens()?;
    let program = parser::Parser::new(tokens).parse()?;
    Ok(lint::Linter::new(source).lint(&program))
}

/// Lint source with the file path available to path-sensitive rules.
///
/// `.slv` templates are pre-processed: only the embedded `<% %>` / `<%= %>`
/// code is extracted (HTML stripped, line numbers preserved) before lexing, so
/// the linter runs rules on the Soli code without tripping over markup.
/// `style/empty-block` is dropped for templates because control-flow bodies
/// that contain only HTML legitimately have no Soli statements.
pub fn lint_file(source: &str, path: &str) -> Result<Vec<lint::LintDiagnostic>, SolilangError> {
    lint_file_with_names(source, path, None)
}

/// [`lint_file`], with the names the file's auto-loaded neighbours declare
/// already known (`Some`): the linter takes them as in scope instead of
/// re-parsing every file under `app/` — what the language server does on each
/// keystroke. `None` walks the disk, as `lint_file` does.
pub fn lint_file_with_names(
    source: &str,
    path: &str,
    known_names: Option<&std::collections::HashSet<String>>,
) -> Result<Vec<lint::LintDiagnostic>, SolilangError> {
    let linter = |code: &str| {
        let linter = lint::Linter::new(code).with_file_path(path);
        match known_names {
            Some(names) => linter.with_known_names(names.clone()),
            None => linter,
        }
    };
    if !path.ends_with(".slv") {
        let tokens = lexer::Scanner::new(source).scan_tokens()?;
        let program = parser::Parser::new(tokens).parse()?;
        return Ok(linter(source).lint(&program));
    }

    // Template: extract only the embedded code. A genuine malformed-template
    // problem (e.g. an unclosed `<% %>` tag) is surfaced as a Template error.
    let code = template::parser::extract_lintable_code(source).map_err(SolilangError::Template)?;

    // The extracted code can still trip the core parser on constructs the
    // template engine itself parses differently — e.g. `if (a || b) && c`, a
    // known core-parser quirk where `(…)` is taken as the whole condition.
    // Such templates are valid and render fine, so don't turn that into a
    // user-facing parse error: skip linting the file instead.
    let Ok(tokens) = lexer::Scanner::new(&code).scan_tokens() else {
        return Ok(Vec::new());
    };
    let Ok(program) = parser::Parser::new(tokens).parse() else {
        return Ok(Vec::new());
    };

    let mut diagnostics = linter(&code).lint(&program);
    // HTML-only control-flow bodies (`<% if x %>…markup…<% end %>`) extract to
    // empty blocks; that isn't a real empty block in the template.
    diagnostics.retain(|d| d.rule != "style/empty-block");

    // `<%= %>` already HTML-escapes its output, so wrapping the expression in
    // an escape helper escapes twice and the page shows literal `&#x27;` /
    // `&amp;` for any value with a special character.
    if let Ok(redundant) = template::parser::redundant_escape_helpers(source) {
        for (line, helper) in redundant {
            diagnostics.push(lint::LintDiagnostic {
                rule: "idiom/redundant-template-escape",
                message: format!(
                    "`<%= {helper}(...) %>` escapes twice — `<%= %>` already HTML-escapes its \
                     output; write the expression bare, or use `<%- %>` for pre-escaped HTML"
                ),
                span: span::Span::new(0, 0, line, 1),
                severity: lint::Severity::Warning,
            });
        }
    }
    Ok(diagnostics)
}

/// Type check a program without executing.
pub fn type_check(source: &str) -> Result<(), Vec<error::TypeError>> {
    install_runtime_hooks();
    let tokens = lexer::Scanner::new(source)
        .scan_tokens()
        .map_err(|_| Vec::new())?;
    let program = parser::Parser::new(tokens)
        .parse()
        .map_err(|_| Vec::new())?;

    let mut checker = types::TypeChecker::new();
    checker.check(&program)
}

#[cfg(test)]
mod suite_extraction_tests {
    use super::*;

    fn suites(source: &str) -> Vec<interpreter::builtins::test_dsl::TestSuite> {
        let tokens = lexer::Scanner::new(source)
            .scan_tokens()
            .expect("the spec must tokenize");
        let program = parser::Parser::new(tokens)
            .parse()
            .expect("the spec must parse");
        extract_test_definitions(&program).expect("the spec must declare cleanly")
    }

    /// The declaration problems a spec file is refused with.
    fn problems(source: &str) -> Vec<String> {
        let tokens = lexer::Scanner::new(source)
            .scan_tokens()
            .expect("the spec must tokenize");
        let program = parser::Parser::new(tokens)
            .parse()
            .expect("the spec must parse");
        match extract_test_definitions(&program) {
            Ok(_) => Vec::new(),
            Err(problems) => problems,
        }
    }

    #[test]
    fn a_describe_under_an_if_is_refused_not_dropped() {
        let found = problems(
            "available = false\nif available\n  describe(\"needs a db\") do\n    test(\"x\") do\n      assert(true)\n    end\n  end\nend\n",
        );
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(
            found[0].starts_with("line 3: `describe` inside an `if`"),
            "{found:?}"
        );
        assert!(
            describe_declaration_problems(&found).contains("requires_solidb()"),
            "{found:?}"
        );
    }

    #[test]
    fn a_test_outside_any_describe_is_refused() {
        let found = problems("test(\"loose\") do\n  assert(true)\nend\n");
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].contains("outside a `describe`"), "{found:?}");
    }

    #[test]
    fn a_statement_in_a_describe_body_is_refused() {
        // `url` would never be assigned: the body is walked, not run.
        let found = problems(
            "describe(\"api\") do\n  url = \"http://localhost\"\n  test(\"x\") do\n    assert(true)\n  end\nend\n",
        );
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(
            found[0].starts_with("line 2: a `describe` body"),
            "{found:?}"
        );
    }

    #[test]
    fn a_computed_test_name_is_refused() {
        let found = problems(
            "describe(\"names\") do\n  test(\"case #{1}\") do\n    assert(true)\n  end\nend\n",
        );
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].contains("string literal name"), "{found:?}");
    }

    #[test]
    fn a_second_before_each_in_one_suite_is_refused() {
        let found = problems(
            "describe(\"hooks\") do\n  before_each() do\n    x = 1\n  end\n  before_each() do\n    x = 2\n  end\nend\n",
        );
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(
            found[0].starts_with("line 5: a second `before_each`"),
            "{found:?}"
        );
    }

    #[test]
    fn a_suite_declares_its_viewport_by_preset() {
        let extracted = suites(
            r#"describe("Checkout", fn() {
                 viewport("mobile")
                 test("shows the menu", fn() { assert(true) })
               })"#,
        );
        let viewport = extracted[0].viewport.expect("the declaration must stick");
        assert_eq!(viewport.width, 390);
        assert!(viewport.mobile);
    }

    #[test]
    fn a_suite_can_declare_an_explicit_size_and_options() {
        let extracted = suites(
            r#"describe("Kiosk", fn() {
                 viewport(1024, 768, {"scale": 2, "mobile": true})
                 test("fits", fn() { assert(true) })
               })"#,
        );
        let viewport = extracted[0].viewport.expect("the declaration must stick");
        assert_eq!((viewport.width, viewport.height), (1024, 768));
        assert_eq!(viewport.scale, 2.0);
        assert!(viewport.mobile);
    }

    #[test]
    fn a_nested_suite_inherits_unless_it_says_otherwise() {
        let extracted = suites(
            r#"describe("Dashboard", fn() {
                 context("on a desktop", fn() {
                   viewport("wide")
                   test("shows the sidebar", fn() { assert(true) })
                 })
                 context("on a phone", fn() {
                   context("deeply", fn() {
                     test("still a phone", fn() { assert(true) })
                   })
                   test("hides the sidebar", fn() { assert(true) })
                 })
                 // Declared *below* the nested suites on purpose: reading order
                 // must not decide what a nested suite inherits.
                 viewport("mobile")
               })"#,
        );
        let outer = &extracted[0];
        assert_eq!(outer.viewport.map(|v| v.width), Some(390));

        let desktop = &outer.nested_suites[0];
        assert_eq!(desktop.viewport.map(|v| v.width), Some(1920));

        let phone = &outer.nested_suites[1];
        assert_eq!(phone.viewport.map(|v| v.width), Some(390));
        assert_eq!(phone.nested_suites[0].viewport.map(|v| v.width), Some(390));
    }

    #[test]
    fn a_suite_without_a_declaration_has_no_viewport_of_its_own() {
        let extracted = suites(
            r#"describe("Api", fn() {
                 test("answers", fn() { assert(true) })
               })"#,
        );
        assert!(extracted[0].viewport.is_none());
    }

    #[test]
    fn a_declaration_that_cannot_be_read_statically_is_not_half_applied() {
        // Nothing evaluates a `describe` body, so a computed size has no value
        // to read; falling back to a guessed one would be worse than the
        // default.
        let extracted = suites(
            r#"describe("Computed", fn() {
                 viewport(chosen_width, 800)
                 test("runs", fn() { assert(true) })
               })"#,
        );
        assert!(extracted[0].viewport.is_none());
    }
}

#[cfg(test)]
mod dynamic_finder_vm_tests {
    use super::*;
    use crate::interpreter::value::Value;

    fn program(source: &str) -> ast::Program {
        let tokens = lexer::Scanner::new(source)
            .scan_tokens()
            .expect("the snippet must lex");
        parser::Parser::new(tokens)
            .parse()
            .expect("the snippet must parse")
    }

    /// Run `source` on a VM seeded with the builtins, the way a script runs
    /// under `--vm`. `Vm` has no `Debug`, so a failure is taken with `match`
    /// rather than `expect_err`.
    fn run_vm(source: &str) -> Result<vm::Vm, error::RuntimeError> {
        let program = program(source);
        let module = vm::Compiler::compile(&program).expect("the snippet must compile");
        let interp = interpreter::Interpreter::new();
        let mut vm = vm::Vm::new();
        for (name, value) in interp.environment.borrow().get_all_bindings() {
            vm.globals.insert(name, value);
        }
        vm.execute(&module.main)?;
        Ok(vm)
    }

    fn run_vm_err(source: &str) -> error::RuntimeError {
        match run_vm(source) {
            Err(err) => err,
            Ok(_) => panic!("expected an error, got a value"),
        }
    }

    /// The tree-walker handoffs a VM run made: interpreters seeded with a
    /// copy of the globals, and class-member reads answered by the
    /// tree-walker's `class_member_access`.
    fn handoffs() -> (usize, usize) {
        (
            interpreter::executor::VM_FRAGMENTS_BUILT.with(|c| c.get()),
            vm::vm_classes::CLASS_MEMBER_HANDOFFS.with(|c| c.get()),
        )
    }

    /// C571: `Post.new()`, `Post.new(attrs)`, a bare `Post.new` and the
    /// universal members of a class value (`klass.nil?`, `Post.class`) are
    /// answered on the VM, as `class_member_access` answers them, without a
    /// tree-walker seeded with every global (~35 µs a call).
    #[test]
    fn model_new_and_class_universal_members_stay_on_the_vm() {
        let before = handoffs();
        let vm = run_vm(
            r#"
class VmNewProbe < Model
  views: Int = 3
end
class VmNewPlain
end
empty = VmNewProbe.new()
filled = VmNewProbe.new({"title": "x", "_secret": 1})
from_nil = VmNewProbe.new(nil)
bare = VmNewProbe.new
klass = VmNewProbe
is_nil = klass.nil?
is_blank = VmNewProbe.blank?
is_present = VmNewProbe.present?
kind = VmNewProbe.class
plain_nil = VmNewPlain.nil?
title = filled.title
secret = filled._secret
views = empty.views
nil_views = from_nil.views
"#,
        )
        .expect("model construction must run on the VM");
        assert_eq!(handoffs(), before, "no tree-walker was asked");
        let global = |name: &str| vm.globals.get(name).cloned();
        assert_eq!(global("title"), Some(Value::str("x")));
        assert_eq!(global("secret"), Some(Value::Null), "`_` keys are skipped");
        assert_eq!(
            global("views"),
            Some(Value::Int(3)),
            "literal defaults apply"
        );
        assert_eq!(global("nil_views"), Some(Value::Int(3)));
        assert_eq!(global("is_nil"), Some(Value::Bool(false)));
        assert_eq!(global("is_blank"), Some(Value::Bool(false)));
        assert_eq!(global("is_present"), Some(Value::Bool(true)));
        assert_eq!(global("plain_nil"), Some(Value::Bool(false)));
        assert_eq!(global("kind"), Some(Value::str("class")));
        assert!(matches!(global("empty"), Some(Value::Instance(_))));
        // #655: a bare `new` constructs, as `new()` does.
        assert!(
            matches!(global("bare"), Some(Value::Instance(_))),
            "a bare `new` builds an instance, got {:?}",
            global("bare")
        );
    }

    /// The attribute form's argument errors are the tree-walker's.
    #[test]
    fn model_new_rejects_what_the_attribute_form_rejects() {
        let source = "class VmNewBad < Model\nend\n";
        let not_a_hash = run_vm_err(&format!("{source}VmNewBad.new(5)\n"));
        assert!(
            not_a_hash
                .to_string()
                .contains("new() expects a Hash of attributes, got int"),
            "{not_a_hash}"
        );
        let two = run_vm_err(&format!("{source}VmNewBad.new({{}}, {{}})\n"));
        assert!(
            two.to_string()
                .contains("new() expects 0 or 1 arguments, got 2"),
            "{two}"
        );
    }

    /// A model's own static `new`, and a scope or static field of that
    /// name, still win over the attribute form.
    #[test]
    fn a_declared_new_on_a_model_wins_over_the_attribute_form() {
        let vm = run_vm(
            r#"
class VmNewOwn < Model
  static def new(x)
    "own #{x}"
  end
end
got = VmNewOwn.new(1)
"#,
        )
        .expect("a static `new` runs on the VM");
        assert_eq!(vm.globals.get("got"), Some(&Value::str("own 1")));
    }

    /// An unknown class member still reaches `class_member_access` — and
    /// its "no such property" — without a copy of the globals.
    #[test]
    fn an_unknown_class_member_asks_the_tree_walker_without_the_globals() {
        let before = handoffs();
        let err = run_vm_err("class VmNewUnknown\nend\nVmNewUnknown.zzz\n");
        let after = handoffs();
        assert_eq!(after.0, before.0, "no interpreter seeded with the globals");
        assert_eq!(after.1, before.1 + 1, "the tree-walker answered");
        assert!(err.to_string().contains("zzz"), "{err}");
    }

    /// An uploader method (`<field>_url`) calls the app's helper from the
    /// VM's globals, with the tree-walker's arguments and arity rule, and
    /// builds no interpreter seeded with the globals (~40 µs a call).
    #[test]
    fn an_uploader_method_calls_its_helper_on_the_vm() {
        let before = handoffs();
        let vm = run_vm(
            r#"
class VmUploadProbe < Model
end
VmUploadProbe.has_one_attached("pic")
def upload_url(record, field, blob_id)
  "url:#{field}:#{blob_id}"
end
record = VmUploadProbe.new()
plain = record.pic_url()
with_id = record.pic_url("b1")
too_many = record.pic_url(1, 2) rescue "refused"
"#,
        )
        .expect("an uploader method runs on the VM");
        assert_eq!(
            handoffs().0,
            before.0,
            "no interpreter seeded with the globals"
        );
        let global = |name: &str| vm.globals.get(name).cloned();
        assert_eq!(global("plain"), Some(Value::str("url:pic:null")));
        assert_eq!(global("with_id"), Some(Value::str("url:pic:b1")));
        assert_eq!(global("too_many"), Some(Value::str("refused")));
    }

    #[test]
    fn a_dynamic_finder_does_not_choose_the_tree_walker() {
        let finder = program("class User < Model\nend\nUser.find_by_email(\"a@b.c\")\n");
        assert_eq!(tree_walker_reason(&finder), None);
        // `find_by_sql` shares the prefix and is a real static. It stays too.
        let sql = program("class User < Model\nend\nUser.find_by_sql(\"SELECT 1\")\n");
        assert_eq!(tree_walker_reason(&sql), None);
    }

    /// What the VM used to refuse runs there: reflection, batches,
    /// `method_missing`, a lambda read bare.
    #[test]
    fn reflection_and_batches_stay_on_the_vm() {
        let interp = script_interpreter();
        for source in [
            "class User < Model\nend\nUser.find_each(fn(row) { row })\n",
            "User.send(\"find\")\n",
            "class G\n  def hello\n    1\n  end\nend\nG.new().send(\"hello\")\n",
            "class M\n  def method_missing(name, args)\n    name\n  end\nend\n",
            "print(String.methods)\n",
            "f = fn() { 1 }\ng = f\n",
        ] {
            let program = program(source);
            assert_eq!(tree_walker_reason(&program), None, "{source}");
            assert_eq!(script_bare_call_reason(&program, &interp), None, "{source}");
        }
    }

    #[test]
    fn auto_selection_keeps_on_the_vm_what_the_vm_runs() {
        let interp = script_interpreter();
        // `clock` and other zero-argument builtins read bare run natively on
        // the VM via `Op::AutoInvoke`.
        let clock = program("start = clock\nacc = 0\nprint(clock - start)\n");
        assert_eq!(tree_walker_reason(&clock), None);
        assert_eq!(script_bare_call_reason(&clock, &interp), None);
        let session = program("x = session_id\nprint(x)\n");
        assert_eq!(script_bare_call_reason(&session, &interp), None);
    }

    /// `subscribe` with a block now runs natively on the VM (both direct
    /// `publish` and post-commit dispatch), so scripts using it stay on the VM.
    #[test]
    fn subscribe_runs_natively_on_the_vm() {
        for source in [
            "def describe(subscribe)\n  subscribe\nend\nsubscribe(\"OrderPaid\") do |e|\n  print(e)\nend\n",
            "subscribe(\"OrderPaid\") do |e|\n  print(e)\nend\n",
        ] {
            assert_eq!(tree_walker_reason(&program(source)), None, "{source}");
        }
        crate::interpreter::events::clear_subscribers();
        let vm = run_vm(
            r#"
class DomainEvent
end
class OrderPaid < DomainEvent
  order_id: String
end
seen = []
count = 0
subscribe(OrderPaid) do |e|
  seen.push(e.order_id)
  count = count + 1
end
publish(OrderPaid.new(order_id: "ord-42"))
result = seen[0]
"#,
        )
        .expect("subscribe with block runs on the VM");
        crate::interpreter::events::clear_subscribers();
        assert_eq!(vm.globals.get("result"), Some(&Value::str("ord-42")));
        assert_eq!(vm.globals.get("count"), Some(&Value::Int(1)));
    }

    /// `Klass.send(...)` is the call it names, defaults and thrown values
    /// included, and a class with a static `send` of its own calls it.
    #[test]
    fn class_send_runs_on_the_vm() {
        let vm = run_vm(
            r#"
class K
  static def make(n = 5)
    n * 2
  end
  static def boom()
    throw {"code": 7}
  end
end
class Mailer
  static def send(to)
    "mail to #{to}"
  end
end
k = K
a = K.send("make")
b = k.send("make", 4)
m = Mailer.send("bob")
code = 0
try
  K.send("boom")
catch e
  code = e["code"]
end
"#,
        )
        .expect("class send runs on the VM");
        let global = |name: &str| vm.globals.get(name).cloned();
        assert_eq!(global("a"), Some(Value::Int(10)));
        assert_eq!(global("b"), Some(Value::Int(8)));
        assert_eq!(global("m"), Some(Value::str("mail to bob")));
        assert_eq!(global("code"), Some(Value::Int(7)));
        let missing = run_vm_err("class K2\nend\nK2.send(\"nope\")\n");
        assert!(missing.to_string().contains("nope"), "{missing}");
    }

    #[test]
    fn a_dynamic_finder_resolves_on_the_vm() {
        let vm = run_vm(
            r#"
class VmFinderProbe < Model
end
one = VmFinderProbe.find_by_email
two = VmFinderProbe.find_by_email_and_active
n = 0
for i in [1, 2, 3]
  n = n + i
end
"#,
        )
        .expect("resolving a finder must not leave the VM");
        match vm.globals.get("one") {
            Some(Value::NativeFunction(native)) => {
                assert_eq!(native.name, "find_by_email");
                assert_eq!(native.arity, Some(1));
            }
            other => panic!("expected the finder, got {other:?}"),
        }
        match vm.globals.get("two") {
            Some(Value::NativeFunction(native)) => assert_eq!(native.arity, Some(2)),
            other => panic!("expected the two-field finder, got {other:?}"),
        }
        assert_eq!(vm.globals.get("n"), Some(&Value::Int(6)));
    }

    #[test]
    fn a_static_of_the_same_name_wins_over_the_finder() {
        let vm = run_vm(
            r#"
class VmFinderOwn < Model
  static def find_by_email(email)
    "static"
  end
end
got = VmFinderOwn.find_by_email("a@b.c")
"#,
        )
        .expect("a static finder stays on the VM");
        assert_eq!(vm.globals.get("got"), Some(&Value::str("static")));
    }

    #[test]
    fn method_missing_does_not_swallow_a_dynamic_finder() {
        let vm = run_vm(
            r#"
class VmFinderMiss < Model
  static def method_missing(name, args)
    "missing"
  end
end
finder = VmFinderMiss.find_by_email
other = VmFinderMiss.not_a_finder()
blank = VmFinderMiss.find_by_()
"#,
        )
        .expect("the finder resolves before method_missing");
        assert!(
            matches!(vm.globals.get("finder"), Some(Value::NativeFunction(_))),
            "find_by_email must be the finder, got {:?}",
            vm.globals.get("finder")
        );
        assert_eq!(vm.globals.get("other"), Some(&Value::str("missing")));
        assert_eq!(vm.globals.get("blank"), Some(&Value::str("missing")));
    }

    #[test]
    fn a_bad_dynamic_finder_call_is_an_error_not_a_demotion() {
        let err = run_vm_err("class VmFinderArity < Model\nend\nVmFinderArity.find_by_email()\n");
        assert!(!err.is_engine_fallback(), "{err}");

        let err =
            run_vm_err("class VmFinderField < Model\nend\nVmFinderField.find_by_1email(\"a\")\n");
        assert!(!err.is_engine_fallback(), "{err}");
        let message = err.to_string();
        assert!(message.contains("field name"), "{message}");
    }

    #[test]
    fn find_by_sql_runs_on_the_vm() {
        let err = run_vm_err("class VmFinderSql < Model\nend\nVmFinderSql.find_by_sql(1)\n");
        assert!(!err.is_engine_fallback(), "{err}");
    }
}

#[cfg(test)]
mod spec_file_release_tests {
    use super::*;

    /// An interpreter that ran `source`, and a weak handle on its globals.
    fn ran(
        source: &str,
    ) -> Result<
        (
            interpreter::Interpreter,
            std::rc::Weak<std::cell::RefCell<interpreter::Environment>>,
        ),
        SolilangError,
    > {
        let mut interp = interpreter::Interpreter::new();
        let program = parser::Parser::new(lexer::Scanner::new(source).scan_tokens()?).parse()?;
        interp.interpret(&program)?;
        let globals = std::rc::Rc::downgrade(interp.global_env());
        Ok((interp, globals))
    }

    const APP_CLASS: &str = "class Ledger\n  def total(x)\n    x + 1\n  end\nend\n";

    /// Why the runner releases a spec file's globals: a class's methods close
    /// over the global scope that binds the class, so dropping the
    /// interpreter alone frees nothing.
    #[test]
    fn a_dropped_interpreter_keeps_its_globals_alive() -> Result<(), SolilangError> {
        let (interp, globals) = ran(APP_CLASS)?;
        drop(interp);
        let leaked = globals.upgrade();
        assert!(leaked.is_some(), "the global scope was freed on its own");
        // Free it here, or this test leaks what it shows.
        if let Some(env) = leaked {
            interpreter::environment::release_bindings(&env);
        }
        Ok(())
    }

    #[test]
    fn released_globals_are_freed_with_the_interpreter() -> Result<(), SolilangError> {
        let (interp, globals) = ran(APP_CLASS)?;
        assert!(interpreter::environment::release_bindings(
            interp.global_env()
        ));
        drop(interp);
        assert!(globals.upgrade().is_none(), "the global scope leaked");
        Ok(())
    }

    const BOUNDED_CONTEXT: &str =
        "module Billing\n  class Invoice\n    def total(x)\n      x + 1\n    end\n  end\nend\n";

    /// A weak handle on the class bound to `name` in `interp`'s globals.
    fn class_named(
        interp: &interpreter::Interpreter,
        name: &str,
    ) -> Option<std::rc::Weak<interpreter::value::Class>> {
        match interp.global_env().borrow().get(name) {
            Some(interpreter::value::Value::Class(class)) => Some(std::rc::Rc::downgrade(&class)),
            _ => None,
        }
    }

    /// The scope a class nested in a module is declared in binds the module,
    /// whose nested classes close over that scope: a cycle that emptying the
    /// global scope does not reach.
    #[test]
    fn a_module_outlives_its_emptied_global_scope() -> Result<(), SolilangError> {
        let (interp, _) = ran(BOUNDED_CONTEXT)?;
        let module = class_named(&interp, "Billing");
        assert!(module.is_some(), "Billing is not a class");
        interpreter::environment::release_bindings(interp.global_env());
        drop(interp);
        let leaked = module.and_then(|weak| weak.upgrade());
        assert!(leaked.is_some(), "the module was freed on its own");
        // Free it here, or this test leaks what it shows.
        if let Some(module) = leaked {
            for nested in module.nested_classes.borrow().values() {
                for method in nested.methods.borrow().values() {
                    interpreter::environment::release_bindings(&method.closure);
                }
            }
        }
        Ok(())
    }

    #[test]
    fn a_released_global_scope_frees_its_modules() -> Result<(), SolilangError> {
        let (interp, globals) = ran(BOUNDED_CONTEXT)?;
        let module = class_named(&interp, "Billing");
        assert!(interpreter::environment::release_global_scope(
            interp.global_env()
        ));
        drop(interp);
        assert!(globals.upgrade().is_none(), "the global scope leaked");
        assert!(
            module.and_then(|weak| weak.upgrade()).is_none(),
            "the module leaked"
        );
        Ok(())
    }

    /// `static { this.hook = fn … }`: the lambda lives on the class and
    /// closes over the static block's scope, which binds `this`, the class.
    #[test]
    fn a_released_global_scope_frees_a_class_holding_its_own_hook() -> Result<(), SolilangError> {
        let (interp, globals) = ran("class Gate\n  static {\n    this.hook = fn(x) { x + 1 }\n  }\n\n  def pass(x)\n    x\n  end\nend\n")?;
        let gate = class_named(&interp, "Gate");
        assert!(gate.is_some(), "Gate is not a class");
        assert!(interpreter::environment::release_global_scope(
            interp.global_env()
        ));
        drop(interp);
        assert!(globals.upgrade().is_none(), "the global scope leaked");
        assert!(
            gate.and_then(|weak| weak.upgrade()).is_none(),
            "the class leaked"
        );
        Ok(())
    }

    #[test]
    fn filtered_script_interpreter_matches_full_interpreter_across_engines() {
        let scripts = [
            "1 + 1",
            "print(1 + 2)",
            "print([1, 2, 3].map { |x| x * 2 }.join(\",\"))",
            "print(JSON.stringify({\"a\": 1}))",
            "print(Regex.matches(\"[0-9]+\", \"123\"))",
            "print(Retry.with_backoff(fn() { 42 }, {\"attempts\": 1}))",
            "print(DateTime.now().format(\"%Y\").length)",
            "print(datetime_now() > 0)",
            "print(const_get(\"JSON\") != null)",
            "print(defined(\"DateTime\"))",
        ];

        for source in scripts {
            let program = parse_and_resolve(source, None).expect("parse script");

            let run_with = |mut interp: interpreter::Interpreter, use_vm: bool| -> String {
                let cap = interpreter::builtins::StdoutCaptureGuard::start();
                if use_vm {
                    let env = interp.environment.clone();
                    let is_builtin = |name: &str| env.borrow().get(name).is_some();
                    let module =
                        vm::Compiler::compile_entry_script_from(&program, None, &is_builtin, None)
                            .expect("vm compile");
                    run_compiled_on_vm(&module, &interp).expect("vm exec");
                } else {
                    interp.interpret(&program).expect("tree exec");
                }
                String::from_utf8(cap.finish()).expect("utf8 stdout")
            };

            let full_tree = run_with(script_interpreter(), false);
            let filtered_tree = run_with(script_interpreter_for(&program), false);
            let full_vm = run_with(script_interpreter(), true);
            let filtered_vm = run_with(script_interpreter_for(&program), true);

            assert_eq!(
                filtered_tree, full_tree,
                "tree-walker mismatch for `{source}`"
            );
            assert_eq!(filtered_vm, full_vm, "VM mismatch for `{source}`");
            assert_eq!(filtered_vm, filtered_tree, "engine mismatch for `{source}`");
        }
    }

    /// A prelude's methods run in the script's globals: `EventSourced#save`
    /// calls `uuid_v4`, which a script naming only `EventSourced` never
    /// names. The filtered interpreter must still bind it.
    #[test]
    fn a_filtered_script_binds_what_its_preludes_call() -> Result<(), SolilangError> {
        let program = parse_and_resolve(
            "class Account < EventSourced\n  balance: Int = 0\nend\n",
            None,
        )?;
        let interp = script_interpreter_for(&program);
        let globals = interp.global_env();
        assert!(globals.borrow().get("EventSourced").is_some());
        assert!(
            globals.borrow().get("uuid_v4").is_some(),
            "uuid_v4, called by EventSourced#save, is not bound"
        );
        Ok(())
    }
}

//! Sandboxed client-side WebAssembly runtime for the Soli browser Playground.
//!
//! Security model (defense-in-depth):
//! 1. 100% client-side execution (`wasm32-unknown-unknown` in a browser Web Worker):
//!    zero user code ever touches the Soli web server.
//! 2. Empty read-only in-memory `MemFs` mounted at init (`solilang::platform::fs::mount`),
//!    with `SOLI_LAZY_BUILTINS=0` so lazy lookup can never re-introduce restricted builtins.
//! 3. Every filesystem, command-execution, network, database, external storage, and
//!    environment builtin is overwritten with a deterministic `SecurityError` stub.
//! 4. Output capture is capped at `MAX_STDOUT_BYTES` (256 KiB) per run.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::rc::Rc;
use std::sync::Once;

use serde::Serialize;
use solilang::error;
use solilang::error::render::{self, RenderOptions};
use solilang::interpreter::builtins::StdoutCaptureGuard;
use solilang::interpreter::environment::Environment;
use solilang::interpreter::value::{Class, NativeFunction, Value, NATIVE_CONSTRUCTOR};
use solilang::interpreter::Interpreter;
use solilang::template::parser::parse_template;
use solilang::template::vm_template::{set_worker_globals, VmTemplate};
use solilang::{ast, check, fmt, lexer, lint, parser, types, vm};
use wasm_bindgen::prelude::*;

const MAX_STDOUT_BYTES: usize = 256 * 1024;

/// Classes whose methods touch the filesystem, OS processes, network, databases,
/// or external services — all replaced with `SecurityError` stubs in the sandbox.
const BLOCKED_CLASSES: &[(&str, &str)] = &[
    ("File", "filesystem access"),
    ("Trusted", "filesystem access"),
    ("Path", "filesystem path access"),
    ("Zip", "archive filesystem access"),
    ("Image", "disk image I/O"),
    ("Spreadsheet", "spreadsheet file I/O"),
    ("System", "OS command execution"),
    ("Updater", "binary self-update"),
    ("Zeus", "native code loading"),
    ("HTTP", "outbound HTTP network access"),
    ("TCP", "raw TCP socket access"),
    ("SOAP", "outbound SOAP network access"),
    ("S3", "external cloud storage access"),
    ("Solidb", "database network access"),
    ("Model", "database ORM queries"),
    ("KV", "external key-value store access"),
    ("ES", "event-store network access"),
    ("Mailer", "outbound email delivery"),
    ("Message", "outbound email delivery"),
    ("Pop3", "POP3 network access"),
    ("Imap", "IMAP network access"),
    ("Apns", "Apple Push network access"),
    ("Fcm", "Firebase Push network access"),
    ("Push", "push notification network access"),
    ("Webhook", "outbound webhook delivery"),
    ("Job", "background job queue access"),
    ("Cron", "background cron scheduler"),
    ("Channel", "server WebSocket channel access"),
];

/// Free functions that touch files, OS processes, network, DB, or host environment.
const BLOCKED_FUNCTIONS: &[(&str, &str)] = &[
    // Filesystem
    ("barf", "filesystem write"),
    ("slurp", "filesystem read"),
    ("slurp_json", "filesystem read"),
    ("mkdir_p", "filesystem write"),
    ("file_exists", "filesystem probe"),
    ("file_write_base64", "filesystem write"),
    ("file_write_bytes", "filesystem write"),
    ("uploaded_file_at", "filesystem read"),
    // Uploads & attachments
    ("delete_attachment", "attachment storage"),
    ("direct_upload", "attachment storage"),
    ("direct_upload_head", "attachment storage"),
    ("read_attachment", "attachment storage"),
    ("store_attachment", "attachment storage"),
    ("upload_to_solidb", "external blob storage"),
    ("upload_all_to_solidb", "external blob storage"),
    ("find_uploaded_file", "filesystem probe"),
    ("apply_uploader_transform", "filesystem image I/O"),
    // Environment & dotenv
    ("dotenv", "environment file read"),
    ("dotenv!", "environment file read"),
    ("getenv", "host environment access"),
    ("hasenv", "host environment access"),
    ("setenv", "host environment mutation"),
    ("unsetenv", "host environment mutation"),
    // Blocking / server / realtime / browser drivers
    ("sleep", "blocking thread sleep"),
    ("sse", "server streaming"),
    ("sse_broadcast", "server streaming"),
    ("sse_subscribe", "server streaming"),
    ("sse_subscribers", "server streaming"),
    ("stream", "server streaming"),
    ("broadcast", "server WebSocket broadcast"),
    ("realtime_bus", "server WebSocket bus"),
    ("visit", "headless browser automation"),
    ("click", "headless browser automation"),
    ("fill_in", "headless browser automation"),
    // SQL DDL & external AI endpoints
    ("__soli_sql_create_table", "database DDL"),
    ("__soli_sql_drop_table", "database DDL"),
    ("__soli_pg_create_table", "database DDL"),
    ("__soli_pg_drop_table", "database DDL"),
    ("llm_generate", "outbound LLM network call"),
    ("embed", "outbound embedding network call"),
];

const BLOCKED_PREFIXES: &[(&str, &str)] = &[
    ("solidb_", "database network access"),
    ("ws_", "server WebSocket access"),
    ("__mail", "outbound email delivery"),
    ("__soli_sql_", "database access"),
];

fn ensure_sandbox_booted() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        console_error_panic_hook::set_once();
        // Force eager builtin registration so the lazy resolver can never
        // overwrite our sandbox stubs on first lookup.
        solilang::platform::env::set(vec![
            ("SOLI_LAZY_BUILTINS".to_string(), "0".to_string()),
            ("SOLI_RUNTIME".to_string(), "wasm-playground".to_string()),
        ]);
        // Mount an empty read-only in-memory filesystem so platform::fs never
        // falls through to std::fs.
        let _ = solilang::platform::fs::mount(Vec::new());
        solilang::install_runtime_hooks();
    });
}

fn sandbox_denied_msg(target: &str, capability: &str) -> String {
    format!(
        "SecurityError: `{target}` ({capability}) is disabled in the browser Wasm Playground sandbox"
    )
}

fn register_blocked_class(env: &mut Environment, class_name: &'static str, capability: &'static str) {
    let mut native_static_methods: HashMap<String, Rc<NativeFunction>> = HashMap::new();
    native_static_methods.insert(
        "new".to_string(),
        Rc::new(NativeFunction::new_auto_invocable(
            format!("{class_name}.new"),
            None,
            move |_args| Err(sandbox_denied_msg(&format!("{class_name}.new()"), capability)),
        )),
    );
    native_static_methods.insert(
        "method_missing".to_string(),
        Rc::new(NativeFunction::new(
            format!("{class_name}.method_missing"),
            None,
            move |args| {
                let method = args
                    .first()
                    .and_then(|v| match v {
                        Value::String(s) => Some(s.as_ref()),
                        _ => None,
                    })
                    .unwrap_or("call");
                Err(sandbox_denied_msg(
                    &format!("{class_name}.{method}()"),
                    capability,
                ))
            },
        )),
    );

    let mut native_methods: HashMap<String, Rc<NativeFunction>> = HashMap::new();
    native_methods.insert(
        NATIVE_CONSTRUCTOR.to_string(),
        Rc::new(NativeFunction::new(class_name, None, move |_args| {
            Err(sandbox_denied_msg(class_name, capability))
        })),
    );

    env.define(
        class_name.to_string(),
        Value::Class(Rc::new(Class {
            name: class_name.to_string(),
            native_static_methods,
            native_methods,
            ..Default::default()
        })),
    );
}

fn register_blocked_fn(env: &mut Environment, fn_name: String, capability: &'static str) {
    let label = fn_name.clone();
    env.define(
        fn_name.clone(),
        Value::NativeFunction(NativeFunction::new(fn_name, None, move |_args| {
            Err(sandbox_denied_msg(&format!("{label}()"), capability))
        })),
    );
}

fn apply_sandbox_policy(env: &mut Environment) {
    for &(class_name, capability) in BLOCKED_CLASSES {
        register_blocked_class(env, class_name, capability);
    }
    for &(fn_name, capability) in BLOCKED_FUNCTIONS {
        register_blocked_fn(env, fn_name.to_string(), capability);
    }
    let existing_names: Vec<String> = env.get_all_bindings().into_keys().collect();
    for name in existing_names {
        for &(prefix, capability) in BLOCKED_PREFIXES {
            if name.starts_with(prefix) {
                register_blocked_fn(env, name.clone(), capability);
                break;
            }
        }
    }
}

fn sandboxed_interpreter() -> Interpreter {
    ensure_sandbox_booted();
    let interp = Interpreter::new();
    apply_sandbox_policy(&mut interp.global_env().borrow_mut());
    interp
}

#[derive(Serialize)]
struct PlaygroundDiagnostic {
    kind: &'static str, // "error" | "type" | "lint"
    severity: &'static str,
    line: usize,
    column: usize,
    code: Option<String>,
    message: String,
    frame: String,
}

#[derive(Serialize)]
struct PlaygroundRunResponse {
    ok: bool,
    stdout: String,
    stdout_truncated: bool,
    rendered_html: Option<String>,
    error: Option<String>,
    diagnostics: Vec<PlaygroundDiagnostic>,
    elapsed_ms: f64,
    version: &'static str,
}

#[derive(Serialize)]
struct PlaygroundFormatResponse {
    ok: bool,
    code: Option<String>,
    error: Option<String>,
}

fn collect_diagnostics(source: &str, program_opt: Option<&ast::Program>) -> Vec<PlaygroundDiagnostic> {
    let mut out = Vec::new();
    let path = Path::new("main.sl");

    // 1. Gradual type checker (`soli check`)
    let check_report = solilang::type_check_report(source, Some(path), &[]);
    for diag in check_report.diagnostics() {
        let (line, column) = diag
            .primary
            .as_ref()
            .map(|l| (l.span.line as usize, l.span.column as usize))
            .unwrap_or((1, 1));
        let header = render::header(&diag, RenderOptions::default());
        let frame_body = render::frame(&diag, &check_report.sources, RenderOptions::default());
        let full_frame = if frame_body.is_empty() {
            header
        } else {
            format!("{header}\n{frame_body}")
        };
        out.push(PlaygroundDiagnostic {
            kind: "type",
            severity: diag.severity.as_str(),
            line,
            column,
            code: diag.explain_id().map(|s| s.to_string()),
            message: diag.message.clone(),
            frame: full_frame,
        });
    }

    // 2. Idiom & security linter (`soli lint`)
    if let Some(program) = program_opt {
        let findings = lint::Linter::new(source)
            .with_file_path("main.sl")
            .with_known_names(HashSet::new())
            .lint(program);
        for item in findings {
            out.push(PlaygroundDiagnostic {
                kind: "lint",
                severity: "warning",
                line: item.span.line as usize,
                column: item.span.column as usize,
                code: Some(item.rule.to_string()),
                message: item.message.clone(),
                frame: format!(
                    "warning[{}]: {}\n  --> main.sl:{}:{}",
                    item.rule, item.message, item.span.line, item.span.column
                ),
            });
        }
    }

    out
}

fn format_soli_error(err: &error::SolilangError, source: &str) -> (String, PlaygroundDiagnostic) {
    let path = Path::new("main.sl");
    let sources = error::source_map::SourceSet::new(source, Some(path));
    let diag = error::Diagnostic::from_error(err, &sources);
    let (line, column) = diag
        .primary
        .as_ref()
        .map(|l| (l.span.line as usize, l.span.column as usize))
        .unwrap_or((1, 1));
    let header = render::header(&diag, RenderOptions::default());
    let frame_body = render::frame(&diag, &sources, RenderOptions::default());
    let full = if frame_body.is_empty() {
        header
    } else {
        format!("{header}\n{frame_body}")
    };
    let item = PlaygroundDiagnostic {
        kind: "error",
        severity: "error",
        line,
        column,
        code: diag.explain_id().map(|s| s.to_string()),
        message: diag.message.clone(),
        frame: full.clone(),
    };
    (full, item)
}

fn parse_program(source: &str) -> Result<ast::Program, error::SolilangError> {
    let tokens = lexer::Scanner::new(source).scan_tokens()?;
    let program = parser::Parser::new(tokens).parse()?;
    Ok(program)
}

#[wasm_bindgen]
pub fn playground_version() -> String {
    solilang::serve::edge::VERSION.to_string()
}

/// Format Soli source code (`soli fmt`) and return JSON `{ok, code?, error?}`.
#[wasm_bindgen]
pub fn playground_format(source: &str) -> String {
    ensure_sandbox_booted();
    let resp = match fmt::format_source(source) {
        Ok(formatted) => PlaygroundFormatResponse {
            ok: true,
            code: Some(formatted),
            error: None,
        },
        Err(e) => PlaygroundFormatResponse {
            ok: false,
            code: None,
            error: Some(e.to_string()),
        },
    };
    serde_json::to_string(&resp).unwrap_or_else(|_| "{\"ok\":false,\"error\":\"serialize failed\"}".to_string())
}

/// Run `soli check` + `soli lint` without executing, returning JSON `{diagnostics}`.
#[wasm_bindgen]
pub fn playground_check(source: &str) -> String {
    ensure_sandbox_booted();
    let diagnostics = match parse_program(source) {
        Ok(program) => collect_diagnostics(source, Some(&program)),
        Err(err) => {
            let (_text, diag) = format_soli_error(&err, source);
            vec![diag]
        }
    };
    serde_json::json!({ "diagnostics": diagnostics }).to_string()
}

/// Execute `source` on the sandboxed Soli Bytecode VM, optionally rendering an
/// `.html.slv` ERB `template` against `render_data` (or top-level variables).
#[wasm_bindgen]
pub fn playground_run(source: &str, template: &str, enforce_types: bool) -> String {
    ensure_sandbox_booted();
    let started = web_time::Instant::now();
    let entry_path = Some(std::sync::Arc::new(Path::new("main.sl").to_path_buf()));

    let program = match parse_program(source) {
        Ok(p) => p,
        Err(err) => {
            let (err_text, err_diag) = format_soli_error(&err, source);
            return serde_json::to_string(&PlaygroundRunResponse {
                ok: false,
                stdout: String::new(),
                stdout_truncated: false,
                rendered_html: None,
                error: Some(err_text),
                diagnostics: vec![err_diag],
                elapsed_ms: started.elapsed().as_secs_f64() * 1000.0,
                version: solilang::serve::edge::VERSION,
            })
            .unwrap_or_default();
        }
    };

    let mut diagnostics = collect_diagnostics(source, Some(&program));

    // Optional strict/directive type gate before running
    if enforce_types {
        let level = check::directive(source).unwrap_or_default();
        if level != check::Level::Off {
            let mut checker = types::TypeChecker::new();
            if level == check::Level::Strict {
                checker.require_annotations();
            }
            if let Err(errors) = checker.check(&program) {
                if let Some(first_err) = errors.into_iter().find(|e| level.reports(e)) {
                    let sol_err: error::SolilangError = first_err.into();
                    let (err_text, _) = format_soli_error(&sol_err, source);
                    return serde_json::to_string(&PlaygroundRunResponse {
                        ok: false,
                        stdout: String::new(),
                        stdout_truncated: false,
                        rendered_html: None,
                        error: Some(err_text),
                        diagnostics,
                        elapsed_ms: started.elapsed().as_secs_f64() * 1000.0,
                        version: solilang::serve::edge::VERSION,
                    })
                    .unwrap_or_default();
                }
            }
        }
    }

    let interpreter = sandboxed_interpreter();
    let env_rc = interpreter.global_env().clone();
    let is_builtin = |name: &str| name == "render_data" || env_rc.borrow().get(name).is_some();

    let compiled = match vm::Compiler::compile_entry_script_from(&program, None, &is_builtin, entry_path) {
        Ok(m) => m,
        Err(e) => {
            solilang::interpreter::environment::release_global_scope(interpreter.global_env());
            let msg = format!("Compile error: {e}");
            diagnostics.insert(
                0,
                PlaygroundDiagnostic {
                    kind: "error",
                    severity: "error",
                    line: 1,
                    column: 1,
                    code: None,
                    message: msg.clone(),
                    frame: msg.clone(),
                },
            );
            return serde_json::to_string(&PlaygroundRunResponse {
                ok: false,
                stdout: String::new(),
                stdout_truncated: false,
                rendered_html: None,
                error: Some(msg),
                diagnostics,
                elapsed_ms: started.elapsed().as_secs_f64() * 1000.0,
                version: solilang::serve::edge::VERSION,
            })
            .unwrap_or_default();
        }
    };

    let mut vm_instance = vm::Vm::new();
    vm_instance.check_return_types = true;
    vm_instance.publish_globals = true;
    for (name, value) in interpreter.global_env().borrow().get_all_bindings() {
        vm_instance.globals.insert(name, value);
    }
    solilang::interpreter::environment::release_global_scope(interpreter.global_env());
    drop(interpreter);
    set_worker_globals(vm_instance.globals.as_map());

    let capture = StdoutCaptureGuard::start();
    let exec_result = vm_instance.execute(&compiled.main);
    let raw_stdout = capture.finish();

    let stdout_truncated = raw_stdout.len() > MAX_STDOUT_BYTES;
    let slice = if stdout_truncated {
        &raw_stdout[..MAX_STDOUT_BYTES]
    } else {
        &raw_stdout[..]
    };
    let stdout = String::from_utf8_lossy(slice).into_owned();

    if let Err(runtime_err) = exec_result {
        let sol_err: error::SolilangError = runtime_err.into();
        let (err_text, err_diag) = format_soli_error(&sol_err, source);
        diagnostics.insert(0, err_diag);
        return serde_json::to_string(&PlaygroundRunResponse {
            ok: false,
            stdout,
            stdout_truncated,
            rendered_html: None,
            error: Some(err_text),
            diagnostics,
            elapsed_ms: started.elapsed().as_secs_f64() * 1000.0,
            version: solilang::serve::edge::VERSION,
        })
        .unwrap_or_default();
    }

    // Optional `.html.slv` template render using the script's `render_data` hash
    // (or an empty hash, with all script functions/classes available in VM globals!).
    let mut rendered_html = None;
    if !template.trim().is_empty() {
        set_worker_globals(vm_instance.globals.as_map());
        let data = vm_instance
            .globals
            .as_map()
            .get("render_data")
            .cloned()
            .unwrap_or_else(|| {
                Value::Hash(Rc::new(std::cell::RefCell::new(
                    solilang::interpreter::value::HashPairs::default(),
                )))
            });

        match parse_template(template)
            .map_err(|e| format!("Template parse error: {e}"))
            .and_then(|nodes| {
                let tpl = VmTemplate::compile(&nodes)
                    .map_err(|e| format!("Template compile error: {e}"))?;
                tpl.render(&mut vm_instance, &data)
                    .map(|r| r.html)
                    .map_err(|e| format!("Template evaluation error: {e}"))
            }) {
            Ok(html) => rendered_html = Some(html),
            Err(tpl_err) => {
                diagnostics.insert(
                    0,
                    PlaygroundDiagnostic {
                        kind: "error",
                        severity: "error",
                        line: 1,
                        column: 1,
                        code: None,
                        message: tpl_err.clone(),
                        frame: tpl_err.clone(),
                    },
                );
                return serde_json::to_string(&PlaygroundRunResponse {
                    ok: false,
                    stdout,
                    stdout_truncated,
                    rendered_html: None,
                    error: Some(tpl_err),
                    diagnostics,
                    elapsed_ms: started.elapsed().as_secs_f64() * 1000.0,
                    version: solilang::serve::edge::VERSION,
                })
                .unwrap_or_default();
            }
        }
    }

    serde_json::to_string(&PlaygroundRunResponse {
        ok: true,
        stdout,
        stdout_truncated,
        rendered_html,
        error: None,
        diagnostics,
        elapsed_ms: started.elapsed().as_secs_f64() * 1000.0,
        version: solilang::serve::edge::VERSION,
    })
    .unwrap_or_default()
}

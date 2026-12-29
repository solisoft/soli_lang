//! Built-in functions for Soli.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::io::{self, Write};
use std::rc::Rc;
use std::sync::{Mutex, OnceLock};
use web_time::{SystemTime, UNIX_EPOCH};

use crate::interpreter::environment::Environment;
use crate::interpreter::value::{Class, NativeFunction, Value};

crate::request_local! {
    /// The controller action name ("index", "update", ...) for the request the
    /// current worker thread is handling. Set by the server in `call_handler`
    /// from the "controller#action" handler string and read by the
    /// `current_action()` builtin so the auth Policy layer can infer the policy
    /// method in `authorize(record)` without an explicit argument.
    static CURRENT_ACTION: RefCell<String> = const { RefCell::new(String::new()) };
}

/// Record the action name for the in-flight request on this worker thread.
pub fn set_current_action(action: &str) {
    CURRENT_ACTION.with(|cell| write_over(&mut cell.borrow_mut(), action));
}

/// `text` in the place of what `slot` holds, and in its memory: for what each
/// request writes anew.
#[inline]
pub(crate) fn write_over(slot: &mut String, text: &str) {
    slot.clear();
    slot.push_str(text);
}

/// The action name recorded for the current request, or "" outside a request.
pub fn current_action_name() -> String {
    CURRENT_ACTION.with(|cell| cell.borrow().clone())
}

/// Warn once per process that the free function `old` is a deprecated alias
/// of `replacement` (`PDF.render`, `JWT.sign`). The alias still runs.
pub(crate) fn deprecate_builtin(old: &str, replacement: &str) {
    warn_once(
        old,
        &format!("warning: {old}() is deprecated; use {replacement}() instead"),
    );
}

/// Print `message` on stderr the first time `key` is seen in this process.
pub(crate) fn warn_once(key: &str, message: &str) {
    static SEEN: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    let seen = SEEN.get_or_init(|| Mutex::new(HashSet::new()));
    let mut guard = seen.lock().unwrap_or_else(|poison| poison.into_inner());
    if !guard.insert(key.to_string()) {
        return;
    }
    drop(guard);
    eprintln!("{message}");
}

/// Rename the call `old(` to `new(` in an error message, where `old` stands
/// as a whole name. An option or a value echoed in the message
/// (`"rebroadcast"`, `"set_cookie_path"`) keeps its text.
pub(crate) fn rename_call_in_error(error: &str, old: &str, new: &str) -> String {
    let call = format!("{old}(");
    let mut out = String::with_capacity(error.len());
    let mut rest = error;
    while let Some(at) = rest.find(&call) {
        let starts_a_name = !rest[..at]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '.');
        out.push_str(&rest[..at]);
        if starts_a_name {
            out.push_str(new);
            out.push('(');
        } else {
            out.push_str(&call);
        }
        rest = &rest[at + call.len()..];
    }
    out.push_str(rest);
    out
}

/// Publish `class_name` as a static class whose methods are the globals in
/// `aliases`, and leave each global in place as a deprecated alias.
///
/// `aliases` is `(global, method)`: `("pdf_render", "render")` becomes
/// `PDF.render`, and `pdf_render(...)` keeps working. An error raised through
/// the class names the class method; the alias keeps the old name, which is
/// what existing callers match on. Both keep the global's arity and whether a
/// bare read calls it (`ws_count`, `Channel.count`). A global that is not
/// registered (a feature-gated builtin on a build without it) is skipped.
pub(crate) fn bind_deprecated_class(
    env: &mut Environment,
    class_name: &str,
    aliases: &[(&str, &str)],
) {
    let mut methods: HashMap<String, Rc<NativeFunction>> = HashMap::new();
    for (old, method) in aliases {
        let Some(Value::NativeFunction(native)) = env.get(old) else {
            continue;
        };
        let arity = native.arity;
        let auto = native.is_auto_invocable;
        let class_func = native.func.clone();
        let alias_func = native.func.clone();
        let old_name = (*old).to_string();
        let class_call = format!("{class_name}.{method}");
        let rewrite_from = old_name.clone();
        let rewrite_to = class_call.clone();
        methods.insert(
            (*method).to_string(),
            Rc::new(NativeFunction::new_with_auto(
                class_call.clone(),
                arity,
                auto,
                move |args| {
                    class_func(args)
                        .map_err(|error| rename_call_in_error(&error, &rewrite_from, &rewrite_to))
                },
            )),
        );
        let warn_old = old_name.clone();
        let warn_new = class_call;
        env.define(
            old_name,
            Value::NativeFunction(NativeFunction::new_with_auto(
                *old,
                arity,
                auto,
                move |args| {
                    deprecate_builtin(&warn_old, &warn_new);
                    alias_func(args)
                },
            )),
        );
    }
    if methods.is_empty() {
        return;
    }
    env.define(
        class_name.to_string(),
        Value::Class(Rc::new(Class {
            name: class_name.to_string(),
            native_static_methods: methods,
            ..Default::default()
        })),
    );
}

/// Zero-argument builtins whose bare name means their value, on both engines:
/// `clock - start` reads the time like `clock() - start`. Both engines call a
/// zero-argument def or helper read by name (the VM through `AutoInvoke` /
/// `SelfOrGlobal`); a builtin is listed here so the compiler emits the call
/// directly and the type checker gives it its return type. A program that
/// defines its own `clock` keeps it as written.
pub const BARE_CALL_BUILTINS: &[&str] = &["clock"];

/// Whether a bare read of `name` (no local of that name) calls the builtin.
pub fn is_bare_call_builtin(name: &str) -> bool {
    BARE_CALL_BUILTINS.contains(&name)
}

/// Whether a bare read of the native `name` means something different on the
/// two engines: the tree-walker calls a zero-argument (or auto-invocable)
/// native read by name, the VM passes it as a value — except the
/// [`BARE_CALL_BUILTINS`], which both engines call. Auto engine selection
/// keeps a script, or a `serve` middleware, that relies on the difference on
/// the tree-walker.
pub fn bare_read_differs_between_engines(
    name: &str,
    native: &crate::interpreter::value::NativeFunction,
) -> bool {
    (native.is_auto_invocable || native.arity == Some(0)) && !is_bare_call_builtin(name)
}

// Re-export submodules
pub mod apns;
pub(crate) mod lazy;
pub(crate) use soli_crypto::args;
pub use soli_stdlib::app_links;
pub mod assertions;
pub use soli_stdlib::assigns_helpers;
pub mod attachments;
pub use soli_crypto::blob_crypto;
pub use soli_stdlib::body_limit;
#[cfg(feature = "mail")]
/// Reading an IMAP `BODYSTRUCTURE`: which parts of a message are the
/// letter and which are the freight, so neither is fetched twice.
pub mod bodystructure;
pub mod browser;
pub use soli_stdlib::bytes;
pub mod cache;
pub use soli_stdlib::clock;
pub mod collections;
pub mod controller;
pub mod cookie_jar;
pub use soli_crypto::crypto;
pub mod datetime;
pub mod datetime_class;
pub use soli_crypto::deflate;
pub use soli_crypto::encoding;
pub use soli_stdlib::dotenv;
pub use soli_stdlib::env;
#[cfg(feature = "es")]
pub mod es;
pub mod factories;
pub mod fcm;
pub mod file;
pub mod flash;
pub mod floats;
pub mod framework_classes;
pub use soli_crypto::hash;
pub use soli_crypto::hex;
pub use soli_stdlib::geo;
pub mod html;
pub mod http_class;
pub mod http_log;
pub mod i18n;
pub mod image;
#[cfg(all(feature = "mail", not(target_arch = "wasm32")))]
pub mod imap;
pub mod job_log;
pub mod jobs;
pub use soli_crypto::jwt;
pub use soli_stdlib::json;
pub mod kv;
pub mod kv_log;
pub use soli_stdlib::logger;
pub mod mail_outbox;
#[cfg(feature = "mail")]
pub mod mail_parse;
#[cfg(feature = "mail")]
pub mod mailer;

/// Without the `mail` feature there is no mailer, and the prelude it would
/// install is empty — so the four places that install it, and the job
/// worker, need no `cfg` of their own.
#[cfg(not(feature = "mail"))]
pub mod mailer {
    use crate::interpreter::environment::Environment;
    use crate::interpreter::Interpreter;

    /// Nothing to install, hence nothing for the type checker to learn from
    /// it either (see `types::runtime_globals`).
    pub const MAILER_PRELUDE: &str = "";

    /// No prelude to install.
    pub fn ensure_prelude(_interpreter: &mut Interpreter) {}

    /// No prelude program, so no builtin it would need.
    pub(crate) fn mailer_program() -> Result<&'static crate::ast::Program, String> {
        Err("this soli was built without the `mail` feature".to_string())
    }

    /// No builtins to register.
    pub fn register_mailer_builtins(_env: &mut Environment) {}

    /// The notifier's mail channel, in a build that cannot send mail: report
    /// it rather than pretend the mail went out.
    pub(crate) fn send_operator_mail(
        _to: &[String],
        _from: Option<&str>,
        _subject: &str,
        _text_body: &str,
        _html_body: &str,
    ) -> Result<(), String> {
        Err("this soli was built without the `mail` feature".to_string())
    }
}
pub mod db_roles;
pub mod markdown;
pub mod math;
pub mod metrics;
pub mod mock;
pub use soli_stdlib::mock_http;
pub mod model;
pub use soli_stdlib::money;
pub mod named_routes;
pub use soli_stdlib::nanoid;
pub mod native;
#[cfg(feature = "pdf")]
pub mod pades;
#[cfg(feature = "pdf")]
pub mod pades_tsa;
#[cfg(feature = "paseto")]
pub use soli_crypto::paseto;
pub use soli_stdlib::path_class;
#[cfg(feature = "pdf")]
pub mod pdf;
#[cfg(feature = "pdf")]
pub mod pdf_markdown;
pub use soli_stdlib::permit;
#[cfg(all(feature = "mail", not(target_arch = "wasm32")))]
mod mail_wire;
pub mod policy;
#[cfg(all(feature = "mail", not(target_arch = "wasm32")))]
pub mod pop3;
pub use soli_stdlib::primitives;
pub mod push;
pub use soli_stdlib::rate_limit;
pub mod rate_limit_shared;
pub use soli_stdlib::regex;
pub mod request_helpers;
pub use soli_stdlib::resilience;
pub use soli_stdlib::resp;
pub use soli_stdlib::respond_to;
pub use soli_stdlib::response_helpers;
pub mod retry;
pub mod router;
pub use soli_crypto::rsa_key;
#[cfg(feature = "cloud")]
pub mod s3;
#[cfg(feature = "cloud")]
pub(crate) mod s3_client;
pub mod saml;
pub use soli_stdlib::secure_cookies;
pub use soli_stdlib::security_headers;
pub mod server;
pub mod session;
pub mod session_cookie;
pub mod session_disk;
pub mod session_helpers;
pub mod session_lifetime;
pub mod session_request_cache;
pub mod session_solidb;
pub mod session_solikv;
pub mod soap;
pub mod solidb;
pub mod solikv;
pub mod spam;
#[cfg(feature = "office")]
pub mod spreadsheet;
pub mod sql_ddl;
pub mod streaming;
pub use soli_stdlib::strings;
pub use soli_stdlib::system;
pub mod tcp;
pub mod template;
pub mod tenancy;
pub mod test_dsl;
pub mod test_edges;
pub mod test_helpers;
pub mod test_progress;
pub mod test_report;
pub mod test_server;
pub use soli_stdlib::toml_yaml;
pub use soli_stdlib::trust_proxy;
pub use soli_stdlib::types;
pub use soli_stdlib::ulid;
pub mod updater;
pub mod uploads;
pub use soli_stdlib::url_class;
pub use soli_stdlib::uuid;
pub use soli_stdlib::validation;
pub mod vapid;
pub use soli_crypto::webauthn;
pub mod x509;
#[cfg(feature = "pdf")]
pub mod x509_issue;
pub mod xml;
pub mod zeus;
#[cfg(unix)]
pub mod zeus_block;
#[cfg(not(unix))]
pub mod zeus_block {
    use crate::interpreter::value::{NativeFunction, Value};

    pub fn only_compiled(_yes: bool) {}

    pub fn mistakes(_text: &str) -> Vec<crate::error::TypeError> {
        Vec::new()
    }

    pub fn sealed(text: &str) -> String {
        text.to_string()
    }

    pub fn for_bundle(_: &std::path::Path, _: Option<&str>) -> Result<(), Vec<String>> {
        Ok(())
    }

    pub fn register(env: &mut crate::interpreter::environment::Environment) {
        let block = NativeFunction::new("__zeus_block", Some(4), |_| {
            Err("@zeus blocks work on Linux and macOS only".to_string())
        });
        env.define("__zeus_block".to_string(), Value::NativeFunction(block));
    }
}
#[cfg(feature = "office")]
pub mod zip_archive;

thread_local! {
    /// When `Some`, Soli's `print`/`println` builtins write here instead of
    /// the process stdout. Used by the parallel test runner so each worker
    /// thread captures its own output without racing on the global stdout fd
    /// (which is what `gag::BufferRedirect` does — incompatible with
    /// `--jobs > 1` because the OS pipe deadlocks once it fills).
    static STDOUT_CAPTURE: RefCell<Option<Vec<u8>>> = const { RefCell::new(None) };
}

/// RAII guard: while alive, the current thread's `print`/`println` output is
/// buffered into a thread-local Vec instead of being written to stdout.
/// On drop, the captured bytes are returned via the closure passed to
/// `with_captured_stdout`.
pub struct StdoutCaptureGuard {
    _private: (),
}

impl StdoutCaptureGuard {
    /// Begin capturing the current thread's `print`/`println` output.
    pub fn start() -> Self {
        STDOUT_CAPTURE.with(|c| *c.borrow_mut() = Some(Vec::new()));
        Self { _private: () }
    }

    /// Stop capturing and return the buffered bytes.
    pub fn finish(self) -> Vec<u8> {
        STDOUT_CAPTURE
            .with(|c| c.borrow_mut().take())
            .unwrap_or_default()
    }
}

impl Drop for StdoutCaptureGuard {
    fn drop(&mut self) {
        STDOUT_CAPTURE.with(|c| {
            let _ = c.borrow_mut().take();
        });
    }
}

pub(crate) fn write_captured_or_stdout(s: &str) {
    let captured = STDOUT_CAPTURE.with(|c| {
        if let Some(ref mut buf) = *c.borrow_mut() {
            buf.extend_from_slice(s.as_bytes());
            true
        } else {
            false
        }
    });
    if !captured {
        #[cfg(target_arch = "wasm32")]
        crate::platform::log::stdout(s);
        #[cfg(not(target_arch = "wasm32"))]
        {
            let stdout = io::stdout();
            let mut handle = stdout.lock();
            let _ = handle.write_all(s.as_bytes());
        }
    }
}

/// Register a stub class for a Cargo feature omitted from this build.
/// Any static method call (`PDF.render(...)`, `S3.get(...)`, ...) or
/// instantiation (`new Mailer()`) fails with a clear message naming the
/// missing feature instead of `Undefined variable`, and `soli check` still
/// recognizes the class name.
#[allow(dead_code)]
fn register_disabled_feature_class(
    env: &mut Environment,
    class_name: &'static str,
    feature: &'static str,
) {
    use crate::interpreter::value::NATIVE_CONSTRUCTOR;

    let mut native_static_methods: HashMap<String, Rc<NativeFunction>> = HashMap::new();
    native_static_methods.insert(
        "new".to_string(),
        Rc::new(NativeFunction::new_auto_invocable(
            format!("{class_name}.new"),
            None,
            move |_args| {
                Err(format!(
                    "{class_name}.new() is not available in this build \
                     (compiled without the `{feature}` feature; rebuild with --features {feature})"
                ))
            },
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
                Err(format!(
                    "{class_name}.{method}() is not available in this build \
                     (compiled without the `{feature}` feature; rebuild with --features {feature})"
                ))
            },
        )),
    );
    let mut native_methods: HashMap<String, Rc<NativeFunction>> = HashMap::new();
    native_methods.insert(
        NATIVE_CONSTRUCTOR.to_string(),
        Rc::new(NativeFunction::new(class_name, None, move |_args| {
            Err(format!(
                "{class_name} is not available in this build \
                 (compiled without the `{feature}` feature; rebuild with --features {feature})"
            ))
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

/// Register a stub free function for a Cargo feature omitted from this build.
#[allow(dead_code)]
fn register_disabled_feature_fn(
    env: &mut Environment,
    fn_name: &'static str,
    feature: &'static str,
) {
    env.define(
        fn_name.to_string(),
        Value::NativeFunction(NativeFunction::new(fn_name, None, move |_args| {
            Err(format!(
                "{fn_name}() is not available in this build \
                 (compiled without the `{feature}` feature; rebuild with --features {feature})"
            ))
        })),
    );
}

/// Register all built-in functions in the given environment.
/// When `include_test_builtins` is false, test-only modules (factories, assertions,
/// test_dsl, test_server) are skipped to save memory in serve mode.
/// Return `true` when `needed` is `None` (eager/full registration) or contains
/// at least one of `names`.
#[inline]
pub(crate) fn wants(needed: Option<&HashSet<String>>, names: &[&str]) -> bool {
    match needed {
        None => true,
        Some(set) => names.iter().any(|n| set.contains(*n)),
    }
}

/// Return `true` when `needed` is `None` or contains any of `names` or any
/// identifier starting with `prefix`.
#[inline]
pub(crate) fn wants_prefix(needed: Option<&HashSet<String>>, names: &[&str], prefix: &str) -> bool {
    match needed {
        None => true,
        Some(set) => {
            names.iter().any(|n| set.contains(*n)) || set.iter().any(|n| n.starts_with(prefix))
        }
    }
}

/// Register all built-in functions in the given environment.
/// When `include_test_builtins` is false (serve mode), test-only builtins
/// (assertions, test_dsl, factories, test_helpers, test_server, mock_http,
/// session_helpers, assigns_helpers) are skipped to save ~30-40% environment memory.
///
/// The optional modules ([`register_gated`]) are registered on first use:
/// the first lookup of one of their names registers the module on the
/// thread ([`lazy`]). `SOLI_LAZY_BUILTINS=0` registers them all up front.
pub fn register_builtins(env: &mut Environment, include_test_builtins: bool) {
    register_builtins_filtered(env, include_test_builtins, None);
}

/// Like [`register_builtins`], with every optional module registered up
/// front: for code that lists the builtins (the type checker's globals).
pub fn register_builtins_eager(env: &mut Environment, include_test_builtins: bool) {
    register_builtins_in(env, include_test_builtins, None, Gated::All);
}

/// Which of the optional modules [`register_gated`] registers.
#[derive(Clone, Copy)]
pub(crate) enum Gated<'a> {
    /// Every one.
    All,
    /// Those whose names a script names; the rest on first use.
    Named(&'a HashSet<String>),
    /// None: each on first use ([`lazy`]).
    Lazy,
    /// Module `n` alone ([`lazy`] registering it, or indexing its names).
    Only(u16),
}

impl<'a> Gated<'a> {
    /// The modules a script naming `needed` gets up front: those it names,
    /// or none when it is not known (every one then comes on first use).
    pub(crate) fn filter(needed: Option<&'a HashSet<String>>) -> Self {
        match needed {
            Some(set) => Gated::Named(set),
            None if lazy::enabled() => Gated::Lazy,
            None => Gated::All,
        }
    }

    #[inline]
    fn wants(self, module: u16, names: &[&str]) -> bool {
        match self {
            Gated::All => true,
            Gated::Named(set) => wants(Some(set), names),
            Gated::Lazy => false,
            Gated::Only(n) => n == module,
        }
    }

    #[inline]
    fn wants_prefix(self, module: u16, names: &[&str], prefix: &str) -> bool {
        match self {
            Gated::All => true,
            Gated::Named(set) => wants_prefix(Some(set), names, prefix),
            Gated::Lazy => false,
            Gated::Only(n) => n == module,
        }
    }
}

/// Like [`register_builtins`], but when `needed` is `Some(idents)` skips heavy
/// self-contained class/feature modules whose global names never appear in the
/// script's AST. Avoids both heap allocations and ELF `.text`/`.rodata` page
/// faults for unused subsystems in short scripts and `soli -e`.
pub(crate) fn register_builtins_filtered(
    env: &mut Environment,
    include_test_builtins: bool,
    needed: Option<&HashSet<String>>,
) {
    register_builtins_in(env, include_test_builtins, needed, Gated::filter(needed));
}

fn register_builtins_in(
    env: &mut Environment,
    include_test_builtins: bool,
    needed: Option<&HashSet<String>>,
    gated: Gated<'_>,
) {
    // Fast path: a script with zero global identifier references (e.g.
    // `soli -e '1 + 1'`, pure arithmetic/data expressions) cannot read any
    // global binding at runtime, so skip all builtin registration and avoid
    // faulting in dozens of unused subsystem `.text`/`.rodata` pages.
    if needed.is_some_and(|set| set.is_empty()) {
        return;
    }

    // ===== Core I/O functions =====

    // print(...) - Print values to stdout (auto-resolves Futures)
    env.define(
        "print".to_string(),
        Value::NativeFunction(NativeFunction::new("print", None, |args| {
            for (i, arg) in args.iter().enumerate() {
                if i > 0 {
                    write_captured_or_stdout(" ");
                }
                // Auto-resolve futures before printing
                let resolved = arg.clone().resolve()?;
                write_captured_or_stdout(&format!("{}", resolved));
            }
            write_captured_or_stdout("\n");
            Ok(Value::Null)
        })),
    );

    // println / puts — both print space-joined args followed by a newline.
    fn println_impl(args: &[Value]) -> Result<Value, String> {
        for (i, arg) in args.iter().enumerate() {
            if i > 0 {
                write_captured_or_stdout(" ");
            }
            let resolved = arg.clone().resolve()?;
            write_captured_or_stdout(&format!("{}", resolved));
        }
        write_captured_or_stdout("\n");
        Ok(Value::Null)
    }
    env.define(
        "println".to_string(),
        Value::NativeFunction(NativeFunction::new("println", None, println_impl)),
    );
    env.define(
        "puts".to_string(),
        Value::NativeFunction(NativeFunction::new("puts", None, println_impl)),
    );

    // grouped(fn() { ... }) — coalesce the DB reads inside the block into a
    // single round-trip. The real work happens in the `evaluate_call`
    // interceptor (it needs `&mut Interpreter` to run the block); this
    // placeholder only catches misuse (a non-block argument).
    env.define(
        "grouped".to_string(),
        Value::NativeFunction(NativeFunction::new("grouped", Some(1), |_args| {
            Err("grouped() expects a function block: grouped(fn() { ... })".to_string())
        })),
    );

    // __sdql_exec(query, binds) — runtime backing for `@sdbql{ ... }` blocks.
    // The tree-walking interpreter executes the block inline; the VM compiler
    // lowers a block to a call to this global instead (it cannot inline the
    // query against the live environment). `binds` is a hash of bare
    // interpolation variable name -> value. Both paths funnel into the shared
    // `run_sdql_block` so the two runtimes stay identical.
    env.define(
        "__sdql_exec".to_string(),
        Value::NativeFunction(NativeFunction::new("__sdql_exec", None, |args| {
            let query = match args.first() {
                Some(Value::String(s)) => s.as_ref().to_string(),
                _ => {
                    return Err(
                        "__sdql_exec expects an SDBQL query string as its first argument"
                            .to_string(),
                    )
                }
            };
            let mut binds: Vec<(String, Value)> = Vec::new();
            if let Some(Value::Hash(hash)) = args.get(1) {
                for (key, value) in hash.borrow().iter() {
                    if let crate::interpreter::value::HashKey::String(name) = key {
                        binds.push((name.to_string(), value.clone()));
                    }
                }
            }
            crate::interpreter::executor::literals::run_sdql_block(&query, &binds)
        })),
    );

    // debug() - Trigger a breakpoint for debugging (opens dev page with REPL)
    env.define(
        "debug".to_string(),
        Value::NativeFunction(NativeFunction::new("debug", Some(0), |_args| {
            Ok(Value::Breakpoint)
        })),
    );

    // next() - Alias for continue() in loops
    env.define(
        "next".to_string(),
        Value::NativeFunction(NativeFunction::new("next", Some(0), |_args| {
            Ok(Value::Continue)
        })),
    );

    // await(future) - Await a Future value and return the resolved result
    env.define(
        "await".to_string(),
        Value::NativeFunction(NativeFunction::new("await", Some(1), |args| {
            if args.is_empty() {
                return Err("await() requires one argument".to_string());
            }
            args[0].clone().resolve()
        })),
    );

    // input(prompt?) - Read a line from stdin
    env.define(
        "input".to_string(),
        Value::NativeFunction(NativeFunction::new("input", None, |args| {
            if let Some(Value::String(prompt)) = args.first() {
                print!("{}", prompt);
                io::stdout().flush().ok();
            }
            let mut line = String::new();
            io::stdin()
                .read_line(&mut line)
                .map_err(|e| e.to_string())?;
            Ok(Value::String(line.trim_end().to_string().into()))
        })),
    );

    // defined(name) - Check if a variable is defined in the current scope chain
    env.define(
        "defined".to_string(),
        Value::NativeFunction(NativeFunction::new("defined", Some(1), |args| {
            let name = match &args[0] {
                Value::String(s) => s.clone(),
                other => {
                    return Err(format!(
                        "defined() expects a string, got {}",
                        other.type_name()
                    ))
                }
            };
            let exists = crate::interpreter::executor::is_defined(&name);
            Ok(Value::Bool(exists))
        })),
    );

    // const_get(name) - Resolve a string name to its value (class, function, variable, etc.)
    env.define(
        "const_get".to_string(),
        Value::NativeFunction(NativeFunction::new("const_get", Some(1), |args| {
            let name = match &args[0] {
                Value::String(s) => s.clone(),
                other => {
                    return Err(format!(
                        "const_get() expects a string, got {}",
                        other.type_name()
                    ))
                }
            };
            Ok(crate::interpreter::executor::current_env_lookup(&name).unwrap_or(Value::Null))
        })),
    );

    // current_action() - The controller action name for the in-flight request
    // ("index", "update", ...), or "" outside a request. Lets the auth Policy
    // layer infer the policy method in `authorize(record)`.
    env.define(
        "current_action".to_string(),
        Value::NativeFunction(NativeFunction::new("current_action", Some(0), |_args| {
            Ok(Value::String(current_action_name().into()))
        })),
    );

    // ===== Universal collection functions =====

    // len(array|string|hash) - Get length (auto-resolves Futures)
    env.define(
        "len".to_string(),
        Value::NativeFunction(NativeFunction::new("len", Some(1), |args| {
            let resolved = args[0].clone().resolve()?;
            match &resolved {
                Value::Array(arr) => Ok(Value::Int(arr.borrow().len() as i64)),
                Value::String(s) => Ok(Value::Int(s.chars().count() as i64)),
                Value::Hash(hash) => Ok(Value::Int(hash.borrow().len() as i64)),
                // A count the database (or the tenant guard) refused is raised,
                // not answered as its error text.
                Value::QueryBuilder(qb) => {
                    crate::interpreter::builtins::model::execute_query_builder_count(
                        &qb.borrow_as::<crate::interpreter::builtins::model::QueryBuilder>(),
                    )
                }
                other => Err(format!(
                    "len() expects array, string, or hash, got {}",
                    other.type_name()
                )),
            }
        })),
    );

    // ===== Time function =====

    // clock() - Current time in seconds since epoch
    env.define(
        "clock".to_string(),
        Value::NativeFunction(NativeFunction::new("clock", Some(0), |_| {
            // Trip the data-cache dirty flag: the returned value flows
            // into the controller's data hash, so a data-signature
            // key would otherwise group requests with different
            // timestamps under one cached body.
            crate::template::response_cache::mark_data_dirty();
            let duration = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
            Ok(Value::Float(duration.as_secs_f64()))
        })),
    );

    // ===== Register themed submodule builtins =====

    // Type conversion functions (str, int, float, type)
    types::register_type_builtins(env);

    // switch_tenant / with_tenant / current_tenant (one database per tenant)
    tenancy::register_tenancy_builtins(env);
    db_roles::register_db_role_builtins(env);

    // Math functions (range, abs, min, max, sqrt, pow)
    math::register_math_builtins(env);

    // Hash functions (keys, values, has_key, delete, merge, entries, from_entries, clear)
    hash::register_hash_builtins(env);

    // File I/O functions (barf, slurp)
    file::register_file_builtins(env);

    // String functions (split, join, contains, index_of, substring, upcase, downcase, trim, replace)
    strings::register_string_builtins(env);

    // HTML functions (html_escape, html_unescape, sanitize_html, strip_html)
    html::register_html_builtins(env);

    // ===== Register other submodule builtins =====

    // Register SoliDB functions
    solidb::register_solidb_builtins(env);

    // SQL migration DDL helpers (create_table / drop_table) for the SQL adapters.
    let sql_create = Value::NativeFunction(NativeFunction::new(
        "__soli_sql_create_table",
        Some(1),
        |args| {
            let name = match args.first() {
                Some(Value::String(s)) => s.to_string(),
                _ => return Err("__soli_sql_create_table(name) expects a string".into()),
            };
            if !crate::db::is_sql() {
                return Err(
                    "__soli_sql_create_table requires SOLI_DB_ADAPTER=postgres|mysql|sqlite".into(),
                );
            }
            crate::db::ddl::assert_user_table(&name)?;
            crate::db::sql::ensure_table(&name)?;
            Ok(Value::Bool(true))
        },
    ));
    let sql_drop = Value::NativeFunction(NativeFunction::new(
        "__soli_sql_drop_table",
        Some(1),
        |args| {
            let name = match args.first() {
                Some(Value::String(s)) => s.to_string(),
                _ => return Err("__soli_sql_drop_table(name) expects a string".into()),
            };
            if !crate::db::is_sql() {
                return Err(
                    "__soli_sql_drop_table requires SOLI_DB_ADAPTER=postgres|mysql|sqlite".into(),
                );
            }
            crate::db::ddl::assert_user_table(&name)?;
            crate::db::sql::drop_table(&name)?;
            Ok(Value::Bool(true))
        },
    ));
    env.define("__soli_sql_create_table".to_string(), sql_create.clone());
    env.define("__soli_sql_drop_table".to_string(), sql_drop.clone());
    // Column-table schema helpers (create_table with columns, add_column,
    // add_index, execute, …) are registered only on the migration interpreter
    // — see `Interpreter::new_for_migrations`. They must not be callable from
    // request handlers, jobs, or templates.
    // Back-compat aliases from Phase 1.
    env.define("__soli_pg_create_table".to_string(), sql_create);
    env.define("__soli_pg_drop_table".to_string(), sql_drop);

    // Register Model/ORM functions
    model::register_model_builtins(env);

    // Register template functions
    template::register_template_builtins(env);

    // Register router functions
    router::register_router_builtins(env);
    // eui_window(name, handler, view) — a script's own EUI window.
    #[cfg(feature = "eui")]
    crate::serve::eui::script::register_eui_window(env);
    #[cfg(not(feature = "eui"))]
    for name in [
        "eui_window",
        "router_eui",
        "eui_capabilities",
        "eui_stats",
        "score_svg",
        "score_svgs",
    ] {
        if wants(needed, &[name]) {
            register_disabled_feature_fn(env, name, "eui");
        }
    }

    // Register controller functions
    controller::register_controller_builtins(env);

    // Register datetime functions (helper functions)
    datetime::register_datetime_builtins(env);

    // Register DateTime and Duration classes. Always registered for non-empty
    // scripts because a DateTime value returned by a model/helper can invoke
    // `.format(...)` even when `DateTime` is never named in the script AST.
    datetime_class::register_datetime_and_duration_classes(env);

    // Register validation system (V class and validate function)
    validation::register_validation_builtins(env);

    permit::register_permit_builtins(env);

    respond_to::register_respond_to(env);

    // Register test-only builtins (skipped in serve mode, or when a script
    // references no identifiers at all).
    let register_tests = include_test_builtins && needed.is_none_or(|s| !s.is_empty());
    if register_tests {
        factories::register_factories(env);
        test_helpers::register_test_helpers(env);
        assertions::register_assertions(env);
        test_dsl::register_test_builtins(env);
        test_server::register_test_server_builtins(env);
        mock_http::register_mock_http_builtins(env);
        // Browser helpers are test-only: `visit`/`click` are ordinary enough
        // names that leaking them into a served app would be a real hazard.
        browser::register_browser_helpers(env);
    }

    // Register request helper builtins
    request_helpers::register_request_helpers(env);

    // Register response helper builtins
    response_helpers::register_response_helpers(env);

    // Register session + view-introspection helper builtins. Registered after
    // response_helpers so the real view_path/render_template implementations
    // win over any earlier definitions. Test-only.
    if register_tests {
        session_helpers::register_session_helpers(env);
        assigns_helpers::register_assigns_helpers(env);
    }

    // Register Error class and error types
    register_error_classes(env);
    register_value_object_class(env);
    register_event_builtins(env);

    // Register rate limit builtins
    rate_limit::register_rate_limit_builtins(env);

    // Register security headers builtins
    security_headers::register_security_headers_builtins(env);

    // Register trust-proxy gate (off by default; opt in only when the
    // deployment terminates X-Forwarded-* at a trusted proxy hop)
    trust_proxy::register_trust_proxy_builtins(env);

    // SEC-028: register the force-Secure-cookies gate. Off by default;
    // opt in via SOLI_FORCE_SECURE_COOKIES=1 or `enable_force_secure_cookies()`
    // when the deployment is always on TLS but the proxy doesn't forward
    // `X-Forwarded-Proto: https` (or the operator hasn't enabled trust_proxy).
    secure_cookies::register_secure_cookies_builtins(env);

    // Register clock builtins (sleep, microtime)
    clock::register_clock_builtins(env);

    // Register collection classes (String, Array, Hash, Set, Range, Base64)
    collections::register_collection_classes(env);

    // Register value-type primitive classes (Int, Float, Bool, Null, Decimal, Symbol)
    primitives::register_primitive_classes(env);

    // Register system builtins (System.run, System.run_sync)
    system::register_system_builtins(env);

    register_gated(env, gated);
    if !matches!(gated, Gated::All) {
        lazy::install();
        env.enable_lazy_builtins();
    }

    // Session, Cookie, Channel (deprecated aliases of the free functions),
    // plus Path, Bytes, Component and Zip. After every global they wrap.
    framework_classes::register(env);
}

/// The builtin modules a script or an app may never use, each behind its
/// number: registered all at once, by the names a script names
/// ([`Gated::filter`]), or one at a time when a name is first looked up
/// ([`lazy`]).
pub(crate) fn register_gated(env: &mut Environment, which: Gated<'_>) {
    // Markdown class (Markdown.to_html)
    if which.wants(0, &["Markdown"]) {
        markdown::register_markdown_builtins(env);
    }

    // Register JSON class (replaces json_parse and json_stringify functions)
    if which.wants(1, &["JSON", "json_parse", "json_script", "json_stringify"]) {
        json::register_json_class(env);
    }

    // Register Image class
    if which.wants(2, &["Image"]) {
        image::register_image_class(env);
    }

    // Register HTTP class
    if which.wants(3, &["HTTP"]) {
        http_class::register_http_class(env);
    }

    // Register S3 class
    #[cfg(feature = "cloud")]
    if which.wants(4, &["S3"]) {
        s3::register_s3_class(env);
    }

    #[cfg(not(feature = "cloud"))]
    if which.wants(5, &["S3"]) {
        register_disabled_feature_class(env, "S3", "cloud");
    }

    // Register SOAP class
    if which.wants(6, &["SOAP"]) {
        soap::register_soap_class(env);
    }

    // Register Xml, XmlNode and XmlDocument (parser, builder, c14n)
    if which.wants(7, &["Xml", "XmlDocument", "XmlNode", "XmlReader"]) {
        xml::register_xml_builtins(env);
    }

    // Register X509 class (certificate public-key extraction for SAML)
    if which.wants(8, &["X509"]) {
        x509::register_x509_builtins(env);
    }

    // Register TCP class (`TCP.check`: connect-only port probe, SSRF-guarded)
    if which.wants(9, &["TCP"]) {
        tcp::register_tcp_builtins(env);
    }

    // Register Deflate class (raw DEFLATE for the SAML HTTP-Redirect binding)
    if which.wants(10, &["Deflate"]) {
        deflate::register_deflate_builtins(env);
    }

    // Register Hex class (hex<->bytes bridge between Crypto.* and Base64)
    if which.wants(11, &["Hex"]) {
        hex::register_hex_class(env);
    }

    // Register Encoding class (charset decode/encode: Latin-1, etc. <-> UTF-8)
    if which.wants(12, &["Encoding"]) {
        encoding::register_encoding_class(env);
    }

    // Register Url class (parse/build/join/query params without string surgery)
    if which.wants(13, &["Url"]) {
        url_class::register_url_class(env);
    }

    // Register Logger class (leveled structured logging to stderr)
    if which.wants(14, &["Logger"]) {
        logger::register_logger_class(env);
    }

    // The natives behind the `Metrics` class (`metrics.sl`). Global, not
    // only in the class's home environment: the VM compiles the class's
    // methods and resolves their names against its own globals.
    if which.wants_prefix(15, &["Metrics"], "__metrics_") {
        metrics::register_metrics_natives(env);
    }

    // Register Toml/Yaml classes (config-format parse/stringify)
    if which.wants(16, &["Toml", "Yaml"]) {
        toml_yaml::register_toml_yaml_classes(env);
    }

    // Register CircuitBreaker and Semaphore (process-global concurrency guards)
    if which.wants(17, &["CircuitBreaker"]) {
        resilience::register_circuit_breaker_class(env);
    }

    if which.wants(18, &["Semaphore"]) {
        resilience::register_semaphore_class(env);
    }

    // Register Money class (currency-aware amounts over rust_decimal)
    if which.wants(19, &["Money"]) {
        money::register_money_class(env);
    }

    // Register RsaKey class (PEM private-key parsing for envelope signing)
    if which.wants(20, &["RsaKey"]) {
        rsa_key::register_rsa_key_builtins(env);
    }

    // Register Pop3 email-reading class
    #[cfg(all(feature = "mail", not(target_arch = "wasm32")))]
    if which.wants(21, &["Pop3"]) {
        pop3::register_pop3_class(env);
    }

    #[cfg(not(feature = "mail"))]
    if which.wants(22, &["Pop3"]) {
        register_disabled_feature_class(env, "Pop3", "mail");
    }

    // Register Imap email-reading class
    #[cfg(all(feature = "mail", not(target_arch = "wasm32")))]
    if which.wants(23, &["Imap"]) {
        imap::register_imap_class(env);
    }

    #[cfg(not(feature = "mail"))]
    if which.wants(24, &["Imap"]) {
        register_disabled_feature_class(env, "Imap", "mail");
    }

    // Register outbound-email (Mailer) native builtins. The `Mailer`/`Message`
    // classes themselves are defined by a Soli prelude (mailer::ensure_prelude).
    #[cfg(feature = "mail")]
    if which.wants_prefix(25, &["Mailer", "Message", "__MailDelivery"], "__mail") {
        mailer::register_mailer_builtins(env);
    }

    #[cfg(not(feature = "mail"))]
    if which.wants(26, &["Mailer"]) {
        register_disabled_feature_class(env, "Mailer", "mail");
    }

    // Register streaming/SSE builtins (sse / stream) + the StreamOut emitter.
    if which.wants(
        27,
        &[
            "sse",
            "sse_broadcast",
            "sse_subscribe",
            "sse_subscribers",
            "stream",
            "Channel",
        ],
    ) {
        streaming::register_streaming_builtins(env);
    }

    // Register url_encode/url_decode
    if which.wants(
        28,
        &[
            "url_encode",
            "url_decode",
            "broadcast",
            "realtime_bus",
            "Channel",
        ],
    ) {
        server::register_server_builtins(env);
    }

    // Register WebSocket server functions
    if which.wants_prefix(29, &["Channel", "broadcast", "realtime_bus"], "ws_") {
        server::register_websocket_builtins(env);
    }

    // Register cryptographic functions
    if which.wants(
        30,
        &[
            "Crypto",
            "argon2_hash",
            "argon2_verify",
            "ed25519_keypair",
            "hmac",
            "md5",
            "password_hash",
            "password_verify",
            "secure_compare",
            "sha256",
            "sha512",
            "x25519",
            "x25519_keypair",
            "x25519_public_key",
            "x25519_shared_secret",
        ],
    ) {
        crypto::register_crypto_builtins(env);
    }

    // Register UUID generators (uuid_v4, uuid_v7, UUID class)
    if which.wants(31, &["UUID", "uuid_v4", "uuid_v7"]) {
        uuid::register_uuid_builtins(env);
    }

    // Register ULID generator (ulid(), ULID class)
    if which.wants(32, &["ULID", "ulid"]) {
        ulid::register_ulid_builtins(env);
    }

    // Register NanoID generator (nanoid(size?, alphabet?), NanoID class)
    if which.wants(33, &["NanoID", "nanoid"]) {
        nanoid::register_nanoid_builtins(env);
    }

    // Register dotenv functions
    if which.wants(34, &["dotenv", "dotenv!"]) {
        dotenv::register_dotenv_builtins(env);
    }

    // Register env functions
    if which.wants(35, &["getenv", "hasenv", "setenv", "unsetenv"]) {
        env::register_env_builtins(env);
    }

    // Register Regex class
    if which.wants(36, &["Regex"]) {
        regex::register_regex_class(env);
    }

    // Register I18n class
    if which.wants(37, &["I18n"]) {
        i18n::register_i18n_class(env);
    }

    // Register session management builtins
    if which.wants_prefix(38, &["csrf_token", "Session"], "session_") {
        session::register_session_builtins(env);
    }

    if which.wants(39, &["flash", "flash_now", "flashes"]) {
        flash::register_flash_builtins(env);
    }

    // Register Job and Cron classes (SolidB-backed background jobs)
    if which.wants(
        40,
        &[
            "Job",
            "Cron",
            "Webhook",
            "__soli_get_class",
            "__soli_perform_job",
        ],
    ) {
        jobs::register_jobs_builtins(env);
    }

    // Register JWT builtins
    if which.wants(
        41,
        &[
            "JWT",
            "jwt_decode",
            "jwt_decode_unsafe",
            "jwt_sign",
            "jwt_verify",
        ],
    ) {
        jwt::register_jwt_builtins(env);
    }

    // Register VAPID / Web Push builtins
    if which.wants_prefix(42, &[], "vapid_") {
        vapid::register_vapid_builtins(env);
    }

    // Register the WebAuthn class (server-side passkey ceremonies)
    if which.wants(43, &["WebAuthn"]) {
        webauthn::register_webauthn_builtins(env);
    }

    if which.wants(44, &["Saml"]) {
        saml::register_saml_builtins(env);
    }

    // Register PDF / Factur-X builtins
    #[cfg(feature = "pdf")]
    if which.wants_prefix(45, &["PDF"], "pdf_") {
        pdf::register_pdf_builtins(env);
    }

    #[cfg(not(feature = "pdf"))]
    if which.wants_prefix(46, &["PDF"], "pdf_") {
        register_disabled_feature_class(env, "PDF", "pdf");
        for name in [
            "pdf_render",
            "pdf_from_markdown",
            "pdf_merge",
            "pdf_sign",
            "pdf_verify",
            "pdf_facturx",
            "pdf_text",
            "pdf_pages",
        ] {
            register_disabled_feature_fn(env, name, "pdf");
        }
    }

    // Register cache builtins
    if which.wants(47, &["Cache", "cache"]) {
        cache::register_cache_builtins(env);
    }

    // Register KV builtins
    if which.wants(48, &["KV"]) {
        kv::register_kv_builtins(env);
    }

    #[cfg(feature = "es")]
    if which.wants(49, &["ES"]) {
        es::register_es_builtins(env);
    }

    #[cfg(not(feature = "es"))]
    if which.wants(50, &["ES"]) {
        register_disabled_feature_class(env, "ES", "es");
    }

    if which.wants(51, &["Native"]) {
        native::register_native_builtins(env);
    }

    if which.wants(52, &["AppLinks"]) {
        app_links::register_app_links_builtins(env);
    }

    if which.wants(53, &["Apns"]) {
        apns::register_apns_builtins(env);
    }

    if which.wants(54, &["Fcm"]) {
        fcm::register_fcm_builtins(env);
    }

    if which.wants(55, &["Geo"]) {
        geo::register_geo_builtins(env);
    }

    if which.wants(56, &["Push"]) {
        push::register_push_builtins(env);
    }

    if which.wants(57, &["Updater"]) {
        updater::register_updater_builtins(env);
    }

    // Spam defences for form posts: spam_fields, pow_field, spam_check,
    // client_ip and the SpamFilter model.
    if which.wants(
        58,
        &[
            "SpamFilter",
            "client_ip",
            "pow_field",
            "spam_check",
            "spam_fields",
        ],
    ) {
        spam::register_spam_builtins(env);
    }

    // Register body-size limit (default 8 MiB; raise via set_max_body_size
    // when accepting larger file uploads)
    if which.wants(59, &["max_body_size", "set_max_body_size"]) {
        body_limit::register_body_limit_builtins(env);
    }

    // Register upload builtins
    if which.wants(
        60,
        &[
            "__soli_content_type_ext",
            "__soli_model_stores_field",
            "apply_uploader_transform",
            "find_uploaded_file",
            "get_blob_url",
            "parse_multipart",
            "set_solidb_address",
            "upload_all_to_solidb",
            "upload_to_solidb",
            "upload_url",
            "Model",
        ],
    ) {
        uploads::register_upload_builtins(env);
    }

    if which.wants_prefix(
        61,
        &[
            "delete_attachment",
            "direct_upload",
            "direct_upload_head",
            "read_attachment",
            "store_attachment",
            "Model",
        ],
        "__soli_",
    ) {
        attachments::register_attachment_builtins(env);
    }

    if which.wants(62, &["resumable_uploads", "tus_discard", "tus_take"]) {
        crate::serve::tus::register(env);
    }

    if which.wants(63, &["live_update", "send_update"]) {
        crate::live::update::register(env);
    }

    // Register spreadsheet builtins (Spreadsheet.csv, Spreadsheet.excel, etc.)
    #[cfg(feature = "office")]
    if which.wants(64, &["Spreadsheet"]) {
        spreadsheet::register_spreadsheet_builtins(env);
    }

    #[cfg(not(feature = "office"))]
    if which.wants(65, &["Spreadsheet"]) {
        register_disabled_feature_class(env, "Spreadsheet", "office");
    }

    // Register cookie builtins (set_cookie) — registered last so they win over
    // any test helpers with the same name (e.g. set_cookie in request_helpers).
    if which.wants(66, &["set_cookie", "Cookie"]) {
        session::register_cookie_builtins(env);
    }

    // Signed/encrypted cookie jar reader (read_cookie); the write side rides
    // set_cookie's options ("signed"/"encrypted") above.
    if which.wants(67, &["read_cookie", "Cookie"]) {
        cookie_jar::register_cookie_jar_builtins(env);
    }

    // PASETO v4 tokens (the `Paseto` class: local encrypt/decrypt and public
    // sign/verify, with PASERK-serialized keys). Feature-gated (`paseto`, on
    // by default) so slim builds can drop the pasetors crate.
    #[cfg(feature = "paseto")]
    if which.wants(68, &["Paseto"]) {
        paseto::register_paseto_builtins(env);
    }

    #[cfg(not(feature = "paseto"))]
    if which.wants(69, &["Paseto"]) {
        register_disabled_feature_class(env, "Paseto", "paseto");
    }

    // Zeus.load and the `@zeus` blocks: functions compiled by Zeus.
    if which.wants(70, &["Zeus", "__zeus_block"]) {
        zeus::register_zeus_class(env);
        zeus_block::register(env);
    }
}

/// How many modules [`register_gated`] numbers.
pub(crate) const GATED_MODULES: u16 = 71;

/// `ValueObject`: the base class of value objects — compared by value, frozen
/// once constructed, checked against their invariants (see
/// `interpreter::domain`). `to_h` is native; `with` and `from_h` need the
/// engine to run a constructor, so each engine answers them at the call.
fn register_value_object_class(env: &mut Environment) {
    use crate::interpreter::value::{Class, NativeFunction};

    let mut native_methods: HashMap<String, Rc<NativeFunction>> = HashMap::new();
    native_methods.insert(
        "to_h".to_string(),
        Rc::new(NativeFunction::new("to_h", Some(0), |args| {
            match args.first() {
                Some(Value::Instance(inst)) => {
                    Ok(crate::interpreter::domain::to_hash(&inst.borrow()))
                }
                _ => Err("to_h must be called on a value object".to_string()),
            }
        })),
    );
    // `Amount(cents: 500, currency: "EUR")` — what `print` shows.
    native_methods.insert(
        "to_s".to_string(),
        Rc::new(NativeFunction::new("to_s", Some(0), |args| {
            match args.first() {
                Some(value @ Value::Instance(_)) => Ok(Value::String(value.to_string().into())),
                _ => Err("to_s must be called on a value object".to_string()),
            }
        })),
    );
    let value_object = Rc::new(Class {
        name: "ValueObject".to_string(),
        native_methods,
        ..Default::default()
    });
    env.define(
        "ValueObject".to_string(),
        Value::Class(value_object.clone()),
    );

    // `class InvoicePaid < DomainEvent`: an event is a value object — built
    // from its fields, immutable — that `publish` hands to its subscribers.
    let domain_event = Class {
        name: crate::interpreter::events::DOMAIN_EVENT.to_string(),
        superclass: Some(value_object),
        ..Default::default()
    };
    env.define(
        crate::interpreter::events::DOMAIN_EVENT.to_string(),
        Value::Class(Rc::new(domain_event)),
    );
}

/// `publish(event)`, `subscribe(EventClass, handler)` and `after_commit`.
/// `after_commit { … }` itself is run by the engines (its block may be one of
/// their closures); this placeholder answers a call without a block.
fn register_event_builtins(env: &mut Environment) {
    use crate::interpreter::value::NativeFunction;
    env.define(
        "publish".to_string(),
        Value::NativeFunction(NativeFunction::new("publish", Some(1), |args| {
            crate::interpreter::events::publish(&args[0]).map_err(|e| e.to_string())?;
            Ok(Value::Null)
        })),
    );
    env.define(
        "subscribe".to_string(),
        Value::NativeFunction(NativeFunction::new("subscribe", Some(2), |args| {
            crate::interpreter::events::subscribe(args)
        })),
    );
    // Ports and adapters (`interpreter::adapters`). Both engines run
    // `adapter` and `with_adapter` themselves, to call the blocks; these
    // natives answer when they cannot (a call through `send`).
    env.define(
        "adapt".to_string(),
        Value::NativeFunction(NativeFunction::new("adapt", Some(2), |args| {
            crate::interpreter::adapters::adapt(args)
        })),
    );
    env.define(
        "adapter".to_string(),
        Value::NativeFunction(NativeFunction::new("adapter", Some(1), |args| {
            match crate::interpreter::adapters::lookup(args)? {
                crate::interpreter::adapters::Lookup::Ready(value) => Ok(value),
                crate::interpreter::adapters::Lookup::Build { port, .. } => Err(format!(
                    "adapter({port}) is built on its first direct call: write adapter({port})"
                )),
            }
        })),
    );
    env.define(
        "with_adapter".to_string(),
        Value::NativeFunction(NativeFunction::new("with_adapter", None, |_| {
            Err("with_adapter(Port, adapter) do … end takes a block".to_string())
        })),
    );
    // The job a stream subscription enqueues: appends the event to its ES
    // topic once the transaction that published it has committed.
    let mut statics: HashMap<String, Rc<NativeFunction>> = HashMap::new();
    statics.insert(
        "perform".to_string(),
        Rc::new(NativeFunction::new(
            "EventStreamJob.perform",
            Some(1),
            crate::interpreter::events::perform_event_stream,
        )),
    );
    // `EventStream.consume(topic, {"group": …})`: events from an es topic,
    // published to this application's subscribers.
    let mut stream_statics: HashMap<String, Rc<NativeFunction>> = HashMap::new();
    stream_statics.insert(
        "consume".to_string(),
        Rc::new(NativeFunction::new(
            "EventStream.consume",
            None,
            crate::interpreter::events::consume_stream,
        )),
    );
    env.define(
        "EventStream".to_string(),
        Value::Class(Rc::new(crate::interpreter::value::Class {
            name: "EventStream".to_string(),
            native_static_methods: stream_statics,
            ..Default::default()
        })),
    );
    env.define(
        crate::interpreter::events::EVENT_STREAM_JOB.to_string(),
        Value::Class(Rc::new(crate::interpreter::value::Class {
            name: crate::interpreter::events::EVENT_STREAM_JOB.to_string(),
            native_static_methods: statics,
            ..Default::default()
        })),
    );
    env.define(
        "__rebuild_event".to_string(),
        Value::NativeFunction(NativeFunction::new(
            "__rebuild_event",
            None,
            crate::interpreter::events::rebuild_event_native,
        )),
    );
    env.define(
        "__class_static".to_string(),
        Value::NativeFunction(NativeFunction::new(
            "__class_static",
            Some(2),
            crate::interpreter::events::class_static_native,
        )),
    );
    env.define(
        "__event_version".to_string(),
        Value::NativeFunction(NativeFunction::new(
            "__event_version",
            Some(1),
            crate::interpreter::events::event_version_native,
        )),
    );
    env.define(
        "after_commit".to_string(),
        Value::NativeFunction(NativeFunction::new("after_commit", None, |_args| {
            Err("after_commit expects a block: after_commit { … }".to_string())
        })),
    );
}

/// Register the Error class and built-in error types.
///
/// `Error` carries a `message` and optional `details`, set by its native
/// constructor (`new InsufficientFunds("balance too low", {"needed": 30})`) and
/// read by `catch` blocks (`e.message`) and by the request handler when an
/// error goes uncaught. A subclass with its own constructor keeps it, and
/// `super(message)` from there reaches this one.
///
/// `DomainError` is the base for errors a domain rule raises — an outcome of
/// the request, not a bug: uncaught in a served app it answers 422 with its
/// message. `InvariantViolation` is the `DomainError` a value object's broken
/// invariant raises.
fn register_error_classes(env: &mut Environment) {
    use crate::interpreter::value::{Class, NativeFunction, NATIVE_CONSTRUCTOR};

    let mut native_methods: HashMap<String, Rc<NativeFunction>> = HashMap::new();
    native_methods.insert(
        NATIVE_CONSTRUCTOR.to_string(),
        Rc::new(NativeFunction::new("Error", None, |args| {
            let this = match args.first() {
                Some(Value::Instance(inst)) => inst,
                _ => return Err("Error(message, details) must be called on a class".to_string()),
            };
            if args.len() > 3 {
                return Err(format!(
                    "{}(message, details) takes at most 2 arguments, got {}",
                    this.borrow().class.name,
                    args.len() - 1
                ));
            }
            let mut this = this.borrow_mut();
            this.set("message", args.get(1).cloned().unwrap_or(Value::Null));
            this.set("details", args.get(2).cloned().unwrap_or(Value::Null));
            Ok(Value::Null)
        })),
    );
    // "InsufficientFunds: balance too low", or the class name alone.
    native_methods.insert(
        "to_s".to_string(),
        Rc::new(NativeFunction::new("to_s", Some(0), |args| {
            let Some(Value::Instance(inst)) = args.first() else {
                return Err("to_s must be called on an error".to_string());
            };
            let inst = inst.borrow();
            let name = inst.class.name.clone();
            Ok(Value::String(match inst.get("message") {
                Some(Value::Null) | None => name.into(),
                Some(Value::String(message)) => format!("{name}: {message}").into(),
                Some(other) => format!("{name}: {other}").into(),
            }))
        })),
    );

    let error_class = Rc::new(Class {
        name: "Error".to_string(),
        superclass: None,
        native_static_methods: HashMap::new(),
        native_methods,
        static_fields: Rc::new(RefCell::new(HashMap::new())),
        nested_classes: Rc::new(RefCell::new(HashMap::new())),
        ..Default::default()
    });
    env.define("Error".to_string(), Value::Class(error_class.clone()));

    let subclass = |name: &str, superclass: &Rc<Class>| {
        Rc::new(Class {
            name: name.to_string(),
            superclass: Some(superclass.clone()),
            native_static_methods: HashMap::new(),
            native_methods: HashMap::new(),
            static_fields: Rc::new(RefCell::new(HashMap::new())),
            nested_classes: Rc::new(RefCell::new(HashMap::new())),
            ..Default::default()
        })
    };

    for name in [
        "ValueError",
        "TypeError",
        "KeyError",
        "IndexError",
        "RuntimeError",
    ] {
        env.define(name.to_string(), Value::Class(subclass(name, &error_class)));
    }
    let domain_error = subclass("DomainError", &error_class);
    env.define(
        "DomainError".to_string(),
        Value::Class(domain_error.clone()),
    );
    let invariant_violation = subclass("InvariantViolation", &domain_error);
    env.define(
        "InvariantViolation".to_string(),
        Value::Class(invariant_violation.clone()),
    );
    // `throw StaleRecord.new("…")` when a locked save was refused: a 409.
    let stale_record = subclass("StaleRecord", &domain_error);
    stale_record
        .static_fields
        .borrow_mut()
        .insert("http_status".to_string(), Value::Int(409));
    env.define("StaleRecord".to_string(), Value::Class(stale_record));
    // What `from_json` throws for a payload that does not parse: a 400.
    let malformed_json = subclass("MalformedJson", &domain_error);
    malformed_json
        .static_fields
        .borrow_mut()
        .insert("http_status".to_string(), Value::Int(400));
    env.define("MalformedJson".to_string(), Value::Class(malformed_json));
    crate::interpreter::domain::remember_error_classes(domain_error, invariant_violation);
}

/// Run a framework prelude (`retry.sl`, `metrics.sl`, the form builder, …) on
/// a VM whose globals are `home`'s bindings, then bind in `home` what it
/// defined: its classes and functions are bytecode.
pub(crate) fn eval_prelude_on_vm(
    home: &Rc<RefCell<Environment>>,
    program: &crate::ast::Program,
    name: &str,
) -> Result<(), String> {
    let mut interpreter = crate::interpreter::Interpreter::with_environment(home.clone());
    crate::serve::app_loader::load_on_vm(
        &mut interpreter,
        program,
        std::path::Path::new(&format!("<{name}>")),
    )
    .map_err(|e| format!("{name} stdlib eval error: {e}"))
}

#[cfg(test)]
mod disabled_feature_stub_tests {
    use super::*;
    use crate::interpreter::Interpreter;

    #[test]
    fn disabled_feature_class_errors_on_static_call_and_instantiation_on_both_engines() {
        let cases = [
            "StubFeat.render({})",
            "StubFeat.new()",
            "StubFeat.new",
            "new StubFeat()",
        ];
        for source in cases {
            let tokens = crate::lexer::Scanner::new(source).scan_tokens().unwrap();
            let program = crate::parser::Parser::new(tokens).parse().unwrap();

            // Tree-walker
            let mut interp = Interpreter::new();
            register_disabled_feature_class(
                &mut interp.global_env().borrow_mut(),
                "StubFeat",
                "demo_feat",
            );
            let tree_err = interp
                .interpret(&program)
                .expect_err(&format!("tree-walker must error on `{source}`"))
                .to_string();
            assert!(
                tree_err.contains("demo_feat") && tree_err.contains("--features demo_feat"),
                "tree-walker `{source}` error must name feature, got: {tree_err}"
            );

            // Bytecode VM
            let env = interp.global_env().clone();
            let is_builtin = |name: &str| env.borrow().get(name).is_some();
            let module =
                crate::vm::Compiler::compile_entry_script_from(&program, None, &is_builtin, None)
                    .expect("VM must compile disabled-feature call");
            let mut vm = crate::vm::Vm::new();
            vm.globals = env
                .borrow()
                .get_all_bindings()
                .into_iter()
                .collect::<ahash::AHashMap<_, _>>()
                .into();
            let vm_err = vm
                .execute(&module.main)
                .expect_err(&format!("VM must error on `{source}`"))
                .to_string();
            assert!(
                vm_err.contains("demo_feat") && vm_err.contains("--features demo_feat"),
                "VM `{source}` error must name feature, got: {vm_err}"
            );
        }
    }
}

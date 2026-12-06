//! Tree-walking interpreter for Solilang.

pub mod debugger;
mod expressions;
pub(crate) use expressions::set_instance_field;
pub(crate) mod literals;
mod loop_capture;
pub(crate) mod operators;
pub(crate) mod pattern_matching;
pub(crate) mod statements;
mod variables;

pub use variables::{
    current_env_lookup, enter_template_lenient_vars, is_defined, set_current_env,
    template_lenient_vars_enabled, CurrentEnvGuard, TemplateLenientVarsGuard,
};

/// The paren-free auto-invoke rule, shared with the template renderer so the
/// two surfaces cannot disagree about which callables take zero arguments.
pub(crate) use expressions::can_auto_invoke_with_no_args;

pub mod access;
pub mod calls;
pub mod control;
pub mod objects;

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use crate::ast::*;
use crate::coverage::CoverageTracker;
use crate::error::RuntimeError;
use crate::interpreter::builtins::register_builtins;
use crate::interpreter::environment::{break_self_cycle, Environment};
use crate::interpreter::value::{returns_void, value_matches_type, Function, HashKey, Value};
use crate::span::Span;

pub(crate) type RuntimeResult<T> = Result<T, RuntimeError>;

/// Maximum Soli call-stack depth. Runaway recursion consumes native stack
/// (tree-walking interpreter) or unbounded heap (VM frames); a stack overflow
/// aborts without unwinding, so it must be prevented, not caught.
///
/// The bounds are measured against the smallest supported context — a 2 MB
/// thread running a build with per-frame costs at their largest:
/// - Debug builds burn tens of KB of native stack per interpreted call, so
///   the cap there is deliberately tiny (dev-only builds).
/// - Release frames are far smaller; 256 keeps peak usage well under 2 MB,
///   protecting serve/job worker threads, while still allowing legitimate
///   application recursion (compare CPython's default limit of 1000).
#[cfg(debug_assertions)]
pub(crate) const MAX_CALL_DEPTH: usize = 32;
#[cfg(not(debug_assertions))]
pub(crate) const MAX_CALL_DEPTH: usize = 256;

/// Represents a single frame in the call stack.
#[derive(Debug, Clone)]
pub struct StackFrame {
    pub function_name: String,
    pub file_path: Option<String>,
    pub line: usize,
    pub column: usize,
    /// The `crate::debug::enter` mark when a listener (flamegraph, profiler)
    /// saw this frame open; handed back to `crate::debug::return_to` when it
    /// closes.
    pub(crate) debug_mark: Option<usize>,
}

/// Internal result type that can carry return values and exceptions.
pub(crate) enum ControlFlow {
    Normal(Value),
    Return(Value),
    Throw(Value),
    Continue,
    Break,
}

/// An interpreter's state between two units of work, taken by
/// [`Interpreter::engine_mark`] and put back by
/// [`Interpreter::restore_engine_mark`].
pub struct EngineMark {
    environment: Rc<RefCell<Environment>>,
    call_depth: usize,
    /// The file being run: a call into another file sets it and puts it
    /// back on the way out, which a panic skips — later errors then named
    /// the dead request's file (#631).
    source_path: Option<PathBuf>,
}

/// What a native iterator (`each`, `map`, `times`…) answers when the block
/// it called broke: nil, the iteration stopped there (#651). Both engines'
/// method dispatch passes its result through this.
pub(crate) fn stop_on_block_break(result: RuntimeResult<Value>) -> RuntimeResult<Value> {
    match result {
        Err(RuntimeError::BlockBreak(_)) => Ok(Value::Null),
        other => other,
    }
}

/// The Solilang interpreter.
pub struct Interpreter {
    pub(crate) environment: Rc<RefCell<Environment>>,
    pub(crate) coverage_tracker: Option<Arc<Mutex<CoverageTracker>>>,
    pub(crate) current_source_path: Option<PathBuf>,
    pub(crate) call_stack: Vec<StackFrame>,
    pub assertion_count: i64,
    /// Globals of the VM that spawned this interpreter, when it was created to
    /// run an AST fragment on the VM's behalf (concern hooks). Lets
    /// `call_value` dispatch a `VmClosure` back through a VM that can still see
    /// the program's globals. `None` for a standalone interpreter.
    pub(crate) vm_globals: Option<Rc<ahash::AHashMap<String, Value>>>,
    /// Native kernels of the program being run (see `crate::native`). A
    /// top-level `def` that has one binds a function carrying it.
    pub(crate) kernels: Option<crate::native::KernelSet>,
}

#[cfg(test)]
thread_local! {
    /// Interpreters seeded with a copy of a VM's globals
    /// ([`Interpreter::for_vm_fragment`]) on this thread: tests pin the VM
    /// paths that must not build one.
    pub(crate) static VM_FRAGMENTS_BUILT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl Interpreter {
    /// Install the kernels compiled for the program about to run.
    pub fn set_kernels(&mut self, kernels: Option<crate::native::KernelSet>) {
        self.kernels = kernels;
    }

    pub fn new() -> Self {
        Self::new_for_script(None)
    }

    /// Create an interpreter for a standalone script, optionally skipping
    /// heavy self-contained builtin classes and Soli preludes (`Retry`,
    /// `Metrics`, `Mock`) whose names are absent from `needed`.
    pub(crate) fn new_for_script(needed: Option<&std::collections::HashSet<String>>) -> Self {
        crate::install_runtime_hooks();
        let globals = Rc::new(RefCell::new(if needed.is_some() {
            Environment::new()
        } else {
            Environment::with_builtins_capacity()
        }));
        crate::interpreter::builtins::register_builtins_filtered(
            &mut globals.borrow_mut(),
            true,
            needed,
        );
        if crate::interpreter::builtins::wants(needed, &["Retry"]) {
            crate::interpreter::builtins::retry::register_retry_class(&globals)
                .expect("retry stdlib must evaluate");
        }
        if crate::interpreter::builtins::wants(needed, &["Metrics"]) {
            crate::interpreter::builtins::metrics::register_metrics_class(&globals)
                .expect("metrics stdlib must evaluate");
        }
        if crate::interpreter::builtins::wants(needed, &["Mock"]) {
            crate::interpreter::builtins::mock::register_mock_class(&globals)
                .expect("mock stdlib must evaluate");
        }

        Self {
            environment: globals,
            coverage_tracker: None,
            kernels: None,
            current_source_path: None,
            call_stack: Vec::new(),
            assertion_count: 0,
            vm_globals: None,
        }
    }

    /// Interpreter used by `soli db:migrate`. Registers the column-table
    /// schema helpers (`__soli_sql_create_columns`, `__soli_sql_execute`, …)
    /// that request handlers, jobs, and templates must not see.
    pub fn new_for_migrations() -> Self {
        let interp = Self::new();
        crate::interpreter::builtins::sql_ddl::register_sql_ddl_builtins(
            &mut interp.environment.borrow_mut(),
        );
        interp
    }

    /// Create an interpreter for serve mode (skips test builtins to save memory).
    ///
    /// Its own registry, deliberately. Sharing one builtins root per thread
    /// between this, the template engine and the view helpers was tried and
    /// reverted: it measured as no RSS win (a registry is a few hundred KB),
    /// and it changed behaviour in two ways a separate registry never did — a
    /// bare `logger = …` inside a function created a short-lived local instead
    /// of updating the global, and `Model.define_method(…)` mutated a
    /// `Rc<Class>` that outlived the interpreter and so survived a hot reload.
    pub fn new_for_serve() -> Self {
        // `soli serve` installs them in main, but the edge runtime (and any
        // embedder) boots through here: without them `grouped`'s batch loader
        // and the other soli-core hooks are missing (/d1 answered 500 on
        // workerd after the workspace split).
        crate::install_runtime_hooks();
        let globals = Rc::new(RefCell::new(Environment::with_builtins_capacity()));
        register_builtins(&mut globals.borrow_mut(), false);
        crate::interpreter::builtins::retry::register_retry_class(&globals)
            .expect("retry stdlib must evaluate");
        crate::interpreter::builtins::metrics::register_metrics_class(&globals)
            .expect("metrics stdlib must evaluate");
        crate::interpreter::builtins::mock::register_mock_class(&globals)
            .expect("mock stdlib must evaluate");

        Self {
            environment: globals,
            coverage_tracker: None,
            kernels: None,
            current_source_path: None,
            call_stack: Vec::new(),
            assertion_count: 0,
            vm_globals: None,
        }
    }

    /// An interpreter for running an AST fragment on a VM's behalf — concern
    /// hooks (`included do … end`), whose bodies survive only as AST.
    ///
    /// Seeds the environment from the VM's globals so the fragment can see the
    /// program's functions, classes and constants, not just builtins. Bodies
    /// used to run in a bare `Interpreter::new()`, so a hook that called an
    /// application helper failed with `Undefined variable` under `--vm` while
    /// working under `--dev`.
    ///
    /// Globals the fragment assigns are not copied back to the VM: it is meant
    /// to configure the host class (which is behind an `Rc`, so those changes do
    /// propagate), not to mutate program state.
    pub(crate) fn for_vm_fragment(globals: &ahash::AHashMap<String, Value>) -> Self {
        #[cfg(test)]
        VM_FRAGMENTS_BUILT.with(|built| built.set(built.get() + 1));
        // A VM's globals are a copy of an interpreter's environment, builtins
        // included (serve workers and `soli file.sl` both seed them that way),
        // so registering the builtins first only to overwrite them cost a full
        // registry — the bulk of every named-scope call made from the VM. A
        // bare VM (unit tests) has no builtins in its globals and keeps the
        // registry.
        let mut interp = if globals.contains_key("print") {
            Self::with_environment(Rc::new(RefCell::new(Environment::with_builtins_capacity())))
        } else {
            Self::new()
        };
        {
            let mut env = interp.environment.borrow_mut();
            for (name, value) in globals {
                env.define_or_update(name, value.clone());
            }
        }
        interp.vm_globals = Some(Rc::new(globals.clone()));
        interp
    }

    /// An interpreter for running one bound body with `execute_block(body, env)`:
    /// a method bound to a receiver, a block, a validator. `execute_block` runs
    /// the body in the environment it is handed, whose chain is the body's
    /// closure and already sees every builtin, so this one registers none.
    /// `Interpreter::default()` registered the whole registry on every such
    /// call — about 270 µs, against a few µs for a short body.
    pub(crate) fn for_bound_body() -> Self {
        Self::with_environment(Rc::new(RefCell::new(Environment::new())))
    }

    /// Create an interpreter with a pre-built environment (skips register_builtins).
    /// Used by the template engine with a cached builtins environment.
    /// An interpreter for one request of a worker that interleaves several
    /// (`serve::coroutine`): the worker's environment, kernels and coverage,
    /// a call stack of its own.
    pub(crate) fn coroutine_shell(&self) -> Self {
        Self {
            environment: self.environment.clone(),
            coverage_tracker: self.coverage_tracker.clone(),
            kernels: self.kernels.clone(),
            current_source_path: self.current_source_path.clone(),
            call_stack: Vec::new(),
            assertion_count: 0,
            vm_globals: self.vm_globals.clone(),
        }
    }

    pub fn with_environment(environment: Rc<RefCell<Environment>>) -> Self {
        Self {
            environment,
            coverage_tracker: None,
            kernels: None,
            current_source_path: None,
            call_stack: Vec::new(),
            assertion_count: 0,
            vm_globals: None,
        }
    }

    pub fn set_coverage_tracker(&mut self, tracker: Arc<Mutex<CoverageTracker>>) {
        self.coverage_tracker = Some(tracker);
    }

    pub fn set_source_path(&mut self, path: PathBuf) {
        // Absolute but symlink-preserving: see `coverage_path_key`. Every
        // function declared in this file carries the path as its
        // `source_path`, and that is what its line hits are keyed by.
        self.current_source_path = Some(crate::coverage::coverage_path_key_owned(path));
    }

    /// Whether any coverage tracker would record a hit. Checked before the
    /// file path is looked up: that lookup copies the path into a fresh
    /// `PathBuf`, and without a tracker (every `soli serve`) the copy was made
    /// for every expression and statement evaluated, then dropped.
    #[inline(always)]
    pub(crate) fn coverage_active(&self) -> bool {
        self.coverage_tracker.is_some() || crate::coverage::global_coverage_tracker_installed()
    }

    #[inline(always)]
    pub fn record_coverage(&self, line: usize) {
        if !self.coverage_active() {
            return;
        }
        if let Some(ref path) = self.current_file_path() {
            if let Some(ref tracker) = self.coverage_tracker {
                if let Ok(guard) = tracker.lock() {
                    guard.record_line_hit(path, line);
                }
            } else if let Some(global) = crate::coverage::get_global_coverage_tracker() {
                if let Ok(guard) = global.lock() {
                    guard.record_line_hit(path, line);
                }
            }
        }
    }

    pub fn global_env(&self) -> &Rc<RefCell<Environment>> {
        &self.environment
    }

    pub fn increment_assertion_count(&mut self) {
        self.assertion_count += 1;
    }

    /// Serialize the current environment for debugging.
    /// Returns a JSON string with all variables (excluding functions/classes for simplicity).
    /// Also includes view context data if a template error occurred.
    /// Futures are resolved before serialization to capture their actual values.
    pub fn serialize_environment_for_debug(&self) -> String {
        let vars = self.environment.borrow().get_all_variables();
        let mut json_parts = Vec::new();

        for (name, value) in vars {
            // Skip functions and classes - they're not useful in the debug view
            match &value {
                Value::Function(_) | Value::NativeFunction(_) | Value::Class(_) => continue,
                _ => {}
            }

            // Resolve futures before serialization to get their actual values
            let resolved_value = if value.is_future() {
                match value.resolve() {
                    Ok(v) => v,
                    Err(e) => Value::String(format!("<future error: {}>", e).into()),
                }
            } else {
                value
            };

            // Redact anything whose *name* says it holds a secret. This JSON
            // reaches the `env:` line of the production error log, so a local
            // called `password` or `api_token` would otherwise be written out
            // by value every time its handler raised. Same predicate Model
            // serialisation uses, so the two cannot disagree about what counts.
            let json_value = if crate::redaction::looks_sensitive(name.as_str()) {
                format!("{:?}", crate::redaction::REDACTED)
            } else {
                // Nested keys too: `req`, `params` and `cookies` are globals in
                // scope for every handler, none of those names looks sensitive,
                // and the hash used to be serialised verbatim — so the
                // carefully redacted `request:` snapshot was followed three
                // lines down by `req.headers.cookie`,
                // `req.headers.authorization` and `params.password` in the
                // clear. Bounded against cyclic values: this runs on the error
                // path, where a stack overflow aborts the process instead of
                // producing the 500.
                self.value_to_json(&crate::redaction::redact_value_for_debug(&resolved_value))
            };
            json_parts.push(format!(r#""{}": {}"#, name, json_value));
        }

        // Fold in the active view (`render()`) locals so the dev error page can
        // surface the data passed to a template that errored mid-render.
        self.append_view_debug_context(&mut json_parts);

        format!("{{{}}}", json_parts.join(", "))
    }

    /// Serialize a HashMap of variables to JSON string.
    pub fn serialize_environment(&self, vars: &std::collections::HashMap<String, Value>) -> String {
        let mut json_parts = Vec::new();

        for (name, value) in vars {
            // Skip functions and classes
            match value {
                Value::Function(_) | Value::NativeFunction(_) | Value::Class(_) => continue,
                _ => {}
            }

            // Resolve futures before serialization
            let resolved_value = if value.is_future() {
                match value.clone().resolve() {
                    Ok(v) => v,
                    Err(e) => Value::String(format!("<future error: {}>", e).into()),
                }
            } else {
                value.clone()
            };

            // Redact anything whose *name* says it holds a secret. This JSON
            // reaches the `env:` line of the production error log, so a local
            // called `password` or `api_token` would otherwise be written out
            // by value every time its handler raised. Same predicate Model
            // serialisation uses, so the two cannot disagree about what counts.
            let json_value = if crate::redaction::looks_sensitive(name.as_str()) {
                format!("{:?}", crate::redaction::REDACTED)
            } else {
                // Nested keys too: `req`, `params` and `cookies` are globals in
                // scope for every handler, none of those names looks sensitive,
                // and the hash used to be serialised verbatim — so the
                // carefully redacted `request:` snapshot was followed three
                // lines down by `req.headers.cookie`,
                // `req.headers.authorization` and `params.password` in the
                // clear. Bounded against cyclic values: this runs on the error
                // path, where a stack overflow aborts the process instead of
                // producing the 500.
                self.value_to_json(&crate::redaction::redact_value_for_debug(&resolved_value))
            };
            json_parts.push(format!(r#""{}": {}"#, name, json_value));
        }

        // A view error is captured here (the failing controller frame unwinds
        // through `serialize_environment`, not `serialize_environment_for_debug`),
        // so the render locals must be folded in on this path too — otherwise the
        // dev error page shows only the controller env and the `render()` data is
        // lost. The throwaway template interpreter that held those locals is gone
        // by now; the view debug context is the only surviving copy.
        self.append_view_debug_context(&mut json_parts);

        format!("{{{}}}", json_parts.join(", "))
    }

    /// Append the active view (`render()`) data to a list of serialized
    /// `"key": value` JSON fragments, when a template error left a view debug
    /// context set. The render locals appear both as a `_view_data` object and
    /// as individually hoisted top-level keys, skipping any name already present
    /// in `json_parts` (the real environment wins on a collision; the view value
    /// remains reachable under `_view_data`). Shared by both serializers so the
    /// locals survive whichever path captured the environment.
    fn append_view_debug_context(&self, json_parts: &mut Vec<String>) {
        let Some(view_data) = crate::interpreter::builtins::template::get_view_debug_context()
        else {
            return;
        };
        // The render data is redacted exactly as handler locals are: it reaches
        // the same `env:` log line and the same `_soli_errors` sample, and
        // `render("users/reset", {"reset_token": t})` is an ordinary call. The
        // redactor replaces every secret-looking key's value at any depth,
        // including the top-level render keys hoisted below.
        let view_data = crate::redaction::redact_value_for_debug(&view_data);

        // Collect existing variable names to avoid duplicates
        let existing_names: std::collections::HashSet<String> = json_parts
            .iter()
            .filter_map(|part| {
                // Extract key name from "\"key\": value" format
                if part.starts_with('"') {
                    part.split(':').next().and_then(|k| {
                        let k = k.trim().trim_matches('"');
                        if !k.is_empty() {
                            Some(k.to_string())
                        } else {
                            None
                        }
                    })
                } else {
                    None
                }
            })
            .collect();

        // Add view data as a special "_view_data" variable (always add this)
        if !existing_names.contains("_view_data") {
            let view_json = self.value_to_json(&view_data);
            json_parts.push(format!(r#""_view_data": {}"#, view_json));
        }

        // Also extract individual keys from the view data hash for easy access
        // But ONLY if they don't already exist in the environment
        if let Value::Hash(hash) = &view_data {
            for (key, value) in hash.borrow().iter() {
                if let HashKey::String(key_str) = key {
                    // Skip if this key already exists in the environment
                    if existing_names.contains(&**key_str) {
                        continue;
                    }
                    // Skip functions and classes
                    match value {
                        Value::Function(_) | Value::NativeFunction(_) | Value::Class(_) => continue,
                        _ => {}
                    }
                    let value_json = self.value_to_json(value);
                    json_parts.push(format!(r#""{}": {}"#, key_str, value_json));
                }
            }
        }
    }

    /// Convert a Value to a JSON string for debug / error-env dumps.
    ///
    /// Uses the sonic path for normal values; non-JSON-serialisable runtime
    /// types become short placeholder strings so the dump never fails mid-way.
    fn value_to_json(&self, value: &Value) -> String {
        match value {
            Value::Function(_) => "\"<function>\"".to_string(),
            Value::NativeFunction(_) => "\"<native function>\"".to_string(),
            Value::Class(c) => format!("\"<class {}>\"", c.name),
            Value::Future(_) => "\"<future>\"".to_string(),
            Value::Method(_) => "\"<method>\"".to_string(),
            Value::Breakpoint => "\"<breakpoint>\"".to_string(),
            Value::Continue => "\"<continue>\"".to_string(),
            Value::QueryBuilder(_) => "\"<query builder>\"".to_string(),
            Value::Super(c) => format!("\"<super of {}>\"", c.name),
            Value::VmClosure(c) => format!("\"<fn {}>\"", c.proto.name),
            Value::Image(_) => "\"<Image>\"".to_string(),
            Value::ImagePlan(_) => "\"<ImagePlan>\"".to_string(),
            Value::Xml(_) => "\"<Xml>\"".to_string(),
            Value::Deferred(_) => self.value_to_json(&value.force_deferred()),
            other => crate::interpreter::value::stringify_to_string(other)
                .unwrap_or_else(|_| format!("\"<{}>\"", other.type_name())),
        }
    }

    /// Where this interpreter stands between two units of work (requests,
    /// socket events, jobs): its scope and its call depth.
    pub fn engine_mark(&self) -> EngineMark {
        EngineMark {
            environment: self.environment.clone(),
            call_depth: self.call_stack.len(),
            source_path: self.current_source_path.clone(),
        }
    }

    /// Return to `mark`. A no-op after a unit of work that finished; after a
    /// caught panic it undoes what the unwind skipped. Scope swaps
    /// (`execute_block` and friends) restore the previous environment on the
    /// way out, not in a drop guard, so a panic left the worker inside the
    /// dead request's innermost scope: later requests published `params` and
    /// `cookies` into that scope while handlers read them from the real
    /// globals, still holding the panicking request's values. The frames a
    /// panic skipped popping piled up the same way, until every handler on the
    /// worker failed with "call stack too deep".
    pub fn restore_engine_mark(&mut self, mark: EngineMark) {
        self.environment = mark.environment;
        self.current_source_path = mark.source_path;
        // The outermost frame the unwind skipped closes the debug frames
        // opened above it (its flamegraph span, its profiler stack entry).
        if let Some(debug_mark) = self
            .call_stack
            .get(mark.call_depth..)
            .and_then(|skipped| skipped.iter().find_map(|frame| frame.debug_mark))
        {
            crate::debug::return_to(debug_mark);
        }
        self.call_stack.truncate(mark.call_depth);
    }

    /// Push a frame onto the call stack.
    /// If `source_path` is provided, it takes precedence over `current_source_path`.
    pub(crate) fn push_frame(
        &mut self,
        function_name: &str,
        span: Span,
        source_path: Option<String>,
    ) {
        let file_path = source_path.or_else(|| {
            self.current_source_path
                .as_ref()
                .map(|p| p.to_string_lossy().to_string())
        });
        // Both engines report every Soli frame to `crate::debug`: the dev
        // flamegraph's `fn` spans and the sampling profiler's stacks. One
        // relaxed load when nothing listens. The definition site goes along,
        // so an anonymous lambda (an empty `function_name`) still says where
        // in the source it came from.
        let debug_mark = if crate::debug::active() {
            Some(crate::debug::enter(
                function_name,
                file_path.as_deref(),
                span.line_usize(),
            ))
        } else {
            None
        };
        self.call_stack.push(StackFrame {
            function_name: function_name.to_string(),
            file_path,
            line: span.line_usize(),
            column: span.column_usize(),
            debug_mark,
        });
    }

    /// Pop a frame from the call stack.
    pub(crate) fn pop_frame(&mut self) {
        if let Some(StackFrame {
            debug_mark: Some(mark),
            ..
        }) = self.call_stack.pop()
        {
            crate::debug::return_to(mark);
        }
    }

    /// Get the current file path from the call stack (top frame) or fallback to current_source_path.
    pub(crate) fn current_file_path(&self) -> Option<PathBuf> {
        self.call_stack
            .last()
            .and_then(|frame| frame.file_path.as_ref())
            .map(PathBuf::from)
            .or_else(|| self.current_source_path.clone())
    }

    /// Get the current call stack as formatted strings.
    /// Returns frames from outermost (entry point) to innermost (most recent call).
    pub fn get_stack_trace(&self) -> Vec<String> {
        self.call_stack
            .iter()
            .map(|frame| {
                let file = frame
                    .file_path
                    .as_ref()
                    .cloned()
                    .unwrap_or_else(|| "unknown".to_string());
                format!("{} at {}:{}", frame.function_name, file, frame.line)
            })
            .collect()
    }

    /// Interpret a complete program.
    pub fn interpret(&mut self, program: &Program) -> RuntimeResult<()> {
        for stmt in &program.statements {
            // A `throw` at the top level, with no enclosing `try`, is an
            // uncaught exception and must stop the program. This discarded the
            // control-flow result, so the throw evaporated and the *next
            // statement ran*: `throw "boom"` followed by anything printed that
            // anything and exited 0. Only the tree-walker did this — the VM has
            // always reported it — so a script that raised passed under
            // `soli run` and `soli test` and failed under `soli serve`.
            //
            // A top-level `return` ends the program, which is what the VM has
            // always done and what the construct can only mean at file scope.
            // This engine ignored it, so a script guarding its own work —
            //
            //     unless reachable
            //         print("nothing to measure")
            //         return
            //     end
            //
            // — printed the message and then fell straight into the code the
            // guard was written to skip. Two engines, two answers, and the
            // wrong one was the one `soli run` and `soli test` used.
            //
            // Break/Continue outside a loop stay ignored: unlike `return` they
            // name no sensible whole-program action.
            match self.execute(stmt)? {
                ControlFlow::Throw(value) => {
                    return Err(RuntimeError::Thrown {
                        value,
                        span: stmt.span,
                    });
                }
                ControlFlow::Return(_) => return Ok(()),
                ControlFlow::Normal(_) | ControlFlow::Break | ControlFlow::Continue => {}
            }
        }
        Ok(())
    }

    /// Execute `statements` in an environment already wrapped in Rc<RefCell<>>.
    ///
    /// Reuses the caller's `Rc<RefCell<Environment>>` — no per-call allocation
    /// of the Rc or the inner HashMaps. Intended for hot iterator callbacks
    /// (array_map/filter/each/reduce) where the same lambda env is used across
    /// many iterations; callers are expected to update the loop-variable slot
    /// in-place via `define_or_update` between calls.
    pub(crate) fn execute_block_in(
        &mut self,
        statements: &[Stmt],
        env: Rc<RefCell<Environment>>,
    ) -> RuntimeResult<ControlFlow> {
        let previous = std::mem::replace(&mut self.environment, env);
        let mut result = Ok(ControlFlow::Normal(Value::Null));
        for stmt in statements {
            // Release the previous statement's value first. Held across the
            // next statement, a copy of `buf` from `buf = buf + x` shares the
            // buffer, so the following `buf << y` has to copy the whole string.
            if let Ok(ControlFlow::Normal(value)) = &mut result {
                *value = Value::Null;
            }
            result = self.execute(stmt);
            match result {
                Err(_) => break,
                Ok(ControlFlow::Return(_)) => break,
                Ok(ControlFlow::Throw(_)) => break,
                Ok(ControlFlow::Normal(_)) => {}
                Ok(ControlFlow::Continue) => break,
                // Stop running statements and hand `Break` to the caller so it
                // reaches the enclosing loop.
                Ok(ControlFlow::Break) => break,
            }
        }
        self.environment = previous;
        result
    }

    pub(crate) fn execute_block(
        &mut self,
        statements: &[Stmt],
        env: Environment,
    ) -> RuntimeResult<ControlFlow> {
        let previous = std::mem::replace(&mut self.environment, Rc::new(RefCell::new(env)));

        let mut result = Ok(ControlFlow::Normal(Value::Null));
        for stmt in statements {
            // Release the previous statement's value first. Held across the
            // next statement, a copy of `buf` from `buf = buf + x` shares the
            // buffer, so the following `buf << y` has to copy the whole string.
            if let Ok(ControlFlow::Normal(value)) = &mut result {
                *value = Value::Null;
            }
            result = self.execute(stmt);
            match result {
                Err(_) => break,
                Ok(ControlFlow::Return(_)) => break,
                Ok(ControlFlow::Throw(_)) => break,
                Ok(ControlFlow::Normal(_)) => {}
                Ok(ControlFlow::Continue) => break,
                // Stop running statements and hand `Break` to the caller so it
                // reaches the enclosing loop.
                Ok(ControlFlow::Break) => break,
            }
        }

        // Capture environment and stack trace BEFORE restoring if there's an error
        // This preserves local variables for debugging
        let result = match result {
            // `Thrown` is exempt alongside breakpoints: wrapping it would
            // replace the thrown value with its rendering, and the `catch`
            // that unwraps it would get a string. It also skips serializing
            // the environment for a throw that is about to be caught.
            //
            // Measured through a server, all responses 200 so no error page is
            // involved, median of 250 requests (X-Soli-Render-Us):
            //
            //     no error raised                      26 us
            //     throw caught      (exempt, this arm) 29 us   +3 us
            //     forbidden() caught (env captured)   108 us  +82 us
            //
            // So the capture costs ~80 us — three times the entire cost of a
            // successful handler — and every error that is NOT a user `throw`
            // still pays it, including the RecordNotFound behind every 404 and
            // the forbidden() behind every 403.
            //
            // Do NOT "optimise" this away by gating it on dev mode. The obvious
            // reading — that the capture only feeds the dev error page — is
            // wrong: `serve::error_logging::log_production_error` writes this
            // JSON into the production error log under `env:`, and its call
            // sites are not dev-gated. Skipping the capture in production would
            // turn every logged error's locals into
            // `<no environment captured>`.
            //
            // It has to be captured *here*, at the raise site, rather than at
            // the top: by the time the serve layer handles the error the inner
            // frames are gone, so its `serialize_environment_for_debug()`
            // fallback can only see the outermost one. The 80 us buys the
            // locals of the frame that actually failed.
            //
            // So the trade is "80 us per error" against "locals in production
            // error logs", not against nothing.
            //
            // Verified, not inferred: a non-dev server serving a handler that
            // raises writes `env: {"secret_local": "...", "bad": [1], ...}` —
            // the failing frame's locals, by value. Which is also worth a
            // second look on its own merits: a local holding a token or a
            // password ends up in the log. That is a policy question separate
            // from the cost, and it cuts the other way from "keep capturing".
            // See
            // tasks/todo/error-paths-serialize-the-environment-in-production.md
            // (untracked — `tasks*` is gitignored — so this lives here).
            Err(e) if !e.is_breakpoint() && !e.is_thrown() && e.breakpoint_env_json().is_none() => {
                let captured_env = self.environment.borrow().get_all_variables();
                let env_json = self.serialize_environment(&captured_env);

                // Get current file path for error location.
                // Prefer the top stack frame's file (e.g., a helper's source
                // path) over `current_source_path`, which is the entry
                // script and would otherwise mislabel errors thrown from
                // helpers/imported functions with the caller's filename.
                let file_path = self
                    .current_file_path()
                    .map(|p| p.to_string_lossy().to_string())
                    .unwrap_or_else(|| "unknown".to_string());

                // Capture stack trace and update the last frame with actual error line
                let mut stack_trace = self.get_stack_trace();

                // Get the current function name from the last stack frame
                let func_name = self
                    .call_stack
                    .last()
                    .map(|f| f.function_name.clone())
                    .unwrap_or_else(|| "unknown".to_string());

                // Replace the last frame with one that has the actual error line number
                if !stack_trace.is_empty() {
                    stack_trace.pop();
                }
                stack_trace.push(format!("{} at {}:{}", func_name, file_path, e.span().line));

                Err(RuntimeError::with_env_from(&e, env_json, stack_trace))
            }
            other => other,
        };

        let block_env = std::mem::replace(&mut self.environment, previous);
        // This frame owned the block's scope. Anything still holding it
        // captured it — usually legitimately, but a `fn`/`def` bound in the
        // block that captures the block is a cycle `Rc` never frees; see
        // `break_self_cycle` for when dropping the bindings is unobservable.
        // Must run after the restore (the replaced `self.environment` was one
        // more reference) and before `result` is dropped (a returned or
        // thrown closure is one more reference on the function, which is
        // what marks it as escaped).
        if Rc::strong_count(&block_env) > 1 {
            break_self_cycle(&block_env, 1);
        }
        result
    }

    /// The value of a parameter's default, for a call of `func` whose earlier
    /// parameters are `bound`. Evaluated in a scope of the call, as the VM
    /// does: it reads `this`, the parameters before it and what the function
    /// closes over, not the caller's locals.
    pub(crate) fn evaluate_param_default(
        &mut self,
        func: &Function,
        default: &Expr,
        this: Option<Value>,
        bound: &[Value],
    ) -> RuntimeResult<Value> {
        if matches!(
            default.kind,
            ExprKind::IntLiteral(_)
                | ExprKind::FloatLiteral(_)
                | ExprKind::StringLiteral(_)
                | ExprKind::BoolLiteral(_)
                | ExprKind::Null
        ) {
            return self.evaluate(default);
        }
        let mut env = Environment::for_call_of(func);
        if let Some(this) = this {
            env.define("this".to_string(), this);
        }
        for (param, value) in func.params.iter().zip(bound) {
            env.define(param.name.clone(), value.clone());
        }
        if let Some(ref superclass) = func.defining_superclass {
            env.define(
                "__defining_superclass__".to_string(),
                Value::Class(superclass.clone()),
            );
        }
        let caller = std::mem::replace(&mut self.environment, Rc::new(RefCell::new(env)));
        let value = self.evaluate(default);
        self.environment = caller;
        value
    }

    /// Call a function with the given arguments and return the result.
    pub(crate) fn call_function(
        &mut self,
        func: &Function,
        arguments: Vec<Value>,
    ) -> RuntimeResult<Value> {
        self.call_function_with_this(func, None, arguments)
    }

    /// Like [`Self::call_function`], but optionally binds `this` directly in
    /// the call environment. This is the direct instance-method invocation
    /// path: the caller passes the class's method `Rc<Function>` as-is plus
    /// the receiver, instead of allocating a bound `Function` whose
    /// construction deep-clones the entire method body AST per call (the old
    /// `instance_member_access` → `call_value` route, still used when a
    /// method is accessed as a value rather than called).
    pub(crate) fn call_function_with_this(
        &mut self,
        func: &Function,
        this: Option<Value>,
        mut arguments: Vec<Value>,
    ) -> RuntimeResult<Value> {
        // A caller that checked no arity (a job, a mailer, an event) leaves
        // the defaults to fill.
        while arguments.len() < func.params.len() {
            let Some(default) = func.param_default_value(arguments.len()) else {
                break;
            };
            let value = self.evaluate_param_default(func, default, this.clone(), &arguments)?;
            arguments.push(value);
        }

        // A native kernel answers first; when it declines (an overflow, an
        // argument of another type, …) the body below runs as if it had none,
        // and raises whatever it raises. Not under coverage: a line a kernel
        // ran would never be counted.
        if let (Some(kernel), None) = (&func.kernel, &this) {
            if self.coverage_tracker.is_none() {
                let closure = &func.closure;
                let bound = |name: &str| match closure.borrow().get(name) {
                    Some(Value::Function(f)) => f.kernel.as_ref().map(|k| k.id()),
                    _ => None,
                };
                if let Some(value) = kernel.try_call(&arguments, self.call_stack.len(), bound) {
                    return Ok(value);
                }
            }
        }

        // Guard against unbounded recursion: native stack frames are consumed
        // per call, so runaway recursion would abort the process — a stack
        // overflow does not unwind and cannot be caught by `try`/`catch_unwind`.
        if self.call_stack.len() >= MAX_CALL_DEPTH {
            let span = func.span.unwrap_or_else(|| Span::new(0, 0, 1, 1));
            return Err(RuntimeError::new(
                format!(
                    "call stack too deep ({MAX_CALL_DEPTH} frames) in \"{}\" — unbounded recursion?",
                    func.name
                ),
                span,
            ));
        }
        // Push stack frame with the function's source path (where it was defined)
        let span = func.span.unwrap_or_else(|| Span::new(0, 0, 1, 1));
        self.push_frame(&func.name, span, func.source_path.clone());

        // Try to take the cached call env; on a recursive call the slot is
        // None and we fall back to allocating a fresh one. For instance
        // methods the slot lives on the class's shared method `Rc`, so the
        // env is reused across receivers — `reset_for_call` wipes all
        // bindings (including the previous `this`) before rebinding.
        let call_env_rc = match func.cached_env.borrow_mut().take() {
            Some(cached) => {
                cached.borrow_mut().reset_for_call();
                cached
            }
            None => Rc::new(RefCell::new(Environment::for_call_of(func))),
        };

        {
            let mut call_env_inner = call_env_rc.borrow_mut();
            if let Some(this_val) = this {
                call_env_inner.define("this".to_string(), this_val);
            }
            for (param, value) in func.params.iter().zip(arguments) {
                call_env_inner.define(param.name.clone(), value);
            }

            // Store defining_superclass for super calls
            if let Some(ref sc) = func.defining_superclass {
                call_env_inner.define(
                    "__defining_superclass__".to_string(),
                    Value::Class(sc.clone()),
                );
            }
        }

        // Store reference to capture environment on error and to re-cache after.
        let env_for_capture = call_env_rc.clone();

        // Execute the function body — reuse call_env_rc directly rather than
        // cloning the inner Environment (which would allocate 2 fresh HashMaps
        // per call only to throw them away).
        crate::tree_log::note_fn(func);
        let result = match self.execute_block_in(&func.body, call_env_rc) {
            // A `-> Void` body's last value is nobody's answer; an explicit
            // `return x` is.
            Ok(ControlFlow::Normal(_)) if returns_void(func.return_type.as_ref()) => {
                Ok(Value::Null)
            }
            Ok(ControlFlow::Normal(v)) => Ok(v),
            Ok(ControlFlow::Return(return_value)) => Ok(return_value),
            // A stray `break` outside a loop stops the body. In a block (a
            // lambda) it also stops what called the block: the iterator, or
            // the `def` that called it, answers nil (#651). It used to end
            // only the block, so the iterator went on as after `next`.
            Ok(ControlFlow::Break) if func.name == "<lambda>" => {
                Err(RuntimeError::BlockBreak(span))
            }
            Ok(ControlFlow::Continue) | Ok(ControlFlow::Break) => Ok(Value::Null),
            // A block this function called broke: the function stops and
            // answers nil, as Ruby's `break` leaves the method that yielded.
            Err(RuntimeError::BlockBreak(_)) if func.name != "<lambda>" => Ok(Value::Null),
            // Carry the thrown *value* across the call boundary rather than
            // its rendering — a `catch` further up rebuilds the value from
            // this, so `throw {"code": 404}` is still a hash when caught.
            Ok(ControlFlow::Throw(e)) => Err(RuntimeError::Thrown {
                value: e,
                span: Span::default(),
            }),
            Err(e) => {
                // Preserve errors that already have captured environment
                // (breakpoint or WithEnv), and user throws in flight — those
                // carry a value that must not be flattened to its rendering.
                if e.is_breakpoint() || e.is_thrown() || e.breakpoint_env_json().is_some() {
                    Err(e)
                } else {
                    // Capture the local environment before it's lost
                    let captured_env = env_for_capture.borrow().get_all_variables();
                    let env_json = self.serialize_environment(&captured_env);

                    // Capture stack trace before popping frame and rewrite the
                    // deepest frame so it points at the actual error line
                    // rather than the function-definition line. Without this
                    // the dev error page highlights the `def` line instead of
                    // the offending statement inside the function.
                    let mut stack_trace = self.get_stack_trace();
                    if let Some(frame) = self.call_stack.last() {
                        let file = frame
                            .file_path
                            .clone()
                            .unwrap_or_else(|| "unknown".to_string());
                        if !stack_trace.is_empty() {
                            stack_trace.pop();
                        }
                        stack_trace.push(format!(
                            "{} at {}:{}",
                            frame.function_name,
                            file,
                            e.span().line
                        ));
                    }

                    Err(RuntimeError::with_env_from(&e, env_json, stack_trace))
                }
            }
        };

        // Validate return type if annotated
        let result = match result {
            Ok(ref value) => {
                if let Some(ref expected_type) = func.return_type {
                    if !value_matches_type(value, expected_type) {
                        Err(RuntimeError::General {
                            message: format!(
                                "function '{}' expected to return {}, got {}",
                                func.name,
                                expected_type,
                                value.type_name()
                            ),
                            span,
                        })
                    } else {
                        result
                    }
                } else {
                    result
                }
            }
            _ => result,
        };

        // Pop stack frame
        self.pop_frame();

        // Return the env to the per-Function cache for the next call, but
        // only if no one else holds a reference to it. A closure created
        // inside this call captures the env via Rc::clone — reusing it
        // would corrupt the captured state (`makeAdder(5)` then
        // `makeAdder(10)` must produce two independent `n` bindings).
        //
        // strong_count == 1 means `env_for_capture` is the sole remaining Rc
        // (self.environment was restored, dropping that reference). A nested
        // (recursive) call may have already populated the slot — in that case
        // we simply drop env_for_capture and keep the slot's current value.
        // Memory leak M4. A nested `def helper` or `helper = fn(x) {...}`
        // binds, in this call's env, a Function whose `closure` is that same
        // env: env -> binding -> Function -> closure -> env. With no cycle
        // collector the env — and every local in it, query results included —
        // outlived every such call. When the only remaining references are
        // that cycle's own (`break_self_cycle` proves it by counting: each
        // internal function referenced by nothing but this env's bindings,
        // each reference to the env one of theirs, plus `env_for_capture`),
        // no Soli code can reach the env again, so dropping its bindings is
        // unobservable and lets the env be parked below. A closure that
        // escaped by any route (returned — `result` still holds it here —
        // stored in a global, array, hash or field, thrown, or the scope of a
        // recursive frame still running) is one reference the proof cannot
        // account for, so the env is left alone exactly as before.
        if Rc::strong_count(&env_for_capture) > 1 {
            break_self_cycle(&env_for_capture, 1);
        }

        if func.cached_env.borrow().is_none() && Rc::strong_count(&env_for_capture) == 1 {
            // Empty it before parking it: the slot lives as long as the
            // function, so a cached env still holding this call's locals kept
            // them (a request's records, `this`) alive until the next call —
            // for a function called once per boot, for the worker's life.
            // Sole owner, so nothing can observe the bindings go.
            env_for_capture.borrow_mut().reset_for_call();
            *func.cached_env.borrow_mut() = Some(env_for_capture);
        }

        result
    }

    /// Execute a constructor body with a call-stack frame carrying the
    /// constructor's defining file, so coverage, stack traces, and the
    /// flamegraph attribute constructor-body lines to the class's source
    /// file — exactly like `call_function_with_this` does for methods.
    /// Without the frame, constructor hits attribute to the *caller* and
    /// are dropped from coverage as test-directory lines.
    pub(crate) fn execute_constructor_body(
        &mut self,
        ctor: &Function,
        ctor_env: Environment,
    ) -> RuntimeResult<()> {
        let span = ctor.span.unwrap_or_else(|| Span::new(0, 0, 1, 1));
        if self.call_stack.len() >= MAX_CALL_DEPTH {
            return Err(RuntimeError::new(
                format!(
                    "call stack too deep ({MAX_CALL_DEPTH} frames) in \"{}\" — unbounded recursion?",
                    ctor.name
                ),
                span,
            ));
        }
        self.push_frame(&ctor.name, span, ctor.source_path.clone());
        // No `?` between push and pop, so the frame is always popped — but
        // real errors must propagate: discarding them here silently swallowed
        // failures raised inside constructor bodies (e.g. the call-depth
        // guard), turning runaway recursion into a silent no-op.
        crate::tree_log::note_fn(ctor);
        let result = self.execute_block(&ctor.body, ctor_env);
        self.pop_frame();
        match result {
            // A real error (e.g. the call-depth guard) must propagate — the
            // old unconditional discard silently swallowed failures raised
            // inside constructor bodies. Ordinary completion, `return`, and
            // user `throw` control flow all collapse to `Ok(())` here.
            Err(e) => Err(e),
            Ok(_) => Ok(()),
        }
    }
}

impl Default for Interpreter {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod return_type_enforcement_tests {
    use super::*;
    use crate::lexer::Scanner;
    use crate::parser::Parser;

    fn run(source: &str) -> Result<(), String> {
        let tokens = Scanner::new(source)
            .scan_tokens()
            .map_err(|e| e.to_string())?;
        let program = Parser::new(tokens).parse().map_err(|e| e.to_string())?;
        let mut interpreter = Interpreter::new();
        interpreter.interpret(&program).map_err(|e| e.to_string())
    }

    /// Run `source` on a thread with a realistic stack, for the two tests that
    /// deliberately recurse to [`MAX_CALL_DEPTH`].
    ///
    /// libtest gives each test a 2 MiB thread. Nothing in Soli runs interpreted
    /// code on a stack that small: `soli run` uses the process's main thread
    /// (8 MiB by default) and every serve/job worker is spawned with
    /// `server_constants::worker_stack_bytes()`, 64 MiB. The depth cap is sized
    /// against *those* contexts, and it holds in them — the release binary
    /// answers unbounded recursion with `call stack too deep (256 frames)` and
    /// exits 70, on both the tree-walker and the VM.
    ///
    /// On libtest's own thread it does not, and cannot be made to: with
    /// `debug_assertions` off the cap is 256 frames, and a build without fat
    /// LTO — `[profile.ci]` sets `lto = false`, which is what CI runs — has
    /// larger frames than the LTO'd release build the number was measured
    /// against. The overflow aborts the process without unwinding, so it took
    /// the whole test binary with it and every test after these two went
    /// unreported.
    ///
    /// Giving the thread a worker-sized stack tests what the name claims — that
    /// the *cap* stops the recursion, before the stack does — instead of
    /// measuring libtest's default.
    fn run_on_worker_sized_stack(source: &'static str) -> Result<(), String> {
        std::thread::Builder::new()
            .name("deep-recursion-test".into())
            .stack_size(crate::serve::server_constants::worker_stack_bytes())
            .spawn(move || run(source))
            .expect("spawning the test thread must succeed")
            .join()
            .expect("the interpreter must return an error, not overflow the stack")
    }

    /// Infinite recursion through the tree-walking interpreter must yield a
    /// catchable error, never a native stack overflow (which aborts without
    /// unwinding).
    #[test]
    fn unbounded_recursion_errors_instead_of_overflowing() {
        let source = r#"
            fn loop_forever() {
                loop_forever();
            }
            loop_forever();
        "#;
        let err = run_on_worker_sized_stack(source).expect_err("unbounded recursion must error");
        assert!(err.contains("too deep"), "unexpected error: {err}");
    }

    /// Constructor recursion (`new` inside its own `new`) must be caught too.
    #[test]
    fn unbounded_constructor_recursion_errors_instead_of_overflowing() {
        let source = r#"
            class Rec {
                new() {
                    let again = Rec();
                }
            }
            Rec();
        "#;
        let err = run_on_worker_sized_stack(source)
            .expect_err("unbounded constructor recursion must error");
        assert!(err.contains("too deep"), "unexpected error: {err}");
    }

    #[test]
    fn test_correct_return_type_string() {
        let src = r#"
fn greet() -> String
  return "hello"
end
greet()
"#;
        assert!(run(src).is_ok());
    }

    #[test]
    fn test_correct_return_type_int() {
        let src = r#"
fn add() -> Int
  return 42
end
add()
"#;
        assert!(run(src).is_ok());
    }

    #[test]
    fn test_wrong_return_type_int_instead_of_string() {
        let src = r#"
fn greet() -> String
  return 42
end
greet()
"#;
        let result = run(src);
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(
            err.contains("expected to return String"),
            "Error was: {}",
            err
        );
        assert!(err.contains("got int"), "Error was: {}", err);
    }

    #[test]
    fn test_nullable_return_type_allows_null() {
        let src = r#"
fn maybe_name() -> String?
  return null
end
maybe_name()
"#;
        let result = run(src);
        assert!(result.is_ok(), "Expected Ok, got Err: {:?}", result.err());
    }

    #[test]
    fn test_nullable_return_type_allows_value() {
        let src = r#"
fn maybe_name() -> String?
  return "Alice"
end
maybe_name()
"#;
        let result = run(src);
        assert!(result.is_ok(), "Expected Ok, got Err: {:?}", result.err());
    }

    #[test]
    fn test_nullable_return_type_rejects_wrong_type() {
        let src = r#"
fn maybe_name() -> String?
  return 42
end
maybe_name()
"#;
        let result = run(src);
        assert!(result.is_err());
    }

    #[test]
    fn test_unannotated_function_allows_anything() {
        let src = r#"
fn flexible()
  return 42
end
flexible()
"#;
        assert!(run(src).is_ok());
    }

    #[test]
    fn test_lambda_with_return_type() {
        let src = r#"
let f = fn(x) -> Int
  return x + 1
end
f(5)
"#;
        assert!(run(src).is_ok());
    }

    #[test]
    fn test_lambda_with_wrong_return_type() {
        let src = r#"
let f = fn(x) -> Int
  return "not an int"
end
f(5)
"#;
        let result = run(src);
        assert!(result.is_err());
    }

    #[test]
    fn test_bool_return_type() {
        let src = r#"
fn is_even(n) -> Bool
  return n % 2 == 0
end
is_even(4)
"#;
        assert!(run(src).is_ok());
    }

    #[test]
    fn test_array_return_type() {
        let src = r#"
fn get_list() -> Array
  return [1, 2, 3]
end
get_list()
"#;
        assert!(run(src).is_ok());
    }

    #[test]
    fn test_hash_return_type() {
        let src = r#"
fn get_map() -> Hash
  return { "a" => 1 }
end
get_map()
"#;
        assert!(run(src).is_ok());
    }

    #[test]
    fn test_implicit_null_return_fails_for_typed_function() {
        let src = r#"
fn greet() -> String
  let x = 1
end
greet()
"#;
        let result = run(src);
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(
            err.contains("expected to return String"),
            "Error was: {}",
            err
        );
    }

    #[test]
    fn test_void_return_type_allows_null() {
        let src = r#"
fn do_stuff() -> Void
  let x = 1
end
do_stuff()
"#;
        assert!(run(src).is_ok());
    }

    #[test]
    fn test_void_return_type_rejects_value() {
        let src = r#"
fn do_stuff() -> Void
  return 42
end
do_stuff()
"#;
        let result = run(src);
        assert!(result.is_err());
    }
}

#[cfg(test)]
mod helper_error_path_tests {
    use super::*;
    use crate::lexer::Scanner;
    use crate::parser::Parser;

    /// Regression test: an error thrown from inside a helper function (loaded
    /// from a different file than the entry script) must report the helper's
    /// path, not the entry script's path. Prior to the fix, `execute_block`
    /// derived the file_path from `current_source_path` (the entry file),
    /// which mislabeled errors raised inside `if`/`while`/block constructs
    /// nested in a helper as belonging to the caller's file.
    #[test]
    fn error_in_helper_block_reports_helper_path_not_entry_path() {
        // A helper with the offending reference inside an `if` block — that
        // block is dispatched through `execute_block`, the path with the bug.
        let helper_src = "fn buggy_helper { if true { return missing_var; } }";
        let helper_path = "/fake/app/helpers/buggy_helper.sl".to_string();
        let helper_tokens = Scanner::new(helper_src).scan_tokens().unwrap();
        let helper_program = Parser::new(helper_tokens).parse().unwrap();

        let mut interpreter = Interpreter::new();
        let helper_func = helper_program
            .statements
            .iter()
            .find_map(|s| match &s.kind {
                StmtKind::Function(decl) => Some(Function::from_decl(
                    decl,
                    interpreter.environment.clone(),
                    Some(helper_path.clone()),
                )),
                _ => None,
            })
            .expect("helper function should parse");

        interpreter.environment.borrow_mut().define(
            "buggy_helper".to_string(),
            Value::Function(Rc::new(helper_func)),
        );

        // Pretend the script being executed is a middleware/controller — the
        // same situation as the bug report (cors.sl as entry, helper.sl as
        // the file containing the actual offending line).
        interpreter.set_source_path(PathBuf::from("/fake/app/middleware/cors.sl"));

        let caller_tokens = Scanner::new("buggy_helper();").scan_tokens().unwrap();
        let caller_program = Parser::new(caller_tokens).parse().unwrap();
        let err = interpreter
            .interpret(&caller_program)
            .expect_err("expected an UndefinedVariable error from inside the helper");

        let stack_trace = err
            .breakpoint_stack_trace()
            .expect("error should carry a captured stack trace");

        let any_helper = stack_trace.iter().any(|f| f.contains("buggy_helper.sl"));
        let any_entry = stack_trace.iter().any(|f| f.contains("cors.sl"));
        assert!(
            any_helper,
            "stack trace should mention the helper file, got: {:?}",
            stack_trace
        );
        assert!(
            !any_entry,
            "stack trace should not mention the entry file, got: {:?}",
            stack_trace
        );
    }
}

#[cfg(test)]
mod safe_navigation_tests {
    use crate::interpreter::value::Value;
    use crate::lexer::Scanner;
    use crate::parser::Parser;

    use super::Interpreter;

    fn eval(source: &str) -> Value {
        let tokens = Scanner::new(source).scan_tokens().unwrap();
        let program = Parser::new(tokens).parse().unwrap();
        let mut interpreter = Interpreter::new();
        interpreter.interpret(&program).unwrap();
        // Read the result variable from the environment
        let val = interpreter
            .environment
            .borrow()
            .get("result")
            .unwrap_or(Value::Null);
        val
    }

    #[test]
    fn test_safe_nav_null_returns_null() {
        let val = eval("let x = null; let result = x&.name;");
        assert_eq!(val, Value::Null);
    }

    #[test]
    fn test_safe_nav_non_null_returns_field() {
        // Use hash for field access since it's simpler and well-tested
        let val = eval(
            r#"
let u = { "name" => "Alice" }
let result = u&.name
"#,
        );
        assert_eq!(val, Value::String("Alice".into()));
    }

    #[test]
    fn test_safe_nav_method_null() {
        let val = eval(
            r#"
let x = null
let result = x&.greet()
"#,
        );
        assert_eq!(val, Value::Null);
    }

    #[test]
    fn test_safe_nav_method_non_null() {
        // Use array with a method to test non-null safe nav method call
        let val = eval(
            r#"
let arr = [3, 1, 2]
let result = arr&.length()
"#,
        );
        assert_eq!(val, Value::Int(3));
    }

    #[test]
    fn test_safe_nav_chained_null_at_first() {
        let val = eval("let x = null; let result = x&.inner&.field;");
        assert_eq!(val, Value::Null);
    }

    #[test]
    fn test_safe_nav_chained_non_null() {
        let val = eval(
            r#"
let u = { "address" => { "city" => "Paris" } }
let result = u&.address&.city
"#,
        );
        assert_eq!(val, Value::String("Paris".into()));
    }

    #[test]
    fn test_safe_nav_with_nullish_coalescing() {
        let val = eval(r#"let x = null; let result = x&.name ?? "default";"#);
        assert_eq!(val, Value::String("default".into()));
    }

    #[test]
    fn test_safe_nav_on_non_null_with_nullish() {
        let val = eval(
            r#"
let u = { "name" => "Eve" }
let result = u&.name ?? "default"
"#,
        );
        assert_eq!(val, Value::String("Eve".into()));
    }
}

#[cfg(test)]
mod interpreter_drop_tests {
    use super::*;

    // A throwaway interpreter is built for every call of a named scope, a
    // user method on a primitive, a validator... Its builtins registry must
    // go when it does, or a long-lived server keeps one per call.
    #[test]
    fn dropping_an_interpreter_frees_its_globals() {
        let interp = Interpreter::new();
        let globals = Rc::downgrade(&interp.environment);
        drop(interp);
        assert!(
            globals.upgrade().is_none(),
            "the builtins registry outlived its interpreter"
        );
    }

    // The per-function cached call env lives as long as the function; it must
    // not keep the last call's locals alive until the next call.
    #[test]
    fn a_parked_call_env_holds_no_locals() {
        let source = "def keep(x) { let held_local = [x, x]; held_local.length }";
        let tokens = crate::lexer::Scanner::new(source).scan_tokens().unwrap();
        let program = crate::parser::Parser::new(tokens).parse().unwrap();
        let mut interp = Interpreter::new();
        interp.interpret(&program).unwrap();
        let Some(Value::Function(func)) = interp.environment.borrow().get("keep") else {
            panic!("keep is not a function");
        };
        interp.call_function(&func, vec![Value::Int(7)]).unwrap();

        let parked = func
            .cached_env
            .borrow()
            .clone()
            .expect("env parked for reuse");
        let parked = parked.borrow();
        assert!(
            parked.get("held_local").is_none(),
            "a local outlived its call"
        );
        assert!(parked.get("x").is_none(), "a parameter outlived its call");
    }

    fn run_source(interp: &mut Interpreter, source: &str) {
        let tokens = crate::lexer::Scanner::new(source).scan_tokens().unwrap();
        let program = crate::parser::Parser::new(tokens).parse().unwrap();
        interp.interpret(&program).unwrap();
    }

    fn user_fn(interp: &Interpreter, name: &str) -> Rc<Function> {
        let found = interp.environment.borrow().get(name);
        match found {
            Some(Value::Function(func)) => func,
            _ => panic!("{name} is not a function"),
        }
    }

    fn global(interp: &Interpreter, name: &str) -> Value {
        let found = interp.environment.borrow().get(name);
        found.unwrap_or(Value::Null)
    }

    fn rows(count: i64) -> Rc<RefCell<Vec<Value>>> {
        Rc::new(RefCell::new((0..count).map(Value::Int).collect()))
    }

    // M4: a nested `def` and a `fn` bound in a call's env capture that env,
    // which closes a cycle `Rc` alone never frees. When neither escapes, the
    // call must not keep its locals (here: the argument array) alive.
    #[test]
    fn a_call_env_with_a_non_escaping_closure_is_freed() {
        let mut interp = Interpreter::new();
        run_source(
            &mut interp,
            r#"
def work(rows) {
    helper = fn(n) { n + rows.length }
    def nested(n) { helper(n) * 2 }
    nested(1)
}

def work_in_block(rows) {
    total = 0
    if true {
        inner = fn(n) { n + rows.length }
        total = inner(1)
    }
    total
}

def depth(n) {
    helper = fn() { n }
    if n == 0 {
        return helper()
    }
    depth(n - 1) + helper()
}
"#,
        );

        let work = user_fn(&interp, "work");
        let argument = rows(3);
        let watched = Rc::downgrade(&argument);
        let value = interp
            .call_function(&work, vec![Value::Array(argument)])
            .unwrap();
        assert_eq!(value, Value::Int(8));
        assert!(
            watched.upgrade().is_none(),
            "a call env holding a nested def and a lambda outlived its call"
        );
        let parked = work
            .cached_env
            .borrow()
            .clone()
            .expect("the freed env is parked for reuse");
        assert!(parked.borrow().get("helper").is_none());
        drop(parked);
        // The parked env serves the next call correctly.
        let again = interp
            .call_function(&work, vec![Value::Array(rows(5))])
            .unwrap();
        assert_eq!(again, Value::Int(12));

        let in_block = user_fn(&interp, "work_in_block");
        let argument = rows(4);
        let watched = Rc::downgrade(&argument);
        let value = interp
            .call_function(&in_block, vec![Value::Array(argument)])
            .unwrap();
        assert_eq!(value, Value::Int(5));
        assert!(
            watched.upgrade().is_none(),
            "a block scope holding a lambda outlived its function call"
        );

        // Recursion: every frame's helper is live while the deeper frames
        // run, and each frame still reads its own `n`.
        let depth = user_fn(&interp, "depth");
        let value = interp.call_function(&depth, vec![Value::Int(3)]).unwrap();
        assert_eq!(value, Value::Int(6));
    }

    // A returned closure is not garbage: its env must survive, and two calls
    // must still produce independent captured state.
    #[test]
    fn a_returned_closure_keeps_its_env() {
        let mut interp = Interpreter::new();
        run_source(
            &mut interp,
            r#"
def make_adder(rows) {
    offset = rows.length
    adder = fn(x) { x + offset }
    def unused(x) { x }
    adder
}
"#,
        );
        let make_adder = user_fn(&interp, "make_adder");
        let argument = rows(3);
        let watched = Rc::downgrade(&argument);
        let Value::Function(add_three) = interp
            .call_function(&make_adder, vec![Value::Array(argument)])
            .unwrap()
        else {
            panic!("make_adder did not return a function");
        };
        let Value::Function(add_ten) = interp
            .call_function(&make_adder, vec![Value::Array(rows(10))])
            .unwrap()
        else {
            panic!("make_adder did not return a function");
        };
        assert!(
            watched.upgrade().is_some(),
            "the env of a returned closure was cleared"
        );
        assert_eq!(
            interp
                .call_function(&add_three, vec![Value::Int(1)])
                .unwrap(),
            Value::Int(4)
        );
        assert_eq!(
            interp.call_function(&add_ten, vec![Value::Int(1)]).unwrap(),
            Value::Int(11)
        );
    }

    // A closure stored into a global or into an array escaped: its env must
    // survive the call and the closure must keep reading its locals.
    #[test]
    fn a_closure_stored_outside_keeps_its_env() {
        let mut interp = Interpreter::new();
        run_source(
            &mut interp,
            r#"
stash = []
saved_handler = null

def register(rows) {
    count = rows.length
    handler = fn(x) { x + count }
    pushed = fn(x) { x * count }
    saved_handler = handler
    stash.push(pushed)
    0
}
"#,
        );
        let register = user_fn(&interp, "register");
        let argument = rows(3);
        let watched = Rc::downgrade(&argument);
        interp
            .call_function(&register, vec![Value::Array(argument)])
            .unwrap();
        assert!(
            watched.upgrade().is_some(),
            "the env of an escaped closure was cleared"
        );
        run_source(
            &mut interp,
            r#"
stashed = stash[0]
result = saved_handler(1) + stashed(2)
"#,
        );
        assert_eq!(global(&interp, "result"), Value::Int(10));
    }

    #[test]
    fn dropping_a_serve_interpreter_frees_its_globals() {
        let interp = Interpreter::new_for_serve();
        let globals = Rc::downgrade(&interp.environment);
        drop(interp);
        assert!(
            globals.upgrade().is_none(),
            "the builtins registry outlived its interpreter"
        );
    }
}

#[cfg(test)]
mod view_debug_redaction_tests {
    use super::*;
    use crate::interpreter::value::HashPairs;
    use std::cell::RefCell;

    fn hash(pairs: Vec<(&str, Value)>) -> Value {
        let mut out = HashPairs::default();
        for (k, v) in pairs {
            out.insert(HashKey::String(k.into()), v);
        }
        Value::Hash(Rc::new(RefCell::new(out)))
    }

    /// A template that fails mid-render leaves its `render()` data behind for
    /// the error page and the error tracker. It must be redacted like the
    /// handler's own locals, on both serializers.
    #[test]
    fn render_data_is_redacted_in_the_debug_environment() {
        let data = hash(vec![
            ("reset_token", Value::String("tok-live-123".into())),
            (
                "user",
                hash(vec![
                    ("password", Value::String("hunter2".into())),
                    ("name", Value::String("bob".into())),
                ]),
            ),
            ("title", Value::String("Reset your password".into())),
        ]);
        crate::interpreter::builtins::template::set_view_debug_context(Some(data));
        let interp = Interpreter::new();
        let dumps = [
            interp.serialize_environment_for_debug(),
            interp.serialize_environment(&std::collections::HashMap::new()),
        ];
        crate::interpreter::builtins::template::clear_view_debug_context();
        for json in dumps {
            assert!(
                !json.contains("tok-live-123"),
                "render token leaked: {json}"
            );
            assert!(!json.contains("hunter2"), "nested password leaked: {json}");
            assert!(json.contains("bob"), "non-secret context lost: {json}");
            assert!(json.contains("Reset your password"), "{json}");
            assert!(json.contains("\"reset_token\": \"[REDACTED]\""), "{json}");
        }
    }
}

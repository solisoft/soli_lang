//! The engine-neutral side of the step debugger (`crate::debug::session`).
//!
//! The VM records where each frame is before every statement
//! ([`vm_statement`]), asks the session whether to stop, and while stopped
//! serves the adapter's commands. The inspection helpers below (stack,
//! scopes, variables, evaluate) run inside those commands, on this thread.
//!
//! Variables handed to the adapter are kept in a handle table that lives
//! until the program resumes, as DAP's `variablesReference` requires.

use std::cell::RefCell;
use std::collections::HashSet;

use serde_json::{json, Value as Json};

use crate::debug::session::{self, Command, Event, Location, StepMode};
use crate::interpreter::value::Value;

/// Where a frame's variables come from.
#[derive(Clone)]
pub(crate) enum FrameScope {
    /// The VM's slots, read when the program stopped.
    Values(Vec<(String, Value)>),
}

/// What one frame of the paused program looked like at its last statement.
#[derive(Clone)]
pub(crate) struct FrameState {
    pub name: String,
    pub file: String,
    pub line: u32,
    pub scope: FrameScope,
    pub captures: Vec<(String, Value)>,
}

/// The engine-specific part of a paused program: running code in it.
/// Everything else (stack, scopes, variables) reads the recorded frames.
pub trait Paused {
    /// DAP `evaluate` in the frame at `depth` (the innermost when `None`).
    fn evaluate(&mut self, source: &str, depth: Option<usize>) -> Result<Json, String>;
}

/// Something the adapter can expand.
#[derive(Clone)]
enum Handle {
    /// A fixed list of bindings (a VM frame's slots, the VM's globals).
    List(Vec<(String, Value)>),
    Value(Value),
}

struct DebuggerState {
    mode: StepMode,
    last: Option<Location>,
    /// By depth: `frames[0]` is the script's top level.
    frames: Vec<FrameState>,
    handles: Vec<Handle>,
    handle_base: usize,
    /// Names the global scope held before the program ran: builtins, left
    /// out of the Globals scope.
    builtins: Option<HashSet<String>>,
    /// Set while `evaluate` runs code, so it never stops inside itself.
    evaluating: bool,
    /// The VM's globals when it stopped (the tree-walker reads its global
    /// scope instead).
    vm_globals: Option<Vec<(String, Value)>>,
}

thread_local! {
    static STATE: RefCell<DebuggerState> = const {
        RefCell::new(DebuggerState {
            mode: StepMode::Run,
            last: None,
            frames: Vec::new(),
            handles: Vec::new(),
            handle_base:1,
            builtins: None,
            evaluating: false,
            vm_globals: None,
        })
    };
}

/// Stop at the program's first statement (`stopOnEntry`).
pub fn stop_on_entry() {
    STATE.with(|state| state.borrow_mut().mode = StepMode::In);
}

/// Stopped: tell the adapter, then serve its commands until one resumes.
/// `depth` is the stopped frame's, for step over and step out.
fn serve_pause(target: &mut dyn Paused, depth: usize, reason: &'static str, description: String) {
    let _one_at_a_time = session::stop_lock();
    // The editor may have gone while this thread waited for its turn.
    if !session::client_connected() {
        return;
    }
    let started = web_time::Instant::now();
    session::send(Event::Stopped {
        reason,
        description,
    });
    let mode = loop {
        match session::next_command() {
            None | Some(Command::Continue) => break StepMode::Run,
            Some(Command::Next) => break StepMode::Over(depth),
            Some(Command::StepIn) => break StepMode::In,
            Some(Command::StepOut) => break StepMode::Out(depth),
            Some(Command::Inspect(inspect)) => inspect(target),
        }
    };
    STATE.with(|state| {
        let mut state = state.borrow_mut();
        state.mode = mode;
        state.handle_base += state.handles.len();
        state.handles.clear();
    });
    // The request's budget does not run while it is stopped.
    crate::interpreter::deadline::extend(started.elapsed());
}

fn describe_result(value: &Value) -> Json {
    STATE.with(|state| {
        let mut state = state.borrow_mut();
        let (text, kind, reference) = describe(&mut state, value);
        let mut result = json!({"result": text, "type": kind, "variablesReference": reference});
        child_counts(&mut result, value);
        result
    })
}

// -- the VM's side --------------------------------------------------------

/// A statement of the VM's at `here`: record it, and say whether and why to
/// stop. `globals` names what the program found defined (builtins), asked
/// for once.
pub(crate) fn vm_statement(
    here: Location,
    builtins: impl FnOnce() -> HashSet<String>,
) -> Option<session::Stop> {
    let (last, mode, evaluating) = STATE.with(|state| {
        let mut state = state.borrow_mut();
        let evaluating = state.evaluating;
        if evaluating {
            return (None, state.mode, true);
        }
        if state.builtins.is_none() {
            state.builtins = Some(builtins());
        }
        (state.last.replace(here.clone()), state.mode, false)
    });
    if evaluating {
        return None;
    }
    session::should_stop(&here, last.as_ref(), mode)
}

/// A breakpoint's line was reached: does it stop? Its condition must be
/// truthy (an error in it stops, and says so), its hit count must match,
/// and a logpoint prints its message instead of stopping. `evaluate` runs
/// Soli source in the reached frame.
pub(crate) fn breakpoint_stops(
    breakpoint: &session::Breakpoint,
    here: &Location,
    evaluate: &mut dyn FnMut(&str) -> Result<Value, String>,
) -> bool {
    if let Some(condition) = breakpoint
        .condition
        .as_deref()
        .filter(|c| !c.trim().is_empty())
    {
        match evaluate(condition) {
            Ok(value) if !value.is_truthy() => return false,
            Ok(_) => {}
            Err(e) => session::send(Event::Output {
                text: format!(
                    "Breakpoint condition `{condition}` at {}:{} failed: {e}\n",
                    here.file, here.line
                ),
            }),
        }
    }
    let hits = session::count_hit(&here.file, here.line);
    if let Some(hit_condition) = breakpoint.hit_condition.as_deref() {
        if !session::hit_condition_holds(hit_condition, hits) {
            return false;
        }
    }
    if let Some(message) = &breakpoint.log_message {
        let text = interpolate_log(message, evaluate);
        session::send(Event::Output {
            text: format!("{text}\n"),
        });
        return false;
    }
    true
}

/// A logpoint's message with each `{expression}` replaced by its value
/// (`{{` and `}}` for literal braces).
fn interpolate_log(
    message: &str,
    evaluate: &mut dyn FnMut(&str) -> Result<Value, String>,
) -> String {
    let mut out = String::new();
    let mut chars = message.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '{' if chars.peek() == Some(&'{') => {
                chars.next();
                out.push('{');
            }
            '}' if chars.peek() == Some(&'}') => {
                chars.next();
                out.push('}');
            }
            '{' => {
                let mut expression = String::new();
                for c in chars.by_ref() {
                    if c == '}' {
                        break;
                    }
                    expression.push(c);
                }
                match evaluate(&expression) {
                    Ok(Value::String(s)) => out.push_str(s.as_str()),
                    Ok(value) => out.push_str(&format!("{}", value)),
                    Err(e) => out.push_str(&format!("<{e}>")),
                }
            }
            other => out.push(other),
        }
    }
    out
}

/// Evaluate the breakpoint expression with the innermost frame selected.
pub(crate) fn evaluate_in_snapshot(
    frames: &[FrameState],
    globals: &[(String, Value)],
    source: &str,
) -> Result<Value, String> {
    evaluate_on_scratch_vm(frames.last(), globals, source)
}

/// Run `source` on a scratch VM whose globals are `globals`, then `locals`
/// over them, without stopping inside it: the value of its last statement
/// when that is an expression. An assignment changes the copy, not the
/// program.
fn evaluate_on_scratch_vm(
    frame: Option<&FrameState>,
    globals: &[(String, Value)],
    source: &str,
) -> Result<Value, String> {
    use crate::ast::{Expr, ExprKind, StmtKind};
    const RESULT: &str = "__soli_dbg_value__";
    let tokens = crate::lexer::Scanner::new(source)
        .scan_tokens()
        .map_err(|e| e.to_string())?;
    let mut program = crate::parser::Parser::new(tokens)
        .parse()
        .map_err(|e| e.to_string())?;
    // The value of the last statement, when it is an expression, is kept in
    // a global the VM leaves behind.
    if let Some(last) = program.statements.last_mut() {
        if let StmtKind::Expression(expr) = &mut last.kind {
            let span = expr.span;
            let value = std::mem::replace(expr, Expr::new(ExprKind::Null, span));
            *expr = Expr::new(
                ExprKind::Assign {
                    target: Box::new(Expr::new(ExprKind::Variable(RESULT.to_string()), span)),
                    value: Box::new(value),
                },
                span,
            );
        }
    }
    let mut vm = crate::vm::Vm::new();
    for (name, value) in globals {
        vm.globals.insert(name.clone(), value.clone());
    }
    if let Some(frame) = frame {
        let FrameScope::Values(locals) = &frame.scope;
        // A live local shadows a capture, which in turn shadows a global.
        for (name, value) in frame.captures.iter().chain(locals) {
            vm.globals.insert(name.clone(), value.clone());
        }
    }
    vm.globals.insert(RESULT.to_string(), Value::Null);
    let module = crate::vm::Compiler::compile_with_globals(&program, vm.globals.keys().cloned())
        .map_err(|e| e.to_string())?;
    unobserved(|| vm.execute(&module.main)).map_err(|e| e.to_string())?;
    Ok(vm.globals.get(RESULT).cloned().unwrap_or(Value::Null))
}

/// The names defined before the program ran (builtins), as first seen.
/// Run `f` (a prelude, an app file) without the debugger: no stop in it,
/// and what it defines counts as defined before the program.
pub(crate) fn unobserved<R>(f: impl FnOnce() -> R) -> R {
    let was = STATE.with(|state| std::mem::replace(&mut state.borrow_mut().evaluating, true));
    let result = f();
    STATE.with(|state| state.borrow_mut().evaluating = was);
    result
}

pub(crate) fn builtin_names() -> HashSet<String> {
    STATE.with(|state| state.borrow().builtins.clone().unwrap_or_default())
}

/// The description of a `debug()` stop, at the last statement seen.
pub(crate) fn breakpoint_description() -> String {
    STATE.with(|state| {
        state
            .borrow()
            .last
            .as_ref()
            .map(|l| format!("debug() at {}:{}", l.file, l.line))
            .unwrap_or_else(|| "debug()".to_string())
    })
}

/// The VM stopped: `frames` (outermost first) and `globals` are what it
/// read off its stack. Serve the adapter until it resumes.
pub(crate) fn vm_pause(
    frames: Vec<FrameState>,
    globals: Vec<(String, Value)>,
    reason: &'static str,
    description: String,
) {
    let depth = frames.len().saturating_sub(1);
    STATE.with(|state| {
        let mut state = state.borrow_mut();
        state.frames = frames;
        state.vm_globals = Some(globals);
    });
    serve_pause(&mut SnapshotEvaluator, depth, reason, description);
    STATE.with(|state| {
        let mut state = state.borrow_mut();
        state.vm_globals = None;
        state.frames.clear();
    });
}

/// `evaluate` on a stopped VM: a scratch VM gets the VM's globals
/// and the frame's slots, so reading works; an assignment changes the copy,
/// not the program.
struct SnapshotEvaluator;

impl Paused for SnapshotEvaluator {
    fn evaluate(&mut self, source: &str, depth: Option<usize>) -> Result<Json, String> {
        let (frame, globals) = STATE.with(|state| {
            let state = state.borrow();
            let frame = match depth {
                Some(depth) => state.frames.get(depth),
                None => state.frames.last(),
            };
            (frame.cloned(), state.vm_globals.clone().unwrap_or_default())
        });
        let frame = frame.ok_or("unknown stack frame")?;
        let value = evaluate_on_scratch_vm(Some(&frame), &globals, source)?;
        Ok(describe_result(&value))
    }
}

// -- inspection, run inside `Command::Inspect` ------------------------------

/// DAP stack pages use the innermost frame first. Its ID remains the
/// original depth, independent of the requested page.
pub fn stack_trace() -> Json {
    stack_page(0, usize::MAX)
}

pub(crate) fn stack_page(start: usize, levels: usize) -> Json {
    STATE.with(|state| {
        let state = state.borrow();
        let frames: Vec<Json> = state
            .frames
            .iter()
            .enumerate()
            .rev()
            .skip(start)
            .take(levels)
            .map(|(depth, frame)| {
                let name = std::path::Path::new(&frame.file)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                json!({
                    "id": depth, "name": frame.name, "line": frame.line,
                    "column": 1, "source": {"name": name, "path": frame.file},
                })
            })
            .collect();
        json!({"stackFrames": frames, "totalFrames": state.frames.len()})
    })
}

/// DAP `scopes` for the frame at `depth`.
pub fn scopes(depth: usize) -> Json {
    STATE.with(|state| {
        let mut state = state.borrow_mut();
        let Some(frame) = state.frames.get(depth).cloned() else {
            return json!({"scopes": []});
        };
        let FrameScope::Values(locals) = frame.scope;
        let globals=state.vm_globals.clone().unwrap_or_default();
        let mut scope=|name:&str,values:Vec<(String,Value)>|{
            let count=values.len();
            let reference=push_handle(&mut state,Handle::List(values));
            json!({"name":name,"variablesReference":reference,"namedVariables":count,"expensive":false})
        };
        let mut locals=scope("Locals",locals);
        locals["presentationHint"]=json!("locals");
        let mut scopes=vec![locals];
        if !frame.captures.is_empty() {
            scopes.push(scope("Captured",frame.captures));
        }
        scopes.push(scope("Globals",globals));
        json!({"scopes": scopes})
    })
}

pub fn variables(reference: usize) -> Json {
    variable_page(reference, 0, usize::MAX, None)
}

pub(crate) fn variable_page(
    reference: usize,
    start: usize,
    count: usize,
    indexed: Option<bool>,
) -> Json {
    STATE.with(|state| {
        let mut state = state.borrow_mut();
        let Some(handle) = reference
            .checked_sub(state.handle_base)
            .and_then(|i| state.handles.get(i))
        else {
            return json!({"variables":[]});
        };
        if indexed.is_some_and(|want| want != matches!(handle, Handle::Value(Value::Array(_)))) {
            return json!({"variables":[]});
        }
        // Slice before cloning values or allocating child handles.
        let entries: Vec<(String, Value)> = match handle {
            Handle::List(values) => values.iter().skip(start).take(count).cloned().collect(),
            Handle::Value(Value::Array(items)) => items
                .borrow()
                .iter()
                .enumerate()
                .skip(start)
                .take(count)
                .map(|(i, v)| (format!("[{i}]"), v.clone()))
                .collect(),
            Handle::Value(Value::Hash(pairs)) => pairs
                .borrow()
                .iter()
                .skip(start)
                .take(count)
                .map(|(key, v)| (key.to_string(), v.clone()))
                .collect(),
            Handle::Value(Value::Instance(instance)) => {
                let instance = instance.borrow();
                let mut fields = instance.fields.iter().collect::<Vec<_>>();
                fields.sort_by_key(|(name, _)| *name);
                fields
                    .into_iter()
                    .skip(start)
                    .take(count)
                    .map(|(name, v)| (format!("@{name}"), v.clone()))
                    .collect()
            }
            _ => Vec::new(),
        };
        let variables: Vec<Json> = entries
            .into_iter()
            .map(|(name, value)| variable_json(&mut state, name, value))
            .collect();
        json!({"variables":variables})
    })
}

fn push_handle(state: &mut DebuggerState, handle: Handle) -> usize {
    let reference = state.handle_base + state.handles.len();
    state.handles.push(handle);
    reference
}

fn child_counts(out: &mut Json, value: &Value) {
    match value {
        Value::Array(items) => out["indexedVariables"] = json!(items.borrow().len()),
        Value::Hash(pairs) => out["namedVariables"] = json!(pairs.borrow().len()),
        Value::Instance(instance) => out["namedVariables"] = json!(instance.borrow().fields.len()),
        _ => {}
    }
}

/// How a value shows in the Variables view: its text, its type, and a
/// handle to expand it (0 when it has no parts).
fn describe(state: &mut DebuggerState, value: &Value) -> (String, String, usize) {
    let kind = value.type_name().to_string();
    match value {
        Value::Array(items) => {
            let len = items.borrow().len();
            let reference = push_handle(state, Handle::Value(value.clone()));
            (format!("Array({})", len), kind, reference)
        }
        Value::Hash(pairs) => {
            let len = pairs.borrow().len();
            let reference = push_handle(state, Handle::Value(value.clone()));
            (format!("Hash({})", len), kind, reference)
        }
        Value::Instance(instance) => {
            let class = instance.borrow().class.name.clone();
            let reference = push_handle(state, Handle::Value(value.clone()));
            (format!("#<{}>", class), class, reference)
        }
        Value::String(s) => (format!("{:?}", s.as_str()), kind, 0),
        other => (format!("{}", other), kind, 0),
    }
}

fn variable_json(state: &mut DebuggerState, name: String, value: Value) -> Json {
    let shown = if crate::redaction::looks_sensitive(&name) {
        Value::String(crate::redaction::REDACTED.into())
    } else {
        value
    };
    let (text, kind, reference) = describe(state, &shown);
    let mut result =
        json!({"name": name, "value": text, "type": kind, "variablesReference": reference});
    child_counts(&mut result, &shown);
    result
}

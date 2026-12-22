//! The VM's side of the step debugger (`crate::debug::session`).
//!
//! The compiler emits `Op::DebugStmt` at each statement (and `Op::DebugBreak`
//! for `debug()`) only when a debugger was attached; on the debuggee thread
//! they land here. Deciding whether to stop is shared with the tree-walker
//! (`executor::debugger::vm_statement`); when the VM stops, it reads each
//! frame off its stack — the function, the line, the live slots named by the
//! chunk's `debug_locals` table — and hands them to the shared pause loop.

use std::collections::HashSet;

use super::upvalue::Upvalue;
use super::vm::Vm;
use crate::debug::session::{normalize_path, Location};
use crate::interpreter::executor::debugger::{self, FrameScope, FrameState};
use crate::interpreter::value::Value;

impl Vm {
    /// Before a statement on `line` of the running frame.
    pub(crate) fn debugger_statement(&mut self, line: u32) {
        let Some(file) = self.frame_file(self.frames.len().saturating_sub(1)) else {
            return;
        };
        let here = Location {
            file,
            line,
            depth: self.frames.len().saturating_sub(1),
        };
        let builtins = || self.globals.keys().cloned().collect::<HashSet<String>>();
        let Some(stop) = debugger::vm_statement(here.clone(), builtins) else {
            return;
        };
        let description = format!("{}:{}", here.file, here.line);
        if let crate::debug::session::Stop::Breakpoint(breakpoint) = &stop {
            // Conditions and logpoints read the frame as a stop would.
            let frames = self.debugger_frames(line);
            let globals = self.debugger_globals();
            let mut evaluate =
                |source: &str| debugger::evaluate_in_snapshot(&frames, &globals, source);
            if !debugger::breakpoint_stops(breakpoint, &here, &mut evaluate) {
                return;
            }
            debugger::vm_pause(frames, globals, stop.reason(), description);
            return;
        }
        self.debugger_stop(line, stop.reason(), description);
    }

    /// `debug()` reached under a debugger.
    pub(crate) fn debugger_break(&mut self) {
        let line = self.current_span().line;
        self.debugger_stop(line, "breakpoint", debugger::breakpoint_description());
    }

    fn debugger_stop(&mut self, line: u32, reason: &'static str, description: String) {
        let frames = self.debugger_frames(line);
        let globals = self.debugger_globals();
        debugger::vm_pause(frames, globals, reason, description);
    }

    /// The source file of frame `index`, as the debugger compares paths.
    fn frame_file(&self, index: usize) -> Option<String> {
        self.frames
            .get(index)?
            .closure
            .proto
            .source_path
            .as_ref()
            .map(|path| normalize_path(&path.to_string_lossy()))
    }

    /// Every frame, outermost first, with its live named slots.
    fn debugger_frames(&self, top_line: u32) -> Vec<FrameState> {
        let count = self.frames.len();
        (0..count)
            .map(|index| {
                let frame = &self.frames[index];
                let proto = &frame.closure.proto;
                let chunk = &proto.chunk;
                // The frame's own ip points past the instruction it is in
                // (for a caller, past its call).
                let ip = frame.ip.saturating_sub(1);
                let line = if index + 1 == count {
                    top_line
                } else {
                    chunk.lines.get(ip).copied().unwrap_or(0) as u32
                };
                let name = if index == 0 && (proto.name.is_empty() || proto.name == "test_fn") {
                    "<main>".to_string()
                } else if proto.name.is_empty() {
                    "<anonymous>".to_string()
                } else {
                    proto.name.clone()
                };
                // Slots live at `ip`: per slot, the latest local that starts
                // at or before it and has not ended.
                let limit = self
                    .frames
                    .get(index + 1)
                    .map(|next| next.stack_base)
                    .unwrap_or(self.stack.len());
                let mut by_slot: std::collections::BTreeMap<u16, (u32, &str)> =
                    std::collections::BTreeMap::new();
                for local in &chunk.debug_locals {
                    let ip = ip as u32;
                    if local.start <= ip && ip < local.end {
                        let entry = by_slot
                            .entry(local.slot)
                            .or_insert((local.start, &local.name));
                        if local.start >= entry.0 {
                            *entry = (local.start, &local.name);
                        }
                    }
                }
                let mut values: Vec<(String, Value)> = by_slot
                    .into_iter()
                    .filter_map(|(slot, (_, name))| {
                        if name.starts_with("__") {
                            return None;
                        }
                        let at = frame.stack_base + slot as usize;
                        (at < limit)
                            .then(|| self.stack.get(at).cloned())
                            .flatten()
                            .map(|value| (name.to_string(), value))
                    })
                    .collect();
                values.sort_by(|a, b| a.0.cmp(&b.0));
                let mut captures = proto
                    .debug_names
                    .capture_slots
                    .iter()
                    .zip(&frame.closure.upvalues)
                    .filter(|(name, _)| !name.is_empty() && !name.starts_with("__"))
                    .filter_map(|(name, cell)| {
                        let value = match &*cell.try_borrow().ok()? {
                            Upvalue::Open(slot) => self.stack.get(*slot)?,
                            Upvalue::Closed(value) => value,
                        }
                        .clone();
                        Some((name.to_string(), value))
                    })
                    .collect::<Vec<_>>();
                captures.sort_by(|a, b| a.0.cmp(&b.0));
                FrameState {
                    captures,
                    name,
                    file: self.frame_file(index).unwrap_or_default(),
                    line,
                    scope: FrameScope::Values(values),
                }
            })
            .collect()
    }

    /// The program's globals, without what was defined before it ran.
    fn debugger_globals(&self) -> Vec<(String, Value)> {
        let builtins = debugger::builtin_names();
        let mut globals: Vec<(String, Value)> = self
            .globals
            .iter()
            .filter(|(name, value)| {
                !builtins.contains(*name) && !matches!(value, Value::NativeFunction(_))
            })
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect();
        globals.sort_by(|a, b| a.0.cmp(&b.0));
        globals
    }

    /// Snapshot the active VM frame's locals and program globals as redacted
    /// JSON for the dev error page and `debug()` breakpoints.
    pub(crate) fn serialize_environment_for_debug(&self) -> String {
        let line = self.current_span().line;
        let mut vars: std::collections::BTreeMap<String, Value> = std::collections::BTreeMap::new();
        for (name, val) in self.debugger_globals() {
            vars.insert(name, val);
        }
        if let Some(top) = self.debugger_frames(line).into_iter().last() {
            let FrameScope::Values(locals) = top.scope;
            for (name, val) in locals {
                vars.insert(name, val);
            }
        }
        let mut map = serde_json::Map::new();
        for (name, value) in vars {
            if matches!(
                value,
                Value::Function(_)
                    | Value::NativeFunction(_)
                    | Value::Class(_)
                    | Value::VmClosure(_)
            ) {
                continue;
            }
            let resolved = if value.is_future() {
                match value.resolve() {
                    Ok(v) => v,
                    Err(e) => Value::String(format!("<future error: {e}>").into()),
                }
            } else {
                value
            };
            let json_val = if crate::redaction::looks_sensitive(name.as_str()) {
                serde_json::Value::String(crate::redaction::REDACTED.to_string())
            } else {
                let redacted = crate::redaction::redact_value_for_debug(&resolved);
                crate::interpreter::value::value_to_json(&redacted)
                    .unwrap_or_else(|_| serde_json::Value::String(redacted.to_string()))
            };
            map.insert(name, json_val);
        }
        serde_json::Value::Object(map).to_string()
    }

    /// Stack frames formatted for `debug()` / dev error pages and the
    /// production error log, innermost first. A method's frame is named with
    /// the class defining it (`LogController#boom`), as the tree-walker named
    /// it: a bare `boom` does not say which controller failed.
    pub(crate) fn debug_stack_trace(&self) -> Vec<String> {
        let line = self.current_span().line;
        let frames = self.debugger_frames(line);
        frames
            .into_iter()
            .zip(self.frames.iter())
            .rev()
            .map(|(f, frame)| {
                let file = if f.file.is_empty() {
                    "unknown"
                } else {
                    f.file.as_str()
                };
                let name = match &frame.class {
                    Some(class) if !f.name.starts_with('<') => {
                        format!("{}#{}", class.name, f.name)
                    }
                    _ => f.name.clone(),
                };
                format!("{} at {}:{}", name, file, f.line)
            })
            .collect()
    }
}

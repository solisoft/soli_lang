//! `SOLI_TREE_LOG=<file>`: an inventory of what still runs on the
//! tree-walker, toward running everything on the VM.
//!
//! Each distinct line is appended once per process, tab-separated: the phase
//! (`load` until the app is loaded, `run` after), the kind (`fn`: a function
//! body the tree-walker executed; `view`: a template it rendered, with why;
//! `fallback`: code the VM handed over, with why), and what. Off, it costs
//! one load of a cached flag.

use std::collections::HashSet;
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use crate::interpreter::value::Function;

struct Sink {
    file: std::fs::File,
    seen: HashSet<String>,
}

static SINK: OnceLock<Option<Mutex<Sink>>> = OnceLock::new();
static RUNNING: AtomicBool = AtomicBool::new(false);

fn sink() -> Option<&'static Mutex<Sink>> {
    SINK.get_or_init(|| {
        let path = crate::platform::env::var("SOLI_TREE_LOG").ok()?;
        if path.is_empty() {
            return None;
        }
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|e| eprintln!("SOLI_TREE_LOG: cannot open {path}: {e}"))
            .ok()?;
        Some(Mutex::new(Sink {
            file,
            seen: HashSet::new(),
        }))
    })
    .as_ref()
}

/// Whether the inventory is on.
#[inline]
pub fn enabled() -> bool {
    sink().is_some()
}

/// The app is loaded: what runs on the tree-walker from now on runs for a
/// request, a test or a job, not to load the app.
pub fn mark_running() {
    RUNNING.store(true, Ordering::Relaxed);
}

/// Record `what` under `kind`, once.
pub fn note(kind: &str, what: impl FnOnce() -> String) {
    let Some(sink) = sink() else { return };
    let phase = if RUNNING.load(Ordering::Relaxed) {
        "run"
    } else {
        "load"
    };
    let line = format!("{phase}\t{kind}\t{}", what().replace(['\n', '\t'], " "));
    let Ok(mut sink) = sink.lock() else { return };
    if sink.seen.insert(line.clone()) {
        // ignored: an inventory line lost to a full disk changes nothing
        let _ = writeln!(sink.file, "{line}");
    }
}

/// Record a function body the tree-walker is about to execute.
#[inline]
pub fn note_fn(func: &Function) {
    if !enabled() {
        return;
    }
    note("fn", || {
        let line = func.span.map_or(0, |span| span.line);
        let path = func.source_path.as_deref().unwrap_or("<builtin>");
        format!("{} {path}:{line}", func.name)
    });
}

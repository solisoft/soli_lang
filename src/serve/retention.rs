//! Optional VM instance tracking. The census follows a coroutine. Only the
//! previous completion's weak handles stay on the worker for one more check.
use crate::debug::retained::{self, Survivors};
use std::cell::RefCell;
use std::fmt::Write;
use std::sync::{Mutex, OnceLock};

thread_local! {
    static PREVIOUS: RefCell<Survivors> = RefCell::new(Survivors::default());
}

#[derive(Default, Clone, Copy)]
struct Totals {
    requests: u64,
    created: u64,
    retained: u64,
    cycles: u64,
    skipped: u64,
    rechecked: u64,
    survived: u64,
}

fn totals() -> Option<&'static Mutex<Totals>> {
    static TOTALS: OnceLock<Option<Mutex<Totals>>> = OnceLock::new();
    TOTALS
        .get_or_init(|| {
            crate::platform::env::var("SOLI_HTTP_RETENTION")
                .is_ok_and(|v| v.trim() == "1")
                .then(|| Mutex::new(Totals::default()))
        })
        .as_ref()
}

pub(super) fn begin() -> bool {
    if totals().is_none() {
        return false;
    }
    retained::start_request();
    true
}

pub(super) fn finish() {
    PREVIOUS.with(|slot| {
        let mut previous = slot.borrow_mut();
        let (checked, alive) = previous.recheck();
        let Some(report) = previous.finish_request() else {
            return;
        };
        let Some(totals) = totals() else {
            return;
        };
        // Publish the whole completion as one unit, including across scrapes.
        let mut t = totals.lock().unwrap_or_else(|e| e.into_inner());
        let first = t.cycles == 0 && report.cyclic_instances > 0;
        t.requests += 1;
        t.created += report.created;
        t.retained += report.retained;
        t.cycles += report.cyclic_instances;
        t.skipped += report.skipped;
        t.rechecked += checked;
        t.survived += alive;
        drop(t);
        // Keep source locations local and avoid logging once per request.
        if first {
            if let Some(path) = report.cycle_paths.first() {
                eprintln!("[soli] Retention path  {}", path.join(" -> "));
            }
            for s in report
                .sites
                .iter()
                .filter(|s| s.direct_cycles + s.closure_cycles + s.indirect_cycles > 0)
                .take(5)
            {
                eprintln!(
                    "[soli] HTTP retention cycle {:?} at {:?}:{} direct={} closure={} indirect={}",
                    s.class, s.file, s.line, s.direct_cycles, s.closure_cycles, s.indirect_cycles
                );
            }
        }
    });
}

pub(super) fn render(output: &mut String) {
    let Some(totals) = totals() else {
        return;
    };
    let t = *totals.lock().unwrap_or_else(|e| e.into_inner());
    for (name, value, help) in [
        (
            "requests",
            t.requests,
            "HTTP requests checked after cleanup",
        ),
        ("created", t.created, "VM instance constructions observed"),
        (
            "retained",
            t.retained,
            "Instances alive after request cleanup",
        ),
        (
            "cycles",
            t.cycles,
            "Tracked instances participating in reference cycles",
        ),
        ("skipped", t.skipped, "Instance checks skipped"),
        (
            "rechecked",
            t.rechecked,
            "Survivors rechecked after the next completion on the worker",
        ),
        ("survived", t.survived, "Rechecked instances still alive"),
    ] {
        let _=writeln!(output,"# HELP soli_http_retention_{name}_total {help}.\n# TYPE soli_http_retention_{name}_total counter\nsoli_http_retention_{name}_total {value}");
    }
}

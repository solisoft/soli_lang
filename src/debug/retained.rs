//! Script and HTTP request lifetime census. Weak handles never keep an instance alive.
//! Compact dead handles in batches, bounding the extra Rc storage even for a
//! loop that constructs millions of short-lived instances.
mod graph;
use crate::interpreter::value::{Instance, Value};
use crate::vm::upvalue::Upvalue;
use serde::Serialize;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::Path;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, Ordering};

static ACTIVE: AtomicBool = AtomicBool::new(false);

const MAX_HANDLES: usize = 65536;
const MAX_SITES: usize = 4096;

#[derive(Default, Serialize)]
pub struct Site {
    pub class: String,
    pub file: String,
    pub line: u32,
    pub created: u64,
    pub retained: u64,
    pub direct_cycles: u64,
    pub closure_cycles: u64,
    pub indirect_cycles: u64,
    pub downstream: u64,
}

#[derive(Default, Serialize)]
pub struct Report {
    pub created: u64,
    pub retained: u64,
    pub cyclic_instances: u64,
    pub downstream: u64,
    pub cycle_paths: Vec<Vec<String>>,
    pub skipped: u64,
    pub sites: Vec<Site>,
}

#[derive(Default)]
struct Census {
    http: bool,
    saturated: bool,
    index: BTreeMap<(String, String, u32), usize>,
    handles: Vec<(usize, Weak<RefCell<Instance>>)>,
    report: Report,
}

crate::request_local! {
    static SESSION: RefCell<Option<Census>> = const { RefCell::new(None) };
}

// A suspended request takes its own census with it. Other workers and
// coroutines can finish independently without disabling the hook.
pub(crate) fn start_request() {
    SESSION.set(Some(Census {
        http: true,
        ..Census::default()
    }));
    if !ACTIVE.load(Ordering::Relaxed) {
        ACTIVE.store(true, Ordering::Relaxed);
    }
}

pub fn start() {
    SESSION.with(|s| *s.borrow_mut() = Some(Census::default()));
    ACTIVE.store(true, Ordering::Relaxed);
}

#[inline]
pub(crate) fn observe(
    instance: &Rc<RefCell<Instance>>,
    class: &str,
    file: Option<&Path>,
    line: u32,
) {
    if !ACTIVE.load(Ordering::Relaxed) {
        return;
    }
    SESSION.with(|slot| {
        if let Some(session) = slot.borrow_mut().as_mut() {
            session.record(instance, class, file, line);
        }
    });
}

impl Census {
    #[cold]
    fn record(
        &mut self,
        instance: &Rc<RefCell<Instance>>,
        class: &str,
        file: Option<&Path>,
        line: u32,
    ) {
        self.report.created += 1;
        if self.saturated {
            self.report.skipped += 1;
            return;
        }
        let limit = if self.http { 4096 } else { MAX_HANDLES };
        if self.handles.len() >= limit {
            // Once saturated stop adding handles. Rechecking a full set on
            // every construction would make a retained loop quadratic.
            self.handles
                .retain(|(_, handle)| handle.strong_count() != 0);
            if self.handles.len() > limit * 7 / 8 {
                self.saturated = true;
                self.report.skipped += 1;
                return;
            }
        }
        let file = file
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| "<script>".into());
        let key = (class.to_owned(), file, line);
        let id = if let Some(&id) = self.index.get(&key) {
            id
        } else {
            if self.index.len() >= (if self.http { 256 } else { MAX_SITES }) {
                self.report.skipped += 1;
                return;
            }
            let id = self.report.sites.len();
            self.report.sites.push(Site {
                class: key.0.clone(),
                file: key.1.clone(),
                line,
                ..Site::default()
            });
            self.index.insert(key, id);
            id
        };
        self.report.sites[id].created += 1;
        self.handles.push((id, Rc::downgrade(instance)));
    }
}

pub fn finish() -> Option<Report> {
    ACTIVE.store(false, Ordering::Relaxed);
    collect(None)
}

#[derive(Default)]
pub(crate) struct Survivors(Vec<Weak<RefCell<Instance>>>);

impl Survivors {
    pub fn recheck(&mut self) -> (u64, u64) {
        let checked = self.0.len() as u64;
        let alive = self
            .0
            .drain(..)
            .filter(|handle| handle.strong_count() > 0)
            .count() as u64;
        (checked, alive)
    }

    pub fn finish_request(&mut self) -> Option<Report> {
        collect(Some(self))
    }
}

fn collect(mut survivors: Option<&mut Survivors>) -> Option<Report> {
    let Census {
        mut report,
        handles,
        ..
    } = SESSION.with(|s| s.borrow_mut().take())?;
    let mut nodes = Vec::new();
    let mut sites = Vec::new();
    for (id, handle) in handles {
        let Some(object) = handle.upgrade() else {
            continue;
        };
        if let Some(previous) = survivors.as_mut() {
            previous.0.push(handle);
        }
        let site = &mut report.sites[id];
        site.retained += 1;
        report.retained += 1;
        nodes.push(Value::Instance(object));
        sites.push(id);
    }
    graph::analyze(nodes, &sites, &mut report, survivors.is_some());
    report.sites.sort_by_key(|s| std::cmp::Reverse(s.retained));
    Some(report)
}

//! `soli zeus suggest` and `/__soli/zeus`: the functions of an application that
//! are worth writing in Zeus.
//!
//! A function goes to Zeus when it spends its time in loops over numbers and
//! texts, and when nothing in them needs Soli: no query, no object, no hash
//! that would have to cross. [`scan`] reads that from the source. When only a
//! loop of the function qualifies, the loop is suggested.
//!
//! Some of these functions need no Zeus: with types in their signature, Soli
//! compiles them itself (`native`). That is not guessed: the types that
//! [`types`] found are written in a copy of the program, and the native
//! compiler is asked again.
//!
//! How many times a loop turns is not in the source, so a suggestion is where
//! to measure, not what will be faster. [`Report::add_times`] takes a profile
//! and puts first what the application spends its time on.

mod findings;
mod kernels;
mod names;
mod scan;
mod times;
mod types;

#[cfg(test)]
mod tests;

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::ast::{ClassDecl, Expr, ExprKind, Parameter, Program, Stmt, StmtKind, TypeAnnotation};
use findings::Findings;
use kernels::{with_types, Kernels, Typed};
use scan::Scan;
use types::Ty;

pub use times::{Time, Times};

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Report {
    /// The functions read.
    pub functions: usize,
    /// Those that hold a `@zeus` block.
    pub zeus: usize,
    pub advice: Vec<Advice>,
    /// Those that Soli compiles already, thanks to their types. They have no
    /// time: nothing measures them.
    pub kernels: Vec<Kernel>,
    /// The other functions, with what keeps them in Soli.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stays: Vec<Stay>,
    /// The files that do not parse.
    pub unread: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Way {
    /// Write it in Zeus.
    Zeus,
    /// Write its types: Soli compiles it.
    Types,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Strength {
    /// Loops inside loops, or a function that calls itself several times.
    Strong,
    /// One loop, or values that have to change shape to cross.
    Maybe,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Advice {
    pub file: String,
    /// The line of the function.
    pub line: u32,
    pub name: String,
    pub way: Way,
    pub strength: Strength,
    /// The line of the loop, when the rest of the function stays in Soli.
    pub loop_line: Option<u32>,
    /// The functions that it calls, and that go with it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub with: Vec<Part>,
    pub why: String,
    /// With a `?` for a type that the code does not tell.
    pub signature: String,
    /// The types of the signature that the code does not have yet, when they
    /// are enough: `text: String`, `-> Int`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub to_write: Vec<String>,
    /// The functions to type with it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub others: Vec<Signature>,
    pub notes: Vec<String>,
    /// To order the suggestions without a profile: operations, as if each loop
    /// turned ten times.
    pub work: u64,
    pub time: Option<Time>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Part {
    pub file: String,
    pub line: u32,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Signature {
    pub text: String,
    pub to_write: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Kernel {
    pub file: String,
    pub line: u32,
    pub name: String,
    pub signature: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Stay {
    pub file: String,
    pub line: u32,
    pub name: String,
    pub why: String,
    /// The line of what keeps it in Soli.
    pub at: u32,
    pub time: Option<Time>,
}

/// A function of the program, wherever it is declared.
#[derive(Clone, Copy)]
struct Def<'p> {
    file: usize,
    line: u32,
    name: &'p str,
    class: Option<&'p ClassDecl>,
    is_static: bool,
    /// Not a function: the statements of a file.
    is_top_level: bool,
    params: &'p [Parameter],
    returns: Option<&'p TypeAnnotation>,
    body: &'p [Stmt],
}

impl Def<'_> {
    fn shown(&self) -> String {
        match self.class {
            Some(class) if self.is_static => format!("{}.{}", class.name, self.name),
            Some(class) => format!("{}#{}", class.name, self.name),
            None => self.name.to_string(),
        }
    }

    fn same_as(&self, other: &Def) -> bool {
        std::ptr::eq(self.body, other.body)
    }
}

/// What a function is for those that call it.
#[derive(Clone, Default)]
struct Summary<'p> {
    /// Its loops, one inside another.
    depth: u32,
    records: bool,
    takes: Vec<Ty>,
    gives: Ty,
    calls: Vec<Def<'p>>,
    /// What Zeus cannot do in it.
    stop: Option<String>,
}

struct Code<'p> {
    files: Vec<&'p str>,
    defs: Vec<Def<'p>>,
    functions: HashMap<&'p str, Vec<usize>>,
    methods: HashMap<(&'p str, &'p str), Vec<usize>>,
    /// With whether each holds a few values only.
    constants: HashMap<&'p str, (Ty, bool)>,
    /// By the address of a body. `None` while it is read: the function calls
    /// itself, through others.
    summaries: RefCell<HashMap<usize, Option<Summary<'p>>>>,
}

impl<'p> Code<'p> {
    fn of(programs: &'p [(String, Program)]) -> Self {
        let mut code = Code {
            files: programs.iter().map(|(file, _)| file.as_str()).collect(),
            defs: Vec::new(),
            functions: HashMap::new(),
            methods: HashMap::new(),
            constants: HashMap::new(),
            summaries: RefCell::default(),
        };
        for (file, (_, program)) in programs.iter().enumerate() {
            for stmt in &program.statements {
                code.declaration(file, stmt);
            }
            code.defs.push(Def {
                file,
                line: 1,
                name: crate::debug::profiler::ROOT_NAME,
                class: None,
                is_static: false,
                is_top_level: true,
                params: &[],
                returns: None,
                body: &program.statements,
            });
        }
        code
    }

    fn declaration(&mut self, file: usize, stmt: &'p Stmt) {
        match &stmt.kind {
            StmtKind::Export(inner) => self.declaration(file, inner),
            StmtKind::Function(decl) => {
                let named = self.functions.entry(&decl.name).or_default();
                named.push(self.defs.len());
                self.defs.push(Def {
                    file,
                    line: decl.span.line,
                    name: &decl.name,
                    class: None,
                    is_static: false,
                    is_top_level: false,
                    params: &decl.params,
                    returns: decl.return_type.as_ref(),
                    body: &decl.body,
                });
            }
            StmtKind::Class(class) => self.class(file, class),
            StmtKind::Const {
                name, initializer, ..
            } => {
                self.keep(name, initializer);
            }
            StmtKind::Expression(expr) => {
                if let ExprKind::Assign { target, value } = &expr.kind {
                    if let ExprKind::Variable(name) = &target.kind {
                        self.keep(name, value);
                    }
                }
            }
            _ => {}
        }
    }

    fn class(&mut self, file: usize, class: &'p ClassDecl) {
        for field in &class.fields {
            if let Some(value) = &field.initializer {
                self.keep(&field.name, value);
            }
        }
        for method in &class.methods {
            let named = self.methods.entry((&class.name, &method.name)).or_default();
            named.push(self.defs.len());
            self.defs.push(Def {
                file,
                line: method.span.line,
                name: &method.name,
                class: Some(class),
                is_static: method.is_static,
                is_top_level: false,
                params: &method.params,
                returns: method.return_type.as_ref(),
                body: &method.body,
            });
        }
        for nested in &class.nested_classes {
            self.class(file, nested);
        }
    }

    fn part(&self, def: &Def) -> Part {
        Part {
            file: self.files[def.file].to_string(),
            line: def.line,
            name: def.shown(),
        }
    }

    fn constant(&self, name: &str) -> Ty {
        let known = self.constants.get(name);
        known.map(|(ty, _)| ty.clone()).unwrap_or_default()
    }

    fn is_few(&self, name: &str) -> bool {
        self.constants.get(name).is_some_and(|(_, few)| *few)
    }

    fn keep(&mut self, name: &'p str, value: &Expr) {
        if scan::is_constant(name) {
            let known = (literal(&value.kind), scan::is_short(value));
            self.constants.insert(name, known);
        }
    }

    /// What `name(…)`, `@name` or `this.name` calls from `def`.
    fn beside(&self, def: Def<'p>, name: &str) -> Option<Def<'p>> {
        let mut class = def.class.map(|class| class.name.as_str());
        // A chain of parents that comes back to its start ends too.
        for _ in 0..8 {
            let Some(here) = class else { break };
            if let Some(found) = self.static_of(here, name) {
                return Some(found);
            }
            class = self.parent(here);
        }
        let named = self.functions.get(name)?;
        let here = named.iter().find(|&&i| self.defs[i].file == def.file);
        match (here, named.as_slice()) {
            (Some(&i), _) | (None, &[i]) => Some(self.defs[i]),
            _ => None,
        }
    }

    fn parent(&self, class: &str) -> Option<&'p str> {
        let same = |def: &&Def<'p>| def.class.is_some_and(|c| c.name == class);
        self.defs.iter().find(same)?.class?.superclass.as_deref()
    }

    /// A method by its name, when one class only has it.
    fn static_of(&self, class: &str, name: &str) -> Option<Def<'p>> {
        match self.methods.get(&(class, name))?.as_slice() {
            &[i] => Some(self.defs[i]),
            _ => None,
        }
    }

    /// The functions that go to Zeus with those: all that they call.
    fn together(&self, calls: impl Iterator<Item = Def<'p>>) -> Vec<Def<'p>> {
        let mut found: Vec<Def<'p>> = Vec::new();
        let mut next: Vec<Def<'p>> = calls.collect();
        while let Some(def) = next.pop() {
            if !found.iter().any(|known| known.same_as(&def)) {
                found.push(def);
                next.extend(self.summary(def).calls);
            }
        }
        found.sort_by_key(|def| (def.file, def.line));
        found
    }

    fn summary(&self, def: Def<'p>) -> Summary<'p> {
        let key = def.body.as_ptr() as usize;
        if let Some(known) = self.summaries.borrow().get(&key) {
            return known.clone().unwrap_or_default();
        }
        self.summaries.borrow_mut().insert(key, None);
        let scan = Scan::of(self, def);
        let stop = scan.regions.iter().find_map(|region| region.stops.first());
        let summary = Summary {
            depth: Findings::new(def, &scan).depth(0),
            records: scan.regions.iter().any(|region| region.records),
            stop: stop.map(|stop| {
                let (why, _) = stop.why.split_once(", which ").unwrap_or((&stop.why, ""));
                why.to_string()
            }),
            takes: {
                let params = scan.vars.iter().take(def.params.len());
                params.map(|var| var.ty.clone()).collect()
            },
            calls: scan.calls.iter().map(|(_, def)| *def).collect(),
            gives: scan.gives,
        };
        self.summaries
            .borrow_mut()
            .insert(key, Some(summary.clone()));
        summary
    }
}

fn literal(value: &ExprKind) -> Ty {
    match value {
        ExprKind::IntLiteral(_) => Ty::Int,
        ExprKind::FloatLiteral(_) => Ty::Float,
        ExprKind::StringLiteral(_) => Ty::Text,
        ExprKind::BoolLiteral(_) => Ty::Bool,
        ExprKind::Hash(_) => Ty::Hash,
        ExprKind::Array(items) => {
            let items = items.iter().map(|item| literal(&item.kind));
            Ty::list(items.fold(Ty::Unknown, Ty::or))
        }
        _ => Ty::Unknown,
    }
}

/// Reads `programs`, each with the name of its file.
pub fn read(programs: &[(String, Program)]) -> Report {
    let code = Code::of(programs);
    let mut report = Report::default();
    for (file, (path, program)) in programs.iter().enumerate() {
        let defs = || code.defs.iter().copied().filter(|def| def.file == file);
        let scans: Vec<(Def, Scan)> = defs().map(|def| (def, Scan::of(&code, def))).collect();

        let now = Kernels::of(program);
        let key = |def: &Def| (def.line, def.name.to_string());
        let mut typed: HashMap<(u32, &str), Typed> = HashMap::new();
        for (def, scan) in &scans {
            if !def.is_top_level && !now.taken.contains(&key(def)) {
                typed.extend(Typed::of(scan, *def).map(|types| ((def.line, def.name), types)));
            }
        }
        let then = match typed.is_empty() {
            true => None,
            false => Some(Kernels::of(&with_types(program, &typed))),
        };

        for (def, scan) in &scans {
            report.functions += usize::from(!def.is_top_level);
            if scan.has_zeus {
                report.zeus += 1;
                continue;
            }
            if now.taken.contains(&key(def)) {
                // All of them are written, or it would not be compiled.
                let types = Typed::of(scan, *def);
                let signature = types.map(|types| types.signature(*def).text);
                report.kernels.push(Kernel {
                    file: path.clone(),
                    line: def.line,
                    name: def.shown(),
                    signature: signature.unwrap_or_default(),
                });
                continue;
            }
            let mut findings = Findings::new(*def, scan);
            let types = typed.get(&(def.line, def.name));
            let compiles = then.as_ref().is_some_and(|k| k.taken.contains(&key(def)));
            let enough = types.filter(|_| compiles);
            if let Some(mut advice) = enough.and_then(|types| findings.with_types(types)) {
                advice.file.clone_from(path);
                for part in advice.with.iter().filter(|part| part.file == *path) {
                    let mut called = scans.iter().map(|(def, _)| def);
                    let called = called.find(|d| d.line == part.line && d.shown() == part.name);
                    let types =
                        called.and_then(|def| Some((def, typed.get(&(def.line, def.name))?)));
                    if let Some((called, types)) = types {
                        let signature = types.signature(*called);
                        if !signature.to_write.is_empty() {
                            advice.others.push(signature);
                        }
                    }
                }
                report.advice.push(advice);
                continue;
            }
            findings.look(0);
            // As its types would be, or as they are when none is missing.
            let why_not = |kernels: &Kernels| kernels.refused.get(&key(def)).cloned();
            let refused = then.as_ref().and_then(why_not).or_else(|| why_not(&now));
            if findings.advice.is_empty() {
                let stop = findings.stay();
                report.stays.push(Stay {
                    file: path.clone(),
                    line: def.line,
                    name: def.shown(),
                    why: stop.why,
                    at: stop.line,
                    time: None,
                });
            }
            for mut advice in findings.advice {
                advice.file.clone_from(path);
                if let (Some(why), None) = (&refused, advice.loop_line) {
                    advice.notes.push(format!(
                        "Types are not enough for Soli to compile it: it {why}."
                    ));
                }
                report.advice.push(advice);
            }
        }
    }
    report.join();
    report.sort();
    report
}

/// A path as the report writes it, on Windows too: the console, an agent and a
/// profile name the same file.
fn with_slashes(path: &str) -> String {
    path.replace('\\', "/")
}

/// Reads an application, a folder or a file.
pub fn of(root: &Path) -> Report {
    let has_app = root.join("app").is_dir();
    let folders = ["app", "config", "lib", "stdlib", "engines"];
    let files: Vec<PathBuf> = if has_app {
        let folders = folders.iter().map(|folder| root.join(folder));
        folders
            .flat_map(|f| crate::check::source_files(&f))
            .collect()
    } else {
        crate::check::source_files(root)
    };
    let mut programs = Vec::new();
    let mut unread = Vec::new();
    for path in files {
        let inside = path.strip_prefix(root).unwrap_or(&path);
        let is_test =
            crate::app_layout::is_test_path(inside) || crate::app_layout::is_slice_spec(&path);
        if is_test && path != root {
            continue;
        }
        let shown = match inside.as_os_str().is_empty() {
            true => root,
            false => inside,
        };
        let shown = with_slashes(&shown.to_string_lossy());
        let source = std::fs::read_to_string(&path).map_err(|e| e.to_string());
        match source.and_then(|source| crate::parse(&source).map_err(|e| e.to_string())) {
            Ok(program) => programs.push((shown, program)),
            Err(e) => unread.push(format!("{shown}: {e}")),
        }
    }
    let mut report = read(&programs);
    report.unread = unread;
    report
}

impl Report {
    /// Leaves out a function that goes with another that calls it.
    fn join(&mut self) {
        let goes_with = |a: &Advice, b: &Advice| {
            let mut with = b.with.iter();
            let same = |part: &Part| part.line == a.line && part.file == a.file;
            with.any(|part| same(part) && part.name == a.name)
        };
        let advice = &self.advice;
        let keeps = |(i, a): (usize, &Advice)| {
            let mut others = advice.iter().enumerate().filter(|(j, _)| *j != i);
            let follows = a.loop_line.is_none()
                && others.any(|(j, b)| {
                    let first = j < i || !goes_with(b, a);
                    b.way == a.way && b.strength <= a.strength && goes_with(a, b) && first
                });
            !follows
        };
        let keeps: Vec<bool> = advice.iter().enumerate().map(keeps).collect();
        let mut keeps = keeps.into_iter();
        self.advice.retain(|_| keeps.next().unwrap_or(true));
    }

    /// Keeps what concerns a file, or the files of a folder, as named in the
    /// report.
    pub fn only(&mut self, path: &str) {
        let path = &*with_slashes(path);
        let inside = |file: &str| {
            let rest = file.strip_prefix(path.trim_end_matches('/'));
            rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        };
        self.advice
            .retain(|a| inside(&a.file) || a.with.iter().any(|part| inside(&part.file)));
        self.kernels.retain(|kernel| inside(&kernel.file));
        self.stays.retain(|stay| inside(&stay.file));
        self.unread.retain(|error| error.starts_with(path));
    }

    fn sort(&mut self) {
        let share = |time: &Option<Time>| time.map_or(0.0, |time| time.share);
        self.advice.sort_by(|a, b| {
            share(&b.time)
                .total_cmp(&share(&a.time))
                .then(a.strength.cmp(&b.strength))
                .then(b.work.cmp(&a.work))
        });
        self.stays
            .sort_by(|a, b| share(&b.time).total_cmp(&share(&a.time)));
    }

    /// Gives each function its time, found by the file and the line of its
    /// `def`, and puts first those that take the most.
    pub fn add_times(&mut self, times: &Times) {
        for advice in &mut self.advice {
            let own = times.of(&advice.file, advice.line);
            let with = advice.with.iter();
            let with = with.filter_map(|part| times.of(&part.file, part.line));
            advice.time = with.fold(own, |total, more| {
                let total = total.unwrap_or_default();
                Some(Time {
                    share: total.share + more.share,
                    ms: more.ms.map(|ms| ms + total.ms.unwrap_or(0.0)),
                    // Of the function that Soli would call.
                    calls: total.calls,
                })
            });
        }
        for stay in &mut self.stays {
            stay.time = times.of(&stay.file, stay.line);
        }
        self.sort();
    }
}

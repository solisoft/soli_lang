//! Row-level multi-tenancy guard: `tenant_owned("customer_id")`.
//!
//! An application that keeps every tenant in the same collections, one
//! `customer_id` per document, isolates them only if every query says which
//! tenant it reads. A model that declares `tenant_owned("customer_id")` has
//! that checked at run time: a read or bulk write on it must carry an
//! equality on the field, as a conjunct of its filter, or name the reason it
//! crosses tenants (`Model.across_tenants("why")`, or the
//! `across_tenants("why") do … end` block).
//!
//! The check reads the query the builder already holds — the filter text and
//! its binds — never the database. An application that declares no
//! tenant-owned model pays one relaxed atomic load per query.
//!
//! What is not checked, on purpose: instance writes and `reload` (the record
//! carries its own tenant), `create`, and the relation accessors of a loaded
//! record (`plan.actions`, includes, cascades): the owner was itself loaded
//! through a checked query, and the relation filters on its key.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

use super::query::QueryBuilder;

/// Set once any model declares `tenant_owned`: until then every check is
/// this one load.
static DECLARED: AtomicBool = AtomicBool::new(false);

thread_local! {
    /// Model class name → tenant field.
    static OWNED: RefCell<HashMap<String, Rc<str>>> = RefCell::new(HashMap::new());
    /// Collection → (model class name, tenant field), for raw `@sdbql`.
    static OWNED_COLLECTIONS: RefCell<HashMap<String, (String, Rc<str>)>> =
        RefCell::new(HashMap::new());
    /// Test override of `SOLI_TENANT_GUARD`.
    static MODE_OVERRIDE: std::cell::Cell<Option<Mode>> = const { std::cell::Cell::new(None) };
}

// Request state: a worker interleaves requests on one thread, and one
// request's `across_tenants` block must never cover another's queries.
crate::request_local! {
    /// The reasons of the `across_tenants("…") do … end` blocks running,
    /// outermost first.
    static BLOCK_REASONS: RefCell<Vec<Rc<str>>> = const { RefCell::new(Vec::new()) };
    /// The reason the query being executed crosses tenants, for the dev
    /// query log (`query_log::record`).
    static ACTIVE_REASON: RefCell<Option<Rc<str>>> = const { RefCell::new(None) };
}

/// `SOLI_TENANT_GUARD`: what an unscoped query on a tenant-owned model does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Refuse it with an error (the default, everywhere).
    Raise,
    /// Let it run and print a `[tenant-guard]` line: for production while
    /// an application moves onto the guard.
    Log,
    /// No check.
    Off,
}

impl Mode {
    fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "" | "raise" | "on" | "1" | "true" => Some(Self::Raise),
            "log" | "warn" => Some(Self::Log),
            "off" | "0" | "false" => Some(Self::Off),
            _ => None,
        }
    }
}

/// The mode, read once from `SOLI_TENANT_GUARD`. An unknown value is
/// `raise`, said once on stderr: a typo must not turn the guard off.
pub fn mode() -> Mode {
    if let Some(mode) = MODE_OVERRIDE.with(std::cell::Cell::get) {
        return mode;
    }
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("SOLI_TENANT_GUARD") {
        Err(_) => Mode::Raise,
        Ok(value) => Mode::parse(&value).unwrap_or_else(|| {
            eprintln!(
                "[tenant-guard] SOLI_TENANT_GUARD={value:?} is not raise, log or off: using raise"
            );
            Mode::Raise
        }),
    })
}

/// Pin the mode on this thread (tests).
pub fn set_mode_for_thread(mode: Option<Mode>) {
    MODE_OVERRIDE.with(|m| m.set(mode));
}

#[inline]
pub fn any_declared() -> bool {
    DECLARED.load(Ordering::Relaxed)
}

/// `tenant_owned("customer_id")` on `class_name`.
pub fn declare(class_name: &str, field: &str) -> Result<(), String> {
    let field = field.trim();
    if field.is_empty() || !field.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return Err(format!(
            "tenant_owned(field) expects the name of the tenant field, e.g. \
             tenant_owned(\"customer_id\"), got {field:?}"
        ));
    }
    DECLARED.store(true, Ordering::Relaxed);
    let field: Rc<str> = field.into();
    OWNED.with(|m| m.borrow_mut().insert(class_name.to_string(), field.clone()));
    let collection = super::class_name_to_collection(class_name);
    OWNED_COLLECTIONS.with(|m| {
        m.borrow_mut()
            .insert(collection, (class_name.to_string(), field))
    });
    Ok(())
}

/// A class body is about to run again (hot reload, a spec redefining the
/// model): its declaration is the one the new body makes.
pub fn forget_class(class_name: &str) {
    if !any_declared() {
        return;
    }
    OWNED.with(|m| m.borrow_mut().remove(class_name));
    OWNED_COLLECTIONS.with(|m| m.borrow_mut().retain(|_, (model, _)| model != class_name));
}

/// Drop every declaration (hot reload of all models).
pub fn clear() {
    OWNED.with(|m| m.borrow_mut().clear());
    OWNED_COLLECTIONS.with(|m| m.borrow_mut().clear());
}

/// The tenant field of `class_name`, its own or an STI ancestor's.
pub fn tenant_field(class_name: &str) -> Option<Rc<str>> {
    if !any_declared() {
        return None;
    }
    // The class itself first, without an allocation: the common case.
    if let Some(field) = OWNED.with(|m| m.borrow().get(class_name).cloned()) {
        return Some(field);
    }
    let mut current = super::registry::sti_parent(class_name)?;
    for _ in 0..64 {
        if let Some(field) = OWNED.with(|m| m.borrow().get(&current).cloned()) {
            return Some(field);
        }
        current = super::registry::sti_parent(&current)?;
    }
    None
}

// ---------------------------------------------------------------------------
// Explicit escapes
// ---------------------------------------------------------------------------

/// The reason given to `across_tenants`: a non-blank string.
pub fn reason_from(value: Option<&crate::interpreter::value::Value>) -> Result<Rc<str>, String> {
    use crate::interpreter::value::Value;
    match value {
        Some(Value::String(s)) if !s.trim().is_empty() => Ok(s.trim().into()),
        _ => Err(
            "across_tenants(reason) needs the reason this query crosses tenants, \
                  e.g. across_tenants(\"the job gets the key of a record its customer created\")"
                .to_string(),
        ),
    }
}

/// While alive, every query on this thread may cross tenants, for `reason`
/// (`across_tenants("…") do … end`).
pub struct BlockBypass;

impl BlockBypass {
    pub fn enter(reason: Rc<str>) -> Self {
        BLOCK_REASONS.with(|r| r.borrow_mut().push(reason));
        Self
    }
}

impl Drop for BlockBypass {
    fn drop(&mut self) {
        BLOCK_REASONS.with(|r| {
            r.borrow_mut().pop();
        });
    }
}

fn block_reason() -> Option<Rc<str>> {
    BLOCK_REASONS.with(|r| r.borrow().last().cloned())
}

/// The reason the query running now crosses tenants, if it does: what the
/// dev query log tags it with.
pub fn active_reason() -> Option<String> {
    if !any_declared() {
        return None;
    }
    ACTIVE_REASON
        .with(|r| r.borrow().clone())
        .or_else(block_reason)
        .map(|r| r.to_string())
}

/// Marks the queries run while alive as crossing tenants for a reason.
pub struct ActiveReason(Option<Rc<str>>);

impl Drop for ActiveReason {
    fn drop(&mut self) {
        let previous = self.0.take();
        ACTIVE_REASON.with(|r| *r.borrow_mut() = previous);
    }
}

fn activate(reason: Rc<str>) -> ActiveReason {
    ActiveReason(ACTIVE_REASON.with(|r| r.borrow_mut().replace(reason)))
}

/// In dev, say once per reason and call site that a query crossed tenants.
fn trace_bypass(reason: &str, model: &str, op: &str) {
    if !crate::interpreter::builtins::template::is_dev_mode() {
        return;
    }
    let line = format!("[tenant-guard] across_tenants: {reason} — {model}.{op}");
    crate::interpreter::builtins::warn_once(&line, &line);
}

// ---------------------------------------------------------------------------
// Checks
// ---------------------------------------------------------------------------

/// Check a query builder before `op` runs it. `Ok` carries a guard that tags
/// the queries it issues with the bypass reason, if any.
pub fn check_builder(qb: &QueryBuilder, op: &str) -> Result<Option<ActiveReason>, String> {
    if !any_declared() {
        return Ok(None);
    }
    // The builder's own class, when it has one: the symbol table is a
    // process-wide lock every worker reads.
    let class_name = match &qb.class {
        Some(class) => class.name.as_str(),
        None => crate::interpreter::symbol_string(qb.class_name).unwrap_or(""),
    };
    let Some(field) = tenant_field(class_name) else {
        return Ok(None);
    };
    if mode() == Mode::Off {
        return Ok(None);
    }
    if let Some(reason) = qb.tenant_bypass.clone().or_else(block_reason) {
        trace_bypass(&reason, class_name, op);
        return Ok(Some(activate(reason)));
    }
    if qb.tenant_anchored || qb.never_matches || qb.tenant_verified.get() {
        return Ok(None);
    }
    let binds = |name: &str| qb.bind_vars.get(name).cloned();
    if qb
        .filter
        .as_deref()
        .is_some_and(|f| filter_is_scoped(f, "doc", &field, &binds, true))
    {
        qb.tenant_verified.set(true);
        return Ok(None);
    }
    let (query, _) = qb.build_query();
    violation(class_name, &field, op, &query)
}

/// Check a class-level method (`Model.find(key)`, `Model.count`…) on
/// `class_name`. `scoped`: its arguments already name one tenant
/// (`find_by("customer_id", id)`).
pub fn check_static(class_name: &str, op: &str, scoped: bool, query: &str) -> Result<(), String> {
    let Some(field) = tenant_field(class_name) else {
        return Ok(());
    };
    if mode() == Mode::Off || scoped {
        return Ok(());
    }
    if let Some(reason) = block_reason() {
        trace_bypass(&reason, class_name, op);
        return Ok(());
    }
    violation(class_name, &field, op, query).map(|_| ())
}

/// Check an `@sdbql{ … }` block: each `FOR v IN <collection>` over a
/// tenant-owned model's collection needs a FILTER with `v.<field> == …` as a
/// conjunct.
pub fn check_raw_sdbql(
    query: &str,
    binds: &dyn Fn(&str) -> Option<serde_json::Value>,
) -> Result<(), String> {
    if !any_declared() || mode() == Mode::Off {
        return Ok(());
    }
    let loops = for_loops(query);
    if loops.is_empty() {
        return Ok(());
    }
    for (var, collection) in loops {
        let Some((model, field)) = OWNED_COLLECTIONS.with(|m| m.borrow().get(&collection).cloned())
        else {
            continue;
        };
        if let Some(reason) = block_reason() {
            trace_bypass(&reason, &model, "@sdbql");
            continue;
        }
        let scoped = filter_clauses(query)
            .iter()
            .any(|clause| filter_is_scoped(clause, &var, &field, binds, false));
        if !scoped {
            violation_raw(&model, &field, &var, query)?;
        }
    }
    Ok(())
}

fn violation(
    model: &str,
    field: &str,
    op: &str,
    query: &str,
) -> Result<Option<ActiveReason>, String> {
    let op = if op.starts_with('@') || op.starts_with('.') {
        op.to_string()
    } else {
        format!(".{op}")
    };
    let message = format!(
        "{model}{op} is not scoped to a tenant: {model} is tenant_owned(\"{field}\") and this \
         query has no {field} == … condition (one under an OR does not count). Query: {query}. \
         Scope it ({model}.where({{\"{field}\": …}}), {model}.find_in({field}, key)) or say why \
         it crosses tenants: {model}.across_tenants(\"why\"){op}(…)"
    );
    report(message)
}

fn violation_raw(model: &str, field: &str, var: &str, query: &str) -> Result<(), String> {
    let query = query.split_whitespace().collect::<Vec<_>>().join(" ");
    let message = format!(
        "@sdbql over {model} is not scoped to a tenant: {model} is tenant_owned(\"{field}\") \
         and FOR {var} has no FILTER {var}.{field} == … (one under an OR does not count). \
         Query: {query}. Add the filter, or wrap the block in \
         across_tenants(\"why\") do … end"
    );
    report(message).map(|_| ())
}

fn report(message: String) -> Result<Option<ActiveReason>, String> {
    match mode() {
        Mode::Raise => Err(message),
        Mode::Log => {
            let action = crate::interpreter::builtins::current_action_name();
            let line = if action.is_empty() {
                format!("[tenant-guard] {message}")
            } else {
                format!("[tenant-guard] in {action}: {message}")
            };
            // Once per call site and query shape, not once per row of a loop.
            crate::interpreter::builtins::warn_once(&line, &line);
            Ok(None)
        }
        Mode::Off => Ok(None),
    }
}

// ---------------------------------------------------------------------------
// Filter analysis
// ---------------------------------------------------------------------------

/// Whether `expr` holds only when `{var}.{field}` equals one tenant.
///
/// A disjunction is scoped when every branch is; a conjunction when one of
/// its terms is; a term when it is `{var}.{field} == value` (either side).
/// `strict`: the value must be a bind holding one non-null value or a
/// literal — a builder filter. Raw SDBQL also accepts an expression (a
/// correlation with an outer loop: `a.customer_id == p.customer_id`).
pub fn filter_is_scoped(
    expr: &str,
    var: &str,
    field: &str,
    binds: &dyn Fn(&str) -> Option<serde_json::Value>,
    strict: bool,
) -> bool {
    scoped_expr(expr, var, field, binds, strict, 0)
}

fn scoped_expr(
    expr: &str,
    var: &str,
    field: &str,
    binds: &dyn Fn(&str) -> Option<serde_json::Value>,
    strict: bool,
    depth: usize,
) -> bool {
    if depth > 64 {
        return false;
    }
    let expr = expr.trim();
    if let Some(branches) = split_top(expr, BoolOp::Or) {
        return branches
            .iter()
            .all(|b| scoped_expr(b, var, field, binds, strict, depth + 1));
    }
    if let Some(terms) = split_top(expr, BoolOp::And) {
        return terms
            .iter()
            .any(|t| scoped_expr(t, var, field, binds, strict, depth + 1));
    }
    if let Some(inner) = strip_outer_parens(expr) {
        return scoped_expr(inner, var, field, binds, strict, depth + 1);
    }
    is_tenant_equality(expr, var, field, binds, strict)
}

fn is_tenant_equality(
    term: &str,
    var: &str,
    field: &str,
    binds: &dyn Fn(&str) -> Option<serde_json::Value>,
    strict: bool,
) -> bool {
    let Some((lhs, rhs)) = split_equality(term) else {
        return false;
    };
    // `{var}.{field}`, `{var}["{field}"]` or `{var}['{field}']`, compared
    // without building them: this runs on every guarded query.
    let target = |side: &str| {
        let Some(rest) = side.trim().strip_prefix(var) else {
            return false;
        };
        if let Some(name) = rest.strip_prefix('.') {
            return name == field;
        }
        ["\"", "'"].iter().any(|q| {
            rest.strip_prefix('[')
                .and_then(|r| r.strip_prefix(q))
                .and_then(|r| r.strip_suffix(']'))
                .and_then(|r| r.strip_suffix(q))
                == Some(field)
        })
    };
    let value = if target(lhs) {
        rhs
    } else if target(rhs) {
        lhs
    } else {
        return false;
    };
    one_tenant_value(value.trim(), var, binds, strict)
}

fn one_tenant_value(
    value: &str,
    var: &str,
    binds: &dyn Fn(&str) -> Option<serde_json::Value>,
    strict: bool,
) -> bool {
    if let Some(name) = value.strip_prefix('@') {
        if name.starts_with('@') || name.is_empty() {
            return false;
        }
        return match binds(name) {
            Some(serde_json::Value::String(s)) => !s.is_empty(),
            Some(serde_json::Value::Number(_)) => true,
            _ => false,
        };
    }
    let lower = value.to_ascii_lowercase();
    if value.is_empty() || lower == "null" || value.starts_with('[') || value.starts_with('{') {
        return false;
    }
    if is_quoted(value) {
        return value.len() > 2;
    }
    if value.parse::<f64>().is_ok() {
        return true;
    }
    // An expression. A builder filter's value comes from a bind; raw SDBQL
    // may correlate with another loop, but not with its own document.
    !strict
        && !value
            .strip_prefix(var)
            .is_some_and(|rest| rest.starts_with('.'))
}

fn is_quoted(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() >= 2
        && matches!(bytes[0], b'"' | b'\'' | b'`')
        && bytes[bytes.len() - 1] == bytes[0]
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BoolOp {
    And,
    Or,
}

/// Walk `s` at nesting depth 0, outside strings, calling `visit(index)` on
/// each byte there; `visit` returns how many bytes to skip after a match.
fn scan_top(s: &str, mut visit: impl FnMut(usize) -> Option<usize>) {
    let bytes = s.as_bytes();
    let mut depth: i32 = 0;
    let mut quote: Option<u8> = None;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' | b'\'' | b'`' => quote = Some(b),
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth -= 1,
            _ if depth == 0 => {
                if let Some(skip) = visit(i) {
                    i += skip.max(1);
                    continue;
                }
            }
            _ => {}
        }
        i += 1;
    }
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'@' || b == b'.'
}

/// A keyword (case-insensitive, on word boundaries) at `i`.
fn keyword_at(s: &str, i: usize, keyword: &str) -> bool {
    let bytes = s.as_bytes();
    let end = i + keyword.len();
    end <= bytes.len()
        && bytes[i..end].eq_ignore_ascii_case(keyword.as_bytes())
        && (i == 0 || !is_ident_byte(bytes[i - 1]))
        && (end == bytes.len() || !is_ident_byte(bytes[end]))
}

/// `s` cut at each top-level `op`; `None` when there is none (no allocation
/// for the common single term).
fn split_top(s: &str, op: BoolOp) -> Option<Vec<&str>> {
    let (word, symbol) = match op {
        BoolOp::And => ("AND", "&&"),
        BoolOp::Or => ("OR", "||"),
    };
    let bytes = s.as_bytes();
    let has_symbol = bytes.windows(2).any(|w| w == symbol.as_bytes());
    let has_word = bytes
        .windows(word.len())
        .any(|w| w.eq_ignore_ascii_case(word.as_bytes()));
    if !has_symbol && !has_word {
        return None;
    }
    let mut cuts: Vec<(usize, usize)> = Vec::new();
    scan_top(s, |i| {
        if s.as_bytes()[i..].starts_with(symbol.as_bytes()) {
            cuts.push((i, symbol.len()));
            return Some(symbol.len());
        }
        if keyword_at(s, i, word) {
            cuts.push((i, word.len()));
            return Some(word.len());
        }
        None
    });
    if cuts.is_empty() {
        return None;
    }
    let mut parts = Vec::with_capacity(cuts.len() + 1);
    let mut start = 0;
    for (at, len) in cuts {
        parts.push(&s[start..at]);
        start = at + len;
    }
    parts.push(&s[start..]);
    Some(parts)
}

/// `( … )` around the whole expression, without the parentheses.
fn strip_outer_parens(s: &str) -> Option<&str> {
    let s = s.trim();
    if !s.starts_with('(') || !s.ends_with(')') {
        return None;
    }
    // The opening parenthesis must close at the very end.
    let inner = &s[1..s.len() - 1];
    let mut balanced = true;
    let mut depth = 0i32;
    // Depth must never dip below zero: that would mean the first `(` closed
    // before the end, as in `(a) AND (b)`.
    let bytes = inner.as_bytes();
    let mut quote: Option<u8> = None;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
        } else {
            match b {
                b'"' | b'\'' | b'`' => quote = Some(b),
                b'(' | b'[' | b'{' => depth += 1,
                b')' | b']' | b'}' => {
                    depth -= 1;
                    if depth < 0 {
                        balanced = false;
                        break;
                    }
                }
                _ => {}
            }
        }
        i += 1;
    }
    (balanced && depth == 0).then_some(inner)
}

/// `lhs == rhs` at depth 0 (not `!=`, `<=`, `>=`, `===`).
fn split_equality(term: &str) -> Option<(&str, &str)> {
    let bytes = term.as_bytes();
    let mut found: Option<usize> = None;
    let mut count = 0;
    scan_top(term, |i| {
        if bytes[i] == b'='
            && bytes.get(i + 1) == Some(&b'=')
            && bytes.get(i + 2) != Some(&b'=')
            && (i == 0 || !matches!(bytes[i - 1], b'!' | b'<' | b'>' | b'='))
        {
            found = Some(i);
            count += 1;
            return Some(2);
        }
        None
    });
    let at = found.filter(|_| count == 1)?;
    Some((&term[..at], &term[at + 2..]))
}

const CLAUSE_KEYWORDS: &[&str] = &[
    "FOR", "FILTER", "SORT", "LIMIT", "RETURN", "LET", "COLLECT", "INSERT", "UPDATE", "REPLACE",
    "REMOVE", "UPSERT", "WITH", "WINDOW", "SEARCH", "PRUNE", "OPTIONS",
];

/// `FOR v IN collection` heads anywhere in the query (subqueries included).
/// Traversals (`FOR v, e IN 1..2 OUTBOUND …`) and bind-parameter collections
/// are not plain collection scans and are left alone.
fn for_loops(query: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let bytes = query.as_bytes();
    let mut i = 0;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if matches!(b, b'"' | b'\'' | b'`') {
            quote = Some(b);
            i += 1;
            continue;
        }
        if keyword_at(query, i, "FOR") {
            let mut words = query[i + 3..].split_whitespace();
            if let (Some(var), Some(kw), Some(collection)) =
                (words.next(), words.next(), words.next())
            {
                let collection =
                    collection.trim_end_matches(|c: char| !(c.is_alphanumeric() || c == '_'));
                if kw.eq_ignore_ascii_case("IN")
                    && var.chars().all(|c| c.is_alphanumeric() || c == '_')
                    && !collection.is_empty()
                    && collection.chars().all(|c| c.is_alphanumeric() || c == '_')
                    && !collection
                        .chars()
                        .next()
                        .is_some_and(|c| c.is_ascii_digit())
                {
                    out.push((var.to_string(), collection.to_string()));
                }
            }
            i += 3;
            continue;
        }
        i += 1;
    }
    out
}

/// The expression of every `FILTER` in the query, each cut at the next
/// clause keyword of its own level (or the parenthesis closing its subquery).
fn filter_clauses(query: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let bytes = query.as_bytes();
    let mut i = 0;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if matches!(b, b'"' | b'\'' | b'`') {
            quote = Some(b);
            i += 1;
            continue;
        }
        if keyword_at(query, i, "FILTER") {
            let start = i + "FILTER".len();
            let end = clause_end(query, start);
            out.push(&query[start..end]);
            i = start;
            continue;
        }
        i += 1;
    }
    out
}

fn clause_end(query: &str, start: usize) -> usize {
    let bytes = query.as_bytes();
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    let mut i = start;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' | b'\'' | b'`' => quote = Some(b),
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => {
                if depth == 0 {
                    return i;
                }
                depth -= 1;
            }
            _ if depth == 0 && CLAUSE_KEYWORDS.iter().any(|k| keyword_at(query, i, k)) => {
                return i;
            }
            _ => {}
        }
        i += 1;
    }
    bytes.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn binds(pairs: &[(&str, serde_json::Value)]) -> impl Fn(&str) -> Option<serde_json::Value> {
        let map: HashMap<String, serde_json::Value> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect();
        move |name: &str| map.get(name).cloned()
    }

    fn scoped(filter: &str, b: &[(&str, serde_json::Value)]) -> bool {
        filter_is_scoped(filter, "doc", "customer_id", &binds(b), true)
    }

    #[test]
    fn an_equality_on_the_tenant_field_scopes() {
        assert!(scoped("doc.customer_id == @c", &[("c", json!("k1"))]));
        assert!(scoped("@c == doc.customer_id", &[("c", json!("k1"))]));
        assert!(scoped("doc.customer_id == @c", &[("c", json!(42))]));
        assert!(scoped("doc.customer_id == \"k1\"", &[]));
    }

    #[test]
    fn a_conjunction_anywhere_in_the_chain_scopes() {
        let b = [("c", json!("k1")), ("ids", json!(["a"]))];
        assert!(scoped("doc.customer_id == @c AND doc.x IN @ids", &b));
        assert!(scoped("doc.x IN @ids && doc.customer_id == @c", &b));
        assert!(scoped("(doc.x IN @ids) AND ((doc.customer_id == @c))", &b));
        assert!(scoped(
            "((doc.customer_id == @c)) AND (doc.action_ids ANY IN @ids)",
            &b
        ));
        assert!(scoped("doc.customer_id == @c and doc.x == 1", &b));
    }

    #[test]
    fn an_or_does_not_scope_unless_every_branch_does() {
        let b = [("c", json!("k1"))];
        assert!(!scoped("doc.customer_id == @c OR doc.public == true", &b));
        assert!(!scoped("(doc.customer_id == @c) || doc.public == true", &b));
        assert!(!scoped(
            "doc.x == 1 AND (doc.customer_id == @c OR doc.public == true)",
            &b
        ));
        assert!(scoped(
            "(doc.customer_id == @c AND doc.a == 1) OR (doc.customer_id == @c AND doc.b == 2)",
            &b
        ));
    }

    #[test]
    fn other_shapes_do_not_scope() {
        let b = [
            ("c", json!("k1")),
            ("none", json!(null)),
            ("many", json!(["k1", "k2"])),
            ("empty", json!("")),
        ];
        assert!(!scoped("doc._key == @c", &b));
        assert!(!scoped("doc.customer_id != @c", &b));
        assert!(!scoped("doc.customer_id >= @c", &b));
        assert!(!scoped("doc.customer_id == @none", &b));
        assert!(!scoped("doc.customer_id == @missing", &b));
        assert!(!scoped("doc.customer_id == @empty", &b));
        assert!(!scoped("doc.customer_id IN @many", &b));
        assert!(!scoped("doc.customer_id == null", &b));
        assert!(!scoped("doc.customer_id == doc.owner_id", &b));
        assert!(!scoped("doc.customer_id_old == @c", &b));
        assert!(!scoped("NOT (doc.customer_id == @c)", &b));
        assert!(!scoped("\"doc.customer_id == @c\" == doc.x", &b));
        assert!(!scoped("", &b));
    }

    #[test]
    fn the_hash_filter_echo_scopes() {
        // What `.where({"customer_id": id, "perimeter_id": key})` renders.
        assert!(scoped(
            "doc.customer_id == @customer_id__eq_0 AND doc.perimeter_id == @perimeter_id__eq_1",
            &[
                ("customer_id__eq_0", json!("c1")),
                ("perimeter_id__eq_1", json!("p1"))
            ]
        ));
        // A chained `.where`: `(A) AND (B)`.
        assert!(scoped(
            "(doc.perimeter_id == @p) AND (doc.customer_id == @customer_id__eq_0)",
            &[("customer_id__eq_0", json!("c1")), ("p", json!("x"))]
        ));
    }

    #[test]
    fn raw_sdbql_loops_and_filters_are_found() {
        let q = "FOR a IN actions FILTER a.customer_id == @cid AND a.x == 1 \
                 LET n = (FOR p IN plans FILTER p.k == a.k RETURN p) RETURN a";
        assert_eq!(
            for_loops(q),
            vec![
                ("a".to_string(), "actions".to_string()),
                ("p".to_string(), "plans".to_string())
            ]
        );
        let clauses = filter_clauses(q);
        assert_eq!(clauses.len(), 2);
        assert_eq!(clauses[0].trim(), "a.customer_id == @cid AND a.x == 1");
        assert_eq!(clauses[1].trim(), "p.k == a.k");
        let b = binds(&[("cid", json!("c1"))]);
        assert!(filter_is_scoped(clauses[0], "a", "customer_id", &b, false));
        assert!(!filter_is_scoped(clauses[1], "p", "customer_id", &b, false));
        // A correlation with an outer loop scopes raw SDBQL.
        assert!(filter_is_scoped(
            "p.customer_id == a.customer_id",
            "p",
            "customer_id",
            &b,
            false
        ));
        assert!(!filter_is_scoped(
            "p.customer_id == p.owner",
            "p",
            "customer_id",
            &b,
            false
        ));
        assert!(for_loops("FOR v, e IN 1..2 OUTBOUND @start edges RETURN v").is_empty());
        assert!(for_loops("RETURN \"FOR x IN actions\"").is_empty());
    }

    #[test]
    fn the_mode_parses_and_a_typo_is_not_off() {
        assert_eq!(Mode::parse("raise"), Some(Mode::Raise));
        assert_eq!(Mode::parse(" LOG "), Some(Mode::Log));
        assert_eq!(Mode::parse("off"), Some(Mode::Off));
        assert_eq!(Mode::parse(""), Some(Mode::Raise));
        assert_eq!(Mode::parse("of"), None);
    }

    #[test]
    fn a_model_is_owned_through_its_sti_parent_and_forgotten_on_redefinition() -> Result<(), String>
    {
        declare("TgWidget", "org_id")?;
        assert_eq!(tenant_field("TgWidget").as_deref(), Some("org_id"));
        assert_eq!(tenant_field("TgOther"), None);
        forget_class("TgWidget");
        assert_eq!(tenant_field("TgWidget"), None);
        assert!(declare("TgWidget", "org id").is_err());
        Ok(())
    }

    #[test]
    fn raw_sdbql_over_an_owned_collection_needs_the_filter() -> Result<(), String> {
        declare("TgAction", "customer_id")?;
        set_mode_for_thread(Some(Mode::Raise));
        let collection = super::super::class_name_to_collection("TgAction");
        let b = binds(&[("cid", json!("c1"))]);
        let scoped_query = format!("FOR a IN {collection} FILTER a.customer_id == @cid RETURN a");
        assert!(check_raw_sdbql(&scoped_query, &b).is_ok());
        let unscoped = format!("FOR a IN {collection} FILTER a._key == @cid RETURN a");
        let err = check_raw_sdbql(&unscoped, &b).err().unwrap_or_default();
        assert!(err.contains("TgAction"), "{err}");
        {
            let _bypass = BlockBypass::enter("support console".into());
            assert!(check_raw_sdbql(&unscoped, &b).is_ok());
        }
        set_mode_for_thread(Some(Mode::Log));
        assert!(check_raw_sdbql(&unscoped, &b).is_ok());
        set_mode_for_thread(Some(Mode::Off));
        assert!(check_raw_sdbql(&unscoped, &b).is_ok());
        set_mode_for_thread(None);
        forget_class("TgAction");
        Ok(())
    }

    fn builder(filter: Option<&str>, binds: &[(&str, serde_json::Value)]) -> QueryBuilder {
        let mut qb = QueryBuilder::new("TgOrder".to_string(), "tg_orders".to_string());
        qb.filter = filter.map(str::to_string);
        qb.bind_vars = binds
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect();
        qb
    }

    #[test]
    fn a_builder_is_checked_in_each_mode() -> Result<(), String> {
        declare("TgOrder", "customer_id")?;
        set_mode_for_thread(Some(Mode::Raise));

        let mut scoped = builder(Some("doc.customer_id == @c"), &[("c", json!("c1"))]);
        assert!(check_builder(&scoped, "all")?.is_none());
        assert!(scoped.tenant_verified.get());
        // A verified builder whose filter is replaced is checked again.
        let mut status = HashMap::new();
        status.insert("s".to_string(), json!("open"));
        scoped.set_filter("doc.status == @s".to_string(), status);
        assert!(check_builder(&scoped, "all").is_err());

        let unscoped = builder(Some("doc.status == @s"), &[("s", json!("open"))]);
        let err = check_builder(&unscoped, "each").err().unwrap_or_default();
        assert!(
            err.starts_with("TgOrder.each is not scoped to a tenant"),
            "{err}"
        );
        assert!(err.contains("FOR doc IN tg_orders"), "{err}");
        assert!(check_builder(&builder(None, &[]), "count").is_err());

        // The explicit escape lets it run and names the reason for the log.
        let mut bypassed = builder(None, &[]);
        bypassed.tenant_bypass = Some("support console lists every customer".into());
        {
            let guard = check_builder(&bypassed, "all")?;
            assert!(guard.is_some());
            assert_eq!(
                active_reason().as_deref(),
                Some("support console lists every customer")
            );
        }
        assert_eq!(active_reason(), None);
        {
            let _block = BlockBypass::enter("hourly sync".into());
            assert!(check_builder(&builder(None, &[]), "all").is_ok());
            assert_eq!(active_reason().as_deref(), Some("hourly sync"));
        }
        assert!(check_builder(&builder(None, &[]), "all").is_err());

        // A builder a loaded record made is anchored by it.
        let mut anchored = builder(Some("doc.plan_id == @p"), &[("p", json!("p1"))]);
        anchored.tenant_anchored = true;
        assert!(check_builder(&anchored, "all")?.is_none());

        set_mode_for_thread(Some(Mode::Log));
        assert!(check_builder(&unscoped, "all")?.is_none());
        set_mode_for_thread(Some(Mode::Off));
        assert!(check_builder(&unscoped, "all")?.is_none());

        // A model that does not declare it is not touched.
        set_mode_for_thread(Some(Mode::Raise));
        let mut global = builder(None, &[]);
        global.class_name = crate::interpreter::get_symbol("TgUser");
        assert!(check_builder(&global, "all")?.is_none());

        set_mode_for_thread(None);
        forget_class("TgOrder");
        Ok(())
    }

    #[test]
    fn a_class_level_method_is_checked_unless_its_arguments_scope_it() -> Result<(), String> {
        declare("TgInvoice", "customer_id")?;
        set_mode_for_thread(Some(Mode::Raise));
        let err = check_static("TgInvoice", "find", false, "FOR doc IN x")
            .err()
            .unwrap_or_default();
        assert!(err.starts_with("TgInvoice.find is not scoped"), "{err}");
        assert!(check_static("TgInvoice", "find_by", true, "").is_ok());
        assert!(check_static("TgUser", "find", false, "").is_ok());
        {
            let _block = BlockBypass::enter("job reloads its campaign".into());
            assert!(check_static("TgInvoice", "find", false, "").is_ok());
        }
        set_mode_for_thread(Some(Mode::Log));
        assert!(check_static("TgInvoice", "count", false, "").is_ok());
        set_mode_for_thread(None);
        forget_class("TgInvoice");
        Ok(())
    }

    #[test]
    fn a_reason_must_say_something() {
        use crate::interpreter::value::Value;
        assert!(reason_from(None).is_err());
        assert!(reason_from(Some(&Value::String("   ".into()))).is_err());
        assert!(reason_from(Some(&Value::Null)).is_err());
        assert_eq!(
            reason_from(Some(&Value::String(" cron ".into())))
                .ok()
                .as_deref(),
            Some("cron")
        );
    }
}

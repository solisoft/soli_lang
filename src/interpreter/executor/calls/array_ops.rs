//! Pure, engine-agnostic array transforms shared by the tree-walking
//! interpreter and the bytecode VM.
//!
//! The VM used to reimplement these inline, and the copies had drifted:
//! `flatten` in the VM flattened only a single level (and rejected a depth
//! argument) while the interpreter — the reference engine — flattens
//! recursively with an optional depth. Sharing one implementation keeps the
//! engines in lockstep so a fix lands in exactly one place.

use crate::error::RuntimeError;
use crate::interpreter::executor::operators::compare_decimal_float;
use crate::interpreter::value::{compare_int_float, HashKey, HashPairs, SoliStr, Value};
use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

/// A hashable stand-in for the `Value`s that can be hashed *without* changing
/// `Value`'s `PartialEq` semantics. `None` from [`fast_key`] means "this value's
/// equality can't be reproduced by hashing" and sends it to a linear fallback.
///
/// Getting this wrong is silent — `uniq` would keep or drop the wrong elements —
/// so each variant below records why it is shaped the way it is.
#[derive(PartialEq, Eq, Hash)]
enum FastKey {
    Null,
    Bool(bool),
    /// Integral numbers. `Int(1)` and `Float(1.0)` **must** collide: `Value`'s
    /// `PartialEq` has cross-type numeric arms, so a set that separated them
    /// would make `[1, 1.0].uniq()` return two elements instead of one.
    Num(i64),
    /// Finite non-integral floats, keyed by bit pattern. `±0.0` never reaches
    /// here — it is integral, so it normalises to `Num(0)` — which matters
    /// because `-0.0 == 0.0` while their bit patterns differ.
    FloatBits(u64),
    Str(SoliStr),
    Sym(SoliStr),
}

fn fast_key(v: &Value) -> Option<FastKey> {
    Some(match v {
        Value::Null => FastKey::Null,
        Value::Bool(b) => FastKey::Bool(*b),
        Value::Int(n) => FastKey::Num(*n),
        Value::Float(f) => {
            if f.is_nan() {
                // `NaN != NaN`, so every NaN must survive a dedup. Only the
                // linear fallback, which uses `PartialEq`, reproduces that.
                return None;
            }
            if f.fract() == 0.0 && *f >= i64::MIN as f64 && *f < -(i64::MIN as f64) {
                FastKey::Num(*f as i64)
            } else {
                FastKey::FloatBits(f.to_bits())
            }
        }
        Value::String(s) => FastKey::Str(s.clone()),
        Value::Symbol(s) => FastKey::Sym(s.clone()),
        // Everything else falls back:
        //   * `Decimal` compares only against `Decimal` and its equality is not
        //     obviously bit-for-bit (`1.10` vs `1.1`),
        //   * `Array`/`Hash` compare structurally,
        //   * `Instance` compares by timestamp (DateTime) or pointer identity,
        //   * `Deferred` compares as its resolved value — callers resolve those
        //     up front via [`resolve_deferred`] so they never arrive here.
        _ => return None,
    })
}

/// Membership test for `Value`s that is O(1) for the common scalar cases while
/// staying exactly faithful to `Value`'s `PartialEq`.
///
/// The two buckets never need to be consulted together: `PartialEq`'s catch-all
/// arm is `false`, so no hashable value can ever equal an unhashable one.
#[derive(Default)]
struct ValueSet {
    hashed: HashSet<FastKey, ahash::RandomState>,
    /// Values whose equality cannot be hashed. Rare in practice, so the linear
    /// scan here keeps the common path exact without costing anything real.
    other: Vec<Value>,
}

impl ValueSet {
    fn with_capacity(n: usize) -> Self {
        Self {
            hashed: HashSet::with_capacity_and_hasher(n, crate::interpreter::value::map_hasher()),
            other: Vec::new(),
        }
    }

    /// Insert, returning `true` when the value was not already present.
    fn insert(&mut self, v: &Value) -> bool {
        match fast_key(v) {
            Some(k) => self.hashed.insert(k),
            None => {
                if self.other.iter().any(|o| o == v) {
                    false
                } else {
                    self.other.push(v.clone());
                    true
                }
            }
        }
    }

    /// Remove, returning `true` when the value was present. Lets a caller test
    /// membership and consume it in one hash operation — which is why there is
    /// no separate `contains`: every caller here needs to record something
    /// alongside the answer, so a pure query would always be a wasted hash.
    fn remove(&mut self, v: &Value) -> bool {
        match fast_key(v) {
            Some(k) => self.hashed.remove(&k),
            None => match self.other.iter().position(|o| o == v) {
                Some(i) => {
                    self.other.swap_remove(i);
                    true
                }
                None => false,
            },
        }
    }

    fn from_slice(items: &[Value]) -> Self {
        let mut set = Self::with_capacity(items.len());
        for item in items {
            set.insert(item);
        }
        set
    }
}

/// Resolve `grouped {}` deferreds up front so they can be keyed by the value
/// they stand for. Returns `None` — and does no work — when there are none,
/// which is the overwhelmingly common case.
fn resolve_deferred(items: &[Value]) -> Option<Vec<Value>> {
    if items.iter().any(Value::is_deferred) {
        Some(items.iter().map(Value::force_deferred).collect())
    } else {
        None
    }
}

/// Join `items` with `delim` into a single string.
///
/// Prefills capacity from [`Value::display_len`] and writes with
/// [`Value::write_to_string`] — no intermediate `Vec<String>` and no per-element
/// `format!`. Shared by the VM, interpreter, and Array class so they cannot
/// diverge on either speed or formatting.
pub fn join_values(items: &[Value], delim: &str) -> String {
    if items.is_empty() {
        return String::new();
    }
    let mut total_len = delim.len().saturating_mul(items.len().saturating_sub(1));
    for value in items {
        total_len = total_len.saturating_add(value.display_len());
    }
    let mut result = String::with_capacity(total_len);
    for (i, value) in items.iter().enumerate() {
        if i > 0 {
            result.push_str(delim);
        }
        value.write_to_string(&mut result);
    }
    result
}

/// Render a hash as `{k => v, ...}` without intermediate `format!`/`join`.
pub fn hash_pairs_to_string<'a, I>(entries: I, len_hint: usize) -> String
where
    I: IntoIterator<Item = (&'a crate::interpreter::value::HashKey, &'a Value)>,
{
    if len_hint == 0 {
        return "{}".to_string();
    }
    // Rough pre-size: braces + " => " + ", " per entry.
    let mut result = String::with_capacity(2 + len_hint.saturating_mul(16));
    result.push('{');
    for (i, (k, v)) in entries.into_iter().enumerate() {
        if i > 0 {
            result.push_str(", ");
        }
        k.write_key_to_string(&mut result);
        result.push_str(" => ");
        v.write_to_string(&mut result);
    }
    result.push('}');
    result
}

/// Linear lookup in a flat entry slice — used by the interpreter fallback that
/// receives `&[(HashKey, Value)]` instead of a live `HashPairs`. Avoids
/// rebuilding an `IndexMap` just to do one get/has_key.
#[inline]
pub fn find_in_entries<'a>(
    entries: &'a [(crate::interpreter::value::HashKey, Value)],
    key: &crate::interpreter::value::HashKey,
) -> Option<&'a Value> {
    entries.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

/// Flatten `items` up to `max_depth` levels deep (`None` = fully recursive).
/// Hard ceiling on `flatten` recursion.
///
/// `flatten()` with no argument means "all the way down", which on a cyclic
/// array (`a = [a]`, or a parent/child pair) recursed forever and overflowed
/// the native stack — an abort of the whole process, not a catchable error.
/// Beyond this depth the remaining nesting is left as-is, exactly as an
/// explicit `flatten(n)` would.
const FLATTEN_DEPTH_CEILING: usize = 256;

pub(crate) fn flatten_values(items: &[Value], max_depth: Option<usize>) -> Vec<Value> {
    fn recur(arr: &[Value], depth: usize, max: Option<usize>) -> Vec<Value> {
        if depth >= FLATTEN_DEPTH_CEILING {
            return arr.to_vec();
        }
        if let Some(max) = max {
            if depth >= max {
                return arr.to_vec();
            }
        }
        let mut result = Vec::with_capacity(arr.len());
        for item in arr {
            if let Value::Array(inner) = item {
                result.extend(recur(&inner.borrow(), depth + 1, max));
            } else {
                result.push(item.clone());
            }
        }
        result
    }
    recur(items, 0, max_depth)
}

/// `xs.first` / `xs.last` — the element, nil when empty — and, with a count,
/// `xs.first(n)` / `xs.last(n)`: an array of at most `n` elements from that
/// end, Ruby's shape. One definition for both engines; the count form used to
/// be a wrong-arity error (#679). Errors are messages for the caller's span.
pub(crate) fn first_or_last(
    items: &[Value],
    from_end: bool,
    args: &[Value],
) -> Result<Value, String> {
    let name = if from_end { "last" } else { "first" };
    match args {
        [] => Ok(if from_end {
            items.last()
        } else {
            items.first()
        }
        .cloned()
        .unwrap_or(Value::Null)),
        [Value::Int(n)] if *n >= 0 => {
            let take = (*n as usize).min(items.len());
            let slice = if from_end {
                &items[items.len() - take..]
            } else {
                &items[..take]
            };
            Ok(Value::Array(Rc::new(RefCell::new(slice.to_vec()))))
        }
        [Value::Int(n)] => Err(format!("{name}({n}): the count must not be negative")),
        [other] => Err(format!(
            "{name}() expects an Int count, got {}",
            other.type_name()
        )),
        _ => Err(format!(
            "{name}() takes at most 1 argument (a count), got {}",
            args.len()
        )),
    }
}

/// Hash each pair independently so insertion order cannot affect equality.
/// Use the scalar set's numeric normalization, including 1 == 1.0 and ±0.
/// Abandon the entire fast path for nested or deferred values, which may
/// compare equal to a previously seen record after resolution.
fn uniq_flat_records(items: &[Value]) -> Option<Vec<Value>> {
    use std::collections::hash_map::Entry;
    // A single repeated value needs just one comparison per row and
    // no table. Stop probing as soon as the first distinct row appears.
    let first = items.first()?;
    if items[1..].iter().all(|row| first == row) {
        return Some(vec![first.clone()]);
    }
    let state = crate::interpreter::value::map_hasher();
    let mut seen = std::collections::HashMap::with_capacity_and_hasher(items.len(), state.clone());
    let mut result = Vec::with_capacity(items.len());
    for item in items {
        let Value::Hash(record) = item else {
            return None;
        };
        let fields = record.borrow();
        let mut fingerprint = fields.len() as u64;
        for (key, value) in fields.iter() {
            fingerprint ^= state.hash_one((key, fast_key(value)?));
        }
        // A collision is only a candidate, never proof of equality.
        // Fall back to structural scans on a genuine collision, avoiding
        // a separate allocation for every distinct record in the common case.
        match seen.entry(fingerprint) {
            Entry::Vacant(slot) => {
                slot.insert(item);
                result.push(item.clone());
            }
            Entry::Occupied(slot) if *slot.get() != item => return None,
            Entry::Occupied(_) => {}
        }
    }
    Some(result)
}

/// Deduplicate `items`, preserving first-occurrence order (value equality).
///
/// Uses a hash set rather than scanning the output. The scan made this O(n·k)
/// in the number of unique elements — measurably quadratic in practice: on an
/// all-unique array `uniq()` cost 1 ms at n=1000 but **295 ms at n=16000**,
/// quadrupling on every doubling.
pub(crate) fn uniq_values(items: &[Value]) -> Vec<Value> {
    let resolved = resolve_deferred(items);
    let items = resolved.as_deref().unwrap_or(items);

    if items.len() >= 16 && matches!(items.first(), Some(Value::Hash(_))) {
        if let Some(result) = uniq_flat_records(items) {
            return result;
        }
    }

    let mut seen = ValueSet::with_capacity(items.len());
    let mut result: Vec<Value> = Vec::with_capacity(items.len());
    for item in items {
        if seen.insert(item) {
            result.push(item.clone());
        }
    }
    result
}

/// `a | b` — every distinct value of `a`, then those of `b` not already present,
/// in first-occurrence order.
pub(crate) fn union_values(a: &[Value], b: &[Value]) -> Vec<Value> {
    let ra = resolve_deferred(a);
    let a = ra.as_deref().unwrap_or(a);
    let rb = resolve_deferred(b);
    let b = rb.as_deref().unwrap_or(b);

    let mut seen = ValueSet::with_capacity(a.len() + b.len());
    let mut result: Vec<Value> = Vec::with_capacity(a.len() + b.len());
    for item in a.iter().chain(b.iter()) {
        if seen.insert(item) {
            result.push(item.clone());
        }
    }
    result
}

/// `a & b` — the distinct values of `a` that also appear in `b`, in `a`'s order.
///
/// One set, one hash operation per element. Seeding it with `b` and *removing*
/// on a hit gives both halves of the contract at once: a hit means the value was
/// in `b`, and the removal means a repeat of it in `a` cannot match again. The
/// obvious two-set version — membership in `b`, plus a second "already emitted"
/// set — hashes every element twice to learn the same thing.
pub(crate) fn intersection_values(a: &[Value], b: &[Value]) -> Vec<Value> {
    let ra = resolve_deferred(a);
    let a = ra.as_deref().unwrap_or(a);
    let rb = resolve_deferred(b);
    let b = rb.as_deref().unwrap_or(b);

    let mut remaining = ValueSet::from_slice(b);
    // The result cannot exceed either input; sizing up front avoids the ~14
    // reallocations (and the doubling memcpy behind them) that growing from
    // empty costs on a 20k-element result.
    let mut result: Vec<Value> = Vec::with_capacity(a.len().min(b.len()));
    for item in a {
        if remaining.remove(item) {
            result.push(item.clone());
        }
    }
    result
}

/// `a - b` — the distinct values of `a` absent from `b`, in `a`'s order.
///
/// The same one-set trick as [`intersection_values`], read the other way round:
/// seed with `b`, then *insert* each element of `a`. The insert succeeds only
/// when the value was neither in `b` nor already emitted — which is exactly the
/// keep condition — and marks it emitted in the same operation.
///
/// Note this dedups the result, where Ruby's `Array#-` keeps duplicates from
/// `a` (`[1, 1, 2] - [3]` is `[1, 1, 2]` in Ruby, `[1, 2]` here).
pub(crate) fn difference_values(a: &[Value], b: &[Value]) -> Vec<Value> {
    let ra = resolve_deferred(a);
    let a = ra.as_deref().unwrap_or(a);
    let rb = resolve_deferred(b);
    let b = rb.as_deref().unwrap_or(b);

    let mut excluded = ValueSet::from_slice(b);
    let mut result: Vec<Value> = Vec::with_capacity(a.len());
    for item in a {
        if excluded.insert(item) {
            result.push(item.clone());
        }
    }
    result
}

/// Drop `null` elements from `items`.
pub(crate) fn compact_values(items: &[Value]) -> Vec<Value> {
    items
        .iter()
        .filter(|v| !matches!(v, Value::Null))
        .cloned()
        .collect()
}

// ---------------------------------------------------------------------------
// Field-keyed aggregates
//
// These exist to keep whole-collection work inside Rust. The alternative
// spelling — `orders.reduce(fn(a, o) { return a + o["amount"] }, 0)` — runs a
// Soli closure per element, and a closure call is ~45-235x the cost of the same
// operation done natively (measured: `sum` 0.005 ms native vs 1.128 ms via
// `reduce` over 20k rows). Every method here takes a *field name* rather than a
// callback precisely so the loop never re-enters the interpreter.
// ---------------------------------------------------------------------------

/// Read `field` from one record: a hash key, an instance attribute, or an index
/// into an array row. Shared by `pluck`/`pick` and every field-keyed method, so
/// the whole family reads a record the same way.
///
/// Instances matter as much as hashes here: rows from the ORM are instances, so
/// without this arm `User.all().filter_by("role", "admin")` would match nothing
/// and report it as an empty result rather than an error.
pub(crate) fn field_of(value: &Value, key: &Value) -> Value {
    use crate::interpreter::value::HashKey;
    match (value, key) {
        (Value::Hash(h), Value::String(s)) => {
            let hk = HashKey::String(s.clone());
            h.borrow().get(&hk).cloned().unwrap_or(Value::Null)
        }
        (Value::Instance(inst), Value::String(s)) => inst
            .borrow()
            .fields
            .get(s.as_str())
            .cloned()
            .unwrap_or(Value::Null),
        (Value::Array(a), Value::Int(i)) => {
            let arr = a.borrow();
            let idx = if *i < 0 {
                (arr.len() as i64 + *i) as usize
            } else {
                *i as usize
            };
            arr.get(idx).cloned().unwrap_or(Value::Null)
        }
        // A `grouped {}` deferred stands for the row it resolves to.
        _ if value.is_deferred() => field_of(&value.force_deferred(), key),
        _ => Value::Null,
    }
}

/// A `Value` usable as a hash key. `None` for values a hash cannot key on
/// (arrays, hashes, instances) — callers group those under `Null` rather than
/// failing, matching how `field_of` reports a missing field.
fn as_hash_key(v: &Value) -> Option<crate::interpreter::value::HashKey> {
    use crate::interpreter::value::HashKey;
    Some(match v {
        Value::String(s) => HashKey::String(s.clone()),
        Value::Symbol(s) => HashKey::Symbol(s.clone()),
        Value::Int(n) => HashKey::Int(*n),
        Value::Bool(b) => HashKey::Bool(*b),
        Value::Decimal(d) => HashKey::Decimal(d.clone()),
        Value::Null => HashKey::Null,
        Value::Float(f) => HashKey::from_float(*f)?,
        _ => return None,
    })
}

fn key_or_null(v: &Value) -> crate::interpreter::value::HashKey {
    as_hash_key(v).unwrap_or(crate::interpreter::value::HashKey::Null)
}

/// `sum` — what `+` from element to element gives: Ints stay an Int (and
/// overflow as `+` does), Decimals stay exact, a Float makes it a Float.
pub(crate) fn sum(items: &[Value], span: crate::span::Span) -> Result<Value, RuntimeError> {
    sum_values(items, span)
}

fn sum_values<T: std::borrow::Borrow<Value>>(
    items: impl IntoIterator<Item = T>,
    span: crate::span::Span,
) -> Result<Value, RuntimeError> {
    let mut total = Value::Int(0);
    for item in items {
        let value = item.borrow();
        if !matches!(value, Value::Int(_) | Value::Decimal(_) | Value::Float(_)) {
            return Err(RuntimeError::type_error("sum expects numeric array", span));
        }
        total = crate::interpreter::Interpreter::eval_add(&total, value, span)?;
    }
    Ok(total)
}

/// Sum numeric fields with the same precision and overflow checks as `sum`.
/// Missing and non-numeric fields are skipped.
pub(crate) fn sum_by(
    items: &[Value],
    field: &Value,
    span: crate::span::Span,
) -> Result<Value, RuntimeError> {
    let values = items
        .iter()
        .map(|item| field_of(item, field))
        .filter(|v| matches!(v, Value::Int(_) | Value::Float(_) | Value::Decimal(_)));
    sum_values(values, span)
}

/// `group_by(field)` — field value → array of the records carrying it,
/// preserving first-seen key order and within-group order.
pub(crate) fn group_by_field(items: &[Value], field: &Value) -> Value {
    let mut out = HashPairs::default();
    for item in items {
        let key = key_or_null(&field_of(item, field));
        match out.entry(key) {
            crate::interpreter::small_map::Entry::Occupied(mut e) => {
                if let Value::Array(a) = e.get_mut() {
                    a.borrow_mut().push(item.clone());
                }
            }
            crate::interpreter::small_map::Entry::Vacant(e) => {
                e.insert(Value::Array(Rc::new(RefCell::new(vec![item.clone()]))));
            }
        }
    }
    Value::Hash(Rc::new(RefCell::new(out)))
}

/// `index_by(field)` — field value → the record, for building lookup maps.
/// Last write wins on a duplicate key, as in Rails.
pub(crate) fn index_by(items: &[Value], field: &Value) -> Value {
    let mut out = HashPairs::default();
    for item in items {
        out.insert(key_or_null(&field_of(item, field)), item.clone());
    }
    Value::Hash(Rc::new(RefCell::new(out)))
}

/// `count_by(field)` — field value → how many records carry it.
pub(crate) fn count_by(items: &[Value], field: &Value) -> Value {
    let mut out = HashPairs::default();
    for item in items {
        let key = key_or_null(&field_of(item, field));
        match out.entry(key) {
            crate::interpreter::small_map::Entry::Occupied(mut e) => {
                if let Value::Int(n) = e.get_mut() {
                    *n += 1;
                }
            }
            crate::interpreter::small_map::Entry::Vacant(e) => {
                e.insert(Value::Int(1));
            }
        }
    }
    Value::Hash(Rc::new(RefCell::new(out)))
}

/// `tally()` — value → occurrence count, for a flat array.
pub(crate) fn tally(items: &[Value]) -> Value {
    let mut out = HashPairs::default();
    for item in items {
        let key = key_or_null(item);
        match out.entry(key) {
            crate::interpreter::small_map::Entry::Occupied(mut e) => {
                if let Value::Int(n) = e.get_mut() {
                    *n += 1;
                }
            }
            crate::interpreter::small_map::Entry::Vacant(e) => {
                e.insert(Value::Int(1));
            }
        }
    }
    Value::Hash(Rc::new(RefCell::new(out)))
}

/// `any?`, `all?`, `none?` or `one?` without a block: how many elements are
/// neither nil nor false.
pub(crate) fn truthy_elements(name: &str, values: impl Iterator<Item = Value>) -> Value {
    let mut truthy = values.map(|v| v.is_truthy());
    Value::Bool(match name {
        "any?" => truthy.any(|t| t),
        "all?" => truthy.all(|t| t),
        "none?" => !truthy.any(|t| t),
        _ => truthy.filter(|t| *t).take(2).count() == 1,
    })
}

/// Stable merge sort that tolerates a comparator which is not a total order.
///
/// `slice::sort_by` detects an inconsistent comparator and **panics**
/// ("user-provided comparison function does not correctly implement a total
/// order") since Rust 1.81. Two of Soli's comparators can be inconsistent
/// through no fault of the runtime:
///
/// * `sort(fn(a, b) ...)` runs user code, which may compare on mutable state,
///   raise (folded to `Equal`), or simply be wrong;
/// * the default ordering answers `Equal` for values of different types, which
///   is not transitive — in `[5, "a", 3]`, `5 ≈ "a"` and `"a" ≈ 3` but `5 > 3`.
///
/// Either way an ordinary `.sort()` on request data became a 500. A merge sort
/// makes no consistency assumption: a bad comparator yields an arbitrary but
/// well-defined order instead of a panic. It is stable, and O(n log n).
///
/// The merge runs over a vector of indices, not over the elements: merging
/// `Value`s directly cloned one into the scratch buffer and cloned it back at
/// every level (about 2·n·log n refcount bumps and drops). Indices are plain
/// `usize` copies; the elements are moved once, by swaps, when the final order
/// is known. Nothing here clones a `T`, so a comparator that panics leaves
/// `items` a permutation of its input (it is not touched until the end).
pub(crate) fn stable_sort_by<T, F>(items: &mut [T], mut compare: F)
where
    F: FnMut(&T, &T) -> std::cmp::Ordering,
{
    let len = items.len();
    if len < 2 {
        return;
    }
    let mut order = sorted_indices(len, |a, b| compare(&items[*a], &items[*b]));
    apply_permutation(items, &mut order);
}

fn sorted_indices(
    len: usize,
    mut compare: impl FnMut(&usize, &usize) -> std::cmp::Ordering,
) -> Vec<usize> {
    let mut order: Vec<usize> = (0..len).collect();
    let mut buffer = vec![0; len];
    merge_sort_range(&mut order, &mut buffer, 0, len, &mut compare);
    order
}

/// Read each hash field once. Keep the same merge order for mixed keys,
/// whose comparator can treat different types as equal.
pub(crate) fn sort_by_field(rows: &[Value], key: &HashKey) -> Vec<Value> {
    if rows.len() < 2 {
        return rows.to_vec();
    }
    let keys: Vec<_> = rows
        .iter()
        .map(|row| match row {
            Value::Hash(hash) => hash.borrow().get(key).cloned().unwrap_or(Value::Null),
            _ => Value::Null,
        })
        .collect();
    if keys
        .windows(2)
        .all(|pair| !compare_sort_values(&pair[0], &pair[1]).is_gt())
    {
        return rows.to_vec();
    }
    let order = sorted_indices(rows.len(), |a, b| compare_sort_values(&keys[*a], &keys[*b]));
    drop(keys);
    order.into_iter().map(|i| rows[i].clone()).collect()
}

/// Reorder `items` so that position `k` holds what was at `order[k]`, by swaps
/// along each cycle of the permutation. `order` is consumed (left as the
/// identity).
fn apply_permutation<T>(items: &mut [T], order: &mut [usize]) {
    for start in 0..order.len() {
        // Invariant: `items[current]` holds the element that was at `start`,
        // waiting for its slot at the end of the cycle.
        let mut current = start;
        loop {
            let source = order[current];
            order[current] = current;
            if source == start {
                break;
            }
            items.swap(current, source);
            current = source;
        }
    }
}

fn merge_sort_range<F>(
    items: &mut [usize],
    buffer: &mut [usize],
    start: usize,
    end: usize,
    compare: &mut F,
) where
    F: FnMut(&usize, &usize) -> std::cmp::Ordering,
{
    if end - start < 2 {
        return;
    }
    let mid = start + (end - start) / 2;
    merge_sort_range(items, buffer, start, mid, compare);
    merge_sort_range(items, buffer, mid, end, compare);

    // Already ordered across the seam: nothing to merge.
    if compare(&items[mid - 1], &items[mid]) != std::cmp::Ordering::Greater {
        return;
    }

    buffer[start..end].copy_from_slice(&items[start..end]);
    let (mut left, mut right, mut out) = (start, mid, start);
    while left < mid && right < end {
        // `Less` or `Equal` takes from the left half, which is what makes the
        // sort stable.
        if compare(&buffer[left], &buffer[right]) == std::cmp::Ordering::Greater {
            items[out] = buffer[right];
            right += 1;
        } else {
            items[out] = buffer[left];
            left += 1;
        }
        out += 1;
    }
    let tail = if left < mid { left..mid } else { right..end };
    items[out..end].copy_from_slice(&buffer[tail]);
}

/// Two numbers in a total order: as `partial_cmp`, with NaN after every
/// number and equal to itself (#627). With NaN `Equal` to everything the
/// order was not transitive, so a sort met by a NaN returned its input in
/// no particular order. `-0.0` and `0.0` stay equal, as before.
pub(crate) fn float_order(x: f64, y: f64) -> std::cmp::Ordering {
    x.partial_cmp(&y)
        .unwrap_or_else(|| x.is_nan().cmp(&y.is_nan()))
}

/// The pairs `<` orders beyond Int, Float and String, as it orders them: two
/// Decimals exactly, a Decimal and a number by value, two DateTimes by
/// instant. `None` for any other pair. `sort`, `sort_by`, `min` and `max`
/// answered `Equal` for these, so `[d2, d0, d1].sort` kept its input order
/// while `d0 < d1` was true (#636).
fn decimal_or_datetime_order(a: &Value, b: &Value) -> Option<std::cmp::Ordering> {
    use std::cmp::Ordering;
    match (a, b) {
        (Value::Decimal(x), Value::Decimal(y)) => Some(x.0.cmp(&y.0)),
        (Value::Decimal(x), Value::Int(y)) => Some(x.0.cmp(&(*y).into())),
        (Value::Int(x), Value::Decimal(y)) => Some(y.0.cmp(&(*x).into()).reverse()),
        (Value::Decimal(x), Value::Float(y)) => {
            Some(compare_decimal_float(x.0, *y).unwrap_or(Ordering::Less))
        }
        (Value::Float(x), Value::Decimal(y)) => Some(
            compare_decimal_float(y.0, *x)
                .unwrap_or(Ordering::Less)
                .reverse(),
        ),
        _ => match (a.datetime_ts(), b.datetime_ts()) {
            (Some(x), Some(y)) => Some(x.cmp(&y)),
            _ => None,
        },
    }
}

/// The default ordering of `Array#sort` without a comparator, shared by both
/// engines: Int, Float, Decimal and String compare among themselves (the
/// numbers by value, NaN last), DateTimes by instant, every other pair
/// compares `Equal`.
/// Two arrays in the order `element` gives their items: element by element,
/// then the shorter first — Ruby's `<=>` on arrays, and what a composite key
/// (`sort_by { |r| [r.page, r.y] }`, `[[2, 1], [1, 9]].sort`) needs.
fn array_order(
    a: &Rc<RefCell<Vec<Value>>>,
    b: &Rc<RefCell<Vec<Value>>>,
    element: fn(&Value, &Value) -> std::cmp::Ordering,
) -> std::cmp::Ordering {
    if Rc::ptr_eq(a, b) {
        return std::cmp::Ordering::Equal;
    }
    let (a, b) = (a.borrow(), b.borrow());
    for (x, y) in a.iter().zip(b.iter()) {
        let order = element(x, y);
        if order != std::cmp::Ordering::Equal {
            return order;
        }
    }
    a.len().cmp(&b.len())
}

pub(crate) fn default_sort_order(a: &Value, b: &Value) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    match (a, b) {
        (Value::Array(x), Value::Array(y)) => array_order(x, y, default_sort_order),
        (Value::Int(x), Value::Int(y)) => x.cmp(y),
        (Value::Float(x), Value::Float(y)) => float_order(*x, *y),
        (Value::String(x), Value::String(y)) | (Value::Symbol(x), Value::Symbol(y)) => x.cmp(y),
        (Value::Int(x), Value::Float(y)) => compare_int_float(*x, *y).unwrap_or(Ordering::Less),
        (Value::Float(x), Value::Int(y)) => compare_int_float(*y, *x)
            .unwrap_or(Ordering::Less)
            .reverse(),
        _ => decimal_or_datetime_order(a, b).unwrap_or(Ordering::Equal),
    }
}

/// `Array#min` (`want_max` false) or `#max`, shared by both engines: the
/// first element no other is strictly below (above), in the order `<` gives
/// numbers, Decimals, Strings and DateTimes. A pair `<` cannot compare (mixed
/// types, NaN) never displaces the candidate. Nil for an empty array.
pub(crate) fn min_or_max(items: &[Value], want_max: bool) -> Value {
    use std::cmp::Ordering;
    let Some(mut best) = items.first() else {
        return Value::Null;
    };
    for item in items.iter().skip(1) {
        let order = match (item, best) {
            (Value::Int(x), Value::Int(y)) => Some(x.cmp(y)),
            (Value::Float(x), Value::Float(y)) => x.partial_cmp(y),
            (Value::String(x), Value::String(y)) | (Value::Symbol(x), Value::Symbol(y)) => {
                Some(x.cmp(y))
            }
            (Value::Int(x), Value::Float(y)) => compare_int_float(*x, *y),
            (Value::Float(x), Value::Int(y)) => compare_int_float(*y, *x).map(Ordering::reverse),
            (Value::Float(x), _) | (_, Value::Float(x)) if x.is_nan() => None,
            (Value::Array(x), Value::Array(y)) => Some(array_order(x, y, default_sort_order)),
            _ => decimal_or_datetime_order(item, best),
        };
        let wanted = if want_max {
            Ordering::Greater
        } else {
            Ordering::Less
        };
        if order == Some(wanted) {
            best = item;
        }
    }
    best.clone()
}

/// Which homogeneous shape `sort_values_default` can hand to the standard
/// library: one where `default_sort_order` is a total order.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum DefaultSortPath {
    /// Every element is an Int.
    Ints,
    /// Every element is a Float and none is NaN.
    Floats,
    /// Every element is a String.
    Strings,
    /// Anything else: mixed types, NaN, hashes… — the tolerant merge sort.
    Tolerant,
}

pub(crate) fn default_sort_path(items: &[Value]) -> DefaultSortPath {
    match items.first() {
        Some(Value::Int(_)) if items.iter().all(|v| matches!(v, Value::Int(_))) => {
            DefaultSortPath::Ints
        }
        Some(Value::Float(_))
            if items
                .iter()
                .all(|v| matches!(v, Value::Float(f) if !f.is_nan())) =>
        {
            DefaultSortPath::Floats
        }
        Some(Value::String(_)) if items.iter().all(|v| matches!(v, Value::String(_))) => {
            DefaultSortPath::Strings
        }
        _ => DefaultSortPath::Tolerant,
    }
}

/// `Array#sort` without a comparator, in place.
///
/// On an all-Int, all-String or all-non-NaN-Float array the default ordering
/// is a total order, so the standard library's sorts cannot hit their
/// total-order panic and give exactly the merge sort's result (both are
/// stable; equal Ints are indistinguishable, so those take the unstable sort
/// over bare `i64`s). Everything else keeps the tolerant merge sort.
pub(crate) fn sort_values_default(items: &mut [Value]) {
    if items.len() < 2 {
        return;
    }
    match default_sort_path(items) {
        DefaultSortPath::Ints => {
            let mut ints: Vec<i64> = items
                .iter()
                .map(|v| match v {
                    Value::Int(n) => *n,
                    _ => unreachable!("default_sort_path checked every element"),
                })
                .collect();
            ints.sort_unstable();
            for (slot, n) in items.iter_mut().zip(ints) {
                *slot = Value::Int(n);
            }
        }
        DefaultSortPath::Floats => items.sort_by(|a, b| match (a, b) {
            // No NaN here, so `partial_cmp` always answers. Not `total_cmp`:
            // that puts -0.0 before 0.0, where the default order (and so the
            // merge sort) keeps them in input order as equals.
            (Value::Float(x), Value::Float(y)) => {
                x.partial_cmp(y).unwrap_or(std::cmp::Ordering::Equal)
            }
            _ => std::cmp::Ordering::Equal,
        }),
        DefaultSortPath::Strings => items.sort_by(|a, b| match (a, b) {
            (Value::String(x), Value::String(y)) => x.cmp(y),
            _ => std::cmp::Ordering::Equal,
        }),
        DefaultSortPath::Tolerant => stable_sort_by(items, default_sort_order),
    }
}

/// Order two field values the way `sort_by` does. Canonical copy — both
/// engines' `compare_sort_values` delegate here so the three families
/// (`sort_by`, `max_by`, `min_by`) can never drift apart.
pub(crate) fn compare_sort_values(a: &Value, b: &Value) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    match (a, b) {
        // Null sorts before everything. It used to fall through to `Equal`,
        // which left rows with a missing field wherever the sort happened to
        // put them — a different order for the same data. Sorting a column
        // that is absent on some rows is normal for schemaless documents, so
        // this needs an answer rather than a coin flip.
        (Value::Null, Value::Null) => Ordering::Equal,
        (Value::Null, _) => Ordering::Less,
        (_, Value::Null) => Ordering::Greater,
        (Value::Int(a), Value::Int(b)) => a.cmp(b),
        (Value::Float(a), Value::Float(b)) => float_order(*a, *b),
        (Value::String(a), Value::String(b)) => a.cmp(b),
        (Value::Bool(a), Value::Bool(b)) => a.cmp(b),
        (Value::Int(a), Value::Float(b)) => compare_int_float(*a, *b).unwrap_or(Ordering::Less),
        (Value::Float(a), Value::Int(b)) => compare_int_float(*b, *a)
            .unwrap_or(Ordering::Less)
            .reverse(),
        // Arrays used to fall through to `Equal`, so a composite key —
        // `sort_by { |r| [r.page, r.y] }` — silently kept the input order.
        (Value::Array(a), Value::Array(b)) => array_order(a, b, compare_sort_values),
        _ => decimal_or_datetime_order(a, b).unwrap_or(Ordering::Equal),
    }
}

/// ActiveRecord-style `order` over a materialized array.
///
/// `has_many`/`has_one` accessors hand back a plain array, and a controller
/// written with Rails habits chains `org.contacts.order("name").all()` onto it.
/// Both engines call this so the ordering cannot differ between them — the
/// tree-walker had its own copy of the field lookup and the comparator, and
/// the VM had neither, so the chain worked under `soli test` and raised
/// "Cannot access property 'order' on Array" in production.
///
/// `order(field[, direction])` or `order({field: direction, …})` over a
/// materialized array, for both engines: the hash form sorts by its first
/// field and breaks ties with the next ones, as it does on a query. No
/// argument hands the array back as it is.
pub(crate) fn order_array(items: &[Value], arguments: &[Value]) -> Result<Vec<Value>, String> {
    let criteria: Vec<(Value, bool)> = match arguments {
        [] => return Ok(items.to_vec()),
        [Value::Hash(pairs)] => pairs
            .borrow()
            .iter()
            .map(|(field, direction)| {
                let field = match field {
                    crate::interpreter::value::HashKey::String(name)
                    | crate::interpreter::value::HashKey::Symbol(name) => {
                        Value::String(name.clone())
                    }
                    _ => return Err("order() expects field names as hash keys".to_string()),
                };
                Ok((field, order_is_ascending(Some(direction))))
            })
            .collect::<Result<_, String>>()?,
        [Value::String(field) | Value::Symbol(field), ..] => vec![(
            Value::String(field.clone()),
            order_is_ascending(arguments.get(1)),
        )],
        _ => return Err("order() expects a string field name or a hash".to_string()),
    };
    let mut sorted = items.to_vec();
    // Not std's sort, for the reason `order_by` gives.
    stable_sort_by(&mut sorted, |a, b| {
        for (key, ascending) in &criteria {
            let ord = compare_sort_values(&field_of(a, key), &field_of(b, key));
            let ord = if *ascending { ord } else { ord.reverse() };
            if ord != std::cmp::Ordering::Equal {
                return ord;
            }
        }
        std::cmp::Ordering::Equal
    });
    Ok(sorted)
}

/// Read the optional direction argument of `order(field, dir)`.
/// Anything that is not "desc"/"descending" means ascending.
pub(crate) fn order_is_ascending(direction: Option<&Value>) -> bool {
    match direction {
        Some(Value::String(d) | Value::Symbol(d)) => {
            let d = d.to_lowercase();
            !(d == "desc" || d == "descending")
        }
        _ => true,
    }
}

/// Reject a closure passed where a field name belongs.
///
/// Taking the field as *data* is the whole reason this family is fast, but a
/// closure would read no field at all and quietly produce an empty or zero
/// result — a wrong answer with no error. So name the mistake and point at the
/// block-taking method that does what the caller meant.
pub(crate) fn check_field_arg(method: &str, field: &Value) -> Result<(), String> {
    match field {
        Value::String(_) | Value::Int(_) => Ok(()),
        Value::Function(_) | Value::NativeFunction(_) | Value::VmClosure(_) => {
            let alternative = match method {
                "filter_by" | "find_by" => "filter(fn(x) ...)",
                "max_by" => "sort_by(fn(x) ...).last()",
                "min_by" => "sort_by(fn(x) ...).first()",
                "uniq_by" => "map(fn(x) ...).uniq()",
                _ => "map(fn(x) ...)",
            };
            Err(format!(
                "`{method}` takes a field name as a string, not a function — \
                 keeping the field as data is what lets it run entirely in Rust. \
                 Use `{alternative}` if you need a block."
            ))
        }
        other => Err(format!(
            "`{method}` expects a field name as a string, got {}",
            other.type_name()
        )),
    }
}

/// `filter_by(field, value)` — every record whose `field` equals `value`,
/// using the same equality as `==`.
pub(crate) fn filter_by(items: &[Value], field: &Value, wanted: &Value) -> Vec<Value> {
    items
        .iter()
        .filter(|item| &field_of(item, field) == wanted)
        .cloned()
        .collect()
}

/// `find_by(field, value)` — the first matching record, or `null`.
/// Same name and meaning as `Model.find_by`, so the in-memory and database
/// forms read identically.
pub(crate) fn find_by(items: &[Value], field: &Value, wanted: &Value) -> Value {
    items
        .iter()
        .find(|item| &field_of(item, field) == wanted)
        .cloned()
        .unwrap_or(Value::Null)
}

/// `uniq_by(field)` — one record per distinct field value, keeping the first
/// seen (as Ruby's `uniq_by` does) and preserving input order.
pub(crate) fn uniq_by(items: &[Value], field: &Value) -> Vec<Value> {
    let mut seen: HashSet<crate::interpreter::value::HashKey> = HashSet::with_capacity(items.len());
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        if seen.insert(key_or_null(&field_of(item, field))) {
            out.push(item.clone());
        }
    }
    out
}

/// `max_by(field)` / `min_by(field)` — the *record* holding the extreme value,
/// not the value itself, matching Ruby. Records missing the field are skipped
/// rather than comparing as null, so a partially-populated collection still
/// gives a useful answer; `null` when nothing has the field. Ties keep the
/// first seen.
fn extreme_by(items: &[Value], field: &Value, want: std::cmp::Ordering) -> Value {
    let mut best: Option<(Value, Value)> = None;
    for item in items {
        let key = field_of(item, field);
        if matches!(key, Value::Null) {
            continue;
        }
        match &best {
            Some((best_key, _)) if compare_sort_values(&key, best_key) != want => {}
            _ => best = Some((key, item.clone())),
        }
    }
    best.map(|(_, item)| item).unwrap_or(Value::Null)
}

pub(crate) fn max_by(items: &[Value], field: &Value) -> Value {
    extreme_by(items, field, std::cmp::Ordering::Greater)
}

pub(crate) fn min_by(items: &[Value], field: &Value) -> Value {
    extreme_by(items, field, std::cmp::Ordering::Less)
}

/// Mean of the numeric values in `keys`. Always a `Float` — an average is a
/// ratio, and integer division here would silently report `avg([2, 3]) == 2`.
/// `null` for "nothing to average", rather than `0`, which would be
/// indistinguishable from a real zero mean.
///
/// Takes anything that borrows a `Value` so `avg` can walk the array by
/// reference while `avg_by` feeds it the owned values `field_of` produces.
/// Cloning each element instead cost ~3.5 ns apiece — measurable next to
/// `sum`'s 0.4 ns, which reads through references for exactly this reason.
fn mean_of<V: std::borrow::Borrow<Value>>(values: impl Iterator<Item = V>) -> Value {
    use num_bigint::BigInt;
    // Keep each radix exact until after cancellation and division. Every
    // finite Float is an integer multiple of 2^-1074.
    let mut exceptional = 0.0_f64;
    let mut ints = 0_i128;
    let mut decimals = BigInt::default();
    let mut scale = 0;
    let mut floats = BigInt::default();
    let mut count = 0_u64;
    for value in values {
        match value.borrow() {
            Value::Int(n) => ints += i128::from(*n),
            Value::Float(f) if !f.is_finite() => exceptional += f,
            Value::Float(f) => {
                let (sig, shift) = crate::interpreter::executor::operators::finite_float_parts(*f);
                floats += BigInt::from(sig) << (shift + 1074) as usize;
            }
            Value::Decimal(d) => {
                let places = d.0.scale();
                if places > scale {
                    decimals *= 10_i128.pow(places - scale);
                    scale = places;
                }
                decimals += BigInt::from(d.0.mantissa()) * 10_i128.pow(scale - places);
            }
            _ => continue,
        }
        count += 1;
    }
    if count == 0 {
        return Value::Null;
    }
    let factor = 10_i128.pow(scale);
    if !exceptional.is_finite() {
        return Value::Float(exceptional);
    }
    if floats == BigInt::default()
        && decimals == BigInt::default()
        && ints.unsigned_abs() <= 1 << 53
        && count <= 1 << 53
    {
        return Value::Float(ints as f64 / count as f64);
    }
    let numerator = ((decimals + BigInt::from(ints) * factor) << 1074_usize) + floats * factor;
    let denominator = num_bigint::BigUint::from(factor as u128) * count;
    Value::Float(round_mean(numerator, denominator))
}

/// Round a rational number of 2^-1074 units to nearest, ties to even.
/// Scale the divisor until the quotient fits the 53-bit significand.
fn round_mean(total: num_bigint::BigInt, mut divisor: num_bigint::BigUint) -> f64 {
    use rust_decimal::prelude::ToPrimitive;
    let n = total.magnitude();
    let mut exponent = n.bits().saturating_sub(divisor.bits());
    if n < &(&divisor << exponent as usize) {
        exponent = exponent.saturating_sub(1);
    }
    let shift = exponent.saturating_sub(52);
    divisor <<= shift as usize;
    let Some(mut sig) = (n / &divisor).to_u64() else {
        unreachable!("quotient fits 53 bits")
    };
    let twice_remainder = (n % &divisor) << 1_usize;
    if twice_remainder > divisor || (twice_remainder == divisor && sig & 1 == 1) {
        sig += 1;
    }
    // Addition folds the implicit leading bit (and any carry) into the
    // biased exponent. Subnormals have shift zero and no implicit bit.
    let sign = u64::from(total.sign() == num_bigint::Sign::Minus) << 63;
    f64::from_bits(sign | ((shift << 52) + sig))
}

/// `avg()` — mean of a flat numeric array.
pub(crate) fn avg(items: &[Value]) -> Value {
    mean_of(items.iter())
}

/// `avg_by(field)` — mean of one field across records.
pub(crate) fn avg_by(items: &[Value], field: &Value) -> Value {
    mean_of(items.iter().map(|item| field_of(item, field)))
}

#[cfg(test)]
mod aggregate_selector_tests {
    use super::*;

    fn rec(pairs: &[(&str, Value)]) -> Value {
        let mut h = HashPairs::default();
        for (k, v) in pairs {
            h.insert(
                crate::interpreter::value::HashKey::String(SoliStr::from(*k)),
                v.clone(),
            );
        }
        Value::Hash(Rc::new(RefCell::new(h)))
    }

    fn people() -> Vec<Value> {
        vec![
            rec(&[
                ("name", Value::String("ana".into())),
                ("age", Value::Int(30)),
            ]),
            rec(&[
                ("name", Value::String("bo".into())),
                ("age", Value::Int(25)),
            ]),
            rec(&[
                ("name", Value::String("cy".into())),
                ("age", Value::Int(30)),
            ]),
        ]
    }

    fn name_of(v: &Value) -> String {
        match field_of(v, &Value::String("name".into())) {
            Value::String(s) => s.to_string(),
            _ => "<none>".into(),
        }
    }

    #[test]
    fn filter_by_matches_across_numeric_types() {
        let field = Value::String("age".into());
        // Int/Float compare equal, as `==` does — so `30` finds `30.0` rows.
        let hits = filter_by(&people(), &field, &Value::Float(30.0));
        assert_eq!(hits.len(), 2);
        assert_eq!(name_of(&hits[0]), "ana");
    }

    #[test]
    fn find_by_returns_first_match_then_null() {
        let field = Value::String("age".into());
        let found = find_by(&people(), &field, &Value::Int(30));
        assert_eq!(name_of(&found), "ana", "first match, not last");
        assert!(matches!(
            find_by(&people(), &field, &Value::Int(99)),
            Value::Null
        ));
    }

    #[test]
    fn uniq_by_keeps_the_first_of_each_group_in_order() {
        let kept = uniq_by(&people(), &Value::String("age".into()));
        let names: Vec<String> = kept.iter().map(name_of).collect();
        assert_eq!(names, vec!["ana", "bo"], "cy duplicates ana's age of 30");
    }

    #[test]
    fn max_and_min_by_return_the_record_and_break_ties_by_first_seen() {
        let field = Value::String("age".into());
        assert_eq!(name_of(&max_by(&people(), &field)), "ana");
        assert_eq!(name_of(&min_by(&people(), &field)), "bo");
    }

    #[test]
    fn extremes_skip_records_missing_the_field() {
        let mut rows = people();
        rows.insert(0, rec(&[("name", Value::String("ghost".into()))]));
        let field = Value::String("age".into());
        // A row with no age must not win min_by by comparing as null.
        assert_eq!(name_of(&min_by(&rows, &field)), "bo");
        assert_eq!(name_of(&max_by(&rows, &field)), "ana");
    }

    #[test]
    fn extremes_are_null_when_nothing_carries_the_field() {
        let rows = vec![rec(&[("name", Value::String("ghost".into()))])];
        let field = Value::String("age".into());
        assert!(matches!(max_by(&rows, &field), Value::Null));
        assert!(matches!(min_by(&[], &field), Value::Null));
    }

    #[test]
    fn avg_is_a_ratio_not_an_integer_division() {
        // The whole reason avg returns Float: `[2, 3]` averages to 2.5, and
        // integer division would report 2.
        assert_eq!(avg(&[Value::Int(2), Value::Int(3)]), Value::Float(2.5));
        assert_eq!(
            avg_by(&people(), &Value::String("age".into())),
            Value::Float(85.0 / 3.0)
        );
    }

    #[test]
    fn avg_rounds_subnormal_ties_to_even_and_handles_extremes() {
        let zero = Value::Float(0.0);
        for (bits, expected) in [(1, 0), (3, 2), (5, 2), (7, 4)] {
            let Value::Float(mean) = avg(&[Value::Float(f64::from_bits(bits)), zero.clone()])
            else {
                panic!("expected a Float")
            };
            assert_eq!(mean.to_bits(), expected);
        }
        let max = Value::Float(f64::MAX);
        assert_eq!(avg(&[max.clone(), max.clone()]), max);
        assert_eq!(
            avg(&[max, Value::Float(-f64::MAX), Value::Int(3)]),
            Value::Float(1.0)
        );
    }

    #[test]
    fn avg_of_nothing_is_null_not_zero() {
        // A real mean of zero must stay distinguishable from "no data".
        assert!(matches!(avg(&[]), Value::Null));
        assert!(matches!(
            avg_by(&people(), &Value::String("missing".into())),
            Value::Null
        ));
        assert_eq!(avg(&[Value::Int(0)]), Value::Float(0.0));
    }

    #[test]
    fn a_closure_where_a_field_belongs_is_rejected_with_advice() {
        let closure = Value::NativeFunction(crate::interpreter::value::NativeFunction::new(
            "f",
            Some(1),
            |_args: &[Value]| Ok(Value::Null),
        ));
        let err = check_field_arg("max_by", &closure).expect_err("must not silently return null");
        assert!(err.contains("sort_by"), "should name the block alternative");
        assert!(check_field_arg("max_by", &Value::String("age".into())).is_ok());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    fn arr(v: Vec<Value>) -> Value {
        Value::Array(Rc::new(RefCell::new(v)))
    }

    #[test]
    fn cached_field_sort_preserves_the_original_comparison_order() {
        let field = HashKey::String("rank".into());
        let keys = [
            Value::Int(2),
            Value::Null,
            Value::Float(f64::NAN),
            Value::Int(1),
            Value::String("a".into()),
            Value::Int(1),
        ];
        let rows: Vec<_> = keys
            .iter()
            .cycle()
            .take(80)
            .enumerate()
            .map(|(i, value)| {
                let mut row = HashPairs::default();
                if !matches!(value, Value::Null) {
                    row.insert(field.clone(), value.clone());
                }
                row.insert(HashKey::String("id".into()), Value::Int(i as i64));
                Value::Hash(Rc::new(RefCell::new(row)))
            })
            .collect();
        let rank = |row: &Value| field_of(row, &Value::String("rank".into()));
        for len in 0..=rows.len() {
            let mut expected = rows[..len].to_vec();
            stable_sort_by(&mut expected, |a, b| {
                compare_sort_values(&rank(a), &rank(b))
            });
            let actual = sort_by_field(&rows[..len], &field);
            for (a, b) in actual.iter().zip(&expected) {
                let (Value::Hash(a), Value::Hash(b)) = (a, b) else {
                    panic!("expected hashes")
                };
                assert!(Rc::ptr_eq(a, b));
            }
            assert_eq!(actual.len(), expected.len());
        }
    }

    #[test]
    fn flatten_is_recursive_by_default() {
        // [[1, [2]], 3] -> [1, 2, 3] (this is where the VM previously diverged,
        // producing the shallow [1, [2], 3]).
        let input = vec![
            arr(vec![Value::Int(1), arr(vec![Value::Int(2)])]),
            Value::Int(3),
        ];
        assert_eq!(
            flatten_values(&input, None),
            vec![Value::Int(1), Value::Int(2), Value::Int(3)]
        );
    }

    #[test]
    fn flatten_respects_max_depth() {
        // depth 1: [[1, [2]]] -> [1, [2]]
        let input = vec![arr(vec![Value::Int(1), arr(vec![Value::Int(2)])])];
        assert_eq!(
            flatten_values(&input, Some(1)),
            vec![Value::Int(1), arr(vec![Value::Int(2)])]
        );
    }

    #[test]
    fn uniq_records_normalize_numbers_ignore_order_and_keep_the_first_record() {
        let first = rec(&[("a", Value::Int(1)), ("b", Value::Float(-0.0))]);
        let equal = rec(&[("b", Value::Int(0)), ("a", Value::Float(1.0))]);
        let other = rec(&[("a", Value::Int(1)), ("b", Value::Null)]);
        let mut repeated = vec![first.clone(); 16];
        repeated.push(equal.clone());
        assert_eq!(uniq_values(&repeated), vec![first.clone()]);
        repeated.push(other.clone());
        assert_eq!(uniq_values(&repeated), vec![first.clone(), other.clone()]);
        let mut rows = vec![first.clone(), other.clone()];
        rows.extend(vec![equal; 32]);
        let result = uniq_values(&rows);
        assert_eq!(result, vec![first.clone(), other]);
        assert!(
            matches!((&first, &result[0]), (Value::Hash(a), Value::Hash(b)) if Rc::ptr_eq(a,b))
        );
    }

    #[test]
    fn uniq_records_fall_back_for_nested_and_non_reflexive_fields() {
        let mut rows = vec![rec(&[("x", key("flat"))]); 20];
        rows.extend(vec![rec(&[("x", arr(vec![Value::Int(1)]))]); 2]);
        rows.extend(vec![rec(&[("x", Value::Float(f64::NAN))]); 2]);
        assert_eq!(uniq_values(&rows).len(), 4);
    }

    #[test]
    fn uniq_preserves_first_occurrence() {
        let input = vec![
            Value::Int(1),
            Value::Int(2),
            Value::Int(1),
            Value::Int(3),
            Value::Int(2),
        ];
        assert_eq!(
            uniq_values(&input),
            vec![Value::Int(1), Value::Int(2), Value::Int(3)]
        );
    }

    // --- field-keyed aggregates ------------------------------------------

    fn rec(pairs: &[(&str, Value)]) -> Value {
        let mut h = crate::interpreter::value::HashPairs::default();
        for (k, v) in pairs {
            h.insert(
                crate::interpreter::value::HashKey::String((*k).into()),
                v.clone(),
            );
        }
        Value::Hash(Rc::new(RefCell::new(h)))
    }
    fn key(s: &str) -> Value {
        Value::String(s.into())
    }

    /// Integers must stay integral — money is routinely held as cents, and a
    /// silent promotion to `Float` would introduce rounding into totals.
    #[test]
    fn sum_by_keeps_integers_integral() -> Result<(), RuntimeError> {
        let rows = vec![
            rec(&[("n", Value::Int(1250))]),
            rec(&[("n", Value::Int(900))]),
        ];
        assert_eq!(
            sum_by(&rows, &key("n"), Default::default())?,
            Value::Int(2150)
        );
        Ok(())
    }

    #[test]
    fn sum_by_promotes_once_a_float_appears() -> Result<(), RuntimeError> {
        let rows = vec![
            rec(&[("n", Value::Float(1.5))]),
            rec(&[("n", Value::Int(2))]),
        ];
        assert_eq!(
            sum_by(&rows, &key("n"), Default::default())?,
            Value::Float(3.5)
        );
        Ok(())
    }

    /// A missing or non-numeric field is skipped, matching `pluck`'s tolerance,
    /// rather than raising — totalling a sparse column is a normal thing to do.
    #[test]
    fn sum_by_skips_missing_and_non_numeric() -> Result<(), RuntimeError> {
        let rows = vec![
            rec(&[("n", Value::Int(5))]),
            rec(&[("other", Value::Int(99))]),
            rec(&[("n", Value::String("x".into()))]),
        ];
        assert_eq!(sum_by(&rows, &key("n"), Default::default())?, Value::Int(5));
        assert_eq!(sum_by(&[], &key("n"), Default::default())?, Value::Int(0));
        Ok(())
    }

    #[test]
    fn group_by_preserves_key_and_member_order() {
        let rows = vec![
            rec(&[("t", key("b")), ("i", Value::Int(1))]),
            rec(&[("t", key("a")), ("i", Value::Int(2))]),
            rec(&[("t", key("b")), ("i", Value::Int(3))]),
        ];
        let Value::Hash(h) = group_by_field(&rows, &key("t")) else {
            panic!("expected a hash")
        };
        let h = h.borrow();
        let keys: Vec<_> = h.keys().cloned().collect();
        assert_eq!(
            keys,
            vec![
                crate::interpreter::value::HashKey::String("b".into()),
                crate::interpreter::value::HashKey::String("a".into())
            ],
            "keys follow first appearance"
        );
        let Some(Value::Array(bs)) = h.get(&crate::interpreter::value::HashKey::String("b".into()))
        else {
            panic!("missing group")
        };
        assert_eq!(bs.borrow().len(), 2);
    }

    /// Rails semantics: a duplicate key keeps the *last* record.
    #[test]
    fn index_by_last_write_wins() {
        let rows = vec![
            rec(&[("id", Value::Int(1)), ("v", key("first"))]),
            rec(&[("id", Value::Int(1)), ("v", key("second"))]),
        ];
        let Value::Hash(h) = index_by(&rows, &key("id")) else {
            panic!("expected a hash")
        };
        let h = h.borrow();
        assert_eq!(h.len(), 1);
        let Some(Value::Hash(row)) = h.get(&crate::interpreter::value::HashKey::Int(1)) else {
            panic!("missing row")
        };
        assert_eq!(
            row.borrow()
                .get(&crate::interpreter::value::HashKey::String("v".into())),
            Some(&key("second"))
        );
    }

    #[test]
    fn count_by_and_tally_agree() {
        let rows = vec![
            rec(&[("s", key("open"))]),
            rec(&[("s", key("shut"))]),
            rec(&[("s", key("open"))]),
        ];
        let Value::Hash(c) = count_by(&rows, &key("s")) else {
            panic!()
        };
        assert_eq!(
            c.borrow()
                .get(&crate::interpreter::value::HashKey::String("open".into())),
            Some(&Value::Int(2))
        );
        let Value::Hash(t) = tally(&[Value::Int(1), Value::Int(2), Value::Int(2)]) else {
            panic!()
        };
        assert_eq!(
            t.borrow().get(&crate::interpreter::value::HashKey::Int(2)),
            Some(&Value::Int(2))
        );
    }

    /// A record missing the field groups under `null` rather than vanishing, so
    /// counts still add up to the input length.
    #[test]
    fn missing_field_groups_under_null() {
        let rows = vec![rec(&[("t", key("a"))]), rec(&[("other", key("z"))])];
        let Value::Hash(h) = count_by(&rows, &key("t")) else {
            panic!()
        };
        let h = h.borrow();
        assert_eq!(
            h.get(&crate::interpreter::value::HashKey::Null),
            Some(&Value::Int(1))
        );
        let total: i64 = h
            .values()
            .map(|v| if let Value::Int(n) = v { *n } else { 0 })
            .sum();
        assert_eq!(total, 2, "every record is counted somewhere");
    }

    #[test]
    fn compact_drops_nulls() {
        let input = vec![Value::Int(1), Value::Null, Value::Int(2), Value::Null];
        assert_eq!(compact_values(&input), vec![Value::Int(1), Value::Int(2)]);
    }

    // --- equality edge cases the hash-set dedup must reproduce exactly -------
    //
    // These are the cases where swapping a linear `contains` scan for a hash
    // set silently changes behaviour. Each one failed at least one candidate
    // key design while this was written.

    /// `Value`'s `PartialEq` has cross-type numeric arms: `1 == 1.0`. So the
    /// two must share a key, or `uniq` keeps both.
    #[test]
    fn uniq_treats_int_and_equal_float_as_one() {
        let input = vec![Value::Int(1), Value::Float(1.0), Value::Int(1)];
        assert_eq!(uniq_values(&input), vec![Value::Int(1)]);
        // ...and the reverse order keeps the float, since first occurrence wins.
        let input = vec![Value::Float(2.0), Value::Int(2)];
        assert_eq!(uniq_values(&input), vec![Value::Float(2.0)]);
    }

    /// `-0.0 == 0.0` is true, but their bit patterns differ — so a bitwise key
    /// would wrongly keep both.
    #[test]
    fn uniq_collapses_negative_zero() {
        let input = vec![Value::Float(0.0), Value::Float(-0.0), Value::Int(0)];
        assert_eq!(uniq_values(&input), vec![Value::Float(0.0)]);
    }

    /// `NaN != NaN`, so no NaN is ever a duplicate — not even of itself.
    #[test]
    fn uniq_keeps_every_nan() {
        let input = vec![Value::Float(f64::NAN), Value::Float(f64::NAN)];
        assert_eq!(uniq_values(&input).len(), 2);
    }

    /// Non-integral floats still dedup normally.
    #[test]
    fn uniq_dedups_fractional_floats() {
        let input = vec![Value::Float(1.5), Value::Float(1.5), Value::Float(2.5)];
        assert_eq!(
            uniq_values(&input),
            vec![Value::Float(1.5), Value::Float(2.5)]
        );
    }

    /// Arrays compare structurally and cannot be hashed — they must still
    /// dedup, via the linear fallback.
    #[test]
    fn uniq_dedups_structurally_equal_arrays() {
        let input = vec![
            arr(vec![Value::Int(1), Value::Int(2)]),
            arr(vec![Value::Int(1), Value::Int(2)]),
            arr(vec![Value::Int(3)]),
        ];
        let out = uniq_values(&input);
        assert_eq!(out.len(), 2, "structurally equal arrays are duplicates");
    }

    /// A hashable value must never be confused with an unhashable one — the
    /// two live in different buckets, and `PartialEq` says they are unequal.
    #[test]
    fn uniq_keeps_scalar_and_array_apart() {
        let input = vec![Value::Int(1), arr(vec![Value::Int(1)])];
        assert_eq!(uniq_values(&input).len(), 2);
    }

    #[test]
    fn union_is_ordered_and_deduped() {
        let a = vec![Value::Int(1), Value::Int(2), Value::Int(2)];
        let b = vec![Value::Int(2), Value::Int(3)];
        assert_eq!(
            union_values(&a, &b),
            vec![Value::Int(1), Value::Int(2), Value::Int(3)]
        );
    }

    #[test]
    fn intersection_keeps_left_order_and_dedups() {
        let a = vec![Value::Int(3), Value::Int(1), Value::Int(3), Value::Int(9)];
        let b = vec![Value::Int(1), Value::Int(3)];
        assert_eq!(
            intersection_values(&a, &b),
            vec![Value::Int(3), Value::Int(1)]
        );
    }

    #[test]
    fn difference_removes_all_of_b_and_dedups() {
        let a = vec![Value::Int(1), Value::Int(2), Value::Int(2), Value::Int(3)];
        let b = vec![Value::Int(2)];
        assert_eq!(
            difference_values(&a, &b),
            vec![Value::Int(1), Value::Int(3)]
        );
    }

    /// Set ops honour the same cross-type numeric equality as `uniq`.
    #[test]
    fn set_ops_match_int_against_float() {
        let a = vec![Value::Int(1), Value::Int(2)];
        let b = vec![Value::Float(1.0)];
        assert_eq!(intersection_values(&a, &b), vec![Value::Int(1)]);
        assert_eq!(difference_values(&a, &b), vec![Value::Int(2)]);
    }
}

#[cfg(test)]
mod tolerant_sort_tests {
    use super::*;
    use std::cmp::Ordering;

    #[test]
    fn it_sorts_like_the_standard_library() {
        let mut items = vec![5, 3, 9, 1, 7, 3];
        stable_sort_by(&mut items, |a, b| a.cmp(b));
        assert_eq!(items, vec![1, 3, 3, 5, 7, 9]);
    }

    #[test]
    fn it_is_stable() {
        // Equal keys must keep their input order.
        let mut items = vec![(1, 'a'), (0, 'b'), (1, 'c'), (0, 'd')];
        stable_sort_by(&mut items, |a, b| a.0.cmp(&b.0));
        assert_eq!(items, vec![(0, 'b'), (0, 'd'), (1, 'a'), (1, 'c')]);
    }

    #[test]
    fn empty_and_single_element_inputs_are_fine() {
        let mut empty: Vec<i32> = vec![];
        stable_sort_by(&mut empty, |a, b| a.cmp(b));
        assert!(empty.is_empty());

        let mut one = vec![42];
        stable_sort_by(&mut one, |a, b| a.cmp(b));
        assert_eq!(one, vec![42]);
    }

    /// The whole point: `slice::sort_by` panics on a comparator like this since
    /// Rust 1.81, which turned an ordinary `.sort()` on mixed-type request data
    /// into a 500.
    #[test]
    fn an_inconsistent_comparator_does_not_panic() {
        // Non-transitive by construction, the way Soli's cross-type `Equal` is:
        // everything compares Equal to 0, but non-zero values compare normally.
        let mut items: Vec<i32> = (0..200).map(|i| if i % 3 == 0 { 0 } else { i }).collect();
        stable_sort_by(&mut items, |a, b| {
            if *a == 0 || *b == 0 {
                Ordering::Equal
            } else {
                a.cmp(b)
            }
        });
        assert_eq!(items.len(), 200, "no elements may be lost");
    }

    /// A comparator that answers at random must still terminate and preserve
    /// the multiset of elements.
    #[test]
    fn a_random_comparator_keeps_every_element() {
        let mut counter = 0u32;
        let mut items: Vec<i32> = (0..500).collect();
        stable_sort_by(&mut items, |_, _| {
            counter = counter.wrapping_mul(1103515245).wrapping_add(12345);
            match counter % 3 {
                0 => Ordering::Less,
                1 => Ordering::Equal,
                _ => Ordering::Greater,
            }
        });
        items.sort();
        assert_eq!(items, (0..500).collect::<Vec<i32>>());
    }

    /// The merge runs over indices and moves the elements once: no `Clone`
    /// bound, so a type that cannot be cloned sorts too. This pins the
    /// "no clone + drop per merge level" property at compile time.
    #[test]
    fn it_moves_elements_without_cloning_them() {
        struct NoClone(i32, char);
        let mut items: Vec<NoClone> = [(3, 'a'), (1, 'b'), (3, 'c'), (2, 'd'), (1, 'e')]
            .into_iter()
            .map(|(k, tag)| NoClone(k, tag))
            .collect();
        stable_sort_by(&mut items, |a, b| a.0.cmp(&b.0));
        let tags: String = items.iter().map(|item| item.1).collect();
        assert_eq!(tags, "bedac");
    }

    /// Against the standard library's stable sort on pseudo-random inputs of
    /// many lengths (odd, even, already sorted, reversed, all equal): the
    /// index merge plus the cycle permutation must give the same order.
    #[test]
    fn it_matches_the_standard_stable_sort() {
        let mut seed = 0x2545_f491_u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for len in [2usize, 3, 4, 5, 7, 8, 16, 31, 64, 100, 257, 1000] {
            for shape in 0..4 {
                let input: Vec<(u64, usize)> = (0..len)
                    .map(|i| {
                        let key = match shape {
                            0 => next() % 10,
                            1 => i as u64,
                            2 => (len - i) as u64,
                            _ => 7,
                        };
                        (key, i)
                    })
                    .collect();
                let mut ours = input.clone();
                stable_sort_by(&mut ours, |a, b| a.0.cmp(&b.0));
                let mut std_sorted = input;
                std_sorted.sort_by_key(|a| a.0);
                assert_eq!(ours, std_sorted, "len {len}, shape {shape}");
            }
        }
    }

    #[test]
    fn apply_permutation_follows_every_cycle() {
        let mut items = vec!['a', 'b', 'c', 'd', 'e', 'f'];
        // Two cycles (0 1 2) and (3 4) plus a fixed point 5.
        let mut order = vec![1, 2, 0, 4, 3, 5];
        apply_permutation(&mut items, &mut order);
        assert_eq!(items, vec!['b', 'c', 'a', 'e', 'd', 'f']);
        assert_eq!(order, vec![0, 1, 2, 3, 4, 5]);
    }

    fn ints(values: &[i64]) -> Vec<Value> {
        values.iter().map(|n| Value::Int(*n)).collect()
    }

    fn floats(values: &[f64]) -> Vec<Value> {
        values.iter().map(|n| Value::Float(*n)).collect()
    }

    fn strings(values: &[&str]) -> Vec<Value> {
        values.iter().map(|s| Value::String((*s).into())).collect()
    }

    /// The fast path is taken exactly where the default order is total.
    #[test]
    fn default_sort_path_picks_the_std_sort_only_for_total_orders() {
        assert_eq!(default_sort_path(&ints(&[3, 1, 2])), DefaultSortPath::Ints);
        assert_eq!(
            default_sort_path(&floats(&[0.5, -0.0, 0.0])),
            DefaultSortPath::Floats
        );
        assert_eq!(
            default_sort_path(&strings(&["b", "a"])),
            DefaultSortPath::Strings
        );
        assert_eq!(
            default_sort_path(&floats(&[1.0, f64::NAN, 0.5])),
            DefaultSortPath::Tolerant
        );
        // The specialised sort paths require homogeneous arrays.
        assert_eq!(
            default_sort_path(&[Value::Int(1), Value::Float(0.5)]),
            DefaultSortPath::Tolerant
        );
        assert_eq!(
            default_sort_path(&[Value::Int(5), Value::String("a".into()), Value::Int(3)]),
            DefaultSortPath::Tolerant
        );
        assert_eq!(
            default_sort_path(&[Value::Null, Value::Int(1)]),
            DefaultSortPath::Tolerant
        );
    }

    /// Every fast path gives exactly what the tolerant merge sort with the
    /// default order gives — including -0.0 / 0.0, which compare equal and so
    /// keep their input order (`total_cmp` would not).
    #[test]
    fn sort_values_default_matches_the_tolerant_sort() {
        let cases: Vec<Vec<Value>> = vec![
            ints(&[5, -3, 9, 0, 9, i64::MIN, i64::MAX, 2]),
            floats(&[
                0.0,
                -0.0,
                1.5,
                -2.25,
                0.0,
                -0.0,
                f64::INFINITY,
                f64::NEG_INFINITY,
            ]),
            floats(&[3.0, f64::NAN, 1.0, 2.0]),
            strings(&["pear", "Apple", "apple", "", "pear", "é", "z"]),
            vec![
                Value::Int(3),
                Value::Float(1.5),
                Value::Int(2),
                Value::Float(-0.0),
            ],
            vec![
                Value::Int(5),
                Value::String("a".into()),
                Value::Int(3),
                Value::Null,
            ],
        ];
        for case in cases {
            let mut fast = case.clone();
            sort_values_default(&mut fast);
            let mut tolerant = case.clone();
            stable_sort_by(&mut tolerant, default_sort_order);
            let show = |vals: &[Value]| {
                vals.iter()
                    .map(|v| match v {
                        Value::Float(f) => format!("F{f:?}"),
                        other => format!("{other:?}"),
                    })
                    .collect::<Vec<_>>()
                    .join(",")
            };
            assert_eq!(show(&fast), show(&tolerant), "input {}", show(&case));
        }
    }
}

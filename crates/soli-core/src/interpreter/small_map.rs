//! `SmallMap`: the storage behind every Soli hash.
//!
//! Most hashes a web app builds are small — request params, a JSON row, an
//! options hash, `{"status": 422}` — and `IndexMap` made each of them pay for
//! a hash table: an index allocation on top of the entries, and a hash of
//! every key on every insert and lookup. Ruby keeps hashes of up to eight
//! entries as a plain array searched linearly (`ar_table`) for the same
//! reason. `SmallMap` does the same: up to [`SMALL_MAX`] entries live in a
//! `Vec` in insertion order and are found by comparing keys, with no hashing;
//! the ninth insert moves them into the `IndexMap` every hash used before.
//! ([`SmallMap::from_distinct_pairs`] is the one that may hold more that way.)
//!
//! A hash literal with constant keys, `{"id": post.id, "title": post.title}`,
//! goes further: every hash it makes has the same keys, so they hold one
//! [`SharedKeys`] list between them and a value each: one allocation to make,
//! and no key to copy or to drop. A key the program spells out, `row["total"] =
//! sum`, moves the hash to the list with that key too ([`SmallMap::set_const`]);
//! any other new key, or a removed one, gives it entries of its own.
//!
//! The API is the subset of `IndexMap`'s that the interpreter uses, with the
//! same meaning — insertion order, `shift_remove` / `swap_remove`, positions,
//! `Equivalent` lookups with borrowed keys (`StrKey`, `SymKey`), and equality
//! that ignores order — so the representation is invisible to callers.

use std::hash::Hash;

use indexmap::{Equivalent, IndexMap};

use super::value::{HashKey, IntKey, SoliStr, StrKey, Value};

type Hasher = ahash::RandomState;

/// The hasher every map of Soli values is built with: one
/// `ahash::RandomState`, seeded once per process, cloned into each map.
///
/// `RandomState::new()` (what `Default` gives) draws its seed from ahash's
/// process-wide `fetch_add` counter, so every object, model row, dirty
/// snapshot and large hash a serve worker built wrote the one cache line all
/// workers share: with four busy workers object construction ran 2.65x
/// slower, and the counter was the hottest symbol after the dispatch loop.
/// The clone here is four words copied, after a read-only load of the
/// initialised state. HashDoS resistance comes from the seed being random per
/// process, as Ruby's is; no map relied on having a seed of its own, and
/// `IndexMap` iteration order never depends on the hasher.
#[inline]
pub fn map_hasher() -> Hasher {
    static STATE: std::sync::LazyLock<Hasher> = std::sync::LazyLock::new(Hasher::new);
    STATE.clone()
}

/// Entries kept in the linear representation. Ruby's `ar_table` limit.
pub const SMALL_MAX: usize = 8;

/// The most keys a [`SharedKeys`] list has: past that a lookup by comparing
/// keys costs more than the copy it saved.
pub const SHARED_MAX: usize = 16;

/// The most lists kept. A program has as many as it has different hash
/// literals; one that keeps compiling new ones stops here.
const SHARED_LISTS_MAX: usize = 1 << 16;

/// The same for the lists made by adding a key. Lower, because keys set under
/// conditions make a list for each combination that happens.
const GROWN_LISTS_MAX: usize = 1 << 12;

/// The most keys remembered as following one list.
const NEXT_MAX: usize = 4;

/// The distinct keys of a hash literal, in order. One copy of each list lives
/// as long as the process, so a hash holds it without counting references: a
/// count in the constant pool, which the workers share, would be a cache line
/// they all write.
#[derive(Clone, Copy)]
pub struct SharedKeys(&'static KeyList);

struct KeyList {
    keys: Box<[HashKey]>,
    /// The lists with one key more, filled in order as keys are added. `None`
    /// inside: that list could not be made, and will not be.
    next: [std::sync::OnceLock<Option<SharedKeys>>; NEXT_MAX],
}

impl std::fmt::Debug for SharedKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("SharedKeys").field(&self.0.keys).finish()
    }
}

/// There is one copy of each list, so its address says which it is.
impl PartialEq for SharedKeys {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self.0, other.0)
    }
}

impl Eq for SharedKeys {}

impl Hash for SharedKeys {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        std::ptr::from_ref(self.0).hash(state);
    }
}

impl SharedKeys {
    /// The list equal to `keys`, or `None` where they cannot be shared: too
    /// many of them, one of them twice, a kind of key that can be equal and
    /// print differently (`1.5D` and `1.50D`), or [`SHARED_LISTS_MAX`] lists
    /// already.
    pub fn of(keys: &[HashKey]) -> Option<Self> {
        Self::within(keys, SHARED_LISTS_MAX)
    }

    /// The list equal to `keys`, a new one only while there are fewer than
    /// `lists_max`.
    fn within(keys: &[HashKey], lists_max: usize) -> Option<Self> {
        /// How many lists there are, and the lists by hash.
        type Lists = (usize, std::collections::BTreeMap<u64, Vec<SharedKeys>>);
        static LISTS: std::sync::Mutex<Lists> =
            std::sync::Mutex::new((0, std::collections::BTreeMap::new()));

        let several_spellings =
            |key: &HashKey| matches!(key, HashKey::Decimal(_) | HashKey::ValueObject(_));
        if keys.len() > SHARED_MAX
            || keys.iter().any(several_spellings)
            || (1..keys.len()).any(|i| keys[..i].contains(&keys[i]))
        {
            return None;
        }
        let hash = map_hasher().hash_one(keys);
        // Nothing below panics halfway, so a poisoned lock holds good lists.
        let mut guard = LISTS.lock().unwrap_or_else(|e| e.into_inner());
        let (count, lists) = &mut *guard;
        let same_hash = lists.entry(hash).or_default();
        if let Some(known) = same_hash.iter().find(|known| *known.0.keys == *keys) {
            return Some(*known);
        }
        if *count >= lists_max {
            return None;
        }
        *count += 1;
        let shared = SharedKeys(Box::leak(Box::new(KeyList {
            keys: keys.into(),
            next: Default::default(),
        })));
        same_hash.push(shared);
        Some(shared)
    }

    #[inline]
    pub fn as_slice(self) -> &'static [HashKey] {
        &self.0.keys
    }

    /// The list with `key`, which this one does not have, after its own keys.
    /// Once it is known, finding it writes nothing: the workers share it.
    #[inline]
    fn followed_by(self, key: &SoliStr) -> Option<Self> {
        for slot in &self.0.next {
            match slot.get() {
                Some(Some(next)) => {
                    if matches!(next.0.keys.last(), Some(HashKey::String(last)) if last == key) {
                        return Some(*next);
                    }
                }
                Some(None) => return None,
                None => return self.find_next(key),
            }
        }
        None
    }

    #[cold]
    fn find_next(self, key: &SoliStr) -> Option<Self> {
        let mut keys = self.0.keys.to_vec();
        keys.push(HashKey::String(key.clone()));
        let next = Self::within(&keys, GROWN_LISTS_MAX);
        // Another worker may fill a slot first, with this list or another.
        for slot in &self.0.next {
            if *slot.get_or_init(|| next) == next {
                break;
            }
        }
        next
    }
}

#[derive(Clone)]
enum Repr {
    Small(Vec<(HashKey, Value)>),
    /// A value for each key, in the order of the keys.
    Shared(SharedKeys, Vec<Value>),
    /// Boxed: every hash has room for the largest of the three, and few are
    /// this one.
    Large(Box<IndexMap<HashKey, Value, Hasher>>),
}

type SharedIter<'a> = std::iter::Zip<std::slice::Iter<'a, HashKey>, std::slice::Iter<'a, Value>>;
type SharedIterMut<'a> =
    std::iter::Zip<std::slice::Iter<'a, HashKey>, std::slice::IterMut<'a, Value>>;
type SharedIntoIter = std::iter::Zip<
    std::iter::Cloned<std::slice::Iter<'static, HashKey>>,
    std::vec::IntoIter<Value>,
>;

/// An insertion-ordered map from `HashKey` to `Value`.
#[derive(Clone)]
pub struct SmallMap {
    repr: Repr,
}

impl Default for SmallMap {
    #[inline]
    fn default() -> Self {
        SmallMap {
            repr: Repr::Small(Vec::new()),
        }
    }
}

impl std::fmt::Debug for SmallMap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_map().entries(self.iter()).finish()
    }
}

/// Equality ignores order, as `IndexMap`'s does.
impl PartialEq for SmallMap {
    fn eq(&self, other: &Self) -> bool {
        if let (Repr::Shared(keys, values), Repr::Shared(other_keys, other_values)) =
            (&self.repr, &other.repr)
        {
            if keys == other_keys {
                return values == other_values;
            }
        }
        self.len() == other.len()
            && self
                .iter()
                .all(|(key, value)| other.get(key).is_some_and(|v| v == value))
    }
}

/// Position of `key` among the linear entries.
#[inline(always)]
fn small_position<Q>(entries: &[(HashKey, Value)], key: &Q) -> Option<usize>
where
    Q: ?Sized + Equivalent<HashKey>,
{
    entries.iter().position(|(k, _)| key.equivalent(k))
}

/// Position of `key` in a shared list.
#[inline(always)]
fn shared_position<Q>(keys: SharedKeys, key: &Q) -> Option<usize>
where
    Q: ?Sized + Equivalent<HashKey>,
{
    keys.0.keys.iter().position(|k| key.equivalent(k))
}

impl SmallMap {
    #[inline]
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    pub fn with_capacity(capacity: usize) -> Self {
        if capacity <= SMALL_MAX {
            SmallMap {
                repr: Repr::Small(Vec::with_capacity(capacity)),
            }
        } else {
            SmallMap {
                repr: Repr::Large(Box::new(IndexMap::with_capacity_and_hasher(
                    capacity,
                    map_hasher(),
                ))),
            }
        }
    }

    /// `IndexMap`-compatible constructor. The hasher is dropped: a map that
    /// outgrows the linear representation takes [`map_hasher`]. Do not call
    /// this with `RandomState::default()` — building that argument is the
    /// contended seed draw `map_hasher` exists to avoid; use
    /// [`SmallMap::with_capacity`].
    #[inline]
    pub fn with_capacity_and_hasher(capacity: usize, _hasher: Hasher) -> Self {
        Self::with_capacity(capacity)
    }

    #[inline]
    pub fn with_hasher(_hasher: Hasher) -> Self {
        Self::default()
    }

    /// Build a map from `keys` and their values, in order, where the caller
    /// guarantees the keys are distinct: a hash literal whose keys
    /// [`SharedKeys`] does not take.
    pub fn from_distinct(keys: &[HashKey], values: impl Iterator<Item = Value>) -> Self {
        debug_assert!(
            keys.iter().collect::<std::collections::HashSet<_>>().len() == keys.len(),
            "from_distinct called with duplicate keys"
        );
        if keys.len() <= SMALL_MAX {
            SmallMap {
                repr: Repr::Small(keys.iter().cloned().zip(values).collect()),
            }
        } else {
            let mut map = IndexMap::with_capacity_and_hasher(keys.len(), map_hasher());
            for (key, value) in keys.iter().cloned().zip(values) {
                map.insert(key, value);
            }
            SmallMap {
                repr: Repr::Large(Box::new(map)),
            }
        }
    }

    /// A map from `keys` to `values`, one for each: a single allocation, no
    /// key copied and none compared.
    #[inline]
    pub fn from_shared(keys: SharedKeys, values: impl Iterator<Item = Value>) -> Self {
        let values: Vec<Value> = values.collect();
        assert_eq!(values.len(), keys.0.keys.len(), "a value for each key");
        // `{}` is there to be filled: entries of its own from the start.
        if values.is_empty() {
            return Self::default();
        }
        SmallMap {
            repr: Repr::Shared(keys, values),
        }
    }

    /// Give the map entries of its own, before its keys change.
    fn own_keys(&mut self) {
        self.own_keys_with_room(self.len());
    }

    /// The same, before a key is added: with the room a growing `Vec` takes.
    fn own_keys_to_grow(&mut self) {
        self.own_keys_with_room((self.len() * 2).max(4));
    }

    fn own_keys_with_room(&mut self, capacity: usize) {
        if let Repr::Shared(keys, values) = &mut self.repr {
            let mut entries = Vec::with_capacity(capacity);
            entries.extend(keys.0.keys.iter().cloned().zip(std::mem::take(values)));
            self.repr = Repr::Small(entries);
        }
    }

    /// A map of entries the caller guarantees to have distinct keys: no key is
    /// compared, and none is hashed however many there are. They stay linear
    /// until a key that is not there is inserted: for a map made once and read
    /// a few times, as the request hash.
    #[inline]
    pub fn from_distinct_pairs(entries: Vec<(HashKey, Value)>) -> Self {
        debug_assert!(
            entries
                .iter()
                .map(|(key, _)| key)
                .collect::<std::collections::HashSet<_>>()
                .len()
                == entries.len(),
            "from_distinct_pairs called with duplicate keys"
        );
        SmallMap {
            repr: Repr::Small(entries),
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        match &self.repr {
            Repr::Small(entries) => entries.len(),
            Repr::Shared(_, values) => values.len(),
            Repr::Large(map) => map.len(),
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[inline]
    pub fn clear(&mut self) {
        self.repr = Repr::Small(Vec::new());
    }

    pub fn reserve(&mut self, additional: usize) {
        self.own_keys();
        let wanted = self.len() + additional;
        match &mut self.repr {
            Repr::Small(entries) if wanted <= SMALL_MAX => entries.reserve(additional),
            Repr::Small(_) | Repr::Shared(..) => self.promote(wanted),
            Repr::Large(map) => map.reserve(additional),
        }
    }

    /// Move the linear entries into an `IndexMap` sized for `capacity`.
    #[cold]
    fn promote(&mut self, capacity: usize) {
        if let Repr::Small(entries) = &mut self.repr {
            let mut map = IndexMap::with_capacity_and_hasher(capacity, map_hasher());
            for (key, value) in entries.drain(..) {
                map.insert(key, value);
            }
            self.repr = Repr::Large(Box::new(map));
        }
    }

    #[inline]
    pub fn get<Q>(&self, key: &Q) -> Option<&Value>
    where
        Q: ?Sized + Hash + Equivalent<HashKey>,
    {
        match &self.repr {
            Repr::Small(entries) => small_position(entries, key).map(|i| &entries[i].1),
            Repr::Shared(keys, values) => shared_position(*keys, key).map(|i| &values[i]),
            Repr::Large(map) => map.get(key),
        }
    }

    #[inline]
    pub fn get_mut<Q>(&mut self, key: &Q) -> Option<&mut Value>
    where
        Q: ?Sized + Hash + Equivalent<HashKey>,
    {
        match &mut self.repr {
            Repr::Small(entries) => small_position(entries, key).map(move |i| &mut entries[i].1),
            Repr::Shared(keys, values) => shared_position(*keys, key).map(move |i| &mut values[i]),
            Repr::Large(map) => map.get_mut(key),
        }
    }

    #[inline]
    pub fn get_full<Q>(&self, key: &Q) -> Option<(usize, &HashKey, &Value)>
    where
        Q: ?Sized + Hash + Equivalent<HashKey>,
    {
        match &self.repr {
            Repr::Small(entries) => small_position(entries, key).map(|i| {
                let (k, v) = &entries[i];
                (i, k, v)
            }),
            Repr::Shared(keys, values) => {
                shared_position(*keys, key).map(|i| (i, &keys.0.keys[i], &values[i]))
            }
            Repr::Large(map) => map.get_full(key),
        }
    }

    #[inline]
    pub fn get_full_mut<Q>(&mut self, key: &Q) -> Option<(usize, &HashKey, &mut Value)>
    where
        Q: ?Sized + Hash + Equivalent<HashKey>,
    {
        match &mut self.repr {
            Repr::Small(entries) => small_position(entries, key).map(move |i| {
                let (k, v) = &mut entries[i];
                (i, &*k, v)
            }),
            Repr::Shared(keys, values) => {
                let keys = *keys;
                shared_position(keys, key).map(move |i| (i, &keys.0.keys[i], &mut values[i]))
            }
            Repr::Large(map) => map.get_full_mut(key),
        }
    }

    #[inline]
    pub fn get_index_of<Q>(&self, key: &Q) -> Option<usize>
    where
        Q: ?Sized + Hash + Equivalent<HashKey>,
    {
        match &self.repr {
            Repr::Small(entries) => small_position(entries, key),
            Repr::Shared(keys, _) => shared_position(*keys, key),
            Repr::Large(map) => map.get_index_of(key),
        }
    }

    #[inline]
    pub fn contains_key<Q>(&self, key: &Q) -> bool
    where
        Q: ?Sized + Hash + Equivalent<HashKey>,
    {
        self.get_index_of(key).is_some()
    }

    #[inline]
    pub fn get_index(&self, index: usize) -> Option<(&HashKey, &Value)> {
        match &self.repr {
            Repr::Small(entries) => entries.get(index).map(|(k, v)| (k, v)),
            Repr::Shared(keys, values) => values.get(index).map(|v| (&keys.0.keys[index], v)),
            Repr::Large(map) => map.get_index(index),
        }
    }

    #[inline]
    pub fn get_index_mut(&mut self, index: usize) -> Option<(&HashKey, &mut Value)> {
        match &mut self.repr {
            Repr::Small(entries) => entries.get_mut(index).map(|(k, v)| (&*k, v)),
            Repr::Shared(keys, values) => values.get_mut(index).map(|v| (&keys.0.keys[index], v)),
            Repr::Large(map) => map.get_index_mut(index),
        }
    }

    #[inline]
    pub fn first(&self) -> Option<(&HashKey, &Value)> {
        self.get_index(0)
    }

    #[inline]
    pub fn last(&self) -> Option<(&HashKey, &Value)> {
        self.len().checked_sub(1).and_then(|i| self.get_index(i))
    }

    /// Insert or overwrite; an overwrite keeps the key's position and returns
    /// the old value, as `IndexMap::insert` does.
    #[inline]
    pub fn insert(&mut self, key: HashKey, value: Value) -> Option<Value> {
        self.insert_full(key, value).1
    }

    pub fn insert_full(&mut self, key: HashKey, value: Value) -> (usize, Option<Value>) {
        match &mut self.repr {
            Repr::Small(entries) => {
                if let Some(i) = small_position(entries, &key) {
                    let old = std::mem::replace(&mut entries[i].1, value);
                    return (i, Some(old));
                }
                if entries.len() < SMALL_MAX {
                    entries.push((key, value));
                    return (entries.len() - 1, None);
                }
                let len = entries.len();
                self.promote(len + 1);
                self.insert_full(key, value)
            }
            Repr::Shared(keys, values) => {
                if let Some(i) = shared_position(*keys, &key) {
                    return (i, Some(std::mem::replace(&mut values[i], value)));
                }
                self.own_keys_to_grow();
                (self.insert_absent(key, value), None)
            }
            Repr::Large(map) => map.insert_full(key, value),
        }
    }

    /// Append `key`, which the caller has just probed for and not found,
    /// and return its position. The linear representation pushes without
    /// scanning the entries a second time, as `insert_full` would; the
    /// `IndexMap` one inserts as usual.
    #[inline]
    pub fn insert_absent(&mut self, key: HashKey, value: Value) -> usize {
        debug_assert!(
            self.get_index_of(&key).is_none(),
            "insert_absent: key already present"
        );
        match &mut self.repr {
            Repr::Small(entries) if entries.len() < SMALL_MAX => {
                entries.push((key, value));
                entries.len() - 1
            }
            Repr::Large(map) => map.insert_full(key, value).0,
            Repr::Small(_) => self.insert_full(key, value).0,
            Repr::Shared(..) => {
                self.own_keys_to_grow();
                self.insert_absent(key, value)
            }
        }
    }

    /// `map[key] = value` for a string key the caller already holds as a
    /// `SoliStr` (a constant-pool key, a named-argument label): one borrowed
    /// probe, an in-place overwrite on a hit, and on a miss the key appended
    /// as a refcount clone of `key` rather than a fresh copy of its bytes.
    #[inline]
    pub fn set_str(&mut self, key: &SoliStr, value: Value) {
        self.set_borrowed(StrKey(key.as_str()), || HashKey::String(key.clone()), value);
    }

    /// [`SmallMap::set_str`] for a key written in the program: a new one keeps
    /// the hash's keys shared. Never call it with a key made at run time, one
    /// from a request for example: the list it makes is never freed.
    #[inline]
    pub fn set_const(&mut self, key: &SoliStr, value: Value) {
        if let Repr::Shared(keys, values) = &mut self.repr {
            if shared_position(*keys, &StrKey(key.as_str())).is_none() {
                if let Some(next) = keys.followed_by(key) {
                    *keys = next;
                    values.push(value);
                    return;
                }
            }
        }
        self.set_str(key, value);
    }

    #[inline]
    pub fn set_int(&mut self, key: i64, value: Value) {
        self.set_borrowed(IntKey(key), || HashKey::Int(key), value);
    }

    /// The borrowed probe and the owned key must hash identically. On
    /// misses, reuse the probe hash and construct the owned key only once.
    #[inline]
    fn set_borrowed<Q: Hash + Equivalent<HashKey>>(
        &mut self,
        probe: Q,
        owned: impl FnOnce() -> HashKey,
        value: Value,
    ) {
        use indexmap::map::raw_entry_v1::{RawEntryApiV1, RawEntryMut};
        use std::hash::BuildHasher;
        match &mut self.repr {
            Repr::Small(entries) => {
                if let Some(i) = small_position(entries, &probe) {
                    entries[i].1 = value;
                } else if entries.len() < SMALL_MAX {
                    entries.push((owned(), value));
                } else {
                    let len = entries.len();
                    self.promote(len + 1);
                    self.insert_absent(owned(), value);
                }
            }
            Repr::Shared(keys, values) => match shared_position(*keys, &probe) {
                Some(i) => values[i] = value,
                None => {
                    self.own_keys_to_grow();
                    self.insert_absent(owned(), value);
                }
            },
            Repr::Large(map) => {
                let hash = BuildHasher::hash_one(map.hasher(), &probe);
                match map.raw_entry_mut_v1().from_key_hashed_nocheck(hash, &probe) {
                    RawEntryMut::Occupied(mut entry) => {
                        entry.insert(value);
                    }
                    RawEntryMut::Vacant(entry) => {
                        entry.insert_hashed_nocheck(hash, owned(), value);
                    }
                }
            }
        }
    }

    pub fn shift_remove<Q>(&mut self, key: &Q) -> Option<Value>
    where
        Q: ?Sized + Hash + Equivalent<HashKey>,
    {
        if matches!(&self.repr, Repr::Shared(keys, _) if shared_position(*keys, key).is_none()) {
            return None;
        }
        self.own_keys();
        match &mut self.repr {
            Repr::Small(entries) => small_position(entries, key).map(|i| entries.remove(i).1),
            Repr::Shared(..) => None,
            Repr::Large(map) => map.shift_remove(key),
        }
    }

    pub fn swap_remove<Q>(&mut self, key: &Q) -> Option<Value>
    where
        Q: ?Sized + Hash + Equivalent<HashKey>,
    {
        if matches!(&self.repr, Repr::Shared(keys, _) if shared_position(*keys, key).is_none()) {
            return None;
        }
        self.own_keys();
        match &mut self.repr {
            Repr::Small(entries) => small_position(entries, key).map(|i| entries.swap_remove(i).1),
            Repr::Shared(..) => None,
            Repr::Large(map) => map.swap_remove(key),
        }
    }

    pub fn shift_remove_entry<Q>(&mut self, key: &Q) -> Option<(HashKey, Value)>
    where
        Q: ?Sized + Hash + Equivalent<HashKey>,
    {
        if matches!(&self.repr, Repr::Shared(keys, _) if shared_position(*keys, key).is_none()) {
            return None;
        }
        self.own_keys();
        match &mut self.repr {
            Repr::Small(entries) => small_position(entries, key).map(|i| entries.remove(i)),
            Repr::Shared(..) => None,
            Repr::Large(map) => map.shift_remove_entry(key),
        }
    }

    pub fn shift_remove_index(&mut self, index: usize) -> Option<(HashKey, Value)> {
        self.own_keys();
        match &mut self.repr {
            Repr::Small(entries) => (index < entries.len()).then(|| entries.remove(index)),
            Repr::Shared(..) => None,
            Repr::Large(map) => map.shift_remove_index(index),
        }
    }

    pub fn swap_remove_index(&mut self, index: usize) -> Option<(HashKey, Value)> {
        self.own_keys();
        match &mut self.repr {
            Repr::Small(entries) => (index < entries.len()).then(|| entries.swap_remove(index)),
            Repr::Shared(..) => None,
            Repr::Large(map) => map.swap_remove_index(index),
        }
    }

    pub fn pop(&mut self) -> Option<(HashKey, Value)> {
        self.own_keys();
        match &mut self.repr {
            Repr::Small(entries) => entries.pop(),
            Repr::Shared(..) => None,
            Repr::Large(map) => map.pop(),
        }
    }

    pub fn retain<F>(&mut self, mut keep: F)
    where
        F: FnMut(&HashKey, &mut Value) -> bool,
    {
        self.own_keys();
        match &mut self.repr {
            Repr::Small(entries) => entries.retain_mut(|(k, v)| keep(k, v)),
            Repr::Shared(..) => (),
            Repr::Large(map) => map.retain(keep),
        }
    }

    pub fn sort_by<F>(&mut self, mut compare: F)
    where
        F: FnMut(&HashKey, &Value, &HashKey, &Value) -> std::cmp::Ordering,
    {
        self.own_keys();
        match &mut self.repr {
            Repr::Small(entries) => entries.sort_by(|(k1, v1), (k2, v2)| compare(k1, v1, k2, v2)),
            Repr::Shared(..) => (),
            Repr::Large(map) => map.sort_by(compare),
        }
    }

    pub fn reverse(&mut self) {
        self.own_keys();
        match &mut self.repr {
            Repr::Small(entries) => entries.reverse(),
            Repr::Shared(..) => (),
            Repr::Large(map) => map.reverse(),
        }
    }

    pub fn truncate(&mut self, len: usize) {
        self.own_keys();
        match &mut self.repr {
            Repr::Small(entries) => entries.truncate(len),
            Repr::Shared(..) => (),
            Repr::Large(map) => map.truncate(len),
        }
    }

    pub fn entry(&mut self, key: HashKey) -> Entry<'_> {
        match self.get_index_of(&key) {
            Some(index) => Entry::Occupied(OccupiedEntry { map: self, index }),
            None => Entry::Vacant(VacantEntry { map: self, key }),
        }
    }

    #[inline]
    pub fn iter(&self) -> Iter<'_> {
        match &self.repr {
            Repr::Small(entries) => Iter::Small(entries.iter()),
            Repr::Shared(keys, values) => Iter::Shared(keys.0.keys.iter().zip(values)),
            Repr::Large(map) => Iter::Large(map.iter()),
        }
    }

    #[inline]
    pub fn iter_mut(&mut self) -> IterMut<'_> {
        match &mut self.repr {
            Repr::Small(entries) => IterMut::Small(entries.iter_mut()),
            Repr::Shared(keys, values) => IterMut::Shared(keys.0.keys.iter().zip(values)),
            Repr::Large(map) => IterMut::Large(map.iter_mut()),
        }
    }

    #[inline]
    pub fn keys(&self) -> impl DoubleEndedIterator<Item = &HashKey> + ExactSizeIterator {
        self.iter().map(|(k, _)| k)
    }

    #[inline]
    pub fn values(&self) -> impl DoubleEndedIterator<Item = &Value> + ExactSizeIterator {
        self.iter().map(|(_, v)| v)
    }

    #[inline]
    pub fn values_mut(
        &mut self,
    ) -> impl DoubleEndedIterator<Item = &mut Value> + ExactSizeIterator {
        self.iter_mut().map(|(_, v)| v)
    }

    #[inline]
    pub fn into_values(self) -> impl DoubleEndedIterator<Item = Value> + ExactSizeIterator {
        self.into_iter().map(|(_, v)| v)
    }

    pub fn drain(&mut self) -> IntoIter {
        std::mem::take(self).into_iter()
    }
}

/// `map[&key]`, panicking on a missing key as `IndexMap`'s does.
impl<Q> std::ops::Index<&Q> for SmallMap
where
    Q: ?Sized + Hash + Equivalent<HashKey>,
{
    type Output = Value;
    fn index(&self, key: &Q) -> &Value {
        self.get(key).expect("SmallMap: key not found")
    }
}

impl Extend<(HashKey, Value)> for SmallMap {
    fn extend<I: IntoIterator<Item = (HashKey, Value)>>(&mut self, iter: I) {
        for (key, value) in iter {
            self.insert(key, value);
        }
    }
}

impl FromIterator<(HashKey, Value)> for SmallMap {
    fn from_iter<I: IntoIterator<Item = (HashKey, Value)>>(iter: I) -> Self {
        let iter = iter.into_iter();
        let mut map = SmallMap::with_capacity(iter.size_hint().0);
        map.extend(iter);
        map
    }
}

// ---------------------------------------------------------------------------
// Iterators: one enum per kind, over either representation.
// ---------------------------------------------------------------------------

pub enum Iter<'a> {
    Small(std::slice::Iter<'a, (HashKey, Value)>),
    Shared(SharedIter<'a>),
    Large(indexmap::map::Iter<'a, HashKey, Value>),
}

impl<'a> Iterator for Iter<'a> {
    type Item = (&'a HashKey, &'a Value);
    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        match self {
            Iter::Small(it) => it.next().map(|(k, v)| (k, v)),
            Iter::Shared(it) => it.next(),
            Iter::Large(it) => it.next(),
        }
    }
    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        match self {
            Iter::Small(it) => it.size_hint(),
            Iter::Shared(it) => it.size_hint(),
            Iter::Large(it) => it.size_hint(),
        }
    }
}

impl DoubleEndedIterator for Iter<'_> {
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        match self {
            Iter::Small(it) => it.next_back().map(|(k, v)| (k, v)),
            Iter::Shared(it) => it.next_back(),
            Iter::Large(it) => it.next_back(),
        }
    }
}

impl ExactSizeIterator for Iter<'_> {}

impl Clone for Iter<'_> {
    fn clone(&self) -> Self {
        match self {
            Iter::Small(it) => Iter::Small(it.clone()),
            Iter::Shared(it) => Iter::Shared(it.clone()),
            Iter::Large(it) => Iter::Large(it.clone()),
        }
    }
}

pub enum IterMut<'a> {
    Small(std::slice::IterMut<'a, (HashKey, Value)>),
    Shared(SharedIterMut<'a>),
    Large(indexmap::map::IterMut<'a, HashKey, Value>),
}

impl<'a> Iterator for IterMut<'a> {
    type Item = (&'a HashKey, &'a mut Value);
    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        match self {
            IterMut::Small(it) => it.next().map(|(k, v)| (&*k, v)),
            IterMut::Shared(it) => it.next(),
            IterMut::Large(it) => it.next(),
        }
    }
    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        match self {
            IterMut::Small(it) => it.size_hint(),
            IterMut::Shared(it) => it.size_hint(),
            IterMut::Large(it) => it.size_hint(),
        }
    }
}

impl DoubleEndedIterator for IterMut<'_> {
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        match self {
            IterMut::Small(it) => it.next_back().map(|(k, v)| (&*k, v)),
            IterMut::Shared(it) => it.next_back(),
            IterMut::Large(it) => it.next_back(),
        }
    }
}

impl ExactSizeIterator for IterMut<'_> {}

pub enum IntoIter {
    Small(std::vec::IntoIter<(HashKey, Value)>),
    Shared(SharedIntoIter),
    Large(indexmap::map::IntoIter<HashKey, Value>),
}

impl Iterator for IntoIter {
    type Item = (HashKey, Value);
    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        match self {
            IntoIter::Small(it) => it.next(),
            IntoIter::Shared(it) => it.next(),
            IntoIter::Large(it) => it.next(),
        }
    }
    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        match self {
            IntoIter::Small(it) => it.size_hint(),
            IntoIter::Shared(it) => it.size_hint(),
            IntoIter::Large(it) => it.size_hint(),
        }
    }
}

impl DoubleEndedIterator for IntoIter {
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        match self {
            IntoIter::Small(it) => it.next_back(),
            IntoIter::Shared(it) => it.next_back(),
            IntoIter::Large(it) => it.next_back(),
        }
    }
}

impl ExactSizeIterator for IntoIter {}

impl IntoIterator for SmallMap {
    type Item = (HashKey, Value);
    type IntoIter = IntoIter;
    fn into_iter(self) -> IntoIter {
        match self.repr {
            Repr::Small(entries) => IntoIter::Small(entries.into_iter()),
            Repr::Shared(keys, values) => IntoIter::Shared(keys.0.keys.iter().cloned().zip(values)),
            Repr::Large(map) => IntoIter::Large((*map).into_iter()),
        }
    }
}

impl<'a> IntoIterator for &'a SmallMap {
    type Item = (&'a HashKey, &'a Value);
    type IntoIter = Iter<'a>;
    fn into_iter(self) -> Iter<'a> {
        self.iter()
    }
}

impl<'a> IntoIterator for &'a mut SmallMap {
    type Item = (&'a HashKey, &'a mut Value);
    type IntoIter = IterMut<'a>;
    fn into_iter(self) -> IterMut<'a> {
        self.iter_mut()
    }
}

// ---------------------------------------------------------------------------
// Entry API (the part the interpreter uses).
// ---------------------------------------------------------------------------

pub enum Entry<'a> {
    Occupied(OccupiedEntry<'a>),
    Vacant(VacantEntry<'a>),
}

pub struct OccupiedEntry<'a> {
    map: &'a mut SmallMap,
    index: usize,
}

pub struct VacantEntry<'a> {
    map: &'a mut SmallMap,
    key: HashKey,
}

impl<'a> Entry<'a> {
    pub fn or_insert(self, default: Value) -> &'a mut Value {
        match self {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => entry.insert(default),
        }
    }

    pub fn or_insert_with<F: FnOnce() -> Value>(self, default: F) -> &'a mut Value {
        match self {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => entry.insert(default()),
        }
    }

    pub fn key(&self) -> &HashKey {
        match self {
            Entry::Occupied(entry) => entry.key(),
            Entry::Vacant(entry) => &entry.key,
        }
    }
}

impl<'a> OccupiedEntry<'a> {
    pub fn key(&self) -> &HashKey {
        self.map.get_index(self.index).unwrap().0
    }

    pub fn get(&self) -> &Value {
        self.map.get_index(self.index).unwrap().1
    }

    pub fn get_mut(&mut self) -> &mut Value {
        self.map.get_index_mut(self.index).unwrap().1
    }

    pub fn into_mut(self) -> &'a mut Value {
        self.map.get_index_mut(self.index).unwrap().1
    }

    pub fn insert(&mut self, value: Value) -> Value {
        std::mem::replace(self.get_mut(), value)
    }

    pub fn index(&self) -> usize {
        self.index
    }
}

impl<'a> VacantEntry<'a> {
    pub fn key(&self) -> &HashKey {
        &self.key
    }

    pub fn insert(self, value: Value) -> &'a mut Value {
        // `SmallMap::entry` probed and missed: append without a second scan.
        let index = self.map.insert_absent(self.key, value);
        self.map.get_index_mut(index).unwrap().1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(s: &str) -> HashKey {
        HashKey::String(s.into())
    }

    fn filled(n: usize) -> SmallMap {
        let mut map = SmallMap::default();
        for i in 0..n {
            map.insert(key(&format!("k{i}")), Value::Int(i as i64));
        }
        map
    }

    /// The hasher of a map in the `IndexMap` representation.
    fn large_hasher(map: &SmallMap) -> &Hasher {
        match &map.repr {
            Repr::Large(map) => map.hasher(),
            _ => panic!("expected the IndexMap representation"),
        }
    }

    /// Every way a map reaches the `IndexMap` representation takes the one
    /// per-process seed of [`map_hasher`] instead of drawing a fresh
    /// `RandomState` — a `fetch_add` on ahash's process-wide counter, which
    /// serve workers contended on. Two hashers that hash a probe alike share
    /// the seed; two `RandomState::new()` never do.
    #[test]
    fn large_maps_take_the_shared_hasher() {
        let probe = |hasher: &Hasher| hasher.hash_one("probe");
        let shared = probe(&map_hasher());
        assert_ne!(
            probe(&Hasher::new()),
            probe(&Hasher::new()),
            "control: RandomState::new() seeds every map afresh"
        );
        assert_eq!(probe(&map_hasher()), shared, "map_hasher is stable");

        assert_eq!(
            probe(large_hasher(&filled(SMALL_MAX + 1))),
            shared,
            "promotion"
        );
        let presized = SmallMap::with_capacity(SMALL_MAX + 1);
        assert_eq!(probe(large_hasher(&presized)), shared, "with_capacity");
        let mut reserved = SmallMap::default();
        reserved.reserve(SMALL_MAX + 1);
        assert_eq!(probe(large_hasher(&reserved)), shared, "reserve");
        let keys: Vec<HashKey> = (0..=SMALL_MAX).map(|i| key(&format!("k{i}"))).collect();
        let literal = SmallMap::from_distinct(&keys, (0..).map(Value::Int));
        assert_eq!(probe(large_hasher(&literal)), shared, "from_distinct");
        let json_like =
            SmallMap::with_capacity_and_hasher(SMALL_MAX + 1, Hasher::with_seeds(1, 2, 3, 4));
        assert_eq!(
            probe(large_hasher(&json_like)),
            shared,
            "a supplied hasher is dropped"
        );
    }

    /// An object's field map, a model row's dirty snapshot and a tree-walker
    /// scope are built with the shared hasher too.
    #[test]
    fn instances_and_snapshots_take_the_shared_hasher() {
        use crate::interpreter::value::{Class, Instance};
        use std::rc::Rc;

        let shared = map_hasher().hash_one("probe");
        let class = Rc::new(Class::default());
        let instance = Instance::with_capacity(class.clone(), 4);
        assert_eq!(
            instance.fields.hasher().hash_one("probe"),
            shared,
            "Instance"
        );
        assert_eq!(
            Instance::new(class).fields.hasher().hash_one("probe"),
            shared,
            "Instance::new"
        );
    }

    /// Order, positions and removals behave the same on both sides of the
    /// promotion to `IndexMap`.
    #[test]
    fn order_and_removal_match_across_the_promotion() {
        for n in [3, SMALL_MAX, SMALL_MAX + 1, 20] {
            let mut map = filled(n);
            assert_eq!(map.len(), n);
            assert_eq!(map.get_index_of(&key("k1")), Some(1));
            assert_eq!(map.insert(key("k1"), Value::Int(99)), Some(Value::Int(1)));
            assert_eq!(
                map.get_index_of(&key("k1")),
                Some(1),
                "overwrite keeps position"
            );
            assert_eq!(map.shift_remove(&key("k0")), Some(Value::Int(0)));
            let keys: Vec<_> = map.keys().cloned().collect();
            let expected: Vec<_> = (1..n).map(|i| key(&format!("k{i}"))).collect();
            assert_eq!(keys, expected, "n = {n}");
            assert_eq!(map.get(&key("k1")), Some(&Value::Int(99)));
            assert!(map.get(&key("missing")).is_none());
        }
    }

    /// Equality ignores order, like `IndexMap`'s.
    #[test]
    fn equality_ignores_order() {
        let mut a = SmallMap::default();
        a.insert(key("x"), Value::Int(1));
        a.insert(key("y"), Value::Int(2));
        let mut b = SmallMap::default();
        b.insert(key("y"), Value::Int(2));
        b.insert(key("x"), Value::Int(1));
        assert_eq!(a, b);
        assert_eq!(filled(12), filled(12));
        assert_ne!(filled(3), filled(4));
    }

    /// Borrowed-key lookups (`StrKey`) work in the linear representation.
    #[test]
    fn borrowed_keys_find_linear_entries() {
        let map = filled(4);
        assert_eq!(
            map.get(&crate::interpreter::value::StrKey("k2")),
            Some(&Value::Int(2))
        );
    }

    /// `set_str` overwrites in place and appends a missing key, and
    /// `insert_absent` returns the new key's position, on both sides of the
    /// promotion (the ninth key promotes from inside `insert_absent`). The
    /// map ends up as `insert` would leave it.
    #[test]
    fn set_str_and_insert_absent_match_insert_across_the_promotion() {
        for n in [0, 3, SMALL_MAX - 1, SMALL_MAX, SMALL_MAX + 1, 20] {
            let mut fast = filled(n);
            let mut reference = filled(n);
            for i in 0..n + 2 {
                let name: SoliStr = format!("k{i}").into();
                fast.set_str(&name, Value::Int(100 + i as i64));
                reference.insert(HashKey::String(name), Value::Int(100 + i as i64));
            }
            let index = fast.insert_absent(key("fresh"), Value::Int(7));
            reference.insert(key("fresh"), Value::Int(7));
            assert_eq!(index, n + 2, "n = {n}");
            assert_eq!(fast.get_index_of(&key("fresh")), Some(n + 2), "n = {n}");
            let fast_keys: Vec<_> = fast.keys().cloned().collect();
            let reference_keys: Vec<_> = reference.keys().cloned().collect();
            assert_eq!(fast_keys, reference_keys, "n = {n}");
            assert_eq!(fast, reference, "n = {n}");
        }
    }

    /// A map made of its entries is the one `insert` makes, whatever is done to
    /// it next: more than [`SMALL_MAX`] of them stay linear until a new key.
    #[test]
    fn a_map_of_distinct_pairs_is_the_one_insert_makes() {
        type Change = fn(&mut SmallMap);
        let changes: [Change; 7] = [
            |_| (),
            |map| drop(map.insert(key("k1"), Value::Int(99))),
            |map| drop(map.insert(key("fresh"), Value::Int(7))),
            |map| map.set_str(&"fresh".into(), Value::Int(7)),
            |map| assert!(map.insert_absent(key("fresh"), Value::Int(7)) == map.len() - 1),
            |map| drop(map.shift_remove(&key("k0"))),
            |map| map.reserve(3),
        ];
        for n in [2, SMALL_MAX, SMALL_MAX + 1, 12] {
            for (at, change) in changes.iter().enumerate() {
                let mut made = SmallMap::from_distinct_pairs(filled(n).into_iter().collect());
                let mut inserted = filled(n);
                assert!(matches!(made.repr, Repr::Small(_)));
                change(&mut made);
                change(&mut inserted);
                assert_eq!(made, inserted, "change {at} of {n}");
                assert!(made.keys().eq(inserted.keys()), "order, change {at} of {n}");
                assert_eq!(
                    made.get_index_of(&key("k1")),
                    inserted.get_index_of(&key("k1"))
                );
            }
        }
    }

    fn literal(n: usize) -> SmallMap {
        let keys: Vec<HashKey> = (0..n).map(|i| key(&format!("k{i}"))).collect();
        let shared = SharedKeys::of(&keys).expect("keys that can be shared");
        SmallMap::from_shared(shared, (0..n as i64).map(Value::Int))
    }

    /// What a literal makes is the map `insert` makes, whatever is done to it
    /// next, and the other maps of the same literal keep their keys and values.
    #[test]
    fn a_map_with_shared_keys_is_the_one_insert_makes() {
        type Change = fn(&mut SmallMap);
        let changes: [Change; 26] = [
            |_| (),
            |map| assert!(map.insert(key("k1"), Value::Int(99)) == Some(Value::Int(1))),
            |map| assert!(map.insert(key("fresh"), Value::Int(7)).is_none()),
            |map| assert!(map.insert_full(key("k1"), Value::Null).0 == 1),
            |map| map.set_str(&"k1".into(), Value::Int(7)),
            |map| map.set_str(&"fresh".into(), Value::Int(7)),
            |map| map.set_const(&"k1".into(), Value::Int(7)),
            |map| map.set_const(&"fresh".into(), Value::Int(7)),
            |map| map.set_int(3, Value::Int(7)),
            |map| assert!(map.insert_absent(key("fresh"), Value::Int(7)) == map.len() - 1),
            |map| *map.get_mut(&key("k0")).unwrap() = Value::Null,
            |map| *map.get_full_mut(&key("k1")).unwrap().2 = Value::Null,
            |map| *map.get_index_mut(1).unwrap().1 = Value::Null,
            |map| map.values_mut().for_each(|value| *value = Value::Null),
            |map| {
                map.iter_mut()
                    .rev()
                    .take(1)
                    .for_each(|(_, v)| *v = Value::Null)
            },
            |map| *map.entry(key("k1")).or_insert(Value::Null) = Value::Int(5),
            |map| *map.entry(key("fresh")).or_insert(Value::Null) = Value::Int(5),
            |map| assert!(map.shift_remove(&key("k0")) == Some(Value::Int(0))),
            |map| assert!(map.shift_remove(&key("missing")).is_none()),
            |map| assert!(map.swap_remove(&key("k0")) == Some(Value::Int(0))),
            |map| assert!(map.shift_remove_entry(&key("k1")) == Some((key("k1"), Value::Int(1)))),
            |map| {
                drop((
                    map.shift_remove_index(0),
                    map.swap_remove_index(0),
                    map.pop(),
                ))
            },
            |map| map.retain(|key, _| *key != self::key("k1")),
            |map| map.sort_by(|a, _, b, _| b.json_key().cmp(&a.json_key())),
            |map| (map.reverse(), map.truncate(1)).0,
            |map| (map.reserve(3), map.extend([(key("fresh"), Value::Null)])).0,
        ];
        for n in [3, SMALL_MAX - 1, SMALL_MAX, SMALL_MAX + 1, SHARED_MAX] {
            let neighbour = literal(n);
            for (at, change) in changes.iter().enumerate() {
                let (mut made, mut inserted) = (literal(n), filled(n));
                assert!(matches!(made.repr, Repr::Shared(..)));
                change(&mut made);
                change(&mut inserted);
                let what = format!("change {at} of {n}");
                assert_eq!(made, inserted, "{what}");
                assert_eq!(inserted, made, "{what}");
                assert!(made.keys().eq(inserted.keys()), "order, {what}");
                assert!(made.values().rev().eq(inserted.values().rev()), "{what}");
                assert_eq!(made.len(), inserted.len(), "{what}");
                assert_eq!(made.first(), inserted.first(), "{what}");
                assert_eq!(made.last(), inserted.last(), "{what}");
                assert_eq!(made.get(&key("k2")), inserted.get(&key("k2")), "{what}");
                assert_eq!(made.clone(), made, "{what}");
                assert!(made.clone().into_iter().eq(inserted.clone()), "{what}");
                assert!(made.drain().rev().eq(inserted.drain().rev()), "{what}");
                assert!(made.is_empty(), "{what}");
                assert_eq!(neighbour, filled(n), "a neighbour, {what}");
            }
        }
    }

    /// Two literals with the same keys share them; the order counts.
    #[test]
    fn a_list_of_keys_is_kept_once() {
        let of = |names: &[&str]| SharedKeys::of(&names.iter().map(|n| key(n)).collect::<Vec<_>>());
        assert!(of(&["id", "title"]).is_some());
        assert_eq!(of(&["id", "title"]), of(&["id", "title"]));
        assert_ne!(of(&["id", "title"]), of(&["title", "id"]));
        assert_ne!(of(&["id", "title"]), of(&["id"]));
        assert_eq!(of(&["id", "title", "id"]), None, "the last value wins");
    }

    /// `1.5D` and `1.50D` are one key with two spellings: a list of them is
    /// not shared, or the first literal's spelling would show in the second.
    #[test]
    fn keys_with_several_spellings_are_not_shared() {
        use crate::interpreter::value::DecimalValue;
        let decimal = |text: &str| {
            let number: rust_decimal::Decimal = text.parse().unwrap();
            HashKey::Decimal(DecimalValue(number, number.scale()))
        };
        assert_eq!(decimal("1.5"), decimal("1.50"));
        assert_eq!(SharedKeys::of(&[decimal("1.5")]), None);
        let many: Vec<HashKey> = (0..=SHARED_MAX as i64).map(HashKey::Int).collect();
        assert_eq!(SharedKeys::of(&many), None);
        assert!(SharedKeys::of(&many[1..]).is_some());
    }

    fn shared_keys(map: &SmallMap) -> Option<SharedKeys> {
        match &map.repr {
            Repr::Shared(keys, _) => Some(*keys),
            _ => None,
        }
    }

    /// Two hashes given the same constant key end up with one list, the one a
    /// literal with all the keys has; the first list is left as it was.
    #[test]
    fn a_constant_key_keeps_the_keys_shared() {
        let keys = SharedKeys::of(&[key("const-a"), key("const-b")]).unwrap();
        let make = || SmallMap::from_shared(keys, (0..).map(Value::Int).take(2));
        let (mut one, mut two) = (make(), make());
        one.set_const(&"const-c".into(), Value::Int(2));
        two.set_const(&"const-c".into(), Value::Int(3));
        let all = SharedKeys::of(&[key("const-a"), key("const-b"), key("const-c")]);
        assert!(all.is_some());
        assert_eq!(shared_keys(&one), all);
        assert_eq!(shared_keys(&two), all);
        assert_eq!(make().len(), 2);

        // A key that is there is a write in place.
        two.set_const(&"const-a".into(), Value::Int(9));
        assert_eq!(shared_keys(&two), all);
        assert!(two
            .iter()
            .map(|(_, v)| v.clone())
            .eq([9, 1, 3].map(Value::Int)));

        let mut filled = SmallMap::default();
        for (name, value) in [("const-a", 0), ("const-b", 1), ("const-c", 2)] {
            filled.set_const(&name.into(), Value::Int(value));
        }
        assert_eq!(filled, one);
        assert!(filled.keys().eq(one.keys()));
    }

    /// More keys than are remembered after one list, and more than a list may
    /// have: the hash takes entries of its own and holds the same things.
    #[test]
    fn constant_keys_past_the_limits_give_entries_of_their_own() {
        let keys = SharedKeys::of(&[key("limit-a")]).unwrap();
        for i in 0..NEXT_MAX + 3 {
            let name = format!("limit-next-{i}");
            for _ in 0..2 {
                let mut map = SmallMap::from_shared(keys, [Value::Null].into_iter());
                map.set_const(&name.as_str().into(), Value::Int(1));
                assert_eq!(shared_keys(&map).is_some(), i < NEXT_MAX);
                assert!(map.keys().eq(&[key("limit-a"), key(&name)]));
            }
        }
        let mut map = SmallMap::from_shared(keys, [Value::Int(0)].into_iter());
        for i in 1..=SHARED_MAX as i64 + 3 {
            let name = if i == 1 {
                "limit-next-0".to_string()
            } else {
                format!("limit-{i}")
            };
            map.set_const(&name.as_str().into(), Value::Int(i));
            assert_eq!(shared_keys(&map).is_some(), map.len() <= SHARED_MAX);
            assert_eq!(map.len() as i64, i + 1);
            assert_eq!(map.get(&StrKey(&name)), Some(&Value::Int(i)));
        }
        assert!(map
            .values()
            .cloned()
            .eq((0..=SHARED_MAX as i64 + 3).map(Value::Int)));
    }

    /// Workers that add the same keys at the same time agree on the lists.
    #[test]
    fn workers_agree_on_the_list_a_key_leads_to() {
        let keys = SharedKeys::of(&[key("race-a")]).unwrap();
        let found: Vec<Vec<Option<SharedKeys>>> = std::thread::scope(|scope| {
            let workers: Vec<_> = (0..8)
                .map(|_| {
                    scope.spawn(move || {
                        (0..NEXT_MAX)
                            .map(|i| keys.followed_by(&format!("race-{i}").as_str().into()))
                            .collect()
                    })
                })
                .collect();
            workers.into_iter().map(|w| w.join().unwrap()).collect()
        });
        assert!(found.iter().flatten().all(Option::is_some));
        assert!(found.iter().all(|lists| *lists == found[0]));
    }

    /// Every hash has this size in its `Rc`, whichever representation it takes.
    #[test]
    fn the_map_itself_is_small() {
        assert_eq!(std::mem::size_of::<SmallMap>(), 32);
    }

    /// A key `set_str` appends shares the caller's buffer: a long key is a
    /// refcount clone, not a copy.
    #[test]
    fn set_str_appends_the_callers_buffer() {
        let name: SoliStr = "a key longer than fifteen bytes".into();
        let mut map = SmallMap::default();
        map.set_str(&name, Value::Int(1));
        let (stored, _) = map.get_index(0).unwrap();
        let HashKey::String(stored) = stored else {
            panic!("expected a string key");
        };
        assert_eq!(stored.as_str().as_ptr(), name.as_str().as_ptr());
    }
}

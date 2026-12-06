//! Runtime environment for variable scopes.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use ahash::AHashMap;
use std::sync::atomic::{AtomicU64, Ordering};

/// A clock that ticks each time a global is first bound and that a function
/// reads when it is defined ([`next_generation`]). A `def` may rebind a global
/// that was already bound when the `def` was defined; a global bound later is
/// none of its business, and a bare assignment to that name defines a local.
/// That is the rule the VM's compiler applies (it rebinds the globals it knows
/// when it compiles the function). Without it, a top-level `current` left by
/// a spec file that ran earlier on the worker made every method that assigned
/// `current` write that one global — two methods shared what each thought was
/// its own local.
static GENERATION: AtomicU64 = AtomicU64::new(1);

/// Tick the clock and return the new reading: what a global's birth and a
/// function's definition are stamped with.
pub fn next_generation() -> u64 {
    GENERATION.fetch_add(1, Ordering::Relaxed) + 1
}

use crate::interpreter::value::{map_hasher, Class, Function, HashPairs, Instance, StrKey, Value};

/// The value a view include reads for a bare `name` (or `@name`) past its own
/// data: the controller's field of that name. `req`, `params`, `session` and
/// `headers` are not inherited; the view gets those another way.
pub fn inherited_field(controller: &Instance, name: &str) -> Option<Value> {
    let value = controller.fields.get(name)?;
    if !is_inherited_field(name) {
        return None;
    }
    Some(value.clone())
}

/// Whether a controller field of this name reaches the views it renders.
/// Whether `env` is the root scope (the builtins live there) and `name` one
/// of the runtime's builtins: a bare assignment arriving here from inside a
/// function defines a local instead.
fn shadows_builtin_here(env: &Environment, name: &str) -> bool {
    env.enclosing.is_none()
        && env.values.contains_key(name)
        && crate::hooks::is_shadowable_builtin(name)
}

pub fn is_inherited_field(name: &str) -> bool {
    !matches!(name, "req" | "params" | "session" | "headers")
}

/// Result of an `Environment::assign` call.
///
/// Distinguishes "hit a const" from "not defined anywhere" so the caller can
/// either surface a reassignment error or fall through to `define` — without
/// paying for a separate chain walk via `is_const` beforehand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssignResult {
    Assigned,
    IsConst,
    NotFound,
}

/// Result of [`Environment::append_string`].
///
/// `Done` carries the string after the append. The other variants mean the
/// caller should use the ordinary `+` path: the binding is missing, const,
/// or not a string.
pub enum AppendString {
    Done(Value),
    NotString,
    IsConst,
    NotFound,
}

/// A runtime environment containing variable bindings.
///
/// Internal storage uses `ahash::AHashMap` rather than `std::HashMap` (SipHash)
/// — variable lookups are on the hot path of every expression evaluation, and
/// ahash is ~3× faster for short string keys like identifiers.
#[derive(Debug, Clone)]
pub struct Environment {
    values: AHashMap<String, Value>,
    consts: AHashMap<String, Value>,
    enclosing: Option<Rc<RefCell<Environment>>>,
    /// Optional data hash for template rendering.
    /// Checked during get() before walking the enclosing chain.
    /// Avoids copying all data fields into the HashMap.
    data_hash: Option<Rc<RefCell<HashPairs>>>,
    /// A view include's controller, whose `@ivars` ([`inherited_field`]) it
    /// reads after its data hash. Set only together with `data_hash`, so a
    /// scope without one pays nothing for it.
    inherited: Option<Rc<RefCell<Instance>>>,
    /// Shared by every render or helper call on a worker thread (the
    /// template builtins, the view helpers' env): user code never writes it.
    /// See [`Environment::freeze`].
    frozen: bool,
    /// The scope of one call of a function, method, lambda or block
    /// ([`Environment::for_call`]). A bare assignment made below such a scope
    /// does not reach a builtin at the root: it defines a local instead
    /// ([`Environment::assign`]).
    function_scope: bool,
    /// Root scope only: when each global was first bound ([`GENERATION`]).
    births: AHashMap<String, u64>,
    /// The scope of a call of a function, a lambda or a block: when it was
    /// created. A bare assignment below the outermost of them rebinds a global
    /// only if the global is older ([`Environment::assign`]).
    def_generation: Option<u64>,
    /// Root scope only: a name found nowhere is asked of the lazy builtin
    /// resolver ([`set_lazy_global_resolver`]) before it is reported missing.
    lazy_builtins: bool,
}

/// Resolves a builtin registered on first use: its value on this thread, or
/// `None` when no builtin module defines the name. Set once by the runtime.
static LAZY_GLOBALS: std::sync::OnceLock<fn(&str) -> Option<Value>> = std::sync::OnceLock::new();

/// Install the lazy builtin resolver. The first one installed stays.
pub fn set_lazy_global_resolver(resolver: fn(&str) -> Option<Value>) {
    LAZY_GLOBALS.get_or_init(|| resolver);
}

/// A builtin registered on first use, for a global scope that found nothing
/// under `name` — the VM's globals included.
#[cold]
pub fn resolve_lazy_global(name: &str) -> Option<Value> {
    LAZY_GLOBALS.get().and_then(|resolve| resolve(name))
}

impl Environment {
    pub fn new() -> Self {
        Self {
            values: AHashMap::with_hasher(map_hasher()),
            consts: AHashMap::with_hasher(map_hasher()),
            enclosing: None,
            data_hash: None,
            inherited: None,
            frozen: false,
            function_scope: false,
            births: AHashMap::with_hasher(map_hasher()),
            def_generation: None,
            lazy_builtins: false,
        }
    }

    /// Create an environment pre-sized for builtin registration (~300 entries).
    /// Avoids repeated rehashing during `register_builtins()`.
    pub fn with_builtins_capacity() -> Self {
        Self {
            values: AHashMap::with_capacity_and_hasher(300, map_hasher()),
            consts: AHashMap::with_hasher(map_hasher()),
            enclosing: None,
            data_hash: None,
            inherited: None,
            frozen: false,
            function_scope: false,
            births: AHashMap::with_hasher(map_hasher()),
            def_generation: None,
            lazy_builtins: false,
        }
    }

    /// The scope of a call of a function, method, lambda or block whose
    /// closure is `enclosing`: [`Environment::with_enclosing`], marked so that
    /// a bare assignment to a builtin's name inside the body defines a local.
    pub fn for_call(enclosing: Rc<RefCell<Environment>>) -> Self {
        let mut env = Self::with_enclosing(enclosing);
        env.function_scope = true;
        env
    }

    /// The scope of a call of `func`: [`Environment::for_call`], carrying when
    /// `func` was defined.
    pub fn for_call_of(func: &Function) -> Self {
        let mut env = Self::for_call(func.closure.clone());
        env.def_generation = Some(func.defined_at);
        env
    }

    /// Bind `name` at the root, stamping its birth the first time.
    fn note_birth(&mut self, name: &str) {
        if self.enclosing.is_none() && !self.births.contains_key(name) {
            self.births.insert(name.to_string(), next_generation());
        }
    }

    /// Whether a function defined at `def_generation` may rebind the global
    /// `name` of this root scope: it was bound before the function was.
    fn older_than(&self, name: &str, def_generation: Option<u64>) -> bool {
        match def_generation {
            None => true,
            Some(defined) => self.births.get(name).is_none_or(|born| *born < defined),
        }
    }

    /// Whether the global `name` of the root scope was bound at or after
    /// `generation`: a `def` defined then makes a bare assignment to it a
    /// local of its own.
    pub fn global_born_since(&self, name: &str, generation: u64) -> bool {
        match &self.enclosing {
            Some(enclosing) => enclosing.borrow().global_born_since(name, generation),
            None => !self.older_than(name, Some(generation)),
        }
    }

    /// When the outermost function whose call this scope is in was defined, if
    /// any: what it holds (a block, a nested `def`) is created at each of its
    /// calls, but written with it.
    pub fn enclosing_def_generation(&self) -> Option<u64> {
        let outer = self
            .enclosing
            .as_ref()
            .and_then(|enclosing| enclosing.borrow().enclosing_def_generation());
        outer.or(self.def_generation)
    }

    /// Whether this is the root scope (the globals): a function closed over
    /// it captured no local.
    pub fn is_global(&self) -> bool {
        self.enclosing.is_none()
    }

    pub fn with_enclosing(enclosing: Rc<RefCell<Environment>>) -> Self {
        Self {
            values: AHashMap::with_hasher(map_hasher()),
            consts: AHashMap::with_hasher(map_hasher()),
            enclosing: Some(enclosing),
            data_hash: None,
            inherited: None,
            frozen: false,
            function_scope: false,
            births: AHashMap::with_hasher(map_hasher()),
            def_generation: None,
            lazy_builtins: false,
        }
    }

    /// Create an environment with a data hash for template rendering.
    /// Variables are looked up in the data hash before walking the enclosing chain,
    /// avoiding the need to copy all data fields into the values HashMap.
    pub fn with_enclosing_and_data(
        enclosing: Rc<RefCell<Environment>>,
        data_hash: Rc<RefCell<HashPairs>>,
    ) -> Self {
        Self {
            values: AHashMap::with_hasher(map_hasher()),
            consts: AHashMap::with_hasher(map_hasher()),
            enclosing: Some(enclosing),
            data_hash: Some(data_hash),
            inherited: None,
            frozen: false,
            function_scope: false,
            births: AHashMap::with_hasher(map_hasher()),
            def_generation: None,
            lazy_builtins: false,
        }
    }

    /// Reset this environment for reuse as a function call frame.
    /// Clears locals and constants (keeping HashMap capacity) while preserving
    /// the enclosing-chain pointer, so the cached env can serve another call
    /// of the same function.
    #[inline]
    pub fn reset_for_call(&mut self) {
        self.values.clear();
        self.consts.clear();
    }

    /// Clear this template scope for another render. The enclosing builtins
    /// stay; the map keeps its capacity. `locals` is bound to the new data.
    /// `inherited` is the controller an include reads `@ivars` from past its
    /// data; it is dropped when there is no data hash.
    pub fn reuse_for_template(
        &mut self,
        data_hash: Option<Rc<RefCell<HashPairs>>>,
        inherited: Option<Rc<RefCell<Instance>>>,
        locals: Value,
    ) {
        self.values.clear();
        self.consts.clear();
        self.inherited = if data_hash.is_some() { inherited } else { None };
        self.data_hash = data_hash;
        self.values.insert("locals".to_string(), locals);
    }

    /// Let go of the controller a pooled template scope inherited from: a
    /// scope waiting in the pool must not keep a finished request alive.
    pub fn release_inherited(&mut self) {
        self.inherited = None;
    }

    /// Stop user assignments from writing this scope's bindings.
    ///
    /// For an env every render (or every helper call) on a worker thread
    /// encloses. A bare `name = v` assigns up the scope chain, so a template
    /// `<% type = ... %>` or a helper's `h = s.index_of("#")` overwrote the
    /// builtin for every later render on the worker: the next visitor read
    /// the previous one's value, and every later `h(x)` failed until restart.
    /// Once frozen, `assign` and `append_string` report the name as not found
    /// here (a const still reports `IsConst`), so the assignment defines a
    /// local in the innermost scope instead. `define` / `define_or_update` —
    /// the framework's own writes, such as the helpers' request context —
    /// are unaffected.
    pub fn freeze(&mut self) {
        self.frozen = true;
    }

    /// Resolve the builtins this root scope was not given on first use
    /// ([`resolve_lazy_global`]): a lookup that reaches it and finds nothing
    /// asks the resolver before reporting the name missing.
    pub fn enable_lazy_builtins(&mut self) {
        self.lazy_builtins = true;
    }

    /// Whether this scope, or the root it encloses into, resolves builtins
    /// on first use.
    pub fn has_lazy_builtins(&self) -> bool {
        match &self.enclosing {
            Some(enclosing) => enclosing.borrow().has_lazy_builtins(),
            None => self.lazy_builtins,
        }
    }

    /// Define a new variable in the current scope.
    pub fn define(&mut self, name: String, value: Value) {
        if self.enclosing.is_none() {
            self.note_birth(&name);
        }
        self.values.insert(name, value);
    }

    /// Update an existing variable or define it if not found.
    /// Avoids String allocation for the key when the variable already exists.
    /// Ideal for loop variables that are redefined every iteration.
    #[inline]
    pub fn define_or_update(&mut self, name: &str, value: Value) {
        if let Some(existing) = self.values.get_mut(name) {
            *existing = value;
        } else {
            self.note_birth(name);
            self.values.insert(name.to_string(), value);
        }
    }

    /// Define a constant in the current scope.
    pub fn define_const(&mut self, name: String, value: Value) {
        self.consts.insert(name, value);
    }

    /// Check if a name is a constant.
    pub fn is_const(&self, name: &str) -> bool {
        if self.consts.contains_key(name) {
            return true;
        }
        if let Some(ref enclosing) = self.enclosing {
            return enclosing.borrow().is_const(name);
        }
        false
    }

    /// Get a variable's value, searching up the scope chain.
    /// Consts are checked first so they shadow let variables with the same name.
    /// Data hash (if set) is checked before walking the enclosing chain.
    pub fn get(&self, name: &str) -> Option<Value> {
        // Fast path: most function-call envs have no consts declared locally,
        // so skip the hash lookup entirely when the map is empty. Saves one
        // string hash on every variable access in a hot loop.
        if !self.consts.is_empty() {
            if let Some(value) = self.consts.get(name) {
                return Some(value.clone());
            }
        }
        if let Some(value) = self.values.get(name) {
            return Some(value.clone());
        }
        // Check data hash (template data, avoids copying into values HashMap)
        if let Some(ref hash) = self.data_hash {
            if let Some(value) = hash.borrow().get(&StrKey(name)) {
                return Some(value.clone());
            }
            // An include's inherited `@ivars`, after its own data and before
            // the builtins and helpers, where a copy of them used to sit.
            if let Some(ref controller) = self.inherited {
                if let Some(value) = inherited_field(&controller.borrow(), name) {
                    return Some(value);
                }
            }
        }
        if let Some(ref enclosing) = self.enclosing {
            return enclosing.borrow().get(name);
        }
        if self.lazy_builtins {
            return resolve_lazy_global(name);
        }
        None
    }

    /// Get a constant's value, searching up the scope chain.
    pub fn get_const(&self, name: &str) -> Option<Value> {
        if let Some(value) = self.consts.get(name) {
            return Some(value.clone());
        }
        if let Some(ref enclosing) = self.enclosing {
            return enclosing.borrow().get_const(name);
        }
        None
    }

    /// Append `extra` onto the string bound to `name`, growing that binding's
    /// buffer in place when it is the only owner.
    ///
    /// `SoliStr` (`EcoString`) copies on write: `push_str` mutates the buffer
    /// when the refcount is 1 and otherwise detaches first. A loop of
    /// `buf = buf + "x"` stays linear for the unique case and still leaves a
    /// second variable that aliased `buf` unchanged.
    pub fn append_string(&mut self, name: &str, extra: &str) -> AppendString {
        self.append_string_from(name, extra, false, None)
    }

    fn append_string_from(
        &mut self,
        name: &str,
        extra: &str,
        in_function: bool,
        def_generation: Option<u64>,
    ) -> AppendString {
        if in_function && shadows_builtin_here(self, name) {
            return AppendString::NotFound;
        }
        if !self.consts.is_empty() && self.consts.contains_key(name) {
            return AppendString::IsConst;
        }
        if self.frozen {
            return AppendString::NotFound;
        }
        if self.enclosing.is_none() && !self.older_than(name, def_generation) {
            return AppendString::NotFound;
        }
        if let Some(slot) = self.values.get_mut(name) {
            if let Value::String(text) = slot {
                text.push_str(extra);
            } else {
                return AppendString::NotString;
            }
            return AppendString::Done(self.values.get(name).unwrap().clone());
        }
        // `get` answers from the view's data hash, and then from an include's
        // inherited fields, before the enclosing scope; appending further up
        // would edit a different binding.
        if let Some(ref hash) = self.data_hash {
            if hash.borrow().get(&StrKey(name)).is_some() {
                return AppendString::NotString;
            }
            if let Some(ref controller) = self.inherited {
                if inherited_field(&controller.borrow(), name).is_some() {
                    return AppendString::NotString;
                }
            }
        }
        if let Some(ref enclosing) = self.enclosing {
            return enclosing.borrow_mut().append_string_from(
                name,
                extra,
                in_function || self.function_scope,
                self.def_generation.or(def_generation),
            );
        }
        AppendString::NotFound
    }

    /// Assign to an existing variable, searching up the scope chain.
    /// Returns false if the variable is const.
    ///
    /// From inside a function, method, lambda or block, the builtins at the
    /// root are out of reach: `h = {…}` in an action defines a local `h`
    /// rather than replacing the worker's `h()` for every later request. The
    /// VM's compiler makes the same choice (`Compiler::hoist_locals`).
    pub fn assign(&mut self, name: &str, value: Value) -> AssignResult {
        self.assign_from(name, value, false, None)
    }

    fn assign_from(
        &mut self,
        name: &str,
        value: Value,
        in_function: bool,
        def_generation: Option<u64>,
    ) -> AssignResult {
        if in_function && shadows_builtin_here(self, name) {
            return AssignResult::NotFound;
        }
        if !self.consts.is_empty() && self.consts.contains_key(name) {
            return AssignResult::IsConst;
        }
        if self.frozen {
            return AssignResult::NotFound;
        }
        if self.enclosing.is_none() && !self.older_than(name, def_generation) {
            return AssignResult::NotFound;
        }
        if let Some(slot) = self.values.get_mut(name) {
            *slot = value;
            return AssignResult::Assigned;
        }
        if let Some(ref enclosing) = self.enclosing {
            return enclosing.borrow_mut().assign_from(
                name,
                value,
                in_function || self.function_scope,
                self.def_generation.or(def_generation),
            );
        }
        AssignResult::NotFound
    }

    /// Every name bound in this scope and the scopes around it, template
    /// locals included. Only the "did you mean" search of an
    /// undefined-variable error reads it.
    pub fn collect_names(&self, out: &mut Vec<String>) {
        out.extend(self.values.keys().cloned());
        out.extend(self.consts.keys().cloned());
        if let Some(Ok(data)) = self.data_hash.as_ref().map(|d| d.try_borrow()) {
            for key in data.keys() {
                if let crate::interpreter::value::HashKey::String(s) = key {
                    out.push(s.to_string());
                }
            }
        }
        if let Some(Ok(enclosing)) = self.enclosing.as_ref().map(|e| e.try_borrow()) {
            enclosing.collect_names(out);
        }
    }

    /// [`Environment::collect_names`], one list per scope, innermost first —
    /// for a "did you mean" that prefers a nearer name.
    pub fn collect_name_scopes(&self, out: &mut Vec<Vec<String>>) {
        let mut names: Vec<String> = self.values.keys().cloned().collect();
        names.extend(self.consts.keys().cloned());
        if let Some(Ok(data)) = self.data_hash.as_ref().map(|d| d.try_borrow()) {
            for key in data.keys() {
                if let crate::interpreter::value::HashKey::String(s) = key {
                    names.push(s.to_string());
                }
            }
        }
        out.push(names);
        if let Some(Ok(enclosing)) = self.enclosing.as_ref().map(|e| e.try_borrow()) {
            enclosing.collect_name_scopes(out);
        }
    }

    /// Get all variable names in the current scope (for REPL introspection).
    pub fn get_var_names(&self) -> Vec<String> {
        self.values.keys().cloned().collect()
    }

    /// This scope's own bindings (variables and constants), not its
    /// enclosing scopes'. For the step debugger's Variables view.
    pub fn own_bindings(&self) -> Vec<(String, Value)> {
        self.values
            .iter()
            .chain(self.consts.iter())
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect()
    }

    /// Get the enclosing environment.
    pub fn enclosing(&self) -> Option<Rc<RefCell<Environment>>> {
        self.enclosing.clone()
    }

    /// Get all bindings (variables + constants) from this scope and all enclosing scopes.
    /// Used by VM integration to copy interpreter globals into VM globals.
    pub fn get_all_bindings(&self) -> HashMap<String, Value> {
        let mut all = HashMap::new();
        if let Some(ref enclosing) = self.enclosing {
            all.extend(enclosing.borrow().get_all_bindings());
        }
        all.extend(self.values.clone());
        all.extend(self.consts.clone());
        all
    }

    /// Get all variables from this scope and all enclosing scopes.
    /// Used for debugging (breakpoints).
    pub fn get_all_variables(&self) -> HashMap<String, Value> {
        let mut all_vars = HashMap::new();

        // First get variables from enclosing scopes (so local ones can override)
        if let Some(ref enclosing) = self.enclosing {
            all_vars.extend(enclosing.borrow().get_all_variables());
        }

        // Then add/override with variables from current scope
        all_vars.extend(self.values.clone());

        all_vars
    }
}

/// Strong references `func` holds on `target`: its `closure` field, plus its
/// parked call env (`cached_env`, whose `enclosing` is that same closure)
/// when nothing but the slot owns the parked env.
fn refs_into(func: &Function, target: &Rc<RefCell<Environment>>) -> usize {
    if !Rc::ptr_eq(&func.closure, target) {
        return 0;
    }
    let mut refs = 1;
    if let Ok(slot) = func.cached_env.try_borrow() {
        if let Some(parked) = slot.as_ref() {
            let parked_points_here = Rc::strong_count(parked) == 1
                && parked.try_borrow().is_ok_and(|parked| {
                    parked
                        .enclosing
                        .as_ref()
                        .is_some_and(|up| Rc::ptr_eq(up, target))
                });
            if parked_points_here {
                refs += 1;
            }
        }
    }
    refs
}

/// Break the `env -> binding -> Function -> closure -> env` cycle of a scope
/// that is being abandoned, when — and only when — nothing else can reach it.
///
/// `held_by_caller` is how many strong references the caller itself holds on
/// `env` (the frame that is about to let go of it). Returns `true` when the
/// bindings were dropped.
///
/// This is trial deletion restricted to the one cycle shape the tree-walker
/// creates on its own: a `def` or `fn` evaluated inside a scope captures that
/// scope (`Function.closure` is a strong `Rc`) and is stored back into it.
/// Every strong reference to `env` is accounted for, or nothing happens:
///
/// * A `Function` bound in `env` whose `Rc` count equals the number of times it
///   is bound here is *internal*: no array, hash, instance field, global,
///   return value, thrown value, other scope or Rust frame holds it, since each
///   of those would own one more `Rc`.
/// * An internal function contributes its `closure` (when that is `env`) and
///   its parked call env (only when the slot is that env's sole owner).
/// * One level of block nesting: an internal function whose closure is a
///   scope `inner` directly inside `env` contributes `inner`'s `enclosing`
///   pointer — but only when every strong reference to `inner` is itself one
///   of those internal functions' closures or parked envs.
///
/// If the accounted references plus `held_by_caller` equal `env`'s strong
/// count, every path to `env` runs through `env` itself: the scope is garbage
/// that `Rc` alone cannot free, and clearing it is unobservable. Anything
/// uncounted — a closure that escaped by any route, a function nested inside a
/// collection, a live recursive frame whose scope chain passes through `env`,
/// a borrowed `RefCell` — leaves the count short and the scope untouched.
/// Over-counting is the only way this could be wrong, and every counted
/// reference is a distinct `Rc` verified by pointer identity. No `Weak` to an
/// environment or a `Function` exists in the interpreter, so a strong count of
/// zero outside really means unreachable.
pub fn break_self_cycle(env: &Rc<RefCell<Environment>>, held_by_caller: usize) -> bool {
    let total = Rc::strong_count(env);
    if total <= held_by_caller {
        return false;
    }
    {
        let Ok(scope) = env.try_borrow() else {
            return false;
        };
        // Distinct functions bound here, with how many bindings hold each.
        let mut bound: Vec<(&Rc<Function>, usize)> = Vec::new();
        for value in scope.values.values().chain(scope.consts.values()) {
            if let Value::Function(func) = value {
                match bound.iter_mut().find(|(seen, _)| Rc::ptr_eq(*seen, func)) {
                    Some(entry) => entry.1 += 1,
                    None => bound.push((func, 1)),
                }
            }
        }
        // Borrows only — cloning an `Rc` here would itself skew the counts.
        let internal: Vec<&Rc<Function>> = bound
            .into_iter()
            .filter(|&(func, bindings)| Rc::strong_count(func) == bindings)
            .map(|(func, _)| func)
            .collect();
        if internal.is_empty() {
            return false;
        }

        let mut accounted: usize = internal.iter().map(|&func| refs_into(func, env)).sum();

        let mut inner_scopes: Vec<&Rc<RefCell<Environment>>> = Vec::new();
        for &func in &internal {
            let inner = &func.closure;
            if Rc::ptr_eq(inner, env) || inner_scopes.iter().any(|&seen| Rc::ptr_eq(seen, inner)) {
                continue;
            }
            let directly_inside = inner.try_borrow().is_ok_and(|inner| {
                inner
                    .enclosing
                    .as_ref()
                    .is_some_and(|up| Rc::ptr_eq(up, env))
            });
            if directly_inside {
                inner_scopes.push(inner);
            }
        }
        for inner in inner_scopes {
            let held_internally: usize = internal.iter().map(|&func| refs_into(func, inner)).sum();
            if Rc::strong_count(inner) == held_internally {
                accounted += 1;
            }
        }

        if accounted + held_by_caller != total {
            return false;
        }
    }

    // Move the bindings out and drop them only after the borrow is released:
    // dropping them drops the internal functions, whose closures and parked
    // envs decrement `env`'s count.
    let released = match env.try_borrow_mut() {
        Ok(mut scope) => (
            std::mem::take(&mut scope.values),
            std::mem::take(&mut scope.consts),
        ),
        Err(_) => return false,
    };
    drop(released);
    true
}

/// Drop every binding of a scope its owner is done with, whatever still
/// points at it.
///
/// A global scope is never garbage to `Rc`: each class and function defined
/// there keeps it alive through its methods' closures, so an interpreter
/// dropped with its globals leaks all of them, builtins included. A caller
/// that knows the scope is finished (a spec file the runner has run) empties
/// it here, which breaks those cycles. Unlike [`break_self_cycle`] nothing is
/// proved: a closure that escaped and runs later finds its names gone.
/// Returns false when the scope is borrowed.
pub fn release_bindings(env: &Rc<RefCell<Environment>>) -> bool {
    let released = match env.try_borrow_mut() {
        Ok(mut scope) => (
            std::mem::take(&mut scope.values),
            std::mem::take(&mut scope.consts),
        ),
        Err(_) => return false,
    };
    // Dropped after the borrow ends: a value's drop may reach this scope.
    drop(released);
    true
}

/// [`release_bindings`] for an interpreter's global scope, and for the scopes
/// its classes' methods close over.
///
/// A class nested in a `module` is declared in a scope of its own, which binds
/// the module; the module keeps its nested classes, and their methods close
/// over that scope. That cycle never passes through the global scope, so
/// emptying the global scope alone left every `module` of the app, with all
/// its classes, alive: an app whose code lives in bounded contexts still grew
/// by the size of its code for every spec file. Every class the global scope
/// binds is walked, nested classes included, and each scope its methods close
/// over is emptied — only scopes whose chain leads to `global`, so a scope
/// another interpreter owns is never touched.
pub fn release_global_scope(global: &Rc<RefCell<Environment>>) -> bool {
    let mut owned = OwnedByScope::default();
    {
        let Ok(scope) = global.try_borrow() else {
            return false;
        };
        let mut seen: std::collections::HashSet<*const Class> = std::collections::HashSet::new();
        for value in scope.values.values().chain(scope.consts.values()) {
            if let Value::Class(class) = value {
                collect_class_scopes(class, global, &mut seen, &mut owned);
            }
        }
    }
    // A class's static fields are the other cycle: `static { this.before_action
    // = fn(req) { … } }` stores a lambda on the class that closes over the
    // static block's scope, which binds `this` — the class. Only classes this
    // interpreter declared are emptied (a method of theirs closes over
    // `global`): a class shared with other interpreters keeps its fields.
    for class in &owned.classes {
        let fields = std::mem::take(&mut *class.static_fields.borrow_mut());
        drop(fields);
    }
    for scope in &owned.scopes {
        release_bindings(scope);
    }
    release_bindings(global)
}

/// What [`release_global_scope`] empties besides the global scope itself.
#[derive(Default)]
struct OwnedByScope {
    /// Scopes between the classes' methods and the global scope.
    scopes: Vec<Rc<RefCell<Environment>>>,
    /// Classes declared under the global scope.
    classes: Vec<Rc<Class>>,
}

/// The scopes between `class`'s methods and `global`, for it and its nested
/// classes, and the classes among them `global`'s interpreter declared.
fn collect_class_scopes(
    class: &Rc<Class>,
    global: &Rc<RefCell<Environment>>,
    seen: &mut std::collections::HashSet<*const Class>,
    owned: &mut OwnedByScope,
) {
    if !seen.insert(Rc::as_ptr(class)) {
        return;
    }
    let mut declared_here = false;
    let mut add = |func: &Rc<Function>| {
        // The chain from the method's scope up to `global`, exclusive.
        let mut chain: Vec<Rc<RefCell<Environment>>> = Vec::new();
        let mut current = Some(func.closure.clone());
        while let Some(env) = current {
            if Rc::ptr_eq(&env, global) {
                declared_here = true;
                for scope in chain {
                    if !owned.scopes.iter().any(|known| Rc::ptr_eq(known, &scope)) {
                        owned.scopes.push(scope);
                    }
                }
                return;
            }
            let Ok(borrowed) = env.try_borrow() else {
                return;
            };
            if borrowed.frozen {
                return;
            }
            current = borrowed.enclosing.clone();
            drop(borrowed);
            chain.push(env);
        }
    };
    for func in class.methods.borrow().values() {
        add(func);
    }
    for func in class.static_methods.values() {
        add(func);
    }
    if let Some(constructor) = &class.constructor {
        add(constructor);
    }
    if declared_here {
        owned.classes.push(class.clone());
    }
    let nested: Vec<Rc<Class>> = class.nested_classes.borrow().values().cloned().collect();
    for inner in &nested {
        collect_class_scopes(inner, global, seen, owned);
    }
}

impl Default for Environment {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::interpreter::value::{Class, HashKey};

    fn controller(fields: &[(&str, Value)]) -> Rc<RefCell<Instance>> {
        let class = Rc::new(Class {
            name: "PostsController".to_string(),
            ..Default::default()
        });
        let mut instance = Instance::new(class);
        for (name, value) in fields {
            instance.fields.insert((*name).into(), value.clone());
        }
        Rc::new(RefCell::new(instance))
    }

    fn data(pairs: &[(&str, Value)]) -> Rc<RefCell<HashPairs>> {
        let mut map = HashPairs::default();
        for (key, value) in pairs {
            map.insert(HashKey::String((*key).into()), value.clone());
        }
        Rc::new(RefCell::new(map))
    }

    /// An include reads its data, then its controller's fields, then the
    /// scope it encloses. The request plumbing is not inherited.
    #[test]
    fn an_include_reads_its_data_then_the_controller_fields() {
        let mut builtins = Environment::new();
        builtins.define("helper".to_string(), Value::Int(1));
        builtins.define("title".to_string(), Value::Int(2));
        builtins.define("params".to_string(), Value::Int(3));
        let mut scope = Environment::with_enclosing(Rc::new(RefCell::new(builtins)));
        let fields = controller(&[
            ("title", Value::String("Posts".into())),
            ("post", Value::String("from @post".into())),
            ("params", Value::String("the request's".into())),
            ("_internal", Value::Int(7)),
        ]);
        let locals = data(&[("post", Value::String("passed".into()))]);
        scope.reuse_for_template(Some(locals), Some(fields), Value::Null);

        assert_eq!(scope.get("post"), Some(Value::String("passed".into())));
        assert_eq!(scope.get("title"), Some(Value::String("Posts".into())));
        assert_eq!(scope.get("_internal"), Some(Value::Int(7)));
        assert_eq!(scope.get("helper"), Some(Value::Int(1)));
        assert_eq!(scope.get("params"), Some(Value::Int(3)));
        assert_eq!(scope.get("absent"), None);

        // `title += "!"` reads the field and binds a local: it never appends
        // into the builtins' `title`, nor into the controller's.
        assert!(matches!(
            scope.append_string("title", "!"),
            AppendString::NotString
        ));

        scope.release_inherited();
        assert_eq!(scope.get("title"), Some(Value::Int(2)));
    }

    /// Without a data hash (a partial given a non-hash context) nothing is
    /// inherited, as no `@ivar` was ever copied into such a render.
    #[test]
    fn a_scope_without_data_inherits_nothing() {
        let mut scope = Environment::new();
        let fields = controller(&[("title", Value::String("Posts".into()))]);
        scope.reuse_for_template(None, Some(fields), Value::Null);
        assert_eq!(scope.get("title"), None);
    }
}

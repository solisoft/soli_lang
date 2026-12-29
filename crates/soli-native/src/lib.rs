//! Native typed kernels compiled with Cranelift.

pub mod eligibility;
pub mod ir;
#[cfg(feature = "native")]
mod jit;
#[cfg(feature = "native")]
mod lower;

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::OnceLock;

pub(crate) use soli_syntax::ast;

use ast::{FunctionDecl, MethodDecl, Program};
use ir::Ty;

pub use eligibility::Names;

/// Marshalling between the host runtime's value type and Cranelift's raw 64-bit
/// kernel slots (`Int`, `Float`, `Bool`), and the arrays lent to a kernel.
///
/// # Safety
/// `CELLS` must describe how the type is laid out: generated code reads and
/// writes the cells of [`NativeValue::cells`] by it.
pub unsafe trait NativeValue: Sized + Clone {
    const CELLS: CellLayout;
    /// The slot of a scalar of type `ty`; `None` for any other value.
    fn to_native_bits(&self, ty: Ty) -> Option<u64>;
    fn from_native_bits(ty: Ty, bits: u64) -> Self;
    /// The cells of an array; `None` for any other value.
    fn cells(&self) -> Option<&RefCell<Vec<Self>>>;
}

/// How the host's value type is laid out in memory, for the cells of an array.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CellLayout {
    /// The size of a value.
    pub stride: usize,
    /// Where the byte is that says which kind of value it is.
    pub tag: usize,
    pub int: Payload,
    pub float: Payload,
    pub bool: Payload,
}

/// One kind of scalar in a cell: its tag, and where its number starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Payload {
    pub tag: u8,
    pub offset: usize,
}

impl CellLayout {
    /// The payload of a cell of the scalar type `ty`.
    pub fn payload(&self, ty: Ty) -> Payload {
        match ty {
            Ty::Float => self.float,
            Ty::Bool => self.bool,
            _ => self.int,
        }
    }
}

/// What the engine that runs a program enforces, which its kernels enforce
/// too.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub max_depth: i64,
    /// The longest range a block walks (`SOLI_MAX_RANGE_LEN`).
    pub max_range: i64,
    pub cells: CellLayout,
    /// Tells (not 0) that the running call has used up its time, when the
    /// engine limits it: a kernel asks now and then, and declines. `None`
    /// leaves the question out of the machine code.
    pub out_of_time: Option<extern "C" fn() -> u32>,
}

/// What the engine's names are bound to at the moment of a call.
pub trait Bindings {
    /// The kernel of the function the global `name` holds.
    fn function(&self, name: &str) -> Option<KernelId>;
    /// The kernel `class.name(…)` reaches, `class` being a global.
    fn static_method(&self, class: &str, name: &str) -> Option<KernelId>;
    fn is_global(&self, name: &str) -> bool;
}

/// The object a method kernel is called on.
pub trait Receiver<V> {
    fn field(&self, name: &str) -> Option<V>;
    fn set_field(&self, name: &str, value: V);
    /// The kernel of the method `name` resolves to on this object.
    fn method(&self, name: &str) -> Option<KernelId>;
}

/// Why a kernel handed a call back to its engine. The code is what generated
/// code stores in `KernelCtx::reason`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum Decline {
    Overflow = 1,
    DivisionByZero = 2,
    Depth = 3,
    FellThrough = 4,
    /// Not generated code: the arguments did not have the declared types.
    Arguments = 5,
    /// Not generated code: a kernel it calls is no longer what the name is
    /// bound to.
    Rebound = 6,
    /// An index outside its array.
    Bounds = 7,
    /// A cell that does not hold what the array's type says.
    Cell = 8,
    /// A range longer than `SOLI_MAX_RANGE_LEN`.
    RangeLength = 9,
    /// Not generated code: a field is missing or holds something else.
    Fields = 10,
    /// The call has used up its time (`Limits::out_of_time`).
    OutOfTime = 11,
}

impl Decline {
    #[cfg(feature = "native")]
    fn from_code(code: u32) -> Decline {
        match code {
            1 => Decline::Overflow,
            2 => Decline::DivisionByZero,
            3 => Decline::Depth,
            5 => Decline::Arguments,
            6 => Decline::Rebound,
            7 => Decline::Bounds,
            8 => Decline::Cell,
            9 => Decline::RangeLength,
            10 => Decline::Fields,
            11 => Decline::OutOfTime,
            _ => Decline::FellThrough,
        }
    }

    pub fn describe(self) -> &'static str {
        match self {
            Decline::Overflow => "integer overflow",
            Decline::DivisionByZero => "division by zero",
            Decline::Depth => "call depth limit",
            Decline::FellThrough => "no value returned",
            Decline::Arguments => "argument of another type",
            Decline::Rebound => "a function it calls is not defined, or was redefined",
            Decline::Bounds => "index outside the array",
            Decline::Cell => "an array cell of another type",
            Decline::RangeLength => "range longer than SOLI_MAX_RANGE_LEN",
            Decline::Fields => "a field of another type",
            Decline::OutOfTime => "the request's time is up",
        }
    }
}

static DISABLED_BY_FLAG: AtomicBool = AtomicBool::new(false);

/// Whether kernels are compiled at all: on unless `SOLI_NATIVE` says
/// `0`/`off`/`false`/`no`, or [`set_enabled`] turned them off.
pub fn enabled() -> bool {
    if !cfg!(feature = "native") || DISABLED_BY_FLAG.load(Ordering::Relaxed) {
        return false;
    }
    static FROM_ENV: OnceLock<bool> = OnceLock::new();
    *FROM_ENV.get_or_init(|| {
        !matches!(
            soli_platform::env::var("SOLI_NATIVE")
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase()
                .as_str(),
            "0" | "off" | "false" | "no"
        )
    })
}

/// `--no-native`, and the tests' way to compare against the engines alone.
pub fn set_enabled(on: bool) {
    DISABLED_BY_FLAG.store(!on, Ordering::Relaxed);
}

/// `SOLI_NATIVE_LOG`: 0 silent, 1 decisions, 2 decisions and IR.
pub fn log_level() -> u8 {
    static LEVEL: AtomicU8 = AtomicU8::new(u8::MAX);
    let level = LEVEL.load(Ordering::Relaxed);
    if level != u8::MAX {
        return level;
    }
    let parsed = soli_platform::env::var("SOLI_NATIVE_LOG")
        .ok()
        .and_then(|v| v.trim().parse::<u8>().ok())
        .unwrap_or(0);
    LEVEL.store(parsed, Ordering::Relaxed);
    parsed
}

/// The identity of one kernel, cheap to compare: the set's address and the
/// kernel's index in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KernelId(usize, u32);

#[cfg(not(feature = "native"))]
pub use disabled_impl::*;
#[cfg(feature = "native")]
pub use enabled_impl::*;

#[cfg(feature = "native")]
mod enabled_impl {
    use std::cell::RefMut;
    use std::collections::HashMap;
    use std::sync::Arc;

    use super::eligibility::{MAX_ARGS, MAX_FIELDS};
    use super::ir::{Home, KField, KFunc};
    use super::jit::{ArrayRec, Entry, Jit, KernelCtx};
    use super::*;

    struct KernelInfo {
        name: String,
        params: Vec<Ty>,
        ret: Ty,
        /// Whether it belongs to a class, and so needs a receiver.
        method: bool,
        /// Whether it takes scalars only, has no receiver and returns a
        /// scalar: nothing is lent to it.
        scalar: bool,
        /// Whether a call from the VM gains from it.
        worth_entering: bool,
        uses_builtins: bool,
        /// The kernels it can reach, by the name each is called by.
        functions: Vec<(String, u32)>,
        methods: Vec<(String, u32)>,
        /// The statics among them, with their class.
        statics: Vec<(String, String, u32)>,
        /// The class a static must be called on, when it calls another as its
        /// own (`@other(x)`): a subclass may have a method of that name.
        receiver_class: Option<String>,
        /// Methods called without `@`, which a global of the name would hide.
        implicit: Vec<String>,
        /// The fields it can reach: their place in the table, and whether it
        /// can write them.
        fields: Vec<(usize, KField, bool)>,
        entry: Entry,
        decline_logged: AtomicBool,
    }

    struct Inner {
        kernels: Vec<KernelInfo>,
        by_decl: HashMap<usize, u32>,
        _jit: Jit,
    }

    /// The kernels compiled for one program.
    #[derive(Clone)]
    pub struct KernelSet {
        inner: Arc<Inner>,
    }

    impl std::fmt::Debug for KernelSet {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "KernelSet({} kernels)", self.inner.kernels.len())
        }
    }

    /// A handle on one kernel, carried by the function value it accelerates.
    #[derive(Clone)]
    pub struct KernelRef {
        inner: Arc<Inner>,
        idx: u32,
    }

    impl std::fmt::Debug for KernelRef {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(
                f,
                "KernelRef({})",
                self.inner.kernels[self.idx as usize].name
            )
        }
    }

    impl KernelSet {
        pub fn for_decl(&self, decl: &FunctionDecl) -> Option<KernelRef> {
            self.at(decl as *const FunctionDecl as usize)
        }

        pub fn for_method(&self, decl: &MethodDecl) -> Option<KernelRef> {
            self.at(decl as *const MethodDecl as usize)
        }

        fn at(&self, address: usize) -> Option<KernelRef> {
            self.inner.by_decl.get(&address).map(|idx| KernelRef {
                inner: self.inner.clone(),
                idx: *idx,
            })
        }

        pub fn len(&self) -> usize {
            self.inner.kernels.len()
        }

        pub fn is_empty(&self) -> bool {
            self.inner.kernels.is_empty()
        }
    }

    impl KernelRef {
        pub fn id(&self) -> KernelId {
            KernelId(Arc::as_ptr(&self.inner) as usize, self.idx)
        }

        fn info(&self) -> &KernelInfo {
            &self.inner.kernels[self.idx as usize]
        }

        pub fn name(&self) -> &str {
            &self.info().name
        }

        /// Whether the VM should try this kernel: lending an object and its
        /// arrays costs more than a short method without a loop saves. Such a
        /// kernel still serves the kernels that call it.
        #[inline]
        pub fn worth_entering(&self) -> bool {
            self.info().worth_entering
        }

        /// Whether it is a method of an object ([`Self::try_method`]), not a
        /// function or a static ([`Self::try_call`]).
        #[inline]
        pub fn needs_receiver(&self) -> bool {
            self.info().method
        }

        /// The class a static has to be called on, itself and not a subclass:
        /// the engine must not call the kernel otherwise.
        #[inline]
        pub fn receiver_class(&self) -> Option<&str> {
            self.info().receiver_class.as_deref()
        }

        /// Whether it relies on a builtin method of Array, Int or Range: the
        /// engine must not call it once the program has redefined one.
        #[inline]
        pub fn uses_builtins(&self) -> bool {
            self.info().uses_builtins
        }

        /// Run the kernel of a function or a static on `args`. `None` means
        /// *declined*.
        #[inline]
        pub fn try_call<V: NativeValue>(
            &self,
            args: &[V],
            depth: usize,
            bindings: &impl Bindings,
        ) -> Option<V> {
            let info = self.info();
            if info.method {
                return self.declined(Decline::Arguments);
            }
            if !info.scalar {
                return self.lend_and_run(args, depth, bindings, None);
            }
            if args.len() != info.params.len() || args.len() > MAX_ARGS {
                return self.declined(Decline::Arguments);
            }
            let mut slots = [0u64; MAX_ARGS];
            for (i, (arg, &ty)) in args.iter().zip(&info.params).enumerate() {
                match arg.to_native_bits(ty) {
                    Some(bits) => slots[i] = bits,
                    None => return self.declined(Decline::Arguments),
                }
            }
            if !self.callees_are_bound(bindings) {
                return self.declined(Decline::Rebound);
            }
            match self.enter(depth, std::ptr::null_mut(), &slots) {
                Ok(out) => Some(V::from_native_bits(info.ret, out)),
                Err(why) => self.declined(why),
            }
        }

        /// Run a method's kernel on `args` for `receiver`. `None` means
        /// *declined*, and then neither the object nor an array has changed.
        pub fn try_method<V: NativeValue>(
            &self,
            args: &[V],
            depth: usize,
            bindings: &impl Bindings,
            receiver: &dyn Receiver<V>,
        ) -> Option<V> {
            let same = |(name, idx): &(String, u32)| {
                receiver.method(name) == Some(KernelId(Arc::as_ptr(&self.inner) as usize, *idx))
            };
            if !self.info().methods.iter().all(same) {
                return self.declined(Decline::Rebound);
            }
            self.lend_and_run(args, depth, bindings, Some(receiver))
        }

        /// Whether every function and static it reaches is still the kernel it
        /// was compiled to call.
        #[inline]
        fn callees_are_bound(&self, bindings: &impl Bindings) -> bool {
            let info = self.info();
            let set = Arc::as_ptr(&self.inner) as usize;
            let functions = &info.functions;
            functions
                .iter()
                .all(|(name, idx)| bindings.function(name) == Some(KernelId(set, *idx)))
                && info.statics.iter().all(|(class, name, idx)| {
                    bindings.static_method(class, name) == Some(KernelId(set, *idx))
                })
                && !info.implicit.iter().any(|name| bindings.is_global(name))
        }

        #[inline]
        fn enter(
            &self,
            depth: usize,
            fields: *mut u64,
            slots: &[u64; MAX_ARGS],
        ) -> Result<u64, Decline> {
            if depth >= i64::MAX as usize {
                return Err(Decline::Depth);
            }
            let mut ctx = KernelCtx::default();
            let mut out = 0u64;
            // SAFETY: `entry` is a finalized trampoline of this set, which
            // `self.inner` keeps alive. It reads `info.params.len()` slots
            // from `slots` (at most `MAX_ARGS`, which eligibility enforces),
            // writes 8 bytes at `out`, and writes `ctx` through the pointer;
            // all three outlive the call. A method's kernel also reads and
            // writes the table at `fields`, which `lend_and_run` provides.
            unsafe {
                (self.info().entry)(&mut ctx, depth as i64, fields, slots.as_ptr(), &mut out);
            }
            if ctx.status != 0 {
                return Err(Decline::from_code(ctx.reason));
            }
            Ok(out)
        }

        /// The general call: arrays are lent for its duration, and the fields
        /// of the receiver copied in, then out when it succeeds.
        fn lend_and_run<V: NativeValue>(
            &self,
            args: &[V],
            depth: usize,
            bindings: &impl Bindings,
            receiver: Option<&dyn Receiver<V>>,
        ) -> Option<V> {
            let info = self.info();
            if args.len() != info.params.len() || args.len() > MAX_ARGS {
                return self.declined(Decline::Arguments);
            }
            if !self.callees_are_bound(bindings) {
                return self.declined(Decline::Rebound);
            }
            let mut held = Vec::with_capacity(info.fields.len());
            for (_, field, _) in &info.fields {
                match receiver.and_then(|receiver| receiver.field(&field.name)) {
                    Some(value) => held.push(value),
                    None => return self.declined(Decline::Fields),
                }
            }

            let mut lent = Lent::with_capacity(args.len() + held.len());
            let mut slots = [Slot::Bits(0); MAX_ARGS];
            for (slot, (arg, &ty)) in slots.iter_mut().zip(args.iter().zip(&info.params)) {
                match lent.slot(arg, ty) {
                    Some(filled) => *slot = filled,
                    None => return self.declined(Decline::Arguments),
                }
            }
            let mut table = [Slot::Bits(0); MAX_FIELDS];
            for ((place, field, _), value) in info.fields.iter().zip(&held) {
                match lent.slot(value, field.ty) {
                    Some(filled) => table[*place] = filled,
                    None => return self.declined(Decline::Fields),
                }
            }

            // Every record is in place: their addresses hold from here on.
            let base = lent.recs.as_mut_ptr();
            let address = |slot: Slot| match slot {
                Slot::Bits(bits) => bits,
                Slot::Array(i) => base.wrapping_add(i) as u64,
            };
            let slots = slots.map(address);
            let mut table = table.map(address);
            let result = self.enter(depth, table.as_mut_ptr(), &slots);
            let out = match result {
                Ok(out) => out,
                Err(why) => {
                    for rec in &mut lent.recs {
                        rec.undo();
                    }
                    return self.declined(why);
                }
            };
            let value = if info.ret.is_array() {
                // One of the arrays lent: a kernel never makes one.
                let i = (out as usize - base as usize) / std::mem::size_of::<ArrayRec>();
                lent.arrays.get(i).map(|array| (*array).clone())
            } else {
                Some(V::from_native_bits(info.ret, out))
            };
            drop(lent);
            if let Some(receiver) = receiver {
                for (place, field, written) in &info.fields {
                    if *written {
                        receiver
                            .set_field(&field.name, V::from_native_bits(field.ty, table[*place]));
                    }
                }
            }
            value
        }

        #[cold]
        fn declined<V>(&self, why: Decline) -> Option<V> {
            let info = self.info();
            if log_level() >= 1 && !info.decline_logged.swap(true, Ordering::Relaxed) {
                eprintln!(
                    "native: {} declined ({}) — running it interpreted (logged once)",
                    info.name,
                    why.describe()
                );
            }
            None
        }
    }

    /// What goes in a kernel's 8-byte slot: a scalar, or the address of a
    /// record not placed yet.
    #[derive(Clone, Copy)]
    enum Slot {
        Bits(u64),
        Array(usize),
    }

    /// The arrays lent to one call, borrowed until it is over. An array that
    /// comes in twice (two arguments, an argument and a field) has one record,
    /// so its writes are seen under both names and undone once.
    struct Lent<'a, V> {
        /// Its capacity never grows: generated code holds the addresses.
        recs: Vec<ArrayRec>,
        arrays: Vec<&'a V>,
        guards: Vec<RefMut<'a, Vec<V>>>,
    }

    impl<'a, V: NativeValue> Lent<'a, V> {
        fn with_capacity(most: usize) -> Self {
            Self {
                recs: Vec::with_capacity(most),
                arrays: Vec::with_capacity(most),
                guards: Vec::with_capacity(most),
            }
        }

        /// The slot of `value` as a `ty`; `None` when it is something else.
        fn slot(&mut self, value: &'a V, ty: Ty) -> Option<Slot> {
            if !ty.is_array() {
                return value.to_native_bits(ty).map(Slot::Bits);
            }
            let cells = value.cells()?;
            let known = self.arrays.iter().position(|array| {
                array
                    .cells()
                    .is_some_and(|other| std::ptr::eq(other, cells))
            });
            if let Some(i) = known {
                return Some(Slot::Array(i));
            }
            let mut guard = cells.try_borrow_mut().ok()?;
            // SAFETY: the vector holds `len` values of `stride` bytes, and the
            // guard, kept until after the call, is the only way to them.
            let rec =
                unsafe { ArrayRec::new(guard.as_mut_ptr().cast(), guard.len(), V::CELLS.stride) };
            self.recs.push(rec);
            self.arrays.push(value);
            self.guards.push(guard);
            Some(Slot::Array(self.recs.len() - 1))
        }
    }

    /// Analyse `program` and compile its kernels. `None` when the tier is off,
    /// when nothing qualifies, or when the host cannot run generated code.
    pub fn analyze_and_compile_with_limits(
        program: &Program,
        names: &Names<'_>,
        limits: Limits,
    ) -> Option<KernelSet> {
        if !enabled() {
            return None;
        }
        let level = log_level();
        let analysis = super::eligibility::analyze(program, names);
        if level >= 1 {
            for refusal in &analysis.refusals {
                eprintln!(
                    "native: {} (line {}) refused — {}",
                    refusal.name, refusal.line, refusal.reason
                );
            }
        }
        let funcs = analysis.funcs;
        let decls = analysis.decls;
        if funcs.is_empty() {
            return None;
        }

        let reach = transitive_deps(&funcs);
        let compiled = match super::jit::compile(&funcs, &reach, limits, level >= 2) {
            Ok(compiled) => compiled,
            Err(why) => {
                if level >= 1 {
                    eprintln!("native: no kernels — {why}");
                }
                return None;
            }
        };

        let recursive = |k: u32| {
            let callees = &funcs[k as usize].callees;
            callees
                .iter()
                .any(|callee| reach[*callee as usize].contains(&k))
        };
        let loops = |k: u32| funcs[k as usize].has_loop || recursive(k);
        let mut kernels = Vec::with_capacity(funcs.len());
        let mut by_decl = HashMap::with_capacity(funcs.len());
        for (i, func) in funcs.iter().enumerate() {
            if level >= 1 {
                let params: Vec<&str> = func.params.iter().map(|t| t.name()).collect();
                eprintln!(
                    "native: {}({}) -> {} compiled (line {})",
                    func.name,
                    params.join(", "),
                    func.ret.name(),
                    func.line
                );
            }
            if level >= 2 {
                eprintln!("{}", compiled.ir[i]);
            }
            by_decl.insert(decls[i].address(), i as u32);
            let (mut functions, mut methods, mut statics) = (Vec::new(), Vec::new(), Vec::new());
            for k in &reach[i] {
                let name = decls[*k as usize].name().to_string();
                match funcs[*k as usize].home {
                    Home::TopLevel => functions.push((name, *k)),
                    Home::Instance(_) => methods.push((name, *k)),
                    // The kernel itself is whatever the engine called, unless
                    // it comes back to itself by name.
                    Home::Static(_) if *k as usize == i && !recursive(*k) => {}
                    Home::Static(class) => {
                        let class = analysis.classes[class as usize].name.clone();
                        statics.push((class, name, *k));
                    }
                }
            }
            let receiver_class = match func.home {
                Home::Static(class) if func.calls_own => {
                    Some(analysis.classes[class as usize].name.clone())
                }
                _ => None,
            };
            let reached = || reach[i].iter().map(|k| &funcs[*k as usize]);
            let class_fields = func
                .class()
                .map_or(&[][..], |class| &analysis.classes[class as usize].fields);
            let fields = class_fields
                .iter()
                .enumerate()
                .filter(|(n, _)| reached().any(|f| f.reads.contains(&(*n as u32))))
                .map(|(n, field)| {
                    let written = reached().any(|f| f.writes.contains(&(n as u32)));
                    (n, field.clone(), written)
                })
                .collect();
            let method = func.class().is_some();
            kernels.push(KernelInfo {
                name: func.name.clone(),
                params: func.params.clone(),
                ret: func.ret,
                method,
                scalar: !method
                    && !func.ret.is_array()
                    && !func.params.iter().any(|t| t.is_array()),
                worth_entering: !method || reach[i].iter().any(|k| loops(*k)),
                uses_builtins: reached().any(|f| f.uses_builtins),
                functions,
                methods,
                statics,
                receiver_class,
                implicit: reached().flat_map(|f| f.implicit.iter().cloned()).collect(),
                fields,
                entry: compiled.entries[i],
                decline_logged: AtomicBool::new(false),
            });
        }
        if level >= 1 {
            eprintln!(
                "native: {} kernel(s) compiled in {:.2} ms",
                kernels.len(),
                compiled.elapsed_ms
            );
        }
        Some(KernelSet {
            inner: Arc::new(Inner {
                kernels,
                by_decl,
                _jit: compiled.jit,
            }),
        })
    }

    /// For each kernel, those it can reach by calling, itself included.
    fn transitive_deps(funcs: &[KFunc]) -> Vec<Vec<u32>> {
        (0..funcs.len())
            .map(|start| {
                let mut seen = vec![false; funcs.len()];
                let mut stack = vec![start as u32];
                let mut out = Vec::new();
                while let Some(k) = stack.pop() {
                    if std::mem::replace(&mut seen[k as usize], true) {
                        continue;
                    }
                    out.push(k);
                    stack.extend(funcs[k as usize].callees.iter().copied());
                }
                out
            })
            .collect()
    }
}

#[cfg(not(feature = "native"))]
mod disabled_impl {
    use super::*;

    /// Without the `native` feature no kernel exists; these types only keep
    /// the call sites compiling.
    #[derive(Debug, Clone)]
    pub struct KernelSet(std::convert::Infallible);

    #[derive(Debug, Clone)]
    pub struct KernelRef(std::convert::Infallible);

    impl KernelSet {
        pub fn for_decl(&self, _decl: &FunctionDecl) -> Option<KernelRef> {
            match self.0 {}
        }
        pub fn for_method(&self, _decl: &MethodDecl) -> Option<KernelRef> {
            match self.0 {}
        }
        pub fn len(&self) -> usize {
            match self.0 {}
        }
        pub fn is_empty(&self) -> bool {
            match self.0 {}
        }
    }

    impl KernelRef {
        pub fn id(&self) -> KernelId {
            match self.0 {}
        }
        pub fn name(&self) -> &str {
            match self.0 {}
        }
        pub fn worth_entering(&self) -> bool {
            match self.0 {}
        }
        pub fn needs_receiver(&self) -> bool {
            match self.0 {}
        }
        pub fn receiver_class(&self) -> Option<&str> {
            match self.0 {}
        }
        pub fn uses_builtins(&self) -> bool {
            match self.0 {}
        }
        pub fn try_call<V: NativeValue>(
            &self,
            _args: &[V],
            _depth: usize,
            _bindings: &impl Bindings,
        ) -> Option<V> {
            match self.0 {}
        }
        pub fn try_method<V: NativeValue>(
            &self,
            _args: &[V],
            _depth: usize,
            _bindings: &impl Bindings,
            _receiver: &dyn Receiver<V>,
        ) -> Option<V> {
            match self.0 {}
        }
    }

    pub fn analyze_and_compile_with_limits(
        _program: &Program,
        _names: &Names<'_>,
        _limits: Limits,
    ) -> Option<KernelSet> {
        None
    }
}

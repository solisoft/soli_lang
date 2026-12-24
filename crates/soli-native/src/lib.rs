//! Native typed kernels compiled with Cranelift.

pub mod eligibility;
pub mod ir;
#[cfg(feature = "native")]
mod jit;
#[cfg(feature = "native")]
mod lower;

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::OnceLock;

pub(crate) use soli_syntax::ast;

use ast::{FunctionDecl, Program};
use ir::Ty;

/// Marshalling between the host runtime's value type and Cranelift's raw 64-bit
/// kernel slots (`Int`, `Float`, `Bool`).
pub trait NativeValue: Sized {
    fn to_native_bits(&self, ty: Ty) -> Option<u64>;
    fn from_native_bits(ty: Ty, bits: u64) -> Self;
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
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    use super::eligibility::MAX_ARGS;
    use super::ir::Ty;
    use super::jit::{Entry, Jit, KernelCtx};
    use super::*;

    struct KernelInfo {
        name: String,
        params: Vec<Ty>,
        ret: Ty,
        deps: Vec<(String, u32)>,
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
            let key = decl as *const FunctionDecl as usize;
            self.inner.by_decl.get(&key).map(|idx| KernelRef {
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

        pub fn name(&self) -> &str {
            &self.inner.kernels[self.idx as usize].name
        }

        /// Run the kernel on `args`. `None` means *declined*.
        #[inline]
        pub fn try_call<V: NativeValue>(
            &self,
            args: &[V],
            depth: usize,
            bound: impl Fn(&str) -> Option<KernelId>,
        ) -> Option<V> {
            let info = &self.inner.kernels[self.idx as usize];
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
            let set = Arc::as_ptr(&self.inner) as usize;
            for (name, idx) in &info.deps {
                if bound(name) != Some(KernelId(set, *idx)) {
                    return self.declined(Decline::Rebound);
                }
            }

            if depth >= i64::MAX as usize {
                return self.declined(Decline::Depth);
            }
            let mut ctx = KernelCtx::default();
            let mut out = 0u64;
            // SAFETY: `entry` is a finalized trampoline of this set, which
            // `self.inner` keeps alive. It reads `info.params.len()` slots
            // from `slots` (checked above to fit), writes 8 bytes at `out`,
            // and writes `ctx` through the pointer; all three outlive the
            // call.
            unsafe {
                (info.entry)(&mut ctx, depth as i64, slots.as_ptr(), &mut out);
            }
            if ctx.status != 0 {
                return self.declined(Decline::from_code(ctx.reason));
            }
            Some(V::from_native_bits(info.ret, out))
        }

        #[cold]
        fn declined<V>(&self, why: Decline) -> Option<V> {
            let info = &self.inner.kernels[self.idx as usize];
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

    /// Analyse `program` and compile its kernels. `None` when the tier is off,
    /// when nothing qualifies, or when the host cannot run generated code.
    pub fn analyze_and_compile_with_depth(
        program: &Program,
        is_builtin: &dyn Fn(&str) -> bool,
        max_depth: i64,
    ) -> Option<KernelSet> {
        if !enabled() {
            return None;
        }
        let level = log_level();
        let analysis = super::eligibility::analyze(program, is_builtin);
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

        let compiled = match super::jit::compile(&funcs, max_depth, level >= 2) {
            Ok(compiled) => compiled,
            Err(why) => {
                if level >= 1 {
                    eprintln!("native: no kernels — {why}");
                }
                return None;
            }
        };

        let deps = transitive_deps(&funcs);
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
            by_decl.insert(decls[i] as *const FunctionDecl as usize, i as u32);
            kernels.push(KernelInfo {
                name: func.name.clone(),
                params: func.params.clone(),
                ret: func.ret,
                deps: deps[i]
                    .iter()
                    .map(|d| (funcs[*d as usize].name.clone(), *d))
                    .collect(),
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

    fn transitive_deps(funcs: &[super::ir::KFunc]) -> Vec<Vec<u32>> {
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
        pub fn try_call<V: NativeValue>(
            &self,
            _args: &[V],
            _depth: usize,
            _bound: impl Fn(&str) -> Option<KernelId>,
        ) -> Option<V> {
            match self.0 {}
        }
    }

    pub fn analyze_and_compile_with_depth(
        _program: &Program,
        _is_builtin: &dyn Fn(&str) -> bool,
        _max_depth: i64,
    ) -> Option<KernelSet> {
        None
    }
}

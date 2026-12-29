//! The JIT module that owns the machine code, and the per-kernel entry
//! trampolines the engines call through.
//!
//! All of the `unsafe` of the native tier lives here: building a callable
//! from a code pointer, and handing raw pointers to generated code.

use web_time::Instant;

use cranelift_codegen::ir::{types, AbiParam, InstBuilder, MemFlagsData, UserFuncName};
use cranelift_codegen::settings::{self, Configurable};
use cranelift_codegen::Context;
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{default_libcall_names, FuncId, Linkage, Module};

use std::mem::MaybeUninit;

use super::ir::{KFunc, Ty};
use super::lower::{kernel_signature, Helpers, Kernels, Lowerer, TURNS_PER_CHECK};
use super::Limits;

/// What a kernel reports besides its value. Generated code writes it through
/// the pointer each kernel receives first; `lower::CTX_STATUS`,
/// `lower::CTX_REASON` and `lower::CTX_TURNS` are the field offsets.
#[repr(C)]
pub struct KernelCtx {
    /// 0: the value is good. 1: declined.
    pub status: u32,
    /// A [`super::Decline`] code when declined.
    pub reason: u32,
    /// The turns left before the next look at the clock.
    pub turns: u32,
}

impl Default for KernelCtx {
    fn default() -> Self {
        Self {
            status: 0,
            reason: 0,
            turns: TURNS_PER_CHECK,
        }
    }
}

/// `t(ctx, depth, fields, args, out)`: loads the arguments from `args` (one
/// 8-byte slot each), calls the kernel, and stores its value at `out`.
/// `fields` is the receiver's fields, null for a function.
pub type Entry = unsafe extern "C" fn(*mut KernelCtx, i64, *mut u64, *const u64, *mut u64);

/// An array lent to a kernel. Generated code holds its address and reads the
/// first three fields at `lower::REC_CELLS`, `REC_LEN` and `REC_JOURNAL`.
///
/// A kernel writes the caller's cells in place, and still leaves no trace when
/// it declines: each write is journaled first, until the journal would cost
/// more than a copy of the array as it was; from then on writes are free. So
/// what a call spends on undoing follows what it writes, not the array's size.
#[repr(C)]
pub struct ArrayRec {
    cells: *mut MaybeUninit<u8>,
    len: i64,
    /// Not 0 while writes must be journaled.
    journal: i64,
    stride: usize,
    /// The places written, in order, and the bytes each cell had.
    places: Vec<usize>,
    bytes: Vec<MaybeUninit<u8>>,
    /// Whether `bytes` is the whole array as the call found it, rather than
    /// the cells of `places`.
    copied: bool,
}

impl ArrayRec {
    /// # Safety
    /// `cells` must point to `len` cells of `stride` bytes that nothing else
    /// reads or writes until the record is dropped.
    pub unsafe fn new(cells: *mut MaybeUninit<u8>, len: usize, stride: usize) -> Self {
        Self {
            cells,
            len: len as i64,
            journal: 1,
            stride,
            places: Vec::new(),
            bytes: Vec::new(),
            copied: false,
        }
    }

    /// Remember the cell at `place` before it is written.
    fn note(&mut self, place: usize) {
        /// A journaled write costs about what copying this many cells does.
        const CELLS_PER_WRITE: usize = 16;
        let len = self.len as usize;
        if (self.places.len() + 1) * CELLS_PER_WRITE < len {
            // SAFETY: generated code checked `place` against `len`, so the
            // cell is one of the array's (`new`).
            let cell = unsafe {
                std::slice::from_raw_parts(self.cells.add(place * self.stride), self.stride)
            };
            self.places.push(place);
            self.bytes.extend_from_slice(cell);
            return;
        }
        // SAFETY: `cells` is `len * stride` readable bytes (`new`).
        let now = unsafe { std::slice::from_raw_parts(self.cells, len * self.stride) };
        let mut original = now.to_vec();
        self.put_back(original.as_mut_ptr());
        self.bytes = original;
        self.places.clear();
        self.copied = true;
        self.journal = 0;
    }

    /// Give the cells at `cells` the bytes they had, newest write first: a
    /// cell written twice ends with what it held at the start.
    fn put_back(&self, cells: *mut MaybeUninit<u8>) {
        for (i, place) in self.places.iter().enumerate().rev() {
            let bytes = &self.bytes[i * self.stride..][..self.stride];
            // SAFETY: `place` is a cell of the array, and `cells` is that
            // array or a copy of it, which `bytes` is not part of.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    bytes.as_ptr(),
                    cells.add(place * self.stride),
                    self.stride,
                );
            }
        }
    }

    /// Undo every write. A cell is copied back bit for bit: a kernel only
    /// changes the number in a cell that holds one, so no other value is
    /// duplicated or lost.
    pub fn undo(&mut self) {
        if self.copied {
            // SAFETY: `bytes` is a copy of the `len * stride` bytes at
            // `cells`, made by `note`.
            unsafe {
                std::ptr::copy_nonoverlapping(self.bytes.as_ptr(), self.cells, self.bytes.len());
            }
        } else {
            self.put_back(self.cells);
        }
    }
}

/// Called by generated code before it writes a cell while `journal` is set.
extern "C" fn soli_native_journal(rec: *mut ArrayRec, place: i64) {
    // SAFETY: generated code passes the record it was handed, which outlives
    // the call and which nothing else borrows while the kernel runs.
    unsafe { (*rec).note(place as usize) }
}

/// The machine code of one kernel set. Freed when the set is dropped.
pub struct Jit {
    module: Option<JITModule>,
}

// SAFETY: once `finalize_definitions` has run the module is never touched
// again until `Drop`, and the code it owns is immutable. Sharing it between
// threads (the compiled-module cache is process-wide) only shares read-only
// executable memory.
unsafe impl Send for Jit {}
unsafe impl Sync for Jit {}

impl Drop for Jit {
    fn drop(&mut self) {
        if let Some(module) = self.module.take() {
            // SAFETY: the last `KernelRef` into this set is gone (the set
            // owns the `Jit`), so no entry pointer can be called again.
            unsafe { module.free_memory() };
        }
    }
}

/// `%` on two Floats, called from generated code: Rust's `f64 %`, which is
/// what both engines compute (NaN for a zero divisor, no error).
extern "C" fn soli_native_fmod(a: f64, b: f64) -> f64 {
    a % b
}

pub struct Compiled {
    pub jit: Jit,
    pub entries: Vec<Entry>,
    /// Compile time of the whole set, for the log.
    pub elapsed_ms: f64,
    /// Textual IR per kernel, kept only when the log asks for it.
    pub ir: Vec<String>,
}

/// Compile every kernel of the set. `Err` carries why the host refused
/// (unsupported CPU, no executable memory): the caller then runs without
/// kernels rather than failing the program.
///
/// `reach[k]` is the kernels `k` can reach by calling, itself included.
pub fn compile(
    funcs: &[KFunc],
    reach: &[Vec<u32>],
    limits: Limits,
    keep_ir: bool,
) -> Result<Compiled, String> {
    let started = Instant::now();
    if cfg!(not(target_pointer_width = "64")) {
        return Err("a 64-bit host is needed".to_string());
    }

    let mut flags = settings::builder();
    let set = |flags: &mut settings::Builder, name: &str, value: &str| {
        flags
            .set(name, value)
            .map_err(|e| format!("cranelift flag {name}: {e}"))
    };
    set(&mut flags, "opt_level", "speed")?;
    // The two flags `JITBuilder::with_flags` sets, for the same reasons: JIT
    // memory can land anywhere relative to the symbols it calls.
    set(&mut flags, "use_colocated_libcalls", "false")?;
    set(
        &mut flags,
        "is_pic",
        if cfg!(target_arch = "x86_64") {
            "true"
        } else {
            "false"
        },
    )?;
    // `JITBuilder::with_flags` panics on an unsupported host; this does not.
    let isa = cranelift_native::builder()
        .map_err(|e| format!("host not supported by Cranelift: {e}"))?
        .finish(settings::Flags::new(flags))
        .map_err(|e| format!("cranelift ISA: {e}"))?;

    let mut builder = JITBuilder::with_isa(isa, default_libcall_names());
    builder.symbol("soli_native_fmod", soli_native_fmod as *const u8);
    builder.symbol("soli_native_journal", soli_native_journal as *const u8);
    if let Some(out_of_time) = limits.out_of_time {
        builder.symbol("soli_native_out_of_time", out_of_time as *const u8);
    }
    let mut module = JITModule::new(builder);
    let ptr = module.target_config().pointer_type();

    let mut fmod_sig = module.make_signature();
    fmod_sig.params.push(AbiParam::new(types::F64));
    fmod_sig.params.push(AbiParam::new(types::F64));
    fmod_sig.returns.push(AbiParam::new(types::F64));
    let fmod = module
        .declare_function("soli_native_fmod", Linkage::Import, &fmod_sig)
        .map_err(|e| e.to_string())?;
    let mut journal_sig = module.make_signature();
    journal_sig.params.push(AbiParam::new(ptr));
    journal_sig.params.push(AbiParam::new(types::I64));
    let journal = module
        .declare_function("soli_native_journal", Linkage::Import, &journal_sig)
        .map_err(|e| e.to_string())?;
    let out_of_time = if limits.out_of_time.is_some() {
        let mut sig = module.make_signature();
        sig.returns.push(AbiParam::new(types::I32));
        let id = module
            .declare_function("soli_native_out_of_time", Linkage::Import, &sig)
            .map_err(|e| e.to_string())?;
        Some(id)
    } else {
        None
    };
    let helpers = Helpers {
        fmod,
        journal,
        out_of_time,
    };

    let recursive = |k: usize| {
        funcs[k]
            .callees
            .iter()
            .any(|callee| reach[*callee as usize].contains(&(k as u32)))
    };
    // A kernel that neither loops nor recurses, nor calls one that does, is
    // over in no time: only the others count their turns.
    let counts: Vec<bool> = reach
        .iter()
        .map(|reached| {
            out_of_time.is_some()
                && reached
                    .iter()
                    .any(|k| funcs[*k as usize].has_loop || recursive(*k as usize))
        })
        .collect();

    let mut func_ids: Vec<FuncId> = Vec::with_capacity(funcs.len());
    for (i, func) in funcs.iter().enumerate() {
        let sig = kernel_signature(&module, func);
        let id = module
            .declare_function(&format!("k{i}_{}", func.name), Linkage::Local, &sig)
            .map_err(|e| e.to_string())?;
        func_ids.push(id);
    }

    let mut ctx = Context::new();
    let mut fb_ctx = FunctionBuilderContext::new();
    let mut ir = Vec::new();

    for (i, func) in funcs.iter().enumerate() {
        ctx.func.signature = kernel_signature(&module, func);
        ctx.func.name = UserFuncName::user(0, func_ids[i].as_u32());
        {
            let builder = FunctionBuilder::new(&mut ctx.func, &mut fb_ctx);
            let builder = Lowerer::new(
                builder,
                &mut module,
                Kernels {
                    funcs,
                    func_ids: &func_ids,
                    counts: &counts,
                    helpers,
                    limits,
                },
                func,
            )
            .lower(i, recursive(i));
            builder.finalize(module.target_config());
        }
        if keep_ir {
            ir.push(format!("{}", ctx.func.display()));
        }
        module
            .define_function(func_ids[i], &mut ctx)
            .map_err(|e| format!("kernel `{}`: {e:?}", func.name))?;

        module.clear_context(&mut ctx);
    }

    // One trampoline per kernel, so Rust calls every kernel through a single
    // function type whatever its parameters.
    let mut tramp_ids = Vec::with_capacity(funcs.len());
    for (i, func) in funcs.iter().enumerate() {
        let mut sig = module.make_signature();
        sig.params.push(AbiParam::new(ptr));
        sig.params.push(AbiParam::new(types::I64));
        sig.params.push(AbiParam::new(ptr));
        sig.params.push(AbiParam::new(ptr));
        sig.params.push(AbiParam::new(ptr));
        let id = module
            .declare_function(&format!("t{i}_{}", func.name), Linkage::Local, &sig)
            .map_err(|e| e.to_string())?;
        ctx.func.signature = sig;
        ctx.func.name = UserFuncName::user(1, id.as_u32());
        {
            let mut b = FunctionBuilder::new(&mut ctx.func, &mut fb_ctx);
            let entry = b.create_block();
            b.append_block_params_for_function_params(entry);
            b.switch_to_block(entry);
            let p = b.block_params(entry).to_vec();
            let (kctx, depth, fields, args, out) = (p[0], p[1], p[2], p[3], p[4]);
            let mut call_args = vec![kctx, depth];
            if func.class().is_some() {
                call_args.push(fields);
            }
            for (slot, ty) in func.params.iter().enumerate() {
                let offset = (slot * 8) as i32;
                let v = match ty {
                    Ty::Int | Ty::IntArray | Ty::FloatArray | Ty::BoolArray => {
                        b.ins()
                            .load(types::I64, MemFlagsData::trusted(), args, offset)
                    }
                    Ty::Float => b
                        .ins()
                        .load(types::F64, MemFlagsData::trusted(), args, offset),
                    Ty::Bool => {
                        let wide = b
                            .ins()
                            .load(types::I64, MemFlagsData::trusted(), args, offset);
                        b.ins().ireduce(types::I8, wide)
                    }
                };
                call_args.push(v);
            }
            let callee = module.declare_func_in_func(func_ids[i], b.func);
            let call = b.ins().call(callee, &call_args);
            let result = b.inst_results(call)[0];
            let stored = if func.ret == Ty::Bool {
                b.ins().uextend(types::I64, result)
            } else {
                result
            };
            b.ins().store(MemFlagsData::trusted(), stored, out, 0);
            b.ins().return_(&[]);
            b.seal_all_blocks();
            b.finalize(module.target_config());
        }
        module
            .define_function(id, &mut ctx)
            .map_err(|e| format!("trampoline `{}`: {e:?}", func.name))?;
        module.clear_context(&mut ctx);
        tramp_ids.push(id);
    }

    module
        .finalize_definitions()
        .map_err(|e| format!("finalizing native code: {e}"))?;

    let entries = tramp_ids
        .iter()
        .map(|id| {
            let code = module.get_finalized_function(*id);
            // SAFETY: `code` is the finalized trampoline defined above with
            // the signature (ptr, i64, ptr, ptr, ptr) -> (), in the host's default
            // calling convention, which is `extern "C"`.
            unsafe { std::mem::transmute::<*const u8, Entry>(code) }
        })
        .collect();

    Ok(Compiled {
        jit: Jit {
            module: Some(module),
        },
        entries,
        elapsed_ms: started.elapsed().as_secs_f64() * 1000.0,
        ir,
    })
}

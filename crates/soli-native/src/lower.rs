//! Typed kernels → Cranelift IR.
//!
//! The semantics are the tree-walker's and the VM's, operator by operator
//! (`src/interpreter/executor/operators.rs`, `src/vm/vm.rs`):
//!
//! - Int `+ - *` are checked; Int `/ %` truncate, and a zero divisor or
//!   `i64::MIN / -1` is an error.
//! - A Float division by zero is an error; a Float `%` by zero is NaN.
//! - Mixed arithmetic promotes to f64. Mixed comparisons retain all Int bits.
//! - every number is truthy, `0`, `0.0` and NaN included.
//! - `&&`/`||` yield an operand, not a Bool.
//!
//! Every case where an engine would raise becomes a *decline*: the kernel
//! sets `ctx.status`, unwinds to its entry, and the engine runs the same call
//! itself and raises exactly what it always raised. So the IR never has to
//! reproduce an error, only to notice one.

use std::collections::HashMap;

use cranelift_codegen::ir::{
    condcodes::{FloatCC, IntCC},
    types, AbiParam, Block, InstBuilder, MemFlagsData, Signature, Value,
};
use cranelift_frontend::{FunctionBuilder, Variable};
use cranelift_jit::JITModule;
use cranelift_module::{FuncId, Module};

use super::ir::{ArithOp, CmpKind, CmpOp, KExpr, KFunc, KIter, KStmt, Ty};
use super::{Decline, Limits};

/// Byte offsets inside `KernelCtx` (see `super::jit::KernelCtx`).
pub const CTX_STATUS: i32 = 0;
pub const CTX_REASON: i32 = 4;
pub const CTX_TURNS: i32 = 8;

/// Byte offsets inside `ArrayRec` (see `super::jit::ArrayRec`).
pub const REC_CELLS: i32 = 0;
pub const REC_LEN: i32 = 8;
pub const REC_JOURNAL: i32 = 16;

pub fn clif_type(ty: Ty) -> types::Type {
    match ty {
        Ty::Int => types::I64,
        Ty::Float => types::F64,
        Ty::Bool => types::I8,
        // The address of an `ArrayRec`. The tier runs on 64-bit hosts only
        // (`jit::compile` refuses the others).
        Ty::IntArray | Ty::FloatArray | Ty::BoolArray => types::I64,
    }
}

/// Memory nothing writes while a kernel runs and that is always there to
/// read: an array's address and length, the handle a field holds. Its loads
/// may leave a loop.
///
/// Not for a cell, not even its tag: moved above the bounds check, the load
/// would read outside the array.
fn constant_memory() -> MemFlagsData {
    MemFlagsData::trusted().with_readonly().with_can_move()
}

/// `k(ctx, depth, params…) -> ret`, with the receiver's fields before the
/// parameters of a method.
pub fn kernel_signature(module: &JITModule, func: &KFunc) -> Signature {
    let ptr = module.target_config().pointer_type();
    let mut sig = module.make_signature();
    sig.params.push(AbiParam::new(ptr));
    sig.params.push(AbiParam::new(types::I64));
    if func.class().is_some() {
        sig.params.push(AbiParam::new(ptr));
    }
    for ty in &func.params {
        sig.params.push(AbiParam::new(clif_type(*ty)));
    }
    sig.returns.push(AbiParam::new(clif_type(func.ret)));
    sig
}

/// How large (in IR nodes) a kernel may be and still be copied into its
/// callers. fib is 17; a loop with a few statements is about 40.
const INLINE_BUDGET: usize = 48;

/// How many turns of a loop, and calls of a recursive kernel, pass between two
/// looks at the clock (`Limits::out_of_time`).
///
/// Every call from the VM starts a count of its own, and the VM looks at the
/// clock once every 4096 calls: a Soli loop over a kernel that stops just short
/// of this many turns goes unnoticed for 4096 times as long.
pub const TURNS_PER_CHECK: u32 = 8192;

/// The Rust functions generated code calls.
#[derive(Clone, Copy)]
pub struct Helpers {
    /// `fmod(a, b)`.
    pub fmod: FuncId,
    /// `journal(rec, index)`: remember a cell before its first write.
    pub journal: FuncId,
    /// `out_of_time()`: whether the caller's time is up, when it is limited.
    pub out_of_time: Option<FuncId>,
}

/// All the kernels of a program, as each of them sees the others.
#[derive(Clone, Copy)]
pub struct Kernels<'a> {
    pub funcs: &'a [KFunc],
    pub func_ids: &'a [FuncId],
    /// Which kernels count their turns: under a time limit, those that loop or
    /// recurse, or call one that does.
    pub counts: &'a [bool],
    pub helpers: Helpers,
    pub limits: Limits,
}

pub struct Lowerer<'a, 'b> {
    pub builder: FunctionBuilder<'b>,
    pub module: &'a mut JITModule,
    all: Kernels<'a>,
    /// The turns left before the next look at the clock, in a kernel that
    /// counts them. It is `KernelCtx::turns` kept in a register: written back
    /// around a call to a kernel that counts too, and on return.
    turns: Option<Variable>,
    /// The function whose body is being emitted: the kernel itself, or the
    /// callee being inlined into it.
    func: &'a KFunc,
    /// The machine function's return type, which every early exit (a bail,
    /// a declined callee) must produce whatever body it is in.
    out_ret: Ty,
    vars: Vec<Variable>,
    ctx: Value,
    depth: Value,
    /// The receiver's fields, one 8-byte slot each, in a method.
    this: Option<Value>,
    /// Around the code being emitted: where `break` goes, and `next`.
    loops: Vec<(Block, Block)>,
    bail_blocks: HashMap<Decline, Block>,
    propagate: Option<Block>,
    terminated: bool,
    /// Inside an inlined body: where its `return` goes, and the variable that
    /// carries the value there.
    inline_ret: Option<(Block, Variable)>,
}

impl<'a, 'b> Lowerer<'a, 'b> {
    pub fn new(
        builder: FunctionBuilder<'b>,
        module: &'a mut JITModule,
        all: Kernels<'a>,
        func: &'a KFunc,
    ) -> Self {
        Self {
            builder,
            module,
            all,
            turns: None,
            func,
            out_ret: func.ret,
            vars: Vec::new(),
            ctx: Value::from_u32(0),
            depth: Value::from_u32(0),
            this: None,
            loops: Vec::new(),
            bail_blocks: HashMap::new(),
            propagate: None,
            terminated: false,
            inline_ret: None,
        }
    }

    /// Emit the whole kernel, then hand the builder back for finalising.
    /// `kernel` is its index, `recursive` whether it can reach itself.
    pub fn lower(mut self, kernel: usize, recursive: bool) -> FunctionBuilder<'b> {
        let entry = self.builder.create_block();
        self.builder.append_block_params_for_function_params(entry);
        self.builder.switch_to_block(entry);
        let params = self.builder.block_params(entry).to_vec();
        self.ctx = params[0];
        self.depth = params[1];
        let first_param = if self.func.class().is_some() {
            self.this = Some(params[2]);
            3
        } else {
            2
        };

        for ty in &self.func.slots {
            let var = self.builder.declare_var(clif_type(*ty));
            self.vars.push(var);
        }
        for (i, value) in params[first_param..].iter().enumerate() {
            self.builder.def_var(self.vars[i], *value);
        }

        // The same limit the engines enforce, counted the same way: the
        // caller passes its own depth, each kernel call adds one.
        let too_deep = self.builder.ins().icmp_imm_s(
            IntCC::SignedGreaterThanOrEqual,
            self.depth,
            self.all.limits.max_depth,
        );
        self.bail_if(too_deep, Decline::Depth);

        if self.all.counts[kernel] {
            self.turns = Some(self.builder.declare_var(types::I32));
            self.load_turns();
            if recursive {
                // Recursion alone can take forever: `fib(90)` is never deep.
                self.count_turn();
            }
        }

        let body = &self.func.body;
        self.tail_list(body);
        if !self.terminated {
            self.bail(Decline::FellThrough);
        }
        self.fill_exit_blocks();
        self.builder.seal_all_blocks();
        self.builder
    }

    // ---- control-flow helpers --------------------------------------------

    fn start_block(&mut self, block: Block) {
        self.builder.switch_to_block(block);
        self.terminated = false;
    }

    /// After a terminator: later instructions go to a block nothing reaches.
    fn dead_end(&mut self) {
        let dead = self.builder.create_block();
        self.builder.switch_to_block(dead);
        self.terminated = true;
    }

    fn dummy(&mut self, ty: Ty) -> Value {
        match ty {
            Ty::Int => self.builder.ins().iconst(types::I64, 0),
            Ty::Float => self.builder.ins().f64const(0.0),
            Ty::Bool => self.builder.ins().iconst(types::I8, 0),
            Ty::IntArray | Ty::FloatArray | Ty::BoolArray => {
                self.builder.ins().iconst(types::I64, 0)
            }
        }
    }

    /// The block that declines for `reason`: created on first use, filled
    /// by [`Self::fill_exit_blocks`] once the body is done. Filling it here
    /// would mean leaving the current block half-built, which Cranelift's
    /// frontend refuses in a debug build ("you have to fill your block
    /// before switching").
    fn bail_block(&mut self, reason: Decline) -> Block {
        if let Some(block) = self.bail_blocks.get(&reason) {
            return *block;
        }
        let block = self.builder.create_block();
        self.builder.set_cold_block(block);
        self.bail_blocks.insert(reason, block);
        block
    }

    /// Return early when a kernel this one called has declined: the status is
    /// already in `ctx`, and the outermost entry reads it. Filled, like the
    /// bail blocks, at the end.
    fn propagate_block(&mut self) -> Block {
        if let Some(block) = self.propagate {
            return block;
        }
        let block = self.builder.create_block();
        self.builder.set_cold_block(block);
        self.propagate = Some(block);
        block
    }

    /// Give each exit block its instructions, once nothing else is being
    /// built: a bail stores the status and the reason, both return a dummy of
    /// the machine function's type.
    fn fill_exit_blocks(&mut self) {
        let mut bails: Vec<(Decline, Block)> =
            self.bail_blocks.iter().map(|(r, b)| (*r, *b)).collect();
        bails.sort_by_key(|(reason, _)| *reason as u32);
        for (reason, block) in bails {
            self.builder.switch_to_block(block);
            let one = self.builder.ins().iconst(types::I32, 1);
            self.builder
                .ins()
                .store(MemFlagsData::trusted(), one, self.ctx, CTX_STATUS);
            let code = self.builder.ins().iconst(types::I32, reason as i64);
            self.builder
                .ins()
                .store(MemFlagsData::trusted(), code, self.ctx, CTX_REASON);
            let dummy = self.dummy(self.out_ret);
            self.builder.ins().return_(&[dummy]);
        }
        if let Some(block) = self.propagate {
            self.builder.switch_to_block(block);
            let dummy = self.dummy(self.out_ret);
            self.builder.ins().return_(&[dummy]);
        }
    }

    /// Read `KernelCtx::turns`, which a kernel this one called has changed.
    fn load_turns(&mut self) {
        if let Some(turns) = self.turns {
            let left =
                self.builder
                    .ins()
                    .load(types::I32, MemFlagsData::trusted(), self.ctx, CTX_TURNS);
            self.builder.def_var(turns, left);
        }
    }

    fn store_turns(&mut self) {
        if let Some(turns) = self.turns {
            let left = self.builder.use_var(turns);
            self.builder
                .ins()
                .store(MemFlagsData::trusted(), left, self.ctx, CTX_TURNS);
        }
    }

    /// One more turn: once they are used up, look at the clock, and decline
    /// when the time is up. The engine then runs the call and finds it out too.
    fn count_turn(&mut self) {
        let (Some(turns), Some(out_of_time)) = (self.turns, self.all.helpers.out_of_time) else {
            return;
        };
        let left = self.builder.use_var(turns);
        let left = self.builder.ins().iadd_imm_s(left, -1);
        self.builder.def_var(turns, left);
        let look = self.builder.create_block();
        let go_on = self.builder.create_block();
        self.builder.set_cold_block(look);
        self.builder.ins().brif(left, go_on, &[], look, &[]);

        self.start_block(look);
        let callee = self
            .module
            .declare_func_in_func(out_of_time, self.builder.func);
        let call = self.builder.ins().call(callee, &[]);
        let time_is_up = self.builder.inst_results(call)[0];
        self.bail_if(time_is_up, Decline::OutOfTime);
        let again = self
            .builder
            .ins()
            .iconst(types::I32, i64::from(TURNS_PER_CHECK));
        self.builder.def_var(turns, again);
        self.builder.ins().jump(go_on, &[]);
        self.start_block(go_on);
    }

    fn bail_if(&mut self, condition: Value, reason: Decline) {
        let bail = self.bail_block(reason);
        let next = self.builder.create_block();
        self.builder.ins().brif(condition, bail, &[], next, &[]);
        self.start_block(next);
    }

    /// Leave the body being emitted with `v`: a machine `return`, or, in an
    /// inlined callee, a jump to the code after the call.
    fn emit_return(&mut self, v: Value) {
        match self.inline_ret {
            Some((cont, result)) => {
                self.builder.def_var(result, v);
                self.builder.ins().jump(cont, &[]);
            }
            None => {
                self.store_turns();
                self.builder.ins().return_(&[v]);
            }
        }
        self.dead_end();
    }

    fn bail(&mut self, reason: Decline) {
        let bail = self.bail_block(reason);
        self.builder.ins().jump(bail, &[]);
        self.dead_end();
    }

    // ---- statements --------------------------------------------------------

    /// A list whose last statement gives the function's value.
    fn tail_list(&mut self, stmts: &[KStmt]) {
        let Some((last, rest)) = stmts.split_last() else {
            self.bail(Decline::FellThrough);
            return;
        };
        for stmt in rest {
            self.stmt(stmt);
            if self.terminated {
                return;
            }
        }
        self.tail(last);
    }

    fn tail(&mut self, stmt: &KStmt) {
        match stmt {
            KStmt::Expr(e) => {
                let v = self.value(e);
                self.emit_return(v);
            }
            KStmt::If {
                cond,
                then,
                otherwise,
                has_else,
            } => {
                let c = self.cond(cond);
                let then_block = self.builder.create_block();
                let else_block = self.builder.create_block();
                self.builder.ins().brif(c, then_block, &[], else_block, &[]);
                self.start_block(then_block);
                self.tail_list(then);
                if !self.terminated {
                    self.bail(Decline::FellThrough);
                }
                self.start_block(else_block);
                if *has_else {
                    self.tail_list(otherwise);
                }
                if !self.terminated {
                    self.bail(Decline::FellThrough);
                }
            }
            other => {
                self.stmt(other);
                if !self.terminated {
                    self.bail(Decline::FellThrough);
                }
            }
        }
    }

    fn stmts(&mut self, stmts: &[KStmt]) {
        for stmt in stmts {
            self.stmt(stmt);
            if self.terminated {
                return;
            }
        }
    }

    fn stmt(&mut self, stmt: &KStmt) {
        match stmt {
            KStmt::Expr(e) => {
                self.value(e);
            }
            KStmt::Nothing(inner) => self.stmt(inner),
            KStmt::If {
                cond,
                then,
                otherwise,
                ..
            } => {
                let c = self.cond(cond);
                let then_block = self.builder.create_block();
                let else_block = self.builder.create_block();
                let merge = self.builder.create_block();
                self.builder.ins().brif(c, then_block, &[], else_block, &[]);
                self.start_block(then_block);
                self.stmts(then);
                if !self.terminated {
                    self.builder.ins().jump(merge, &[]);
                }
                self.start_block(else_block);
                self.stmts(otherwise);
                if !self.terminated {
                    self.builder.ins().jump(merge, &[]);
                }
                self.start_block(merge);
            }
            KStmt::While { cond, body } => {
                let header = self.builder.create_block();
                let body_block = self.builder.create_block();
                let exit = self.builder.create_block();
                self.builder.ins().jump(header, &[]);
                self.start_block(header);
                let c = self.cond(cond);
                self.builder.ins().brif(c, body_block, &[], exit, &[]);
                self.start_block(body_block);
                self.count_turn();
                self.loops.push((exit, header));
                self.stmts(body);
                self.loops.pop();
                if !self.terminated {
                    self.builder.ins().jump(header, &[]);
                }
                self.start_block(exit);
            }
            KStmt::For {
                slot,
                index_slot,
                iter,
                body,
                block,
            } => {
                self.walk(iter, *slot, *index_slot, *block, |this, exit, next| {
                    this.loops.push((exit, next));
                    this.stmts(body);
                    this.loops.pop();
                    if !this.terminated {
                        this.builder.ins().jump(next, &[]);
                    }
                });
            }
            KStmt::Break | KStmt::Next => {
                let (exit, next) = *self
                    .loops
                    .last()
                    .expect("eligibility only accepts `break` and `next` inside a loop");
                let target = if matches!(stmt, KStmt::Break) {
                    exit
                } else {
                    next
                };
                self.builder.ins().jump(target, &[]);
                self.dead_end();
            }
            KStmt::Return(e) => {
                let v = self.value(e);
                self.emit_return(v);
            }
        }
    }

    /// A loop over `iter`, its variables set at the start of each turn. `body`
    /// emits one turn and leaves through the two blocks it is given: out of
    /// the loop, or on to the next turn.
    fn walk(
        &mut self,
        iter: &KIter,
        slot: u32,
        index_slot: Option<u32>,
        block: bool,
        body: impl FnOnce(&mut Self, Block, Block),
    ) {
        let (from, to, array) = match iter {
            KIter::Range {
                from,
                to,
                exclusive,
            } => {
                let from = self.value(from);
                let mut to = self.value(to);
                if !*exclusive {
                    // The engine refuses `..` up to the largest Int: nothing
                    // comes after it.
                    let largest = self.builder.ins().icmp_imm_s(IntCC::Equal, to, i64::MAX);
                    self.bail_if(largest, Decline::RangeLength);
                    to = self.builder.ins().iadd_imm_s(to, 1);
                }
                (from, to, None)
            }
            KIter::Array(array) => {
                let ty = array.typed().cell().expect("eligibility: a loop's array");
                let rec = self.value(array);
                let zero = self.builder.ins().iconst(types::I64, 0);
                (zero, self.length(rec), Some((rec, ty)))
            }
        };
        let counter = self.builder.declare_var(types::I64);
        self.builder.def_var(counter, from);
        let first = self.builder.create_block();
        let turn = self.builder.create_block();
        let next = self.builder.create_block();
        let exit = self.builder.create_block();
        let any = self.builder.ins().icmp(IntCC::SignedLessThan, from, to);
        self.builder.ins().brif(any, first, &[], exit, &[]);

        self.start_block(first);
        let outer_depth = self.depth;
        if block {
            // The engine runs a block in a frame of its own, and first makes
            // the range it is called on.
            if array.is_none() {
                let span = self.builder.ins().isub(to, from);
                let max_range = self.all.limits.max_range;
                let too_long = self.builder.ins().icmp_imm_u(
                    IntCC::UnsignedGreaterThanOrEqual,
                    span,
                    max_range,
                );
                self.bail_if(too_long, Decline::RangeLength);
            }
            self.enter_block();
        }
        self.builder.ins().jump(turn, &[]);

        self.start_block(turn);
        self.count_turn();
        let at = self.builder.use_var(counter);
        let element = match array {
            Some((rec, ty)) => {
                let cell = self.cell_address(rec, at, ty);
                self.load_cell(cell, ty)
            }
            None => at,
        };
        self.builder.def_var(self.vars[slot as usize], element);
        if let Some(index_slot) = index_slot {
            self.builder.def_var(self.vars[index_slot as usize], at);
        }
        body(self, exit, next);

        self.start_block(next);
        let at = self.builder.use_var(counter);
        let stepped = self.builder.ins().iadd_imm_s(at, 1);
        self.builder.def_var(counter, stepped);
        let more = self.builder.ins().icmp(IntCC::SignedLessThan, stepped, to);
        self.builder.ins().brif(more, turn, &[], exit, &[]);
        self.depth = outer_depth;
        self.start_block(exit);
    }

    /// Count the frame a block runs in, as the engine does.
    fn enter_block(&mut self) {
        self.depth = self.builder.ins().iadd_imm_s(self.depth, 1);
        let too_deep = self.builder.ins().icmp_imm_s(
            IntCC::SignedGreaterThanOrEqual,
            self.depth,
            self.all.limits.max_depth,
        );
        self.bail_if(too_deep, Decline::Depth);
    }

    // ---- arrays and fields -------------------------------------------------

    fn length(&mut self, rec: Value) -> Value {
        self.builder
            .ins()
            .load(types::I64, constant_memory(), rec, REC_LEN)
    }

    /// The place in the array of the index `i`, which counts from the end when
    /// it is negative. Outside the array the engine raises.
    fn place(&mut self, rec: Value, index: &KExpr, i: Value) -> Value {
        let len = self.length(rec);
        let place = if never_negative(index) {
            i
        } else {
            let negative = self.builder.ins().icmp_imm_s(IntCC::SignedLessThan, i, 0);
            let from_end = self.builder.ins().iadd(i, len);
            self.builder.ins().select(negative, from_end, i)
        };
        let outside = self
            .builder
            .ins()
            .icmp(IntCC::UnsignedGreaterThanOrEqual, place, len);
        self.bail_if(outside, Decline::Bounds);
        place
    }

    /// The address of the cell at `place`, once its tag says it holds a `ty`:
    /// the annotation of an array promises nothing about its cells.
    fn cell_address(&mut self, rec: Value, place: Value, ty: Ty) -> Value {
        let layout = self.all.limits.cells;
        let cells = self
            .builder
            .ins()
            .load(types::I64, constant_memory(), rec, REC_CELLS);
        let offset = self.builder.ins().imul_imm_s(place, layout.stride as i64);
        let cell = self.builder.ins().iadd(cells, offset);
        let tag =
            self.builder
                .ins()
                .load(types::I8, MemFlagsData::trusted(), cell, layout.tag as i32);
        let other =
            self.builder
                .ins()
                .icmp_imm_u(IntCC::NotEqual, tag, layout.payload(ty).tag as i64);
        self.bail_if(other, Decline::Cell);
        cell
    }

    fn load_cell(&mut self, cell: Value, ty: Ty) -> Value {
        let offset = self.all.limits.cells.payload(ty).offset as i32;
        self.builder
            .ins()
            .load(clif_type(ty), MemFlagsData::trusted(), cell, offset)
    }

    /// Write a cell whose tag is already `ty`'s. The first writes of a call
    /// are journaled, so that a decline can take them back.
    fn store_cell(&mut self, rec: Value, place: Value, cell: Value, value: Value, ty: Ty) {
        let journaling =
            self.builder
                .ins()
                .load(types::I64, MemFlagsData::trusted(), rec, REC_JOURNAL);
        let journal = self.builder.create_block();
        let store = self.builder.create_block();
        self.builder.set_cold_block(journal);
        self.builder
            .ins()
            .brif(journaling, journal, &[], store, &[]);
        self.start_block(journal);
        let fref = self
            .module
            .declare_func_in_func(self.all.helpers.journal, self.builder.func);
        self.builder.ins().call(fref, &[rec, place]);
        self.builder.ins().jump(store, &[]);
        self.start_block(store);
        let offset = self.all.limits.cells.payload(ty).offset as i32;
        self.builder
            .ins()
            .store(MemFlagsData::trusted(), value, cell, offset);
    }

    fn field(&mut self, field: u32, ty: Ty) -> Value {
        let this = self.this.expect("eligibility: a field only in a method");
        let offset = field as i32 * 8;
        match ty {
            Ty::Int | Ty::Float => {
                self.builder
                    .ins()
                    .load(clif_type(ty), MemFlagsData::trusted(), this, offset)
            }
            Ty::Bool => {
                let wide =
                    self.builder
                        .ins()
                        .load(types::I64, MemFlagsData::trusted(), this, offset);
                self.builder.ins().ireduce(types::I8, wide)
            }
            Ty::IntArray | Ty::FloatArray | Ty::BoolArray => {
                self.builder
                    .ins()
                    .load(types::I64, constant_memory(), this, offset)
            }
        }
    }

    fn set_field(&mut self, field: u32, value: Value, ty: Ty) {
        let this = self.this.expect("eligibility: a field only in a method");
        let stored = if ty == Ty::Bool {
            self.builder.ins().uextend(types::I64, value)
        } else {
            value
        };
        self.builder
            .ins()
            .store(MemFlagsData::trusted(), stored, this, field as i32 * 8);
    }

    fn arith(&mut self, op: ArithOp, l: Value, r: Value, right: &KExpr, ty: Ty) -> Value {
        match ty {
            Ty::Int => self.int_arith(op, l, r, right),
            _ => self.float_arith(op, l, r),
        }
    }

    // ---- expressions -------------------------------------------------------

    /// The truthiness of `e` as an I8 (0 or 1), short-circuiting `&&`, `||`
    /// and `!` without materialising their values.
    fn cond(&mut self, e: &KExpr) -> Value {
        match e {
            KExpr::And(l, r, _) | KExpr::Or(l, r, _) => {
                let is_and = matches!(e, KExpr::And(..));
                let result = self.builder.declare_var(types::I8);
                let lt = self.cond(l);
                self.builder.def_var(result, lt);
                let rhs = self.builder.create_block();
                let merge = self.builder.create_block();
                if is_and {
                    self.builder.ins().brif(lt, rhs, &[], merge, &[]);
                } else {
                    self.builder.ins().brif(lt, merge, &[], rhs, &[]);
                }
                self.start_block(rhs);
                let rt = self.cond(r);
                self.builder.def_var(result, rt);
                self.builder.ins().jump(merge, &[]);
                self.start_block(merge);
                self.builder.use_var(result)
            }
            KExpr::Not(inner) => {
                let c = self.cond(inner);
                self.builder.ins().icmp_imm_s(IntCC::Equal, c, 0)
            }
            other => {
                let ty = other.ty().expect("a typed value");
                let v = self.value(other);
                self.truthy(v, ty)
            }
        }
    }

    fn truthy(&mut self, v: Value, ty: Ty) -> Value {
        match ty {
            Ty::Bool => v,
            // Every number is truthy, 0, 0.0 and NaN included.
            Ty::Int | Ty::Float => self.builder.ins().iconst(types::I8, 1),
            // So is every array.
            Ty::IntArray | Ty::FloatArray | Ty::BoolArray => {
                self.builder.ins().iconst(types::I8, 1)
            }
        }
    }

    fn as_float(&mut self, v: Value, ty: Ty) -> Value {
        match ty {
            Ty::Float => v,
            Ty::Int => self.builder.ins().fcvt_from_sint(types::F64, v),
            _ => unreachable!("eligibility refuses arithmetic on {}", ty.name()),
        }
    }

    // Rounding an Int to f64 can create a tie, but cannot reverse an
    // ordering. Break ties in integer space. The only possible tie outside
    // i64 is +2^63, which is strictly greater than every Int.
    fn mixed_cmp(&mut self, op: CmpOp, n: Value, f: Value, int_first: bool) -> Value {
        let rounded = self.as_float(n, Ty::Int);
        let (left, right) = if int_first {
            (rounded, f)
        } else {
            (f, rounded)
        };
        let ordinary = self.builder.ins().fcmp(float_cc(op), left, right);
        let tied = self.builder.ins().fcmp(FloatCC::Equal, rounded, f);
        let integer = self.builder.ins().fcvt_to_sint_sat(types::I64, f);
        let (left, right) = if int_first {
            (n, integer)
        } else {
            (integer, n)
        };
        let exact = self.builder.ins().icmp(int_cc(op), left, right);
        let limit = self.builder.ins().f64const(-(i64::MIN as f64));
        let at_limit = self.builder.ins().fcmp(FloatCC::Equal, f, limit);
        let above = match op {
            CmpOp::Eq => false,
            CmpOp::Ne => true,
            CmpOp::Lt | CmpOp::Le => int_first,
            CmpOp::Gt | CmpOp::Ge => !int_first,
        };
        let at_limit_result = self.builder.ins().iconst(types::I8, above as i64);
        let tie_result = self.builder.ins().select(at_limit, at_limit_result, exact);
        self.builder.ins().select(tied, tie_result, ordinary)
    }

    fn value(&mut self, e: &KExpr) -> Value {
        match e {
            KExpr::Int(n) => self.builder.ins().iconst(types::I64, *n),
            KExpr::Float(f) => self.builder.ins().f64const(*f),
            KExpr::Bool(b) => self.builder.ins().iconst(types::I8, *b as i64),
            KExpr::Local(slot, _) => self.builder.use_var(self.vars[*slot as usize]),
            KExpr::Assign(slot, value, _) => {
                let v = self.value(value);
                self.builder.def_var(self.vars[*slot as usize], v);
                v
            }
            KExpr::Arith {
                op,
                left,
                right,
                ty,
            } => {
                let lt = left.ty().expect("typed");
                let rt = right.ty().expect("typed");
                let l = self.value(left);
                let r = self.value(right);
                match ty {
                    Ty::Int => self.int_arith(*op, l, r, right),
                    _ => {
                        let l = self.as_float(l, lt);
                        let r = self.as_float(r, rt);
                        self.float_arith(*op, l, r)
                    }
                }
            }
            KExpr::Cmp {
                op,
                kind,
                left,
                right,
            } => {
                let lt = left.ty().expect("typed");
                let rt = right.ty().expect("typed");
                let l = self.value(left);
                let r = self.value(right);
                match kind {
                    CmpKind::Int | CmpKind::Bool => self.builder.ins().icmp(int_cc(*op), l, r),
                    CmpKind::Float if lt == Ty::Int => self.mixed_cmp(*op, l, r, true),
                    CmpKind::Float if rt == Ty::Int => self.mixed_cmp(*op, r, l, false),
                    CmpKind::Float => self.builder.ins().fcmp(float_cc(*op), l, r),
                }
            }
            KExpr::Neg(inner, ty) => {
                let v = self.value(inner);
                match ty {
                    Ty::Int => {
                        // `-i64::MIN` has no Int; let the engine decide what
                        // that means rather than guess here.
                        let is_min = self.builder.ins().icmp_imm_s(IntCC::Equal, v, i64::MIN);
                        self.bail_if(is_min, Decline::Overflow);
                        self.builder.ins().ineg(v)
                    }
                    _ => self.builder.ins().fneg(v),
                }
            }
            KExpr::Not(_) => self.cond(e),
            KExpr::And(l, r, ty) | KExpr::Or(l, r, ty) => {
                let ty = ty.expect("eligibility types `&&`/`||` used as a value");
                let is_and = matches!(e, KExpr::And(..));
                let result = self.builder.declare_var(clif_type(ty));
                let lv = self.value(l);
                self.builder.def_var(result, lv);
                let lt = self.truthy(lv, ty);
                let rhs = self.builder.create_block();
                let merge = self.builder.create_block();
                if is_and {
                    self.builder.ins().brif(lt, rhs, &[], merge, &[]);
                } else {
                    self.builder.ins().brif(lt, merge, &[], rhs, &[]);
                }
                self.start_block(rhs);
                let rv = self.value(r);
                self.builder.def_var(result, rv);
                self.builder.ins().jump(merge, &[]);
                self.start_block(merge);
                self.builder.use_var(result)
            }
            KExpr::Select {
                cond,
                then,
                otherwise,
                ty,
            } => {
                let result = self.builder.declare_var(clif_type(*ty));
                let c = self.cond(cond);
                let then_block = self.builder.create_block();
                let else_block = self.builder.create_block();
                let merge = self.builder.create_block();
                self.builder.ins().brif(c, then_block, &[], else_block, &[]);
                self.start_block(then_block);
                let tv = self.value(then);
                self.builder.def_var(result, tv);
                self.builder.ins().jump(merge, &[]);
                self.start_block(else_block);
                let ev = self.value(otherwise);
                self.builder.def_var(result, ev);
                self.builder.ins().jump(merge, &[]);
                self.start_block(merge);
                self.builder.use_var(result)
            }
            KExpr::Call { kernel, args, .. }
                if self.inline_ret.is_none()
                    && body_size(&self.all.funcs[*kernel as usize].body) <= INLINE_BUDGET =>
            {
                self.inline_call(*kernel, args)
            }
            KExpr::Call { kernel, args, .. } => {
                let mut call_args = Vec::with_capacity(args.len() + 2);
                call_args.push(self.ctx);
                let next_depth = self.builder.ins().iadd_imm_s(self.depth, 1);
                call_args.push(next_depth);
                if self.all.funcs[*kernel as usize].class().is_some() {
                    call_args.push(self.this.expect("eligibility: a method calls a method"));
                }
                for arg in args {
                    let v = self.value(arg);
                    call_args.push(v);
                }
                let counts = self.all.counts[*kernel as usize];
                if counts {
                    self.store_turns();
                }
                let callee = self.all.func_ids[*kernel as usize];
                let fref = self.module.declare_func_in_func(callee, self.builder.func);
                let call = self.builder.ins().call(fref, &call_args);
                let result = self.builder.inst_results(call)[0];
                let status = self.builder.ins().load(
                    types::I32,
                    MemFlagsData::trusted(),
                    self.ctx,
                    CTX_STATUS,
                );
                let propagate = self.propagate_block();
                let next = self.builder.create_block();
                self.builder.ins().brif(status, propagate, &[], next, &[]);
                self.start_block(next);
                if counts {
                    self.load_turns();
                }
                result
            }
            KExpr::Field(field, ty) => self.field(*field, *ty),
            KExpr::SetField(field, value, ty) => {
                let v = self.value(value);
                self.set_field(*field, v, *ty);
                v
            }
            KExpr::Length(array) => {
                let rec = self.value(array);
                self.length(rec)
            }
            KExpr::Index { array, index, ty } => {
                let rec = self.value(array);
                let i = self.value(index);
                let place = self.place(rec, index, i);
                let cell = self.cell_address(rec, place, *ty);
                self.load_cell(cell, *ty)
            }
            KExpr::SetIndex {
                array,
                index,
                value,
                ty,
            } => {
                let rec = self.value(array);
                let i = self.value(index);
                let v = self.value(value);
                let place = self.place(rec, index, i);
                let cell = self.cell_address(rec, place, *ty);
                self.store_cell(rec, place, cell, v, *ty);
                v
            }
            KExpr::UpdateIndex {
                array,
                index,
                op,
                value,
                ty,
            } => {
                let rec = self.value(array);
                let i = self.value(index);
                let place = self.place(rec, index, i);
                let cell = self.cell_address(rec, place, *ty);
                let current = self.load_cell(cell, *ty);
                let v = self.value(value);
                let v = match ty {
                    Ty::Float => self.as_float(v, value.typed()),
                    _ => v,
                };
                let updated = self.arith(*op, current, v, value, *ty);
                self.store_cell(rec, place, cell, updated, *ty);
                updated
            }
            KExpr::IndexOf { array, value, ty } => self.index_of(array, value, *ty),
            KExpr::AnyAll {
                slot,
                iter,
                body,
                cond,
                all,
            } => {
                let result = self.builder.declare_var(types::I8);
                let undecided = self.builder.ins().iconst(types::I8, *all as i64);
                self.builder.def_var(result, undecided);
                self.walk(iter, *slot, None, true, |this, exit, next| {
                    this.stmts(body);
                    let c = this.cond(cond);
                    let decided = this.builder.create_block();
                    if *all {
                        this.builder.ins().brif(c, next, &[], decided, &[]);
                    } else {
                        this.builder.ins().brif(c, decided, &[], next, &[]);
                    }
                    this.start_block(decided);
                    let answer = this.builder.ins().iconst(types::I8, !*all as i64);
                    this.builder.def_var(result, answer);
                    this.builder.ins().jump(exit, &[]);
                });
                self.builder.use_var(result)
            }
        }
    }

    /// `xs.index_of(value)`: a loop that stops at the first equal cell.
    fn index_of(&mut self, array: &KExpr, value: &KExpr, ty: Ty) -> Value {
        let rec = self.value(array);
        let wanted = self.value(value);
        let len = self.length(rec);
        let result = self.builder.declare_var(types::I64);
        let at = self.builder.declare_var(types::I64);
        let absent = self.builder.ins().iconst(types::I64, -1);
        self.builder.def_var(result, absent);
        let zero = self.builder.ins().iconst(types::I64, 0);
        self.builder.def_var(at, zero);
        let turn = self.builder.create_block();
        let next = self.builder.create_block();
        let found = self.builder.create_block();
        let exit = self.builder.create_block();
        self.builder.ins().brif(len, turn, &[], exit, &[]);
        self.start_block(turn);
        self.count_turn();
        let place = self.builder.use_var(at);
        let cell = self.cell_address(rec, place, ty);
        let held = self.load_cell(cell, ty);
        let equal = self.builder.ins().icmp(IntCC::Equal, held, wanted);
        self.builder.ins().brif(equal, found, &[], next, &[]);
        self.start_block(next);
        let stepped = self.builder.ins().iadd_imm_s(place, 1);
        self.builder.def_var(at, stepped);
        let more = self.builder.ins().icmp(IntCC::SignedLessThan, stepped, len);
        self.builder.ins().brif(more, turn, &[], exit, &[]);
        self.start_block(found);
        self.builder.def_var(result, place);
        self.builder.ins().jump(exit, &[]);
        self.start_block(exit);
        self.builder.use_var(result)
    }

    /// Emit a call to a small kernel as a copy of its body: no call, no
    /// prologue, and the common early exit (`return n if n < 2`) becomes a
    /// branch. One level only — calls inside the copy are real calls — so
    /// recursion cannot unroll without end.
    ///
    /// Nothing observable changes. The copy runs at the depth the callee
    /// would have had and checks it the same way; a bail inside it leaves
    /// the whole machine function, as a bail in a real callee would after
    /// its status was propagated.
    fn inline_call(&mut self, kernel: u32, args: &[KExpr]) -> Value {
        let funcs = self.all.funcs;
        let callee: &'a KFunc = &funcs[kernel as usize];
        let arg_values: Vec<Value> = args.iter().map(|a| self.value(a)).collect();

        let callee_depth = self.builder.ins().iadd_imm_s(self.depth, 1);
        let too_deep = self.builder.ins().icmp_imm_s(
            IntCC::SignedGreaterThanOrEqual,
            callee_depth,
            self.all.limits.max_depth,
        );
        self.bail_if(too_deep, Decline::Depth);

        let callee_vars: Vec<Variable> = callee
            .slots
            .iter()
            .map(|ty| self.builder.declare_var(clif_type(*ty)))
            .collect();
        for (var, value) in callee_vars.iter().zip(&arg_values) {
            self.builder.def_var(*var, *value);
        }
        let result = self.builder.declare_var(clif_type(callee.ret));
        let cont = self.builder.create_block();

        let caller_vars = std::mem::replace(&mut self.vars, callee_vars);
        let caller_depth = std::mem::replace(&mut self.depth, callee_depth);
        let caller_loops = std::mem::take(&mut self.loops);
        let caller_func = std::mem::replace(&mut self.func, callee);
        self.inline_ret = Some((cont, result));

        self.tail_list(&callee.body);
        if !self.terminated {
            self.bail(Decline::FellThrough);
        }

        self.inline_ret = None;
        self.func = caller_func;
        self.loops = caller_loops;
        self.depth = caller_depth;
        self.vars = caller_vars;
        self.start_block(cont);
        self.builder.use_var(result)
    }

    fn int_arith(&mut self, op: ArithOp, l: Value, r: Value, right: &KExpr) -> Value {
        match op {
            ArithOp::Add | ArithOp::Sub | ArithOp::Mul => {
                let (value, overflow) = match op {
                    ArithOp::Add => self.builder.ins().sadd_overflow(l, r),
                    ArithOp::Sub => self.builder.ins().ssub_overflow(l, r),
                    _ => self.builder.ins().smul_overflow(l, r),
                };
                self.bail_if(overflow, Decline::Overflow);
                value
            }
            ArithOp::Div | ArithOp::Rem => {
                // A literal divisor that is neither 0 nor -1 cannot fail.
                if !matches!(right, KExpr::Int(n) if *n != 0 && *n != -1) {
                    self.check_divisor(l, r);
                }
                if op == ArithOp::Div {
                    self.builder.ins().sdiv(l, r)
                } else {
                    self.builder.ins().srem(l, r)
                }
            }
        }
    }

    /// Checked before the instruction: Cranelift's own `sdiv` traps (a signal,
    /// not an error) on a zero divisor and on `i64::MIN / -1`.
    fn check_divisor(&mut self, l: Value, r: Value) {
        let zero = self.builder.ins().icmp_imm_s(IntCC::Equal, r, 0);
        self.bail_if(zero, Decline::DivisionByZero);
        let is_min = self.builder.ins().icmp_imm_s(IntCC::Equal, l, i64::MIN);
        let is_minus_one = self.builder.ins().icmp_imm_s(IntCC::Equal, r, -1);
        let both = self.builder.ins().band(is_min, is_minus_one);
        self.bail_if(both, Decline::Overflow);
    }

    fn float_arith(&mut self, op: ArithOp, l: Value, r: Value) -> Value {
        match op {
            ArithOp::Add => self.builder.ins().fadd(l, r),
            ArithOp::Sub => self.builder.ins().fsub(l, r),
            ArithOp::Mul => self.builder.ins().fmul(l, r),
            ArithOp::Div => {
                let zero = self.builder.ins().f64const(0.0);
                // `Equal` is ordered: true for 0.0 and -0.0, false for NaN —
                // `b == 0.0` in Rust.
                let is_zero = self.builder.ins().fcmp(FloatCC::Equal, r, zero);
                self.bail_if(is_zero, Decline::DivisionByZero);
                self.builder.ins().fdiv(l, r)
            }
            ArithOp::Rem => {
                let fref = self
                    .module
                    .declare_func_in_func(self.all.helpers.fmod, self.builder.func);
                let call = self.builder.ins().call(fref, &[l, r]);
                self.builder.inst_results(call)[0]
            }
        }
    }
}

fn int_cc(op: CmpOp) -> IntCC {
    match op {
        CmpOp::Eq => IntCC::Equal,
        CmpOp::Ne => IntCC::NotEqual,
        CmpOp::Lt => IntCC::SignedLessThan,
        CmpOp::Le => IntCC::SignedLessThanOrEqual,
        CmpOp::Gt => IntCC::SignedGreaterThan,
        CmpOp::Ge => IntCC::SignedGreaterThanOrEqual,
    }
}

/// Rust's `f64` operators: ordered for `==` and the orderings (false when
/// either side is NaN), unordered-or-not-equal for `!=` (true for NaN).
fn float_cc(op: CmpOp) -> FloatCC {
    match op {
        CmpOp::Eq => FloatCC::Equal,
        CmpOp::Ne => FloatCC::NotEqual,
        CmpOp::Lt => FloatCC::LessThan,
        CmpOp::Le => FloatCC::LessThanOrEqual,
        CmpOp::Gt => FloatCC::GreaterThan,
        CmpOp::Ge => FloatCC::GreaterThanOrEqual,
    }
}

/// The number of IR nodes in a body, to decide whether it is small enough to
/// copy into a caller.
fn body_size(stmts: &[KStmt]) -> usize {
    stmts.iter().map(stmt_size).sum()
}

fn stmt_size(stmt: &KStmt) -> usize {
    1 + match stmt {
        KStmt::Expr(e) | KStmt::Return(e) => expr_size(e),
        KStmt::Nothing(inner) => stmt_size(inner),
        KStmt::If {
            cond,
            then,
            otherwise,
            ..
        } => expr_size(cond) + body_size(then) + body_size(otherwise),
        KStmt::While { cond, body } => expr_size(cond) + body_size(body),
        KStmt::For { iter, body, .. } => iter_size(iter) + body_size(body),
        KStmt::Break | KStmt::Next => 0,
    }
}

fn iter_size(iter: &KIter) -> usize {
    match iter {
        KIter::Range { from, to, .. } => expr_size(from) + expr_size(to),
        KIter::Array(array) => expr_size(array),
    }
}

/// Whether an index is known not to count from the end.
fn never_negative(e: &KExpr) -> bool {
    matches!(e, KExpr::Int(n) if *n >= 0)
}

fn expr_size(e: &KExpr) -> usize {
    1 + match e {
        KExpr::Int(_) | KExpr::Float(_) | KExpr::Bool(_) | KExpr::Local(..) | KExpr::Field(..) => 0,
        KExpr::SetField(_, value, _) | KExpr::Length(value) => expr_size(value),
        KExpr::Index { array, index, .. } => expr_size(array) + expr_size(index),
        KExpr::SetIndex {
            array,
            index,
            value,
            ..
        }
        | KExpr::UpdateIndex {
            array,
            index,
            value,
            ..
        } => expr_size(array) + expr_size(index) + expr_size(value),
        KExpr::IndexOf { array, value, .. } => expr_size(array) + expr_size(value),
        KExpr::AnyAll {
            iter, body, cond, ..
        } => iter_size(iter) + body_size(body) + expr_size(cond),
        KExpr::Arith { left, right, .. }
        | KExpr::Cmp { left, right, .. }
        | KExpr::And(left, right, _)
        | KExpr::Or(left, right, _) => expr_size(left) + expr_size(right),
        KExpr::Neg(inner, _) | KExpr::Not(inner) | KExpr::Assign(_, inner, _) => expr_size(inner),
        KExpr::Select {
            cond,
            then,
            otherwise,
            ..
        } => expr_size(cond) + expr_size(then) + expr_size(otherwise),
        KExpr::Call { args, .. } => args.iter().map(expr_size).sum(),
    }
}

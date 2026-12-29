# Native kernels

The top-level functions of a script or of an application's file, its `static def`s and the methods of
its plain classes, when they are typed `Int`/`Float`/`Bool` or an array of one end to end, are
compiled to machine code with Cranelift when the file loads. The user-facing rules are in
[Native Kernels](/docs/language/native-kernels); this page is how the tier is built.

The one idea to keep in mind: **a kernel never reproduces an error, it only notices one.** It
returns a value or *declines*, and a declined call is run by the engine as if there were no kernel.
A declined kernel leaves no trace — its writes to arrays are undone, its writes to fields were never
made — so running the call a second time changes nothing, and every error message, span and exit
code stays the engine's.

```
crates/soli-native/src/
  lib.rs          # public API: KernelSet, KernelRef::try_call / try_method, Decline, KernelId,
                  #   NativeValue and CellLayout (how the host's values are laid out)
  eligibility.rs  # which functions and methods qualify; its own sound typer → typed IR
  ir.rs           # the typed IR (KFunc, KStmt, KExpr, KClass, Ty)
  lower.rs        # typed IR → Cranelift IR; the semantics table lives here
  jit.rs          # JITModule, trampolines, KernelCtx, ArrayRec (the journal of writes)
src/native/
  mod.rs          # analyze_and_compile() with the VM's limits, and its variant for an
                  #   application's file; enabled_for_apps()
  tests.rs        # eligibility tests + seeded differential fuzz vs the bytecode
```

## Pipeline

```
Program ──eligibility::analyze──▶ Vec<KFunc> + refusals
        ──jit::compile (lower.rs per kernel)──▶ JITModule + one trampoline per kernel
        ──▶ KernelSet { kernels, by_decl: declaration address → index }
```

`analyze_and_compile(program, is_builtin)` (in `mod.rs`) does all three and logs under
`SOLI_NATIVE_LOG`. It returns `None` when the tier is off, nothing qualifies, or the host refuses
(`cranelift_native::builder` fails, or finalizing cannot map executable memory — SELinux
`deny_execmem`, hardened macOS). In every `None` case the program runs as before.

`src/lib.rs` calls it (`script_kernels`) for `soli script.sl`, `soli -e` and script executables
(`soli build tool.sl`). `is_builtin` asks the fresh interpreter's
environment whether a name is already bound. Scripts compile their bytecode afresh: kernels are
keyed by AST addresses, which `compiled_cache` does not keep (`run_vm` skips the cache when the tier
is on).

**Applications.** `src/serve/app_loader.rs` keeps each parsed file (`AppFile`) for all the workers,
and its `KernelSet` beside it: the first worker that loads the file compiles, the others take the
same machine code. The analysis depends on which names are globals when the file loads, so
`AppKernels` keeps what it asked with the answers, and a set is used again only where the answers
are the same. `analyze_and_compile_app_file` differs from the script entry in two ways: a bare
assignment to a global of a file loaded before (`Names::is_assigned`) refuses the function, and
`Limits::out_of_time` is set. `enabled_for_apps` says no under `soli test`, with coverage and with a
step debugger. The framework's own preludes have no kernels.

## Eligibility (`eligibility.rs`)

This is a separate type checker on purpose. `src/types/` is lenient (`Any`, `Unknown` let a program
through); here a wrong guess is a wrong machine instruction, so anything that cannot be typed
exactly is refused, with a reason for the log.

- **Signature.** Every parameter `Int`/`Float`/`Bool` (case-insensitive, as `value_matches_type`
  reads it) or an array of one, no default, no block parameter, at most `MAX_ARGS` (16) — and at
  least one for a function; return type one of the six.
  An unannotated parameter means "not a candidate" (no log line); a numeric signature with a bad
  detail is a refusal.
- **Names.** `analyze` collects every name the top level can bind (`collect_bound_names`: `let`,
  `const`, classes, imports, `for` variables, `catch` variables, bare assignments outside
  lambdas). A function defined twice, or whose name something else also binds, is refused. A bare
  `x = …` in a body whose `x` is a global of the program is refused, because the VM would write the
  global. The name of a builtin is a local to the VM too, except `next` and `debug`.
- **Classes.** `plain_class` keeps the classes whose fields and methods are all in sight: no
  superclass, module, struct, `include`, class-level call, nor a second declaration of the name.
  The first `MAX_FIELDS` (32) typed fields can be used, neither `static` nor `const`. A method
  called without `@` is noted in `KFunc::implicit`: a global of that name would win over it.
- **Statics.** `static def`s come from any class declared once: they see no field, so what the class
  inherits does not matter. `KFunc::home` tells a function, an instance method and a static apart.
  A static that calls a sibling as its own (`@other(x)`, `other(x)`) sets `KFunc::calls_own`: its
  kernel only answers for the class that declares it, not for a subclass.
- **Scoping is stricter than the VM's**: a block opens a scope, a binding made
  inside ends with it, and a bare `x = …` updates the nearest visible `x` or creates one. The VM
  hoists function locals more loosely, so the typer refuses every program where the two readings
  differ — a name is only read after an assignment in the same or an enclosing scope.
- **Fixpoint.** A candidate whose body cannot be typed is out, and so is any candidate that calls
  it. `analyze` repeats until nothing changes; the survivors are numbered in the order the lowering
  defines them, and a `KExpr::Call` holds that index.
- **Blocks are loops.** `each`, `each_with_index`, `times`, `any?` and `all?` with a block become a
  `KStmt::For` or a `KExpr::AnyAll`: there is no closure. `return` inside one is refused.

## Typed IR (`ir.rs`)

Every name is resolved to a slot and every expression carries its type, so the lowering only picks
instructions. `KStmt::If` keeps `has_else` because a missing `else` as the last statement is a
fall-through (no value), not an empty branch. `KExpr::And`/`Or` carry `Option<Ty>`: `None` when the
operands differ, which is only allowed where the value is read for its truthiness.

## Lowering (`lower.rs`)

Each kernel is `k(ctx: *mut KernelCtx, depth: i64, params…) -> ret`, with the table of fields after
`depth` for a method. An array is the address of its `ArrayRec`. The semantics are the engines',
operator by operator (`src/interpreter/executor/operators.rs`, `src/vm/vm.rs`):

| Source | Engines | Kernel |
|---|---|---|
| Int `+ - *` | checked, overflow raises | `sadd/ssub/smul_overflow` → decline `Overflow` |
| Int `/ %` | truncating; zero divisor and `i64::MIN / -1` raise | both checked *before* `sdiv`/`srem` (which would trap) → decline |
| unary `-` on Int | `i64::MIN` raises | checked → decline `Overflow` |
| Float `/` | a zero divisor raises (`0.0` and `-0.0`, not NaN) | ordered `fcmp Equal` → decline `DivisionByZero` |
| Float `%` | Rust `f64 %` (NaN for a zero divisor) | call to `soli_native_fmod` |
| Int meets Float | Int converted to f64 | `fcvt_from_sint` first |
| Int comparisons | exact `i64` | `icmp` |
| truthiness | every number truthy (`0`, `0.0`, NaN) | `truthy()` |
| <code>&amp;&amp;</code> / <code>&#124;&#124;</code> | yield an operand | branch + merge on the operand's value |
| call depth | `MAX_CALL_DEPTH` frames | `depth >= max_depth` → decline `Depth`; each kernel call passes `depth + 1` |
| falls off the end | no value | decline `FellThrough` |
| `xs[i]` | a negative index counts from the end; outside, raises | bounds checked → decline `Bounds` |
| a cell | whatever was stored there | tag compared with the annotation's → decline `Cell` |
| `a += b`, `xs[i] += b`, `@a += b` | the target is read before `b` runs | same order |
| `for i in a..b` | a fresh variable per turn; `b` cannot be the largest Int | counter kept apart; decline `RangeLength` |
| a block over a range | refused past `SOLI_MAX_RANGE_LEN`; runs a frame deeper | decline `RangeLength`; `depth + 1` inside |

A decline stores `status = 1` and a `Decline` code in `KernelCtx` (cold block), and returns a dummy
value. After every kernel-to-kernel call the caller reloads `ctx.status` and, if set, returns at
once (`propagate_block`), so the decline unwinds to the entry, where `try_call` reads it.

**Inlining.** A `KExpr::Call` to a kernel whose body is at most `INLINE_BUDGET` (48) IR nodes is
emitted by `inline_call` as a copy of the callee's body rather than a machine call (`fib` is 17
nodes; a loop with a few statements about 40). One level only: `inline_ret` is set while a copy is
emitted, and a call met inside it is a real call, so recursion cannot unroll. The copy gets fresh
Cranelift variables for the callee's slots, starts with the depth check the callee would have made
(`depth + 1 >= max_depth` → decline `Depth`), and runs at that depth, so its own calls pass
`depth + 2` as the real call would have. `emit_return` turns a `return` in the copy into a jump to
the continuation block, with the value in a variable; falling off its end declines `FellThrough`.
The bail and propagate blocks return from the *machine* function, so they produce a dummy of
`out_ret` — the outer kernel's return type, which may differ from the inlined callee's. A bail
inside the copy therefore leaves the whole kernel, which is where a real callee's decline would
have propagated to anyway. Nothing observable changes.

What it buys is the call itself. Removing the overflow, depth and status checks altogether changed
`fib(42)` by noise; the prologue and epilogue of each call were the cost, and copying `fib` into
itself took `fib(42)` from 1453 ms to 890 ms.

**Any change to an operator in the VM must be mirrored here.** The guards are below.

**The handler budget.** With `Limits::out_of_time`, a kernel counts its turns: one at the start of
each turn of a loop, and one at the entry of a recursive kernel. Every `TURNS_PER_CHECK` (8192) it
calls `out_of_time`, which polls the profiler and reads the clock (`deadline::expired_now`), and
declines `OutOfTime` if the budget is spent. The engine then runs the call, sees the same clock and
raises the timeout. The count lives in a Cranelift variable, saved to `KernelCtx::turns` around calls
to kernels that count too, so a loop that calls a short one still reaches the check. Scripts have no
budget, and their machine code does not count.

## JIT (`jit.rs`)

This file turns a finalized code pointer into an `Entry`, and owns what generated code writes to.
`compile` builds one `JITModule` per program
(`opt_level=speed`, the two flags `JITBuilder::with_flags` would set, without its panic on an
unsupported host), declares every kernel first so they can call each other directly, and then one
**trampoline** per kernel:

```rust
type Entry = unsafe extern "C" fn(*mut KernelCtx, i64, *mut u64, *const u64, *mut u64);
//                                ctx              depth fields    args (8-byte slots) out
```

so Rust calls every kernel through one function type whatever its parameters. `KernelCtx` is
`#[repr(C)] { status: u32, reason: u32, turns: u32 }`; `lower::CTX_STATUS`/`CTX_REASON`/`CTX_TURNS`
are its offsets. `Jit`
frees the module on drop; the `KernelSet` owns it through an `Arc`, and every `KernelRef` holds that
`Arc`.

## Arrays: lent, journaled, undone

Generated code reads and writes the cells of the caller's `Vec<Value>` directly. For that it needs
to know where a `Value` keeps its tag and its number, which the Rust compiler decides:
`VALUE_CELLS` (`soli-core`, `value.rs`) reads it off values in a constant. If a byte it relies on is
not initialised, the build fails; `cells_of_other_kinds_are_not_read_as_numbers` checks that no
other variant has a number's tag.

`ArrayRec { cells, len, journal, … }` describes one array for the length of a call:

- the `RefCell` stays mutably borrowed by the caller, and no kernel changes a length, so the address
  holds;
- one `RefCell` has one record, even when it comes in twice (two arguments, an argument and a
  field): both names see the same writes;
- before a write, `soli_native_journal` notes the cell's old bytes. Past one write for sixteen
  cells, the journal is replaced by a copy of the whole array as it was, and the flag goes down:
  later writes cost a load and a branch;
- `ArrayRec::undo` puts the bytes back when the kernel declines. A cell only ever changes from one
  number to another — its tag is checked before the write — so nothing is dropped or leaked.

## Calling a kernel

`KernelRef::try_call(args, depth, bindings)` runs the kernel of a function or a static, `try_method` an
instance method's, with a `Receiver` that reads and writes the object's fields. `None` means declined. In order, they:

1. run the **arm check**: every kernel this one can reach must still be bound, by name, to that same
   kernel. `Bindings` asks the VM what a global holds right now and what a static resolves to on its
   class (`KernelBindings` in `vm_calls.rs` follows `call_method_slow_path`: a model's own names and
   a stub win), `Receiver::method` what a name resolves to on this object. A callee not defined yet, rebound, or overridden by a subclass
   declines with `Rebound` — the machine code calls it directly and would otherwise ignore it;
2. check the argument count and each argument's type against the annotation (the VM does not check
   parameter types), then the fields the kernel can reach: `Arguments`, `Fields`. A scalar field is
   copied into a table of 8-byte slots;
3. call the trampoline with the caller's depth;
4. on success, copy the scalar fields that can have changed back to the object, and convert the
   result. On a decline, undo the arrays; the table is dropped, so the object was never touched.

A function that takes and returns scalars only goes through a shorter path that lends nothing.

## VM hooks

- `compile_function_decl` (`compiler_stmts.rs`) and `compile_method` (`compiler_classes.rs`) set
  `proto.kernel`. `Compiler::compile_with_kernels` (scripts) and `compile_app_file` install the
  `KernelSet`.
- `Vm::try_kernel` and `Vm::try_method_kernel` (`vm_calls.rs`) run it on the values at the top of
  the stack and replace callee (or receiver) and arguments with the value, without opening a frame.
- `method_kernel_value` leaves to the bytecode what the VM treats specially: a class whose field
  writes are checked (`has_checked_writes`), a frozen object, active stubs, and a kernel that uses
  a builtin method while the program has given Int or Array methods of its own.
- `KernelRef::worth_entering`: a method that neither loops nor recurses, nor calls one that does, is
  not entered from the VM. Handing over the object costs more than it saves.

## Feature flag

Cargo feature `native`, on by default (and in `full`). Off, `mod.rs` compiles `disabled_impl`:
`KernelSet`/`KernelRef` are uninhabited stub types (`Infallible`), Cranelift is not a dependency,
and `enabled()` is `false`. The hooks compile unchanged in both builds. At run time `SOLI_NATIVE=0`
(`off`/`false`/`no`) or `--no-native` (`native::set_enabled(false)`) turns the tier off.

## Tests

- **`src/native/tests.rs`** — eligibility (what qualifies, the refusal reasons, global names,
  branch-scoped variables, names bound twice), declines (overflow, division, depth, unbound
  callee, and the arrays put back), and two seeded generators that write random typed code and
  compare a VM with kernels to one without: one for expressions, and
  `loops_and_arrays_agree_with_the_bytecode` for loops, blocks, array and field writes, as a
  function and as a method, with the arrays compared after the call. Half of its cases count their
  turns, as an application's kernels do. `a_kernel_stops_when_the_budget_is_spent` has the ways to
  loop for ever. Run them after touching `lower.rs` or an operator.
- **`tests/native_kernels_test.rs`** — each script in `tests/fixtures/_native/` runs
  with kernels and with `SOLI_NATIVE=0`, and the two must match exactly (stdout, stderr, exit
  code). A comparison passes
  trivially when nothing compiled, so every fixture starts with a `# kernels: a, b, c` line and the
  test checks that `SOLI_NATIVE_LOG=1` reports exactly those. A new fixture must have one.

- **`tests/native_kernels_served_test.rs`**: an application served in production and with `--dev`:
  its kernels are compiled once for its workers, answer, and stop with the budget.

## Not done yet

- `soli test`, the REPL and coverage runs do not compile kernels.
- Nested functions, constructors and lambdas are never kernels, nor the instance methods of a class
  with a superclass.
- A kernel makes no array and changes no length.
- Every field a method uses is looked up by name at each entry.
- Script executables carry the serialized AST and compile kernels at start-up on the target
  machine; there is no ahead-of-time object file.

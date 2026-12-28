//! Bytecode opcodes for the Soli VM.

/// A single bytecode instruction.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Op {
    // --- Constants & Literals ---
    /// Push a constant from the constant pool onto the stack.
    Constant(u16),
    /// Push a literal of `Chunk::wide_constants`: one that did not fit the
    /// first pool (a seed of tens of thousands of rows).
    ConstantWide(u32),
    /// Push null.
    Null,
    /// Push `n` nulls in one dispatch: the slots of the bare-assigned locals
    /// a function declares at entry (`Compiler::hoist_locals`).
    PushNulls(u16),
    /// Push true.
    True,
    /// Push false.
    False,

    /// Push a symbol from the constant pool onto the stack.
    Symbol(u16),

    // --- Stack manipulation ---
    /// Pop the top value off the stack.
    Pop,
    /// Duplicate the top of the stack.
    Dup,
    /// Drop the value under the top: [.., a, b] → [.., b].
    Nip,

    // --- Variables ---
    /// Get a local variable by stack slot index.
    GetLocal(u16),
    /// Set a local variable by stack slot index.
    SetLocal(u16),
    /// Get a global variable by name constant index.
    GetGlobal(u16),
    /// Set a global variable by name constant index.
    SetGlobal(u16),
    /// Define a global variable by name constant index.
    DefineGlobal(u16),

    // --- Upvalues (closures) ---
    /// Get an upvalue by index.
    GetUpvalue(u16),
    /// Set an upvalue by index.
    SetUpvalue(u16),
    /// Close upvalues up to the given stack slot.
    CloseUpvalue,

    // --- Arithmetic ---
    Add,
    Subtract,
    Multiply,
    Divide,
    Modulo,
    Negate,

    // --- Comparison ---
    Equal,
    NotEqual,
    /// A `when` of a `case`: pop the value written after `when`, then the
    /// subject, push whether they match (a class: the subject is one; any
    /// other value: equal). A range there is `CaseInRange`.
    CaseEq,
    /// A range written after `when`: pop the high bound, the low bound, then
    /// the subject; push whether the subject lies between them (`true`: the
    /// high bound is left out, `...`). A subject the bounds cannot be
    /// compared with (a string against numbers, nil) does not match.
    CaseInRange(bool),
    Less,
    LessEqual,
    Greater,
    GreaterEqual,

    // --- Logical ---
    Not,

    // --- Control flow ---
    /// Unconditional forward jump by offset.
    Jump(u16),
    /// Jump forward if top of stack is falsy (pops the value).
    JumpIfFalse(u16),
    /// Jump forward if top of stack is truthy (pops the value): the branch
    /// of `unless cond`, `x unless cond` and `if !cond`, which used to be
    /// `Not, JumpIfFalse` — a Bool pushed only to be popped.
    JumpIfTrue(u16),
    /// Jump backward by offset (for loops).
    Loop(u16),
    /// Jump forward if falsy, don't pop (for &&).
    JumpIfFalseNoPop(u16),
    /// Jump forward if truthy, don't pop (for ||).
    JumpIfTrueNoPop(u16),
    /// Jump forward if null, don't pop (for ??).
    NullishJump(u16),
    /// Parameter-default prologue: jump forward by the second operand when the
    /// caller actually supplied the parameter at index `.0`, skipping the
    /// bytecode that computes that parameter's default value. "Supplied" is
    /// read from the frame's `supplied` bitmask, so it is exact for both
    /// positional calls and named-argument calls that fill slots out of order
    /// — an explicitly passed `null` counts as supplied and does NOT trigger
    /// the default, matching the tree-walking interpreter.
    JumpIfParamSupplied(u16, u16),

    // --- Functions ---
    /// Call a function with N arguments.
    Call(u8),
    /// Call a function with N argument slots, some of them labelled. The second
    /// operand indexes a `Constant::ArgNames` giving each slot's label (or
    /// `None` for positional). Binding happens at call time, where the callee
    /// value is known — a user function reorders labels into parameter slots,
    /// while a native collapses them into one trailing options hash, matching
    /// the tree-walking interpreter's two conventions.
    CallNamed(u8, u16),
    /// `New` with labelled argument slots — see [`Op::CallNamed`].
    NewNamed(u8, u16),
    /// Create a closure from a function prototype constant index.
    /// Followed by N upvalue descriptors encoded as (is_local: u8, index: u16) in the bytecode.
    Closure(u16),
    /// Return from a function.
    Return,
    /// A `return`, `next` or `break` out of a compiler-generated expression
    /// frame: (the caller's live locals, which way out). Drop the caller's
    /// temporaries above those locals and take that way (`Compiler::Leave`).
    LeaveExpression(u16, u8),
    /// An Int on top of the stack becomes that number as a Float: emitted
    /// before each `Return` of a function declared `-> Float` (#1353).
    WidenIntToFloat,
    /// `break` in a block, outside any loop of its own (#651): return nil
    /// from the block, then from every block that called it in bytecode, and
    /// stop what called the last one — an in-VM iterator loop answers nil, a
    /// `def` returns nil, and at a nested run's edge (a native iterator) the
    /// run ends with `RuntimeError::BlockBreak`, which the iterator's
    /// dispatch turns into nil.
    BlockBreak,
    /// `this` in a function outside any class: the receiver it was called on
    /// (`instance_eval(f)`, a function given to `define_method`), in slot 0.
    /// Called as a function it has none, and slot 0 holds the function itself:
    /// raise.
    ThisOutsideClass,

    // --- Collections ---
    /// Build an array from N elements on the stack.
    Array(u16),
    /// Push value onto array at top of stack. Stack: [..., array], value on top.
    /// Pops value, leaves array on stack.
    ArrayPush,
    /// Replace the private cleanup stack with its last action or nil.
    PopDefer,
    /// A literal match arm: pop the literal and the subject, push whether
    /// they match (`pattern_matching::literal_pattern_equal`: same kind,
    /// same value — `1` is not `1.0`).
    MatchLiteral,
    /// `object.name << value`, `[object, value]` on the stack: writes the
    /// association when `name` is one of a model's, pushes onto the member
    /// otherwise. Operand is the constant index of the name.
    ShovelMember(u16),
    /// An assignment to the constant named at this index: raises. The value
    /// is on the stack, computed first as for any assignment.
    AssignConst(u16),
    /// `CONST << value`: pushes onto an array, raises on a string, which an
    /// append would replace. Pops both, pushes the array.
    ShovelConst(u16),
    /// `recv.push(x)`: [`Op::ArrayPush`] when `recv` is an array, and the
    /// ordinary method call `push` otherwise — a user class with a `push`
    /// method got "can only push to arrays" (#638). Stack: [..., recv, x] →
    /// [..., result]. `<<` keeps `ArrayPush`.
    PushMethod,
    /// Build a hash from N key-value pairs on the stack (2*N values).
    Hash(u16),
    /// Build a hash from a precomputed HashKey list (constant pool index `keys_idx`)
    /// and N values on the stack. Used for hash literals with all-literal keys —
    /// avoids pushing/converting keys at runtime.
    HashWithKeys(u16, u16),
    /// Push a fresh array of the elements of the `Constant::LiteralList` at
    /// the operand: an array literal made only of literals (`["draft",
    /// "sent"]`), built in one dispatch instead of a `Constant` per element
    /// and an `Array`. A new array on every evaluation, as before.
    LiteralArray(u16),
    /// `[<literals>].includes?(x)` — or `include?`, `contains`, `contains?`
    /// — with `x` on top of the stack: `x` is replaced by whether the
    /// `Constant::LiteralList` at the first operand holds it, compared with
    /// `==` as `Array#includes?` compares, and no array is built.
    ///
    /// The second operand is the method's name constant when the call would
    /// have compiled to `CallMethod`, whose gate lets a user-defined Array
    /// method of that name take the call (the op then builds the array and
    /// calls it); [`NO_USER_METHOD`] when it would have been `CallMethodById`,
    /// which has no such gate.
    LiteralListIncludes(u16, u16),
    /// Build a range from two values on the stack; the operand says whether
    /// its end is left out (`...`).
    Range(bool),
    /// Get element at index: stack has [obj, index].
    GetIndex,
    /// Set element at index: stack has [obj, index, value].
    SetIndex,
    /// Build a string from N parts on the stack (for interpolation).
    BuildString(u16),
    /// Append an array's elements to the array below it: [array, xs] ->
    /// [array] (`[a, ...xs]`). Two hashes: the entries of the second are
    /// set in the first, the way a hash literal too long for one `Hash` is
    /// built.
    Spread,

    // --- Objects ---
    /// Get a property: `(name constant, method id, zero-arg mask)`.
    ///
    /// The last two are for a paren-less call of a zero-argument builtin,
    /// `h.length` or `s.blank?`: the name's `resolve_method_id`, and the
    /// receiver types it is a zero-argument builtin of
    /// (`method_registry::zero_arg_receiver_mask`; 0 when the id is unknown).
    /// With them the fast tier answers the call by id, as `CallMethodById`
    /// answers `h.length()`, instead of handing it to the general arm to
    /// resolve by name (`method_table::bare_zero_arg`). Emit through
    /// `Compiler::get_property_op`, which computes them.
    GetProperty(u16, u16, u16),
    /// `GetProperty` for the read half of `obj.x ||= v` / `&&=` / `??=`: an
    /// instance that has no such property pushes Null instead of raising, so
    /// `@items ||= []` can initialise a field nothing has set yet.
    GetPropertyOrNull(u16),
    /// `GetProperty` for the callee of a member call with named arguments
    /// (`node.to_xml(indent: 2)`, `Xml.document("rss", version: "2.0")`): a
    /// native method of a non-model instance or class is read, not
    /// auto-invoked, as the tree-walker resolves a callee. Anything else
    /// reads as `GetProperty`.
    GetMethod(u16),
    /// Set a property by name constant index.
    SetProperty(u16),
    /// A declared field's default, written by the constructor before its
    /// body runs: a plain store, without `SetProperty`'s write rules (a
    /// `const` field takes its value here; on a model, a `_`-prefixed or
    /// translated field is set as the tree-walker's field initialisation
    /// sets it). Same stack effect as `SetProperty`.
    InitProperty(u16),

    // --- Classes ---
    /// Create a class with the given name constant index.
    Class(u16),
    /// Create a mixin module with the given name constant index.
    Module(u16),
    /// Set up inheritance: stack has [subclass, superclass].
    Inherit,
    /// Mix a module into a class: stack has [class, module]. Leaves class.
    Include,
    /// Mix a module's instance methods in as class methods. Same stack as Include.
    Extend,
    /// Record that the class on top of the stack `implements` the interface
    /// named by the constant (for `is_a?` / `implements?`). Leaves the class.
    Implements(u16),
    /// `interface A extends B`: record that the interface named by the
    /// first constant extends the one named by the second. Stack untouched.
    InterfaceParent(u16, u16),
    /// Mark the class on top of the stack `abstract` (`X.new` raises).
    /// Leaves the class.
    Abstract,
    /// Mark the class on top of the stack as the value of an interface
    /// (`X.new` raises) and record it with the interfaces it extends (its
    /// `interfaces`, set by the `Op::Implements` before). Leaves the class.
    Interface,
    /// Add a method to a class. Name from constant index.
    Method(u16),
    /// Add a static method to a class. Name from constant index.
    StaticMethod(u16),
    /// Instantiate a class with N constructor arguments.
    New(u8),
    /// `super(args…)` inside a constructor: run the defining class's
    /// superclass constructor with `this` (already in the callee slot) and
    /// `argc` args.
    CallSuperInit(u8),
    /// `super.method(args…)`: dispatch `method` (name constant) on the
    /// defining class's superclass with `this` in the callee slot.
    CallSuperMethod(u16, u8),
    /// `super.name` with no parentheses: `this` on the stack is replaced by
    /// the instance's field of that name, or by what the superclass's method
    /// answers. Operand is the constant index of the name.
    GetSuper(u16),
    /// Add a field with initializer to a class. Name from constant index.
    Field(u16),
    /// Add a static field with initializer to a class. Name from constant index.
    StaticField(u16),
    /// Add a const field to a class. Name from constant index.
    ConstField(u16),
    /// Add a static const field to a class. Name from constant index.
    StaticConstField(u16),
    /// Duplicate the value directly beneath the top of the stack:
    /// `[..., a, b] -> [..., a, b, a]`. Used by class-level DSL calls to
    /// prepend the class as arg 0 after evaluating the callee.
    DupSecond,
    /// `translate "title", "body"` inside a Model subclass body. Pops `argc`
    /// field names, peeks the class underneath, registers them on the model
    /// registry, and leaves the class on the stack.
    ClassTranslate(u8),
    /// A class's `static { … }` block, compiled as a function: pops it, peeks
    /// the class underneath and runs it to completion with the class as
    /// `this`, its value dropped. The class stays on the stack.
    RunStaticBlock,
    /// A module's `included do … end` (`true`) or `extended do … end`
    /// (`false`) body, compiled as a function: pops it and adds it to the
    /// module underneath, which stays on the stack.
    AddMixinHook(bool),
    /// After `Inherit`: when the class on top is a model, start collecting
    /// the callbacks and validations its body declares.
    BeginModelBody,
    /// The class body has run: install what `BeginModelBody` collected.
    EndModelBody,
    /// A class body that reads its own constants starts: remember the class
    /// on top of the stack (it stays there) for `ClassBodyClass`.
    EnterClassBody,
    /// That class body has run: forget its class.
    LeaveClassBody,
    /// Push the class whose body is running: a bare `KINDS` in
    /// `validates("kind", {"inclusion": KINDS})` reads its constant (#1351).
    ClassBodyClass,
    /// `state_machine :field do ... end` inside a class body. Pops `block` and
    /// `field`, peeks the class underneath, runs the builder block on the VM,
    /// finalises the state machine on the class, and leaves the class on stack.
    StateMachine,

    // --- Exceptions ---
    /// Begin a try block. Operands: catch_offset, finally_offset.
    TryBegin(u16, u16),
    /// End a try block (pop exception handler).
    TryEnd,
    /// Resolve a `Future` on top of the stack in place, raising its error
    /// here. Emitted inside a postfix `rescue`, so a failed `HTTP.request`
    /// is caught by the `rescue` on its call rather than at the first read.
    ForceFuture,
    /// Throw the top of stack as an exception.
    Throw,
    /// Raise a runtime error with the message of the constant at this index
    /// (an invalid Decimal literal, raised where it is evaluated).
    Raise(u16),
    /// Check if exception (top of stack) matches a class name. If no match, jump forward.
    /// Operands: (name_constant_idx, jump_if_no_match). Does NOT pop the value.
    CatchMatch(u16, u16),
    /// Re-throw the exception on top of stack (no typed catch matched).
    Rethrow,
    /// Pop exception value, push fallback (for postfix rescue).
    PopHandler,

    // --- Iterators ---
    /// Pop iterable, push iterator state.
    GetIter,
    /// Pop two ints (start, end), push IterState::Range directly (zero
    /// allocation); the operand is [`Op::Range`]'s.
    GetIterRange(bool),
    /// Pop what the element's `ArrayPush` / `SetIndex` left on the stack,
    /// then refuse once the result of a comprehension over a range, the
    /// array or hash in local `slot`, holds more than `SOLI_MAX_RANGE_LEN`
    /// elements (`limits::check_comprehension_len`): the range is counted,
    /// not built, so this is what bounds the allocation. Takes the place of
    /// the `Pop` that ends each element.
    PopRangeComprehension(u16),
    /// Advance iterator or jump to exit offset.
    ForIter(u16),
    /// Specialized ForIter for ranges: inline range check + increment, no method call.
    ForIterRange(u16),

    // --- I/O ---
    /// Print N values from the stack.
    Print(u8),

    // --- Import ---
    /// Import a module by path constant index.
    Import(u16),

    // --- JSON ---
    /// Parse JSON string: pops string, pushes Value.
    JsonParse,
    /// Stringify value: pops value, pushes string.
    JsonStringify,

    // --- Templates ---
    /// Write a view's output: pops a value, appends it to `Vm::template_out`
    /// (HTML-escaped when the operand is true, as `<%= %>`; raw for `<%- %>`
    /// and literal text), pushes nothing. Emitted only for the `__tpl_write` /
    /// `__tpl_write_raw` intrinsics a compiled template is made of: as a
    /// statement the op stands alone, and where the call is used as a value
    /// the compiler pushes its Null after it.
    TemplateWrite(bool),
    /// Call attr(x) directly under an escaped write. Leave the escaping to
    /// TemplateWrite(true) for the builtin, call a shadowing function normally.
    TemplateAttrCall,
    /// Write a string constant to `Vm::template_out` as is (a template's
    /// literal text), pushing nothing: no `Value` is built for the text.
    TemplateWriteConst(u16),
    /// A template `for` loop's iterable, as the template renderer iterates it:
    /// pops a value and pushes a hash as an array of `[key, value]` pairs, a
    /// `grouped {}` placeholder as its rows, anything else as is.
    TemplateIter,
    /// Whether a template loop's iterable is a hash (a `grouped {}`
    /// placeholder is its rows): pops it, pushes a Bool. `hash.each do
    /// |k, v|` in a view asks it once, before the loop.
    TemplateIsHash,
    /// Start capturing a template's output: the page so far is set aside and
    /// writes go to a fresh buffer. Pushes Null.
    TemplateCaptureStart,
    /// End the innermost capture: pushes what was written since its start, as
    /// a string, and resumes the page it set aside.
    TemplateCaptureEnd,
    /// A component block: pops the captured body, the props and the name, and
    /// writes `components/<name>` rendered with the props plus `content`.
    /// Pushes Null.
    TemplateComponent,
    /// `<%= render "name" %>`: pops the context and the name, and writes that
    /// partial raw (it escaped its own output). Pushes Null.
    TemplatePartial,
    /// A `content_for` block: pops the captured body and the name and appends
    /// the body to that name's store. Pushes Null.
    TemplateContentFor,
    /// `<%= yield %>`: pops the template's `locals`. In a layout, writes the
    /// page; in a component rendered with a block, the block's body, as is.
    /// Elsewhere writes the `content` the template was passed, escaped, or
    /// nothing in a partial or component that was passed none, and fails in a
    /// view. Pushes Null.
    TemplateYield,
    /// `<%= yield "name" %>`: pops the name and writes that `content_for`
    /// slot, nothing when it was not filled (a failure in a view). Pushes
    /// Null.
    TemplateYieldNamed,
    /// A component block starts: the names its body captures are its own
    /// slots (`content_store`). Pushes Null.
    TemplateSlotsStart,
    /// The component block's render is over, its slots go. Pushes Null.
    TemplateSlotsEnd,
    /// A jump leaves `n` captures and `m` component blocks unfinished: what
    /// they captured is dropped and the page set aside resumes. Pushes
    /// nothing.
    TemplateUnwind(u16, u16),

    // --- Super-instructions (optimized compound ops) ---
    /// Increment a local integer by 1: local[slot] += 1
    /// Replaces: GetLocal(slot), Constant(1), Add, SetLocal(slot), Pop
    IncrLocal(u16),
    /// Decrement a local integer by 1: local[slot] -= 1
    DecrLocal(u16),
    /// Compare two locals with <=: push(local[a] <= local[b])
    LessEqualLocalLocal(u16, u16),
    /// Get local and add int constant: push(local[slot] + constant_int)
    AddLocalConst(u16, u16),
    /// Assign top of stack to local (without extra pop): local[slot] = pop()
    ///
    /// Replaces `SetLocal(slot), Pop`, which is what an assignment statement
    /// compiles to (`fuse_set_local_pop`). The parameter-default prologue
    /// emits it directly.
    SetLocalPop(u16),
    /// `local[a] += local[b]` entirely in place: no push, no pop, one dispatch.
    ///
    /// The stack round-trip these replace is not free — a `Value` is 24 bytes and
    /// carries drop glue (five variants hold an `Rc`), so a push/pop pair is a
    /// 24-byte move plus a drop check, not a register spill. Accumulator loops
    /// (`s = s + i`) are the single most common shape in hot Soli code.
    ///
    /// String locals append with `EcoString::push_str`, which grows the buffer
    /// in place when this slot is the string's only owner. `buf = buf + piece`
    /// in a loop is then linear.
    AddLocalsInPlace(u16, u16),
    /// `local[slot] += string_constant`, in place. Same growth rule as
    /// [`Op::AddLocalsInPlace`] for strings. Other types of local fall back
    /// to a normal add against that constant.
    AppendLocalConst(u16, u16),
    /// `local[slot] += constant` for an Int or Float constant other than an
    /// Int 1 (that is [`Op::IncrLocal`]), in place: no push, no pop.
    ///
    /// Replaces `GetLocal(slot), Constant(c), Add, SetLocal(slot), Pop`, which
    /// was otherwise `AddLocalConst, SetLocalPop`. An Int overflow raises and
    /// leaves the local as it was; any other pair of types goes through the
    /// general `+`.
    AddLocalConstInPlace(u16, u16),
    /// `local[slot] -= constant`, in place, as [`Op::AddLocalConstInPlace`]
    /// (an Int 1 is [`Op::DecrLocal`]).
    SubLocalConstInPlace(u16, u16),
    /// `local[slot] *= constant`, in place, as [`Op::AddLocalConstInPlace`].
    MulLocalConstInPlace(u16, u16),
    /// `local[slot] << value`. Pops the value and, below it, the local as it
    /// was read before the value ran. An array is pushed into; a string local
    /// appends a string. The resulting local is pushed, matching `<<`
    /// returning its left operand.
    AppendLocal(u16),
    /// `global << value`. Same as [`Op::AppendLocal`] for a global name.
    AppendGlobal(u16),
    /// `upvalue << value`. Same as [`Op::AppendLocal`] for a captured
    /// variable, so a closure appending to an outer string edits that string.
    AppendUpvalue(u16),
    /// `local = local + value` (and `local += value`) with a right-hand side
    /// the peepholes above do not cover. Pops the value and, below it, the
    /// local as read before the value ran; stores and pushes the sum. A string
    /// grows in place when the local still holds it, as for
    /// [`Op::AppendLocal`]; any other pair adds like [`Op::Add`].
    AddAssignLocal(u16),
    /// [`Op::AddAssignLocal`] for a captured variable.
    AddAssignUpvalue(u16),
    /// [`Op::AddAssignLocal`] for a global name (a string constant index).
    AddAssignGlobal(u16),
    /// `global = global + string_constant`, appending into the global when it
    /// is a string. No stack traffic.
    AppendGlobalConst(u16, u16),
    /// Combined LessEqual + JumpIfFalse: pop two, compare <=, jump if false.
    TestLessEqualJump(u16),
    /// Combined Less + JumpIfFalse: pop two, compare <, jump if false.
    TestLessJump(u16),
    /// A bare name inside an instance method that is no local and no global
    /// the compiler knows (`_label`). Pops `this`; pushes the global of that
    /// name when one exists, else `this.name` read like `@name` (a zero-arg
    /// method runs). Neither: "Undefined variable".
    SelfOrGlobal(u16),
    /// After `Method`: mark that instance method private on the class left on
    /// the stack (`private def x` or a method under a `private` section).
    MarkPrivate(u16),
    /// After `Method`: mark that instance method protected on the class left
    /// on the stack.
    MarkProtected(u16),
    /// The callee half of a bare call inside an instance method (`_tax(2)`):
    /// `this` is on the stack; replaced by the global when one exists, left in
    /// place as the receiver when `this` has the method. Either way a marker
    /// is pushed above it that records the decision, so the call half does not
    /// redo it: `Null` for the global, the defining `Class` for a compiled
    /// method, `true` for any other method. Neither: "Undefined variable",
    /// before the arguments run.
    SelfOrGlobalCallee(u16),
    /// The call half, on `[callee, marker, args…]`: drops the marker, then
    /// calls the global, or enters the method on the receiver
    /// `SelfOrGlobalCallee` left — a call on `self`, so a private method is
    /// allowed.
    CallSelfOrGlobal(u16, u8),
    /// `CallSelfOrGlobal` with labelled arguments (`_scale(factor: 2)` in a
    /// method): (name_constant_idx, argc, names_idx). A global takes them as
    /// `CallNamed` would; otherwise they bind as for `CallMethodNamed`.
    CallSelfOrGlobalNamed(u16, u8, u16),
    /// Follows a bare read (`signed_in?`, no parens) that may hold a function:
    /// a zero-argument def, or a builtin the tree-walker calls bare, is called
    /// with no arguments and its result replaces it; any other value — a
    /// lambda (`<lambda>`) among them — is left as read.
    AutoInvoke,
    /// No-op: does nothing (placeholder after peephole optimization)
    Nop,
    /// Line coverage: record a hit for this line of the function's source file.
    /// Emitted at the start of each statement ONLY when a coverage tracker was
    /// installed at compile time (`soli test --coverage`), so an ordinary
    /// `soli serve` compiles none and pays nothing. Without it, code run on
    /// the VM was never counted: once every action ran there (2.6.2), a suite
    /// that covered 97% of an app reported 63%.
    CoverLine(u32),
    /// A statement begins on this line: the step debugger's stop point.
    /// Emitted at the start of each statement ONLY when a debugging session
    /// was open at compile time (`soli dap`), so nothing else pays for it.
    /// Kept apart from `CoverLine`, which also marks the continuation lines
    /// of a multi-line expression: a debugger stops on statements, as the
    /// tree-walker does.
    DebugStmt(u32),
    /// `debug()` as a statement, compiled only with a debugger attached: the
    /// program stops here (a breakpoint in the source).
    DebugBreak,
    /// Combined property access + call: receiver is below args, method name from constant.
    /// Avoids allocating Value::Method intermediary.
    /// Fields: (name_constant_idx, argc, block). `block` is true when the
    /// last argument was written as a block (`xs.map { |x| … }`): such a call
    /// always lets a primitive user method (`Array.define_method`) outrank the
    /// builtin, where a block-less one may not — see
    /// `builtin_outranks_user_method`.
    CallMethod(u16, u8, bool),
    /// Like CallMethod but with a resolved method ID for direct dispatch (no string matching).
    /// Fields: (name_constant_idx, argc, method_id, block). Falls back to string dispatch for classes.
    CallMethodById(u16, u8, u16, bool),
    /// A method call with labelled arguments (`obj.m(k: v)`): the receiver,
    /// then `argc` slots labelled by the `ArgNames` constant `names_idx`.
    /// Fields: (name_constant_idx, argc, names_idx). The method is resolved
    /// as `CallMethod` resolves it and its parameters bound by name, with the
    /// receiver kept as `this`.
    CallMethodNamed(u16, u8, u16),
    /// Specialized hash get with a compile-time constant string key.
    HashGetConst(u16),
    /// Specialized hash has_key? with a compile-time constant string key.
    HashHasKeyConst(u16),
    /// Specialized hash set with a compile-time constant string key.
    /// Stack: [..., hash, value]
    HashSetConst(u16),
    /// Specialized local-hash get with a compile-time constant string key.
    HashGetLocalConst(u16, u16),
    /// `local["a"]["b"]` — the controller shape (`req["params"]["id"]`).
    HashGetLocalConst2(u16, u16, u16),
    /// `global["a"]["b"]`.
    HashGetGlobalConst2(u16, u16, u16),
    /// TOS `hash["a"]["b"]` after a computed receiver.
    HashGetConst2(u16, u16),
    /// Specialized local-hash has_key? with a compile-time constant string key.
    HashHasKeyLocalConst(u16, u16),
    /// Specialized local-hash set with a compile-time constant string key.
    /// Stack: [..., value]
    HashSetLocalConst(u16, u16),
    /// Specialized global-hash get with a compile-time constant string key.
    HashGetGlobalConst(u16, u16),
    /// Specialized global-hash has_key? with a compile-time constant string key.
    HashHasKeyGlobalConst(u16, u16),
    /// Specialized global-hash set with a compile-time constant string key.
    /// Stack: [..., value]
    HashSetGlobalConst(u16, u16),

    // --- Additional super-instructions for local arithmetic ---
    /// Subtract two locals: push(local[a] - local[b])
    SubLocalLocal(u16, u16),
    /// Multiply two locals: push(local[a] * local[b])
    MulLocalLocal(u16, u16),
    /// Divide two locals: push(local[a] / local[b])
    DivLocalLocal(u16, u16),
    /// Modulo two locals: push(local[a] % local[b])
    ModLocalLocal(u16, u16),
    /// Subtract constant from local: push(local[slot] - constant)
    SubLocalConst(u16, u16),
    /// Multiply local by constant: push(local[slot] * constant)
    MulLocalConst(u16, u16),
    /// Divide local by constant: push(local[slot] / constant)
    DivLocalConst(u16, u16),
    /// Local modulo constant: push(local[slot] % constant)
    ModLocalConst(u16, u16),
    /// Combined Greater + JumpIfFalse: pop two, compare >, jump if false.
    TestGreaterJump(u16),
    /// Combined GreaterEqual + JumpIfFalse: pop two, compare >=, jump if false.
    TestGreaterEqualJump(u16),
    /// Combined NotEqual + JumpIfFalse: pop two, compare !=, jump if false.
    TestNotEqualJump(u16),
    /// Combined Equal + JumpIfFalse: pop two, compare ==, jump if false.
    TestEqualJump(u16),
    /// Compare locals: push(local[a] < local[b])
    LessLocalLocal(u16, u16),
    /// Compare locals: push(local[a] > local[b])
    GreaterLocalLocal(u16, u16),
    /// Compare a local with a constant: push(local[slot] < constants[c]).
    /// The fused form of `GetLocal, Constant, Less`.
    LessLocalConst(u16, u16),
    /// push(local[slot] <= constants[c])
    LessEqualLocalConst(u16, u16),
    /// push(local[slot] > constants[c])
    GreaterLocalConst(u16, u16),
    /// push(local[slot] >= constants[c])
    GreaterEqualLocalConst(u16, u16),
    /// Check if local != constant, push bool
    NotEqualLocalConst(u16, u16),
    /// Check if local == constant, push bool
    EqualLocalConst(u16, u16),
    /// Jump if value is null (for ?? operator fast path)
    JumpIfNull(u16),
    /// Jump if value is not null (for optional chaining)
    JumpIfNotNull(u16),
    /// `if local` / `while local`: jump `offset` when `local[slot]` is falsy.
    /// The fused form of `GetLocal(slot), JumpIfFalse` — one dispatch, and
    /// nothing pushed or popped. Peephole-only (not patched by `patch_jump`).
    JumpIfLocalFalsy(u16, u16),
    /// `unless local` / `if !local`: jump `offset` when `local[slot]` is
    /// truthy. The fused form of `GetLocal(slot), Not, JumpIfFalse`.
    JumpIfLocalTruthy(u16, u16),
    /// Check if two locals are equal, push bool
    EqualLocalLocal(u16, u16),
    /// Check if two locals are not equal, push bool
    NotEqualLocalLocal(u16, u16),
    /// Get local by index, then get property (common in loops):
    /// `(slot, name constant, method id, zero-arg mask)`, the last three as
    /// in `GetProperty`.
    GetLocalProperty(u16, u16, u16, u16),
    /// Get local, get index, push result
    GetLocalIndex(u16, u16),
    /// `obj[arr[idx]]` with all three in locals. The `h[keys[i]]` shape of
    /// every keyed loop: two GetIndex dispatches plus three GetLocals collapse
    /// to one lookup.
    GetNestedIndex(u16, u16, u16),
    /// `acc += obj[arr[idx]]` in place. The body of `total = total + h[keys[k]]`.
    AddNestedIndex(u16, u16, u16, u16),
    /// `obj[arr[idx]] = val` with all four in locals. No stack traffic.
    SetNestedIndex(u16, u16, u16, u16),
    /// Push the `index`-th payload field of the enum instance in `slot`, for
    /// the variant named by the constant at `variant_idx`.
    ///
    /// An enum variant's payload field *names* live in the class's
    /// `__enum_variants` metadata, so the mapping from position to field name
    /// is only known once the instance is in hand — hence an opcode rather
    /// than a compile-time `GetProperty`.
    EnumPayload(u16, u16, u8),
    /// Whether the enum instance in local `slot` has a payload field at
    /// position `index` of variant `variant_idx`: a pattern binding more
    /// fields than the variant has does not match (#639), as on the
    /// tree-walker — `EnumPayload` reads a missing one as nil.
    EnumHasPayload(u16, u16, u8),
    /// Match-pattern type test: peek the top value, jump by the operand when it
    /// is NOT of the named type. Peeks rather than pops so the value is still
    /// there to be bound by a `Typed` pattern.
    ///
    /// Distinct from `CatchMatch`, which tests only class instances because a
    /// `catch` clause can only name a class. A `Typed` match pattern also names
    /// primitives (`Int s`, `String s`), so this mirrors the tree-walker's
    /// pattern rules instead.
    MatchType(u16, u16),
    /// Array-pattern shape test on a local: push `true` when the value in
    /// `slot` is an Array whose length is exactly `len` (`at_least == 0`), or
    /// at least `len` (`at_least != 0`, a pattern with `...rest`).
    ///
    /// One op for what was `MatchType("Array")`, `Pop`, a `length` property
    /// read through the generic member path, a constant and a comparison. The
    /// length is the native one, which is what the tree-walker reads too: a
    /// user-defined `Array#length` is consulted by neither engine.
    MatchArrayLen(u16, u16, u8),
    /// Push `arr[start..]` of the Array in `slot`, as a new Array: the
    /// `...rest` of an array pattern, once `MatchArrayLen` has proven the
    /// length. Empty when the value is not an Array or is shorter. Native, as
    /// in the tree-walker, rather than a `slice` method call.
    ArrayRestLocal(u16, u16),
    /// Discard the innermost `for` iterator.
    ///
    /// `ForIter` pops it when the sequence is exhausted, which is the only way
    /// a loop used to end. `break` leaves without reaching that, so it emits
    /// this first — otherwise the abandoned iterator stays on `iter_stack` and
    /// the next loop to run resumes on it. Same leak `return` and `throw` had.
    PopIter,
}

/// [`Op::LiteralListIncludes`]'s second operand when no user-defined Array
/// method can take the call.
pub const NO_USER_METHOD: u16 = u16::MAX;

/// Every opcode that advances `ip` by one of its operands.
///
/// Three separate places have to know this set, and each kept its own
/// hand-written copy until they drifted apart:
///
/// * `Chunk::patch_jump` — fills a target in after the fact. Fails **loudly**
///   (it panics on an unlisted opcode), so drift here surfaces immediately.
/// * `is_jump_target` in the peephole — an opcode missing here lets the
///   optimizer fuse the instruction a branch lands on, so the branch arrives in
///   the middle of a fused pair.
/// * `compact_nops` — an opcode missing here keeps a stale offset after fusion
///   shifts the code. `TryBegin` was missing, and the resulting one-instruction
///   overshoot into a `catch` body produced garbage locals, skipped handlers,
///   and an out-of-bounds panic.
///
/// The last two fail *silently*, which is why this list exists: the test
/// `every_branch_op_is_remapped_by_compaction` walks it and holds them to it.
/// **Add a branch opcode here when you add one to `Op`** — the operand values
/// are placeholders, only the variants matter.
///
/// `Loop` is deliberately absent: it is the one backward branch, so it does not
/// share the forward-offset arithmetic the others do, and it is checked
/// separately.
pub const FORWARD_BRANCH_OPS: &[Op] = &[
    Op::Jump(0),
    Op::JumpIfFalse(0),
    Op::JumpIfTrue(0),
    Op::JumpIfFalseNoPop(0),
    Op::JumpIfTrueNoPop(0),
    Op::JumpIfNull(0),
    Op::JumpIfNotNull(0),
    Op::NullishJump(0),
    Op::JumpIfParamSupplied(0, 0),
    Op::ForIter(0),
    Op::ForIterRange(0),
    Op::CatchMatch(0, 0),
    Op::TestLessJump(0),
    Op::TestLessEqualJump(0),
    Op::TestGreaterJump(0),
    Op::TestGreaterEqualJump(0),
    Op::TestNotEqualJump(0),
    Op::TestEqualJump(0),
    Op::JumpIfLocalFalsy(0, 0),
    Op::JumpIfLocalTruthy(0, 0),
    Op::MatchType(0, 0),
    // Two targets, and neither name says "jump".
    Op::TryBegin(0, 0),
];

# Native Kernels

When a script loads, Soli compiles some of its functions and methods to machine code: those typed
`Int`, `Float`, `Bool` or an array of one (`Int[]`) end to end, whose bodies only compute, branch,
loop, read and write such arrays, and call each other. A method may use the typed fields of its
class. Everything else runs exactly as before, on the bytecode VM. Nothing has to be turned on, and
the results are the same either way — including the errors.

```soli
def fib(n: Int) -> Int
  return n if n < 2

  fib(n - 1) + fib(n - 2)
end

print(fib(32))   # 2178309
```

`fib` above is compiled with [Cranelift](https://cranelift.dev) before the first line runs. It
takes about a millisecond for a script's functions (0.4–1.2 ms measured).

## What it changes

Measured on Linux x86-64, total wall time of the process (median of 5), 3–4 ms of which is
start-up. "Before" is Soli 2.10.0, which had no kernels:

| | tree-walker before | `--vm` before | with kernels | Ruby 4.0.7 | Ruby `--yjit` |
|---|---:|---:|---:|---:|---:|
| `fib(32)` | 2259 ms | 491 ms | **12 ms** | 162 ms | 53 ms |
| a 20M-iteration Float loop in a function | 6156 ms | 1387 ms | **23 ms** | 601 ms | 599 ms |

The loop is:

```soli
def run(n: Int) -> Float
  sum = 0.0
  i = 0
  while i < n
    sum = sum + (i % 7) * 1.5
    i = i + 1
  end
  sum
end

print(run(20000000))   # 89999995.5
```

Methods and arrays gain as much. The [Sudoku solver](#methods-and-fields) below, on a grid that
takes 3,417,156 tries, on another machine (Ryzen 7 255, best of the runs, time inside `solve`):

| | |
|---|---:|
| Soli without kernels | 47.7 s |
| Ruby 4.0.10 | 20.1 s |
| Ruby 4.0.10 `--yjit` | 9.9 s |
| **Soli with kernels** | **0.56 s** |
| Rust `-O3`, the same class on a `[u8; 81]`, no overflow check | 0.13 s |

What separates the kernel from Rust: a cell of a Soli array takes 24 bytes and says what it holds,
and the kernel checks that, each index and each overflow.

This covers numeric code only. A function that touches a string, a hash, another object or most
builtins is not compiled, and runs at the speed it always did.

A call to a small kernel — up to about the size of a loop with a few statements; `fib` qualifies —
is compiled as a copy of the callee's body inside the caller, one level deep. The early exit
`return n if n < 2` then costs a branch instead of a call: `fib(42)` went from 1453 ms to 890 ms
with this alone. The copy checks the call depth and declines exactly as the call would have.

With kernels off (`SOLI_NATIVE=0`), `fib(32)` takes about 500 ms on today's VM against 486 ms in
2.10.0: a script on the VM now checks a function's declared return type on every return, as the
tree-walker always has, and that check costs about 3%. Without the `-> Int`, the same function
takes 488 ms, as before.

## Compared with Rust, C and Spinel

`fib(40)` with `n` read from the command line, so no compiler can work it out in advance. Best of
5, start-up included, same machine:

| | `fib(40)` | |
|---|---:|---|
| C, `gcc -O2` | 95 ms | one of the two calls becomes a loop (see below) |
| Rust `-O3`, unchecked arithmetic | 181 ms | overflow wraps around silently |
| **Rust `-O3`, checked arithmetic** | **360 ms** | `checked_add`/`checked_sub`, as Soli checks |
| **Soli** (a `soli build` executable) | **344 ms** | |
| Spinel (Ruby compiled to C) | 4 ms | gcc changes the algorithm — see below |

**Soli is on par with Rust once both check for overflow.** A kernel raises `integer overflow` where
release-mode Rust silently wraps around; each check is a compare and a branch, and that, not the
calls, is the gap to unchecked Rust. It is a guarantee of the language, so the kernel keeps it.

**C and Spinel do less work, not the same work faster.** gcc at `-O2` rewrites `fib`:

- Without an overflow check, it turns the second recursive call into a loop with an accumulator:
  about half the calls disappear.
- With one — Spinel always emits it, because Ruby raises on overflow — that rewrite is no longer
  allowed, and gcc takes a stronger route instead. It proves `fib` *pure* (no side effects, the
  result depends only on `n`: the `ipa-pure-const` pass), inlines several levels of the
  recursion, and computes once the calls that now appear more than once — `fib(n-3)`, `fib(n-4)`…
  It is memoization over a few levels, done by the compiler. The work drops from about 1.62ⁿ calls
  to about 1.25ⁿ: `fib(54)` takes 31 ms, where the recursion as written takes over a minute even
  in C.

The second route is easy to reproduce in plain C:

| `fib(42)`, plain C, `gcc -O2` | |
|---|---:|
| without an overflow check | 243 ms |
| **with** `__builtin_add_overflow` and `abort` | **2 ms** |
| the same, `-fno-ipa-pure-const` | 216 ms |

So on `fib`, Spinel's number measures gcc's reasoning about a pure function, not the cost of a call
— as Spinel's own README says of it. Kernels are pure by construction too, and could merge repeated
calls the same way; that pays off only for recursion whose sub-calls overlap, which real code
rarely has and memoizes explicitly when it does.

## Which functions qualify

A function is compiled when all of the following hold:

- It is a **top-level `def`** (also `export def`), a **`static def`** of any class or module (see
  [Static methods](#static-methods)), or an **instance method of a plain class** (see
  [Methods and fields](#methods-and-fields)). Nested functions, constructors and lambdas are not
  compiled.
- **Every parameter is annotated** `Int`, `Float`, `Bool`, `Int[]`, `Float[]` or `Bool[]`, with no
  default value and no block parameter, 16 at most. A function or a static takes at least one; an
  instance method may take none.
- **The return type is annotated** with one of the same types.
- **The name is bound once**: defined by one `def`, and not also assigned elsewhere at the top
  level (`fib = 3`, `catch fib`, a `for fib in …`).
- The body only uses:
  - local variables — bare `x = …` or `let x: Int = …` — and the parameters, which can be
    reassigned;
  - `Int`, `Float` and `Bool` literals;
  - `+ - * / %`, the comparisons `== != < <= > >=`, `!`, unary `-`, `&&` and `||`;
  - `if` / `elsif` / `else`, `unless`, their postfix forms, and the ternary `c ? a : b`;
  - `while`, and `for` over a range (`1..n`, `0...n`) or an array (`for x in xs`,
    `for x, i in xs`), with `break` and `next`;
  - `+= -= *= /= %=`;
  - `return`, postfix `return … if …`, and the implicit return of the last expression;
  - [arrays](#arrays) and [blocks](#blocks), as below;
  - calls to other functions and methods that qualify — recursion and mutual recursion included.

```soli
def gcd(a: Int, b: Int) -> Int
  while b != 0
    let remainder: Int = a % b
    a = b
    b = remainder
  end
  a
end

def clamp(x: Float, low: Float, high: Float) -> Float
  return low if x < low
  return high if x > high

  x
end

def is_even(n: Int) -> Bool
  return true if n == 0

  is_odd(n - 1)
end

def is_odd(n: Int) -> Bool
  return false if n == 0

  is_even(n - 1)
end
```

Anything else in the body — `print`, a string, a hash, an array literal, any other method, a
closure, a global variable, `try`, `nil` — and the function is not compiled. It is not an error:
the function runs as it always did. Three more rules:

- **A local keeps one type.** `x = 1` then `x = 2.5` in the same function is refused (the type
  checker refuses it too).
- **A bare assignment to a global name is refused.** If `total` is a top-level variable or a
  function, then `total = 0` inside a function writes *that* global; a kernel would make it a
  local, so the function is left alone. Rename the local. The name of a builtin (`column`, `print`)
  is a local like another.
- **A variable first assigned inside an `if` or a loop belongs to that block.** Reading it after
  the block is refused. Assign it before the block (`result = 0`).

### Arrays

An array of `Int`, `Float` or `Bool` is lent to the kernel, not copied: a cell read is a memory
read and a check of its type, and what the kernel writes is in the caller's array.

```soli
def sieve(marks: Bool[]) -> Int
  count = 0
  for n in 2...marks.length
    next if marks[n]

    count += 1
    multiple = n * n
    while multiple < marks.length
      marks[multiple] = true
      multiple += n
    end
  end
  count
end

print(sieve((0...100).map { |i| false }))   # 25
```

- `xs[i]`, `xs[-1]`, `xs[i] = v` and `xs[i] += v` are compiled; so are `length`, `size`, `len`,
  `empty?`, and on `Int[]` and `Bool[]` `index_of` and `includes?`. In `xs[i] += v`, the index may
  not call a function or assign a variable.
- A kernel does not make an array or change its length: `[1, 2]`, `push` and `map` leave the
  function to the VM. Build the array outside, and pass it in.
- An array can be returned when it is one of those that came in.

### Blocks

These blocks are compiled as the loops they are, with no call per element: `each` on an array or a
range, `each_with_index` on an array, `n.times`, and `any?` / `all?` on an array or a range. `next`
and `break` work in the first three. `return` inside a block, or any other method with a block,
leaves the function to the VM.

### Methods and fields

An instance method is compiled under the same rules when its class is **plain**: no superclass, no
`include`, not reopened, and nothing in its body but fields, constants, a constructor and methods.
It can then also:

- read and assign `@field` when the class declares the field `Int`, `Float` or `Bool`, among its
  first 32 fields;
- read and write the cells of a field declared `Int[]`, `Float[]` or `Bool[]`;
- call the other compiled methods of the class, as `@name(…)`, `this.name(…)` or `name(…)`.

```soli
class Sudoku
  cells: Int[]
  tries: Int = 0

  new(cells: Int[])
    @cells = cells
  end

  def solve -> Bool
    cell = @cells.index_of(0)
    return true if cell == -1

    for digit in 1..9
      next if @taken?(digit, cell)

      @cells[cell] = digit
      @tries += 1
      return true if @solve
    end

    @cells[cell] = 0
    false
  end

  def taken?(digit: Int, cell: Int) -> Bool
    row = cell / 9
    column = cell % 9
    corner = row / 3 * 27 + column / 3 * 3

    (0...9).any? do |n|
      digit == @cells[row * 9 + n] || digit == @cells[n * 9 + column] ||
          digit == @cells[corner + n / 3 * 9 + n % 3]
    end
  end
end
```

The VM enters a method's kernel only when the method, or one it calls, loops or recurses: for a
two-line method, handing over the object would cost more than it saves. A short method is still
called directly by the kernels that use it.

### Static methods

A `static def` is compiled under the same rules, whatever its class: with a superclass, in a module,
in a model. It may not use a field of the class. It calls other statics as `Price.name(…)`, or as
`@name(…)` and `name(…)` from the same class.

```soli
class Price
  static def with_tax(cents: Int[], rate: Int) -> Int
    total = 0
    for amount in cents
      total += Price.rounded(amount * rate, 100)
    end
    total
  end

  static def rounded(value: Int, by: Int) -> Int
    (value + by / 2) / by
  end
end

print(Price.with_tax([1000, 2550], 120))   # 4260
```

Prefer `Price.rounded(…)` to `@rounded(…)`: `@rounded` means the method of the class the call was
made on. When a subclass inherits `with_tax`, a call on that subclass then runs on the VM.

A class declared twice, even with the same body, has none of its methods compiled.

## Same results, same errors

A kernel either returns the value or **declines**, and when it declines the engine runs the call
itself, as if there were no kernel. Before that, every cell the kernel wrote is put back, and a
field is only written when the kernel has succeeded, so running the call again changes nothing.
Every error is therefore raised by the engine, with the message and line it always had:

- integer overflow (`*`, `+`, `-`, and `-x` when `x` is the smallest Int);
- division by zero, and `-9223372036854775808 / -1`;
- an index outside its array;
- the call-depth limit (256 frames in a release build), and `SOLI_MAX_RANGE_LEN` for a block over a
  range;
- a path through the function that returns no value;
- an argument, a field or a cell of another type than the annotation says — the engine does not
  check those, so `half(3)` on `def half(x: Float) -> Float` runs interpreted, as before;
- a call to a function or a static that is not defined yet, or was redefined since, or to a method
  that a subclass overrides;
- an object with `const` fields, or a frozen one.

A long native loop that overflows at its last iteration is replayed from the start by the engine
to raise the error. That is only the slow path on the way to an error.

Two behaviors worth knowing, because they are the language's and kernels keep them: **every number
is truthy**, `0` and `0.0` included, and **`&&` / `||` return one of their operands**, not a `Bool` (`3 && 5` is `5`).

## Write the hot loop inside the function

Each call from interpreted code into a kernel crosses a boundary: the engine packs the arguments,
calls the machine code and unpacks the result; for a method, it also looks up each field the kernel
uses. Calls between kernels are direct machine calls. So the loop belongs inside the typed
function:

```soli
# Slow: the loop is interpreted, and each iteration crosses into a kernel.
def step(sum: Float, i: Int) -> Float
  sum + (i % 7) * 1.5
end

sum = 0.0
i = 0
while i < 2000000
  sum = step(sum, i)
  i += 1
end
```

On the machine above, those 2 million calls take 0.28 s on the VM (0.42 s with no kernels; 0.59 s
and 0.98 s on the tree-walker); `run(20000000)`, with ten times the iterations inside the function,
takes 23 ms.

## Seeing what was compiled

To find the functions that lack only their types, run [`soli zeus suggest`](zeus.md#types-that-are-enough): it marks what to write.

`SOLI_NATIVE_LOG=1` prints to stderr which functions were compiled, which were refused and why,
and the first decline of each kernel:

```soli
total = 0

def fib(n: Int) -> Int
  return n if n < 2

  fib(n - 1) + fib(n - 2)
end

def add_up(n: Int) -> Int
  total = 0
  i = 0
  while i < n
    total += i
    i += 1
  end
  total
end

def shout(n: Int) -> Int
  print("n = #{n}")
  n
end

def grow(n: Int) -> Int
  x = 1
  i = 0
  while i < n
    x *= 3
    i += 1
  end
  x
end

print(fib(20))
print(grow(100)) rescue print("overflow")
```

```text
$ SOLI_NATIVE_LOG=1 soli log_demo.sl
native: add_up (line 9) refused — assigns `total`, which names a global (line 10)
native: shout (line 19) refused — calls `print` (line 20)
native: fib(Int) -> Int compiled (line 3)
native: grow(Int) -> Int compiled (line 24)
native: 2 kernel(s) compiled in 0.60 ms
6765
native: grow declined (integer overflow) — running it interpreted (logged once)
overflow
```

`add_up` is refused because `total = 0` writes the top-level `total`; `grow(100)` overflows, so
the kernel declines and the engine (the VM, for this script) raises the overflow, which `rescue`
catches.

`SOLI_NATIVE_LOG=2` also prints the Cranelift IR of each kernel.

## Where it applies

- **Scripts**: `soli script.sl`, `soli --vm script.sl`, `soli -e "…"`, and executables built with
  `soli build script.sl` (see [Deployment](deploy.md#script-executables)), which compile them when
  they start, on the machine they run on.
- **Applications**: `soli serve`, in production and with `--dev`, and the commands that load the
  application's files, such as `soli jobs work`. The typed functions of any file under `app/` are
  compiled when the file is loaded, once for all the workers.

They are not compiled under `soli test`, for a coverage run, with a step debugger attached
(`--inspect`), or in the REPL.

### In an application

Most requests read a database and fill a page: there is nothing in them for a kernel. What gains
is a computation written in Soli, such as a checksum, a score or a distance. Put it in a typed function
or a typed `static def`:

```soli
# app/services/checksum.sl
class Checksum
  static def adler(bytes: Int[]) -> Int
    low = 1
    high = 0
    for byte in bytes
      low = (low + byte) % 65521
      high = (high + low) % 65521
    end
    high * 65536 + low
  end
end
```

A kernel keeps to the request's time budget
([`SOLI_HANDLER_TIMEOUT_SECS`](configuration.md)): it looks at the clock every few thousand turns of
its loops, and once the time is up the request answers with the timeout error, as it does without a
kernel.

## Turning it off

```bash
SOLI_NATIVE=0 soli script.sl     # also off, false, no
soli --no-native script.sl
```

If the operating system forbids executable memory (SELinux `deny_execmem`, a hardened macOS
runtime), the log says so and everything runs interpreted. A `soli` built from source without the
`native` Cargo feature has no kernels at all.

## See also

- [Functions](soli-language.md#functions) — declarations, type annotations, return values.
- [Configuration](configuration.md#native-kernels) — `SOLI_NATIVE`, `SOLI_NATIVE_LOG`.
- [Internals: native kernels](internals/native.md) — how the tier is built, for contributors.

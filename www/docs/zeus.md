# Zeus

[Zeus](https://github.com/solisoft/zeus) is a typed, compiled language with Soli's syntax, for the work that is too slow in Soli: loops over large arrays, parsers, codecs, numeric code. Write its functions [inside a Soli file](#inside-a-soli-file), or open a library that you compiled with `Zeus.load`, which gives a class with one method for each function it exports.

Try [native kernels](native-kernels.md) first. A typed Soli function over numbers and arrays of numbers is compiled when it loads, with nothing to build. Zeus is for the rest: bytes and text, structs, scratch memory, or a function that a C program calls too.

```soli
# native/stats.zs holds:
#
# export def summary(xs: Float[], out: Float[]) -> Bool

stats = Zeus.load("stats")
out = [0.0, 0.0]
stats.summary([2, 4, 4, 4, 5, 5, 7, 9], out)
print(out)
```

## Inside a Soli file

Write the functions in the file that uses them, in a `@zeus{ … }` block. Soli compiles it, and the block is a class with one method for each of its functions:

```soli
TextTools = @zeus{
  def count_lines(text: String) -> Int
    lines = 0
    for b in text.bytes
      lines += 1 if _is_newline(b)
    end
    lines
  end

  def _is_newline(b: Byte) -> Bool
    b == 10
  end
}

print(TextTools.count_lines("a\nb\n"))   # 2
```

- Every function at the top level of the block can be called from Soli. One whose name starts with `_` cannot: it is for the others in the block. Neither can a generic one, such as `biggest<T>`.
- A block at the top level of a file of `app/services` is known to the whole application, as a class is. It can also be the value of a variable in a function, or of a `static` field: `static NATIVE = @zeus{ … }`.
- A block does not go in a view. Write it in a service, and call the service from the view.
- `#{…}` puts nothing into a block, except in the strings of its own code: machine code is never made from the data of a program.

A script, `soli test` and `soli serve --dev` compile a block when they run it, in about 80 ms, and keep the result in `~/.cache/soli/zeus` for the next time. Soli [brings the compiler](#the-compiler); `clang` has to be installed. Under `--dev`, an edit of the block is compiled as soon as the file is saved.

A mistake is shown at its line in the Soli file, and so is an index out of bounds when the function runs. `soli check` verifies the calls to a block against the types of its functions and, once the compiler is there, the code of the block too.

### The compiler

Soli comes with Zeus. `install.sh` and `soli update` download the compiler with Soli, to `~/.soli/bin`. Where it is missing, Soli downloads it when the first block needs it. To have it now, for an image or before you go offline:

```bash
soli zeus install
```

- Zeus calls `clang` 16 or later, which Soli does not install: it is the package `clang` on Linux, and comes with the command line tools of Xcode on macOS.
- Each Soli asks for one version of Zeus and holds its SHA-256. A file that is not the one it expects is refused.
- A `zeus` on the `PATH` comes first. There is no download for a Mac with an Intel processor: [build Zeus](https://github.com/solisoft/zeus) there.
- An installation as root leaves the compiler out. Soli downloads it for each user who needs it.
- A server in production downloads nothing. `SOLI_ZEUS_DOWNLOAD=0` keeps Soli from doing it anywhere, and `SOLI_ZEUS_RELEASE_BASE_URL` names a mirror.

### Before a deployment

A server in production does not compile. Compile the blocks of the application first, on the system and the processor family of the server:

```bash
soli zeus build    # writes native/zeus/linux-x86_64/*.so
```

Deploy `native/zeus` with the application. A block that is not there, or that changed since, stops the server as it starts, with the place of the block and the command to run.

`soli build` compiles the blocks itself and puts them in the bundle. For another system (`--target`), run `soli zeus build` there first, and bring its folder of `native/zeus` back. With `--protect`, the bundle does not hold the source of the blocks. An executable made from a single script (`soli build tool.sl`) compiles its blocks on the machine that runs it.

## Find what to write in Zeus

`soli zeus suggest` reads the functions of an application and names those that would gain from Zeus:

```bash
soli zeus suggest
```

```
Worth writing in Zeus

  Crc32.of  app/services/crc32.sl:4
    2 loops, one inside another, over numbers
    def of(text: String) -> Int
    With it: Crc32.xor.
```

Each suggestion has the signature to write, and the functions to take along because the first one calls them. It is a loop alone when the rest of its function needs Soli. A query, a request to another service, an object, a hash with any keys: a loop that holds one stays in Soli.

- Loops inside one another are shown first. `--all` adds the single loops, and those whose data has to change shape: rows that become one array, hashes that become structs. Measure these before you write anything.
- When Zeus is suggested for a function that has, or could have, all the types of a [native kernel](native-kernels.md), the command says what else keeps Soli from compiling it, with the line.

### Types that are enough

Some functions need no Zeus. With types on their parameters and their result, Soli compiles them itself, as native kernels. The command tries this with the compiler of Soli, and marks the types that are missing:

```
Write their types, and Soli compiles them without Zeus

  Totals.sum  app/services/totals.sl:2
    a loop over numbers, one operation a turn
    static def sum(values: Int[]) -> Int
```

One light loop is enough here, since types cost nothing: adding 20 numbers goes from 499 to 137 ns. A function without a loop is not marked, because the call itself takes most of its time.

The types come from what the code does with each value, and `Int` is a guess where decimals could come. A wrong type on a parameter leaves the function as fast as it was. A wrong type on the result raises an error, so check that one.

`--all` also lists the functions that Soli compiles already, thanks to their types.

### Measure first

The code does not say how many times a loop turns, and a loop over ten letters is not worth a library. So measure. Open `/__soli/zeus` under `soli serve --dev`: after a few requests, the functions that took the most time come first. For a script, give the command a [profile](debugging.md):

```bash
soli import.sl --profile
soli zeus suggest --profile soli-profile.folded
```

A coding agent connected to [`soli agent`](debugging.md#attaching-a-coding-agent-soli-agent) has the same report, with these times, in the `zeus_suggest` tool.

`--json` prints the whole report, for a tool. A path reads another folder, or one file: `soli zeus suggest app/services/crc32.sl`.

## Loading

`Zeus.load("stats")` opens `native/libstats.so` of the application (`libstats.dylib` on macOS). A name with a slash or a dot is a path, which has to stay inside the application under `soli serve`.

A library is loaded once for the whole process, however many workers call it, and is never unloaded.

Loading a library runs native code with the rights of the process, like `System.run`. Never build the name from a request.

The library describes its own functions, so there is nothing to declare in Soli. A file that is not a Zeus library, or one built for another version of the calling convention, is refused with a message that says so.

`Zeus.load`, `@zeus` blocks and `Floats` are made for Linux and macOS. So far they have been tried on Linux with an x86-64 processor only: run your tests before a deployment to macOS or ARM64. `Zeus.load` raises on Windows and on the edge build.

## In development

Under `soli serve --dev`, `Zeus.load("stats")` compiles `native/stats.zs` when it first needs it, and again when that file, or one that it imports, has changed. Edit the source, reload the page, and the new version answers. A mistake in the source raises an error with the message of the compiler and its place in the file.

Soli [brings the compiler](#the-compiler), which needs `clang`. Where Zeus cannot work, Soli uses the library that is in `native/` and says why in the log.

The result goes to `tmp/zeus`. The library in `native/` is neither used nor changed. A name given as a path is never compiled.

## In production

Without `--dev`, Soli never runs a compiler. Build the library before you deploy, in your CI for example:

```bash
zeus build native/stats.zs --lib    # writes native/libstats.so
```

- Build it on the system and the processor family of the server. `--native` ties it to the exact processor of the machine that builds it.
- Build it before `soli test`, which does not compile it either.
- The `.gitignore` of a new application leaves out `*.so` files, so a deployment that only pulls the repository does not have the library.
- `soli build` puts the libraries of `native/` in the bundle.

After you replace a library, restart the server.

## What crosses

| Zeus | Soli gives | Soli receives |
|---|---|---|
| `Int` | an int | an int |
| `Float` | a float or an int | a float |
| `Float32` | the same, rounded to 32 bits | a float |
| `Bool` | a bool | a bool |
| `Byte` | an int from 0 to 255 | an int |
| `String` | a string | a string |
| `Int[]`, `Bool[]` | an array | an array |
| `Float[]`, `Float32[]` | an array, or a [`Floats`](#floats) | an array |
| `Byte[]` | an array, or a string or `Bytes` that the function only reads | `Bytes` |

An array that a function returns is a new one, even when it returns one of its arguments.

A wrong argument raises an error that names it: ``Stats.summary: `xs[1]` must be a Float, got string``.

In a script, `HTTP.get` gives a `Future` and goes on while the request runs. Give it to a function as it is: the call waits for the answer, and raises the error of the request if it failed.

```soli
page = HTTP.get("https://example.com/")
print(TextTools.count_lines(page))
```

The items of an array are not awaited: write `await(item)` for a `Future` in one.

## Arrays are copied

A Soli array holds values of any type and a Zeus array is a flat block of memory, so each call copies its arrays in. The ones that the function may change are copied back when it returns; the library says which.

One call over an array is faster than one call for each of its elements. A string is not copied, and neither are `Bytes`, whatever their size, for a `Byte[]` that the function only reads.

A call by itself takes about 50 ns, as much as a call of an empty Soli function. An array adds 0.6 ns for each element, or 1.1 ns when the function changes it.

## Floats

A `Floats` holds numbers side by side in memory, as Zeus does. A function that takes a `Float[]` reads and writes it in place, and nothing is copied:

```soli
samples = Floats.new(5_000_000)      # as many zeros
Signal.filter(samples, 0.5)          # def filter(xs: Float[], by: Float)
print(samples[0], samples.length)
```

To change five million numbers, a call takes 1.3 ms with a `Floats` and 13 ms with an array. Use one for numbers that stay between calls: the weights of a model, samples, a picture.

| Call | Result |
|---|---|
| `Floats.new(n)` | `n` zeros |
| `Floats.from_array(xs)` | the numbers of an array |
| `numbers[i]`, `numbers[i] = x` | as in an array, from the end when `i` is negative |
| `numbers.length` | how many there are |
| `numbers.fill(x)` | writes `x` everywhere, and gives the `Floats` back |
| `numbers.to_array` | a new array |

- Its length does not change.
- `for x in numbers` goes through it. For `map` and the other methods of arrays, call `to_array` first.
- In text and in JSON, it is an array.
- A `Float32[]` parameter takes one too, but its numbers are copied.
- A function in Soli that reads its items one by one is not faster than with an array.

## When the function fails

An index out of bounds, a division by zero, an overflow or an error that the library throws raises an error in Soli, with the place in the Zeus source. The arrays keep the values they had before the call. A `Floats` keeps what the function wrote before it failed.

```soli
try
  stats.summary([1.0], [0.0])
catch e
  print(e)
end
```

A recursion that never ends is the exception: it stops the process.

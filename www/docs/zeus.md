# Zeus Libraries

`Zeus.load` opens a library compiled by [Zeus](https://github.com/solisoft/zeus) and gives a class with one method for each function it exports. Zeus is a typed, compiled language with Soli's syntax, for the work that is too slow in Soli: loops over large arrays, parsers, codecs, numeric code.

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

## Loading

`Zeus.load("stats")` opens `native/libstats.so` of the application (`libstats.dylib` on macOS). A name with a slash or a dot is a path, which has to stay inside the application under `soli serve`.

A library is loaded once for the whole process, however many workers call it, and is never unloaded.

Loading a library runs native code with the rights of the process, like `System.run`. Never build the name from a request.

The library describes its own functions, so there is nothing to declare in Soli. A file that is not a Zeus library, or one built for another version of the calling convention, is refused with a message that says so.

`Zeus.load` works on Linux and macOS. It raises on Windows and on the edge build.

## In development

Under `soli serve --dev`, `Zeus.load("stats")` compiles `native/stats.zs` when it first needs it, and again when that file, or one that it imports, has changed. Edit the source, reload the page, and the new version answers. A mistake in the source raises an error with the message of the compiler and its place in the file.

This needs `zeus` on the `PATH`, and `clang`, which Zeus calls. Without `zeus`, Soli uses the library that is in `native/` and says so in the log.

The result goes to `tmp/zeus`. The library in `native/` is neither used nor changed. A name given as a path is never compiled.

## In production

Without `--dev`, Soli never runs a compiler. Build the library before you deploy, in your CI for example:

```bash
zeus build native/stats.zs --lib    # writes native/libstats.so
```

- Build it on the system and the processor family of the server. `--native` ties it to the exact processor of the machine that builds it.
- Build it before `soli test`, which does not compile it either.
- The `.gitignore` of a new application leaves out `*.so` files, so a deployment that only pulls the repository does not have the library.
- `soli build` does not put it in the bundle.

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
| `Int[]`, `Float[]`, `Float32[]`, `Bool[]` | an array | an array |
| `Byte[]` | an array, or a string or `Bytes` that the function only reads | `Bytes` |

An array that a function returns is a new one, even when it returns one of its arguments.

A wrong argument raises an error that names it: ``Stats.summary: `xs[1]` must be a Float, got string``.

## Arrays are copied

A Soli array holds values of any type and a Zeus array is a flat block of memory, so each call copies its arrays in. The ones that the function may change are copied back when it returns; the library says which.

One call over an array is faster than one call for each of its elements. A string is not copied, even for a `Byte[]` that the function only reads. `Bytes` are decoded at each call, which is still faster than an array of integers.

## When the function fails

An index out of bounds, a division by zero, an overflow or a `panic` in the library raises an error in Soli, with the place in the Zeus source. The arrays keep the values they had before the call.

```soli
try
  stats.summary([1.0], [0.0])
catch e
  print(e)
end
```

A recursion that never ends is the exception: it stops the process.

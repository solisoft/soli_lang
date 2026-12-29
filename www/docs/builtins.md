# Built-in Functions Reference

Soli provides a comprehensive set of built-in functions for common programming tasks. This reference documents all available functions organized by category.

A builtin refuses what it does not read: an argument too many, an option it
has none of (`HTTP.get() has no option "timeuot", did you mean "timeout"?`) and
an option of another type (`JWT.sign() option "expires_in" expects Int, got
float`) raise on both engines. Hashes that hold your data, such as attributes,
locals, headers or JWT claims, take any key.

---

## Core Functions

### I/O Functions

#### print(value)

Prints a value to standard output without a newline.

**Parameters:**
- `value` (Any) - The value to print

**Returns:** null

**Example:**
```soli
print("Hello")
print(" World")  # Output: Hello World
```

#### println(value)

Prints a value to standard output with a newline.

**Parameters:**
- `value` (Any) - The value to print

**Returns:** null

**Example:**
```soli
println("Hello World")
println(42)
```

#### input(prompt?)

Reads a line of input from the user.

**Parameters:**
- `prompt` (String, optional) - Prompt to display before reading input

**Returns:** String - The user's input

**Example:**
```soli
name = input("Enter your name: ")
println("Hello, " + name)
```

---

### Debugging Functions

#### debug()

Triggers a debugger breakpoint: pauses execution and opens the interactive debug
page, where you can inspect variable state and evaluate arbitrary Soli code.
Only active in development mode — in production `debug()` calls are ignored.

**Parameters:** none

**Returns:** a breakpoint value

**Example:**
```soli
def process_user(user_id: Int) -> Hash
  user = User.find(user_id)
  debug()   # pause here and inspect `user`
  enrich_profile(user)
end
```

> **Renamed:** this builtin was called `break()` before. `break` is now a loop
> keyword, so the debugger builtin moved to `debug()`. See
> [Debugging](/docs/development-tools/debugging).

---

### Type Functions

#### type(value)

Returns the type name of a value as a string.

**Parameters:**
- `value` (Any) - The value to check

**Returns:** String - One of: "null", "bool", "int", "float", "string", "array", "hash", "function", "class", "instance"

**Example:**
```soli
type(42)        # "int"
type("hello")   # "string"
type([1, 2, 3]) # "array"
type(null)      # "null"
```

#### value.is_a?(class_name)

Returns whether a value is an instance of the specified class (or a subclass). Works on all objects including model instances.

**For instances (including model instances):** Checks class hierarchy
```soli
user = User.find("123")
user.is_a?("User")      # true
user.is_a?("Model")     # true (inheritance)
user.is_a?("String")    # false
```

**Interfaces:** the name of an interface the class (or a superclass)
implements, directly or through `extends`, answers `true` too; a class
answers `implements?`.
```soli
repo.is_a?("Repository")                 # true when its class implements Repository
MemoryRepository.implements?("Repository")
```

**For primitives:** Supports "int", "numeric", "object" type names
```soli
123.is_a?("Int")        # true
123.is_a?("numeric")    # true
123.is_a?("string")     # false
"hello".is_a?("String") # true
[1, 2].is_a?("Array")   # true
```

#### defined(name)

Checks if a variable is defined in the current scope chain. Returns `true` if the variable exists, `false` otherwise.

**Parameters:**
- `name` (String) - The variable name to check

**Returns:** Bool

**Example:**
```soli
x = 42;
defined("x");        # true
defined("y");        # false

def check(val) {
  if defined("val") { "exists" } else { "not set" }
}
```

#### const_get(name)

Resolves a string name to its value in the current scope chain. Returns the value (class, function, variable, etc.) if defined, or `null` otherwise.

Useful for dynamic dispatch — e.g., converting a string like `"DemoUser"` into the actual `DemoUser` class.

**Parameters:**
- `name` (String) - The name to look up

**Returns:** Any or `null`

**Example:**
```soli
class DemoUser { }

let cls = const_get("DemoUser");
cls.new();                   # Creates a DemoUser instance

let not_found = const_get("NonExistent");
assert_null(not_found);
```

#### str(value)

Converts a value to a string.

**Parameters:**
- `value` (Any) - The value to convert

**Returns:** String

**Example:**
```soli
str(42)       # "42"
str(3.14)     # "3.14"
str(true)     # "true"
str([1, 2])   # "[1, 2]"
```

#### int(value)

Converts a value to an integer.

**Parameters:**
- `value` (Any) - The value to convert (string or float)

**Returns:** Int - The integer value, or error if conversion fails

**Example:**
```soli
int("42")     # 42
int(3.7)      # 3
int("3.14")   # 3
```

#### float(value)

Converts a value to a float.

**Parameters:**
- `value` (Any) - The value to convert (string or int)

**Returns:** Float

**Example:**
```soli
float("3.14")  # 3.14
float(42)      # 42.0
```

#### len(value)

Returns the length of a string, array, or hash. Also available as a method: `.len`, `.length`, `.size` are all aliases. A string's length is its number of characters, on both engines: `"héllo".length` is 5 and `"😀".length` is 1. `.bytesize` gives the UTF-8 byte count (`"é".bytesize` is 2).

**Parameters:**
- `value` (String|Array|Hash) - The collection to measure

**Returns:** Int - The number of elements/characters

**Example:**
```soli
len("hello")      # 5
len([1, 2, 3])    # 3
len({"a": 1})     # 1

# Method syntax (all equivalent)
[1, 2, 3].len     # 3
[1, 2, 3].length  # 3
[1, 2, 3].size    # 3
```

---

### Array Functions

Array operations like `push()`, `pop()`, `map()`, `filter()`, and more are available as methods on the Array class. See the Array class documentation for details.

The field-keyed aggregate family — `sum_by`, `avg` / `avg_by`, `group_by`, `index_by`, `count_by`, `tally`, `filter_by` / `find_by`, `uniq_by`, `max_by` / `min_by` — is documented with the other [Array methods](/docs/language/arrays#method-sum-by). Prefer them over hand-written `reduce` loops: the whole traversal stays in native code instead of re-entering the interpreter once per element.

#### concat(other, ...)

Appends the elements of one or more arrays to the receiver **in place**, then returns the receiver. Mirrors Ruby's `Array#concat` — unlike `+`, which produces a new array, `.concat` mutates the original. The passed-in arrays are not modified. Raises if any argument is not an Array.

**Parameters:**
- `other` (Array) - One or more arrays whose elements are appended to the receiver

**Returns:** Array - The mutated receiver

**Example:**
```soli
a = [1, 2]
a.concat([3, 4])
print(a)  # [1, 2, 3, 4]

# Multiple arrays at once
nums = [1]
nums.concat([2, 3], [4, 5])
print(nums)  # [1, 2, 3, 4, 5]

# Empty arg is a no-op
[1, 2].concat([])  # [1, 2]
```

#### intersection(other)

Returns a new array of elements present in **both** the receiver and `other`, in receiver order, with duplicates removed. Originals are unchanged. Raises if the argument is not an Array.

**Parameters:**
- `other` (Array) - The array to intersect with

**Returns:** Array - A new deduplicated array of shared elements

**Example:**
```soli
[1, 2, 3].intersection([2, 3, 4])      # [2, 3]
[1, 1, 2, 2, 3].intersection([1, 2])    # [1, 2]
[1, 2, 3].intersection([4, 5, 6])        # []
[].intersection([1, 2])                  # []
```

#### union(other)

Returns a new array containing every element from the receiver followed by every new element from `other`, with duplicates removed. Originals are unchanged. Raises if the argument is not an Array.

**Parameters:**
- `other` (Array) - The array to union with

**Returns:** Array - A new deduplicated array containing both inputs

**Example:**
```soli
[1, 2, 3].union([2, 3, 4])    # [1, 2, 3, 4]
[1, 1, 2].union([2, 3])        # [1, 2, 3]
[1, 1, 2].union([])            # [1, 2]
```

#### difference(other)

Returns a new array of receiver elements that are **not** in `other`, with duplicates removed. Unlike `-`, the result is always deduplicated. Originals are unchanged. Raises if the argument is not an Array.

**Parameters:**
- `other` (Array) - The array of elements to exclude

**Returns:** Array - A new deduplicated array of receiver-only elements

**Example:**
```soli
[1, 2, 3].difference([2, 3])      # [1]
[1, 1, 2, 2, 3].difference([3])    # [1, 2]
[1, 2, 3].difference([1, 2, 3])    # []
```

#### range(start, end, step?)

Creates an array of numbers from start to end (exclusive).

**Parameters:**
- `start` (Int) - Starting value (inclusive)
- `end` (Int) - Ending value (exclusive)
- `step` (Int, optional) - Step increment (default: 1)

**Returns:** Array - Array of integers

**Example:**
```soli
range(0, 5)      # [0, 1, 2, 3, 4]
range(1, 10, 2)  # [1, 3, 5, 7, 9]
range(5, 0, -1)  # [5, 4, 3, 2, 1]
```

---

### Hash Functions

#### keys(hash)

Returns an array of all keys in a hash.

**Parameters:**
- `hash` (Hash) - The hash to get keys from

**Returns:** Array - Array of keys

**Example:**
```soli
h = {"name": "Alice", "age": 30}
keys(h)  # ["name", "age"]
```

#### values(hash)

Returns an array of all values in a hash.

**Parameters:**
- `hash` (Hash) - The hash to get values from

**Returns:** Array - Array of values

**Example:**
```soli
h = {"name": "Alice", "age": 30}
values(h)  # ["Alice", 30]
```

#### has_key(hash, key)

Checks if a hash contains a specific key.

**Parameters:**
- `hash` (Hash) - The hash to search
- `key` (Any) - The key to look for

**Returns:** Bool

**Example:**
```soli
h = {"name": "Alice"}
has_key(h, "name")  # true
has_key(h, "age")   # false
```

#### delete(hash, key)

Removes a key-value pair from a hash.

**Parameters:**
- `hash` (Hash) - The hash to modify
- `key` (Any) - The key to remove

**Returns:** Any - The removed value, or null if not found

**Example:**
```soli
h = {"name": "Alice", "age": 30}
delete(h, "age")
println(h)  # {"name": "Alice"}
```

#### hash.merge(other)

Merges two hashes into a new hash.

**Parameters:**
- `other` (Hash) - The hash to merge in (values override the receiver)

**Returns:** Hash - A new merged hash

**Example:**
```soli
a = {"x": 1, "y": 2}
b = {"y": 3, "z": 4}
a.merge(b)  # {"x": 1, "y": 3, "z": 4}
```

#### entries(hash)

Returns an array of [key, value] pairs.

**Parameters:**
- `hash` (Hash) - The hash to convert

**Returns:** Array - Array of [key, value] arrays

**Example:**
```soli
h = {"a": 1, "b": 2}
entries(h)  # [["a", 1], ["b", 2]]
```

#### from_entries(array)

Creates a hash from an array of [key, value] pairs.

**Parameters:**
- `array` (Array) - Array of [key, value] arrays

**Returns:** Hash

**Example:**
```soli
from_entries([["a", 1], ["b", 2]])  # {"a": 1, "b": 2}
```

#### clear(hash)

Removes all entries from a hash.

**Parameters:**
- `hash` (Hash) - The hash to clear

**Returns:** null

**Example:**
```soli
h = {"a": 1, "b": 2}
clear(h)
println(h)  # {}
```

---

### String Functions

#### string.split([separator])

Splits a string into an array. Called as a method on the string.

**Parameters:**
- `separator` (String, optional) - The delimiter. Defaults to `" "` (a single space) when omitted.

**Returns:** Array - Array of substrings

**Example:**
```soli
"a,b,c".split(",")        # ["a", "b", "c"]
"hello world".split(" ")  # ["hello", "world"]

# Separator is optional — defaults to " "
"hello world".split       # ["hello", "world"]   (no parens, auto-invoked)
"hello world".split()     # ["hello", "world"]
"one  two".split          # ["one", "", "two"]   (consecutive spaces yield empty elements)
```

#### join(array, separator)

Joins an array into a string with a separator.

**Parameters:**
- `array` (Array) - The array to join
- `separator` (String) - The delimiter

**Returns:** String

**Example:**
```soli
join(["a", "b", "c"], ",")  # "a,b,c"
join([1, 2, 3], "-")        # "1-2-3"
```

#### contains(string, substring)

Checks if a string contains a substring.

**Parameters:**
- `string` (String) - The string to search in
- `substring` (String) - The string to find

**Returns:** Bool

**Example:**
```soli
contains("hello world", "world")  # true
contains("hello", "xyz")          # false
```

#### index_of(string, substring)

Finds the position of a substring.

**Parameters:**
- `string` (String) - The string to search in
- `substring` (String) - The string to find

**Returns:** Int - Index of first occurrence, in characters (the index `s[i]` and `substring` take), or -1 if not found. `"héllo".index_of("l")` is 2.

**Example:**
```soli
index_of("hello", "ll")   # 2
index_of("hello", "xyz")  # -1
```

#### substring(string, start, end?)

Extracts a portion of a string.

**Parameters:**
- `string` (String) - The source string
- `start` (Int) - Starting index (inclusive)
- `end` (Int, optional) - Ending index (exclusive)

**Returns:** String

**Example:**
```soli
substring("hello", 1, 4)  # "ell"
substring("hello", 2)     # "llo"
```

#### upcase(string)

Converts a string to uppercase.

**Parameters:**
- `string` (String) - The string to convert

**Returns:** String

**Example:**
```soli
upcase("hello")  # "HELLO"
```

#### downcase(string)

Converts a string to lowercase.

**Parameters:**
- `string` (String) - The string to convert

**Returns:** String

**Example:**
```soli
downcase("HELLO")  # "hello"
```

#### trim(string)

Removes whitespace from both ends of a string.

**Parameters:**
- `string` (String) - The string to trim

**Returns:** String

**Example:**
```soli
trim("  hello  ")  # "hello"
```

#### html_escape(string)

Escapes HTML special characters.

**Parameters:**
- `string` (String) - The string to escape

**Returns:** String

**Example:**
```soli
html_escape("<script>alert('xss')</script>")
# "&lt;script&gt;alert('xss')&lt;/script&gt;"
```

#### string.html_entities()

Encodes every non-ASCII character as an HTML **numeric** entity (`é` → `&#233;`),
leaving ASCII — tags, attributes, and existing `&#…;` entities — untouched. The result
is pure ASCII, so it renders identically under any charset, and the method is idempotent
(running it twice changes nothing).

Use it when embedding accented text in an **HTML email body**: many providers/clients
re-emit the body as Latin-1 regardless of the request `Content-Type` charset or an
in-document `<meta charset="utf-8">`, which double-encodes raw UTF-8 (`é` → `Ã©`).
Numeric entities sidestep that entirely.

**Returns:** String

**Example:**
```soli
"Vous avez été inscrit·e".html_entities()
# "Vous avez &#233;t&#233; inscrit&#183;e"

"<p>plain ascii</p>".html_entities()  # unchanged
```

#### html_unescape(string)

Unescapes HTML entities.

**Parameters:**
- `string` (String) - The string to unescape

**Returns:** String

**Example:**
```soli
html_unescape("&lt;p&gt;")  # "<p>"
html_unescape("&amp;lt;")   # "&lt;" (one level)
```

#### qr_svg(text, size?)

A QR code for `text` as inline SVG, rendered on the server: no JavaScript, no
image request. `size` is the width and height in pixels (default 200, 16 to
4096). The markup is yours, so output it raw. It is black on white with the
quiet zone the spec asks for; on a dark page, keep a light box around it.

```erb
<div class="inline-block bg-white p-3"><%- qr_svg(Crypto.totp_uri(secret, user.email, "MyApp"), 220) %></div>
```

Raises when `text` is too long for a QR code (about 2,300 bytes).

#### sanitize_html(string)

Removes potentially dangerous HTML tags and attributes.

**Parameters:**
- `string` (String) - The HTML to sanitize

**Returns:** String - Safe HTML

**Example:**
```soli
sanitize_html("<p onclick='evil()'>Hello</p>")
# "<p>Hello</p>"
```

#### url_encode(value)

Percent-encodes a value for safe use as a URL component (query value, path
segment, fragment, etc.). Strict RFC 3986 component encoding — every
reserved character (`/`, `?`, `&`, `=`, `#`, space, …) is escaped.

**Parameters:**
- `value` (String|Int|Float|Bool|null) - Scalars are stringified first; `null`
  becomes `""`.

**Returns:** String

**Example:**
```soli
url_encode("hello world")        # "hello%20world"
url_encode("a/b?c=d")            # "a%2Fb%3Fc%3Dd"
url_encode("café")               # "caf%C3%A9"

# Building a query string by hand:
q = "search " + str(page)
url = "/results?q=" + url_encode(q)
```

Reach for `url_encode` whenever you splice user-controlled or framework
data into a URL component — the strict policy means you don't have to
think about which separator chars need escaping in your specific spot.

#### url_decode(string)

Decodes a URL component using form-style rules: `+` becomes a space,
`%xx` becomes the corresponding byte. Invalid `%xx` sequences (e.g.
`%ZZ`) pass through literally; the function only errors when the
percent-decoded bytes are not valid UTF-8.

**Parameters:**
- `string` (String) - The encoded value. `null` decodes to `""`.

**Returns:** String

**Example:**
```soli
url_decode("hello%20world")          # "hello world"
url_decode("hello+world")            # "hello world"
url_decode("a%2Fb%3Fc%3Dd")          # "a/b?c=d"
url_decode("caf%C3%A9")              # "café"

# Roundtrip:
url_decode(url_encode("a/b?c=d"))    # "a/b?c=d"

# Fallback for input you don't trust:
safe = url_decode(raw) rescue raw
```

`req["query"]` and `req["form"]` are already decoded — use `url_decode`
when you receive a URL through some other channel (a header, a webhook
body, a stored URL string).

---

### File I/O Functions

> **Security — filesystem jail and symlink defense.** When the application is started with `soli serve <dir>`, every path passed to `slurp` / `barf` / `File.*` / `mkdir_p` / `file_write_*` is resolved relative to `<dir>` and rejected if it escapes that root (via absolute paths, `..` segments, or symlinks pointing outside). On Unix, every `File.*` open additionally passes `O_NOFOLLOW`, and metadata lookups go through `symlink_metadata`, so a path that *is* a symlink fails to open through `File.*` even when the target is itself in-jail — this defends against local TOCTOU swaps after canonicalisation. CLI invocations (`soli run`, the REPL, the test runner) do **not** install a jail, so command-line scripts keep full filesystem access.
>
> Code that genuinely needs to step outside the jail or follow symlinks deliberately (log shippers, backup scripts, cron-style maintenance jobs, tailing a symlinked log file) should use the parallel `Trusted` class — `Trusted.read("/var/log/...")`, `Trusted.write(...)`, etc. Its API mirrors `File` exactly but skips both the jail check and the `O_NOFOLLOW` flag, making the unsafe access explicit at the call site so reviewers and grep can find it.

#### slurp(path) / slurp(path, mode)

Reads the entire contents of a file. The optional second argument selects how
the bytes are interpreted:

- omitted — read as a UTF-8 string (the default).
- `"binary"` — read as a byte array (`Array<Int 0-255>`).
- a **charset label** (`"latin1"`, `"iso-8859-1"`, `"windows-1252"`, `"utf-8"`, …) —
  read the raw bytes and decode them from that encoding into a UTF-8 string.
  Use this to import a legacy (non-UTF-8) file without garbling accented
  characters. An unrecognized mode raises.

**Parameters:**
- `path` (String) - Path to the file
- `mode` (String, optional) - `"binary"` or a charset label

**Returns:** String (text/charset modes) or `Array<Int>` (binary mode); error on failure

**Example:**
```soli
content = slurp("config.json")           # UTF-8 string
bytes   = slurp("logo.png", "binary")    # Array<Int>
legacy  = slurp("clients.csv", "latin1") # Latin-1 file -> UTF-8 string
```

#### barf(path, content)

Writes content to a file (overwrites existing). Accepts either a string (its
UTF-8 bytes are written) or a byte array (`Array<Int 0-255>`) — pair it with
`Encoding.encode(...)` to write a file back out in a legacy charset.

**Parameters:**
- `path` (String) - Path to the file
- `content` (String or `Array<Int>`) - Content to write

**Returns:** null

**Example:**
```soli
barf("output.txt", "Hello, World!")
barf("clients.csv", Encoding.encode(text, "latin1"))  # export as Latin-1
```

#### File.read(path) / File.read(path, encoding)

Reads a file through the `File` class (jailed). Without an encoding it returns
a UTF-8 string; with a charset label (`"latin1"`, etc.) it decodes the raw
bytes from that encoding. `Trusted.read` mirrors this for unjailed access.

```soli
text   = File.read("notes.txt")            # UTF-8
legacy = File.read("clients.csv", "latin1") # Latin-1 -> UTF-8
```

#### Trusted.* — unjailed file access

`Trusted` mirrors the entire `File` API (`Trusted.read`, `Trusted.write`,
`Trusted.append`, `Trusted.exists`, `Trusted.is_dir`, `Trusted.glob`, …) but
**skips the filesystem jail and the `O_NOFOLLOW` symlink guard**. Reach for it
only from server-side code that legitimately must step outside `<dir>` or follow
a symlink — log shippers, backup scripts, cron-style maintenance jobs — and
never with a path derived from request input. Because the class name is explicit
at the call site, reviewers and `grep` can find every unjailed access, and the
`smell/dangerous-server-builtin` lint flags `Trusted.*` calls made from
`app/controllers/`, `app/middleware/`, or `app/views/`.

```soli
log = Trusted.read("/var/log/app/today.log")    # absolute path, outside the jail
Trusted.append("/var/log/app/audit.log", line)  # follows a symlinked logfile
```

---

### Math Functions

Math operations are available as methods on numbers:

```soli
(-5).abs       # 5
16.sqrt        # 4.0
2.pow(10)      # 1024
[3, 7].min     # 3
[3, 7].max     # 7
```

See the [Number Methods](#number-methods) and [Math Class](#math-class) sections for more details.

#### clock()

Returns the current Unix timestamp as a float with sub-second precision.

**Returns:** Float - Unix timestamp

`clock` without parentheses is the same call, on both engines and in every
position — `clock - start`, `clock.round`, a method's last line. (On the VM a
bare `clock` used to be the function itself, so `clock - start` raised
*Cannot subtract float from Function*.) A program that defines its own
`clock` keeps it.

**Example:**
```soli
start = clock
# ... do work ...
elapsed = clock - start
println("Took " + str(elapsed) + " seconds")
```

---

## HTTP Functions

All HTTP request functions are exposed on the `HTTP` class. The standalone
`http_get` / `http_post` / `http_request` etc. helpers were removed in favor of
this class-based API.

> **Security — SSRF blocklist & redirects.** Every URL passed to `HTTP.*` is
> validated up-front: schemes other than `http`/`https` are rejected, as are
> hosts that resolve to loopback/private/link-local IP ranges (so a request to
> `http://169.254.169.254/...` for cloud metadata, or `http://10.0.0.1/`, fails
> immediately). The blocklist also covers `0.0.0.0/8`, `192.0.0.0/24`,
> `198.18.0.0/15` and `240.0.0.0/4`, and IPv6 addresses that embed a blocked
> IPv4 — NAT64 (`64:ff9b::/96`, `64:ff9b:1::/48`), 6to4 (`2002::/16`), Teredo
> and IPv4-compatible forms. Redirects are followed (up to 10 hops) by every
> `HTTP.*` call, `HTTP.request` included, and the SSRF check runs again on each
> hop: a 3xx whose `Location` points at a blocked address fails with
> `SSRF: redirect target rejected: …` instead of being followed. An 11th hop
> fails with `too many redirects (max 10)`. Pass `"follow_redirects": false` to
> get the 3xx itself back instead (see below).
>
> **Reaching a trusted sidecar.** An app that must call something on loopback —
> a control plane talking to a proxy admin API, for instance — should name it in
> `SOLI_HTTP_ALLOW_HOSTS`, a comma-separated list of `host` or `host:port`
> entries. Only those are exempted; everything else stays blocked. Prefer this
> over `SOLI_DEV_ALLOW_SSRF=1`, which disables the guard for **every** request
> the app makes, including ones built from user-supplied URLs — that is how an
> app that also handles webhooks turns into an SSRF pivot. Naming the port
> matters: `127.0.0.1:9090` reaches the admin API without also exposing the
> database on `127.0.0.1:6745`. Matching is on the literal host in the URL, never
> on a resolved address, so a DNS answer cannot decide what is reachable. The
> host may be a name (`billing.internal:8080`): the request then connects to
> whatever address that name resolves to, private ones included, so list only
> names whose DNS you control.

**Connections are pooled and reused** across calls, per host, for 15 seconds of
idle time — a second request to an API you just called skips the TCP and TLS
handshake. Pooling works the same for HTTP/1.1 and HTTP/2 hosts.

**Failures name their cause.** A transport error reports the whole chain, not
just the top line, so `Request failed: error sending request for url (…)` is
followed by what actually went wrong (`dns error: …`, `connection closed before
message completed`, `invalid peer certificate`). Worth surfacing when you handle
the `{"error": ...}` shape the parallel helpers return.

**A failed request raises at the call.** In a controller, a job or a spec the
request blocks, so `rescue` and `try`/`catch` around it catch the failure. A
plain script runs requests asynchronously (the result is a Future, settled on
first use); a postfix `rescue` on the call settles it on the spot, so
`HTTP.request("GET", url) rescue nil` catches the failure everywhere. In a
script, a `try` block does not — read the response inside it, or use `rescue`.

### HTTP.get(url, options?)

Performs an HTTP GET request.

**Parameters:**
- `url` (String) - The URL to fetch
- `options` (Hash, optional) - Request options
  - `headers` (Hash) - Request headers, `name => value`. String values are
    sent as-is; numbers and booleans are stringified; a `null` value skips
    that header. A header you set **replaces** the one the builtin would add
    on its own (`Content-Type` on `post`/`put`/`patch`, `Accept` on the
    `*_json` variants), matched case-insensitively, so you never get two.
    A name or value the HTTP client would refuse (spaces in the name, a
    CR/LF in the value) raises before anything is sent — the message names
    the header but never echoes the value, so a rejected token stays out
    of the error page and logs. `Content-Length` and `Transfer-Encoding`
    are refused outright: they are derived from the body, and a
    caller-supplied length would be sent verbatim and desync the upstream
    connection. **Redirects:** the client drops `Authorization`, `Cookie`
    and `Proxy-Authorization` when a redirect changes host or port, but
    any *other* header you set (an `X-Api-Key`, say) follows the redirect
    to the new host — pin the URL or check `response["status"]` yourself
    when that matters.
  - `timeout` (Int|Float) - Per-call timeout in **seconds**, overriding the
    default 30s client timeout for this request only. Fractional seconds are
    allowed (`0.5`). Must be positive.
  - `follow_redirects` (Bool, default `true`) - `false` returns the first
    answer as-is instead of following a 3xx: no hop is made, so you read the
    `location` header and decide yourself. With the verb helpers a 3xx is then
    a non-2xx and raises (`HTTP 302 error: …`) — use `HTTP.request` to read
    it. Anything but a Bool raises (`"false"` is a String, not `false`). Not
    available on the Cloudflare edge build, whose `fetch` always follows:
    `false` raises there.
  - `response` (String, default `"text"`) - how the body comes back:
    `"text"` (UTF-8, raises otherwise), `"binary"` (Array of Ints 0–255),
    `"base64"` (String) or a charset label such as `"latin1"`. See
    [Response bodies](#response-bodies-text-bytes-base64-charset).

The same options hash is accepted, in the same position, by every `HTTP.*`
verb: `get`, `post`, `put`, `patch`, `delete`, `head`, `get_json`,
`get_jsonp`, `post_json`, `put_json`, `patch_json`, and (applied to every URL
in the batch) `get_all` / `get_all_json`.

**Returns:** String - the response body (an Array of bytes with
`"response": "binary"`). A non-2xx response **raises**
`HTTP <status> error: <body>` (e.g. `HTTP 404 error: {"error": "nope"}`).
To read the status of a non-2xx response instead, use `HTTP.request` (below),
which returns `{ "status", "status_text", "headers", "body" }` and does not
raise.

**Example:**
```soli
body = HTTP.get("https://api.example.com/data")   # String; raises on 4xx/5xx
println(body)

page = HTTP.get("https://api.example.com/maybe-missing") rescue nil

# Authenticated call: headers ride along in the options hash.
me = HTTP.get_json("https://api.example.com/me", {
  "headers": { "Authorization": "Bearer " + token, "X-Client": "soli" }
})

# Give a slow upstream at most 5 seconds before giving up.
fast = HTTP.get("https://api.example.com/slow", { "timeout": 5 })
```

### HTTP.post(url, body, options?)

Performs an HTTP POST request.

**Parameters:**
- `url` (String) - The URL to post to
- `body` (String|Hash|Array) - The request body: a String is sent as
  `text/plain`, a Hash as JSON, a byte Array (Ints 0–255) raw as
  `application/octet-stream` — see [Request bodies](#request-bodies-bytes-and-multipart)
- `options` (Hash, optional) - Request options
  - `headers` (Hash) - Request headers (see `HTTP.get`). A `Content-Type`
    here overrides the default one (`application/json` for a hash body,
    `text/plain` for a string body, `application/octet-stream` for bytes).
  - `timeout` (Int|Float) - Per-call timeout in seconds (see `HTTP.get`)
  - `multipart` (Bool) - `true` sends the body hash as `multipart/form-data`

**Returns:** String - the response body. A non-2xx response raises
`HTTP <status> error: <body>`, as for `HTTP.get`.

**Example:**
```soli
# The Content-Type header replaces the text/plain default for a string body.
response = HTTP.post(
  "https://api.example.com/users",
  "name=Alice&email=alice@example.com",
  { "headers": { "Content-Type": "application/x-www-form-urlencoded" } }
)

# A per-call timeout works on every HTTP.* method.
response = HTTP.post("https://api.example.com/users", { "name": "Alice" }, { "timeout": 10 })
```

### HTTP.post_json(url, data, options?)

Performs an HTTP POST request with JSON body.

**Parameters:**
- `url` (String) - The URL to post to
- `data` (Hash|Array) - Data to serialize as JSON
- `options` (Hash, optional) - Request options (`headers`, `timeout` — see
  `HTTP.get`)

**Returns:** The parsed JSON response body (Hash, Array, …) — not a
status/headers wrapper. A non-2xx response raises `HTTP <status> error: <body>`.

**Example:**
```soli
response = HTTP.post_json(
  "https://api.example.com/users",
  { "name": "Alice", "email": "alice@example.com" }
)

# With an API key and a 10-second budget.
response = HTTP.post_json(
  "https://api.example.com/users",
  { "name": "Alice" },
  { "headers": { "Authorization": "Bearer " + token }, "timeout": 10 }
)
```

### HTTP.get_json(url, options?)

Performs an HTTP GET request and parses JSON response.

**Parameters:**
- `url` (String) - The URL to fetch
- `options` (Hash, optional) - Request options (`headers`, `timeout` — see
  `HTTP.get`). An `Accept` header here overrides the default
  `application/json`.

**Returns:** The parsed JSON response body itself (Hash, Array, …). A non-2xx
response raises `HTTP <status> error: <body>`.

**Example:**
```soli
user = HTTP.get_json("https://api.example.com/users/1")
println(user["name"])
```

### HTTP.get_jsonp(url, options?)

Performs an HTTP GET against a JSONP endpoint and unwraps the `callback(...)`
padding, returning the parsed value. Use it to consume legacy cross-origin APIs
that only expose JSONP. The `?callback=...` name goes in the URL you pass; the
JavaScript wrapper (and an optional leading `/**/` guard) is stripped before the
inner JSON is parsed.

**Parameters:**
- `url` (String) - The JSONP URL (typically containing a `callback` query param)
- `options` (Hash, optional) - Request options (`headers`, `timeout` — see
  `HTTP.get`)

**Returns:** Any - The parsed value (Hash, Array, …). Raises if the body is not a
valid `callback(...)` wrapper or the inner JSON is malformed.

**Example:**
```soli
feed = HTTP.get_jsonp("https://api.example.com/feed?callback=cb")
println(feed["items"][0])
```

### HTTP.put(url, body, options?) / HTTP.patch(url, body, options?) / HTTP.delete(url, options?) / HTTP.head(url, options?)

PUT / PATCH / DELETE / HEAD counterparts to `HTTP.get` and `HTTP.post`. JSON
variants (`HTTP.put_json`, `HTTP.patch_json`) serialize the body automatically.
All of them take the same trailing options hash (`headers`, `timeout`) as
`HTTP.get`. `put`, `patch` and `delete` return the body String and raise on a
non-2xx response, like `get`/`post`; the `*_json` variants return the parsed
body. `HTTP.head` returns the status line as a String (`"200 OK"`).

```soli
HTTP.delete("https://api.example.com/users/1", {
  "headers": { "Authorization": "Bearer " + token }
})
```

### Request bodies: bytes and multipart

`HTTP.post`, `HTTP.put`, `HTTP.patch` and `HTTP.request` take the same body
shapes:

| Body | Sent as | Default `Content-Type` |
|------|---------|------------------------|
| String | the text, as-is | `text/plain` |
| Hash | JSON | `application/json` |
| Array of Ints 0–255 | the raw bytes | `application/octet-stream` |
| Hash + `"multipart": true` | `multipart/form-data` | set automatically, with the boundary |

A byte Array is what `slurp(path, "binary")` and `Base64.decode` return, so a
binary file or a decoded payload goes out byte for byte (an Int outside 0–255
raises):

```soli
pdf = slurp("tmp/report.pdf", "binary")
HTTP.put("https://storage.example.com/reports/q3.pdf", pdf, {
  "headers": { "Content-Type": "application/pdf" }
})
```

With `"multipart": true` in the options, each key of the body hash becomes a
form part:

- a String, number or bool is a text part;
- an Array is the same field repeated (`"tags[]": ["a", "b"]`); a `nil` value is skipped;
- a Hash is a file part, with exactly one of `"path"` (read from disk; the
  filename defaults to its basename), `"bytes"` (a byte Array) or `"content"`
  (a String), plus optional `"filename"` and `"content_type"` (default
  `application/octet-stream`). A `"path"` follows the rules of `File.read`:
  under `soli serve` and in jobs it resolves under the app root, one that
  escapes it raises, and a symlink is not followed; a script reads any path.

```soli
HTTP.post("https://api.example.com/upload", {
  "title": "Q3",
  "tags[]": ["finance", "quarterly"],
  "file": { "path": "tmp/report.pdf", "content_type": "application/pdf" },
  "thumb": { "bytes": Base64.decode(thumb_b64), "filename": "thumb.png", "content_type": "image/png" }
}, { "multipart": true })
```

`HTTP.request` implies no `Content-Type` — its headers hash is the caller's —
except for multipart, which always sets its own. There, put `"multipart": true`
in the headers hash; like `timeout`, the key is consumed, not sent as a header:

```soli
HTTP.request("POST", url, { "Authorization": "Bearer " + token, "multipart": true }, { "file": { "path": "avatar.jpg" } })
```

Before, there was no multipart support and no way to send binary bytes: an
Array body was refused by `HTTP.post` and stringified by `HTTP.request`.

### Response bodies: text, bytes, base64, charset

By default a body comes back as a UTF-8 String, and a body that is not UTF-8
— a PNG, a PDF, a ZIP, an Office file, a Latin-1 page — raises
`invalid UTF-8 in response body: … (use {"response": "binary"|"base64"} for
bytes, or a charset like {"response": "latin1"})`. The `response` option
chooses another shape. Like `timeout`, it is read and removed from the options
hash, **never sent as a header**, and it is taken in the same place by every
call that returns a body: `HTTP.get`, `post`, `put`, `patch`, `delete`,
`HTTP.request` (in its headers hash), `HTTP.get_all` (for the whole batch),
each item of `HTTP.parallel`, and `HTTP.stream` (see `next_chunk`). It is the
receiving twin of `slurp(path, mode)`.

| `response` | `body` is | Same as |
|------------|-----------|---------|
| `"text"` (default) | String, UTF-8; anything else raises | `slurp(path)` |
| `"binary"` | Array of Ints 0–255, the raw bytes | `slurp(path, "binary")` |
| `"base64"` | String, the raw bytes base64-encoded | `Base64.encode(slurp(path, "binary"))` |
| a charset label (`"latin1"`, …) | String, the bytes decoded into UTF-8 | `slurp(path, "latin1")` |

Any other value raises before anything is sent —
`HTTP response must be "text", "binary", "base64" or a charset label like "latin1", got "bytes"`
— as does a value that is not a String. The `*_json` helpers (`get_json`,
`get_jsonp`, `post_json`, `put_json`, `patch_json`, `get_all_json`) parse the
body as text: they take `"text"` or a charset and refuse `"binary"` and
`"base64"`. `HTTP.head` has no body and `HTTP.download` always writes raw bytes,
so both ignore it.

**Size limit.** Every mode reads through the same cap as a text body:
`SOLI_HTTP_MAX_RESPONSE_BYTES`, **50 MiB (52428800 bytes) by default**. A
longer body raises `HTTP response exceeded 52428800 bytes
(SOLI_HTTP_MAX_RESPONSE_BYTES)`; set the variable (in bytes) to raise it. The
cap counts the bytes received, before any base64 or charset conversion. Keep in
mind that `"binary"` makes one Array element per byte; for a file of several MB
headed to another API, `"base64"` is far lighter.

The error body of a verb helper's non-2xx (`HTTP 404 error: …`) is always read
as text, whatever the mode. The option works the same on the Cloudflare edge
build (which has no `HTTP.stream`).

#### `"text"` — the default

```soli
html = HTTP.get("https://example.com/")            # String
same = HTTP.get("https://example.com/", {"response": "text"})
```

Unchanged from before: a body that is not valid UTF-8 raises, and the message
names the option to use instead.

#### `"binary"` — the raw bytes

```soli
response = HTTP.request("GET", attachment_url, {"Authorization": auth, "response": "binary"})
bytes = response["body"]                 # [137, 80, 78, 71, 13, 10, 26, 10, …]
barf("storage/report.pdf", bytes)        # written byte for byte
bytes == slurp("storage/report.pdf", "binary")   # true
```

An empty body is `[]`.

#### `"base64"` — the raw bytes as base64

Base64 with the standard alphabet and padding, byte-identical to
`Base64.encode(bytes)` — without the `Array<Int>` in between, so a
several-megabyte attachment costs its size and the base64 text, not one Soli
value per byte:

```soli
# Download a Jira attachment and forward it to another API.
content = HTTP.get(attachment["content"], {"headers": {"Authorization": auth}, "response": "base64"})
HTTP.post_json(upload_url, {"filename": attachment["filename"], "data": content})
```

An empty body is `""`.

#### A charset — decoded into UTF-8

Any label the [WHATWG Encoding Standard](https://encoding.spec.whatwg.org/#names-and-labels)
knows, as `Encoding.decode` and `slurp(path, label)` take it: `"latin1"` /
`"iso-8859-1"` (both read as `windows-1252`, a superset), `"windows-1252"`,
`"iso-8859-15"`, `"shift_jis"`, `"euc-jp"`, `"gbk"`, `"big5"`, `"koi8-r"`,
`"utf-16le"`, … Labels are case-insensitive. `"utf-8"` is accepted too and is
the lenient form of `"text"`: an invalid sequence becomes U+FFFD instead of
raising.

```soli
page = HTTP.get("https://legacy.example.com/", {"response": "latin1"})   # "café", not an error
```

### HTTP.request(method, url, headers?, body?)

Performs a custom HTTP request.

**Parameters:**
- `method` (String) - HTTP method (GET, POST, PUT, PATCH, DELETE, etc.)
- `url` (String) - The URL
- `headers` (Hash, optional) - Request headers. A `timeout` key (Int|Float
  seconds) in this hash is consumed as the per-call timeout rather than being
  sent as a header, as are `follow_redirects` (Bool, see `HTTP.get`) and
  `response` (`"text"`, `"binary"`, `"base64"` or a charset — see
  [Response bodies](#response-bodies-text-bytes-base64-charset)), and a nested `headers` hash is merged in — so the
  `{ "headers": {...}, "timeout": n }` options shape the other verbs take
  works here too. Both the flat and the nested pairs go through the same
  validation as `HTTP.get`'s `headers` (bad name/value and framing
  headers raise up-front, `null` skips the header).
- `body` (String|Hash|Array, optional) - The request body — same shapes as
  `HTTP.post` (see [Request bodies](#request-bodies-bytes-and-multipart)), but
  no `Content-Type` is implied unless it is multipart

**Returns:** Hash - `{ "status": Int, "status_text": String, "headers": Hash, "body": String }`
(`body` an Array of bytes with `"response": "binary"`).
Unlike the verb helpers it does **not** raise on a 4xx/5xx — branch on
`response["status"]`. Only a transport failure (DNS, refused connection,
timeout, SSRF refusal) raises.

**Response headers.** Names are lowercase. `set-cookie` is **always an Array of
strings**, one per `Set-Cookie` line, even when the server sent a single
cookie (a cookie's `Expires` attribute holds a comma, so the lines cannot be
joined). Any other header sent more than once is one String, its values joined
with `", "` (`"vary" => "accept, origin"`). The same shape holds for every
response hash the client builtins answer: `HTTP.request`, `HTTP.parallel`,
`stream.headers` from `HTTP.stream`, and `SOAP.call`; `res_header(response,
"set-cookie")` returns the same Array.

```soli
response = HTTP.request("POST", login_url, {}, credentials)
response["headers"]["set-cookie"]   # ["sid=abc; HttpOnly", "theme=dark; Path=/"]
response["headers"]["set-cookie"].each do |line|
  print(line.split(";")[0])         # "sid=abc", then "theme=dark"
end
```

**Example:**
```soli
response = HTTP.request("DELETE", "https://api.example.com/users/1")
println("gone") if response["status"] == 404

# Custom headers plus a 3-second per-call timeout.
response = HTTP.request("GET", "https://api.example.com/slow", {
  "Authorization": "Bearer " + token,
  "timeout": 3
})
```

**Handling a redirect yourself.** `"follow_redirects": false` stops at the
first answer: a 301/302/303/307/308 comes back with its status, its body and
its `location` header, and nothing else is requested — for a login flow that
must keep the `set-cookie` of the 302, or to check where a link leads before
going there.

```soli
response = HTTP.request("GET", "https://example.com/short/abc", { "follow_redirects": false })
if [301, 302, 303, 307, 308].includes?(response["status"])
  target = response["headers"]["location"]   # as the server sent it: may be relative
end
```

#### Deadlines, retries and circuit breakers

On the native runtime, pass a `resilience` hash to `HTTP.request`. By default the client makes one attempt and uses no circuit. Put a literal header named `resilience` inside `headers`.

```soli
CircuitBreaker.configure("catalog", {"threshold": 3, "reset_after": 15})
response = HTTP.request("GET", catalog_url, {
  "timeout": 0.6,
  "resilience": {"attempts": 3, "base_delay": 0.1, "deadline": 2, "circuit": "catalog"}
})
println(response["status"])
```

The outer `timeout` limits each attempt. The inner `deadline` limits the whole exchange in seconds (default 30), including URL screening, retry pauses and reading the final body. A deadline expiry raises. A remote write may still complete after a timeout.

Set `attempts` to an integer from 1 to 5, including the first call. Values above 1 require GET or HEAD without a body. The client retries connection failures, timeouts before response headers and HTTP 408, 429, 502, 503 or 504. Other responses return immediately. Body read errors raise without retry.

The first pause is random between half and all of `base_delay` seconds (default 0.1). The range doubles on each retry. Both time settings in `resilience` accept fractional seconds up to 86400. Only `base_delay` may be zero. A `Retry-After` delay or HTTP date sets the minimum pause. An invalid value or a pause that would consume the remaining budget returns the last HTTP response, or raises the last transport error.

Use a stable `circuit` name per dependency. The existing process-wide `CircuitBreaker` counts one final outcome per call. Transport or body errors, deadline expiry, 408, 429 and all 5xx count as failures. Other HTTP responses clear the failure count. An open circuit raises before contacting the service. After the cooldown it admits one probe with retries disabled.

### HTTP.stream(method, url, options?, body?)

Opens a request and answers as soon as its headers are in, with an object the
body is read from one line at a time, as it arrives: an AI model answering in
server-sent events, a long export, a log tail. `HTTP.request` waits for the
whole body, and its timeout counts from the start; a stream runs as long as it
keeps sending.

**Parameters:** as `HTTP.request`'s, `follow_redirects` and `response` included. The `timeout`
(Int|Float seconds, default 120) is the longest wait **for the next bytes**,
not for the whole answer.

**Returns:** an `HTTPStream`:
- `stream.status` (Int), `stream.headers` (Hash) - read when it opened;
  `headers` has `HTTP.request`'s shape (`set-cookie` an Array)
- `stream.next_line` - the next line, its `\n` (and a `\r` before it) taken
  off; `nil` once the body is over (an unended last line comes first). Raises
  when nothing arrives for `timeout` seconds, when the connection breaks, and
  past `SOLI_HTTP_MAX_RESPONSE_BYTES` — the stream is closed then.
- `stream.next_chunk` - the next bytes **as they came**, with no line
  splitting and nothing taken off (`\r\n` included): an Array of Ints 0–255,
  or a base64 String when the stream was opened with `{"response": "base64"}`;
  `nil` once the body is over. Same idle timeout and size limit as
  `next_line`. Use it — not `next_line`, which decodes text — for a binary
  download you want to process piece by piece. Each base64 chunk is encoded on
  its own, so decode them one by one rather than concatenating the strings.
- `stream.close` - lets the connection go before the end

`next_line` decodes each line as UTF-8 (an invalid sequence becomes U+FFFD),
or from the charset given as `{"response": "latin1"}`. `HTTP.stream_to` reads
text events and refuses the `response` option.

A non-2xx status does not raise: check `stream.status`, its body is readable.
The SSRF check, the header checks and the redirect policy are `HTTP.request`'s.
Plain natives cannot call a block, so the stream is read in a loop rather than
with `do |line|`.

**Example:**
```soli
stream = HTTP.stream("POST", "https://api.example.com/v1/chat/completions",
  {"Authorization": "Bearer " + key, "content-type": "application/json", "timeout": 120},
  JSON.stringify({"model": model, "stream": true, "messages": messages}))
raise "refused: #{stream.status}" unless stream.status == 200
text = ""
line = stream.next_line
while !line.nil?
  if line.starts_with?("data: ") && line != "data: [DONE]"
    delta = JSON.parse(line.slice(6, line.length))["choices"][0]["delta"]["content"]
    text = text + delta.to_s
  end
  line = stream.next_line
end
```

### HTTP.stream_to(method, url, options?, body?, to)

Streams an answer **without holding a thread**. `HTTP.stream` hands each line to
Soli code, so the thread reading it waits as long as the answer takes: a job
that streams a model's ten-minute answer keeps a job worker for ten minutes.
`HTTP.stream_to` returns an id at once and leaves the reading to the HTTP
runtime. It takes the text out of each event, sends it to the pages subscribed
to a topic, and hands the whole answer to a job at the end. No Soli code runs
and no thread waits in between.

**Parameters:** the first four are `HTTP.stream`'s (`timeout` is the wait for
the next bytes, default 120). `to` is a Hash:
- `format` - how the text is taken out: `"anthropic"` (Messages API events:
  the `text_delta`s, `stop_reason`, `usage`; an `error` event fails the
  stream), `"openai"` (chat completion chunks: `choices[0].delta.content` up to
  `[DONE]`, `finish_reason`, `usage`), `"sse"` (each event's data) or `"lines"`
  (each line; the default)
- `topic` (optional) - an `Channel.subscribe` topic. Each chunk's new text is
  broadcast as a `delta` event, `{"id", "text"}`. At the end comes one
  `done`, `failed` or `cancelled` event, `{"id", "text", "error"?}`
- `job` (optional) - a job class, enqueued once when the stream ends, failed
  or cancelled ones included
- `args` (optional Hash) - passed to the job, merged with `stream_id`,
  `state` (`"done"`, `"failed"`, `"cancelled"`), `status` (the HTTP code),
  `text`, `error`, `stop_reason` and `usage`

**Returns:** String - the stream's id. A bad URL, option or `to` raises at
once. Whatever goes wrong afterwards (no answer, a 4xx/5xx with its body as
`error`, a broken connection, more than `SOLI_HTTP_MAX_RESPONSE_BYTES`) ends
the stream as `failed`, and the job still runs.

```soli
# app/controllers/answers_controller.sl
class AnswersController < Controller
  # POST /chats/:id/answer — starts the answer and returns at once
  def answer(req)
    chat = Chat.find(params["id"])
    HTTP.stream_to("POST", "https://api.anthropic.com/v1/messages",
      {"x-api-key": getenv("ANTHROPIC_API_KEY"), "anthropic-version": "2023-06-01", "timeout": 600},
      {"model": "claude-sonnet-5-5", "max_tokens": 4096, "stream": true,
       "messages": [{"role": "user", "content": chat.question}]},
      {"format": "anthropic", "topic": "chat:#{chat._key}", "job": "AnswerDoneJob", "args": {"chat": chat._key}})
    render_json({"started": true})
  end

  # GET /chats/:id/stream — the page's EventSource
  def stream(req)
    Channel.subscribe(req, "chat:#{params["id"]}")
  end
end

# app/jobs/answer_done_job.sl — runs once, with the whole text
class AnswerDoneJob
  static def perform(args)
    Chat.find(args["chat"]).update({"answer": args["text"], "state": args["state"]})
  end
end
```

```javascript
const es = new EventSource(`/chats/${id}/stream`)
es.addEventListener("delta", e => { out.textContent += JSON.parse(e.data).text })
es.addEventListener("done", () => es.close())
```

**Limits.** A stream lives in the process that started it. If that process
stops, the stream is lost: it is not resumed and its job is not enqueued.
`HTTP.stream_status` and `HTTP.stream_cancel` only see this process's
streams, so with several servers, follow a stream through its `topic` and its
`job`. At most `SOLI_HTTP_MAX_STREAMS` (256) run at once. A plain
`soli script.sl` waits for its streams before it exits, up to
`SOLI_HTTP_STREAM_EXIT_WAIT` seconds when that is set.

### HTTP.stream_status(id)

Where a `stream_to` stream stands, or `nil` for an id this process does not
know. A finished stream is kept for ten minutes.

**Returns:** Hash - `{"id", "state", "text", "status", "error", "stop_reason"}`.
`state` is `"running"`, `"done"`, `"failed"` or `"cancelled"`, `text` the text
so far, and `status` the HTTP code (`nil` before the headers come).

### HTTP.stream_cancel(id)

Stops a running `stream_to` stream. It ends as `cancelled`, and its job still
runs with the text so far.

**Returns:** Bool - `true` if the stream was running in this process.

### HTTP Status Helpers

There are none: `http_ok`, `http_success`, `http_redirect`,
`http_client_error` and `http_server_error` went with the standalone `http_*`
helpers and are undefined at run time. Compare `response["status"]` from
`HTTP.request` (`response["status"] >= 200 && response["status"] < 300`), or
rely on the verb helpers raising on non-2xx.

### HTTP.get_all(urls, options?)

Performs multiple GET requests in parallel.

**Parameters:**
- `urls` (Array) - Array of URLs to fetch
- `options` (Hash, optional) - Request options applied to every request in the
  batch
  - `headers` (Hash) - Request headers sent with every URL (see `HTTP.get`)
  - `timeout` (Int|Float) - Per-call timeout in seconds (see `HTTP.get`)
  - `response` (String) - `"text"`, `"binary"`, `"base64"` or a charset, for
    every body (see [Response bodies](#response-bodies-text-bytes-base64-charset))

**Returns:** Array - Array of response bodies as strings (byte Arrays with `"response": "binary"`), or `{"error": ...}` hashes for failed requests

**Example:**
```soli
responses = HTTP.get_all([
  "https://api.example.com/users",
  "https://api.example.com/posts"
])

# Cap every request in the batch at 5 seconds.
responses = HTTP.get_all([
  "https://api.example.com/users",
  "https://api.example.com/posts"
], { "timeout": 5 })
```

### HTTP.get_all_json(urls, options?)

Performs multiple GET requests in parallel and parses each response body as JSON. Equivalent to mapping `HTTP.get_json` over an array of URLs, but executed concurrently.

**Parameters:**
- `urls` (Array) - Array of URLs to fetch
- `options` (Hash, optional) - Request options applied to every request in the
  batch (`headers`, `timeout` — see `HTTP.get_all`)

**Returns:** Array - Array of parsed JSON values (or `{"error": ...}` hashes for failed requests / non-2xx responses / unparseable bodies)

**Example:**
```soli
responses = HTTP.get_all_json([
  "https://api.example.com/users.json",
  "https://api.example.com/posts.json"
])

users = responses[0]
posts = responses[1]
if posts.has_key("error") {
  print("posts failed: " + posts["error"])
}
```

### HTTP.parallel(requests)

Performs multiple custom requests in parallel.

**Parameters:**
- `requests` (Array) - Array of request hashes with `method`, `url`, optional
  `headers`, optional `body` (both by the rules of `HTTP.request`, no
  `Content-Type` being implied; put `"multipart": true` in the request hash for
  a form), an optional per-request `timeout` (Int|Float
  seconds), an optional per-request `follow_redirects` (Bool, see
  `HTTP.get`) and an optional per-request `response` (see
  [Response bodies](#response-bodies-text-bytes-base64-charset))

**Returns:** Array - one `{ "status", "status_text", "headers", "body" }` hash
per request, in order (no raise on 4xx/5xx, as with `HTTP.request`)

**Example:**
```soli
responses = HTTP.parallel([
  { "method": "GET", "url": "https://api.example.com/users", "timeout": 5 },
  { "method": "POST", "url": "https://api.example.com/logs", "body": "{}" }
])
```

## S3 Functions

The S3 class provides static methods for interacting with Amazon S3 and S3-compatible storage (MinIO, DigitalOcean Spaces, etc.).

### Configuration

Credentials are loaded from environment variables automatically at app startup from `.env` files.

**Environment Variables:**
- `AWS_ACCESS_KEY_ID` or `S3_ACCESS_KEY` - Access key
- `AWS_SECRET_ACCESS_KEY` or `S3_SECRET_KEY` - Secret key  
- `AWS_REGION` or `S3_REGION` - Region (default: `us-east-1`)
- `S3_ENDPOINT` - Custom endpoint for S3-compatible services (optional)

**Example .env:**
```bash
S3_ACCESS_KEY=your_access_key
S3_SECRET_KEY=your_secret_key
S3_REGION=us-east-1
# For MinIO or other S3-compatible storage:
# S3_ENDPOINT=http://localhost:9000
```

**Compatibility:** requests are signed with AWS Signature V4 and use path-style URLs (`https://host/bucket/key`), which AWS, Garage, SeaweedFS, MinIO, Cloudflare R2 (`S3_REGION=auto`) and DigitalOcean Spaces all accept. An `S3_ENDPOINT` without a scheme is reached over `https://`. A failed call raises an error that carries the HTTP status and S3's own code, e.g. `S3 404 NoSuchKey: The specified key does not exist.`; on AWS outside `us-east-1`, `create_bucket` names the region as AWS requires.

### S3.list_buckets()

Lists all buckets in the S3 account.

**Returns:** Array of bucket names

**Example:**
```soli
buckets = S3.list_buckets()
print(buckets)  # ["bucket1", "bucket2"]
```

### S3.create_bucket(name)

Creates a new bucket.

**Parameters:**
- `name` (String) - Bucket name

**Returns:** Boolean - `true` on success

**Example:**
```soli
S3.create_bucket("my-app-files")
```

### S3.delete_bucket(name)

Deletes a bucket.

**Parameters:**
- `name` (String) - Bucket name

**Returns:** Boolean - `true` on success

**Example:**
```soli
S3.delete_bucket("my-app-files")
```

### S3.put_object(bucket, key, body, options?)

Uploads an object to S3.

**Parameters:**
- `bucket` (String) - Bucket name
- `key` (String) - Object key (path in bucket)
- `body` (String) - Object content
- `options` (Hash, optional) - Additional options
  - `content_type` (String) - Content MIME type (default: `application/octet-stream`)

**Returns:** Boolean - `true` on success

**Example:**
```soli
# Simple upload
S3.put_object("my-bucket", "hello.txt", "Hello World!")

# With content type
S3.put_object("my-bucket", "data.json", '{"key": "value"}', {
  "content_type": "application/json"
})
```

### S3.get_object(bucket, key)

Downloads an object from S3.

**Parameters:**
- `bucket` (String) - Bucket name
- `key` (String) - Object key

**Returns:** String - Object content

**Example:**
```soli
content = S3.get_object("my-bucket", "hello.txt")
print(content)  # "Hello World!"
```

### S3.delete_object(bucket, key)

Deletes an object from S3.

**Parameters:**
- `bucket` (String) - Bucket name
- `key` (String) - Object key

**Returns:** Boolean - `true` on success

**Example:**
```soli
S3.delete_object("my-bucket", "hello.txt")
```

### S3.list_objects(bucket, prefix?)

Lists objects in a bucket.

**Parameters:**
- `bucket` (String) - Bucket name
- `prefix` (String, optional) - Filter by prefix

**Returns:** Array of object keys

**Example:**
```soli
# List all objects
files = S3.list_objects("my-bucket")

# List objects with prefix
files = S3.list_objects("my-bucket", "documents/")
```

### S3.copy_object(source, dest)

Copies an object within S3.

**Parameters:**
- `source` (String) - Source in format `bucket/key`
- `dest` (String) - Destination in format `bucket/key`

Both bucket names must match `^[a-z0-9.-]{3,63}$` — lowercase letters, digits, `.` and `-`, 3 to 63 characters. Names containing other characters are rejected before any S3 call to prevent header injection (e.g. an attacker-supplied `bucket?versionId=evil` cannot redirect the copy to a different version).

**Returns:** Boolean - `true` on success

**Example:**
```soli
S3.copy_object("source-bucket/file.txt", "dest-bucket/file.txt")
```

## POP3 (Email Reading)

The `Pop3` class reads email from a mailbox over POP3. It connects over implicit
TLS by default (port `995`) and parses each message into a structured hash.

### Pop3.new(host, user, password, opts?)

Connect and authenticate, returning a client instance. The optional `opts` hash
accepts `port` (default `995`) and `tls` (default `true`).

```soli
mail = Pop3.new("pop.gmail.com", "me@gmail.com", "app-password")

# Plaintext on a custom port (e.g. a local test server)
mail = Pop3.new("127.0.0.1", "user", "pass", { "port": 110, "tls": false })
```

> **Gmail / 2FA accounts:** use an [App Password](https://support.google.com/accounts/answer/185833),
> not your normal password, and enable POP in the account settings.

### Instance methods

| Method | Returns |
|--------|---------|
| `mail.stat()` | `{ "count": Int, "size": Int }` — message count and total octets |
| `mail.list()` | `[ { "id": Int, "size": Int }, ... ]` — per-message sizes |
| `mail.fetch(id)` | A parsed message hash (see below) |
| `mail.fetch_all()` | An array of parsed message hashes |
| `mail.delete(id)` | `true` — marks the message for deletion (applied on `quit`) |
| `mail.quit()` | `true` — commits deletions and closes the connection |

`fetch_all()` is capped at 200 messages by default; raise it with the
`SOLI_POP3_MAX_MESSAGES` environment variable.

A server is not trusted: a reply that is too large (`SOLI_POP3_MAX_RESPONSE_BYTES`,
32 MiB) or takes too long
(`SOLI_MAIL_COMMAND_TIMEOUT`, 600 seconds) raises, and so does a connection
that breaks. Either way the connection is closed, since what is left of that
reply would be taken for the next one: later calls raise `Pop3 connection is
closed`, and you connect again with `Pop3.new`. A refusal the server sent whole
(`-ERR`) leaves the connection open.

### Message hash shape

```soli
{
  "id":           1,
  "size":         2048,
  "subject":      "Hello from Alice",
  "from":         { "name": "Alice", "address": "alice@example.com" },
  "to":           [ { "name": "Bob", "address": "bob@example.com" } ],
  "date":         "2026-06-01T10:00:00Z",
  "text_body":    "Hi Bob, ...",
  "html_body":    "<p>Hi Bob, ...</p>",
  "parts":        [ { "content_type": "text/plain",    "body": "Hi Bob, ..." },
                    { "content_type": "text/markdown", "body": "Hi **Bob**, ..." },
                    { "content_type": "text/html",     "body": "<p>Hi Bob, ...</p>" } ],
  "attachments":  [ { "name": "report.pdf", "content_type": "application/pdf", "size": 51200 } ],
  "raw":          "From: Alice ..."   # full RFC822 source
}
```

`from` is a single `{name, address}` hash (or `null`); `to` is an array of them.

`parts` is **every** text part with the type it declares, in the order the
message carries them. `text_body` and `html_body` answer "the plain one" and
"the HTML one", which covers every message there is until one carries a third
face: a `text/markdown` part is text like any other and neither of those two
accessors will ever return it. Read `parts` when you want to prefer the source a
message was written in.
Missing headers/bodies are `null`. Attachment `content_type` is `type/subtype`.

### Example

```soli
mail = Pop3.new("pop.gmail.com", "me@gmail.com", "app-password")

print("You have #{mail.stat()["count"]} messages")

for msg in mail.fetch_all()
  print("#{msg["date"]} — #{msg["from"]["address"]}: #{msg["subject"]}")
end

mail.quit()
```

## IMAP (Email Reading)

The `Imap` class reads email over IMAP4rev1. Unlike POP3, IMAP is stateful and
server-side: you `select()` a mailbox, then `search()` and `fetch()` within it,
leaving the messages on the server. It connects over implicit TLS by default
(port `993`) and parses each message into the same structured hash as `Pop3`.

### Imap.new(host, user, password, opts?)

Connect and authenticate, returning a client instance. The optional `opts` hash
accepts `port` (default `993`), `tls` (default `true`) and `xoauth2`.

```soli
mail = Imap.new("imap.gmail.com", "me@gmail.com", "app-password")

# Plaintext on a custom port (e.g. a local test server)
mail = Imap.new("127.0.0.1", "user", "pass", { "port": 143, "tls": false })
# ^ a private or loopback host must be named in SOLI_HTTP_ALLOW_HOSTS: Imap and
#   Pop3 follow the rules of HTTP.* (a host from a form must not reach the
#   server's own network). A connection idle for 15 minutes is closed.

# OAuth instead of a password
mail = Imap.new("imap.gmail.com", "me@work.com", "", { "xoauth2": access_token })
```

> **Gmail / 2FA accounts:** use an [App Password](https://support.google.com/accounts/answer/185833),
> not your normal password, and enable IMAP in the account settings.

#### `xoauth2` — OAuth instead of a password

A Google Workspace administrator can switch app passwords off for a whole
domain, and by default now does: `LOGIN` then has no credential the server will
accept, and the mailbox is unreachable over IMAP without `AUTHENTICATE XOAUTH2`.
Pass the OAuth **access token** as `opts.xoauth2` and leave the password empty —
minting it from a refresh token is yours to do (see
[OAuth client](oauth-client.md)); Soli never sees the long-lived credential.

```soli
token = OAuth.refresh(...)["access_token"]
mail  = Imap.new("imap.gmail.com", "me@work.com", "", { "xoauth2": token })
```

A refusal comes back as `IMAP authentication failed: XOAUTH2 refused (NO): ...`.

### Instance methods

| Method | Returns |
|--------|---------|
| `mail.select(mailbox = "INBOX")` | Mailbox status: `{ "mailbox", "exists", "recent", "unseen", "uidvalidity", "uidnext", "flags" }`. Selects it for subsequent calls. |
| `mail.mailboxes()` | `[ { "name", "delimiter", "flags" }, ... ]` — all mailboxes/folders |
| `mail.search(criteria = "ALL")` | Array of **sequence numbers** matching an IMAP search key |
| `mail.uid_search(criteria = "ALL")` | Array of **UIDs** matching an IMAP search key |
| `mail.fetch(seq)` | A parsed message hash for the given sequence number |
| `mail.fetch_uid(uid)` | A parsed message hash for the given UID |
| `mail.fetch_all()` | An array of parsed message hashes from the selected mailbox |
| `mail.fetch_headers(seq)` / `mail.fetch_headers_uid(uid)` | One message, **headers only** — see below |
| `mail.fetch_headers_range(lo, hi)` | Headers for sequence numbers `lo:hi`, in **one** round trip |
| `mail.fetch_headers_set(set)` | Headers for a UID set — `"100:*"`, `"1,5,9"` — in one round trip |
| `mail.mark_seen(seq)` / `mail.mark_unseen(seq)` | Toggle the `\Seen` flag; returns `true` |
| `mail.delete(seq)` | Marks the message `\Deleted` (removed on `expunge`); returns `true` |
| `mail.expunge()` | Permanently removes `\Deleted` messages; returns `true` |
| `mail.copy(seq, mailbox)` | Copies the message into another mailbox; returns `true` |
| `mail.move(seq, mailbox)` | Moves the message (RFC 6851 `MOVE`); returns `true` |
| `mail.uid_mark_seen(uid)` / `mail.uid_mark_unseen(uid)` | The same flag, addressed by UID |
| `mail.uid_delete(uid)` | Marks the message `\Deleted`, addressed by UID |
| `mail.uid_copy(uid, mailbox)` / `mail.uid_move(uid, mailbox)` | Copy/move, addressed by UID |
| `mail.logout()` | Closes the connection; returns `true` |

`fetch_all()` requires a prior `select()` and is capped at 200 messages by
default; raise it with the `SOLI_IMAP_MAX_MESSAGES` environment variable.
`fetch`/`fetch_uid` use `BODY.PEEK[]`, so reading a message does **not** mark it
`\Seen` — call `mark_seen()` explicitly if you want that.

A server is not trusted: a reply that is too large (`SOLI_IMAP_MAX_RESPONSE_BYTES`,
512 MiB; one message, `SOLI_IMAP_MAX_LITERAL_BYTES`, 32 MiB) or takes too long
(`SOLI_MAIL_COMMAND_TIMEOUT`, 600 seconds) raises, and so does a connection
that breaks. Either way the connection is closed, since what is left of that
reply would be taken for the next one: later calls raise `Imap connection is
closed`, and you connect again with `Imap.new`. A refusal the server sent whole
(`NO`, `BAD`) leaves the connection open.

### Listing without downloading

`fetch`/`fetch_uid` ask for the whole message: every part, every attachment.
That is right when you are about to *read* one and ruinous when you are drawing
a list of twenty, where nothing but the sender, the subject and the date is ever
shown — a modest inbox costs megabytes and seconds to list.

The `fetch_headers*` family asks the server for four header lines instead
(`SUBJECT FROM TO DATE`), so a list costs kilobytes. What comes back is parsed
by the same code into the same hash, with `text_body` and `html_body` simply
absent — fetch those when someone opens the message.

```soli
uids = mail.uid_search("ALL")
rows = mail.fetch_headers_set("100:*")     # one round trip for the whole run
for row in rows
  print("#{row["subject"]} — #{row["bytes"]} bytes, #{row["clips"]} attachment(s)")
end

msg = mail.fetch_uid(rows[0]["uid"])       # the body, only when it is wanted
```

A headers-only row carries two fields a full fetch does not need:

| Field | Meaning |
|-------|---------|
| `bytes` | The message's real size (`RFC822.SIZE`). `size` is the length of what *came back*, which for a headers fetch is the header block, not the message. |
| `clips` | How many parts declare themselves attachments (from `BODYSTRUCTURE`), without downloading any of them. |

`fetch_headers_range(lo, hi)` and `fetch_headers_set(set)` are one command and
one wait for the whole run, where a loop over `fetch_headers_uid` is one of each
per message. A set is digits, `,`, `:` and `*` — the RFC 3501 sequence-set
grammar. Anything else is refused rather than interpolated onto the wire.

### Addressing by UID

Every mutating verb above takes a **sequence number**, which is a position and
moves whenever anything before it is removed. A client that stores messages
holds UIDs, so it had to turn each one into a position first with a
`SEARCH UID n` — a whole extra round trip, and an application that answers
nothing while it waits. The `uid_*` methods are the same operations addressed
the way the caller already knows how, in one turn instead of two:

```soli
mail.uid_mark_seen(4821)
mail.uid_move(4821, "Archive")
```

### Search criteria

`criteria` is passed straight through as an IMAP search key, so any standard
expression works:

```soli
mail.uid_search("UNSEEN")                       # unread
mail.search("FROM alice@example.com")           # by sender
mail.search("SINCE 1-Jun-2026 SUBJECT invoice") # combine keys
mail.search("ALL")                              # everything (the default)
```

### Message hash shape

Fetched messages carry the same fields as `Pop3` plus IMAP identity fields
(`seq`, `uid`, `flags`):

```soli
{
  "seq":          1,
  "uid":          4821,
  "flags":        ["\\Seen", "\\Answered"],
  "size":         2048,
  "subject":      "Hello from Alice",
  "from":         { "name": "Alice", "address": "alice@example.com" },
  "to":           [ { "name": "Bob", "address": "bob@example.com" } ],
  "date":         "2026-06-01T10:00:00Z",
  "text_body":    "Hi Bob, ...",
  "html_body":    "<p>Hi Bob, ...</p>",
  "parts":        [ { "content_type": "text/plain",    "body": "Hi Bob, ..." },
                    { "content_type": "text/markdown", "body": "Hi **Bob**, ..." },
                    { "content_type": "text/html",     "body": "<p>Hi Bob, ...</p>" } ],
  "attachments":  [ { "name": "report.pdf", "content_type": "application/pdf", "size": 51200 } ],
  "raw":          "From: Alice ..."   # full RFC822 source
}
```

### Example

```soli
mail = Imap.new("imap.gmail.com", "me@gmail.com", "app-password")

info = mail.select("INBOX")
print("#{info["exists"]} messages, #{info["unseen"]} unread")

# Fetch and archive every unread message
for uid in mail.uid_search("UNSEEN")
  msg = mail.fetch_uid(uid)
  print("#{msg["date"]} — #{msg["from"]["address"]}: #{msg["subject"]}")
  mail.mark_seen(msg["seq"])
end

mail.logout()
```

## JSON Functions

### json_parse(string)

Parses a JSON string into a Soli value.

**Parameters:**
- `string` (String) - JSON string to parse

**Returns:** Any - Parsed value (Hash, Array, String, Int, Float, Bool, or null)

**Example:**
```soli
data = json_parse('{"name": "Alice", "age": 30}')
println(data["name"])  # Alice
```

### json_stringify(value)

Converts a Soli value to a JSON string.

**Parameters:**
- `value` (Any) - Value to serialize

**Returns:** String - JSON representation

**Example:**
```soli
json = json_stringify({ "name": "Alice", "scores": [95, 87, 92] })
println(json)  # {"name":"Alice","scores":[95,87,92]}
```

> **Not safe inside a `<script>`.** A `</script>` in any string value ends the
> element — the HTML tokenizer does not care that it sits inside a JSON string —
> and everything after it is parsed as markup. Use `json_script()` there.

### json_script(value)

Converts a Soli value to JSON that is safe to embed in an HTML `<script>` body.

`<`, `>` and `&` become `\uXXXX` escapes, along with U+2028 and U+2029 (valid in
JSON, but line terminators in JavaScript source). A JSON parser reads those
escapes back as the original characters, so the value a script receives is
unchanged; what changes is that nothing in the output can end the element or be
reinterpreted by the HTML parser.

**Parameters:**
- `value` (Any) - Value to serialize

**Returns:** String - JSON with the HTML-significant characters escaped

**Example:**
```erb
<script>
  window.__data = <%- json_script(post) %>;
</script>
```

`j()` is not an alternative here: it escapes for a JavaScript *string
literal* (`'…'`, `"…"` or a template literal — quotes, backtick, `$`, and
`<` `>` `&` as `\x3c` `\x3e` `\x26`), which is not what a JSON document needs.

---

## AI Functions

Embedding generation and LLM text completion against OpenAI-compatible
endpoints. Endpoints and API keys are read from the environment, so credentials
stay out of app code and there is one place to review where text is sent (a
single point for GDPR / data-residency review). Any OpenAI-compatible server
works — OpenAI, or a self-hosted vLLM / Ollama / llama.cpp (which often need no
API key).

### embed(text)

Generate an embedding vector for a string — the write-side counterpart to
`Model.similar`, which embeds the *query* but not the documents you store.

**Parameters:**
- `text` (String) - text to embed

**Returns:** Array<Float> - the embedding vector

**Environment:** `SOLI_EMBEDDING_API_KEY` (required), `SOLI_EMBEDDING_URL`
(default `https://api.openai.com/v1/embeddings`), `SOLI_EMBEDDING_MODEL`
(default `text-embedding-3-small`). Raises if the key is unset or the call fails.

**Example:**
```soli
class Article < Model
  vector_index "embedding", dimension: 1536, metric: "cosine"

  before_save fn() {
    this.embedding = embed(this.title + "\n" + this.body)
  }
end
```

### embed_batch(texts)

Embed many texts in a single request, returned in input order. Use it to
back-fill embeddings over an existing collection instead of one call per row.

**Parameters:**
- `texts` (Array<String>) - texts to embed

**Returns:** Array<Array<Float>> - one vector per input, in input order

**Example:**
```soli
articles = Article.where({ "embedding": null }).all
vectors  = embed_batch(articles.map(fn(a) a.title))
articles.each_with_index(fn(article, i) {
  article.embedding = vectors[i]
  article.save()
})
```

### llm_generate(system, user)

Chat completion via an OpenAI-compatible `chat/completions` endpoint.

**Parameters:**
- `system` (String) - system prompt (role/instructions)
- `user` (String) - user prompt

**Returns:** String - the model's completion text

**Environment:** `SOLI_LLM_URL` (default
`https://api.openai.com/v1/chat/completions`), `SOLI_LLM_API_KEY` (optional —
omitted from the request when unset, for keyless local servers), `SOLI_LLM_MODEL`
(default `gpt-4o-mini`), `SOLI_LLM_TEMPERATURE` and `SOLI_LLM_MAX_TOKENS`
(optional — only sent when set), `SOLI_LLM_TIMEOUT_SECS` (default `600`: how
long to wait for the answer, or between two chunks of a streamed one). Raises if
the call fails or times out.

**Example:**
```soli
summary = llm_generate(
  "You summarize support tickets in one sentence.",
  ticket.body
)
```

---

## Cryptography Functions

All cryptographic functions are available both as static methods on the `Crypto` class and as standalone functions.

### Hash Functions

> **⚠ Not for password storage.** SHA-256, SHA-512, and MD5 are general-purpose hashes — they are fast by design, which is exactly the wrong property for a password store (an attacker brute-forces them just as fast). For passwords, use [`Crypto.argon2_hash`](#cryptoargon2_hashpassword--argon2_hashpassword). For verifying tokens / MACs in constant time, use [`secure_compare`](#secure_compareab--cryptosecure_compareab).

#### Crypto.sha256(data) / sha256(data)

Computes SHA-256 hash of a string. Use for file checksums, ETags, content addressing — **not** for password hashing.

**Parameters:**
- `data` (String) - The data to hash

**Returns:** String - 64-character hex string (32 bytes)

**Example:**
```soli
hash = Crypto.sha256("hello")
# "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
```

#### Crypto.sha256_base64(b64)

SHA-256 of the **bytes** a base64 string holds — the digest `sha256sum` prints
for the file. PDFs, uploads and attachments travel as base64 in Soli, and
`Crypto.sha256` would hash the base64 text instead.

```soli
pdf = PDF.render(template, data)
Crypto.sha256_base64(pdf)          # same as `sha256sum invoice.pdf`
```

Raises on a string that is not valid base64.

#### Crypto.sha512(data) / sha512(data)

Computes SHA-512 hash of a string. Same caveats as `sha256` — **not** for password hashing.

**Parameters:**
- `data` (String) - The data to hash

**Returns:** String - 128-character hex string (64 bytes)

**Example:**
```soli
hash = Crypto.sha512("hello")
```

#### Crypto.md5(data) / md5(data)

Computes MD5 hash of a string. **Cryptographically broken** — collisions can be constructed cheaply. Use only for non-security checksums (e.g. content fingerprinting where adversarial collisions don't matter). **Never use for passwords or signatures.**

**Parameters:**
- `data` (String) - The data to hash

**Returns:** String - 32-character hex string (16 bytes)

**Example:**
```soli
hash = Crypto.md5("hello")
# "5d41402abc4b2a76b9719d911017c592"
```

#### Crypto.sha1(data)

Computes the SHA-1 hash of a String or byte Array. **Broken for collisions**: use it only where a protocol requires it (verifying an RSA-SHA1 signature from a payment gateway, legacy checksums), never for new signatures or passwords.

**Parameters:**
- `data` (String or byte Array) - The data to hash

**Returns:** String - 40-character hex string (20 bytes)

**Example:**
```soli
Crypto.sha1("abc")
# "a9993e364706816aba3e25717850c26c9cd0d89d"
```

#### Crypto.hmac(message, key, algorithm?) / hmac(message, key)

Computes an HMAC message authentication code, as lowercase hex.

**Parameters:**
- `message` (String or byte Array) - The message to authenticate
- `key` (String or byte Array) - The secret key. A String is used as its UTF-8 bytes; pass a byte Array (from `Hex.decode` or `Base64.decode`) when the key is binary, as with a payment gateway that hands you a hex-encoded key
- `algorithm` (String, optional) - `"sha256"` (default), `"sha512"` or `"sha1"`

**Returns:** String - hex: 64 characters for sha256, 128 for sha512, 40 for sha1

The standalone `hmac(message, key)` is HMAC-SHA256 with String arguments only.

**Example:**
```soli
mac = Crypto.hmac("message", "secret_key")
# Use for API signature verification, webhook validation, etc.

# Paybox: HMAC-SHA512 with the hex key decoded to bytes, in uppercase
signature = Crypto.hmac(fields, Hex.decode(hmac_key_hex), "sha512").upcase
```

#### secure_compare(a, b) / Crypto.secure_compare(a, b)

Constant-time string equality. Use whenever comparing two values where one comes from an untrusted source and timing-leak of the comparison would help an attacker — verifying an HMAC, a webhook signature, a CSRF token, a session-derived MAC. A naïve `a == b` short-circuits at the first differing byte and leaks the prefix length to a timing attacker.

**Parameters:**
- `a` (String)
- `b` (String)

**Returns:** Bool - `true` only if both strings have the same length **and** bytes. Length is not secret; equal-length inputs run in time proportional only to the length, not the position of any differing byte.

**Example:**
```soli
expected = Crypto.hmac(payload, getenv("WEBHOOK_SECRET"))
if secure_compare(expected, request_signature)
  # Trust the request
end
```

### Secure Random

Cryptographically secure random values drawn from the operating system entropy
source. These are the only random-number facilities in the language — there is no
`Math.random`, so a token or nonce has no non-cryptographic alternative to reach
for by mistake.

All three take a **byte** count, not a character count, and reject anything
outside `1..=1024`.

#### Crypto.random_hex(n)

**Parameters:**
- `n` (Int) - number of random **bytes**

**Returns:** String - `2n` lowercase hex characters.

`Crypto.random_hex(32)` produces a 64-character string, matching what
`openssl rand -hex 32` gives you — the form expected for `SOLI_ENCRYPTION_KEY`
and `JWT_SECRET`.

#### Crypto.random_bytes(n)

**Returns:** Array - `n` integers in `0..=255`. Compose with
`Base64.urlsafe_encode` or `Hex.encode` for other representations.

#### Crypto.random_token(n = 32)

**Returns:** String - unpadded URL-safe Base64 of `n` random bytes.

The default 32 bytes gives 256 bits of entropy in 43 URL-safe characters. This
is the right primitive for OAuth `state`, PKCE verifiers, authorization codes,
refresh tokens, and any opaque identifier that travels in a URL.

```soli
state = Crypto.random_token()
Session.set("oauth_state", state)
```

### Tamper-Evidence (Hash Chains & Merkle Trees)

Two building blocks for verifiable, append-only data — audit logs, provenance
trails, and hash-chained ledgers.

#### Crypto.canonical_json(value)

Serializes a value to **canonical JSON** — object keys sorted lexicographically,
recursively — so the same logical content always produces the same bytes, and
therefore the same hash. Ordinary JSON serialization (`.to_json`) preserves
insertion order, which is not stable enough to hash; use this whenever you hash a
structured value.

**Parameters:**
- `value` (Any) - A JSON-shaped value (Hash, Array, String, Int, Float, Bool, null). Opaque values (functions, class instances, …) raise, and so does a hash with two keys JSON writes the same way (`1` and `"1"`), and a value nested more than 512 levels deep.

**Returns:** String - Deterministic JSON text.

**Example:**
```soli
Crypto.canonical_json({ "b": 1, "a": 2 })   # {"a":2,"b":1}
Crypto.canonical_json({ "a": 2, "b": 1 })   # {"a":2,"b":1}  (same bytes)

# Stable content hash of a record:
record = { "amount": 100, "to": "alice" }
hash = Crypto.sha256(Crypto.canonical_json(record))
```

#### Crypto.merkle_root(hashes)

Computes the **Merkle root** of an array of hex leaf hashes — a single hash that
proves the entire set. Nodes are combined pairwise as `sha256(left ‖ right)`; an
odd node is paired with itself. An empty array hashes the empty string; a single
leaf is its own root. The root changes if any leaf changes or is reordered.

**Parameters:**
- `hashes` (Array<String>) - Hex hash strings (e.g. each record's `sha256`).

**Returns:** String - 64-character hex Merkle root.

**Example:**
```soli
leaves = records.map(fn(r) Crypto.sha256(Crypto.canonical_json(r)))
root = Crypto.merkle_root(leaves)
# Publish `root` to prove the set is intact; re-derive it later to detect tampering.
```

#### Crypto.ledger_hash(prev_hash, seq, data)

The leaf hash of a hash-chained ledger record — a one-call shorthand for
`Crypto.sha256(prev_hash + ":" + str(seq) + ":" + Crypto.canonical_json(data))`.
Because it's a single definition, the code that writes records and the code that
verifies them share the exact same formula and can't drift apart.

**Parameters:**
- `prev_hash` (String) - The previous record's `hash` (or 64 zeros for the genesis record)
- `seq` (Int) - The record's monotonic sequence number
- `data` (Hash) - The record's user fields (canonicalized internally)

**Returns:** String - 64-character hex hash committing to the previous record, the sequence, and the content.

**Example:**
```soli
prev = "0000000000000000000000000000000000000000000000000000000000000000"
hash = Crypto.ledger_hash(prev, 0, { "amount": 100, "to": "alice" })
```

> **Tamper-evident ledgers.** Chain records so each commits to the one before it
> (`Crypto.ledger_hash(prev_hash, seq, data)`) — any later edit or deletion breaks
> the chain and is detectable by recomputing it. See the blog post
> [Tamper-Evident Audit Logs in Soli](/docs/blog/tamper-evident-ledgers) for a
> complete, verifiable example.

### Base64 Encoding

Base64 encoding and decoding is available via the **Base64 class**:

- `Base64.encode(data)` - Encodes a string to Base64
- `Base64.decode(data)` - Decodes a Base64 string
- `Base64.urlsafe_encode(data)` - Encodes to **unpadded** URL-safe Base64 (RFC 4648 §5)
- `Base64.urlsafe_decode(data)` - Decodes URL-safe Base64, with or without padding

The URL-safe variant uses `-` and `_` in place of `+` and `/` and never emits
`=` padding — the form required by JWS, JWK, PKCE and JWK thumbprints. Use it
whenever a value travels in a URL, a JWT, or a JSON Web Key:

```soli
# PKCE S256 challenge: sha256 returns hex, so decode to bytes before encoding.
challenge = Base64.urlsafe_encode(Hex.decode(Crypto.sha256(code_verifier)))
```

See the [Base64 class documentation](/docs/utility/base64) for details.

### Character Encodings (Charsets)

Soli strings are UTF-8. The **Encoding class** converts between UTF-8 and legacy
byte encodings (Latin-1 / ISO-8859-1 / Windows-1252, etc.), so you can import a
non-UTF-8 file without turning accented characters into `?`:

- `Encoding.decode(input, label)` - Decodes bytes (`Array<Int>`) or a string from
  `label` into a UTF-8 string.
- `Encoding.encode(string, label)` - Encodes a UTF-8 string into a byte array in
  `label`.

Labels follow the WHATWG Encoding Standard (`"latin1"`, `"iso-8859-1"`,
`"windows-1252"`, `"utf-8"`, …); `latin1`/`iso-8859-1` alias to `windows-1252`.
An unknown label raises.

```soli
# Import a Latin-1 file as UTF-8
raw  = slurp("clients.csv", "binary")
text = Encoding.decode(raw, "latin1")
# or in one step: slurp("clients.csv", "latin1")

# Export UTF-8 back to Latin-1
barf("clients.csv", Encoding.encode(text, "latin1"))
```

See the [Encoding class documentation](/docs/utility/encoding) for details.

### Password Hashing

#### Crypto.argon2_hash(password) / argon2_hash(password)

Hashes a password using Argon2id (recommended).

**Parameters:**
- `password` (String) - The password to hash

**Returns:** String - The hash string

**Example:**
```soli
hash = Crypto.argon2_hash("secretpassword")
# $argon2id$v=19$m=19456,t=2,p=1$...
```

#### Crypto.argon2_verify(password, hash) / argon2_verify(password, hash)

Verifies a password against an Argon2 hash.

**Parameters:**
- `password` (String) - The password to verify
- `hash` (String) - The stored hash

**Returns:** Bool - true if password matches

**Example:**
```soli
if Crypto.argon2_verify(user_input, stored_hash)
  println("Password correct!")
end
```

#### password_hash(password)

Alias for `Crypto.argon2_hash`.

#### password_verify(password, hash)

Alias for `Crypto.argon2_verify`.

### TOTP (two-factor authentication)

RFC 6238 time-based one-time passwords — the six-digit codes of Google
Authenticator, Authy, 1Password and the like. Built in: no gem, no external
2FA provider. Secrets are **Base32** strings.

#### Crypto.totp_generate(secret, time?, period?)

Returns the current code as a 6-digit String. `time` is a Unix timestamp
(default: now), `period` the step length in seconds (default 30).

```soli
Crypto.totp_generate("GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ", 59, 30)  # "287082" (RFC 6238 vector)
```

#### Crypto.totp_verify(secret, code, time?, period?)

Verifies a TOTP code against a Base32 secret. It accepts the current
code and the previous/next step (±1 step, so a code stays valid for up to ~90 s
at the default 30 s period) to tolerate clock drift.

> **No replay protection.** The function is stateless: the same code verifies
> again and again within its window. Use [`Crypto.totp_step`](#cryptototp_stepsecret-code-time-period)
> to learn which step a code belongs to, and **rate-limit** attempts — six
> digits are only 10⁶ guesses.

#### Crypto.totp_step(secret, code, time?, period?)

The time step (`time / period`) `code` is valid for, among the current step
and its two neighbours, or `nil` when it matches none — or is not six digits,
which `totp_verify` raises on. Store the step you last accepted and refuse one
at or before it: that is the replay protection.

```soli
step = Crypto.totp_step(record.secret, params["code"])
if !step.nil? && step > (record.last_step ?? 0)
  record.update({"last_step": step})
  # signed in
end
```

`soli generate auth --two-factor` scaffolds all of this — enrolment, backup
codes, the sign-in challenge, lockout. See
[Authentication → Two-factor](/docs/security/authentication#two-factor).

#### Crypto.totp_uri(secret, account_name?, issuer?, period?)

Builds the `otpauth://totp/...` URI an authenticator app enrolls from. Show it
as a QR code — `<%- qr_svg(uri) %>` in a view — and as the raw secret for
manual entry.

```soli
Crypto.totp_uri(secret, "ada@example.com", "MyApp")
# otpauth://totp/MyApp:ada%40example.com?secret=...&algorithm=SHA1&digits=6&period=30&issuer=MyApp
```

#### Crypto.totp_secret()

A fresh secret: 160 random bits (the size RFC 4226 recommends) as 32 Base32
characters.

```soli
secret = Crypto.totp_secret   # "K5QW4ZLSMFZGK3DJNZTSA5DIMUQHG2LU"
```

Store the secret encrypted at rest (`encrypts(:secret)` on the model), and only
switch 2FA on once the user has typed back one valid code from the freshly
enrolled app.

### X25519 Key Exchange

#### Crypto.x25519_keypair() / x25519_keypair()

Generates a new X25519 key pair.

**Returns:** Hash - `{ "public": String, "private": String }` (hex-encoded, 64 chars each)

**Example:**
```soli
keypair = Crypto.x25519_keypair()
println(keypair["public"])
```

#### Crypto.x25519_public_key(private_key) / x25519_public_key(private_key)

Derives the public key from a private key.

**Parameters:**
- `private_key` (String) - Hex-encoded private key

**Returns:** String - Hex-encoded public key

#### Crypto.x25519_shared_secret(private_key, public_key) / x25519_shared_secret(private_key, public_key)

Computes the shared secret from a private key and another party's public key.

**Parameters:**
- `private_key` (String) - Your hex-encoded private key
- `public_key` (String) - Their hex-encoded public key

**Returns:** String - Hex-encoded shared secret (RFC 7748, as every other X25519 implementation answers)

**Example:**
```soli
# Alice
alice = Crypto.x25519_keypair()

# Bob
bob = Crypto.x25519_keypair()

# Both compute the same shared secret
alice_secret = Crypto.x25519_shared_secret(alice["private"], bob["public"])
bob_secret = Crypto.x25519_shared_secret(bob["private"], alice["public"])
# alice_secret == bob_secret
```

### Ed25519 Signatures

#### Crypto.ed25519_keypair() / ed25519_keypair()

Generates a new Ed25519 signing key pair (RFC 8032): the private key is the 32-byte
seed, the public key the one every other implementation derives from it.

**Returns:** Hash - `{ "public": String, "private": String }` (hex-encoded, 64 chars each)

### XML Digital Signature Primitives

Low-level building blocks for RSA signatures and XML-DSig / SAML / WS-Security:
2048-bit modular exponentiation, PKCS#1 v1.5 padding, and exclusive XML
canonicalization. All octet inputs are hex strings (an optional `0x` prefix is
allowed) or arrays of byte-valued `Int`s; results are returned as hex strings.

> **⚠ These are primitives, not a turn-key signer.** They give you `m^e mod n`,
> the PKCS#1 padding frame, and a canonical byte stream — you compose the digest,
> the `DigestInfo`, and reference resolution yourself. Use a vetted library if one
> is available for your platform.

#### Crypto.modexp(base, exp, modulus)

Computes `base^exp mod modulus` over big-endian octet strings. The result is
left-padded with zero octets to the modulus width (`k = ceil(bits(modulus)/8)`),
matching the RSA convention where a signature or ciphertext is always `k` octets
wide — so the output drops straight into the PKCS#1 helpers.

**Returns:** String — big-endian hex, `k` octets wide. Errors if the modulus is zero,
or if an operand is over its size cap: modulus and exponent at most **8192 bits**,
base at most **16384 bits** (a request-supplied operand could otherwise pin a
worker for minutes).

```soli
# 4^13 mod 497 = 445 (0x01bd); modulus 0x01f1 is 2 octets, so output is 2 octets
Crypto.modexp("04", "0d", "01f1")   # => "01bd"
```

> **Not for a private exponent.** `modexp` is schoolbook exponentiation: no
> blinding, and a running time that depends on the bits of `exp`. Raising a
> padded digest to an RSA key's `d` with it leaks that key through timing to
> anyone who can have you sign chosen messages. Sign with `RsaKey.sign`, which
> uses `ring`; keep `modexp` for public-exponent work (verifying) and interop.

#### Crypto.pkcs1_pad(data, key_size, block_type?)

Applies PKCS#1 v1.5 padding (RFC 8017): `EM = 0x00 || BT || PS || 0x00 || data`,
producing an encoded message exactly `key_size` octets long. `block_type` defaults
to `1` (signature padding — `PS` is all `0xFF`); pass `2` for encryption padding
(`PS` is random non-zero octets). `data` must be at most `key_size - 11` octets.

**Returns:** String — the `key_size`-octet encoded message as hex.

#### Crypto.pkcs1_unpad(encoded_message)

Strips PKCS#1 v1.5 padding, returning the embedded data. Validates the
`0x00 || BT` prefix, the minimum 8-octet padding string, and (for block type 1)
that every padding octet is `0xFF`.

**Returns:** String — the recovered data octets as hex. Errors on malformed padding.

> **Not constant-time.** Which check fails, and when, leaks through timing and
> through the error itself. Use it for signature verification and interop only;
> never surface its errors (or their timing) from an endpoint that decrypts
> attacker-supplied ciphertext — that is a Bleichenbacher padding oracle.

```soli
# Verify an RSA signature by hand: raise it to the public exponent e and
# unpad. (To sign, use RsaKey.sign: see the note under Crypto.modexp.)
recovered = Crypto.pkcs1_unpad(Crypto.modexp(signature, rsa_e, rsa_n))
assert(recovered.ends_with?(Crypto.sha256(canonical_xml)))
```

#### Xml.c14n_exclusive(xml, inclusive_prefixes_or_options?)

Canonicalizes an XML document with the W3C **Exclusive XML Canonicalization 1.0**
algorithm (`http://www.w3.org/2001/10/xml-exc-c14n#`) — the canonical form
signed by XML-DSig. Empty elements expand to start/end pairs, attributes and
namespace declarations are sorted, the XML declaration and comments are removed,
and (the "exclusive" part) namespace declarations that are not visibly utilized
are dropped rather than inherited from ancestors. `DOCTYPE` declarations are
rejected (XXE defense), and so is a prefix bound to an empty URI
(`xmlns:p=""`, forbidden by XML 1.0): the canonical form has no way to write
it, so it could change what a signed element means without changing its
digest.

The optional second argument is either the **InclusiveNamespaces PrefixList**
directly — a space-separated string (e.g. `"ds saml"`) or an array of prefixes,
`#default` selecting the default namespace — or an **options hash**:

| Key | Type | Meaning |
|-----|------|---------|
| `inclusive_prefixes` | String / Array | as above |
| `id` | String | canonicalize only the subtree of the element whose `Id`/`ID`/`id` attribute matches (inheriting the ancestor namespace context) — resolves a `Reference URI="#..."` |
| `enveloped_signature` | Bool | drop any descendant `<ds:Signature>` (the enveloped-signature transform) |

**Returns:** String — the canonical UTF-8 serialization.

```soli
Xml.c14n_exclusive("<?xml version=\"1.0\"?><doc b='2' a='1'/>")
# => "<doc a=\"1\" b=\"2\"></doc>"

# An ancestor namespace that the signed element doesn't use is dropped:
xml = "<n0:r xmlns:n0=\"http://a\" xmlns:n2=\"http://c\"><n1:e xmlns:n1=\"http://b\">x</n1:e></n0:r>"
Xml.c14n_exclusive(xml)
# => "<n0:r xmlns:n0=\"http://a\"><n1:e xmlns:n1=\"http://b\">x</n1:e></n0:r>"  (n2 removed)

# Canonicalize the SAML-referenced element with its signature stripped:
Xml.c14n_exclusive(saml_response, {"id": "_assertion1", "enveloped_signature": true})
```

> **Note:** comments are omitted (the no-comments form). Line endings are
> normalised before parsing (CRLF and a lone CR become LF).
>
> These three functions read their input with the same parser as
> [`Xml.parse`](xml.md) and give byte-for-byte the output they gave before. Newly
> refused: binding the reserved `xml`/`xmlns` prefixes or their namespace URIs,
> more than 4096 namespace declarations on one element or in scope, names over
> 4096 bytes, more than 1024 attributes on one element. Relaxed: a trailing root
> element they ignore is no longer checked, so `<a/><b x="&foo;"/>` canonicalises
> to `<a></a>` instead of raising. For a parsed tree you can query and change,
> use [`Xml.parse`](xml.md).

#### Xml.get_element_by_id(xml, id)

Returns the element whose `Id`/`ID`/`id` attribute equals `id`, serialized as a
standalone XML fragment with the inherited ancestor namespaces injected onto its
root (so it re-parses and re-canonicalizes identically to the in-context
subtree). They are declared on the fragment's root only, not again on each
descendant. Errors if no such element exists.

**Returns:** String — the element subtree as standalone XML.

#### Xml.get_elements_by_tag(xml, local_name)

Returns every element with the given local name (namespace prefix ignored),
each as a standalone XML fragment. Used to locate elements that have no `Id`,
such as `<ds:SignedInfo>`. Raises when the fragments add up to more than
32 MiB (matches can nest, and each carries every namespace in scope).

**Returns:** Array of String.

#### X509.public_key(cert)

Parses an X.509 certificate and extracts its RSA public key. Accepts PEM
(`-----BEGIN CERTIFICATE-----`), bare base64 (as found in a SAML metadata
`<ds:X509Certificate>`), hex, or a raw DER byte array.

**Returns:** Hash — `{ "algorithm": "RSA", "n": hex, "e": hex, "bits": Int }`.
The `n`/`e` hex strings drop straight into `Crypto.modexp`.

```soli
key = X509.public_key(idp_metadata_cert)
em  = Crypto.modexp(signature, key["e"], key["n"])   # RSA verify step
```

#### X509.fingerprint(cert, algorithm?)

Returns the certificate fingerprint (hash of the DER bytes) as hex. `algorithm`
is `"sha256"` (default) or `"sha1"`. Fingerprints the whole certificate; for TLS
pinning that survives renewal, pin the key with `X509.spki_pin` instead.

**Returns:** String — hex digest.

#### X509.info(cert)

What a certificate says: `subject`, `issuer`, `serial`, `not_before`,
`not_after` (ISO-8601 UTC), `not_before_unix`, `not_after_unix`, `days_left`,
`expired`, `not_yet_valid`, `dns_names` (the SAN DNS entries) and `pem`.

`days_left` is whole days until `not_after`, floored, and **negative** once the
certificate has expired — so a threshold check (`days_left <= 30`) never reads
"expired yesterday" as "expires today".

```soli
info = X509.info(File.read("cert.pem"))
print("#{info["subject"]} expires #{info["not_after"]} (#{info["days_left"]} days)")
```

#### X509.peer_certificate(host, port = 443, timeout = 10)

Completes a TLS handshake with `host:port` and returns `X509.info` of the
certificate the server presents, plus `host`, `port` and `chain_length`. No
application data is sent.

The chain is **not validated**, on purpose: this is for watching certificates,
and an expiry probe must be able to report an expired or self-signed
certificate that a validating client would refuse before showing it. The
handshake signature is still checked, so the server must hold the key of the
certificate it presents. It goes through the same SSRF guard as `HTTP`
(loopback and private ranges refused outside `soli test` and
`SOLI_DEV_ALLOW_SSRF`), tries every resolved address in turn, and raises on
refusal, DNS failure, timeout or a failed handshake. `timeout` is in seconds,
up to 60, and bounds the whole handshake. Pointed at a port that does not speak
TLS, the error says so — `no TLS handshake from host:80 within 10.0s — is it a
TLS port?` — rather than the socket's `Resource temporarily unavailable`.

```soli
peer = X509.peer_certificate("example.com")
alert("renew #{peer["host"]}") if peer["days_left"] <= 30
```

#### TCP.check(host, port, timeout: seconds)

Is a TCP port reachable? Connects, measures, and closes — no byte is sent or
read. Returns `{"open": Bool, "latency_ms": Float|nil, "error": String|nil}`;
an unreachable port is an answer (`open: false` with the reason), not an
exception. `timeout` (positional or named) is in seconds, default 5, up to 60.

```soli
probe = TCP.check("db.example.com", 5432, timeout: 2)
alert("database unreachable: #{probe["error"]}") unless probe["open"]
probe["latency_ms"]   # 3.412
```

It applies the same SSRF policy as `HTTP`: loopback, private, link-local and
CGNAT addresses are refused (it raises) unless the host is listed in
`SOLI_HTTP_ALLOW_HOSTS` (`host` or `host:port`), or under `soli test` /
`SOLI_DEV_ALLOW_SSRF=1`. The check is made on the host as written and again on
every address it resolves to, so DNS cannot swap in a private address. There
is deliberately no general socket API. Not available on the edge
(Cloudflare Workers) build.

#### X509.spki_pin(cert)

The public-key pin for TLS certificate pinning:
`base64(SHA-256(SubjectPublicKeyInfo))`, returned as `"sha256/<base64>"` — the
form an Android Network Security Config `<pin-set>` or any HPKP-style pinner
expects.

It pins the **key**, not the certificate, which is what lets a pinned client
survive a certificate renewal: as long as the renewal reuses the key, the pin is
unchanged. Pin the certificate (or its `fingerprint`) instead and the client
breaks on every ~90-day rotation.

```soli
pin = X509.spki_pin(File.read("cert.pem"))
# => "sha256/UKm/R6MKhCiukXKhnWjBQSRBSWRwGQBLCCa/8w27Dxs="
```

> **Pinning is a footgun; treat it as one.** A wrong or lost pin **bricks the
> installed app** with no server-side fix. Always ship a **backup pin** (a
> second, offline key). For a public web app already on HSTS + Certificate
> Transparency, weigh whether the one threat it closes — a rogue or compromised
> CA — is worth the operational risk; browsers removed HPKP for this reason.
> Soli gives you the pin string but does not wire pinning into the shells by
> default.

**Returns:** String — `"sha256/<base64>"`.

#### X509.issue(options)

Issues a certificate from a CA your app holds: a key pair is generated and the
certificate for it is signed by `issuer_key`. It is what an advanced electronic
signature (eIDAS art. 26) needs — a key and a certificate per signer, made when
they sign and used once — and it can also make an intermediate CA.

```soli
identity = X509.issue({
  "issuer_cert": getenv("SIGNERS_CA_CERT"),   # PEM, basicConstraints CA:TRUE
  "issuer_key": getenv("SIGNERS_CA_KEY"),     # PEM, PKCS#8 EC P-256
  "subject": {"common_name": "Adèle Martin", "email": "adele@example.com", "country": "FR"},
  "days": 1,
  "policies": ["1.3.6.1.4.1.99999.1.1"]       # optional certificatePolicies OIDs
})

signed = PDF.sign(pdf, {
  "cert": identity["cert"], "key": identity["key"],
  "chain": [getenv("SIGNERS_CA_CERT"), root_pem],
  "name": "Adèle Martin"
})
# identity["key"] is never stored: the signature is the signer's alone.
```

| Option | Meaning |
|---|---|
| `issuer_cert`, `issuer_key` | the CA certificate and its private key, both PEM. The key must be **EC P-256** in PKCS#8 (`openssl pkcs8 -topk8 -nocrypt -in ca.key`) and match the certificate, which must be a CA |
| `subject` | `common_name` (required), `email`, `country` (two letters), `organization`, `organizational_unit`, `given_name`, `surname`, `serial_number`; UTF-8, so accents survive |
| `days` | validity, 1 (default) to 10980; capped at the issuer's own expiry |
| `ca` | `true` makes an intermediate CA (`keyCertSign`, path length 0) instead of a signing certificate |
| `policies` | OIDs written in `certificatePolicies`, e.g. your signature policy's |

A signing certificate carries `digitalSignature` + `nonRepudiation`, the
`documentSigning` (RFC 9336) and `emailProtection` extended key usages, the
email as a SAN, and subject / authority key identifiers. The key is generated
from the OS random source; it works on the edge (wasm32) build too. Available
with the `pdf` feature (on in release builds).

**Returns:** Hash — `cert` (PEM), `key` (PEM, PKCS#8 P-256), `serial` (hex),
`not_after_unix`.

#### Deflate.deflate(data) / Deflate.inflate(data)

Raw DEFLATE (RFC 1951, no zlib/gzip wrapper) — the compression used by the SAML
2.0 **HTTP-Redirect binding**. Byte conventions mirror `Base64`: `deflate`
takes a String (its UTF-8 bytes) or byte array and returns a byte array;
`inflate` returns a String when the result is valid UTF-8, else a byte array.
Designed to pipe through `Base64`:

```soli
# Inbound: decode a SAMLRequest from a redirect URL
xml = Deflate.inflate(Base64.decode(params["SAMLRequest"]))

# Outbound: encode one
param = Base64.encode(Deflate.deflate(authn_request_xml))
```

#### RsaKey.private_from_pem(pem)

Parses an RSA private key — PKCS#8 (`-----BEGIN PRIVATE KEY-----`) or PKCS#1
(`-----BEGIN RSA PRIVATE KEY-----`) PEM — so a Service Provider can **sign**
(the verification side, `X509.public_key`, only yields `(n, e)`).

**Returns:** Hash — `{ "algorithm": "RSA", "n": hex, "e": hex, "d": hex, "bits": Int }`.
To sign, use `RsaKey.sign(pem, message)`, not `Crypto.modexp(padded, key["d"], key["n"])`:
`modexp` is neither blinded nor constant-time, so its running time leaks the
private exponent to anyone who can make you sign many messages.

#### RsaKey.sign(private_pem, message, algorithm?)

Signs `message` with RSASSA-PKCS1-v1_5 (RFC 8017) — the counterpart of
`RsaKey.verify`, and what XML-DSig `rsa-sha256`, JWT `RS256` and
`openssl dgst -sha256 -sign` produce. The signature is computed by `ring`,
blinded and in constant time.

**Parameters:**
- `private_pem` (String) - PKCS#8 (`-----BEGIN PRIVATE KEY-----`) or PKCS#1 (`-----BEGIN RSA PRIVATE KEY-----`) PEM, 2048 to 8192 bits
- `message` (String or byte Array) - The data to sign, exactly as it will be verified
- `algorithm` (String, optional) - digest: `"sha256"` (default) or `"sha512"`

**Returns:** String — the signature, base64. Raises on an unreadable key, a key under 2048 bits, or another algorithm.

```soli
signature = RsaKey.sign(sp_private_key_pem, canonical_signed_info)
RsaKey.verify(sp_public_key_pem, canonical_signed_info, signature)   # => true
```

#### RsaKey.public_from_pem(pem)

Parses a bare RSA **public** key — SPKI (`-----BEGIN PUBLIC KEY-----`) or
PKCS#1 (`-----BEGIN RSA PUBLIC KEY-----`) PEM. Use it when you hold a public
key rather than a certificate (`X509.public_key` covers that case): publishing
a JWKS, or verifying tokens signed by someone else.

**Returns:** Hash — `{ "algorithm": "RSA", "n": hex, "e": hex, "bits": Int }`.

```soli
# One JWKS entry
key = RsaKey.public_from_pem(getenv("SOLI_OIDC_PUBLIC_KEY"))
jwk = {
  "kty": "RSA", "use": "sig", "alg": "RS256",
  "n": Base64.urlsafe_encode(Hex.decode(key["n"])),
  "e": Base64.urlsafe_encode(Hex.decode(key["e"]))
}
```

#### RsaKey.verify(public_pem, message, signature, algorithm?)

Verifies an RSASSA-PKCS1-v1_5 signature (RFC 8017) with an RSA public key —
the scheme of `openssl dgst -sign`, of JWT `RS256`/`RS512`, and of the
callbacks some payment gateways sign (Paybox signs its server-to-server
notification with RSA-SHA1).

**Parameters:**
- `public_pem` (String) - SPKI (`-----BEGIN PUBLIC KEY-----`) or PKCS#1 (`-----BEGIN RSA PUBLIC KEY-----`) PEM
- `message` (String or byte Array) - The signed data, exactly as signed
- `signature` (String or byte Array) - base64 (standard or URL-safe alphabet) or raw bytes
- `algorithm` (String, optional) - digest: `"sha256"` (default), `"sha512"` or `"sha1"`

**Returns:** Bool — `false` for any signature that does not verify, including a malformed or wrong-length one. Only an unreadable key or an unknown algorithm raises. The comparison runs in constant time.

```soli
# Paybox IPN: the signed string is the returned variables before `sign`
message = "amount=#{q["amount"]}&reference=#{q["reference"]}&autorization=#{q["autorization"]}&error=#{q["error"]}"
if RsaKey.verify(paybox_public_pem, message, q["sign"], "sha1")
  # the notification comes from Paybox
end
```

#### Hex.encode(data) / Hex.decode(hex)

Bridges the hex world (`Crypto.modexp` / `sha256` / `pkcs1_*` all speak hex) and
the byte/base64 world (`Base64`, and XML-DSig's base64 `DigestValue` /
`SignatureValue`). `encode` takes a String/byte-array → hex; `decode` takes a hex
string (optional `0x` prefix) → byte array.

```soli
# hex digest -> base64 DigestValue
digest_value = Base64.encode(Hex.decode(Crypto.sha256(canonical_xml)))
# incoming base64 -> hex (to compare against a Crypto.* result)
Hex.encode(Base64.decode(incoming_b64))
```

#### Putting it together: signing an envelope

```soli
# 1. Digest the referenced element (enveloped transform; no Signature yet)
ref_canon  = Xml.c14n_exclusive(doc, {"id": "_obj1", "enveloped_signature": true})
digest_b64 = Base64.encode(Hex.decode(Crypto.sha256(ref_canon)))

# 2. Build SignedInfo (CanonicalizationMethod=exc-c14n, SignatureMethod=rsa-sha256,
#    Reference with enveloped+exc-c14n transforms and DigestValue=digest_b64), then sign it:
sig_b64   = RsaKey.sign(sp_private_key_pem, Xml.c14n_exclusive(signed_info))

# 3. Assemble <ds:Signature> (SignedInfo + <ds:SignatureValue>sig_b64</...> + KeyInfo)
#    and envelope it into the document. Verifies cleanly under any XML-DSig library.
```

#### Putting it together: verifying a SAML signature

> For SAML sign-in, use [`Saml.verify_response`](/docs/security/saml#verify-response)
> instead: it does this and the checks a hand-rolled verification usually
> misses (signature wrapping, audience, recipient, validity window, the
> request answered). The steps below are for other XML-DSig documents.

```soli
# 1. Verify the Reference digest (enveloped transform + by-id exclusive c14n)
canonical = Xml.c14n_exclusive(saml, {"id": assertion_id, "enveloped_signature": true})
if Crypto.sha256(canonical) != digest_value_hex { return false }

# 2. Verify the signature over SignedInfo
signed_info = Xml.get_elements_by_tag(saml, "SignedInfo")[0]
si_hash     = Crypto.sha256(Xml.c14n_exclusive(signed_info))
key         = X509.public_key(idp_cert)
recovered   = Crypto.pkcs1_unpad(Crypto.modexp(signature_hex, key["e"], key["n"]))
# DigestInfo = SHA-256 DER prefix + the SignedInfo hash
recovered == "3031300d060960864801650304020105000420" + si_hash
```

### ID Generation

Four ID generators are available: UUID v4 / v7 (RFC 4122), ULID, and NanoID.

> **Which one?**
> - **`uuid_v7()` / `ulid()`** — time-sortable, ideal for DB primary keys. UUID v7
>   stays in the standard 36-char UUID shape; ULID is shorter (26 chars,
>   Crockford Base32) and case-insensitive.
> - **`uuid_v4()`** — fully random UUID. Use when you don't want creation time
>   leaking into the ID (public tokens, share links, anti-enumeration).
> - **`nanoid()`** — compact, URL-safe random IDs (default 21 chars). Customize
>   size and alphabet for short codes, slugs, or invite tokens.

#### UUID.v4() / uuid_v4()

Generates a random (version 4) UUID. 122 bits of randomness from the OS CSPRNG.

**Returns:** String — 36-character hyphenated UUID

**Example:**
```soli
id = uuid_v4()
# "c74d395d-5b75-41c3-b873-ca597e1ccaac"

token = UUID.v4()  # equivalent, via the UUID class
```

#### UUID.v7() / uuid_v7()

Generates a time-ordered (version 7) UUID. The high 48 bits are a Unix
millisecond timestamp; the remaining bits are random. Two UUIDs minted in the
same millisecond stay distinct, and any two UUIDs minted in different
milliseconds sort by creation time as strings.

**Returns:** String — 36-character hyphenated UUID

**Example:**
```soli
id = uuid_v7()
# "019e6ef2-ba58-7460-ad04-55e291a8c28b"
# Lexicographic order == creation order — great for DB primary keys.

# Using the UUID class
record_id = UUID.v7()
```

#### ULID.generate() / ulid()

Generates a ULID — a 128-bit identifier encoded as 26 Crockford Base32 chars
(`0-9 A-Z` minus `I L O U`). The high 48 bits are a Unix millisecond timestamp,
the remaining 80 bits are CSPRNG random. Sorts by creation time as a string and
is case-insensitive by spec. Shorter than a UUID, no dashes — friendly for URLs
and DB keys.

`ULID.new()` is provided as an alias for `ULID.generate()`.

**Returns:** String — 26-character ULID

**Example:**
```soli
id = ulid()
# "01KSQG6MAN1B4S05KRV29NWZPT"

record_id = ULID.generate()
```

#### NanoID.generate(size?, alphabet?) / nanoid(size?, alphabet?)

Generates a NanoID — a short, URL-safe, cryptographically random ID. Defaults
to 21 characters from the 64-char URL-safe alphabet (`A-Z a-z 0-9 _ -`), which
matches the original NanoID spec and is collision-resistant enough to replace
UUIDs in most contexts.

`NanoID.new(...)` is provided as an alias for `NanoID.generate(...)`.

**Parameters:**
- `size` (Int, optional) — Length of the generated ID. Must be 1-1024. Default: 21.
- `alphabet` (String, optional) — Character set to draw from. Must be 1-255
  unique characters. Default: URL-safe 64-char alphabet.

**Returns:** String — `size`-character random ID

**Example:**
```soli
id = nanoid()
# "XBwf0cjEQmwsx8YSQRCws"

short = nanoid(10)
# "hBbpwcRh4j"

# Custom alphabet for human-friendly short codes
# (Crockford-style, no easily-confused 0/O/1/I/L)
code = nanoid(8, "23456789ABCDEFGHJKMNPQRSTVWXYZ")
# "K7M3PQ2N"

slug = NanoID.generate(12)
```

> **Sizing tip:** with the default 64-char alphabet, 21 chars ≈ 126 bits of
> entropy — comparable to a v4 UUID. Drop to 12 chars (~71 bits) only when
> per-table uniqueness is enough; never go below 10 chars for anything
> security-sensitive.

---

## JWT

`JWT.sign`, `JWT.verify` and `JWT.decode_unsafe` are the class. `jwt_sign`, `jwt_verify` and `jwt_decode_unsafe` are the same methods under their old names: they still run, and each one warns once per process that it is deprecated. `jwt_decode` stays removed.

### JWT.sign(payload, secret, options?)

Creates a signed JWT token. `jwt_sign` is the same call and warns once per process.

**Parameters:**
- `payload` (Hash) - Claims to include in the token
- `secret` (String) - Secret key for signing. Must be at least **32 bytes** for HMAC algorithms (SEC-054). Asymmetric algorithms (RS256, ES256, EdDSA) use PEM keys via the `key` option instead. Load a high-entropy value from `.env`, e.g. generate it once with `openssl rand -hex 32` and reference it as `getenv("JWT_SECRET")`. Never commit the secret to source.
- `options` (Hash, optional) - Token options
  - `expires_in` (Int) - Expiration, in seconds from now
  - `algorithm` (String) - "HS256", "HS384", "HS512", "RS256", "ES256", or "EdDSA"
  - `key` (String) - PEM-encoded private key for RS256/ES256/EdDSA algorithms (ES256: a P-256 key in PKCS#8 form, as Apple's `.p8`)
  - `kid` (String) - Key ID, written to the JWT **header**. Lets a verifier pick the right key out of a JWKS, which is what makes key rotation possible.
  - `typ` (String) - Overrides the header `typ` (default `"JWT"`). Set `"at+jwt"` for RFC 9068 access tokens.
  - `exp` (Int) - Expiration as an **absolute** Unix timestamp. Mutually exclusive with `expires_in` — supplying both raises, since they are different units and silently picking one would produce a token expiring at a time you never meant.
  - `nbf` (Int) - Not-before, as an absolute Unix timestamp
  - `iat` (Int) - Issued-at, as an absolute Unix timestamp (default: now). A non-Int raises. `expires_in` still counts from now, not from `iat`.
  - `aud` (String or Array) - Audience. RFC 7519 §4.1.3 allows either form.
  - `iss` (String) - Issuer
  - `jti` (String) - Unique token ID

Registered claims come from `options`; everything else in `payload` becomes a custom claim. `sub` is the exception — it is read from `payload`. An option always wins over a same-named key in the payload. `exp` or `iat` in the payload **raises**, naming the option to use — they used to be dropped silently.

**Returns:** String - The JWT token

**Example:**
```soli
token = JWT.sign(
  { "sub": "user123", "role": "admin" },
  getenv("JWT_SECRET"),
  { "expires_in": 3600 }
)

# An OIDC id_token, signed with a rotatable key
id_token = JWT.sign(
  { "sub": user["_key"], "email": user["email"] },
  "",
  {
    "algorithm": "RS256",
    "key": getenv("SOLI_OIDC_PRIVATE_KEY"),
    "kid": active_kid,
    "iss": "https://op.example",
    "aud": client["client_id"],
    "expires_in": 600
  }
)
```

### JWT.verify(token, secret, options?)

Deprecated alias of `JWT.verify`. Verifies and decodes a JWT token. **The verifier — not the token — chooses which algorithm is acceptable**, closing the classic JWT algorithm-confusion attack where an attacker who knew the verifier's RSA public key could sign an HS256 token using the public key bytes as an HMAC secret.

**Parameters:**
- `token` (String) - The JWT token
- `secret` (String) - Secret key used for signing. Same 32-byte minimum for HMAC algorithms. Asymmetric algorithms (RS256, ES256, EdDSA) use PEM keys via the `key` option, or a published key set via `jwks`.
- `options` (Hash, optional) - Verification options
  - `algorithm` (String) - Pin verification to a specific algorithm (`HS256`, `HS384`, `HS512`, `RS256`, `ES256`, `EdDSA`). The token's header `alg` must match exactly or the call rejects with `"token algorithm ... does not match expected"`.
  - `key` (String) - PEM-encoded public key for RS256/ES256/EdDSA algorithms. When `key` is provided without an explicit `algorithm`, the allowed set is `RS256` / `ES256` / `EdDSA` only — HMAC tokens are rejected (the algorithm-confusion attack vector).
  - `jwks` (Hash or Array) - A JWK Set, as an identity provider publishes it (`{"keys": [...]}`, e.g. `https://appleid.apple.com/auth/keys` or `https://www.googleapis.com/oauth2/v3/certs`), or the bare array of keys. The token's `kid` header picks the key; a token without `kid` is accepted only when the set holds a single key. Keys are RSA (`RS256`), EC P-256 (`ES256`) or OKP Ed25519 (`EdDSA`): the key type must fit the token's algorithm, a key whose `use` is not `sig` or whose `alg` names another algorithm is refused, and a symmetric `oct` key is never used. Like `key`, it limits the allowed set to RS256/ES256/EdDSA, and naming an HMAC `algorithm` with it raises. An unknown `kid` (a rotated key: fetch the set again) or an unusable key is a verification failure, returned as `{error: true}`; a malformed set, an empty one, or `jwks` together with `key` raises.
  - `audience` (String or Array) - Expected `aud`. When set, `aud` becomes a **required** claim, so a token without one cannot slip through a check you believed was enforced.
  - `issuer` (String or Array) - Expected `iss`, likewise required once set.
  - `subject` (String) - Expected `sub`, likewise required once set.
  - `authorized_party` (String) - Your client id, checked against `azp` (OpenID Connect): when the token carries `azp` it must equal this, and a token naming several audiences must carry it. It does not replace `audience`: a token with no `azp` and a single `aud` naming another client passes `authorized_party` alone, so pass both.
  - `leeway` (Int, 0 to 31,536,000) - Clock-skew tolerance in seconds (default 60). It also bounds how far in the future `iat` may be: a token issued later than now + leeway fails with `InvalidIssuedAt`. More than a year (31,536,000) raises: unbounded, a leeway of 10^9 accepted tokens expired decades ago.

Any other option name raises, and so does a value of the wrong type — `{"aud": …}` or `{"iss": …}` (JWT.sign's names) used to be skipped, verifying the token with no audience or issuer check at all; the error now names the option you meant.

When neither `algorithm` nor `key` is provided, the 2-arg form accepts only HMAC algorithms (`HS256`/`HS384`/`HS512`), matching the back-compat default. A `secret` that is key material — a PEM, an OpenSSH key, or the bare base64 body of a public key or certificate with its armour stripped — raises in that form: anyone holding a public key could forge an HMAC token with it. That check is a heuristic, not a guarantee: key material in another encoding (URL-safe base64, hex DER, a JWK) is not recognized, so pass `algorithm` or `key` whenever the token is not an HMAC one.

> **Audience is opt-in.** `aud` is only checked when you pass `audience`; a token carrying an audience you never asked about verifies normally. Audience is caller-supplied policy, exactly like `iss`. If you issue tokens for more than one client, pass `audience` — otherwise a token minted for client A is accepted by client B.
>
> Passing **several** expected audiences accepts a token whose `aud` names *any one* of them.

**Returns:** Hash - Decoded payload, or `{ "error": true, "message": String }` on failure

**Example:**
```soli
# 2-arg form: HMAC only.
result = JWT.verify(token, getenv("JWT_SECRET"))
if has_key(result, "error")
  println("Invalid token: " + result["message"])
else
  println("User: " + result["sub"])
end

# Asymmetric verification: pin the algorithm explicitly.
result = JWT.verify(token, "", { "algorithm": "RS256", "key": rsa_public_pem })

# Verifying an OIDC id_token: check who issued it and who it was meant for.
claims = JWT.verify(id_token, "", {
  "algorithm": "RS256",
  "key": provider_public_pem,
  "issuer": "https://op.example",
  "audience": getenv("OIDC_CLIENT_ID")
})

# A Sign in with Apple identity token sent by a mobile app: the key comes
# from Apple's published set, chosen by the token's kid.
apple_keys = HTTP.get_json("https://appleid.apple.com/auth/keys")
claims = JWT.verify(identity_token, "", {
  "algorithm": "RS256",
  "jwks": apple_keys,
  "issuer": "https://appleid.apple.com",
  "audience": getenv("APPLE_BUNDLE_ID")
})
```

### JWT.decode_unsafe(token)

Decode a JWT **without** verifying its signature or expiration. The result is wrapped as `{unverified: true, claims: {...}}` so it cannot be confused with a verified `JWT.verify` result. **Never trust these claims for authentication** — use `JWT.verify(token, secret)` for that.

The previous `jwt_decode(token)` returned the same shape as `JWT.verify`, which made `claims["sub"]` a silent auth bypass. It has been removed (SEC-029); calling it now raises a migration error pointing at this function.

**Parameters:**
- `token` (String) - The JWT token

**Returns:** Hash — `{unverified: true, claims: {...}}` on success, `{error: true, message: ...}` on a malformed token.

**Example:**
```soli
let result = JWT.decode_unsafe(token)
println(result["claims"]["sub"])  # Inspection only — DO NOT use for auth
```

---

## PASETO Functions

PASETO v4 tokens, as an alternative to JWT that removes the choices JWT gets wrong.
There is no `alg` header to confuse, no `none` algorithm, and no way to hand a
verifier the wrong key type: a v4 token is either **local** (encrypted, symmetric)
or **public** (signed, asymmetric), and the key tells you which.

The `Paseto` class is on by default (Cargo feature `paseto`). Slim builds can omit
it — see [Configuration → Slim binary](configuration.md#slim-binary-cargo-features).

Keys and tokens are **PASERK** strings, so they are self-describing:
`k4.local.…` (symmetric), `k4.secret.…` / `k4.public.…` (key pair),
`k4.lid.…` / `k4.pid.…` (key identifiers).

Every function **raises** on failure rather than returning an error hash — a
tampered token, a wrong key or an expired token is an exception, so it cannot be
mistaken for a valid result. Use postfix `rescue` for the "or nil" shape.

### Paseto.generate_local_key() / Paseto.generate_key_pair()

```soli
let key  = Paseto.generate_local_key()   # "k4.local.…"  — encrypt/decrypt
let pair = Paseto.generate_key_pair()    # {"secret": "k4.secret.…", "public": "k4.public.…"}
```

### Paseto.public_key(secret) / Paseto.key_id(key)

`public_key` derives the verifying half from a secret, so a deployment can store
only the secret. `key_id` returns a PASERK id (`k4.lid.…` / `k4.pid.…`) safe to
log or put in a token footer.

```soli
Paseto.public_key(pair["secret"]) == pair["public"]   # true
Paseto.key_id(key).starts_with("k4.lid.")             # true
```

### Paseto.encrypt(claims, key, options?) / Paseto.decrypt(token, key, options?)

Symmetric — the holder of the key can both mint and read. `decrypt` returns the
claims hash and raises if the token was tampered with, signed with another key, or
has expired.

```soli
let token  = Paseto.encrypt({ "user_id": 42, "role": "admin" }, key, { "expires_in": 900 })
let claims = Paseto.decrypt(token, key)
print(claims["user_id"])
```

### Paseto.sign(claims, secret, options?) / Paseto.verify(token, public, options?)

Asymmetric — the secret mints, the public key only verifies. Use this when the
verifier should not be able to issue tokens.

```soli
let token  = Paseto.sign({ "sub": "bob" }, pair["secret"], { "expires_in": 600 })
let claims = Paseto.verify(token, pair["public"])
```

### Paseto.decode_unsafe(token)

Inspect a token **without** verifying it. The claims are nested under `claims` and
the result carries `unverified: true`, so `peek["sub"]` is `nil` rather than a
trusted-looking value — the same shape (and the same reasoning) as
`JWT.decode_unsafe`.

```soli
let peek = Paseto.decode_unsafe(token)
peek["unverified"]   # true
peek["purpose"]      # "local" or "public"
peek["version"]      # "v4"
peek["claims"]["sub"]
peek["footer"]       # the footer hash, if the token carries one
```

**Never authenticate on these claims** — use `decrypt` or `verify`.

### Options

Passed as the optional third argument.

| Option | Side | Meaning |
|---|---|---|
| `expires_in` | mint | seconds until expiry |
| `exp`, `nbf`, `iat` | mint | explicit timestamps |
| `iss`, `sub`, `aud`, `jti` | mint | registered claims |
| `non_expiring` | mint | mint a token with no `exp` (opt-in; expiry is the default) |
| `footer` | both | unencrypted but authenticated data, e.g. `{ "kid": … }` |
| `implicit` | both | implicit assertion — must match on the reading side |
| `issuer`, `subject`, `audience`, `jti` | read | required claim values; a mismatch raises |
| `allow_non_expiring` | read | accept a token with no `exp` |
| `skip_valid_at` | read | skip the time-based checks |

A footer is authenticated, not secret: it is readable by anyone holding the token,
which is exactly why a key id belongs there.

---

## WebAuthn Functions (Passkeys)

The `WebAuthn` class is the server half of passkeys: it builds the options a
browser hands to `navigator.credentials.create()` / `.get()`, and verifies what
the browser sends back (WebAuthn Level 3, §7.1 registration and §7.2
authentication). Full guide: [WebAuthn](/docs/builtins/webauthn); the
generated sign-in flow is `soli generate auth --passkeys`
([Authentication → Passkeys](/docs/security/authentication#passkeys)).

The class is **stateless**. Keeping the challenge between the two requests
(single use, short TTL, in the session) and storing the credential are the
app's job — the generator writes both.

```soli
# 1. Options: send `options` to the browser, keep `challenge` in the session
result = WebAuthn.registration_options({
  "rp_id": "example.com",
  "rp_name": "Example",
  "user_id": user._key,
  "user_name": user.email
})
Session.set("webauthn_challenge", result["challenge"])
render_json(result["options"])

# 2. Verify what navigator.credentials.create() returned (its toJSON())
challenge = Session.get("webauthn_challenge")
Session.delete("webauthn_challenge")
record = WebAuthn.verify_registration(req["json"], {
  "challenge": challenge,
  "origins": ["https://example.com"],
  "rp_id": "example.com"
})
# store record["credential_id"], record["public_key"], record["sign_count"]
```

Every failed check **raises** — `WebAuthn.verify_registration(): origin
mismatch (expected https://example.com, got https://evil.example)` — so a
forgotten check cannot turn a rejection into a login. `rescue nil` keeps it to
one line.

### WebAuthn.registration_options(opts)

Returns `{"options": Hash, "challenge": String}`: `options` is
`PublicKeyCredentialCreationOptionsJSON` (what
`PublicKeyCredential.parseCreationOptionsFromJSON` takes), `challenge` is 32
random bytes, base64url.

| Option | Default | Meaning |
|---|---|---|
| `rp_id` | required | the domain passkeys are scoped to (`example.com` also covers `app.example.com`) |
| `rp_name` | `rp_id` | shown by the browser |
| `user_id` | required | a String of at most 64 bytes, sent as the user handle — use the user's key, never an email |
| `user_name` | required | the account name the browser shows |
| `display_name` | `user_name` | |
| `exclude_credentials` | `[]` | credential ids (or `{id, transports}` hashes) already registered, so one authenticator is not added twice |
| `user_verification` | `"preferred"` | `required`, `preferred` or `discouraged` |
| `resident_key` | `"required"` | discoverable credentials: what makes username-less sign-in work |
| `authenticator_attachment` | none | `platform` or `cross-platform` |
| `algorithms` | `[-7, -8, -257]` | COSE ids, in order of preference: ES256, EdDSA (Ed25519) and RS256 are supported |
| `timeout` | `300000` | milliseconds |

`attestation` is always `"none"`.

### WebAuthn.verify_registration(credential, expected)

`credential` is the browser's `PublicKeyCredential.toJSON()`. `expected` takes
`challenge`, `origins` (a String or an Array, exact match — scheme, host and
port), `rp_id`, and optionally `require_user_verification` (default `false`)
and `algorithms`. Returns the record to store:

| Key | |
|---|---|
| `credential_id` | base64url — look the passkey up by it at sign-in |
| `public_key` | the COSE key, base64url — what verifies future signatures |
| `algorithm` | `-7`, `-8` or `-257` |
| `sign_count` | the authenticator's counter (0 for synced passkeys) |
| `transports` | from the browser, e.g. `["internal", "hybrid"]` |
| `aaguid` | the authenticator model, as a UUID (all zeros for most passkeys) |
| `user_verified`, `backup_eligible`, `backed_up` | the UV, BE and BS flags |
| `attestation_format` | the format the authenticator sent (`"none"`, `"packed"`…) |
| `attestation_type` | `"none"`, `"self"` (a packed statement signed by the credential key, checked) or `"unverified"` (a certificate chain or another format: reported, not trusted) |

### WebAuthn.authentication_options(opts)

Returns `{"options", "challenge"}` for `navigator.credentials.get()`. Takes
`rp_id` (required), `allow_credentials` (default `[]`: the browser offers every
passkey it holds for the site, which is what conditional UI needs),
`user_verification` and `timeout`.

### WebAuthn.verify_authentication(credential, expected)

`expected` is the same as for registration plus the stored passkey:
`public_key` (required), `sign_count` (default 0) and optionally
`credential_id`, which must then match the response, and `user_handle` (the
`user_id` given at registration), which must match the one the authenticator
names. A security key that stores no user names none: the result's
`user_handle` is then `nil` and the stored `public_key` alone says whose it is.
Verifies the signature over `authenticatorData || SHA-256(clientDataJSON)` and
returns:

| Key | |
|---|---|
| `credential_id` | which passkey answered |
| `user_handle` | the `user_id` given at registration, or `nil` |
| `sign_count` | store it back |
| `counter_regressed` | `true` when the counter did not move forward (both 0 is fine): possibly a cloned authenticator — the app decides |
| `user_verified`, `backup_eligible`, `backed_up` | flags |

### What is checked

Type `public-key`, `id` == `rawId`; clientData `type`, `challenge` (constant
time) and `origin` (exact); `crossOrigin` is refused; `rpIdHash`; the user
presence flag; user verification when required; backup state only with backup
eligibility; on registration, attested credential data whose id matches, a
valid COSE key (P-256 on the curve, RSA ≥ 2048 bits, Ed25519 not of small
order) of an allowed algorithm, an empty statement for `"none"` and a valid
self-attestation signature for `"packed"` without `x5c`; on authentication, the signature. CBOR is
decoded strictly: definite lengths, no duplicate keys, no trailing bytes.

**Attestation is never trusted against a vendor root.** The options ask for
`"none"`. A `"packed"` self-attestation (no certificate chain) is checked — its
signature must come from the credential key, with the same algorithm — and
reported as `attestation_type: "self"`; a certificate chain or any other format
is reported as `"unverified"` without its statement being checked. That is the
right ceiling for consumer passkeys — synced passkeys carry no attestation —
but not for a policy that admits only certain authenticator models. EdDSA
signatures are verified per RFC 8032 (a non-canonical `S` is refused).

---

## VAPID / Web Push Functions

Soli has native Web Push support — see [VAPID / Web Push Functions](/docs/builtins/vapid) for the full
reference.

### vapid_generate_keys()

Generates a fresh P-256 application server key pair. Returns
`{"public_key": String, "private_key": String}` (both base64url, no padding). Run once at setup time and
store the result in `.env`.

### vapid_sign(private_key, audience, subject, expiry_seconds?)

Signs an ES256 VAPID JWT for the `Authorization: vapid t=<jwt>, k=<public_key>` header. `audience` must
be the `scheme://host[:port]` origin of the push endpoint. Defaults to a 12 h expiry; RFC 8292 caps at
24 h.

### vapid_encrypt(payload, subscription, public_key, private_key)

Encrypts a push payload per RFC 8291 (`aes128gcm`). Returns
`{"ciphertext", "salt", "server_public_key"}`. A fresh ephemeral P-256 keypair is generated internally —
the VAPID identity keys are never reused for ECDH. The trailing `public_key` / `private_key` arguments
mirror `vapid_send`'s signature but are not consumed by encryption.

### vapid_send(subscription, payload, private_key, public_key, subject, options?)

End-to-end Web Push delivery: signs the JWT, encrypts the payload, and POSTs it to
`subscription["endpoint"]`. Options: `ttl` (Int, default 60), `urgency` (String), `topic` (String),
`expiry_seconds` (Int). Returns `{"status": Int, "body": String}` — 201 on success, 404/410 means the
subscription is dead and should be deleted from your store.

**Example:**

```soli
let result = vapid_send(
  subscription,
  json_stringify({ "title": "Hi", "body": "From Alice" }),
  getenv("VAPID_PRIVATE_KEY"),
  getenv("VAPID_PUBLIC_KEY"),
  "mailto:ops@example.com"
)
```

---

## Regex Class

The `Regex` class provides static methods for regular expression operations.

### Regex.matches(pattern, string)

Tests if a string matches a regex pattern.

**Parameters:**
- `pattern` (String) - Regular expression pattern
- `string` (String) - String to test

**Returns:** Bool

**Example:**
```soli
Regex.matches("^[a-z]+$", "hello")  # true
Regex.matches("^[0-9]+$", "hello")  # false
```

### Regex.find(pattern, string)

Finds the first match of a pattern in a string. `find`, `find_all` and `capture` report UTF-8 byte offsets with an exclusive end. In `"éX"`, X starts at byte 2 and character 1.

**Parameters:**
- `pattern` (String) - Regular expression pattern
- `string` (String) - String to search

**Returns:** Hash|null - `{ "match": String, "start": Int, "end": Int }` or null

**Example:**
```soli
result = Regex.find("[0-9]+", "abc123def")
println(result["match"])  # "123"
println(result["start"])  # 3
```

### Regex.find_all(pattern, string)

Finds all matches of a pattern in a string.

**Parameters:**
- `pattern` (String) - Regular expression pattern
- `string` (String) - String to search

**Returns:** Array - Array of match hashes

**Example:**
```soli
matches = Regex.find_all("[0-9]+", "a1b2c3")
# [{"match": "1", ...}, {"match": "2", ...}, {"match": "3", ...}]
```

### Regex.replace(pattern, string, replacement)

Replaces the first match of a pattern.

**Parameters:**
- `pattern` (String) - Regular expression pattern
- `string` (String) - String to modify
- `replacement` (String) - Replacement text

**Returns:** String

**Example:**
```soli
Regex.replace("[0-9]+", "a1b2c3", "X")  # "aXb2c3"
```

Raises when the result would pass `SOLI_MAX_STRING_ALLOC_BYTES`, 64 MiB by default. See [Hardening](/docs/getting-started/configuration#hardening).

### Regex.replace_all(pattern, string, replacement)

Replaces all matches of a pattern.

**Parameters:**
- `pattern` (String) - Regular expression pattern
- `string` (String) - String to modify
- `replacement` (String) - Replacement text

**Returns:** String

**Example:**
```soli
Regex.replace_all("[0-9]+", "a1b2c3", "X")  # "aXbXcX"
```

Raises when the result would pass `SOLI_MAX_STRING_ALLOC_BYTES`, 64 MiB by default. See [Hardening](/docs/getting-started/configuration#hardening).

### Regex.split(pattern, string)

Splits a string by a regex pattern.

**Parameters:**
- `pattern` (String) - Regular expression pattern
- `string` (String) - String to split

**Returns:** Array - Array of substrings

**Example:**
```soli
Regex.split("[,;]", "a,b;c,d")  # ["a", "b", "c", "d"]
```

### Regex.capture(pattern, string)

Finds the first match with named capture groups. The names `match`, `start` and `end` are reserved for the result metadata. Using any of them as a group name raises.

**Parameters:**
- `pattern` (String) - Regular expression with named groups `(?P<name>...)`
- `string` (String) - String to search

**Returns:** Hash|null - Match info plus named captures

**Example:**
```soli
result = Regex.capture(
  "(?P<year>[0-9]{4})-(?P<month>[0-9]{2})",
  "Date: 2024-01-15"
)
println(result["year"])   # "2024"
println(result["month"])  # "01"
```

### Regex.escape(string)

Escapes special regex characters in a string.

**Parameters:**
- `string` (String) - String to escape

**Returns:** String

**Example:**
```soli
Regex.escape("hello.world")  # "hello\\.world"
```

---

## JSON Class

The `JSON` class provides static methods for parsing and serializing JSON data.

### JSON.parse(string)

Parses a JSON string into a Soli value (Hash, Array, String, Int, Float, Bool, or null).

**Parameters:**
- `string` (String) - A valid JSON string

**Returns:** Any - The parsed value

**Example:**
```soli
data = JSON.parse('{"name": "Alice", "age": 30}')
println(data["name"])  # "Alice"

numbers = JSON.parse('[1, 2, 3, 4, 5]')
println(numbers[0])  # 1
```

### JSON.stringify(value)

Serializes a Soli value to a JSON string.

**Parameters:**
- `value` (Any) - A JSON-compatible value (Hash, Array, String, Int, Float, Bool, null)

**Returns:** String - The JSON string representation

**Example:**
```soli
json = JSON.stringify({ "name": "Alice", "scores": [95, 87] })
println(json)  # {"name":"Alice","scores":[95,87]}

arr = JSON.stringify([1, 2, 3])
println(arr)  # [1,2,3]
```

A Hash is written in insertion order. A class instance or model record is written
with its sensitive and `_`-internal fields left out (see
[Controllers](controllers.md), "instance serialisation") and the rest **sorted by
name**, so the same data always gives the same bytes.

### JSON.parse_jsonp(string)

Unwraps a JSONP string — `callback({...});`, `callback([...])`, optionally with a
leading `/**/` guard — and parses the inner JSON into a Soli value. The padding
between the first `(` and last `)` is stripped, so parentheses inside JSON string
values are preserved.

**Parameters:**
- `string` (String) - A JSONP response body

**Returns:** Any - The parsed value. Raises if the string is not a valid
`callback(...)` wrapper or the inner JSON is malformed.

**Example:**
```soli
data = JSON.parse_jsonp('/**/cb({"name": "Alice", "age": 30});')
println(data["name"])  # "Alice"

# Pair it with a raw fetch when you don't want HTTP.get_jsonp:
body = HTTP.get("https://api.example.com/feed?callback=cb")
feed = JSON.parse_jsonp(body)
```

---

## Markdown Class

The `Markdown` class converts Markdown text to HTML. It supports standard Markdown syntax plus tables, strikethrough, and task lists.

### Markdown.to_html(markdown)

Converts a Markdown string to HTML. Use this for trusted Markdown authored by your application or developers. It preserves raw HTML allowed by Markdown.

**Parameters:**
- `markdown` (String) - Markdown source text

**Returns:** String - The rendered HTML

**Example:**
```soli
html = Markdown.to_html("# Hello World")
println(html)  # <h1>Hello World</h1>
```

### Markdown.to_safe_html(markdown)

Converts a Markdown string to HTML for user-generated content. Raw HTML is escaped, and unsafe link or image URLs such as `javascript:` are neutralized.

**Parameters:**
- `markdown` (String) - Markdown source text

**Returns:** String - The rendered safe HTML

**Example:**
```soli
html = Markdown.to_safe_html(user.bio)
```

### Markdown.to_text(markdown)

Renders Markdown as **plain text** — the face of a message for a reader that
does not draw. Headings keep their words, list items keep a marker (`- ` / `1. `,
indented two spaces per level), a link becomes `text <url>`, an image becomes
`[alt: url]`, a quote keeps its `> `, a fenced block keeps its lines verbatim, a
table's cells are joined by ` | `, and a rule becomes `---`. Emphasis loses its
markers. At most one blank line anywhere, and none at either end.

Stripping tags off `to_html` output is not the same thing: it loses a list's
bullets and every link's address, leaving the words of a link and no way to
reach it.

**Parameters:**
- `markdown` (String) - Markdown source text

**Returns:** String - The plain-text rendering

**Example:**
```soli
Markdown.to_text("# Le point\n\n- un [lien](https://example.com)")
# "Le point\n\n- un lien <https://example.com>"
```

This is what a `text/plain` part is built from when the message was written in
Markdown — see [Mailer](mailer.md#three-faces-of-one-message).

**Supported syntax:**

```soli
# Headings
Markdown.to_html("# H1\n## H2\n### H3")

# Bold and italic
Markdown.to_html("**bold** and *italic*")

# Links
Markdown.to_html("[Soli](https://example.com)")

# Lists
Markdown.to_html("- item 1\n- item 2\n- item 3")

# Code blocks
Markdown.to_html("```\nlet x = 1\n```")

# Tables
Markdown.to_html("| Name | Age |\n|------|-----|\n| Alice | 30 |")

# Strikethrough
Markdown.to_html("~~removed~~")

# Blockquotes
Markdown.to_html("> This is a quote")
```

**Use with dynamic content:**

```soli
# From a database field
post = Post.find(1)
html = Markdown.to_safe_html(post.body)

# With string interpolation
title = "My Post"
html = Markdown.to_html("# #{title}\n\nSome content here.")
```

---

## XML

`Xml.parse`, `Xml.parse_file`, `Xml.document` / `Xml.element` / `Xml.build`,
`Xml.each` / `Xml.reader` and the `XmlNode` / `XmlDocument` / `XmlReader`
classes parse, query, build, change and stream XML. The full reference is
[XML](xml.md) (on the site: `/docs/builtins/xml`).

```soli
doc = Xml.parse("<rss><channel><item id=\"1\"><title>First</title></item></channel></rss>")
doc.find("channel/item/title").text      # => "First"
doc.find_all("//item/@id")               # => ["1"]
feed = Xml.build("rss", version: "2.0") do |rss|
  rss.add("channel") do |channel|
    channel.add("title", "News & views")
  end
end
feed.to_xml   # => "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<rss version=\"2.0\"><channel><title>News &amp; views</title></channel></rss>"
```

---

## SOAP Class

The `SOAP` class provides methods for making SOAP (Simple Object Access Protocol) calls and working with XML data.

> **Security — XML hardening.** `SOAP.call` and `SOAP.parse` read XML with the same parser as [`Xml.parse`](xml.md). It rejects DOCTYPE declarations outright (XXE / billion-laughs vector), caps element-nesting depth at 64, caps the text directly inside one element at 1 MiB (text before the root included), caps names at 4096 bytes and namespace declarations at 4096 on one element and 4096 in scope, and refuses binding the reserved `xml` and `xmlns` prefixes (or binding a prefix to their namespace URIs). Legitimate SOAP responses are well below these limits; payloads that hit any cap return a parser error rather than risk runaway memory.
>
> For anything beyond a Hash of the reply — attributes, XPath, namespaces — parse the body with `Xml.parse(result["body"])`: see [XML](xml.md).

### SOAP.call(url, action, envelope, headers?)

Makes a SOAP request by performing an HTTP POST with the SOAP envelope.

**Parameters:**
- `url` (String) - The SOAP service endpoint URL
- `action` (String) - The SOAP action/method name
- `envelope` (String) - The complete SOAP envelope XML
- `headers` (Hash, optional) - Additional HTTP headers

**Returns:** Hash - Response with:
- `status` (Int) - HTTP status code
- `body` (String) - Raw XML response
- `parsed` (Hash) - Parsed XML as nested Hash structures

**Example:**
```soli
envelope = SOAP.wrap("<GetWeather><City>London</City></GetWeather>")
result = await(SOAP.call("https://weather.example.com/service", "GetWeather", envelope))

if result["status"] == 200
  temp = result["parsed"]["soap:Envelope"]["soap:Body"]["GetWeatherResponse"]["Temperature"]
  println("Temperature: " + temp)
end
```

### SOAP.wrap(body, namespace?, options?)

Wraps an XML body in a complete SOAP envelope with the standard SOAP 1.1 namespace.

**Parameters:**
- `body` (String) - The XML body content
- `namespace` (String, optional) - SOAP envelope namespace (default: SOAP 1.1)
- `options` (Hash, optional) - Wrapping options:
  - `escape` (Bool) - When `true`, XML-escapes the body before wrapping. Use this when `body` is **untrusted text** (user input, third-party data) that must appear as PCDATA, not as XML. Defaults to `false` so already-built XML fragments pass through verbatim.

**Returns:** String - Complete SOAP envelope XML

**Example:**
```soli
# Trusted XML fragment — pass through verbatim
body = "<GetWeather xmlns=\"http://example.com/weather\"><City>London</City></GetWeather>"
envelope = SOAP.wrap(body)

# Untrusted text — escape so "<" / "&" cannot break out
envelope = SOAP.wrap(user_supplied, null, { "escape": true })
```

> **Pick `escape: true` whenever `body` contains user input.** Without it, an attacker who controls `body` can inject arbitrary XML into the envelope.

### SOAP.parse(xml)

Parses an XML string into a nested Hash structure for easy access.

**Parameters:**
- `xml` (String) - XML string to parse

**Returns:** Hash - keyed by the root element's name. Inside it:

- an element holding only text is that text, as a String (numbers stay strings: `"1.90"`);
- an element with children is a Hash of its children;
- an element with both text and children keeps the text under `"_text"`;
- an empty element is `nil`;
- a repeated element becomes an Array, in document order;
- attributes are dropped, and namespace prefixes stay in the keys (`"soap:Body"`).

How text is read:

- entities are decoded and the whitespace around them is kept: `<a>Tom &amp; Jerry</a>` gives `"Tom & Jerry"`; an unknown entity (`&nbsp;`) is dropped;
- CDATA is text: `<a><![CDATA[<b>raw</b>]]></a>` gives `"<b>raw</b>"`;
- CRLF and a lone CR become LF;
- text on both sides of a child element is joined, then trimmed, into `"_text"`: `<r>one <b>1</b> two</r>` gives `{"r": {"_text": "one  two", "b": "1"}}`. Text around a self-closing child, a comment or a processing instruction is trimmed piece by piece: `<r>a <c/> b</r>` gives `{"r": {"c": nil, "_text": "ab"}}`;
- a self-closing element is `nil`, also as the root (`<a/>` gives `{"a": nil}`) and inside a repeat (`<r><x>1</x><x/></r>` gives `{"r": {"x": ["1", nil]}}`);
- text before the root, and anything after the first root element, is ignored; empty input or plain text gives `nil`.

Errors raise `XML parsing error: …`. Truncated input is an error: `SOAP.parse("<r><a>1</a>")` raises `XML parsing error: <r> is not closed at the end of the input`, and `SOAP.call` gives `parsed: nil` for a truncated reply.

> **Changed in this release.** `SOAP.parse` and `SOAP.call` moved to the parser behind `Xml.parse`. Six bugs are fixed — whitespace around entities was lost (`"Tom&Jerry"`), CDATA was dropped, a self-closing repeat was lost from its Array, a self-closing root gave `nil`, only the last piece of text beside child elements was kept, and truncated XML returned a partial Hash — and CRLF is now normalised. Newly refused: binding the reserved `xml`/`xmlns` prefixes or their namespace URIs, more than 4096 namespace declarations on one element or in scope, and names over 4096 bytes. Everything else returns what it returned before; some error messages for input that was already refused are worded differently.

**Example:**
```soli
xml = "<?xml version=\"1.0\"?><root><item>value</item><item>two</item><empty/></root>"
parsed = SOAP.parse(xml)
# { "root" => { "item" => ["value", "two"], "empty" => nil } }

SOAP.parse("<a><b>t<c>u</c></b></a>")
# { "a" => { "b" => { "_text" => "t", "c" => "u" } } }
```

### SOAP.xml_escape(text)

Escapes special XML characters for safe inclusion in XML documents.

**Parameters:**
- `text` (String) - The text to escape

**Returns:** String - XML-escaped text (&lt;, &gt;, &amp;, &quot;, &apos;)

**Example:**
```soli
escaped = SOAP.xml_escape("<script>alert('xss')</script>")
# Returns: "&lt;script&gt;alert(&apos;xss&apos;)&lt;/script&gt;"
```

### Complete SOAP Example

```soli
# Build the SOAP request body
body = "<GetWeather xmlns=\"http://example.com/weather\"><City>London</City></GetWeather>"
envelope = SOAP.wrap(body)

# Make the SOAP call
result = await(SOAP.call(
  "https://weather.example.com/service",
  "http://example.com/weather/GetWeather",
  envelope,
  { "Authorization": "Bearer token123" }
))

# Handle the response
if result["status"] == 200
  response = result["parsed"]["soap:Envelope"]["soap:Body"]["GetWeatherResponse"]
  temp = response["Temperature"]
  condition = response["Condition"]
  
  println("Temperature: " + temp)
  println("Condition: " + condition)
else
  println("Error: " + result["body"])
end
```

---

## Environment Functions

### getenv(name)

Gets an environment variable.

**Parameters:**
- `name` (String) - Variable name

**Returns:** String|null - Variable value or null if not set

**Example:**
```soli
path = getenv("PATH")
debug = getenv("DEBUG")
```

### hasenv(name)

Checks if an environment variable exists.

**Parameters:**
- `name` (String) - Variable name

**Returns:** Bool

**Example:**
```soli
if hasenv("DATABASE_URL")
  url = getenv("DATABASE_URL")
end
```

> `.env` and `.env.{APP_ENV}` in the application directory are auto-loaded once at server startup — no Soli-level call is needed.

---

## DateTime Class

The `DateTime` class provides a convenient way to work with dates and times. Create instances using static methods, then use instance methods to extract components or perform arithmetic.

### Static Methods

#### DateTime.now()

Gets the current instant, read in the server's local zone (`$TZ`, else the
system zone). The only constructor that reads local time — use
`DateTime.utc` for a value that reads the same on every host.

**Returns:** DateTime - A DateTime instance

**Example:**
```soli
now = DateTime.now()
println(now.to_iso())  # "2024-01-15T10:30:00+01:00" on a Paris host
```

#### DateTime.utc()

Gets the current UTC date and time.

**Returns:** DateTime - A DateTime instance

**Example:**
```soli
utc = DateTime.utc()
println(utc.to_iso())  # "2024-01-15T15:30:00+00:00"
```

#### DateTime.parse(string)

Parses a datetime string in ISO 8601 or RFC format.

**Parameters:**
- `string` (String) - Date string to parse

Supported formats:
- RFC 3339: `"2024-01-15T10:30:00Z"`, `"2024-01-15T10:30:00+02:00"`, `"…-05:00"`
- RFC 2822: `"Mon, 15 Jan 2024 10:30:00 +0000"`
- ISO datetime: `"2024-01-15T10:30:00"` or `"2024-01-15 10:30:00"` (fractional seconds allowed)
- ISO date only: `"2024-01-15"`

A string that carries an offset keeps it: the value reads in that offset.
A string without one is read as **UTC** — never as the server's zone, so the
same text is the same instant, and the same date, on every host.

**Returns:** DateTime - A DateTime instance

**Example:**
```soli
dt = DateTime.parse("2024-01-15T10:30:00+02:00")
dt.hour                        # 10
dt.to_iso                      # "2024-01-15T10:30:00+02:00"
dt.utc.hour                    # 8
DateTime.parse("2024-01-15").format("%Y-%m-%d")   # "2024-01-15", whatever $TZ is
```

#### DateTime.epoch()

Creates a DateTime at Unix epoch (1970-01-01 00:00:00 UTC), reading in UTC.

**Returns:** DateTime - A DateTime instance

**Example:**
```soli
epoch = DateTime.epoch()
println(epoch.year())  # 1970
```

#### DateTime.from_unix(timestamp)

Creates a DateTime from a Unix timestamp (seconds since epoch), reading in UTC.

**Parameters:**
- `timestamp` (Int or Float) - Unix timestamp in seconds. Fractional seconds are truncated toward zero.

**Returns:** DateTime - A DateTime instance

**Example:**
```soli
dt = DateTime.from_unix(1704067200)
println(dt.to_iso())  # "2024-01-01T00:00:00+00:00"
dt.format("%H:%M")    # "00:00" — on any host
```

#### DateTime.microtime()

Gets the current Unix timestamp in microseconds as a Float.

**Returns:** Float - Microseconds since epoch

**Example:**
```soli
mt = DateTime.microtime()
println(mt)  # 1712832000000000.0
```

### Instance Methods - Components

Every DateTime carries its **own zone**, and all component accessors (`year`,
`month`, `day`, `hour`, `minute`, `second`, `millisecond`, `weekday`), `format`,
`to_iso`, `to_string` and the `beginning_of_*` / `end_of_*` boundaries read in
it — they cannot disagree about which hour or day an instant falls on:

| Made by | Reads in |
|---------|----------|
| `DateTime.utc`, `from_unix`, `epoch`, `parse` of text without an offset | UTC |
| `parse` of text with an offset (`Z`, `+02:00`, `-0500`) | that offset |
| `DateTime.now`, `.local` | the server's local zone (`$TZ` / system zone) |
| `.utc` | UTC |

Arithmetic (`add_days`, `add_hours`, …) keeps the zone. `to_unix` and JSON
always describe the instant (JSON is the UTC form, `dt.utc.to_iso`), and
equality and ordering compare by instant only, so `t == t.utc()` is always true
for the same moment.

Up to 2.32.0, `to_iso` always printed UTC while the components read the server's
zone: on a Paris host `DateTime.from_unix(0)` was `…T00:00:00+00:00` yet
`format("%H:%M")` said `01:00`, and `DateTime.parse("2026-03-02")` formatted as
the 1st in New York.

#### .year()

Gets the year component in the value's zone (e.g., 2024).

**Returns:** Int

#### .month()

Gets the month component (1-12) in the value's zone.

**Returns:** Int - 1 = January, 12 = December

#### .day()

Gets the day of month (1-31) in the value's zone.

**Returns:** Int

#### .hour()

Gets the hour component (0-23) in the value's zone.

**Returns:** Int

#### .minute()

Gets the minute component (0-59) in the value's zone.

**Returns:** Int

#### .second()

Gets the second component (0-59) in the value's zone.

**Returns:** Int

#### .utc() / .local()

Return a DateTime for the **same instant** that reads in UTC or in the
server's local zone. Chainable with any component accessor:

```soli
t = DateTime.parse("2026-01-01T23:30:00Z")
t.hour()          # 23  (the zone it was written in)
t.utc().hour()    # 23  (UTC)
t.local().hour()  # local wall hour (e.g. 0 in Europe/Paris in winter)
t.local().to_iso  # "2026-01-02T00:30:00+01:00" — agrees with hour
```

Static `DateTime.utc()` still means “now, with the UTC view”; instance
`.utc()` only switches the view of an existing value.

#### .weekday()

Gets the day of the week as a string in the value's zone.

**Returns:** String - Weekday name (e.g., "Monday", "Tuesday")

**Example:**
```soli
dt = DateTime.parse("2024-01-15")
println(dt.weekday())  # "Monday" — in UTC, as the text has no offset
```

### Instance Methods - Formatting

#### .to_unix()

Gets whole seconds since the Unix epoch, rounded down. Half a second before the epoch gives `-1`.

**Returns:** Int

**Example:**
```soli
dt = DateTime.now()
println(dt.to_unix())  # 1705315800
```

#### .to_iso()

Gets the date/time as an RFC 3339 string in the value's zone, offset included
— the same wall clock `format` and `hour` read.

**Returns:** String

**Example:**
```soli
DateTime.from_unix(0).to_iso                       # "1970-01-01T00:00:00+00:00"
DateTime.parse("2024-01-15T10:30:00+02:00").to_iso  # "2024-01-15T10:30:00+02:00"
DateTime.now().to_iso                              # "2024-01-15T10:30:00+01:00" (Paris host)
```

#### .format(pattern, locale?)

Formats the date/time using strftime pattern specifiers. Pass an optional locale to get localized month and day names.

**Parameters:**
- `pattern` (String) - strftime format pattern
- `locale` (String?) - Optional locale code: `"en"` (default), `"fr"`, `"es"`, `"de"`, `"it"`, `"pt"`

Common format specifiers:
- `%Y` - 4-digit year (2024)
- `%m` - 2-digit month (01-12)
- `%d` - 2-digit day (01-31)
- `%H` - 24-hour hour (00-23)
- `%M` - Minute (00-59)
- `%S` - Second (00-59)
- `%B` - Full month name (localized)
- `%b` - Abbreviated month name (localized)
- `%A` - Full weekday name (localized)
- `%a` - Abbreviated weekday name (localized)

**Returns:** String

**Example:**
```soli
dt = DateTime.parse("2024-01-15T10:30:00")
dt.format("%Y-%m-%d %H:%M:%S")  # "2024-01-15 10:30:00"
dt.format("%B %d, %Y")           # "January 15, 2024"
dt.format("%A")                  # "Monday"

# With locale for I18n
dt2 = DateTime.parse("2024-03-06T14:30:00Z")
dt2.format("%A %d %B %Y", "fr")  # "mercredi 06 mars 2024"
dt2.format("%A %d %B %Y", "es")  # "miércoles 06 marzo 2024"
dt2.format("%d %b %Y", "fr")     # "06 mars 2024"
```

### Instance Methods - Arithmetic

#### .add_days(n)

Adds days to the date. Use negative values to subtract. Date arithmetic raises when the result falls outside the representable range.

**Parameters:**
- `n` (Int) - Number of days to add

**Returns:** DateTime - A new DateTime instance

**Example:**
```soli
today = DateTime.now()
tomorrow = today.add_days(1)
yesterday = today.add_days(-1)
```

#### .add_hours(n)

Adds hours to the date/time. Use negative values to subtract.

**Parameters:**
- `n` (Int) - Number of hours to add

**Returns:** DateTime - A new DateTime instance

#### .add_minutes(n)

Adds minutes to the date/time. Use negative values to subtract.

**Parameters:**
- `n` (Int) - Number of minutes to add

**Returns:** DateTime - A new DateTime instance

```soli
in_90_minutes = DateTime.now().add_minutes(90)
five_min_ago  = DateTime.now().add_minutes(-5)
```

#### Weeks, months, and years

The arithmetic methods are `add_days`, `add_hours`, and `add_minutes` — there is no
`add_weeks` / `add_months` / `add_years`, because month and year steps need calendar
rules (what is January 31st plus one month?) that a fixed offset cannot express.

A week is seven days:

```soli
next_week = DateTime.now().add_days(7)
```

For a calendar month or year, rebuild the date from its parts:

```soli
today     = DateTime.now()
next_year = DateTime.parse("#{today.year() + 1}-#{today.month()}-#{today.day()}")
```

Or step to a boundary, which is exact:

```soli
next_month_start = DateTime.now().add_days(28).beginning_of_month()
```

### Instance Methods - Boundaries

#### .beginning_of_minute()

Truncates seconds and sub-seconds to zero, keeping the same minute.

**Returns:** DateTime - A new DateTime instance

**Example:**
```soli
dt = DateTime.parse("2024-06-15T10:30:45.123Z")
dt.beginning_of_minute().to_iso()  # "2024-06-15T10:30:00.000Z" (approximately)
```

#### .end_of_minute()

Sets seconds to 59 and milliseconds to 999, keeping the same minute.

**Returns:** DateTime - A new DateTime instance

#### .beginning_of_hour()

Sets minutes, seconds, and sub-seconds to zero, keeping the same hour.

**Returns:** DateTime - A new DateTime instance

#### .end_of_hour()

Sets minutes to 59, seconds to 59, and milliseconds to 999, keeping the same hour.

**Returns:** DateTime - A new DateTime instance

#### .beginning_of_day()

Sets hours, minutes, seconds, and sub-seconds to zero, keeping the same day.

**Returns:** DateTime - A new DateTime instance

#### .end_of_day()

Sets the time to 23:59:59.999, keeping the same day. Boundary methods raise if the result exceeds the DateTime range.

**Returns:** DateTime - A new DateTime instance

#### .beginning_of_month()

Sets the day to 1 and time to 00:00:00.000, keeping the same month and year.

**Returns:** DateTime - A new DateTime instance

**Example:**
```soli
dt = DateTime.parse("2024-06-15T10:30:45Z")
dt.beginning_of_month().day()    # 1
dt.beginning_of_month().hour()   # 0
```

#### .end_of_month()

Sets the date to the last day of the month and time to 23:59:59.999, keeping the same month and year.

**Returns:** DateTime - A new DateTime instance

**Example:**
```soli
dt = DateTime.parse("2024-06-15T10:30:45Z")
dt.end_of_month().day()    # 30
dt.end_of_month().hour()   # 23
```

#### .beginning_of_year()

Sets the date to January 1st and time to 00:00:00.000, keeping the same year.

**Returns:** DateTime - A new DateTime instance

#### .end_of_year()

Sets the date to December 31st and time to 23:59:59.999, keeping the same year.

**Returns:** DateTime - A new DateTime instance

#### How a DateTime prints and serialises

A `DateTime` is a value, not an object. In string position it renders as the
wall clock of its zone — the same thing `to_string()` returns — and in JSON (and
when bound to a SQL column) it becomes the RFC 3339 string of the **UTC
instant**, `dt.utc.to_iso`, so stored timestamps share one offset and sort as
text:

```soli
dt = DateTime.parse("2026-11-15 12:00:00+02:00")

str(dt)                      # "2026-11-15 12:00:00"
"#{dt}"                      # "2026-11-15 12:00:00"
dt.to_iso                    # "2026-11-15T12:00:00+02:00"
{"at": dt}.to_json()         # {"at":"2026-11-15T10:00:00+00:00"}
```

Because it is a value rather than an object, two DateTimes built from the same
instant are equal (`==` compares the moment, not identity), and passing one
around copies it rather than sharing a reference.

#### Boundary methods and daylight saving

The `beginning_of_*` / `end_of_*` methods work on the value's own wall clock.
For a UTC or fixed-offset value that is plain arithmetic; for a **local** value
(`DateTime.now`, `.local`), on the two days a year the clocks change, the
boundary they ask for may not be a real instant. Both cases resolve to a value
— these methods never fail:

- **The hour repeats** (clocks go back). `2026-11-01 00:00:00` happens twice in
  `America/Havana`. The **earliest** of the two instants is used — the first
  time the wall clock reads that value, which is what "beginning of" means.
- **The hour is skipped** (clocks go forward). `2023-10-01 00:00:00` never
  happens in `America/Asuncion`. The first instant that *does* exist is used,
  i.e. the moment the gap closes.

The local zone comes from `$TZ` when set, otherwise from the system zone —
matching the behaviour of the rest of the runtime.

```soli
# Under TZ=America/Havana
dt = DateTime.parse("2026-11-15 12:00:00").local
dt.beginning_of_month().format("%Y-%m-%d %H:%M:%S")   # 2026-11-01 00:00:00
```

### Comparison

Two `DateTime` instances can be compared with the standard operators (`<`,
`<=`, `>`, `>=`, `==`, `!=`). Comparison is by absolute instant — equality
holds when both refer to the same moment, regardless of which `DateTime`
object you're holding. It is exact to the nanosecond on both engines: two
instants 10 ns apart are ordered, not equal.

```soli
let a = DateTime.from_unix(1700000000)
let b = DateTime.from_unix(1700000000)
let later = a.add_hours(1)

a == b       # true — same instant, different instances
a < later    # true
later >= a   # true
```

### Helper Functions

These free-standing functions are also available alongside the `DateTime` class.

#### time_ago(timestamp)

Returns a human-readable relative time string. Uses the current I18n locale for translations (supports en, fr, de, es, it, pt, ja, zh).

**Parameters:**
- `timestamp` (Int|String) — Unix timestamp or date string

**Returns:** String

**Examples:**
```soli
time_ago(datetime_now() - 7200)  # "2 hours ago" (en)
                                 # "il y a 2 heures" (fr)
                                 # "vor 2 Stunden" (de)
time_ago(ts)                     # "5 seconds ago"
time_ago(ts)                     # "1 minute ago"
time_ago(ts)                     # "2 weeks ago"
time_ago(future_ts)              # "in the future"
```

### Complete Example

```soli
# Get current date/time
now = DateTime.now()
println("Current time: " + now.to_iso())

# Extract components
println("Year: " + now.year())
println("Month: " + now.month())
println("Day: " + now.day())
println("Weekday: " + now.weekday())

# Format output
println(now.format("%B %d, %Y at %H:%M"))

# Format with locale for I18n
println(now.format("%A %d %B %Y", "fr"))  # "lundi 15 janvier 2024"
println(now.format("%A %d %B %Y", "es"))  # "lunes 15 enero 2024"

# Date arithmetic
next_week = now.add_days(7)
in_two_hours = now.add_hours(2)

# Parse a date string
birthday = DateTime.parse("1990-06-15")
println("Birthday was on a " + birthday.weekday())
```

---

## Duration Class

The `Duration` class represents a span of time. Create durations using static factory methods, then convert them to different units as needed.

### Static Methods

#### Duration.seconds(n)

Creates a duration from a number of seconds.

**Parameters:**
- `n` (Int) - Number of seconds

**Returns:** Duration

**Example:**
```soli
timeout = Duration.seconds(30)
one_minute = Duration.seconds(60)
```

#### Duration.minutes(n)

Creates a duration from a number of minutes.

**Parameters:**
- `n` (Int) - Number of minutes

**Returns:** Duration

**Example:**
```soli
break_time = Duration.minutes(15)
```

#### Duration.hours(n)

Creates a duration from a number of hours.

**Parameters:**
- `n` (Int) - Number of hours

**Returns:** Duration

**Example:**
```soli
work_day = Duration.hours(8)
session_timeout = Duration.hours(1)
```

#### Duration.days(n)

Creates a duration from a number of days.

**Parameters:**
- `n` (Int) - Number of days

**Returns:** Duration

**Example:**
```soli
week = Duration.days(7)
trial_period = Duration.days(30)
```

#### Duration.weeks(n)

Creates a duration from a number of weeks.

**Parameters:**
- `n` (Int) - Number of weeks

**Returns:** Duration

**Example:**
```soli
fortnight = Duration.weeks(2)
```

#### Duration.of_seconds(n)

Creates a duration from a number of seconds. Alias for `Duration.seconds()`.

**Parameters:**
- `n` (Int | Float) - Number of seconds

**Returns:** Duration

#### Duration.of_minutes(n)

Creates a duration from a number of minutes.

**Parameters:**
- `n` (Int | Float) - Number of minutes

**Returns:** Duration

#### Duration.of_hours(n)

Creates a duration from a number of hours.

**Parameters:**
- `n` (Int | Float) - Number of hours

**Returns:** Duration

#### Duration.of_days(n)

Creates a duration from a number of days.

**Parameters:**
- `n` (Int | Float) - Number of days

**Returns:** Duration

#### Duration.of_weeks(n)

Creates a duration from a number of weeks.

**Parameters:**
- `n` (Int | Float) - Number of weeks

**Returns:** Duration

#### Duration.between(dt1, dt2)

Computes the signed difference in seconds across the full DateTime range. For example, 1700-01-01 to 2100-01-01 UTC spans 146097 days.

**Parameters:**
- `dt1` (DateTime) - Start datetime
- `dt2` (DateTime) - End datetime

**Returns:** Duration - The duration from dt1 to dt2 (dt2 - dt1)

**Example:**
```soli
dt1 = DateTime.parse("2024-01-15T10:00:00Z")
dt2 = DateTime.parse("2024-01-15T11:30:00Z")
dur = Duration.between(dt1, dt2)
println(dur.total_minutes())  # 90
```

### Instance Methods

#### .total_seconds()

Gets the total duration in seconds.

**Returns:** Float

**Example:**
```soli
duration = Duration.hours(2)
println(duration.total_seconds())  # 7200
```

#### .total_minutes()

Gets the total duration in minutes.

**Returns:** Float

**Example:**
```soli
duration = Duration.hours(2)
println(duration.total_minutes())  # 120
```

#### .total_hours()

Gets the total duration in hours.

**Returns:** Float

**Example:**
```soli
duration = Duration.days(1)
println(duration.total_hours())  # 24
```

#### .total_days()

Gets the total duration in days.

**Returns:** Float

**Example:**
```soli
duration = Duration.weeks(1)
println(duration.total_days())  # 7
```

#### .to_string

Gets the duration as a formatted string.

**Returns:** String

**Example:**
```soli
duration = Duration.of_seconds(3661)
println(duration.to_string)  # "3661s"
```

#### .humanize(locale?)

Gets the duration as a human-readable **magnitude** string (e.g., `"1 hour 1 minute"`).
Selects the most appropriate unit(s) based on the duration length — for sub-hour
durations it combines minutes + seconds; for sub-day it combines hours + minutes;
for longer durations it combines days + hours.

Uses the absolute value of the duration: a negative interval from
`Duration.between(later, earlier)` still humanizes as `"1 hour"`, not
`"1 hour ago"`. Relative past phrasing belongs to `time_ago(...)`, not
`Duration.humanize`.

The optional locale parameter overrides the current I18n locale for translation.

**Parameters:**
- `locale` (String, optional) - Locale code for translation (defaults to current I18n locale)

**Returns:** String

**Example:**
```soli
Duration.seconds(3661).humanize()    # "1 hour 1 minute"
Duration.seconds(1000).humanize()   # "16 minutes 40 seconds"
Duration.seconds(7200).humanize()   # "2 hours"
Duration.seconds(90).humanize()     # "1 minute 30 seconds"
Duration.minutes(5).humanize()       # "5 minutes"
Duration.seconds(3600).humanize("fr")  # respects fr locale if translations exist

# Negative intervals still describe length — no "ago" suffix
past = Duration.between(DateTime.now(), DateTime.now().add_hours(-1))
past.humanize()  # "1 hour"
```

### Complete Example

```soli
# Create durations
timeout = Duration.seconds(30)
break_time = Duration.minutes(15)
work_day = Duration.hours(8)
trial = Duration.days(7)

# Convert to different units
println("Timeout: " + timeout.total_seconds() + " seconds")
println("Break: " + break_time.total_minutes() + " minutes")
println("Work day: " + work_day.total_hours() + " hours")
println("Trial: " + trial.total_days() + " days")

# Practical example: session expiry
session_duration = Duration.hours(1)
expiry_seconds = session_duration.to_seconds()
println("Session expires in " + expiry_seconds + " seconds")
```

---

## Validation Functions

Soli provides a schema-based validation system using the `V` class.

### V.string()

Creates a string validator.

**Returns:** Validator

### V.int()

Creates an integer validator.

### V.float()

Creates a float validator.

### V.bool()

Creates a boolean validator.

### V.array(element_schema?)

Creates an array validator with optional element schema.

**Parameters:**
- `element_schema` (Validator, optional) - Schema for array elements

### V.hash(schema?)

Creates a hash validator with optional nested schema.

**Parameters:**
- `schema` (Hash, optional) - Nested field schemas

### Validator Chain Methods

Validators support chaining:

```soli
V.string().required().min(3).max(100).email()
```

Available methods:
- `.required()` - Field must be present and non-null
- `.optional()` - Field can be omitted
- `.nullable()` - Field can be null
- `.default(value)` - Default value if missing
- `.min(n)` - Minimum length/value
- `.max(n)` - Maximum length/value
- `.pattern(regex)` - Must match regex pattern
- `.email()` - Must be valid email format
- `.url()` - Must be valid URL format

### validate(data, schema)

Validates data against a schema.

**Parameters:**
- `data` (Hash) - Data to validate
- `schema` (Hash) - Validation schema

**Returns:** Hash - `{ "valid": Bool, "data": Hash, "errors": Array }`

**Example:**
```soli
schema = {
  "name": V.string().required().min(2),
  "email": V.string().required().email(),
  "age": V.int().optional().min(0).max(150)
}

result = validate({
  "name": "Alice",
  "email": "alice@example.com"
}, schema)

if result["valid"]
  println("Data is valid!")
  println(result["data"])
else
  for error in result["errors"]
    println(error["field"] + ": " + error["message"])
  end
end
```

---

## Session Functions

The methods below are the class: `Session.get`, `Session.set`, `Session.delete`, `Session.has`, `Session.destroy`, `Session.regenerate`, `Session.id`. Flash is `Session.flash`, `Session.flash_now` and `Session.flashes`. `session_get`, `session_set`, `flash` and the rest still run, and each warns once per process. See [Sessions](sessions.md).

Session functions manage user session data in web applications.

### Session.get(key)

Gets a value from the current session.

**Parameters:**
- `key` (String) - Session key

**Returns:** Any|null - Value or null if not found

**Example:**
```soli
user_id = Session.get("user_id")
```

### Session.set(key, value)

Sets a value in the current session.

**Parameters:**
- `key` (String) - Session key
- `value` (Any) - Value to store

**Returns:** null

**Example:**
```soli
Session.set("user_id", 123)
Session.set("cart", [])
```

### Session.delete(key)

Removes a value from the session.

**Parameters:**
- `key` (String) - Session key

**Returns:** Any|null - The removed value

### Session.destroy

Destroys the entire session.

**Returns:** null

**Example:**
```soli
# Logout user
Session.destroy
```

### Session.regenerate

Regenerates the session ID (for security after login).

**Returns:** String - New session ID

**Example:**
```soli
# After successful login
Session.set("user_id", user["id"])
Session.regenerate
```

### Session.has(key)

Checks if a key exists in the session.

**Parameters:**
- `key` (String) - Session key

**Returns:** Bool

### Session.id

Gets the current session ID.

**Returns:** String|null

---

## Flash Messages

A flash survives exactly one redirect: set it in the action that redirects, show it on the page the browser lands on. Messages queue in the session under `_flashes` as `{"type", "message"}` hashes. An app that defines its own `def flash` keeps it — the `def` replaces the builtin.

### Session.flash(type, message)

Queues a message for the next request that reads flashes. Creates the session when there is none yet.

**Parameters:**
- `type` (String) - The kind of message (`"success"`, `"error"`… anything your layout styles)
- `message` (Any) - The message; any value the session can store

**Returns:** null

**Example:**
```soli
# POST /posts
def create(req)
  @post = Post.create(permit(params, {"title": true}))
  return render("posts/new", {}, {"status": 422}) if @post._errors

  Session.flash("success", "Post saved.")
  redirect(post_path(@post))
end
```

### Session.flash_now(type, message)

A message for this request's render only — a form re-rendered with errors. It never reaches the session.

**Returns:** null

```soli
Session.flash_now("error", "Fix the errors below.")
render("posts/new", {}, {"status": 422})
```

### Session.flashes

The messages to show now: the queued ones, then the `Session.flash_now` ones. The first call in a request takes the queue out of the session; later calls in the same request answer the same list, so a layout and a partial can both read it. A request that never calls it leaves the queue for the next one.

A `flash` set before the first `Session.flashes` of a request shows in that request's render; one set after it waits for the next request.

**Returns:** Array of `{"type", "message"}` hashes

```erb
<% Session.flashes.each do |f| %>
  <div class="flash flash-<%= f.type %>"><%= f.message %></div>
<% end %>
```

---

## Cookies

`Cookie.set` and `Cookie.read` are the class form of `set_cookie` and `read_cookie`. `Cookie.signed(name)` reads and `Cookie.signed(name, value, options?)` writes; `Cookie.encrypted` is the encrypted pair. The free functions still run and warn once per process. The `cookies` hash below is the request's parsed header, not a trusted reader.

Cookies are automatically parsed from the `Cookie` header and exposed as a global `cookies` hash, defaulting to `{}` when no cookies are present.

### cookies

Global hash of parsed cookies. Available in controllers, middleware, and views.

**Type:** Hash

**Example:**
```soli
theme = cookies["theme"] or "light"
session_id = cookies.session_id
```

### Cookie.set(name, value, options?)

Sets a response cookie sent to the client as a `Set-Cookie` header. Without
options only `Path=/` is set. The options hash accepts `max_age` (seconds;
`0` expires the cookie immediately), `expires`, `http_only`, `secure`,
`same_site` (`"Lax"`/`"Strict"`/`"None"`), `path`, and `domain`. Unknown keys
raise so a typo can't silently weaken a cookie. Seal a value you need to
trust with `Cookie.signed` or `Cookie.encrypted`, not with a flag on
`Cookie.set`.

`Secure` is added for you in two cases beyond asking for it: when
`same_site` is `"None"` (browsers drop such a cookie otherwise, so the
alternative is a cookie that silently never arrives), and when the operator
has set `SOLI_FORCE_SECURE_COOKIES=1` / called `enable_force_secure_cookies()`
— that switch covers every cookie the process emits, not just the framework's
session cookie.

**Parameters:**
- `name` (String) - Cookie name
- `value` (String) - Cookie value
- `options` (Hash, optional) - Cookie attributes

**Returns:** null

**Example:**
```soli
Cookie.set("theme", "dark")

# Persistent remember-me cookie (what `soli generate auth` scaffolds).
# `secure` is not optional on a 30-day bearer credential: without it, one
# plaintext request to the same host hands it to anyone on the path.
Cookie.set("remember_token", user["_key"] + ":" + token, {
  "max_age": 30 * 86400,
  "http_only": true,
  "same_site": "Lax",
  "secure": true
})

# Expire it on logout:
Cookie.set("remember_token", "", {
  "max_age": 0,
  "http_only": true,
  "same_site": "Lax",
  "secure": true
})
```

### Signed and encrypted cookies

`Cookie.signed` seals with HMAC-SHA256 (readable on the client as base64url
JSON, but tamper-proof). `Cookie.encrypted` seals with AES-256-GCM (opaque).
One argument reads. Two or three write, and the mode is forced on. Sealed
values accept any JSON-serializable value, not just strings. Both keys are
HKDF-derived from `SOLI_SESSION_SECRET` (32+ chars; sealing raises without
it), the cookie **name** is bound into the seal so values can't be swapped
between cookies, and a `max_age` is embedded as an expiry inside the payload.
The two modes are mutually exclusive.

```soli
Cookie.encrypted("prefs", {"theme": "dark"}, {"max_age": 86400})
Cookie.signed("uid", 42)
```

`Cookie.signed(name)` and `Cookie.encrypted(name)` read. Two or three arguments write, and the mode is forced on. Two arguments whose second is a hash of cookie options only (`Cookie.signed("uid", {"max_age": 60})`) raise rather than overwrite the cookie with the options; to store such a hash as the value, pass options too: `Cookie.signed(name, value, {})`. `Cookie.set(..., {"signed": true})` and `Cookie.read(name, {"signed": true})` still run and warn once.

### Cookie.read(name, options?)

Reads a cookie back as the raw string (like `cookies[name]`), including one
written by `Cookie.set` earlier in the same request. A value you need to
trust is `Cookie.signed(name)` or `Cookie.encrypted(name)`: those return the
decoded value only when your server sealed it under that name and mode.
Tampered, expired, forged or mode-mismatched cookies read as `nil`,
indistinguishable from an absent cookie.

**Parameters:**
- `name` (String) - Cookie name
- `options` (Hash, optional) - the old `{"signed": true}` or `{"encrypted": true}` form, which still verifies and warns once

**Returns:** the raw string, or `nil`. A sealed read returns the decoded value.

**Example:**
```soli
prefs = Cookie.encrypted("prefs")   # {"theme": "dark"}
uid = Cookie.signed("uid")          # 42 — verified, not forgeable
theme = Cookie.read("theme")        # raw string or nil
```

### raw_body()

Returns the body of the current request as it arrived. `req["body"]` is the same
body as text, where a byte that is not UTF-8 is replaced. See
[Request parameters](/docs/core-concepts/request-params#raw-body).

**Returns:** Bytes — empty for an empty body; `nil` outside a request and for a
multipart form, whose files are in `req["files"]`

**Example:**
```soli
size = raw_body().length   # bytes, not characters
```

### raw_query()

Returns the query string of the current request as it was sent, without the `?`.
`req["query"]` is the same query decoded. See
[Request parameters](/docs/core-concepts/request-params#raw-query).

**Returns:** String — `nil` when the URL has no query string, and outside a request

**Example:**
```soli
raw_query()   # "amount=10%2e50&sig=ab12"
```

### csrf_token()

Returns the per-session CSRF token, creating it (and the session) on first
use. Views usually don't call this directly — `form_with(...).open()`,
`button_to`, and `csrf_field()` embed it as a hidden `_csrf_token` input, and
`csrf_meta_tag()` exposes it to JS clients that send the `X-CSRF-Token`
header. The server verifies a supplied token against the session with a
constant-time compare and rejects mismatches with 403. See
[Forms & CSRF](/docs/core-concepts/forms).

**Returns:** String — a 32-hex-char token

**Example:**
```soli
# In a layout, for fetch/htmx clients:
# <body hx-headers='{"X-CSRF-Token": "<%= csrf_token() %>"}'>
token = csrf_token()
```

---

## Background Jobs and Cron

Soli ships an in-process queue and cron engine. Define a handler in `app/jobs/{name}_job.sl` (`class {Name}Job` with a `static def perform(args: Hash)`), then enqueue or schedule it. Full guide: [jobs.md](jobs.md).

### Job class

Every user-defined `XJob` class also gets these static helpers injected automatically.

#### Job.enqueue(handler, args, queue_or_opts?)

Enqueues a job by handler name. Returns the job id. The trailing argument is either a queue-name string or an options hash `{ queue, priority, max_retries }` — `priority` is an Int and higher runs first.

```soli
job_id = Job.enqueue("WelcomeEmailJob", { "user_id": 42 })
Job.enqueue("WelcomeEmailJob", { "user_id": 42 }, { "queue": "mailers", "priority": 10 })
```

#### Job.enqueue_in(handler, duration, args, queue_or_opts?)

Enqueues with a relative delay. `duration` accepts `"5 minutes"`, `"1 hour"`, `"2 days"`, etc., or a number of seconds.

```soli
Job.enqueue_in("WelcomeEmailJob", "30 minutes", { "user_id": 42 })
```

#### Job.enqueue_at(handler, datetime, args, queue_or_opts?)

Enqueues to run at a specific ISO-8601 timestamp.

```soli
Job.enqueue_at("WelcomeEmailJob", "2026-05-01T08:00:00Z", { "user_id": 42 })
```

#### Job.cancel(job_id)

Cancels an enqueued (not yet started) job. Returns Bool.

#### Job.retry(job_id)

Re-queues a `failed` or `dead` job so a worker will pick it up again. Keeps `attempts` and `last_error`. Returns Bool; raises for any other state.

#### Job.list(queue?)

Returns the list of jobs in a queue. Defaults to the configured default queue.

#### Job.queues()

Returns the queues that currently hold non-terminal work.

### Per-class facade methods

Each user-defined `XJob` class gets:

| Method | Behavior |
|--------|----------|
| `XJob.perform_later(args, queue_or_opts?)` | Enqueues for a worker to run. Returns the job id. |
| `XJob.perform_in(duration, args, queue_or_opts?)` | Enqueues with a relative delay. |
| `XJob.perform_at(datetime, args, queue_or_opts?)` | Enqueues to run at an ISO-8601 timestamp. |
| `XJob.perform_now(args)` | Runs `perform` inline, right now — no queue row, no worker, no database. Returns the handler's value. |
| `XJob.schedule_cron(name, expr, args?)` | Idempotently registers a cron entry that triggers this class. |

The trailing `queue_or_opts` argument is either a queue-name string or an options hash `{ queue, priority, max_retries }` (higher `priority` runs first).

```soli
WelcomeEmailJob.perform_later({ "user_id": 42 })
WelcomeEmailJob.perform_in("5 minutes", { "user_id": 42 })
WelcomeEmailJob.perform_later({ "user_id": 42 }, "mailers")
WelcomeEmailJob.perform_later({ "user_id": 42 }, { "queue": "mailers", "priority": 10 })
```

### Cron class

#### Cron.schedule(name, expr, handler, args?)

Idempotent upsert by name. Calling twice with the same name updates the existing entry rather than creating a duplicate.

```soli
Cron.schedule("nightly_report", Cron.daily_at("03:00"), "ReportJob", {})
```

#### Cron.list()

Returns all cron entries.

#### Cron.update(name, fields)

Updates an existing cron entry, by the name given to `Cron.schedule`. Pass a
hash of fields (`{ "cron_expression": "0 0 4 * * *" }`). Only `cron_expression`, `handler`, `args` and `enabled` are accepted. Unknown names raise.

#### Cron.delete(name)

Deletes a cron entry by the name given to `Cron.schedule`. Returns `true`.
An unknown name **raises** (HTTP 404 on SoliDB)
(unlike `Job.cancel` / `Webhook.cancel`, which return `false` for an unknown
id) — write `Cron.delete(name) rescue false` when the entry may already be
gone.

### Cron expression helpers

Pure string builders — six-field expressions (`sec min hour day-of-month month day-of-week`). No writes; only `Cron.schedule` stores a schedule.

| Helper | Cron string |
|--------|-------------|
| `Cron.every("30 seconds")` | `*/30 * * * * *` |
| `Cron.every("5 minutes")` | `0 */5 * * * *` |
| `Cron.every("1 hour")` | `0 0 * * * *` |
| `Cron.every("2 hours")` | `0 0 */2 * * *` |
| `Cron.every("1 day")` | `0 0 0 */1 * *` |
| `Cron.hourly()` | `0 0 * * * *` |
| `Cron.daily_at("03:00")` | `0 0 3 * * *` |
| `Cron.weekly_at("monday", "09:00")` | `0 0 9 * * Mon` |

`Cron.every` refuses an interval cron cannot express, rather than emitting one
that never runs:

| Rejected | Why |
|----------|-----|
| `"90 seconds"` | Above 59 seconds the interval must be whole minutes; the remainder would be dropped |
| `"0 seconds"` | The interval must be at least 1 second |
| `"90 minutes"` | The minute field only reaches 59, and 90 is not a whole number of hours |
| `"25 hours"` | The hour field only reaches 23 |
| `"40 days"` | The day-of-month field only reaches 31 |

Every in-range value is accepted, down to one second: the scheduler sleeps
until the next due slot, so `Cron.every("30 seconds")` fires on time (up to
2.32.0 it was refused, though the raw `"*/30 * * * * *"` worked). Note that `*/N` means "every value of this
field divisible by N", and each field restarts on its own cycle — so
`Cron.every("45 minutes")` fires at `:00` and `:45`, and the gap across the hour
boundary is 15 minutes, not 45. That is how cron works everywhere; pick a divisor
of 60 (or of 24 for hours) when you want an even spacing.

### Declarative `static cron`

A class can declare a `static cron` field; on boot, worker 0 upserts a cron entry named after the class (snake_case, e.g. `nightly_report_job`).

```soli
class NightlyReportJob {
  static cron: String = Cron.daily_at("03:00")

  static def perform(args: Hash) {
    Report.generate()
  }
}
```

Removing the field does not auto-delete the schedule — call `Cron.delete(name)` explicitly.

### Configuration env vars

| Variable | Purpose | Default |
|----------|---------|---------|
| `SOLI_JOBS_DEFAULT_QUEUE` | Queue name when none is supplied | `default` |
| `SOLI_JOB_WORKERS` | Worker threads that run job code; `0` disables the engine in this process | `1` |
| `SOLI_JOBS_POLL_MS` | How often the poller looks for due work (ms); `--dev` uses `5000` unless set | `1000` |
| `SOLI_JOBS_LEASE_SECS` | Lease length; a claimed job is reclaimable this long after its last heartbeat | `60` |
| `SOLI_JOBS_MAX_RETRIES` | Default retry budget per job | `3` |
| `SOLI_JOBS_RETENTION_SECS` | How long completed rows are kept before pruning | `604800` |
| `SOLI_WEBHOOK_SECRET` | Default HMAC key for **outgoing** `Webhook.*` deliveries | unset |

---

## Testing Functions

### Test DSL Functions

#### test(description, callback)

Defines a test case.

**Parameters:**
- `description` (String) - Test description
- `callback` (Function) - Test function

**Example:**
```soli
test("addition works correctly", fn()
  assert_eq(1 + 1, 2)
end)
```

#### describe(description, callback)

Groups related tests.

**Parameters:**
- `description` (String) - Group description
- `callback` (Function) - Function containing tests

**Example:**
```soli
describe("Calculator", fn()
  test("adds numbers", fn()
    assert_eq(add(1, 2), 3)
  end)

  test("subtracts numbers", fn()
    assert_eq(subtract(5, 3), 2)
  end)
end)
```

#### context(description, callback)

Alias for `describe()`.

#### it(description, callback)

Alias for `test()`.

#### specify(description, callback)

Alias for `test()`.

The runner reads `describe`/`test` declarations from the file without running the
`describe` bodies. A declaration it cannot register fails the file
(`N spec declaration problem(s)`): a `describe`/`test` inside a top-level `if`, loop or
`try`; a `test` outside any `describe`; any statement in a `describe` body other than
tests, nested suites, hooks and `viewport`; a name that is not a string literal; a
second hook of the same kind in one `describe`.

#### before_each(callback)

Runs before each test in the current describe block and in every nested one: enclosing
`before_each` hooks run outermost first. A raising `before_each` fails the test
(`before_each: <error>`) without running its body; `skip("why")` there marks the test
pending. Write it `before_each() do … end` — the parentheses are required.

#### after_each(callback)

Runs after each test in the current describe block and in every nested one, innermost
first. Always runs; a raising `after_each` fails the test (`after_each: …`).

#### before_all(callback)

Runs once before all tests in the current describe block. If it raises, the suite fails
(`<suite> (before_all, N test(s) not run)`) and its tests do not run.

#### after_all(callback)

Runs once after all tests in the current describe block. If it raises, it is reported as
a failure.

#### pending(reason?)

Marks a test as pending (not yet implemented) and stops its body. A pending test
is not a failure: the file still passes, and the summary counts it apart
(`12 tests, 2 pending`). The optional reason is a string.

#### skip(reason?)

Stops the current test and counts it as pending, like `pending()`.

#### allow_server_errors()

Until the end of the test, a request the application answers with an uncaught error is
allowed under `soli test --strict`, which otherwise fails the test that sent it. Test-only.

```soli
test("a broken import answers 500") do
  allow_server_errors()
  assert_eq(res_status(get("/import")), 500)
end
```

#### requires_solidb() / requires_solikv()

Call from a `before_each`: skips the test (`needs SoliDB: …`) when the service does not
answer — SoliDB by a health check of the models' `SOLIDB_HOST`, SoliKV by a `PING` to
`SOLIKV_RESP_HOST`/`SOLIKV_RESP_PORT`. Under `SOLI_REQUIRE_DB=1` the skip becomes a
failure. Test-only.

```soli
describe("Sessions in SoliKV") do
  before_each() do
    requires_solikv()
  end
end
```

#### solidb_available?() / solikv_available?()

The same probes, returning a Bool.

### Assertion Functions

Every `assert_*` raises on failure with a message that shows the values, and takes an
optional trailing message string prefixed to it:
`assert_eq(count, 3, "the cart size")` → `the cart size: expected 3, got 2`.

#### assert(condition)

Asserts that a condition is `true`. The condition must be a Bool; anything else fails
and names its type.

**Example:**
```soli
assert(1 < 2)
assert(user.admin?)
```

#### assert_not(condition)

Asserts that a condition is false.

#### assert_eq(actual, expected)

Asserts that two values are equal. Fails with `expected <expected>, got <actual>`.

**Example:**
```soli
assert_eq(add(1, 2), 3)
assert_eq(user["name"], "Alice")
```

#### assert_ne(actual, expected)

Asserts that two values are not equal.

#### assert_null(value)

Asserts that a value is null.

#### assert_not_null(value)

Asserts that a value is not null.

#### assert_gt(a, b)

Asserts that a > b. An Int and a Float compare mixed.

#### assert_lt(a, b)

Asserts that a < b.

#### assert_match(string, pattern)

Asserts that a string matches a regex pattern.

**Example:**
```soli
assert_match(email, "^[^@]+@[^@]+$")
```

#### assert_contains(collection, value)

Asserts that an array or string contains a value.

**Example:**
```soli
assert_contains([1, 2, 3], 2)
assert_contains("hello", "ell")
```

#### assert_hash_has_key(hash, key)

Asserts that a hash contains a specific key.

#### assert_json(string)

Asserts that a string is valid JSON.

#### assert_raises(fragment?, block)

Asserts that the block raises — with a fragment, an error whose message contains it —
and returns the error message. Fails when the block raises nothing or a different
error; a failed assertion or a `skip`/`pending` inside the block propagates.

```soli
message = assert_raises("out of stock") do
  cart.add(sold_out_item)
end
assert_contains(message, sold_out_item.sku)

assert_raises(fn() { divide(1, 0) })
```

Write `assert_raises() do … end` with the parentheses; a bare `assert_raises do` does
not parse.

---

## Test Helpers

### with_transaction(block)

Runs a block inside a SolidB transaction and **always rolls back** when the block finishes (test-only). Unlike `Model.transaction { }`, it never commits.

```soli
with_transaction(fn() {
  user = Factory.insert("user")
  assert(user._key.present?)
})
assert_eq(User.count, 0)
```

A query inside the block (`User.count`, `find`) sees the block's own inserts on SoliDB 2.10.2 and later; on an older SoliDB it reads committed data, so assert on the returned records when the suite has to run on both.

### freeze_time(timestamp) / travel_to(timestamp) / unfreeze_time()

Pins `datetime_now()`, `DateTime.now`, `DateTime.utc` and `time_ago` to a fixed Unix timestamp (int or parseable date string). Cleared by `unfreeze_time()` and automatically before each test example.

```soli
freeze_time(1_700_000_000)
travel_to("2024-06-15")
unfreeze_time()
```

---

## Factory Functions

Factories help create test data. `Factory.create` returns hashes; use `Factory.insert` to persist through a bound model.

### Factory.define(name, data_or_block)

Defines a factory template as a static hash or a callable block.

**Example:**
```soli
Factory.define("user", {
  "email": r"user#{n}@test.com",
  "name": "Test User"
})

Factory.define("post", fn() {
  {"title": "Post #{Factory.sequence("post")}"}
})
```

String values may include `#{n}` — replaced with a per-factory auto-incrementing counter on each `create`. Write it in a raw string (`r"…"`): in a normal string Soli interpolates `#{n}` first and fails with `Undefined variable 'n'`.

### Factory.create(name)

Creates an instance from a factory.

**Parameters:**
- `name` (String) - Factory name

**Returns:** Hash - Created data

**Example:**
```soli
user = Factory.create("user")
```

### Factory.create_with(name, overrides)

Creates an instance with overridden attributes.

**Parameters:**
- `name` (String) - Factory name
- `overrides` (Hash) - Attributes to override

**Returns:** Hash

**Example:**
```soli
admin = Factory.create_with("user", { "role": "admin" })
```

### Factory.create_list(name, count)

Creates multiple instances.

**Parameters:**
- `name` (String) - Factory name
- `count` (Int) - Number to create

**Returns:** Array

**Example:**
```soli
users = Factory.create_list("user", 5)
```

### Factory.sequence(name)

Gets the next value in a sequence.

**Parameters:**
- `name` (String) - Sequence name

**Returns:** Int - Next sequence value (starts at 0)

**Example:**
```soli
Factory.sequence("user_id")  # 0
Factory.sequence("user_id")  # 1
Factory.sequence("user_id")  # 2
```

### Factory.bind(name, model_class)

Associates a factory name with a model class for `Factory.insert`.

### Factory.insert(name, overrides?)

Builds factory attributes (running callable templates and `#{n}` interpolation) then calls `Model.create`. Returns the persisted record.

```soli
Factory.bind("user", User)
user = Factory.insert("user", {"email": "custom@example.com"})
```

### Factory.clear

Clears all factory definitions, model bindings, and sequences.

---

## I18n Functions

The `I18n` class provides internationalization support.

### I18n.locale()

Gets the current locale.

**Returns:** String

**Example:**
```soli
println(I18n.locale())  # "en"
```

### I18n.set_default_locale(locale)

Sets the locale a request starts from, and the one a lookup falls back to when
the active locale has no entry for a key. Process-wide, so it is the
application's setting rather than this request's — the counterpart of
`SOLI_DEFAULT_LOCALE`.

```soli
I18n.set_default_locale("fr")
println(I18n.default_locale())  # "fr"
```

### I18n.default_locale()

Returns the fallback locale. `"en"` until something sets it.

### I18n.set_locale(locale)

Overrides the locale for the rest of this request. A request already begins
with one resolved from the session, a `locale` cookie, or `Accept-Language`,
and it is restored when the request ends.

**Parameters:**
- `locale` (String) - Locale code (e.g., "en", "fr", "de")

**Returns:** String - The new locale

**Example:**
```soli
I18n.set_locale("fr")
```

### Locale files

Soli auto-loads every `*.yml` (and `*.yaml`) file under `config/locales/` at server boot. The top-level YAML key is the locale name; nested keys form the dotted lookup path used by `I18n.translate`. A single file may declare multiple locales, and several files may extend the same locale (e.g. `en.yml`, `accounts.en.yml`, …). Anchors, aliases and `<<:` merge keys are refused (see [What `Yaml.parse` reads](#what-yamlparse-reads)): such a file is skipped at boot with a warning naming its line and column.

```yaml
# config/locales/en.yml
en:
  app:
    welcome: Welcome
    greeting: "Hello, {name}!"
  errors:
    not_found: Not found
```

```yaml
# config/locales/fr.yml
fr:
  app:
    welcome: Bienvenue
    greeting: "Bonjour, {name} !"
  errors:
    not_found: Introuvable
```

Resolution falls back to `en` when the active locale has no entry, and finally returns the literal key (e.g. `"app.welcome"`) so typos surface during development.

### I18n.translate(key, locale_or_values?, values?)

Translates a key against the auto-loaded locale tree.

**Parameters:**
- `key` (String) — dotted lookup path (e.g. `"app.welcome"`).
- 2nd arg — optional locale override (String) **or** interpolation values (Hash).
- 3rd arg — optional interpolation values (Hash) when an explicit locale was passed.

Placeholders inside translated strings use `{name}` syntax. Unknown placeholders are left intact so missing data is visible while iterating.

**Returns:** String — the translated text, or the key itself if no translation resolves.

**Example:**
```soli
I18n.translate("app.welcome")                          # "Welcome"
I18n.translate("app.welcome", "fr")                    # "Bienvenue"
I18n.translate("app.greeting", { name: "Alice" })      # "Hello, Alice!"
I18n.translate("app.greeting", "fr", { name: "Alice" }) # "Bonjour, Alice !"
```

### I18n.plural(key, count, locale_or_values?, values?)

Picks the matching plural form for a count, by the **CLDR** plural category of
that count *in that language* — `<key>_zero`, `_one`, `_two`, `_few`, `_many` or
`_other`. Each language uses the categories it has: English has `_one` and
`_other` (0 is `_other`); French has no zero category, so 0 and 1 are both
`_one` — « 0 article »; Russian and Polish use `_few` and `_many`; Arabic uses
all six; Japanese and Chinese only `_other`.

Two conveniences on top: a `_zero` key is honoured for a count of 0 in any
language when you write one, and a category your file does not declare falls
back to `_other` in the same locale before any other locale is consulted.

The same locale-or-values disambiguation as `translate` applies. `count` is
auto-injected into the interpolation values, so messages can reference
`{count}` directly.

```yaml
# config/locales/en.yml
en:
  items_zero: No items
  items_one: One item
  items_other: "{count} items"
```

```soli
I18n.plural("items", 0)   # "No items"
I18n.plural("items", 1)   # "One item"
I18n.plural("items", 5)   # "5 items"
```

### I18n.format_number(number, locale?)

Formats a number according to locale conventions.

**Parameters:**
- `number` (Int|Float) - Number to format
- `locale` (String, optional) - Override locale

**Returns:** String

**Example:**
```soli
I18n.set_locale("en")
I18n.format_number(1234.56)  # "1234.56"

I18n.set_locale("fr")
I18n.format_number(1234.56)  # "1234,56"
```

### I18n.format_currency(amount, currency, locale?)

Formats a currency amount.

**Parameters:**
- `amount` (Int|Float) - Amount
- `currency` (String) - Currency code (USD, EUR, GBP, JPY)
- `locale` (String, optional) - Override locale

**Returns:** String

**Example:**
```soli
I18n.format_currency(1234.56, "USD", "en")  # "$1,234.56"
I18n.format_currency(1234.56, "EUR", "fr")  # "1.234,56"
```

### I18n.format_date(timestamp, locale?)

Formats a date according to locale conventions.

**Parameters:**
- `timestamp` (Int) - Unix timestamp
- `locale` (String, optional) - Override locale

**Returns:** String

**Example:**
```soli
I18n.format_date(ts, "en")  # "01/15/2024"
I18n.format_date(ts, "fr")  # "15/01/2024"
I18n.format_date(ts, "de")  # "15.01.2024"
```

### I18n.cache_table(locale, table)

Stashes a translation `table` (a hash) in a per-worker-thread cache, keyed by `locale`, and returns it. Built for app-level i18n where each locale's table is produced by an expensive call (e.g. a view helper that returns a large hash literal). View helpers run in an isolated per-thread environment with nowhere to memoize, so this gives them a place to build the table once per thread instead of on every lookup.

The cache is thread-local and cleared automatically when view helpers hot-reload (`--dev`), so editing a translation file takes effect on the next render.

Pass the cached table straight to `I18n.translate` or `I18n.plural` as their last argument: it is read in place, not copied, and whether it is a legacy flat table (every key dotted, like `"fr.greeting"`) is decided once, when it is cached. Treat it as read-only: a key added later is not reclassified.

**Parameters:**
- `locale` (String) - Cache key (a locale code).
- `table` (Hash) - The translation table to store.

**Returns:** Hash - the same `table`, so you can `return I18n.cache_table(locale, build())` in one line.

**Example:**
```soli
def locale_table(locale)
    cached = I18n.cached_table(locale)
    return cached unless cached.nil?
    I18n.cache_table(locale, build_table(locale))  # built once per thread
end
```

### I18n.cached_table(locale)

Returns the table previously stored for `locale` via `I18n.cache_table`, or `null` if nothing has been cached yet on the current thread. The returned hash shares the cache's storage — treat it as read-only.

**Parameters:**
- `locale` (String) - Cache key (a locale code).

**Returns:** Hash, or `null` on a miss.

**Example:**
```soli
I18n.cache_table("fr", { "greeting": "Bonjour" })
I18n.cached_table("fr")   # { "greeting": "Bonjour" }
I18n.cached_table("ja")   # null  (nothing cached for "ja" yet)
```

---

## Control Flow

### break

Exits the innermost enclosing loop immediately. Works in both `while` and `for`
loops, and supports postfix conditions (`break if cond` / `break unless cond`).

`break` propagates out of nested blocks, `if` branches and `try`/`catch` — a
`finally` block still runs before the loop exits. A `break` inside a lambda or
function body does **not** break an outer loop.

In a block given to an iterator (`each`, `map`, `times`, `Xml.each`…), `break`
outside any loop of the block's own stops the iterator, which answers `nil`, as
in Ruby. In a block passed to your own `def`, it makes that `def` return `nil`.

```soli
found = nil
[5, 8, 13].each do |x|
  if x > 6
    found = x
    break        # stops the each: found is 8
  end
end
```

**Example:**
```soli
for i in range(0, 10)
  break if i == 5
  println(i)
end
# prints: 0, 1, 2, 3, 4

# Also valid inside `while`, and out of nested blocks
idx = 0
while true
  if items[idx].nil?
    break
  end
  idx = idx + 1
end
```

### next

Skips to the next iteration of a loop. In a block, it is done with this element.

**Example:**
```soli
for i in range(0, 5)
  if i == 2
    next
  end
  println(i)
end
# prints: 0, 1, 3, 4
```

`next value` gives the block's value for that element, `nil` without one. A
loop evaluates the value and drops it:

```soli
[1, 2, 3].map do |n|
  next 0 if n == 2

  n * 10
end
# [10, 0, 30]
```

`next` also stands where a value is read: an arm of a `match`, a branch of
`? :`, the right side of `||`, `&&` or `??`.

```soli
for row in rows
  email = row["email"] || next
  kind = match row["kind"] { "bot" => next, other => other }
  print("#{email}: #{kind}")
end
```

It takes one value, on the same line: `next [key, value]` for two. The space
matters before a bracket or a sign: `next[0]` and `next - 1` read a variable
called `next`.

### await

Awaits an asynchronous operation (used internally for async HTTP).

---

## Cache Functions

Persistent caching backed by SoliKV with automatic TTL expiration. Data persists across restarts and is shared between server instances. All cache keys are prefixed with `soli:cache:` to isolate them from other KV data.

**Configuration:** Set `SOLIKV_RESP_HOST` (default: `localhost`), `SOLIKV_RESP_PORT` (default: `6380`), and optionally `SOLIKV_TOKEN` in your `.env` file, or use `Cache.configure(host, token?)`.

### Cache.set(key, value, ttl_seconds?)

Stores a value in the cache.

**Parameters:**
- `key` (String) - Cache key
- `value` (Any) - Value to cache (JSON serialized)
- `ttl_seconds` (Int, optional) - Time to live in seconds (default: 3600)

**Returns:** null

### Cache.get(key)

Retrieves a value from the cache.

**Parameters:**
- `key` (String) - Cache key

**Returns:** Any|null - Cached value or null if not found/expired

### Cache.delete(key)

Removes a value from the cache.

**Returns:** Bool - true if key was removed

### Cache.has(key)

Checks if a key exists in the cache.

**Returns:** Bool

### Cache.clear

Removes all cache entries (only keys with the `soli:cache:` prefix).

**Returns:** null

### Cache.clear_expired()

No-op. SoliKV handles TTL expiration automatically.

**Returns:** null

### Cache.keys

Returns all cache keys (prefix stripped).

**Returns:** Array

### Cache.size

Returns the number of cache entries.

**Returns:** Int

### Cache.ttl(key)

Gets the remaining TTL for a key in seconds.

**Returns:** Int|null

### Cache.touch(key, ttl)

Sets or updates the TTL for an existing key.

**Returns:** Bool

### Cache.configure(host, token?)

Programmatically configure the SoliKV connection.

**Parameters:**
- `host` (String) - SoliKV URL
- `token` (String, optional) - Bearer token

**Returns:** null

### Cache.fetch(key, ttl?) do...end

Cache-aside pattern: returns cached value on hit, or executes the block on miss, caches and returns the result. A key that holds `nil` is a hit. A TTL that is not a positive Int raises.

**Parameters:**
- `key` (String) - Cache key
- `ttl` (Int, optional) - Time to live in seconds (default: 3600)
- `do...end` - Block to execute on cache miss

**Returns:** Any - Cached value or block result

```soli
# Basic usage
user = Cache.fetch("user:123") do
    User.find(123)
end

# With TTL (5 minutes)
user = Cache.fetch("user:123", 300) do
    User.find(123)
end

# Without block — acts like Cache.get()
user = Cache.fetch("user:123")
```

---

## KV Class

Full-featured key-value store backed by SoliKV. Supports strings, counters, lists, sets, hashes, sorted sets, bitmaps, and HyperLogLog with Redis-compatible commands. Unlike Cache, KV operates on raw keys without any prefix.

**Configuration:** Same as Cache — `SOLIKV_RESP_HOST`, `SOLIKV_RESP_PORT`, `SOLIKV_TOKEN`, or `KV.configure(host, token?)`.

### Basic Operations

- **KV.set(key, value, ttl?)** — Store a value. Optional TTL in seconds, a positive Int: anything else raises. Returns null.
- **KV.get(key)** — Retrieve a value. Returns null if missing.
- **KV.delete(key)** — Delete a key. Returns Bool.
- **KV.exists(key)** — Check if key exists. Returns Bool.
- **KV.keys(pattern?)** — List keys matching glob pattern (default `"*"`). Returns Array. **Denied by default** — set `SOLI_KV_ALLOW_ADMIN=1` to enable (see [Admin denylist](#admin-denylist)).
- **KV.type(key)** — Get the type of a key. Returns String.
- **KV.rename(key, newkey)** — Rename a key.

### Strings

- **KV.setnx(key, value)** — Set only if the key does not exist. Returns Bool (true if set).
- **KV.getset(key, value)** — Set a new value and return the previous one (or nil).
- **KV.getdel(key)** — Get a value and delete the key in one step. Returns the value or nil.
- **KV.append(key, value)** — Append to a string value. Returns the new length.
- **KV.strlen(key)** — Length of the string value. Returns Int.
- **KV.mget(...keys)** — Get many values at once. Returns an Array (nil for missing keys).
- **KV.mset(key, value, ...)** — Set many key/value pairs atomically. Returns nil.

### TTL Operations

- **KV.ttl(key)** — Remaining TTL in seconds, or null.
- **KV.expire(key, seconds)** — Set TTL on existing key. Returns Bool.
- **KV.pexpire(key, milliseconds)** — Set TTL in milliseconds. Returns Bool.
- **KV.expireat(key, unix_timestamp)** — Expire at an absolute Unix time (seconds). Returns Bool.
- **KV.pttl(key)** — Remaining TTL in milliseconds, or null.
- **KV.persist(key)** — Remove TTL. Returns Bool.
- **KV.touch(...keys)** — Update last-access time. Returns the number of keys that existed.
- **KV.unlink(...keys)** — Delete keys without blocking. Returns the number removed.

### Counters

- **KV.incr(key)** / **KV.decr(key)** — Increment/decrement by 1. Returns new value.
- **KV.incrby(key, amount)** / **KV.decrby(key, amount)** — Increment/decrement by amount. Returns new value.
- **KV.incrbyfloat(key, amount)** — Increment by a floating-point amount. Returns the new value as Float.

### Lists

- **KV.lpush(key, ...values)** / **KV.rpush(key, ...values)** — Push to head/tail. Returns new length.
- **KV.lpop(key)** / **KV.rpop(key)** — Pop from head/tail.
- **KV.lrange(key, start, stop)** — Get range of elements (use `0, -1` for all).
- **KV.llen(key)** — List length.
- **KV.lindex(key, index)** — Element at index (negative counts from the tail). Returns the element or nil.
- **KV.lset(key, index, value)** — Set the element at index. Returns nil.
- **KV.lrem(key, count, value)** — Remove `count` occurrences of `value`. Returns the number removed.
- **KV.ltrim(key, start, stop)** — Trim the list to the given range. Returns nil.
- **KV.rpoplpush(source, dest)** — Pop from `source`'s tail and push to `dest`'s head. Returns the moved element or nil.

### Sets

- **KV.sadd(key, ...members)** / **KV.srem(key, ...members)** — Add/remove set members.
- **KV.smembers(key)** — All members.
- **KV.sismember(key, member)** — Check membership. Returns Bool.
- **KV.smismember(key, ...members)** — Check several members at once. Returns an Array of Bool.
- **KV.scard(key)** — Set cardinality.
- **KV.spop(key, count?)** — Remove and return a random member (or an Array if `count` is given).
- **KV.srandmember(key, count?)** — Return a random member without removing it (or an Array if `count` is given).
- **KV.sinter(...keys)** / **KV.sunion(...keys)** / **KV.sdiff(...keys)** — Intersection / union / difference of sets. Return an Array.
- **KV.smove(source, dest, member)** — Move a member between sets. Returns Bool.

### Hashes

- **KV.hset(key, field, value)** — Set hash field.
- **KV.hsetnx(key, field, value)** — Set a field only if it doesn't exist. Returns Bool.
- **KV.hget(key, field)** — Get hash field.
- **KV.hmget(key, ...fields)** — Get several fields. Returns an Array (nil for missing fields).
- **KV.hgetall(key)** — Get all fields as a Hash.
- **KV.hvals(key)** — All field values. Returns an Array.
- **KV.hdel(key, ...fields)** — Delete fields.
- **KV.hexists(key, field)** — Check field existence. Returns Bool.
- **KV.hkeys(key)** — All field names.
- **KV.hlen(key)** — Number of fields.
- **KV.hincrby(key, field, amount)** — Increment a field by an integer amount. Returns the new value.
- **KV.hincrbyfloat(key, field, amount)** — Increment a field by a floating-point amount. Returns the new value as Float.

### Sorted Sets

Sorted sets keep members ordered by an associated floating-point **score** — ideal for leaderboards, priority queues, and time-ordered feeds.

- **KV.zadd(key, score, member, ...)** — Add one or more score/member pairs. Returns the number of new members.
- **KV.zrem(key, ...members)** — Remove members. Returns the number removed.
- **KV.zscore(key, member)** — Score of a member as Float (or nil).
- **KV.zincrby(key, amount, member)** — Increment a member's score. Returns the new score as Float.
- **KV.zrank(key, member)** / **KV.zrevrank(key, member)** — Rank (0-based) ascending / descending, or nil.
- **KV.zcard(key)** — Number of members.
- **KV.zcount(key, min, max)** — Number of members with score in `[min, max]`.
- **KV.zrange(key, start, stop, with_scores?)** / **KV.zrevrange(key, start, stop, with_scores?)** — Members by rank, ascending / descending. Pass `true` for `with_scores` to interleave scores. Returns an Array.
- **KV.zrangebyscore(key, min, max)** — Members with score in `[min, max]`. Returns an Array.

```soli
# A simple leaderboard
KV.zadd("scores", 100, "alice", 80, "bob", 120, "carol")
KV.zincrby("scores", 25, "bob")             # bob now 105
KV.zrevrange("scores", 0, 2, true)          # top 3 with scores
KV.zrank("scores", "carol")                 # ascending rank
```

### Bitmaps

- **KV.setbit(key, offset, value)** — Set the bit at `offset` to 0 or 1. Returns the previous bit.
- **KV.getbit(key, offset)** — Get the bit at `offset`. Returns 0 or 1.
- **KV.bitcount(key)** — Number of set bits. Returns Int.

### HyperLogLog

A HyperLogLog estimates the number of *distinct* items in a stream (its
**cardinality**) using a fixed ~12 KB sketch — no matter whether you add a hundred
items or a hundred million. It trades a small, bounded error (~0.81% standard error)
for memory that stays constant. Reach for it to count unique visitors, IP addresses,
search terms, or events at scale, where an exact `Set` would grow without bound.

- **KV.pfadd(key, ...elements)** — Add one or more elements to the HLL at `key`
  (created on first use). Returns `1` if the estimate likely changed, else `0`.
- **KV.pfcount(key, ...keys)** — Estimated cardinality. Pass several keys to get the
  cardinality of their **union** without modifying any of them.
- **KV.pfmerge(destkey, ...sourcekeys)** — Merge the source HLLs into `destkey`
  (the union). Returns nil.

```soli
# Count unique visitors for the day without storing every id
KV.pfadd("visitors:2026-06-24", "alice", "bob", "alice")
KV.pfadd("visitors:2026-06-24", "carol")
KV.pfcount("visitors:2026-06-24")            # => ~3 (an estimate, not exact)

# Union several days into a rolling total
KV.pfmerge("visitors:week", "visitors:2026-06-23", "visitors:2026-06-24")
KV.pfcount("visitors:week")                  # => ~unique across both days

# Or estimate the union on the fly, without writing a merged key
KV.pfcount("visitors:2026-06-23", "visitors:2026-06-24")
```

> The count is a probabilistic **estimate** (~0.81% standard error), not an exact
> figure — use it when "roughly how many uniques" is good enough and memory matters.

### Server

- **KV.ping** — Check connectivity.
- **KV.dbsize** — Total number of keys.
- **KV.flushdb** — Delete all keys. **Denied by default** (see [Admin denylist](#admin-denylist)).
- **KV.cmd(...args)** — Run any raw SoliKV command. The first argument is the command verb, which is filtered through the [admin denylist](#admin-denylist).
- **KV.configure(host, token?)** — Configure connection.

### Admin Denylist

`KV.cmd`, `KV.flushdb`, and `KV.keys` refuse destructive or keyspace-wide commands by default. The verb is matched (case-insensitive) against:

```
FLUSHALL  FLUSHDB  KEYS  SCAN
CONFIG  DEBUG  SHUTDOWN  MONITOR  CLIENT
SLAVEOF  REPLICAOF  BGREWRITEAOF  BGSAVE  SAVE
CLUSTER  FAILOVER  RESET  ACL
SCRIPT  EVAL  EVALSHA  FUNCTION
```

A blocked call returns an error rather than running the command. To enable raw admin access, set `SOLI_KV_ALLOW_ADMIN=1` (or `true` / `yes`) in the environment of the process that needs it. Only do this on a privately-deployed admin process — a worker reachable from user traffic should leave this unset, so that a controller bug or template injection cannot reach `KV.cmd("FLUSHALL")`.

---

## ES Class

The driver for [es](https://es.solisoft.net), a Kafka-shaped event log in one binary: topics with partitions, consumer groups, idempotent producers. Produce, consume and ping go over es's **binary protocol** when `ES_BINARY` names its listener — one long-lived connection per worker, raw bytes, no JSON — and over its HTTP API otherwise. Topics and consumer groups exist only on the HTTP API, and go there.

To send domain events to a topic, subscribe a stream rather than calling
`ES.emit` yourself: `subscribe(OrderPaid, {"stream": "billing", "key": "number"})`
appends each committed event through the job outbox, and
`EventStream.consume(topic, {"group": …})` publishes another service's events
to this application's subscribers — see
[Domain events → Streaming to ES](/docs/database/domain-events#streams).

**Configuration** (per application, like `KV`):

| Variable | Meaning | Default |
|---|---|---|
| `ES_BROKER` | The broker's HTTP address | `http://127.0.0.1:9000` |
| `ES_BINARY` | `host:port` of its binary listener (`es-broker --bind-binary`); unset, everything goes over HTTP | unset |
| `ES_AUTH` | Bearer token, when the broker runs with `--auth required` | unset |
| `ES_GZIP` | `1` to ask for gzip frames on the binary protocol | off |
| `ES_CA_FILE` | PEM file of the CA that signed the broker's certificate, for a private CA | public roots |
| `ES_TIMEOUT` | Seconds before a request gives up | `30` |

`ES_BROKER` and `ES_AUTH` are the names the `es` CLI reads. With an `https://` broker, the binary protocol uses TLS too, as the broker does. `ES.configure({"url": …, "binary": …, "token": …, "gzip": …, "ca_file": …, "timeout": …})` changes them at run time and drops the open connections; `ES.config()` returns them, with `"token_set"` in place of the token and `"transport"` (`"binary"` or `"http"`).

### Producing

- **ES.emit(topic, key, value, options?)** — Append one record. `value` is sent as it is when it is a String and as JSON otherwise; `key` may be `nil`. Options: `"partition"`, `"producer_id"`, `"sequence"`. Returns `{"partition", "offset", "duplicate"}`.
- **ES.produce(topic, records, options?)** — Append several records in one request. A record is a String, or a Hash with `"value"` and optionally `"key"`, `"partition"`, `"sequence"` — so a Hash payload is wrapped: `[{"value": {"n": 1}}]`, as a bare `{"n": 1}` is read as a record and refused. Option: `"producer_id"`. Returns one result per record, in order.

Records with the same key land in the same partition, which is how per-key ordering is kept. With a `producer_id`, every record needs a `sequence`, strictly increasing per producer and partition; a retry of an acknowledged record returns its original offset with `"duplicate": true` instead of appending it twice.

```soli
# POST /orders
def create(req)
  @order = Order.create(permit(params, {"total": true}))
  ES.emit("orders", @order.user_id.to_s, {"event": "order.created", "order_id": @order.id})
  redirect(order_path(@order))
end
```

### Consuming

- **ES.consume(topic, partition, offset, options?)** — Read from an offset. Options: `"max_records"` (100), `"max_bytes"` (1 MiB), `"encoding"`. Returns `{"records", "next_offset", "high_watermark"}`; each record is `{"partition", "offset", "timestamp_ms", "key", "value"}`, `key` `nil` when the record has none.
- **ES.group_consume(group, topic, partition, options?)** — Read from the group's committed offset. Same options and result.
- **ES.commit(group, topic, partition, offset)** — Record the group's position. Returns `true`.
- **ES.offsets(group)** — The group's committed offsets: `{"orders": {0: 12, 1: 40}}`.

Values are UTF-8 text, as Soli strings are. A record that is not — written by another client over the binary protocol — comes back with its invalid bytes replaced, unless you ask for `{"encoding": "base64"}`, which returns keys and values base64-encoded.

A drain that resumes where it stopped, committing after the records are handled (at-least-once):

```soli
def drain(group, topic, partition)
  while true
    page = ES.group_consume(group, topic, partition, {"max_records": 500})
    break if page["records"].length == 0

    page["records"].each { |record| handle(JSON.parse(record["value"])) }
    ES.commit(group, topic, partition, page["next_offset"])
  end
end
```

### Consumer groups

- **ES.join(group, topics, member_id?)** — Join, and get partitions to read: `{"member_id", "generation", "assignment": [{"topic", "partition"}]}`. Pass the `member_id` back when re-joining.
- **ES.heartbeat(group, member_id, generation)** — `{"status": "ok"}`, or `"rebalance_required"` / `"unknown_member"`: stop, and join again.
- **ES.assignment(group, member_id)** — The current assignment.
- **ES.leave(group, member_id)** — Leave, so the broker rebalances at once instead of waiting for the heartbeat to time out. Returns `true`.

### Topics

- **ES.topics** — Topic names.
- **ES.create_topic(name, options?)** — Options: `"partitions"` (1), `"retention_ms"`, `"retention_bytes"`, `"cleanup_policy"` (`"delete"`, `"compact"`, `"compact,delete"`), `"segment_bytes"`, `"tombstone_retention_ms"`. Returns `{"name", "partitions"}`.
- **ES.topic(name)** — Partitions (start and end offsets, sizes) and configuration.
- **ES.topic_config(name)**, **ES.update_topic_config(name, patch)** — Read and change the configuration (same keys as `create_topic`, without `"partitions"`).
- **ES.delete_topic(name)** — Needs an admin key.
- **ES.ping** — `true`, or raises if the broker does not answer.

### Errors

Every failure raises, naming the call: `ES.consume: topic 'orders' not found (404)`, `ES.emit: cannot connect to the es binary listener at 127.0.0.1:9001: Connection refused`, `ES.produce: the token was refused — check ES_AUTH`. An unknown option key raises too. A produce whose connection breaks is not retried, since the broker may have appended before the break; use a `producer_id` to make retries safe.

### Performance

Measured on a Ryzen 9 9950X with the broker and a single-threaded Soli script pinned to separate cores, broker fsyncing every 1 000 records; median of 3 runs:

| | binary | HTTP |
|---|---:|---:|
| `ES.emit`, one record per call | 51 200 /s (19.5 µs) | 37 700 /s (26.5 µs) |
| `ES.produce`, 100 records per call | 774 000 records/s | 521 000 records/s |
| `ES.consume`, 1 000 records per page | 1.40 M records/s | 1.15 M records/s |

The binary protocol is 1.2–1.5× faster from Soli, and the rest is the broker: with its default fsync after every record, `ES.emit` falls to 18 600/s (binary) and 16 200/s (HTTP). Batch with `ES.produce` when you can.

## RateLimiter Class

Sliding window rate limiter for API protection and abuse prevention.

### Constructor

**RateLimiter(key, limit, window_seconds)**

Creates a new rate limiter instance for the given key.

**Parameters:**
- `key` (String) - Rate limit key (e.g., "ip:192.168.1.1" or "user:123")
- `limit` (Int) - Maximum requests allowed in the window
- `window_seconds` (Int) - Time window in seconds

**Example:**
```soli
# Create a rate limiter for API access
limiter = RateLimiter("api:user123", 100, 60)
```

### Instance Methods

**limiter.allowed()**

Checks if a request is allowed under the rate limit.

**Returns:** Bool - true if allowed, false if rate limited

**Example:**
```soli
limiter = RateLimiter("ip:" + req["headers"]["X-Forwarded-For"], 100, 60)
if !limiter.allowed()
  return { "status": 429, "body": "Too Many Requests" }
end
```

**limiter.throttle()**

Returns the number of seconds until the next request is allowed. It only reads:
unlike `allowed()`, it does not count as a request, so it can be called to decide
what to show without spending an attempt.

**Returns:** Int - Seconds to wait (0 if allowed immediately)

**limiter.status()**

Gets detailed rate limit status.

**Returns:** Hash with keys:
- `allowed` (Bool) - Whether request is allowed
- `remaining` (Int) - Requests remaining in window
- `reset_in` (Int) - Seconds until limit resets
- `limit` (Int) - The limit
- `window` (Int) - The window in seconds

**Example:**
```soli
limiter = RateLimiter("api:" + api_key, 1000, 3600)
status = limiter.status()
println("Remaining: " + str(status["remaining"]) + "/" + str(status["limit"]))
```

**limiter.headers()**

Generates rate limit headers for HTTP responses.

**Returns:** Hash with:
- `X-RateLimit-Limit` - Total limit
- `X-RateLimit-Remaining` - Requests remaining
- `X-RateLimit-Reset` - Seconds until the window resets, rounded up

**limiter.reset()**

Resets the rate limit for this instance's key.

**Returns:** Bool - true on success

### Static Methods

**RateLimiter.reset_all()**

Resets all rate limit counters of the application.

**Returns:** Bool

**RateLimiter.cleanup()**

Cleans up expired rate limit entries.

**Returns:** Bool

### Several processes

Every worker of a process counts the same limit. Several processes (instances
behind a balancer, or the old and the new one during a deploy) count it together
when the sessions are in SoliDB or SoliKV: the counters live beside them, and
survive a restart. Nothing to set.

With sessions in memory, on disk or in a cookie, each process counts alone: a
client gets the limit once per process, and again after a restart. Name a store
to change that:

```bash
SOLI_RATE_LIMIT_STORE=solidb   # SOLI_SOLIDB_HOST, SOLI_SOLIDB_DATABASE and the credentials
SOLI_RATE_LIMIT_STORE=solikv   # SOLI_SOLIKV_HOST, SOLI_SOLIKV_PORT, SOLI_SOLIKV_TOKEN
SOLI_RATE_LIMIT_STORE=memory   # one count per process, whatever the sessions use
```

- A shared limit asks the store twice per `allowed()`, once per `throttle()`,
  `status()` or `headers()`. A spent budget is refused without asking for up to a
  second. `memory` avoids that cost for a limiter in front of every request.
- A request counts for its window, plus up to a sixtieth of it.
- When the store does not answer, nobody is refused for it: the process counts
  alone for 10 seconds, says so in the log, then asks again.
- Applications that share a store do not share a budget: the counters carry the
  `name` of `soli.toml`. Keys are stored hashed.
- Specs count in memory (`APP_ENV=test`) unless the variable is set.

### Helper Functions

**rate_limiter_from_ip(req, limit, window_seconds)**

Creates a RateLimiter instance keyed on the client IP address.

**Parameters:**
- `req` (Hash) - Request hash
- `limit` (Int) - Maximum requests allowed
- `window_seconds` (Int, optional) - Time window in seconds (default: 60)

**Returns:** RateLimiter instance

The address comes from the TCP peer (`remote_addr`). `X-Forwarded-For` is
consulted **only** when `enable_trust_proxy()` / `SOLI_TRUST_PROXY` is on —
on a directly-exposed app the client controls that header, so trusting it
would let a rotating value defeat the limiter entirely.

The bucket key is the address with the limit and the window
(`ip:<addr>:<limit>:<window>`), with no per-route component. Two call sites
with the same limit and window therefore share one budget: the scaffolded auth
controllers rely on this, so `AUTH_ATTEMPTS_PER_IP` is the total across
sign-in, sign-up and reset rather than that many each. Two call sites with
different limits each get their own — before, they shared one bucket, which
kept the limit of whichever ran first, so a generous API limiter could raise
the budget of the sign-in form. When you want a separate budget per action
with the same limit, build the key yourself with
`RateLimiter("login:" + key, limit, window)`.

---

## Security Headers Functions

Automatic security header injection for HTTP responses.

> **SEC-056: on by default in production.** As of v0.6x, security headers are enabled out of the box: every response carries `X-Frame-Options: SAMEORIGIN` and `X-Content-Type-Options: nosniff` even without an explicit preset call. `--dev` mode flips them off so the dev bar's inline scripts and the dev REPL aren't second-guessed by a CSP the operator didn't choose.
>
> The `secure_headers()` preset now also sets HSTS (1-year `max-age` + `includeSubDomains`); `secure_headers_strict()` keeps its tighter `DENY` + CSP defaults.

### enable_security_headers()

Enables automatic security header injection on all responses. **Already on by default in production** (SEC-056); call this only to re-enable headers you previously disabled.

**Returns:** Bool

### disable_security_headers()

Disables automatic security header injection. Use to opt out of the default-on behavior — for example, if you serve only API endpoints behind a proxy that already sets all hardening headers.

**Returns:** Bool

### security_headers_enabled()

Checks if security headers are enabled.

**Returns:** Bool

### set_csp(policy, report_only?)

Sets the Content-Security-Policy header.

**Parameters:**
- `policy` (String) - CSP policy string
- `report_only` (Bool, optional) - Use Content-Security-Policy-Report-Only

**Example:**
```soli
set_csp("default-src 'self'; script-src 'self' 'unsafe-inline'")
```

### set_csp_default_src(...sources)

Builds a CSP header with default-src directive.

**Parameters:**
- `sources` (String...) - CSP source values

**Example:**
```soli
set_csp_default_src("'self'", "'https://trusted-cdn.com'")
# Generates: default-src 'self' 'https://trusted-cdn.com'
```

### set_hsts(max_age, include_subdomains?, preload?)

Sets the Strict-Transport-Security header.

**Parameters:**
- `max_age` (Int) - Max age in seconds
- `include_subdomains` (Bool, optional) - Include subdomains flag (default: true)
- `preload` (Bool, optional) - Add preload directive (default: false)

**Example:**
```soli
set_hsts(31536000, true, false)  # 1 year, include subdomains
```

### prevent_clickjacking()

Sets X-Frame-Options: DENY to prevent clickjacking.

### allow_same_origin_frames()

Sets X-Frame-Options: SAMEORIGIN to allow same-origin framing.

### set_xss_protection(mode)

Sets the X-XSS-Protection header.

**Parameters:**
- `mode` (String) - Protection mode (e.g., "block", "report=...")

### set_content_type_options()

Sets X-Content-Type-Options: nosniff to prevent MIME type sniffing.

### set_referrer_policy(policy)

Sets the Referrer-Policy header.

**Parameters:**
- `policy` (String) - Policy value (e.g., "strict-origin-when-cross-origin")

### set_permissions_policy(policy)

Sets the Permissions-Policy header.

**Parameters:**
- `policy` (String) - Policy string

### set_coep(policy)

Sets the Cross-Origin-Embedder-Policy header.

**Parameters:**
- `policy` (String) - Policy (e.g., "require-corp")

### set_coop(policy)

Sets the Cross-Origin-Opener-Policy header.

**Parameters:**
- `policy` (String) - Policy (e.g., "same-origin")

### set_corp(policy)

Sets the Cross-Origin-Resource-Policy header.

**Parameters:**
- `policy` (String) - Policy (e.g., "same-site")

### secure_headers()

Applies the recommended security headers for web apps: `X-Frame-Options: SAMEORIGIN`, `X-Content-Type-Options: nosniff`, `Referrer-Policy: strict-origin-when-cross-origin`, a tight `Permissions-Policy` (no geolocation/microphone/camera), **and HSTS with a 1-year `max-age` + `includeSubDomains`** (SEC-056).

### secure_headers_basic()

Applies basic security headers (X-Frame-Options, X-Content-Type-Options).

### secure_headers_strict()

Applies strict security headers including HSTS, a same-origin CSP, `X-Frame-Options: DENY`, and Cross-Origin-Embedder-Policy.

### secure_headers_api()

Applies minimal security headers suitable for JSON APIs.

### reset_security_headers()

Resets all security header configuration.

### get_security_headers()

Gets the current security headers configuration.

**Returns:** Hash - Current security headers

---

## Trust Proxy

Controls whether the server honors `X-Forwarded-Proto` and `X-Forwarded-Host`
on incoming requests. These headers govern two security-sensitive decisions:

- The `Secure` flag on the session cookie (set when the request scheme is
  `https`).
- The host portion of `*_url` named-route helpers (used to build absolute
  URLs in emails, redirects, etc.).

**By default, trust-proxy is OFF.** A request reaching the Soli process
directly cannot influence either decision via these headers — the cookie
`Secure` flag stays off and `*_url` falls back to the `Host` header.
This is the safe default for a directly-exposed deployment.

Enable trust-proxy only when your deployment terminates TLS at a trusted
proxy hop (Caddy, nginx, ALB, etc.) **and** that proxy is configured to
strip inbound `X-Forwarded-*` headers from clients before adding its own.

### enable_trust_proxy()

Enables honoring of `X-Forwarded-Proto`, `X-Forwarded-Host` and
`X-Forwarded-For`. Off by default, including in apps created by `soli new`.

Only call it when a proxy you control sits in front of the app and rewrites
those headers. On a directly-exposed app, any client can send them, which
downgrades the CSRF and origin checks, flips the cookie `Secure` flag, aims
`*_url` helpers at a host of the attacker's choosing, and gives every request a
fresh identity so per-IP rate limits (the login throttle included) never trip.

**Returns:** Bool

**Example:**
```soli
# config/application.sl
enable_trust_proxy()
```

Name the hops you trust as well, so the headers are honoured only for requests
that really came from them:

```bash
SOLI_TRUSTED_PROXIES=10.0.0.0/8,127.0.0.1,::1
```

Entries are IPs or CIDR blocks, comma-separated. With the list set, a client
that reaches the app directly is not trusted even while the flag is on; unset,
every peer is trusted once the flag is on.

### disable_trust_proxy()

Restores the safe default: ignore `X-Forwarded-*` headers.

**Returns:** Bool

### trust_proxy_enabled()

Returns whether trust-proxy is currently on.

**Returns:** Bool

### `SOLI_TRUST_PROXY` environment variable

The startup default can also come from the environment. Truthy values
(`1`, `true`, `yes`, case-insensitive) flip the gate on; the function calls
still override at runtime.

```bash
# .env.production
SOLI_TRUST_PROXY=1
```

---

## Request Body Limit

Caps the size of incoming request bodies to prevent memory-exhaustion DoS.
The cap applies to every non-GET/HEAD request: the server short-circuits to
**413 Payload Too Large** either via the `Content-Length` header (no bytes
read) or mid-stream once the running total crosses the limit (catches
chunked uploads that don't declare a length).

The default limit is **8 MiB** (8 × 1024 × 1024 bytes). Apps that accept
larger uploads — e.g. document upload, image processing — should raise it
explicitly, ideally only on routes that need it (via per-action checks)
rather than globally.

### set_max_body_size(bytes)

Sets the maximum buffered request body size, in bytes.

**Parameters:**
- `bytes` (Int) - New limit in bytes (must be non-negative)

**Returns:** Int - the value just set

**Example:**
```soli
# config/application.sl
set_max_body_size(32 * 1024 * 1024)  # 32 MiB cap for file uploads
```

### max_body_size()

Returns the current limit in bytes.

**Returns:** Int

### `SOLI_MAX_BODY_SIZE` environment variable

The startup default can also come from the environment. Value is the limit
in bytes; non-numeric or negative values are ignored and the 8 MiB default
stands.

```bash
# .env.production
SOLI_MAX_BODY_SIZE=33554432   # 32 MiB
```

---

## File Upload Functions

Parse multipart form data and upload files to SolidB.

### parse_multipart(req)

Parses multipart/form-data from a request.

**Parameters:**
- `req` (Hash) - Request hash with body and headers

**Returns:** Array - Array of file hashes, each containing:
- `filename` (String) - Original filename
- `content_type` (String) - MIME type
- `size` (Int) - File size in bytes
- `data_base64` (String) - File content as base64
- `field_name` (String) - Form field name

**Example:**
```soli
files = parse_multipart(req)
for file in files
  println("Uploaded: " + file["filename"] + " (" + str(file["size"]) + " bytes)")
end
```

### upload_to_solidb(req, collection, field_name, solidb_addr)

Uploads a file from multipart form data to SolidB blob storage.

**Parameters:**
- `req` (Hash) - Request hash
- `collection` (String) - SolidB collection name
- `field_name` (String) - Form field name to upload
- `solidb_addr` (String) - SolidB server address

**Returns:** Hash with:
- `blob_id` (String) - Unique blob identifier
- `filename` (String) - Original filename
- `size` (Int) - File size
- `content_type` (String) - MIME type

**Example:**
```soli
result = upload_to_solidb(req, "uploads", "avatar", "localhost:5678")
if has_key(result, "blob_id")
  println("Uploaded: " + result["filename"])
  println("Blob ID: " + result["blob_id"])
end
```

### upload_all_to_solidb(req, collection, solidb_addr)

Uploads all files from multipart form data to SolidB.

**Parameters:**
- `req` (Hash) - Request hash
- `collection` (String) - SolidB collection name
- `solidb_addr` (String) - SolidB server address

**Returns:** Array - Array of result hashes (one per file, or error hash if failed)

### get_blob_url(collection, blob_id, base_url, expires_in?)

Generates a URL for downloading a blob.

**Parameters:**
- `collection` (String) - SolidB collection name
- `blob_id` (String) - Blob ID
- `base_url` (String) - Base URL for the SolidB server
- `expires_in` (Int, optional) - Expiration time in seconds (default: 3600)

**Returns:** String - Download URL

---

## SolidB Standalone Functions

Every `Solidb` client method also exists as a global function that takes the
instance as its first argument — `solidb_ping(db)`, `solidb_query(db, sdbql,
bindvars?)`, `solidb_auth(db, username, password)`, … — and behaves like the
method (`db.ping`, `db.query(...)`). Passing an address string instead raises
`solidb_<name>() must be called on a Solidb instance`.

```soli
db = Solidb(env("SOLIDB_HOST"), env("SOLIDB_DATABASE"))
db.auth(env("SOLIDB_USERNAME"), env("SOLIDB_PASSWORD"))
solidb_ping(db)                    # true
solidb_query(db, "RETURN 1")       # [1]
```

### solidb_connect(address)

The one string-addressed helper: connects to `address` **without
credentials** and pings it.

**Returns:** String - `"Connected (ping: …)"`. A server that requires
authentication answers 401 and the call raises (`Ping failed: HTTP 401 …`).

---

## SolidB Blob Methods

Methods on Solidb instances for storing and retrieving binary data.

### solidb.store_blob(collection, data_base64, filename, content_type)

Stores a file as a blob in SolidB.

**Parameters:**
- `collection` (String) - Collection name
- `data_base64` (String) - File content as base64
- `filename` (String) - Original filename
- `content_type` (String) - MIME type

**Returns:** String - Unique blob ID

**Example:**
```soli
db = Solidb("localhost:5678", "myapp")
blob_id = db.store_blob("avatars", image_data_base64, "photo.jpg", "image/jpeg")
```

### solidb.get_blob(collection, blob_id)

Retrieves a blob from SolidB.

**Parameters:**
- `collection` (String) - Collection name
- `blob_id` (String) - Blob ID

**Returns:** String - File content as base64

### solidb.get_blob_metadata(collection, blob_id)

Gets metadata for a blob without fetching the data.

**Parameters:**
- `collection` (String) - Collection name
- `blob_id` (String) - Blob ID

**Returns:** Hash with:
- `_key` (String) - Blob ID
- `filename` (String) - Original filename
- `content_type` (String) - MIME type
- `size` (Int) - File size in bytes
- `created_at` (String) - Creation timestamp

### solidb.blob_response(collection, blob_id, req, headers?, options?)

Answers a request with a blob **streamed** from SoliDB, with HTTP `Range`. Return its result from the action. Also callable as `solidb_blob_response(db, collection, blob_id, req, headers, options)`.

`get_blob` loads the whole payload, as base64, into the worker. That is fine for an avatar. For a podcast episode or a video it costs the file several times over per download, and every seek downloads the file again. `blob_response` does no I/O on the worker. The server fetches `GET /_api/blob/{db}/{collection}/{key}` itself, with the instance's credentials, and relays the body one chunk at a time as the client reads it. Memory stays at one chunk whatever the blob's size, and the worker is free as soon as the action returns.

- The client's `Range` is forwarded when it asks for one byte range (`bytes=a-b`, `bytes=a-`, `bytes=-n`). SoliDB answers `206` with `Content-Range`, or `416` when the range is past the end. Several ranges, or a malformed one, get the whole blob (`200`).
- Status, `Content-Length`, `Content-Range` and `Accept-Ranges` come from SoliDB's answer. Your `headers` set everything else (`Content-Type`, `Content-Disposition`, `Cache-Control`…). A `Content-Length` you pass is ignored.
- `ETag` is the blob key: a blob id names one set of bytes for good. A matching `If-None-Match` is answered `304` without a SoliDB round trip. `If-Range` keeps the range only when it carries that ETag.
- `HEAD` sends the headers alone: the server asks SoliDB for `bytes=0-0` and reports the full size.
- A missing blob is `404`. SoliDB unreachable, or any other answer from it, is `502`.
- `{"encrypted": true}` serves a blob stored by an [encrypted attachment](models#encrypted-attachments) as the file it seals. The server reads the blob's header, works out the file's length and which 64 KiB segments a `Range` touches, asks SoliDB for those segments only, and decrypts each one as it arrives. `Content-Length`, `Content-Range`, `416` and `HEAD` refer to the file's own length. A segment that fails authentication ends the response before any of its bytes is sent, and the connection is dropped. A blob that is not encrypted (stored before the option was turned on) is sent as it is. A key the server does not hold is `500`. `SOLI_ENCRYPTION_KEY` must be set.

**Parameters:**
- `collection` (String) - Collection name
- `blob_id` (String) - Blob ID
- `req` (Hash) - The request (`req` in the action); its method and `Range` / `If-Range` / `If-None-Match` headers are read
- `headers` (Hash, optional) - Response headers to send with the blob
- `options` (Hash, optional) - `{"encrypted": true}` for an encrypted blob

**Returns:** Hash - The response to return from the action

**Example:**
```soli
def episode(req)
  db = Solidb("localhost:6745", "myapp")
  blob_id = Episode.find(params.id).audio_blob_id
  db.blob_response("episodes", blob_id, req, {
    "Content-Type":           "audio/mpeg",
    "Content-Disposition":    "inline",
    "X-Content-Type-Options": "nosniff",
    "Cache-Control":          "private, max-age=300"
  })
end
```

Attachments declared with `uploader` / `has_*_attached` (`service: "solidb"`) are already served this way by the framework's blob route. See [Models — Attachments](models#attachments).

### solidb.delete_blob(collection, blob_id)

Deletes a blob from SolidB.

**Parameters:**
- `collection` (String) - Collection name
- `blob_id` (String) - Blob ID

**Returns:** String - "OK" on success

---

## SOAP Class

The `SOAP` class provides methods for making SOAP (Simple Object Access Protocol) calls. SOAP is a protocol for exchanging structured information in web services.

### Static Methods

#### SOAP.call(url, action, envelope, headers?)

Makes a SOAP request to a web service.

**Parameters:**
- `url` (String) - The SOAP service endpoint URL
- `action` (String) - The SOAPAction header value
- `envelope` (String) - The SOAP envelope XML string
- `headers` (Hash, optional) - Additional HTTP headers

**Returns:** Hash - Response with `status`, `headers`, and `body` keys

**Example:**
```soli
envelope = '''<soap:Envelope xmlns:soap="http://schemas.xmlsoap.org/soap/envelope/">
 <soap:Body>
  <GetUser xmlns="http://example.com/service">
   <id>123</id>
  </GetUser>
 </soap:Body>
</soap:Envelope>'''

result = SOAP.call(
 "https://example.com/service",
 "GetUser",
 envelope,
 {"Content-Type": "text/xml; charset=utf-8"}
)

if result["status"] == 200
  println("Response: " + result["body"])
end
```

#### SOAP.wrap(body, namespace?, options?)

Wraps an XML body in a SOAP envelope.

**Parameters:**
- `body` (String) - The XML body content
- `namespace` (String, optional) - SOAP namespace (default: SOAP 1.1)
- `options` (Hash, optional) - `{ "escape": true }` to XML-escape the body before wrapping. Use this whenever `body` is untrusted text rather than a trusted XML fragment.

**Returns:** String - Complete SOAP envelope XML

**Example:**
```soli
body = "<GetCustomer><id>42</id></GetCustomer>"
envelope = SOAP.wrap(body)

# Escape user-supplied content
envelope = SOAP.wrap(user_input, null, { "escape": true })
```

#### SOAP.parse(xml_string)

Parses a SOAP XML response into a Hash.

**Parameters:**
- `xml_string` (String) - The SOAP response XML

**Returns:** Hash - keyed by the root element, prefixes included; see
`SOAP.parse(xml)` under "SOAP Class" above for the full shape, and what changed
when it moved to the `Xml.parse` parser. For attributes or XPath, use
[`Xml.parse`](xml.md) instead.

**Example:**
```soli
response = SOAP.parse(xml_response)
customer_name = response["soap:Envelope"]["soap:Body"]["GetCustomerResponse"]["Name"]
```

#### SOAP.xml_escape(string)

Escapes special XML characters in a string.

**Parameters:**
- `string` (String) - The string to escape

**Returns:** String - XML-safe string with <, >, &, ", ' encoded

**Example:**
```soli
safe = SOAP.xml_escape("Tom & Jerry <test>")
# Returns: "Tom &amp; Jerry &lt;test&gt;"
```

#### SOAP.to_xml(hash, root_element?)

Converts a Hash (including nested hashes and arrays) to XML.

**Parameters:**
- `hash` (Hash) - The hash to convert to XML
- `root_element` (String, optional) - Root element name (default: "root")

**Returns:** String - XML string

**Special keys:**
- `@attr_name` - Creates an attribute on the element
- `_text` - Sets the text content of the element

**Names:** each key and `root_element` must be a valid XML name. Letters of any script are
accepted (`prénom`, `住所`), with digits, `_`, `-`, `.` and `:` after the first character. A
name such as `"first name"` or `"2nd"` raises `invalid XML element name`, or `attribute
name` for an `@` key. A hash nested more than 64 levels deep raises too.

**Example with attributes:**
```soli
data = {
  "user" => {
    "@id" => "123",
    "name" => "John",
    "email" => "john@example.com",
    "address" => {
      "street" => "123 Main St",
      "city" => "Boston"
    },
    "tags" => ["admin", "user"]
  }
}

xml = SOAP.to_xml(data, "users")
# Returns:
# <users>
#   <user id="123">
#     <name>John</name>
#     <email>john@example.com</email>
#     <address>
#       <street>123 Main St</street>
#       <city>Boston</city>
#     </address>
#     <tags_0>admin</tags_0>
#     <tags_1>user</tags_1>
#   </user>
# </users>
```

**Example with _text for element content:**
```soli
data = {
  "product" => {
    "name" => "Laptop",
    "description" => {
      "_text" => "A high-performance laptop with 16GB RAM"
    },
    "price" => "999.99"
  }
}

xml = SOAP.to_xml(data, "catalog")
# Returns:
# <catalog>
#   <product>
#     <name>Laptop</name>
#     <description>A high-performance laptop with 16GB RAM</description>
#     <price>999.99</price>
#   </product>
# </catalog>
```

---

## System Class

The `System` class provides methods for executing system commands.

`System.run` and `System.run_sync` execute a program directly — they do **not** invoke a shell, so metacharacters in arguments are passed through verbatim. Use `System.shell` / `System.shell_sync` (or backtick command substitution) for explicit shell semantics.

### System.run(command)

Runs a command asynchronously and returns a Future. **No shell is invoked.**

**Parameters:**
- `command` (String | Array<String>) - Either a whitespace-split command string with no shell metacharacters, or an argv array `[program, arg1, arg2, ...]`. The argv form is the safe choice when arguments may contain user-controlled values.

**Returns:** Future<Hash> - A future that resolves to `{ stdout: String, stderr: String, exit_code: Int }`

**Errors:** Throws if the string form contains shell metacharacters (`| > < & ; $ ( ) ` ' " * ? [ ] { } ~`). Use `System.shell()` for those, or pass an argv array.

**Example:**
```soli
let result = System.run("echo hello")
# result is a Future that auto-resolves when used

# Access properties directly (auto-resolves)
print(result.stdout)   # "hello"
print(result.exit_code) # 0

# Argv form — safe with user input, no shell expansion
let safe = System.run(["convert", filename, "out.png"])

# Or resolve manually
let output = await(result)
print(output["stdout"])
```

### System.run_sync(command)

Runs a command synchronously (blocking). **No shell is invoked.**

**Parameters:**
- `command` (String | Array<String>) - Same rules as `System.run`.

**Returns:** Hash - `{ stdout: String, stderr: String, exit_code: Int }`

**Example:**
```soli
let result = System.run_sync(["ls", "-la"])
print(result["stdout"])
print(result["exit_code"])
```

### System.shell(command)

Runs a command asynchronously through `sh -c <command>`. Use this when you explicitly want shell features (pipes, redirection, globbing, etc.). **Never pass unsanitised user input here** — every metacharacter is interpreted by the shell. For request-controlled arguments use `System.run([program, arg1, ...])` with an argv array instead, which never invokes a shell. The `smell/dangerous-server-builtin` lint flags `System.shell` calls in `app/controllers/`, `app/middleware/`, and `app/views/`.

**Parameters:**
- `command` (String) - The shell command to execute

**Returns:** Future<Hash>

**Example:**
```soli
let listing = System.shell("ls *.sl | wc -l")
print(listing.stdout)
```

### System.shell_sync(command)

Synchronous variant of `System.shell`. Returns a Hash directly.

```soli
let result = System.shell_sync("grep pattern file.txt")
print(result["exit_code"])
```

### Command Substitution

Backtick syntax is syntactic sugar for `System.shell()` — the literal command is sent through `sh -c`:

```soli
let result = `echo hello`
print(result.stdout)  # "hello"

# Shell features work directly
let files = `ls *.sl`
print(files.stdout)

let status = `grep pattern file`
if status.exit_code != 0
  println("Pattern not found")
end
```

Backticks accept literal source-code commands only (no string interpolation). For commands that include user input, build an argv array and call `System.run` instead.

### System.argv

The script's own command-line arguments, as an Array of Strings (empty when there are none):

- with the CLI, every argument after the script path, as with `python` or `ruby`: `soli tool.sl 32 fast`
  gives `["32", "fast"]`, and so does `./tool.sl 32 fast` for a script that starts with
  `#!/usr/bin/env soli`. The runner's own options (`--vm`, `--no-type-check`, `--no-native`)
  are still read up to the first argument that is not one of them — `soli tool.sl --tree --verbose`
  gives `["--verbose"]`; `--` hands them to the script too: `soli tool.sl -- --tree` gives `["--tree"]`.
  `soli -e "…" -- a b` still needs the `--`;
- in an executable built with `soli build tool.sl` (full or `--thin`), every argument after the
  program name: `./tool 32 fast`.

```soli
args = System.argv
if args.length == 0
  print("usage: tool N")
else
  n = args[0].to_i
  print("n = #{n}")
end
```

The values are always Strings; convert them yourself (`to_i`, `to_f`). Under `soli serve` and `soli test` it is `[]`. See [Script executables](deploy.md#script-executables).

---

## Image Class

The Image class provides image manipulation capabilities using pure Rust (no system dependencies). All transform methods return a **new Image** instance, so you can chain operations fluently.

### Loading Images

#### Image.new(path)

Loads an image from a file path. Supports JPEG, PNG, GIF, BMP, ICO, TIFF, and WebP.

**Parameters:**
- `path` (String) - Path to the image file

**Returns:** Image instance

**Example:**
```soli
img = Image.new("photo.jpg")
println(img.width)   # 1920
println(img.height)  # 1080
```

#### Image.from_buffer(base64_string)

Loads an image from a base64-encoded string. Useful for processing images received from HTTP requests, S3, or databases.

**Parameters:**
- `base64_string` (String) - Base64-encoded image data

**Returns:** Image instance

**Example:**
```soli
data = S3.get_object("my-bucket", "photo.jpg")
# Encode raw bytes to base64 first, then:
img = Image.from_buffer(base64_data)
```

### Properties

#### img.width

Returns the image width in pixels.

**Returns:** Int

#### img.height

Returns the image height in pixels.

**Returns:** Int

**Example:**
```soli
img = Image.new("photo.jpg")
println("Size: " + str(img.width) + "x" + str(img.height))
```

### Resizing

#### img.resize(width, height)

Resizes the image to the specified dimensions using Lanczos3 filtering (high quality).

**Parameters:**
- `width` (Int) - Target width in pixels
- `height` (Int) - Target height in pixels

**Returns:** New Image instance

**Example:**
```soli
resized = Image.new("photo.jpg").resize(800, 600)
resized.to_file("photo_resized.jpg")
```

#### img.thumbnail(max_size)

Creates a thumbnail that fits within a square of the given size, preserving the original aspect ratio.

**Parameters:**
- `max_size` (Int) - Maximum width or height in pixels

**Returns:** New Image instance

**Example:**
```soli
thumb = Image.new("photo.jpg").thumbnail(200)
thumb.to_file("thumb.jpg")
```

### Cropping

#### img.crop(x, y, width, height)

Crops a rectangular region from the image. Coordinates must be non-negative.

**Parameters:**
- `x` (Int) - Left offset (>= 0)
- `y` (Int) - Top offset (>= 0)
- `width` (Int) - Crop width in pixels
- `height` (Int) - Crop height in pixels

**Returns:** New Image instance

**Example:**
```soli
cropped = Image.new("photo.jpg").crop(100, 50, 400, 300)
cropped.to_file("cropped.jpg")
```

### Transforms

#### img.grayscale()

Converts the image to grayscale.

**Returns:** New Image instance

#### img.flip_horizontal()

Flips the image horizontally (mirror).

**Returns:** New Image instance

#### img.flip_vertical()

Flips the image vertically.

**Returns:** New Image instance

#### img.rotate90()

Rotates the image 90 degrees clockwise.

**Returns:** New Image instance

#### img.rotate180()

Rotates the image 180 degrees.

**Returns:** New Image instance

#### img.rotate270()

Rotates the image 270 degrees clockwise (90 degrees counter-clockwise).

**Returns:** New Image instance

#### img.invert

Inverts all colors in the image.

**Returns:** New Image instance

**Example:**
```soli
img = Image.new("photo.jpg")
  .grayscale()
  .flip_horizontal()
  .rotate90()
img.to_file("transformed.jpg")
```

### Adjustments

#### img.blur(sigma)

Applies a Gaussian blur.

**Parameters:**
- `sigma` (Float or Int) - Blur intensity (higher = more blur)

**Returns:** New Image instance

**Example:**
```soli
blurred = Image.new("photo.jpg").blur(3.5)
```

#### img.brightness(value)

Adjusts image brightness.

**Parameters:**
- `value` (Int) - Brightness adjustment (positive = brighter, negative = darker)

**Returns:** New Image instance

#### img.contrast(value)

Adjusts image contrast.

**Parameters:**
- `value` (Float or Int) - Contrast adjustment (positive = more contrast, negative = less)

**Returns:** New Image instance

#### img.hue_rotate(degrees)

Rotates the hue of all pixels.

**Parameters:**
- `degrees` (Int) - Hue rotation in degrees

**Returns:** New Image instance

**Example:**
```soli
adjusted = Image.new("photo.jpg")
  .brightness(20)
  .contrast(1.5)
  .hue_rotate(90)
adjusted.to_file("adjusted.jpg")
```

### Output Settings

#### img.quality(n)

Sets the output quality for JPEG encoding. Only affects JPEG output.

**Parameters:**
- `n` (Int) - Quality from 1 (worst) to 100 (best), default is 85

**Returns:** New Image instance

#### img.format(fmt)

Sets the output format.

**Parameters:**
- `fmt` (String) - Format name: `"jpeg"`, `"png"`, `"gif"`, `"bmp"`, `"ico"`, `"tiff"`, `"webp"`

**Returns:** New Image instance

**Example:**
```soli
# Convert PNG to JPEG at 70% quality
img = Image.new("photo.png")
  .format("jpeg")
  .quality(70)
img.to_file("photo.jpg")
```

### Saving & Exporting

#### img.to_file(path)

Saves the image to a file. The format is determined by: the format set via `.format()`, or the file extension, or PNG as fallback.

**Parameters:**
- `path` (String) - Output file path

**Returns:** Boolean - `true` on success

**Example:**
```soli
Image.new("photo.jpg").thumbnail(200).to_file("thumb.jpg")
```

#### img.to_buffer()

Encodes the image to a base64 string. Useful for storing in databases, sending in HTTP responses, or passing to S3.

**Returns:** String - Base64-encoded image data

**Example:**
```soli
img = Image.new("photo.jpg").thumbnail(100)
base64_data = img.to_buffer()

# Store in S3
S3.put_object("my-bucket", "thumb.jpg", base64_data, {
  "content_type": "image/jpeg"
})
```

### Parallel Processing

Image transforms are CPU-bound. To process several images concurrently, build a **plan** with `Image.plan(path)`, chain the same transform methods you would on a regular image, and pass an array of plans to `Image.process_all(...)`. Each plan runs on its own thread; the call returns when every plan finishes.

A plan is *lazy* — methods just record operations. Nothing decodes, transforms, or writes until you call `plan.run()` (one plan, current thread) or `Image.process_all([...])` (many plans, in parallel).

#### Image.plan(path)

Creates a new lazy plan that will read its source from `path` when executed.

**Parameters:**
- `path` (String) - Path to the image file (read at execution time)

**Returns:** ImagePlan instance

#### Plan instance methods

A plan supports the same transform methods as `Image`:

`resize(w, h)`, `thumbnail(size)`, `crop(x, y, w, h)`, `grayscale()`, `flip_horizontal()`, `flip_vertical()`, `rotate90()`, `rotate180()`, `rotate270()`, `blur(sigma)`, `brightness(n)`, `contrast(n)`, `invert()`, `hue_rotate(degrees)`, `format(fmt)`, `quality(n)`.

Each call returns a **new ImagePlan instance** with the operation appended.

Plan-only methods:

- `save_to(path)` — terminal; the plan will save to `path` when executed.
- `run()` — executes the plan synchronously on the current thread. Returns `true` if `save_to` was set, otherwise an `Image` instance.
- `src()` — returns the source path.
- `ops_count()` — returns the number of recorded operations.

#### Image.process_all(plans)

Runs an array of plans in parallel (one OS thread per plan) and returns an array of results in the same order.

**Parameters:**
- `plans` (Array of ImagePlan) - Plans to execute concurrently

**Returns:** Array, where each entry is:
- `true` if the plan had `save_to(path)` and the file was written
- An `Image` instance if the plan had no `save_to`
- A hash `{"error": "..."}` if that plan failed (other plans still complete)

**Example — fan out thumbnails:**
```soli
# Generate three thumbnail variants in parallel
results = Image.process_all([
  Image.plan("uploads/raw.jpg").thumbnail(800).save_to("public/large.jpg"),
  Image.plan("uploads/raw.jpg").thumbnail(400).save_to("public/medium.jpg"),
  Image.plan("uploads/raw.jpg").thumbnail(100).save_to("public/small.jpg"),
])

# results == [true, true, true] on success
```

**Example — process many files:**
```soli
let plans = files.map(fn(f) {
  Image.plan(f).resize(1200, 900).quality(80).save_to("processed/" + basename(f))
})
let results = Image.process_all(plans)

# Inspect failures
for r in results
  println("error: " + r.error) if r.error != null
end
```

**Example — collect transformed images without saving:**
```soli
let images = Image.process_all([
  Image.plan("a.jpg").grayscale(),
  Image.plan("b.jpg").rotate90().resize(200, 200),
])
println(images[0].width)
let buf = images[1].to_buffer()
```

> A single chain on `Image.new(...)` is fully synchronous and runs on one thread. Use `Image.plan(...)` + `Image.process_all([...])` only when you have multiple images and want them to run concurrently.

### Complete Examples

**Thumbnail generation in a controller:**
```soli
def upload
  file = req.files["avatar"]
  # `file["data"]` is a base64-encoded string. Image.from_buffer expects
  # base64, so pass it through directly. Use `file["size"]` for the raw
  # byte count instead of `file["data"].length`.
  img = Image.from_buffer(file["data"])

  # Create multiple sizes
  large = img.resize(800, 800)
  medium = img.thumbnail(400)
  small = img.thumbnail(100)

  large.to_file("public/uploads/avatar_large.jpg")
  medium.to_file("public/uploads/avatar_medium.jpg")
  small.to_file("public/uploads/avatar_small.jpg")

  { "status": 200, "body": "Upload complete" }
end
```

**Image processing pipeline:**
```soli
img = Image.new("raw_photo.jpg")
  .resize(1200, 900)
  .brightness(10)
  .contrast(1.2)
  .quality(85)

img.to_file("processed.jpg")

# Also create a grayscale thumbnail
img.grayscale().thumbnail(200).to_file("thumb_gray.jpg")
```

**Format conversion:**
```soli
# Convert all PNGs to WebP
files = S3.list_objects("images", "photos/")
for file in files
  if file.ends_with(".png")
    data = S3.get_object("images", file)
    img = Image.from_buffer(data)
      .format("webp")
      .quality(80)
    new_key = file.replace(".png", ".webp")
    S3.put_object("images", new_key, img.to_buffer(), {
      "content_type": "image/webp"
    })
  end
end
```

## Url Class

In `Url.build` the order of `port` and `scheme` does not matter. HTTPS keeps an explicit port 80 and omits its default port 443.

Parse, build, join, and manipulate URLs without string surgery. All methods are static.

| Method | Description |
|--------|-------------|
| `Url.parse(url)` | Hash of components: `scheme`, `username`, `password`, `host`, `port` (Int or null), `path`, `query`, `fragment`. Absent parts are null. |
| `Url.build(hash)` | String from a hash; keys `scheme/username/password/host/port/path/query/fragment` override, and an unknown key is an error (so a typo is not a silent no-op). `query` accepts a params hash: arrays and nested hashes expand to the bracket names request params use (`tags[]=a&tags[]=b`, `author[name]=x`). |
| `Url.join(base, relative)` | Resolves a relative URL against a base. |
| `Url.params(url)` | Hash of decoded query parameters. `+` decodes to a space and undecodable escapes are kept verbatim — the same rules request params use. |
| `Url.param(url, name)` | Decoded parameter value, or null when absent. |
| `Url.set_param(url, name, value)` | New URL string with the param set (null removes it). Only the named param is rewritten; every other pair keeps its exact original text. |
| `Url.encode_component(str)` / `Url.decode_component(str)` | Percent-encoding helpers. Decoding leaves an invalid escape as-is rather than blanking the string. |

```soli
let u = Url.parse("https://api.ex.com/v1/items?page=2&q=red%20shoe");
u["host"];   # "api.ex.com"
u["port"];   # null
Url.param("https://api.ex.com/v1/items?page=2&q=red%20shoe", "q");  # "red shoe"

Url.set_param("https://ex.com/?b=2", "a", "1");  # "https://ex.com/?b=2&a=1"
Url.join("https://ex.com/a/b", "c");             # "https://ex.com/a/c"
Url.build({
  "scheme": "https", "host": "api.ex.com",
  "path": "/v1/x", "query": { "page": 2 }
});                                              # "https://api.ex.com/v1/x?page=2"
```

---

## Logger Class

Leveled structured logging to stderr. Levels are `debug < info < warn < error`;
entries below the configured level are dropped. The initial level comes from
`SOLI_LOG_LEVEL` (default `info`).

| Method | Description |
|--------|-------------|
| `Logger.debug(msg, fields?)` / `.info` / `.warn` / `.error` | Emit an entry. `fields` is an optional hash merged into the entry. |
| `Logger.configure({"level": "warn", "json": true})` | Set level and/or JSON line format at runtime. |
| `Logger.level()` | Current level name (`"INFO"` by default). |
| `Logger.set_capture(bool)` | Test helper: record entries into a bounded ring buffer instead of only stderr. Disabling clears it. |
| `Logger.entries()` | Captured lines (oldest first) — assert on these in tests. |
| `Logger.clear_entries()` | Empty the capture buffer. |

Text format: `2026-08-22T10:30:00Z [INFO] order placed order_id=42`.
JSON format: one object per line with `ts`, `level`, `message`, plus fields.

```soli
Logger.info("order placed", { "order_id": order["id"], "total": total });
Logger.error("payment failed", { "provider": "stripe" });

# In a spec:
Logger.set_capture(true);
do_work();
assert(Logger.entries().length() > 0);
Logger.set_capture(false);
```

---

## Metrics Class

App-defined metrics, shared by every worker of the process. They go wherever
metrics are configured — Prometheus text at `GET /_metrics` (`SOLI_METRICS=1`),
a Datadog agent over DogStatsD (`DD_AGENT_HOST`, `DD_DOGSTATSD_URL` or
`SOLI_STATSD`), OTLP/HTTP (`SOLI_OTEL_METRICS=1`). With none configured a call
is validated and dropped, so instrumented code costs next to nothing in
development. Under `soli test` samples are kept so a spec can read them back.

| Method | Description |
|--------|-------------|
| `Metrics.increment(name, value = 1, tags: {})` | Add to a counter. `value` ≥ 0 (Int or Float). `Metrics.increment(name, {"k": "v"})` counts 1 with those tags. |
| `Metrics.gauge(name, value, tags: {})` | Set a gauge to its current value. |
| `Metrics.histogram(name, value, tags: {})` | Record one observation in a histogram (DogStatsD `\|h`). |
| `Metrics.distribution(name, value, tags: {})` | The same histogram locally; DogStatsD `\|d` (a Datadog distribution). |
| `Metrics.time(name, tags = {}) do … end` | Run the block, record its duration **in seconds** as a distribution (also when it raises), answer its value. Tags go positionally or labelled (`tags: {…}`). |
| `Metrics.value(name, tags = {})` | The current value of one series: a number (counter, gauge), `{"count", "sum", "buckets"}` (histogram), or `nil`. |
| `Metrics.enabled?` | Whether samples are being stored (a sink is configured, or `soli test`). |
| `Metrics.reset` | Forget every app metric — tests only (`APP_ENV=test`). |

```soli
Metrics.increment("orders.created", tags: {"plan": order.plan})
Metrics.gauge("queue.depth", pending_jobs.length)
Metrics.histogram("cart.items", cart.items.length)

total = Metrics.time("checkout.duration", {"step": "charge"}) do
  Payments.charge(order)
end
```

**Names** match `[a-zA-Z_][a-zA-Z0-9_.]*` (at most 200 characters); dots
become underscores on the Prometheus scrape (`orders.created` →
`orders_created`) and stay dots for DogStatsD and OTLP. The `soli.` / `soli_`
prefix is reserved for the built-in series. One name is one kind: using a
counter's name as a gauge raises.

**Tags** are a hash of string keys (same characters as names) to Strings,
numbers, Bools or `nil` (an empty value); at most 20 per sample. `le` and keys
starting with `__` are reserved. Each distinct tag combination is one series:
**at most 1,000 series per metric and 1,000 metric names** — past either cap
the sample is dropped, counted in `soli_metrics_dropped_total`, and one warning
is printed. Never tag with an id.

Histogram buckets are seconds — `0.001, 0.0025, 0.005, 0.01, 0.025, 0.05, 0.1,
0.25, 0.5, 1, 2.5, 5, 10` — or `SOLI_METRICS_BUCKETS="0.01,0.1,1"`. A bad name,
tag or value raises; a full cap never does. See
[Observability → Metrics](observability.md#metrics-_metrics).

---

## Retry Functions

Retry logic is engine-embedded Soli (plain natives cannot invoke blocks), with
exponential backoff and a deadline variant.

| Function | Description |
|----------|-------------|
| `Retry.with_backoff(block, opts?)` | Run `block()` up to `attempts` times, sleeping between attempts. Re-raises the last error when exhausted. |
| `Retry.within(block, opts?)` | Keep retrying until `deadline` seconds pass instead of a fixed count. |

Options for both: `attempts` (default 3), `base_delay` seconds (default 0.5),
`max_delay` cap (default 8), `factor` multiplier (default 2); `within` takes
`deadline` (default 10).

```soli
let body = Retry.with_backoff(fn() {
  HTTP.post_json(webhook_url, payload)
}, { "attempts": 3, "base_delay": 0.5 });

# Boot work that must succeed within 10 seconds:
Retry.within(fn() { Solidb.ping() }, { "deadline": 10 });
```

---

## CircuitBreaker Class

A per-name failure tracker: after `threshold` consecutive failures the circuit
trips open and refuses calls for `reset_after` seconds (an Int, or a Float for
sub-second cool-downs), then allows **one** probe through — concurrent callers
are refused until that probe reports back, and a probe that never reports is
retried after another `reset_after`. State is process-global — every worker and engine sees the same
circuit. Single-process by design; cross-process coordination belongs to job
claiming.

`record_success` closes a half-open circuit and clears the failure count on a
closed one. A success reported while the circuit is **open** is ignored: it comes
from a call that started before the circuit tripped and finished late, and
closing on it would send every waiting caller back at a dependency that has not
been re-tested.

Callback-free by design — record outcomes explicitly:

```soli
if CircuitBreaker.allow("stripe") {
  match HTTP.post_json(url, body) rescue null {
    null => CircuitBreaker.record_failure("stripe"),
    r => { CircuitBreaker.record_success("stripe"); return r; }
  }
} else {
  return fallback_response();
}
```

| Method | Description |
|--------|-------------|
| `CircuitBreaker.allow(name)` | True when a call may proceed. |
| `CircuitBreaker.record_success(name)` / `.record_failure(name)` | Feed outcomes. Success resets the failure count and closes the circuit. |
| `CircuitBreaker.state(name)` | `"closed"`, `"open"`, or `"half_open"`. |
| `CircuitBreaker.configure(name, {"threshold": 5, "reset_after": 30})` | Tune before first use (defaults shown). |
| `CircuitBreaker.reset(name)` | Forget all state (ops/testing). |

---

## Toml / Yaml Classes

Config-format parse/stringify over the same Value model as JSON.

| Method | Description |
|--------|-------------|
| `Toml.parse(str)` | Parse TOML into a hash. Errors cleanly on malformed input. |
| `Toml.stringify(hash)` | Serialize a hash to TOML. |
| `Yaml.parse(str)` | Parse YAML into whatever shape the document has. |
| `Yaml.stringify(value)` | Serialize any value to YAML. |

```soli
config = Toml.parse(slurp("config.toml"))
config["owner"]["name"]

spec = Yaml.parse(slurp("openapi.yaml"))
spec["paths"]["/users"]["get"]["summary"]

Yaml.stringify({ "name": "demo", "counts": [1, 2] })
# name: demo
# counts:
# - 1
# - 2
```

Note: TOML cannot represent null; stringify raises on null values.

### What `Yaml.parse` reads

Soli's YAML parser is its own (the `soli-yaml` crate, safe Rust). It reads the
YAML that configuration and locale files are written in, and **refuses** the
rest with an error naming the line and column, rather than reading it some
other way:

- Read: block mappings and sequences (a sequence may sit at its key's
  indentation), plain, `'single'` and `"double"`-quoted scalars over several
  lines, every double-quoted escape, `|` and `>` block scalars with chomping
  (`|-`, `>+`) and an indentation indicator, flow collections (`[a, b]`,
  `{k: v}`), comments, a leading `---` and a trailing `...`.
- Refused: anchors and aliases (`&base`, `*base`, so also `<<: *base` merge
  keys), tags (`!!str`, `!Ruby`), `? complex` keys, directives (`%YAML`), a
  stream of several documents, tabs in indentation, and nesting deeper than 128
  levels.

Values follow the YAML 1.2 core schema: `null`, `~` and an empty value are
`nil`; `true`/`false` (any case) are booleans; decimal, `0o`, `0x` and `0b`
integers and floats are numbers (`.inf` and `.nan` become `nil`); everything
else is a string, including `yes`, `on`, `012`, `1_000` and `2026-10-12`. Keys
are strings (`1: a` reads as `{"1": "a"}`), and a key given twice keeps its
last value.

```soli
Yaml.parse("port: 8080\nmode: on\nzip: 012")   # {"port": 8080, "mode": "on", "zip": "012"}

Yaml.parse("base: &b {x: 1}\nprod: *b") rescue "refused"
# Yaml.parse(): anchors (`&name`) are not supported at line 1 column 7
```

`Yaml.stringify` writes block style with two-space indentation, quotes a
string only when its plain form would read back as something else (`'012'`,
`'true'`, `': x'`; double quotes when it holds a control character), and writes a multi-line string as a `|` literal block.

---

## Semaphore Class

A named, process-global counting semaphore — "at most N of these running at
once" inside this process (e.g. a cron handler that must not overlap itself).
Tokens are explicit; single-process by design (cross-process mutual exclusion
belongs to job claiming).

A name keeps the limit its first caller fixed. Up to 1000 names are tracked; at
that point names nobody currently holds are reclaimed, so per-key names
(`"import-#{tenant}"`) are safe to use.

| Method | Description |
|--------|-------------|
| `Semaphore.try_acquire(name, limit)` | Int token when a slot is free, null otherwise. The first call fixes the limit for that name. |
| `Semaphore.release(name, token)` | Give the slot back. Returns true when the token was held. |
| `Semaphore.reset(name)` | Drop the name and every token held on it. Returns true when the name existed. The recovery path for a token leaked by a job that raised before releasing — release it in a `finally` to avoid needing this. |
| `Semaphore.count(name)` | `{ "limit": n, "held": k }`, or null if unknown. |

```soli
let token = Semaphore.try_acquire("nightly-report", 1);
if token.present? {
  generate_nightly_report();
  Semaphore.release("nightly-report", token);
} else {
  print("already running");
}
```

---

## Money Class

Currency-aware amounts over decimals, stored as a plain hash so they round-trip
through JSON/templates like any other data. All operations are immutable —
they return new money hashes.

| Method | Description |
|--------|-------------|
| `Money.new(amount, currency)` | Build from Int/Float/Decimal/String. Strings use `.` for decimals and `_` for grouping; `,` is rejected as ambiguous. Currency is a 3-letter ISO code, case-insensitive (`"eur"` → `"EUR"`); anything else is rejected. |
| `Money.add(a, b)` / `.sub(a, b)` | Arithmetic; currency mismatch is an error. |
| `Money.mul(m, factor)` | Scale by an Int/Float scalar; the result is rounded to the currency's minor units. |
| `Money.compare(a, b)` | `-1` / `0` / `1`; mismatching currencies error. |
| `Money.allocate(m, ratios)` | Split losslessly (largest remainder): `allocate(Money.new(100, "EUR"), [1,1,1])` → 33.34 + 33.33 + 33.33. |
| `Money.format(m, opts?)` | `"1,234.50 €"` style output. Options: `{"symbol": false}` to omit, `{"locale": "de"}` (also `"fr"`, `"nl"`) for `1.234,50 €` grouping. |

`Money.add`, `Money.sub` and `Money.mul` raise a catchable `decimal overflow`
error if the result exceeds the Decimal range.

`Money.format` and `Money.allocate` support amounts beyond 64-bit minor units.
Allocation uses exact integer remainders. If a weighted amount exceeds the
calculation range or a share exceeds Decimal precision, allocation raises an error.

Minor-unit exponents follow ISO-4217 for common currencies (JPY 0, KWD 3, most others 2).

Amounts are **quantized to the currency's minor units** on every operation, so
`m["amount"]` is always exactly what `Money.format(m)` displays and no chain of
`mul`/`add` can drift away from it. Rounding is half-away-from-zero, the usual
money convention. There is deliberately no `Money.round` — there is nothing left
to round.

```soli
let price = Money.new("49.90", "EUR");
let total = Money.add(price, Money.mul(price, 2));
Money.format(total);                                  # "149.70 €"
Money.format(total, { "locale": "de" });              # "149,70 €"

let shares = Money.allocate(Money.new(100, "EUR"), [50, 25, 25]);
```

---

## Spreadsheet Class

Reading and writing CSV and Excel (`.xlsx`) files as arrays of hashes, the
first row giving the keys. (Built with the `office` feature, on by default.)

```soli
rows = Spreadsheet.csv("name,age\nAda,36")     # [{"name": "Ada", "age": "36"}] — CSV cells are Strings
rows = Spreadsheet.csv_file("people.csv")
csv  = Spreadsheet.to_csv(rows)
Spreadsheet.csv_write(rows, "out.csv")
# ^ both quote a cell holding a comma, a quote or a line break, and prefix a
#   formula cell (=, +, -, @) with an apostrophe; plain numbers are untouched

rows   = Spreadsheet.excel("report.xlsx")              # the first sheet
orders = Spreadsheet.excel("report.xlsx", "Commandes") # a sheet by name; an unknown name raises
sheets = Spreadsheet.excel_sheets("report.xlsx")       # {"Clients": [...], "Commandes": [...]}, tab order
```

Both CSV readers reject duplicate headers and rows with more cells than columns. A short row omits trailing keys. A single empty cell is quoted on CSV export so the row survives import with a `nil` value. Excel imports and explicit export columns reject duplicate names. CSV and Excel exports accept string and symbol keys and reject non-hash rows or ambiguous keys.

### Spreadsheet.excel_write(data, path, columns?)

`data` is an array of hashes — one sheet, `Sheet1` — or a hash of sheet name
⇒ rows for several sheets, one per entry in the hash's order.

```soli
# One sheet; without `columns`, the first row's keys in alphabetical order
Spreadsheet.excel_write(rows, "out.xlsx", ["Date", "N°", "Montant (€)"])

# Several sheets; a sheet may give its own columns
Spreadsheet.excel_write({
  "Clients": clients,
  "Commandes": {"rows": orders, "columns": ["Date", "N°", "Montant (€)"]}
}, "export.xlsx")
```

- Floats and integers of up to 15 digits are written as numbers. Longer integers are written as text to preserve every digit. Strings such as `"00042"` keep their leading zeros.
- A key missing from a row leaves its cell empty.
- Sheet names must be what Excel accepts — 1 to 31 characters, none of
  `: \ / ? * [ ]`, no leading or trailing apostrophe, not `History`, unique
  ignoring case — or the call raises before writing anything. With a hash of
  sheets there is no third argument: put `columns` inside the sheet.
- `excel_sheets` returns the shape `excel_write` takes, so a workbook
  round-trips.

### Paths and untrusted workbooks

Every path goes through the same jail as `File.*`: under `soli serve` (and in
jobs) a relative path resolves under the app root, a path that escapes it
raises `… escapes the app-root jail`, and a symlink is not followed — for
`csv_file`, `excel` and `excel_sheets` as for `csv_write` and `excel_write`,
which no longer truncate a file outside the app. `soli run`, the REPL and the
test runner install no jail, as for `File`.

A workbook a user uploaded is untrusted input. Before parsing one,
`excel` and `excel_sheets` refuse a file over `SOLI_SPREADSHEET_MAX_BYTES`
(default 50 MiB) and one whose parts declare more than
`SOLI_SPREADSHEET_MAX_INFLATED_BYTES` once inflated (default 512 MiB). They
also refuse to build more than `SOLI_SPREADSHEET_MAX_CELLS` cells (default ten
million) in one call: rows times columns from the first to the last filled cell,
blank ones included, over every sheet read — a file of a few kilobytes with one
cell at each corner of the sheet describes 17 billion. A file
the parser cannot read — or panics on — raises an error of that call. The
reader is calamine 0.38, which fixes RUSTSEC-2026-0436 (a panic and an
unbounded allocation in the OLE2 parser every `.xlsx` goes through). These
caps bound memory, not time: import large uploads in a background job rather
than in the request.

## See Also

- [Soli Language Reference](/docs/soli-language) - Core language syntax and features
- [Testing Guide](/docs/testing) - Complete testing documentation
- [Validation Guide](/docs/validation) - Input validation in depth
- [Authentication Guide](/docs/authentication) - JWT authentication patterns

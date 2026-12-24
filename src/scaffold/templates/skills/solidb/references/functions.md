# SDBQL functions

**How this list was built:** every upper-case name in a match arm or route
table of `src/sdbql/executor/` (SoliDB source) was sent to a live server as
`RETURN NAME()`. A name is listed below when the server did **not** answer
`Unknown function: NAME` (it answered with a result or an arity error).
Aggregates and lambda functions were re-probed with arguments. The examples
in the tables were each run and returned exactly the value shown.

An unknown name raises `Unknown function: X` in `RETURN`/`LET`. Inside a
`FILTER` it silently matched nothing through 2.9.4; after it, the query fails
there too. Inside a `SORT` it sorted every row as null through 3.3.0; after
it, the query fails there too. Function names are case-insensitive.

A function that exists, called with arguments it has no form for, answers
`NAME: not applicable to (kinds)` after 2.13.0 (`AVG(3)` → `AVG: not
applicable to (number)`; `SUM(null)` likewise): it takes an array. Through
2.13.0 the message was `Unknown function: AVG`, and a `FILTER` holding such
a call failed the query; now it drops the row, like any other evaluation
error.

## Verified examples

### Strings

| Call | Result |
|------|--------|
| `CONCAT("a", 1, null, "b")` | `"a1b"` (null skipped) |
| `CONCAT_SEPARATOR(",", ["A","B"])` / `JOIN(["a","b"], ",")` | `"A,B"` / `"a,b"` |
| `LOWER("Hi")`, `UPPER("Hi")` | `"hi"`, `"HI"` |
| `TRIM("  hi  ")`, `LTRIM`, `RTRIM` | `"hi"` |
| `SUBSTRING("Hello", 0, 2)`, `SUBSTRING("Hello", 1)` | `"He"`, `"ello"` |
| `LEFT("Hello", 2)`, `RIGHT("Hello", 2)` | `"He"`, `"lo"` |
| `LENGTH("café")`, `BYTE_LENGTH("café")` | `4`, `5` |
| `LENGTH(null)`, `LENGTH("")` | `0`, `0` |
| `SPLIT("a,b", ",")` | `["a","b"]` |
| `SPLIT_PART("a-b-c", "-", 2)` | `"b"` (1-based) |
| `SUBSTITUTE("aba", "a", "c")` | `"cbc"` |
| `CONTAINS("Hello", "ell")`, `CONTAINS([1,2], 2)` | `true`, `true` |
| `FIND_FIRST("hello", "l")`, `FIND_LAST("hello", "l")` | `2`, `3` |
| `LIKE("Hi", "h%")`, `LIKE("Hi", "h%", true)` | `false`, `true` (3rd arg = case-insensitive) |
| `STARTS_WITH("Hi", "H")`, `ENDS_WITH("Hi", "i")` | `true` |
| `PAD_LEFT("1", 3, "0")`, `PAD_RIGHT("1", 3, "0")` | `"001"`, `"100"` |
| `REPEAT("a", 3)`, `CAPITALIZE("hi")`, `TITLE_CASE("hello world")` | `"aaa"`, `"Hi"`, `"Hello World"` |
| `REGEX_TEST("abc", "^a")`, `REGEX_REPLACE("abc", "b", "d")` | `true`, `"adc"` |
| `REGEX_MATCHES("a1b2", "\\d")` | `["1","2"]` |
| `REGEX_EXTRACT("INV-2024-0042", "INV-(\\d+)-(\\d+)", 2)`, `REGEX_EXTRACT("ana@example.org", "@(?P<domain>.+)$", "domain")`, `REGEX_EXTRACT("abc", "\\d+")` | `"0042"`, `"example.org"`, `null` (after 3.1.2, card #1134: group 0 by default = whole match; a group the pattern lacks → `500 "REGEX_EXTRACT: the pattern has no group 2 (it has 1)"`) |
| `SLUGIFY("Hello World!")`, `UNACCENT("Hélène")` | `"hello-world"`, `"Helene"` |
| `LEVENSHTEIN("kitten", "sitting")` | `3` |
| `SIMILARITY("猫", "狗")`, `NGRAM_MATCH("猫", "狗")`, `SIMILARITY("éé", "ÉÉ")` | `0`, `false`, `1`. Short normalized strings contribute one whole gram each (verified on post-3.8.0 dev). |
| `JSON_PARSE("{\"a\":1}")`, `JSON_STRINGIFY({a:1})` | `{a:1}`, `"{\"a\":1}"` |
| `MD5("a")`, `SHA256("a")` | hex digests |
| `BASE64_ENCODE("hi")`, `BASE64_DECODE("aGk=")` | `"aGk="`, `"hi"` |
| `UUID()` / `UUIDV7()` | UUID strings (`IS_UUID(UUID())` → `true`) |

### Numbers and aggregates over arrays

Most math functions return JSON floats (`FLOOR(4.8)` → `4.0`); `SUM`, `MIN`, `MAX`,
`ABS` and `POW` keep integers. Compare numerically, not by string.

| Call | Result |
|------|--------|
| `ABS(-5)`, `ABS(-5.0)`, `CEIL(4.2)`, `FLOOR(4.8)` | `5`, `5.0`, `5.0`, `4.0` (after 3.4.0, observed 2026-12-06 on a build of `main`: `ABS` keeps an integer, exact at any size; it was `5.0` before) |
| `ROUND(2.567, 2)`, `ROUND(2.5)` | `2.57`, `3.0` |
| `SQRT(16)`, `POW(2, 3)`, `MOD(7, 3)`, `CLAMP(10, 0, 5)` | `4.0`, `8`, `1.0`, `5.0` (after 3.4.0: `POW` of an integer to a whole exponent ≥ 0 is an integer up to 2^53, `POW(2, 64)` → `1.8446744073709552e+19`, `POW(2, -1)` → `0.5`, `POW(2.0, 2)` → `4.0`; `POW(2, 3)` was `8.0` before) |
| `SUM([1,2,3])`, `AVG([1,2,3])` | `6.0`, `2.0` (floats) through 2.9.4; after it `SUM` of integers is an integer: `6`, and `SUM([1, 2.5])` → `3.5`, `SUM([1.0, 2.0])` → `3.0` |
| `MIN([3,1,2])`, `MAX([3,1,2])`, `MEDIAN([1,5,10])` | `1`, `3`, `5.0` (after 3.4.0, observed 2026-12-06 on a build of `main`: the function forms of `MIN`/`MAX` return the value as given, like the aggregates; they were `1.0`, `3.0` before) |
| `GREATEST(3, null, 7, 5)`, `LEAST(3, null, 7)`, `GREATEST(null, null)` | `7`, `3`, `null` (after 3.1.2, card #1133: any number of values, nulls skipped, `SORT` type order, value unchanged; `GREATEST("2026-03-01T10:00:00Z", null, "2026-11-30T08:00:00Z")` → the later text). Scalar `MAX(3, null)` → `null` (numbers only, null-poisoned), `MAX([1, null, 3])` → `3` (after 3.4.0; `3.0` before) |
| `DEC_ADD("0.1", "0.2")` vs `0.1 + 0.2`; `DEC_ADD("19.90", "0.10")`, `DEC_MUL("19.90", 3)`, `DEC_MUL("19.90", "0.2")`, `DEC_DIV("10", "3", 2)`, `DEC_ROUND("0.125", 2)`, `DEC_ROUND("0.125", 2, "half_up")`, `DEC_ROUND("20", 2)`, `DEC_CMP("2.50", "2.5")`, `DEC_SUM(["0.10", null, "0.20"])`, `DEC_ADD("1", null)` | `"0.3"` vs `0.30000000000000004`; `"20.00"`, `"59.70"`, `"3.980"`, `"3.33"`, `"0.12"` (default **half_even**, unlike ROUND), `"0.13"`, `"20.00"`, `0`, `"0.30"`, `null` (after 3.1.2, card #1139: decimals as text or integers, results as text, 28 digits). `DEC_ADD(0.1, "1")` → `500 "DEC_ADD: 0.1 is a float, which holds no exact decimal; pass decimals as text …"`; `DEC_DIV("1", "0", 2)` → `500 "… division by zero"`; `DEC_DIV` without a scale → `500`. `COLLECT … AGGREGATE total = DEC_SUM(l.amount)` over 1,000 rows of "0.10"/"0.20"/"19.90" → `"3373.30"` where `SUM(TO_NUMBER(…))` → `3373.2999999999997`; a float among the values fails the query (`500 "DEC_SUM: 0.5 is a float …"`) |
| `DEC_SPLIT("10", 3)`, `DEC_SPLIT("100", [50, 30, 20])`, `DEC_SPLIT("0.05", 3)`, `DEC_SPLIT("-10", 3)` | `["3.33","3.33","3.34"]`, `["50.00","30.00","20.00"]`, `["0.01","0.02","0.02"]`, `["-3.33","-3.33","-3.34"]` (after 3.1.2, card #1139: parts of scale 2 by default that add up exactly; extra cents to the largest remainders, the last parts on a tie; `DEC_SPLIT("10.005", 3)` → `500 "… has more digits than the scale 2; round it first"`) |
| `LET a = ["9.00", "100.00", "-12.50", null]` then `MAX(a)`, `DEC_MAX(a)`, `DEC_MIN(a)`, `DEC_AVG(a)`, `DEC_AVG(a, 2)`, `DEC_ABS("-12.50")`, `DEC_NEG("12.50")` | `"9.00"` (**text order**: "9" > "1"), `"100.00"`, `"-12.50"`, `"32.166666666666666666666666667"`, `"32.17"`, `"12.50"`, `"-12.50"` (after 3.2.0, observed 2026-12-02 on a build of `main`: DEC_MIN/DEC_MAX compare as decimals and return the value as given; `DEC_AVG(arr, scale?, mode?)` keeps at least the digits its values had (`["10.00","20.00"]` → `"15.00"`); a float → `500 "DEC_MAX: 1.5 is a float …"`) |
| `DEC_FORMAT("12345.6")`, `DEC_FORMAT("1234567.125", 2, "fr")`, `DEC_FORMAT("2.665", 2, null, "half_up")`, `NUMBER_FORMAT("98765432109876543.21", 2)` | `"12,345.60"`, `"1 234 567,12"` (narrow no-break spaces; half_even by default), `"2.67"`, `"98,765,432,109,876,543.21"` (after 3.2.0, observed 2026-12-02 on a build of `main`: `DEC_FORMAT(x, decimals = 2, locale \| {decimal, thousands}, mode?)`; NUMBER_FORMAT now also takes a decimal as text and formats its digits, no float in between) |
| `FOR a IN ["100.00", "9.00", "-1", "10.5"] SORT a RETURN a`, the same with `SORT DEC_KEY(a)` | `["-1","10.5","100.00","9.00"]` (text order), `["-1","9.00","10.5","100.00"]` (after 3.2.0, observed 2026-12-02 on a build of `main`, card #1143: a key that sorts as the decimal; "2.5" and "2.50" share it) |
| `SUM([])`, `AVG([])`, `MAX([])` | `-0.0`, `null`, `null` (since 2.9.5 `SUM([])` → `0`) |
| `SUM` of ten `0.1`, `AVG([0.1,0.2,0.3])` | `1.0`, `0.19999999999999998` after 2.7.3 (exact sum, rounded once; through 2.7.3 a running f64 sum: `0.9999999999999999`, `0.20000000000000004`). Also in `COLLECT … AGGREGATE`. `+` still rounds each step: `0.1 + 0.2` → `0.30000000000000004` |
| `SUM(FOR … RETURN …)` over zero rows | `-0.0` (since 2.9.5: `0`) |
| `PERCENTILE([1,2,3,4,5,6,7,8,9,10], 90)` | `9.0` (write the list or `1..10`; `[1..10]` is a nested array). After 2.13.0 also a `COLLECT … AGGREGATE p = PERCENTILE(x, 90)`, as is `APPROX_COUNT_DISTINCT(x)` (sdbql.md, COLLECT) |
| `PERCENTILES([1,2,3,4,5,6,7,8,9,10], [50, 90])`, `PERCENTILES([1,2,3,4], [50], "interpolation")` | `[5.0, 9.0]`, `[2.5]` (after 3.2.0, observed 2026-12-02 on a build of `main`: ranks 0–100 like PERCENTILE, one sort; a bad rank → `null` in its slot. Also `COLLECT … AGGREGATE p = PERCENTILES(x, [50, 95, 99])`, see sdbql.md) |
| `STDDEV([3,1,2,2])` / `STDDEV_SAMP` / `VARIANCE` / `VAR_SAMP` | `0.707…` / `0.816…` / `0.5` / `0.666…` |
| `COUNT_DISTINCT([3,1,2,2])`, `PRODUCT([3,1,2,2])` | `3`, `12.0` |
| `COUNT([1,2])` / `LENGTH([1,2])` | `2` |
| `SAFE_DIV(3, 0)`, `SAFE_DIV(3, 0, 0)`, `null / 4`, `SAFE_DIV(null, 4)`, `SAFE_DIV(1, 4)` | `null`, `0`, `0` (**`/` reads null as 0**), `null`, `0.25` (after 3.2.0, observed 2026-12-02 on a build of `main`: a fallback (null by default) when b is 0 or either side is not a number) |
| `WIDTH_BUCKET(42, 0, 100, 10)`, `WIDTH_BUCKET(-1, 0, 100, 10)`, `WIDTH_BUCKET(100, 0, 100, 10)` | `5`, `0`, `11` (after 3.2.0, observed 2026-12-02 on a build of `main`: SQL's; reversed when low > high) |
| `HISTOGRAM([12, 48, 51, 230, 900], [0, 50, 250, 1000])`, `HISTOGRAM([1, 2, 2, 3, 4], 3)` | `[{min:0,max:50,count:2},{min:50,max:250,count:2},{min:250,max:1000,count:1}]`, `[{min:1,max:2,count:1},{min:2,max:3,count:2},{min:3,max:4,count:2}]` (after 3.2.0, observed 2026-12-02 on a build of `main`: edges, or a count of equal buckets between `low?` and `high?` (the data's by default); a bucket holds its min, the last also its max; out of range dropped) |

### Arrays

| Call | Result |
|------|--------|
| `FIRST([1,2])`, `LAST([1,2])`, `NTH([1,2], 1)` | `1`, `2`, `2` |
| `SLICE([1,2,3], 1, 1)` | `[2]` |
| `PUSH([1], 2)`, `APPEND([1], [2])` | `[1,2]` |
| `UNION([1,2], [2,3])` | `[1,2,3]` — **deduplicates** (AQL's UNION keeps duplicates) |
| `UNION_DISTINCT([1,2], [2,3])`, `INTERSECTION(…)`, `MINUS([1,2], [2])` | `[1,2,3]`, `[2]`, `[1]` |
| `UNIQUE([1,1,2])`, `SORTED([2,1])`, `REVERSE([1,2])` | `[1,2]`, `[1,2]`, `[2,1]` |
| `LET e = [{user:"a",n:1},{user:"b",n:2},{user:"a",n:3},{n:4}]` then `DISTINCT_BY(e, "user")[*].n`, `DISTINCT_BY(e, x -> x.user)[*].n` | `[1,2,4]`, `[1,2,4]` (after 3.1.2, card #1137: first item per key, in order; a missing/null key is one more key; `UNIQUE` compares whole values, `KEY_BY` keeps the last) |
| `FLATTEN([[1],[2,[3]]])`, `FLATTEN(…, 2)` | `[1,2,[3]]`, `[1,2,3]` |
| `RANGE(1, 3)` | `[1,2,3]` |
| `POSITION([1,2], 2)`, `INDEX_OF([5,6], 6)`, `CONTAINS_ARRAY([1], 1)` | `true`, `1`, `true` |
| `REMOVE_VALUE([1,2,1], 1)` | `[2]` |
| `TAKE([1,2,3], 2)`, `DROP([1,2,3], 1)`, `CHUNK([1,2,3,4], 2)` | `[1,2]`, `[2,3]`, `[[1,2],[3,4]]` |
| `ZIP(["a"], [1])` | `{a: 1}` |
| `SLIDING_WINDOW([1,2,3,4,5], 3)`, `SLIDING_WINDOW([1,2,3,4,5], 2, 2)`, `SUM_BY([{q:2},{q:3}], "q")` | `[[1,2,3],[2,3,4],[3,4,5]]`, `[[1,2],[3,4]]` (whole windows only), `5` (after 3.2.0, observed 2026-12-02 on a build of `main`; lambda forms below) |

### Lambdas (`x -> expr`, `(acc, x) -> expr`)

| Call | Result |
|------|--------|
| `MAP([1,2], x -> x * 2)` | `[2,4]` |
| `FILTER([1,2,3], x -> x > 1)` | `[2,3]` |
| `REDUCE([1,2,3], (acc, x) -> acc + x, 10)` | `16` |
| `SCAN([1,2,3,4], (acc, x) -> acc + x, 0)` | `[1,3,6,10]` (after 3.2.0, observed 2026-12-02 on a build of `main`: REDUCE keeping each step, the initial value not in it) |
| `SUM_BY([{q:2,p:10},{q:1,p:5.5}], i -> i.q * i.p)` | `25.5` (after 3.2.0, observed 2026-12-02 on a build of `main`: SUM's exact arithmetic without the MAP array; a path string works too) |
| `PARTITION([1,2,3,4], x -> x % 2 == 0)`, `[1,2,3] \|> PARTITION(x -> x > 1)` | `{pass:[2,4], fail:[1,3]}`, `{pass:[2,3], fail:[1]}` (after 3.2.0, observed 2026-12-02 on a build of `main`: one pass; `PARTITION BY` in `OVER` unchanged) |
| `LET items = [{n:"a",s:3},{n:"b",s:9},{n:"c",s:9},{n:"d",s:1}]` then `TOP_K(items, 2, i -> i.s)[*].n`, `TOP_K(items, 2, "s", "asc")[*].n`, `TOP_K([5, 1, 4], 2)` | `["b","c"]`, `["d","a"]`, `[5,4]` (after 3.2.0, observed 2026-12-02 on a build of `main`, card #1144: largest first by default, ties in input order, O(n + k log k); measured 35 ms less than `TAKE(SORT_BY(…), 10)` on 200k) |
| `FIND([5,6,7], x -> x > 5)` | `6` |
| `EVERY([1,2], x -> x > 0)` / `ALL(…)` | `true` |
| `SOME([1,2], x -> x > 1)` | `true` (`ANY(` is taken by the quantifier syntax — parse error) |
| `NONE([1,2], x -> x > 5)` | `true` |
| `GROUP_BY([3,1,2], x -> x)` | `[{key, items}, …]` |
| `SORT_BY([3,1,2], x -> x)` | `[1,2,3]` |
| `FILTER_KEYS({a:1, _b:2}, k -> !STARTS_WITH(k, "_"))` | `{a: 1}` |
| `MAP_VALUES(obj, v -> …)`, `MAP_KEYS(obj, k -> …)` | object in, object out (array → error) |

### Objects / documents

| Call | Result |
|------|--------|
| `MERGE({a:1}, {b:2})` | `{a:1, b:2}` |
| `MERGE([{a:1}, {b:2}, {a:3}])` | `{a:3, b:2}` after 2.13.0 (one array = the objects to merge); through 2.13.0 `MERGE: all arguments must be objects` |
| `MERGE({o:{a:1}}, {o:{b:2}})` | `{o:{b:2}}` (shallow) |
| `MERGE_RECURSIVE({o:{a:1}}, {o:{b:2}})` | `{o:{a:1, b:2}}` |
| `KEEP({a:1,b:2}, "a")`, `KEEP(doc, ["a","b"])` | `{a:1}` |
| `UNSET({a:1,b:2}, "a")` | `{b:2}` |
| `ATTRIBUTES({a:1,b:2})`, `VALUES({a:1})`, `ENTRIES({a:1})` | `["a","b"]`, `[1]`, `[["a",1]]` |
| `FROM_ENTRIES([["a",1]])` | `{a:1}` |
| `HAS({a:1}, "a")`, `GET({a:{b:5}}, "a.b", 0)` | `true`, `5` |
| `LET d = {address: {city: null}, "a.b": 1, tags: ["x"]}` then `HAS(d, "address.city")`, `HAS(d, "address.zip")`, `HAS(d, "a.b")`, `HAS(d, ["address","city"])`, `HAS(d, "tags.0")`, `HAS({address: "Paris"}, "address.city")` | `true`, `false`, `true`, `true`, `true`, `false` (after 3.1.2, card #1135: a dotted path or segments as GET; null counts as present; a literal dotted top-level key first; through 3.1.2 `HAS` read the top level only) |
| `DOCUMENT("emp/ann")`, `DOCUMENT("emp", "ann")`, `DOCUMENT("emp", ["ann","bob"])` | doc / doc / array; missing → `null` |
| `PARSE_KEY("users/ada")`, `PARSE_COLLECTION("users/ada")` | `"ada"`, `"users"` |
| `COLLECTION_COUNT("emp")` | `4` |

### Types and casts

| Call | Result |
|------|--------|
| `IS_NULL`, `IS_STRING`, `IS_NUMBER`, `IS_ARRAY`, `IS_OBJECT`, `IS_BOOLEAN`, `IS_EMPTY([])` | `true` for the matching type |
| `TYPEOF([])`, `TYPEOF(null)`, `TYPEOF(NOW())` | `"array"`, `"null"`, `"number"` |
| `TO_NUMBER("12")`, `TO_NUMBER("x")` | `12`, `0` |
| `TO_STRING(12)`, `TO_BOOL(0)`, `TO_ARRAY(1)` | `"12"`, `false`, `[1]` |
| `COALESCE(null, 1)`, `NOT_NULL(null, 2)`, `NULLIF(1, 1)` | `1`, `2`, `null` |
| `LET u = {nickname: "  ", name: "Ann", phone: null, tags: [1, null]}` then `COALESCE(u.nickname, u.name)`, `COALESCE_EMPTY(u.nickname, u.name)`, `BLANK_TO_NULL(u.nickname)`, `COMPACT(u)`, `COMPACT(u, true)` | `"  "`, `"Ann"`, `null`, `{nickname:"  ", name:"Ann", tags:[1,null]}`, `{…, tags:[1]}` (after 3.2.0, observed 2026-12-02 on a build of `main`: COALESCE_EMPTY skips null, blank text, `[]`, `{}`; COMPACT drops null array items / null-valued keys, deep with `true`) |
| `FLATTEN_OBJECT({a: {b: 1, c: {d: [1]}}, e: {}})`, `UNFLATTEN_OBJECT({"a.b": 1, "a.c": 2})`, `FLATTEN_OBJECT({a: {b: 1}}, "_")` | `{"a.b":1, "a.c.d":[1], "e":{}}`, `{a:{b:1, c:2}}`, `{"a_b":1}` (after 3.2.0, observed 2026-12-02 on a build of `main`: arrays and empty objects are values, so they round-trip; `UNFLATTEN_OBJECT({"a": 1, "a.b": 2})` → `500 "… 'a' is both a value and an object"`) |
| `IS_IP("10.1.2.3")`, `IS_IP("2001:db8::1", 4)`, `IS_IP("10.01.2.3")`, `IS_IPV6("::1")`, `CIDR_CONTAINS("10.0.0.0/8", "10.200.3.4")`, `CIDR_CONTAINS(["10.0.0.0/8", "172.16.0.0/12"], "172.20.1.1")`, `CIDR_CONTAINS("10.0.0.0/8", "::ffff:10.0.0.1")`, `CIDR_CONTAINS("10.0.0.0/8", "nope")` | `true`, `false`, `false` (no leading zeros), `true`, `true`, `true`, `true`, `false` (after 3.2.0, observed 2026-12-02 on a build of `main`: IPv4 and IPv6; a bad address is in no network, a bad network → `500 "CIDR_CONTAINS: '10.0.0.0/33' is not a network …"`) |
| `NORMALIZE_PHONE("06 12 34 56 78", "FR")`, `NORMALIZE_PHONE("06 1234 5678", "IT")`, `NORMALIZE_PHONE("0612345678", "FR", "international")`, `NORMALIZE_PHONE("0612345678")`, `IS_PHONE("+44 20 7946 0958")`, `PHONE_COUNTRY("+44 20 7946 0958")` | `"+33612345678"`, `"+390612345678"` (Italy keeps its 0), `"+33 6 12 34 56 78"`, `null` (no + and no country), `true`, `"GB"` (after 3.2.0, observed 2026-12-02 on a build of `main`, card #1146: libphonenumber's plans; formats e164, international, national, rfc3966) |
| `JSON_PATCH({a: 1, b: [1]}, [{op: "replace", path: "/a", value: 2}, {op: "add", path: "/b/-", value: 3}])`, `MERGE_PATCH({a: 1, b: {c: 2, d: 3}}, {b: {c: null}})`, `RENAME_KEYS({fname: "Ann", x: 1}, {fname: "first_name"})` | `{a:2, b:[1,3]}`, `{a:1, b:{d:3}}`, `{first_name:"Ann", x:1}` (after 3.2.0, observed 2026-12-02 on a build of `main`: RFC 6902 all or nothing — a failed `test` → `500 "JSON_PATCH: operation 0 (…): Test operation failed"`; RFC 7386 merge, null removes) |
| `UUIDV7_TIMESTAMP("0190163d-8694-739b-aea5-966c26f8ad91")`, `ULID_TIMESTAMP("01ARZ3NDEKTSV4RRFFQ69G5FAV")`, `UUIDV7_TIMESTAMP(UUID_V4())` | `1718360049300`, `1469922850259`, `null` (after 3.2.0, observed 2026-12-02 on a build of `main`: ms since the epoch, from the id itself) |
| `SEMVER_COMPARE("1.10.0", "1.9.0")`, `SEMVER_COMPARE("1.0.0-rc.1", "1.0.0")`, `SEMVER_SATISFIES("1.4.2", "^1.2.0")`, `SEMVER_SATISFIES("2.0.0", "^1.2.0 \|\| >=3")`, `SEMVER_SATISFIES("1.3.0-beta", "^1.2.0")` | `1`, `-1`, `true`, `false`, `false` (after 3.2.0, observed 2026-12-02 on a build of `main`: npm ranges `^ ~ >= < x * a - b \|\|`; a pre-release only where a comparator of that version has one; a version that does not parse → false / null, a bad range → error) |
| `IF(1 > 0, "y", "n")` | `"y"` |

### Dates

Timestamps are **epoch milliseconds** (`DATE_NOW()`, `NOW()` return numbers);
string results are ISO 8601 with milliseconds and `Z`.

| Call | Result |
|------|--------|
| `DATE_ISO8601(0)` | `"1970-01-01T00:00:00.000Z"` |
| `DATE_TIMESTAMP("2025-01-01T00:00:00Z")` | `1735689600000` |
| `DATE_YEAR("2025-01-01")`, `DATE_MONTH(…)`, `DATE_DAYOFWEEK("2025-01-05")` | `2025`, `1`, `0` (Sunday) |
| `DATE_ADD("2025-01-31", 1, "month")` | `"2025-02-28T00:00:00.000Z"` (clamped) |
| `DATE_SUBTRACT("2025-03-01", 1, "day")` | `"2025-02-28T00:00:00.000Z"` |
| `DATE_DIFF("2025-01-01", "2025-03-01", "days")` | `59` |
| `DURATION("1h30m")`, `DURATION("P1DT2H")`, `DURATION("-5m")`, `DATE_ADD("2026-12-01T10:00:00Z", DURATION("1h30m"), "ms")` | `5400000`, `93600000`, `-300000`, `"2026-12-01T11:30:00.000Z"` (after 3.1.2, card #1138: ms of an ISO or compact duration, units w d h m s ms largest first; `DURATION("P1M")` → `500 "… counts months or years, which have no fixed length; add them to a date with DATE_ADD(date, 'P1M')"`; `"30m1h"` → `500 "… is not a duration …"`) |
| `DATE_FORMAT("2025-03-04T05:06:07Z", "%Y-%m-%d")` | `"2025-03-04"` (strftime) |
| `DATE_TRUNC("2025-03-04T05:06:07Z", "month")` | `"2025-03-01T00:00:00.000Z"` |
| `TIME_BUCKET("2025-01-01T10:07:00Z", "5m")` | `"2025-01-01T10:05:00.000Z"` |
| `DATE_OVERLAPS("2026-12-01T09:00:00Z", "2026-12-01T10:00:00Z", "2026-12-01T10:00:00Z", "2026-12-01T11:00:00Z")`, the same with a 5th arg `true`, `DATE_OVERLAPS("2026-12-01", null, "2027-06-01", "2027-07-01")` | `false` (half-open `[start, end)`: back to back is no overlap), `true` (inclusive), `true` (null end = open-ended, null start = distant past) (after 3.2.0, observed 2026-12-02 on a build of `main`) |
| `DATE_BUSINESS_DAYS("2026-12-07", "2026-12-14")`, `DATE_BUSINESS_DAYS("2026-12-21", "2027-01-04", ["2026-12-25", "2027-01-01"])`, `DATE_BUSINESS_DAYS("2026-12-14", "2026-12-07")`, `DATE_ADD_BUSINESS_DAYS("2026-12-24T09:00:00Z", 2, ["2026-12-25"])`, `DATE_ADD_BUSINESS_DAYS("2026-12-14T08:00:00Z", -1)` | `5` (Mon → next Mon, `[start, end)` like DATE_DIFF, **not** Excel's inclusive NETWORKDAYS), `8`, `-5`, `"2026-12-29T09:00:00.000Z"`, `"2026-12-11T08:00:00.000Z"` (after 3.2.0, observed 2026-12-02 on a build of `main`: `(…, holidays?, timezone?, weekend?)`; weekend as DATE_DAYOFWEEK numbers, `[0, 6]` by default, `[5, 6]` for Fri–Sat; holidays as `"YYYY-MM-DD"`; the wall-clock time is kept) |
| `DATE_AGE("1990-06-15", "2026-12-02")`, `DATE_AGE("2024-02-29", "2025-02-28")`, `DATE_AGE("2024-02-29", "2025-03-01")` | `{years:36, months:5, days:17}`, `{years:0, months:11, days:30}`, `{years:1, months:0, days:1}` (after 3.2.0, observed 2026-12-02 on a build of `main`: `DATE_AGE(start, at = now, timezone?)`; a month is complete on the same day of the month) |
| `LET d = [100, 120, 90, 150, null, 130]` then `MOVING_AVG(d, 3)`, `MOVING_AVG(d, 3, 3)`, `EMA([10, 20, 30], 0.5)`, `EMA([10, 20, 30], 3)`, `PCT_CHANGE([100, 110, 99, 0, 5])`, `PCT_CHANGE([100, 50, 200, 100], 2)`, `CUMULATIVE_SUM([1, 2, null, 3])`, `CUMULATIVE_SUM(["100.00", "-30.10", "5.05"])` | `[100.0,110.0,103.33333333333333,120.0,120.0,140.0]` (nulls skipped in the window), `[null,null,103.33…,120.0,null,null]` (3 values at least), `[10.0,15.0,22.5]`, the same (span 3 = alpha 0.5), `[null,10.0,-10.0,-100.0,null]` (**percent**, null from 0), `[null,null,100.0,100.0]`, `[1,3,3,6]`, `["100.00","69.90","74.95"]` (exact, text) (after 3.2.0, observed 2026-12-02 on a build of `main`: as long as the input; `{t, v}` objects come back as the same objects in time order with `v` replaced; `MOVING_AVG(series, "7d")` windows by time, `t` in ms) |
| `SESSIONIZE([{at: "2026-12-01T10:00:00Z"}, {at: "2026-12-01T10:10:00Z"}, {at: "2026-12-01T11:00:00Z"}], "30m", "at")[*].count` | `[2, 1]` (after 3.2.0, observed 2026-12-02 on a build of `main`, card #1145: `[{start, end, duration, count, events}]`; time at the path or t/ts/time/at, ms or a date) |

### Geo, vector, fulltext

See indexes-search.md: `DISTANCE(lat1, lon1, lat2, lon2)` (meters),
`GEO_DISTANCE(p1, p2)`, `GEO_POINT(lat, lon)` (→ GeoJSON `[lon, lat]`),
`NEAR(coll, center, radius, field)`, `FULLTEXT(coll, field, q, …)`,
`VECTOR_SEARCH(coll, index, vec, k, opts?)`, `VECTOR_SIMILARITY`,
`VECTOR_DISTANCE(a, b, "euclidean")`.

### Added after 3.4.0 (observed 2026-12-05 on a build of `main`)

45 functions. Each call below was run on that build and returned the value
shown. Not in 3.4.0 or earlier (`Unknown function: …` there).

**Statistics of pairs** — `(ys, xs)`, the dependent variable first as in SQL;
a pair counts when both values are numbers; null when there are too few pairs
or nothing varies. Also COLLECT aggregates (`CORR(d.y, d.x)`, see sdbql.md).

| Call | Result |
|------|--------|
| `CORR([2, 4, 6, 9], [1, 2, 3, 4])` | `0.9943767126843689` |
| `COVAR_POP([2, 4, 6, 9], [1, 2, 3, 4])` / `COVAR_SAMP(…)` | `2.875` / `3.8333333333333335` |
| `REGR_SLOPE(…)`, `REGR_INTERCEPT(…)`, `REGR_R2(…)` (same arrays) | `2.3`, `-0.5`, `0.9887850467289719` |
| `CORR([1, 2, null, 4], [1, "x", 3, 5])` | `1.0` (two pairs left) |
| `CORR([1, 1, 1], [1, 2, 3])`, `CORR([1], [1])`, `CORR(null, [1])` | `null` each |
| `CORR([1, 2], [1])` | error `CORR: the two arrays must have the same length (2 and 1)` |

**Events** — events are objects; the time is read at `t`, `ts`, `time` or
`at` (ms or a date string) unless `time` names a path.

| Call | Result |
|------|--------|
| `FUNNEL(ev, ["view", "cart", "buy"], null, {by: "user"})` | `[{step, index, count, rate, step_rate}, …]`, one row per step |
| `FUNNEL(ev, ["view", "cart"], "1m", {by: "user"})` | steps must follow within 1 minute of the first step's event (also `60000`) |
| `FUNNEL(ev, ["a", "b"], "1h", {by: "who.id", time: "when", field: "kind"})` | paths for the actor, the time and where a text step is read (`type` by default) |
| `RETENTION(ev, "week", {by: "u"})` with `ev = [{u: 1, t: "2026-01-05"}, {u: 2, t: "2026-01-06"}, {u: 1, t: "2026-01-13"}, {u: 2, t: "2026-01-12"}, {u: 1, t: "2026-01-20"}, {u: 3, t: "2026-01-14"}]` | `[{cohort: "2026-01-05", size: 2, retained: [2, 2, 1], rates: [1.0, 1.0, 0.5]}, {cohort: "2026-01-12", size: 1, retained: [1, 0], rates: [1.0, 0.0]}]` (weeks start on Monday; index 0 is the cohort's own period) |
| `RETENTION(ev, "day", {by: "u", first: "signup", returning: "order"})` | the cohort starts at an actor's first `signup` and counts the periods with an `order` (so `retained[0]` may be 0) |
| `FUNNEL([{type: "view", when: 1000}], ["view"])` | error `FUNNEL: no event has a time at t, ts, time, at: name its field with the option 'time'` (same for `RETENTION`): objects without a time are not counted as nothing |
| `RETENTION(ev, "week")` | error `RETENTION requires 3 arguments: events, period ("day", "week", "month"), options ({by: "user_id"} at least)`; other options `time`, `field`, `timezone`, `periods` |

**Series** (arrays of numbers, or of `{t, v}` with `t` in ms)

| Call | Result |
|------|--------|
| `LTTB([1, 5, 2, 8, 3, 9, 4, 7, 2, 6], 4)` | `[1, 8, 2, 6]` (first, last, and the points that keep the shape) |
| `TIME_WEIGHTED_AVG([{t: 0, v: 10}, {t: 1000, v: 20}, {t: 4000, v: 0}])` | `17.5` (each value held until the next point) |
| `TIME_WEIGHTED_AVG(…same…, "linear")` | `11.25` |
| `TIME_WEIGHTED_AVG([{t: 0, v: 10}, {t: 1000, v: 20}], "locf", 3000)` | `16.666666666666668` (last value lasts until `end`) |
| `ZSCORE([2, 4, 4, 4, 5, 5, 7, 9])` | `[-1.5, -0.5, -0.5, -0.5, 0.0, 0.0, 1.0, 2.0]` |
| `ZSCORE([10, 10, 11, 10, 50], 3)` | `[null, null, null, -0.707…, 84.14…]` (each point against the 3 before it; also `"7d"`) |
| `TIME_WEIGHTED_AVG(s, "locf", "2026-12-05T18:00:00Z")` with `s = [{t: "2026-12-05T10:00:00Z", v: 10}, {t: "2026-12-05T11:00:00Z", v: 20}, {t: "2026-12-05T14:00:00Z", v: 99}]` | `58.25`: these three read a time written as a date (at `t`, `ts` or `time`) and sort by it; the older series functions (`RATE`, `RESAMPLE`…) still read numbers only. Text that is no date: error `TIME_WEIGHTED_AVG: a point's time is neither milliseconds nor a date: "soon"` |

**Geo** (`[lon, lat]` pairs, `{lat, lon}` or GeoJSON, as the other geo functions)

| Call | Result |
|------|--------|
| `GEOHASH_ENCODE([2.3522, 48.8566], 7)` / `GEOHASH_ENCODE(48.8566, 2.3522, 5)` | `"u09tvw0"` / `"u09tv"` (two numbers are lat, lon; precision 1–12, default 12) |
| `GEOHASH_DECODE("u09tvw0")` | `{lat: 48.856887…, lon: 2.351760…, bbox: [min_lon, min_lat, max_lon, max_lat]}` |
| `GEO_CENTROID({type: "Polygon", coordinates: [[[0,0],[4,0],[4,2],[0,2],[0,0]]]})` | `{"type": "Point", "coordinates": [2.0, 1.0]}` |
| `GEO_BBOX({type: "LineString", coordinates: [[-3, 5], [4, -2], [1, 9]]})` | `[-3.0, -2.0, 4.0, 9.0]` |
| `GEO_LENGTH(<Paris–Lyon–Marseille LineString>)` | `669117.68…` metres; a polygon gives its perimeter, a point `0.0`, a position off the globe (lat 95) `null` as in `GEO_DISTANCE` |
| `GEO_BEARING([0, 0], [10, 0])`, `GEO_BEARING([2.3522, 48.8566], [4.8357, 45.764])` | `90.0`, `150.51…` (degrees clockwise from north) |

**Text**

| Call | Result |
|------|--------|
| `TEXT_CHUNK("alpha beta gamma delta epsilon zeta", 12)` | `["alpha beta", "gamma delta", "epsilon zeta"]` (size in characters; ends at a paragraph, line, sentence, then word) |
| `TEXT_CHUNK("The first sentence is here. The second one follows it closely. A third closes.", 40, 10)` | `["The first sentence is here.", "is here. The second one follows it", "it closely. A third closes."]` (each piece starts with the last whole words, ≤ 10 characters, of the one before) |
| `TEXT_CHUNK("abcdefghijklmnopqrstuvwxyz", 10, 3)` | `["abcdefghij", "hijklmnopq", "opqrstuvwx", "vwxyz"]` (no spaces: the overlap is in characters) |
| `STRIP_HTML("<p>Hello <b>world</b> &amp; co.</p><script>x</script><ul><li>one</li><li>two</li></ul>")` | `"Hello world & co.\n\none\ntwo"` (not a sanitiser: `SANITIZE` is) |
| `JARO_WINKLER("MARTHA", "MARHTA")`, `JARO_WINKLER("DWAYNE", "DUANE")` | `0.9611111111111111`, `0.8400000000000001` |
| `SNAKE_CASE("HTTPServer errorCode")`, `CAMEL_CASE("http_server error-code")`, `KEBAB_CASE("sha256Hash Value")` | `"http_server_error_code"`, `"httpServerErrorCode"`, `"sha256-hash-value"` |
| `FORMAT("%s has %d items (%.1f%%), id %05d, %x", "Ada", 3, 42.55, 42, 255)` | `"Ada has 3 items (42.5%), id 00042, ff"` |
| `FORMAT("%2$s %1$s", "world", "hello")`, `FORMAT("x%sy", null)` | `"hello world"`, `"xy"` (a null writes nothing) |
| `FORMAT("%d", "x")` | error `FORMAT: %d takes a number, not string` |
| `FORMAT("%.4x", 255)` | `"00ff"` (a precision on `%d %x %X %o %b` is the least number of digits; as in C it turns the `0` flag off, `%08.4x` gives `"    00ff"`, and `%.0d` of 0 gives `""`) |
| `REGEX_COUNT("a1b22c333", "[0-9]+")`, `REGEX_COUNT("Hello hello", "hello", true)` | `3`, `2` |
| `REGEX_COUNT("abc", "")` | `4`: as many as `REGEX_MATCHES` returns, empty matches included |
| `NUMBER_TO_WORDS(1234)` | `"one thousand two hundred thirty-four"` |
| `NUMBER_TO_WORDS(80, "fr")`, `(91, "fr")`, `(91, "fr-BE")`, `(80, "fr-CH")` | `"quatre-vingts"`, `"quatre-vingt-onze"`, `"nonante et un"`, `"huitante"` |
| `NUMBER_TO_WORDS(1250.5, "fr", "EUR")` | `"mille deux cent cinquante euros et cinquante centimes"` (EUR USD GBP CHF CAD; locales en, fr, fr-BE, fr-CH) |

**Validators** — always `true`/`false`, never null; spaces ignored (`IS_VAT` also ignores dots and dashes; `IS_BIC("DEUT-DE-FF")` is `false`).

| Call | Result |
|------|--------|
| `IS_VAT("FR40303265045")`, `IS_VAT("FR41303265045")`, `IS_VAT("DE136695976")` | `true`, `false`, `true` |
| `IS_VAT("40303265045", "FR")`, `IS_VAT("DE136695976", "FR")` | `true`, `false` (with a country the prefix is optional) |
| `IS_BIC("BNPAFRPP")`, `IS_BIC("BNPAFRPPXXX")`, `IS_BIC("BNPAZZPP")` | `true`, `true`, `false` (8 or 11 characters, a real country code) |
| `IS_NIR("2 55 08 14 168 025 38")`, `IS_NIR("255081416802539")` | `true`, `false` (French social security number, key checked, `2A`/`2B`; month 01–12 or 20 and up, so `IS_NIR("255131416802521")` is `false` with a right key) |

**Calendar**

| Call | Result |
|------|--------|
| `CRON_NEXT("*/15 * * * *", "2026-12-05T10:07:00Z")` | `"2026-12-05T10:15:00.000Z"` |
| `CRON_NEXT("0 9 * * MON-FRI", "2026-12-05T10:07:00Z", "Europe/Paris")` | `"2026-12-07T08:00:00.000Z"` (09:00 in Paris) |
| `CRON_NEXT("0 0 31 2 *", "2026-12-05T10:07:00Z")` | `null` (never comes) |
| `CRON_MATCHES("0 9 * * 1-5", "2026-12-07T09:00:00Z")` | `true`; without a date both read the clock (and are not served from the query cache); a `null` date gives `null` |
| `CRON_NEXT("30 2 * * *", "2026-10-25T00:30:00Z", "Europe/Paris")` | `"2026-10-25T01:30:00.000Z"`: the first minute `CRON_MATCHES` accepts, so a local time that comes twice (October) is taken twice, one that does not exist (March) is skipped; `SAT-SUN` and `5-0` are ranges ending on Sunday |
| `HOLIDAYS("FR", 2026)` | `["2026-01-01", "2026-04-06", "2026-05-01", "2026-05-08", "2026-05-14", "2026-05-25", "2026-07-14", "2026-08-15", "2026-11-01", "2026-11-11", "2026-12-25"]` |
| `HOLIDAYS("FR", 2026, {region: "alsace-moselle"})` | adds `"2026-04-03"` and `"2026-12-26"` |
| `HOLIDAYS("DE", 2026, {names: true})[1]` | `{date: "2026-04-03", name: "Good Friday", local_name: "Karfreitag"}` |
| `DATE_BUSINESS_DAYS("2026-12-21", "2026-12-31", HOLIDAYS("FR", 2026))` | `7` (8 without the holidays) |
| `HOLIDAYS("US", 2026)` | error `HOLIDAYS: no calendar for 'US' (known: BE, DE, FR, LU)` |

Cron expressions have 5 fields (minute hour day-of-month month day-of-week),
lists, ranges, steps, month and day names, `@daily` and friends; when both day
fields are restricted either one matches, as cron does.

**Vectors**

| Call | Result |
|------|--------|
| `VECTOR_AVG([[1, 2], [3, 6], null])` | `[2.0, 4.0]` (also an aggregate; vectors of different dimensions are an error) |
| `MMR(c, [0.9, 0.44], 3)[*].k` with `c = [{k: "a", embedding: [1, 0]}, {k: "b", embedding: [0.98, 0.2]}, {k: "c", embedding: [0.6, 0.8]}, {k: "d", embedding: [0, 1]}]` | `["b", "d", "c"]`: the closest, then what is close and unlike the picks (`lambda` 0.5); the candidates themselves come back |
| `MMR(c, [0.9, 0.44], 3, 1)[*].k`, `MMR(c, [0.9, 0.44], 3, 0)[*].k` | `["b", "a", "c"]` (lambda 1 = relevance alone), `["b", "d", "c"]` (0 = variety alone after the first pick, the closest; ties go to the closer to the query) |
| `MMR([{k: "a", e: [1, 0]}, {k: "b", e: [0, 1]}], [1, 0.1], 1, 0.5, "e")` | `[{"e": [1, 0], "k": "a"}]`: candidates are vectors, or objects with the vector at `embedding` (or the path given) |
| `MMR([{k: "a"}], [1, 0], 1)` | error `MMR: candidate 1 has no vector at 'embedding'`; cosine similarity; a query equal to a candidate ties every later pick at lambda 0.5 |

**Arrays and lambdas**

| Call | Result |
|------|--------|
| `CONTAINS_ANY([1, 2, 3], [3, 9])`, `CONTAINS_ALL([1, 2, 3], [3, 9])` | `true`, `false` |
| `CONTAINS_ANY("hello world", ["xyz", "wor"])` | `true` (in a text: substrings) |
| `CONTAINS_ANY([1], [])`, `CONTAINS_ALL([1], [])` | `false`, `true` |
| `TAKE_WHILE([1, 2, 5, 1, 2], x -> x < 3)`, `DROP_WHILE(…)` | `[1, 2]`, `[5, 1, 2]` |
| `FIND_INDEX([1, 2, 5, 1, 2], x -> x > 2)`, `FIND_INDEX([1, 2], x -> x > 9)` | `2`, `-1` |

**Crypto**

| Call | Result |
|------|--------|
| `HMAC_SHA512("key", "The quick brown fox jumps over the lazy dog")` | `"b42af09057bac1e2…2ebeeb3a"` (128 hex characters) |
| `BCRYPT_VERIFY("$2a$12$R9h/cIPz0gi.URNNX3kh2OPST9/PgBkqquzi.Ss7KIUgO2t0jWMUW", "abc123xyz")` | `true` (hash first, as `ARGON2_VERIFY`; null in, null out) |
| `BCRYPT_VERIFY("not a hash", "x")` | error `BCRYPT_VERIFY: invalid hash format` (also for a cost below 4 or written on one digit); a cost above 14 is refused; at most 64 calls per query, shared with Argon2 |

There is no `BCRYPT_HASH`: hash new passwords with `ARGON2_HASH`.

**Graph measures** over an edge collection (each `(edge_collection, options?)`,
one object per node, all rows unless `limit` is given). Run on `links`, edges
`n/a→n/b→n/c→n/a`, `n/c→n/d→n/e`, `n/f→n/g`:

| Call | Result |
|------|--------|
| `CONNECTED_COMPONENTS("links")` | `[{component: "n/a", node: "n/a", size: 5}, … , {component: "n/f", node: "n/g", size: 2}]`: direction ignored, largest component first, `component` = its smallest node id |
| `BETWEENNESS("links", {limit: 2})` | `[{node: "n/c", score: 5.0}, {node: "n/b", score: 3.0}]` highest first; options `directed` (true), `normalized` (false), `sample` (estimate from n sources), `limit` |
| `CLOSENESS("links", {directed: false, limit: 2})` | `[{node: "n/c", score: 0.5333333333333333}, {node: "n/d", score: 0.4444444444444444}]` (Wasserman–Faust: a small component scores low, a node that reaches none 0) |
| `TRIANGLE_COUNT("links", {limit: 2})` | `[{coefficient: 1.0, node: "n/a", triangles: 1}, {coefficient: 1.0, node: "n/b", triangles: 1}]` (undirected; local clustering coefficient) |

An unknown option is `400` `CLOSENESS: unknown option 'sample'`; an unknown
collection is a `404`. The whole edge collection is read on every call:
compute once in a `LET`. Self-loops and duplicate edges do not count.

### Added after 3.4.0, second set (observed 2026-12-06 on a build of `main`)

22 functions, and new arguments to three. Each call below was run on that
build and returned the value shown. `Unknown function: …` on 3.4.0.

| Call | Result |
|------|--------|
| `MAD([1, 1, 2, 2, 4, 6, 9])` | `1.0` (median of the distances to the median; **not** scaled by 1.4826; values that are not numbers are skipped, as MEDIAN does) |
| `SKEWNESS([3, 4, 5, 2, 3, 4, 5, 6, 4, 7])`, `KURTOSIS(same)` | `0.3595430714067975`, `-0.15179963720841477` (Excel's `SKEW` and `KURT`: kurtosis is the excess); `SKEWNESS` needs 3 values, `KURTOSIS` 4, both null when nothing varies |
| `FOR x IN [3, 4, 5, 2, 3, 4, 5, 6, 4, 7] COLLECT AGGREGATE k = KURTOSIS(x), m = MAD(x) RETURN [k, m]` | `[-0.15179963720841477, 1.0]` (the three are aggregates too) |
| `WEIGHTED_AVG([10, 4], [2, 1])`, `WEIGHTED_AVG([1, 2], [0, 0])` | `8.0`, `null` (values first, weights second; a pair counts when both are numbers) |
| `FOR b IN [{p: 10, q: 2}, {p: 4, q: 1}] COLLECT AGGREGATE w = WEIGHTED_AVG(b.p, b.q) RETURN w` | `[8.0]` (aggregate of a pair, exact sums) |
| `PROPORTION_TEST(200, 2000, 260, 2000)` | `{rate_a: 0.1, rate_b: 0.13, difference: 0.03, lift: 0.30000000000000004, z: 2.973724282623409, p_value: 0.0029420930704592823, confidence_interval: [0.0102…, 0.0497…], significant: true}` (two-proportion z-test, pooled; 5th arg `{confidence: 0.99}`, 0.95 by default) |
| `T_TEST([19.7, 20.1, 20.3, 19.9, 20.4], [20.6, 20.9, 20.5, 21.2, 20.8])` | `{mean_a: 20.08…, mean_b: 20.8, difference: 0.7199999999999989, lift: 0.0358…, t: 4.063195065478318, df: 7.984128269495503, p_value: 0.003632478217214379, confidence_interval: [0.3112…, 1.1287…], significant: true}` (Welch, two-sided; b − a; 2 numbers per group at least) |
| `FORECAST_LINEAR([10, 12, 14, 16], [4, 5])`, `FORECAST_LINEAR([{t: "2026-01-01T00:00:00Z", v: 1}, {t: "2026-01-02T00:00:00Z", v: 2}], "2026-01-10T00:00:00Z")` | `[18.0, 20.0]` (plain numbers sit at positions 0, 1, 2…), `10.0` (least-squares line; `at` a number, a date or an array) |
| `LET c = H3_CELL([2.3522, 48.8566], 7) RETURN [c, LENGTH(H3_NEIGHBORS(c)), LENGTH(H3_NEIGHBORS(c, 2)), H3_CENTER(c)]` | `["871fb4662ffffff", 7, 19, {type: "Point", coordinates: [2.358971483299521, 48.85999060453497]}]` (resolution 0–15; neighbours include the cell, nearest first, k ≤ 100; `H3_BOUNDARY(c)` a closed GeoJSON Polygon, 7 positions here; a cell across the antimeridian is a MultiPolygon of its two sides, so test `type` before reading `coordinates[0]`) |
| `GEO_DESTINATION([2.3522, 48.8566], 10000, 90)` | `{type: "Point", coordinates: [2.4888861153337984, 48.8565192171027]}` (start, **distance in metres, then bearing** in degrees) |
| `GEO_SIMPLIFY({type: "LineString", coordinates: [[0, 0], [0.0001, 0.000001], [0.0002, 0], [1, 0]]}, 10)` | `{type: "LineString", coordinates: [[0.0, 0.0], [1.0, 0.0]]}` (Douglas-Peucker, tolerance in metres) |
| `JSON_SCHEMA_ERRORS({name: "", age: -1}, {type: "object", required: ["name", "email"], properties: {name: {type: "string", minLength: 1}, age: {type: "integer", minimum: 0}}})` | `[{path: "", message: "\"email\" is a required property"}, {path: "/age", message: "-1 is less than the minimum of 0"}, {path: "/name", message: "\"\" is shorter than 1 character"}]` (`JSON_SCHEMA_VALID` gives the boolean; 100 errors at most; null schema → null) |
| `JSON_SCHEMA_VALID(1, {"$ref": "http://169.254.169.254/latest"})` | error `JSON_SCHEMA_VALID: the $ref 'http://169.254.169.254/latest' points outside the schema; only references inside it ("#/$defs/…") are followed, nothing is fetched` (**no URL or file is fetched**; `pattern` uses a linear regex engine, no look-around) |
| `JSON_SCHEMA_VALID("nope", {format: "email"})` | `false` (`format` is checked: email, date, uri…) |
| `IS_ISBN("978-0-306-40615-7")`, `IS_ISBN("0-306-40615-2")`, `IS_EAN("4006381333931")` | `true` each (hyphens and spaces ignored; EAN-8, UPC-A, EAN-13, GTIN-14) |
| `IS_POSTCODE("75001", "FR")`, `IS_POSTCODE("SW1A 1AA", "GB")`, `IS_POSTCODE("1234", null)` | `true`, `true`, `false` |
| `IS_POSTCODE("1234", "ZZ")` | error `IS_POSTCODE: no postal code format for 'ZZ' (known: AT AU BE BR CA CH CZ DE DK ES FI FR GB GR IE IN IT JP LU NL NO PL PT SE SK US)` |
| `PARSE_USER_AGENT("Mozilla/5.0 (Windows NT 10.0; Win64; x64) … Chrome/120.0.0.0 Safari/537.36 Edg/120.0.2210.91")`, `PARSE_USER_AGENT("curl/8.4.0")` | `{browser: "Edge", browser_version: "120.0.2210.91", os: "Windows", os_version: "10", device: "desktop", bot: false}`, `{browser: "curl", browser_version: null, os: null, os_version: null, device: "bot", bot: true}` (no device database; Windows 11 says 10) |
| `UUIDV5("dns", "www.example.com")` | `"2ed6657d-e927-568b-95e1-2665a8aea6a2"` (RFC 9562 vector; namespace `dns`, `url`, `oid`, `x500` or a UUID) |
| `DATE_FORMAT("2024-12-06T23:30:00Z", "%a %-d %b, %H:%M", "Europe/Paris", "de")` | `"Sa. 7 Dez., 00:30"` (4th arg locale: en fr de es it nl pt, `"fr-FR"` reads as `fr`; names follow the time zone; `%c` and `%v` translated too; a flag on a name, `%^B`, is refused in every language) |
| `HUMAN_TIME("2024-12-04T12:00:00Z", "2024-12-06T12:00:00Z", "de")`, the same 5 minutes before in `"fr"` | `"vor 2 Tagen"`, `"il y a 5 minutes"` (3rd arg locale) |
| `NUMBER_FORMAT(1234.5, 2, "fr", "EUR")`, `NUMBER_FORMAT(1234.5, 2, "de-CH", "CHF")`, `NUMBER_FORMAT(-5, 2, null, "USD")` | `"1 234,50 €"` (narrow no-break space, then a no-break space), `"CHF 1’234.50"`, `"-$5.00"` (4th arg currency code) |
| `LLM("hi")`, `CLASSIFY("text", ["a", "b"])` | `null` each **when no LLM provider is configured** (the provider of `EXTRACT`: `NL_DEFAULT_PROVIDER` and the API keys in `_env`); options `LLM(prompt, {provider, system})`, `CLASSIFY(text, labels, {provider, instructions})`, labels an array or `{label: description}`; the answer is matched to one label, else null. Never served from the query cache: one provider call per row |
| `CLASSIFY("x", ["a"])`, `CLASSIFY(null, ["a"])` | error `CLASSIFY: the labels are an array of at least 2 texts, or an object of label: description` (arguments are checked before a null text returns null) |
| `LLM("hi", {provider: "nope"})` | error `LLM: unknown provider 'nope' (known: openai, anthropic, ollama, gemini)` |

### Added in 3.11.0 (observed 2026-12-24 on a build of `main`)

| Query | Result |
|------|--------|
| `BASE64URL_DECODE("aGVsbG8_d29ybGQvMSsy")` | `"hello?world/1+2"` |
| `BASE64URL_ENCODE("hello?world/1+2")` | `"aGVsbG8_d29ybGQvMSsy"` |
| `CONSTANT_TIME_EQ("abc", "abc")` | `true` |
| `ESCAPE_HTML("<script>alert(\"x\")</script>")` | `"&lt;script&gt;alert(&quot;x&quot;)&lt;/script&gt;"` |
| `[INITIALS("Marie-Claire Dupont"), INITIALS("Marie-Claire Dupont", 3)]` | `["MC", "MCD"]` |
| `[IS_DOMAIN("app.example.com"), IS_DOMAIN("-bad.com")]` | `[true, false]` |
| `[IS_HEX_COLOR("#fff"), IS_HEX_COLOR("#1A2b3C80"), IS_HEX_COLOR("fff")]` | `[true, true, false]` |
| `[IS_JSON("{\"a\":1}"), IS_JSON("{bad")]` | `[true, false]` |
| `[IS_SAFE_URL("https://example.com"), IS_SAFE_URL("javascript:alert(1)")]` | `[true, false]` |
| `[IS_SLUG("my-post-2026"), IS_SLUG("My--Post")]` | `[true, false]` |
| `JWT_DECODE("eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiI0MiJ9.sig").payload.sub` | `"42"` |
| `MASK_EMAIL("jean.dupont@gmail.com")` | `"j***@g***.com"` |
| `MASK_PHONE("+33 6 12 34 56 78")` | `"+** * ** ** 56 78"` |
| `NORMALIZE_EMAIL("J.Doe+news@GoogleMail.COM")` | `"jdoe@gmail.com"` |
| `NORMALIZE_URL("https://EXAMPLE.com/blog/?utm_source=x&b=2&a=1#top")` | `"https://example.com/blog?a=1&b=2"` |
| `NORMALIZE_URL("https://example.com/?tag=z&debug&tag=a")` | `"https://example.com/?debug&tag=z&tag=a"` |
| `[PLURALIZE(1, "item"), PLURALIZE(3, "item"), PLURALIZE(2, "child", "children")]` | `["item", "items", "children"]` |
| `[READING_TIME(""), READING_TIME("one two three")]` | `[0, 1]` |
| `REGISTERABLE_DOMAIN("https://sub.shop.co.uk:8080/cart")` | `"shop.co.uk"` |
| `[REGISTERABLE_DOMAIN("co.uk"), REGISTERABLE_DOMAIN("www.shop.co.uk.")]` | `[null, "shop.co.uk"]` |
| `STRIP_MARKDOWN("# Title\n\nHello **world** with [link](https://example.com).")` | `"Title\n\nHello world with link."` |
| `STRIP_MARKDOWN("Set **my_var_name** to `a_b * 2`, or _leave it_.")` | `"Set my_var_name to a_b * 2, or leave it."` |
| `[TRY_PARSE_JSON("[1,2]"), TRY_PARSE_JSON("{bad")]` | `[[1, 2], null]` |
| `UNESCAPE_HTML("Tom &amp; Jerry &#x21;")` | `"Tom & Jerry !"` |
| `URL_JOIN("https://example.com/api/v1/", "users?page=2")` | `"https://example.com/api/v1/users?page=2"` |

`JWT_DECODE` does not check the signature: never authorize from it. `BASE64URL_DECODE`
raises on invalid input; `TRY_PARSE_JSON` answers null.

### Window functions

`ROW_NUMBER()`, `RANK()` and aggregates with `OVER (PARTITION BY … ORDER BY …)`
inside `RETURN` or a `LET` (see sdbql.md). Not callable as plain functions.
Written directly in a `FILTER` they drop every row and raise nothing
(2.15.0 and after 3.0.0). Since 3.1.0 they are also numbered
inside `QUALIFY`, on the pre-filter rows.
After 3.2.0 they take frames (`ROWS BETWEEN 6 PRECEDING AND CURRENT ROW`,
`RANGE BETWEEN "7d" PRECEDING AND CURRENT ROW`): see sdbql.md.

### `GROUPING` (3.1.0; observed 2026-11-24 on a build of the working tree)

Not a normal builtin and not in the probed list below. `GROUPING(var)` is
special-cased before its argument is evaluated, and only on the rows of a
`COLLECT`: 1 when `ROLLUP` / `CUBE` rolled that group variable up, 0 when it
is a real key (and 0 on an ordinary `COLLECT`). The argument is the variable
name (`GROUPING(country)`, not `GROUPING(o.country)`). It is readable in the
`FILTER`, `LET`, `SORT`, `QUALIFY` and `RETURN` that follow the `COLLECT`.
Elsewhere: `500` `GROUPING() is only valid on the rows of a COLLECT`. See
sdbql.md, COLLECT.

## Every accepted name (probed on solidb 2.4.0)

Only the examples above have verified semantics; for the rest only the name
is confirmed.

- **String:** BOOST BYTE_LENGTH CAPITALIZE CHAR_LENGTH CHARACTER_LENGTH CONCAT
  CONCAT_SEPARATOR CONCAT_WS CONTAINS DECODE_URI DECODE_URI_COMPONENT ELLIPSIS
  ENCODE_URI ENCODE_URI_COMPONENT ENDS_WITH FIND FIND_FIRST FIND_LAST
  HUMAN_BYTES INITCAP JOIN LEFT LIKE LOWER LPAD LTRIM MASK NGRAM_SIMILARITY
  NGRAM_POSITIONAL_SIMILARITY NUMBER_FORMAT PAD_LEFT PAD_RIGHT PHRASE
  RANDOM_TOKEN REGEX_EXTRACT REGEX_MATCH REGEX_MATCHES REGEX_REPLACE REGEX_SPLIT REGEX_TEST
  REPEAT REPLACE REPLACE_NTH REVERSE RFIND RIGHT RPAD RTRIM SPLIT SPLIT_PART
  STARTS_WITH SUBSTITUTE SUBSTR SUBSTRING SUBSTRING_BYTES TITLE_CASE TO_LOWER
  TO_UPPER TOKENS TOLOWER TOUPPER TRANSLATE TRIM TRUNCATE_TEXT UNACCENT UPPER
  URL_DECODE URL_ENCODE WORD_COUNT SLUGIFY SANITIZE HIGHLIGHT SNIPPET IS_BLANK
- **Phonetic / fuzzy:** SOUNDEX SOUNDEX_FR SOUNDEX_ES SOUNDEX_IT SOUNDEX_PT
  SOUNDEX_NL SOUNDEX_EL SOUNDEX_JA METAPHONE DOUBLE_METAPHONE COLOGNE
  COLOGNE_PHONETIC CAVERPHONE NYSIIS LEVENSHTEIN LEVENSHTEIN_DISTANCE
  LEVENSHTEIN_MATCH SIMILARITY FUZZY_MATCH NGRAM_MATCH JACCARD SEMANTIC
- **Math / aggregate:** ABS ACOS ASIN ATAN ATAN2 AVERAGE AVG CBRT CEIL CEILING
  CLAMP COS COUNT_DISTINCT COUNT_UNIQUE UNIQUE_COUNT DEG DEGREES EXP EXP2 FLOOR
  DEC_ABS DEC_ADD DEC_AVG DEC_CMP DEC_DIV DEC_FORMAT DEC_KEY DEC_MAX DEC_MIN DEC_MUL DEC_NEG DEC_ROUND DEC_SPLIT DEC_SUB DEC_SUM GCD GREATEST HYPOT LCM LEAST LN LOG LOG10 LOG2 MAX MAXIMUM MEDIAN MIN MINIMUM MOD PERCENTILE
  PERCENTILES SAFE_DIV WIDTH_BUCKET HISTOGRAM QUANTILE PI POW POWER PRODUCT RAD RADIANS RAND RAND_INT RANDOM RANDOM_INT
  ROUND SIGN SIN SQRT STDDEV STDDEV_POP STDDEV_POPULATION STDDEV_SAMP
  STDDEV_SAMPLE SUM TAN TRUNC TRUNCATE VARIANCE VAR_POP VARIANCE_POPULATION
  VAR_SAMP VARIANCE_SAMPLE BIT_AND BIT_OR BIT_XOR BIT_NOT BIT_NEGATE
  BIT_SHIFT_LEFT BIT_SHIFT_RIGHT DECAY_EXP DECAY_GAUSS DECAY_LINEAR
- **Array:** APPEND CHUNK CONTAINS_ARRAY COUNT COUNT_BY DIFFERENCE DROP FIRST
  DISTINCT_BY FLATTEN INDEX_OF INTERLEAVE INTERSECTION KEY_BY LAST LENGTH MAX_BY MIN_BY
  MINUS MODE NTH OUTERSECTION PAIRWISE POP POSITION PUSH RANGE REMOVE_NTH
  REMOVE_VALUE REMOVE_VALUES SHIFT SHUFFLE SKIP SLICE SORTED SORTED_DESC
  SORTED_UNIQUE SYMDIFF TAKE TRANSPOSE UNION UNION_DISTINCT UNIQUE UNSHIFT ZIP
  ZIP_OBJECT SLIDING_WINDOW SUM_BY TOP_K
- **Lambda:** MAP FILTER FLAT_MAP REDUCE FIND GROUP_BY SORT_BY KEY_BY DISTINCT_BY COUNT_BY
  MIN_BY MAX_BY WINDOW_BY EVERY ALL SOME NONE MAP_KEYS MAP_VALUES FILTER_KEYS
  SCAN SUM_BY PARTITION TOP_K
- **Object / misc:** ATTRIBUTES KEYS VALUES ENTRIES FROM_ENTRIES MERGE
  MERGE_RECURSIVE DEEP_MERGE DIFF GET HAS KEEP KEEP_RECURSIVE UNSET
  UNSET_RECURSIVE SET_PATH UNSET_PATH REDACT MATCHES VALUE PARSE_URL
  QUERY_STRING PARSE_IDENTIFIER PARSE_COLLECTION PARSE_KEY COALESCE NOT_NULL
  NULLIF IF ASSERT TRY APPLY CALL IN_RANGE EXISTS HASH CRC32 FNV64
  IPV4_FROM_NUMBER IPV4_TO_NUMBER COALESCE_EMPTY BLANK_TO_NULL COMPACT
  FLATTEN_OBJECT UNFLATTEN_OBJECT CIDR_CONTAINS JSON_PATCH MERGE_PATCH
  RENAME_KEYS UUIDV7_TIMESTAMP ULID_TIMESTAMP SEMVER_COMPARE SEMVER_SATISFIES
  NORMALIZE_PHONE PHONE_COUNTRY
- **Types / casts:** IS_ARRAY IS_LIST IS_BOOL IS_BOOLEAN IS_DATE IS_DATESTRING
  IS_DATETIME IS_DOCUMENT IS_EMPTY IS_INT IS_INTEGER IS_KEY IS_NULL IS_NUMBER
  IS_NUMERIC IS_OBJECT IS_STRING IS_SAME_COLLECTION IS_EMAIL IS_URL IS_UUID
  IS_IPV4 IS_IP IS_IPV6 IS_PHONE IS_IBAN IS_SIREN IS_SIRET LUHN TO_ARRAY TO_LIST TO_BOOL TO_BOOLEAN
  TO_NUMBER TO_NUM TO_STRING TO_STR TYPEOF TYPE_OF TYPENAME
- **JSON / encoding / crypto:** JSON_PARSE PARSE_JSON JSON_STRINGIFY
  JSON_STRINGIFY_PRETTY TO_JSON JSON_POINTER BASE64_ENCODE BASE64_DECODE
  TO_BASE64 FROM_BASE64 HEX_ENCODE HEX_DECODE TO_HEX FROM_HEX MD5 SHA1 SHA256
  SHA512 HMAC_SHA256 ARGON2_HASH ARGON2_VERIFY
- **IDs:** UUID UUID_V4 UUIDV4 UUID_V7 UUIDV7 ULID NANOID
- **Date / time series:** NOW NOW_ISO DATE_NOW DATE_NOW_ISO DATE_ADD DATE_SUB
  DATE_SUBTRACT DATE_COMPARE DATE_DIFF DURATION DATE_DAY DATE_DAYOFWEEK DATE_DAYOFYEAR
  DATE_DAYS_IN_MONTH DATE_END_OF DATE_FORMAT DATE_HOUR DATE_ISO8601
  DATE_ISOWEEK DATE_ISOWEEKYEAR DATE_LEAPYEAR DATE_MILLISECOND DATE_MINUTE
  DATE_MONTH DATE_PARSE DATE_QUARTER DATE_ROUND DATE_SECOND DATE_SERIES
  DATE_TIMESTAMP DATE_TRUNC DATE_WEEK DATE_YEAR DATE_TIMEZONE DATE_TIMEZONES
  DATE_LOCALTOUTC DATE_UTCTOLOCAL HUMAN_TIME TIME_BUCKET DELTA FILL RATE
  RESAMPLE DATE_OVERLAPS DATE_BUSINESS_DAYS DATE_ADD_BUSINESS_DAYS DATE_AGE
  MOVING_AVG EMA PCT_CHANGE CUMULATIVE_SUM SESSIONIZE
- **Geo:** DISTANCE GEO_DISTANCE GEO_WITHIN GEO_CONTAINS GEO_INTERSECTS
  GEO_EQUALS GEO_IN_RANGE GEO_AREA GEO_POINT GEO_LINESTRING GEO_POLYGON
  GEO_MULTIPOINT GEO_MULTILINESTRING GEO_MULTIPOLYGON NEAR
- **Search / vector / graph / AI (need collections, indexes or an LLM
  provider):** FULLTEXT BM25 SEARCH_INDEX SEARCH_SCORE HYBRID_SEARCH SAMPLE
  VECTOR_SEARCH VECTOR_SIMILARITY VECTOR_DISTANCE VECTOR_NORMALIZE
  VECTOR_INDEX_STATS NEIGHBORS GRAPH_RAG COMMUNITY_SEARCH PAGERANK
  DEGREE_CENTRALITY RERANK RAG_PIPELINE EMBED EXTRACT CITE GROUNDED
- **Sketches / catalog / context:** APPROX_COUNT_DISTINCT APPROX_PERCENTILE
  APPROX_PERCENTILES (aggregate only)
  APPROX_TOP_K SKETCH_MERGE MINHASH MINHASH_COUNT MINHASH_ERROR MATCH_SEQ
  DOCUMENT COLLECTION_COUNT CURRENT_DATABASE CURRENT_USER CURRENT_ROLES CAN
  ROW_POLICY DOC_AS_OF DOC_HISTORY SNAPSHOT_DIFF CREATE_GRAPH DROP_GRAPH
  GRAPH_INFO CREATE_VIEW DROP_VIEW

**Not functions** (despite appearing in SoliDB's own reference): `SLEEP`
(`Unknown function: SLEEP`). `COLLECTION(@name)` does not exist either.

**Accepted after 3.4.0** (build of `main`, 2026-12-05; semantics above):
CORR COVAR_POP COVAR_SAMP REGR_SLOPE REGR_INTERCEPT REGR_R2 FUNNEL RETENTION
LTTB TIME_WEIGHTED_AVG ZSCORE GEOHASH_ENCODE GEOHASH_DECODE GEO_CENTROID
GEO_BBOX GEO_LENGTH GEO_BEARING TEXT_CHUNK STRIP_HTML JARO_WINKLER SNAKE_CASE
CAMEL_CASE KEBAB_CASE FORMAT NUMBER_TO_WORDS REGEX_COUNT IS_VAT IS_BIC IS_NIR
CRON_NEXT CRON_MATCHES HOLIDAYS VECTOR_AVG MMR CONTAINS_ANY CONTAINS_ALL
TAKE_WHILE DROP_WHILE FIND_INDEX HMAC_SHA512 BCRYPT_VERIFY
CONNECTED_COMPONENTS BETWEENNESS CLOSENESS TRIANGLE_COUNT

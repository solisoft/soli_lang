# The context matrix's corpus (tests/context_matrix_test.rs).
#
# Each `def` is one case: the comment on its line is the value it must give,
# as `"#{value}"` prints it. The test runs every case in each place Soli code
# can live (a script, a spec, a view helper, a view, a controller's instance
# and static methods, a lambda, a block, a component), under `soli serve`
# and `soli serve --dev`, twice, so the compiled-code cache serves the second
# run. One case, one feature: a failure names the construct and the context.
#
# Rules for a case: no parameters, no top-level state, no class or `def`
# inside the body, deterministic. A body is also pasted into a lambda
# (`fn() { … }`), so `return` must mean "leave the case".

# --- next, break and return in blocks and loops --------------------------

def next_in_each # => [2, 3]
  r = []
  [1, 2, 3].each do |i|
    next if i == 1
    r.push(i)
  end
  r
end

def next_in_each_brace # => [1, 3]
  r = []
  [1, 2, 3].each { |i| next if i == 2; r.push(i) }
  r
end

def next_if_or # => [4]
  r = []
  [1, 2, 3, 4].each do |i|
    next if i == 1 or i == 2
    next if i == 3 || false
    r.push(i)
  end
  r
end

def next_unless # => [3]
  r = []
  [1, 2, 3].each do |i|
    next unless i > 2
    r.push(i)
  end
  r
end

def next_inside_if # => [1, 3]
  r = []
  [1, 2, 3].each do |i|
    if i == 2
      next
    end
    r.push(i)
  end
  r
end

def next_inside_else # => [2]
  r = []
  [1, 2, 3].each do |i|
    if i == 2
      r.push(i)
    else
      next
    end
  end
  r
end

def next_in_map_gives_nil # => [null, 4, 6]
  [1, 2, 3].map do |i|
    next if i == 1
    i * 2
  end
end

def next_with_a_value # => [10, 0, 30]
  [1, 2, 3].map do |i|
    next 0 if i == 2
    i * 10
  end
end

def next_with_an_array # => [[1, 2], [2, 4]]
  [1, 2].map do |i|
    next [i, 4] if i == 2
    [i, i * 2]
  end
end

def next_with_a_negative_number # => [-1, 2]
  [1, 2].map { |i| next -1 if i == 1; i }
end

def next_with_a_value_in_a_loop # => [1, 3]
  r = []
  for i in [1, 2, 3]
    next i if i == 2
    r.push(i)
  end
  r
end

def next_as_a_match_arm # => [10, 30]
  r = []
  for i in [1, 2, 3]
    tens = match i { 2 => next, n => n * 10 }
    r.push(tens)
  end
  r
end

def next_with_a_value_as_a_match_arm # => [10, 0, 30]
  [1, 2, 3].map { |i| match i { 2 => next 0, n => n * 10 } }
end

def next_in_a_ternary # => [1, 3]
  r = []
  for i in [1, 2, 3]
    r.push(i == 2 ? next : i)
  end
  r
end

def next_after_or # => [1, 3]
  r = []
  for i in [1, nil, 3]
    v = i || next
    r.push(v)
  end
  r
end

def next_above_a_temporary # => [101, 103]
  r = []
  for i in [1, nil, 3]
    r.push(100 + (i || next))
  end
  r
end

def next_in_a_try_value # => [1, 3]
  r = []
  for i in [1, 2, 3]
    v = try
      next if i == 2
      i
    catch e
      0
    end
    r.push(v)
  end
  r
end

def break_in_a_try_value # => [1]
  r = []
  for i in [1, 2, 3]
    v = try
      break if i == 2
      i
    catch e
      0
    end
    r.push(v)
  end
  r
end

def minus_after_a_postfix_condition # => -1
  r = []
  r.push(1) if r.length < 2
  -1
end

def next_in_an_if_value # => [1, 3]
  r = []
  for i in [1, 2, 3]
    v = if i == 2
      next
    else
      i
    end
    r.push(v)
  end
  r
end

def return_in_a_case_value # => early
  v = case 1
  when 1 then return "early"
  else 2
  end
  "then #{v}"
end

def next_in_a_comprehension # => [10, 30]
  [match i { 2 => next, n => n * 10 } for i in [1, 2, 3]]
end

def next_in_for # => [1, 3]
  r = []
  for i in [1, 2, 3]
    next if i == 2
    r.push(i)
  end
  r
end

def next_in_for_range # => [0, 2]
  r = []
  for i in 0...3
    next if i == 1
    r.push(i)
  end
  r
end

def next_in_while # => [1, 3]
  r = []
  i = 0
  while i < 3
    i += 1
    next if i == 2
    r.push(i)
  end
  r
end

def next_in_times # => [0, 2]
  r = []
  3.times do |i|
    next if i == 1
    r.push(i)
  end
  r
end

def next_in_each_with_index # => [b]
  r = []
  ["a", "b"].each_with_index do |s, i|
    next if i == 0
    r.push(s)
  end
  r
end

def next_in_hash_each # => [b]
  r = []
  {"a": 1, "b": 2}.each do |k, v|
    next if v == 1
    r.push(k)
  end
  r
end

def next_in_nested_blocks # => [[2], [2]]
  [1, 2].map do |_|
    inner = []
    [1, 2].each do |j|
      next if j == 1
      inner.push(j)
    end
    inner
  end
end

def next_in_reduce_style_loop # => 5
  total = 0
  [1, 2, 3].each do |i|
    next if i == 2
    total += i + 1
  end
  total - 1
end

def break_in_each # => [1]
  r = []
  [1, 2, 3].each do |i|
    break if i == 2
    r.push(i)
  end
  r
end

def break_in_for # => [1, 2]
  r = []
  for i in [1, 2, 3, 4]
    break if i == 3
    r.push(i)
  end
  r
end

def break_in_while # => 3
  i = 0
  while true
    i += 1
    break if i == 3
  end
  i
end

def break_ends_the_iterator_with_nil # => null
  [1, 2, 3].each do |i|
    break if i == 2
  end
end

def return_from_for # => found 2
  for i in [1, 2, 3]
    return "found #{i}" if i == 2
  end
  "none"
end

def return_from_while # => 4
  i = 0
  while i < 10
    i += 1
    return i if i * i > 10
  end
  -1
end

def early_return_guard # => guarded
  x = nil
  return "guarded" if x.nil?

  "after"
end

def return_without_value # => null
  return
end

# --- conditionals ---------------------------------------------------------

def if_elsif_else # => mid
  n = 5
  if n < 3
    "low"
  elsif n < 7
    "mid"
  else
    "high"
  end
end

def unless_else # => no
  unless true
    "yes"
  else
    "no"
  end
end

def postfix_if_unless # => [1, 3]
  r = []
  r.push(1) if true
  r.push(2) if false
  r.push(3) unless false
  r
end

def ternary_nested # => b
  n = 2
  n == 1 ? "a" : n == 2 ? "b" : "c"
end

def if_as_value # => big
  label = if 10 > 3
    "big"
  else
    "small"
  end
  label
end

def truthiness # => [true, true, true, false, false]
  [0, "", [], nil, false].map { |v| v ? true : false }
end

def and_or_not # => [true, false, true]
  [true && !false, false || nil ? true : false, not false]
end

def case_values # => [pending, published, other]
  ["draft", "published", "x"].map do |s|
    case s
    when "draft", "review" then "pending"
    when "published" then "published"
    else "other"
    end
  end
end

def case_ranges_and_classes # => [small, big, text, nothing]
  [3, 50, "s", nil].map do |v|
    case v
    when 0..9 then "small"
    when Int then "big"
    when String then "text"
    else "nothing"
    end
  end
end

def case_without_subject # => neg
  n = -2
  case
  when n < 0 then "neg"
  when n == 0 then "zero"
  else "pos"
  end
end

def case_with_next_in_block # => [two]
  r = []
  [1, 2].each do |i|
    case i
    when 1
      next
    end
    r.push("two")
  end
  r
end

def match_patterns # => [empty, first 1, Al is 3, positive, other]
  [[], [1, 2], {"name": "Al", "age": 3}, 5, -1].map do |v|
    match v {
      [] => "empty",
      [first, ...rest] => "first #{first}",
      {name: n, age: a} => "#{n} is #{a}",
      x if x > 0 => "positive",
      _ => "other"
    }
  end
end

def block_value # => 3
  sum = {
    let a = 1
    let b = 2
    a + b
  }
  sum
end

def block_value_in_match_arm # => 30 big 9
  worth = fn(n) {
    match n {
      1 => {
        let a = 10
        let b = a + 5
        b * 2
      },
      2 => {
        let c = 7
        if c > 3
          "big"
        else
          "small"
        end
      },
      _ => { let other = n; other }
    }
  }
  "#{worth(1)} #{worth(2)} #{worth(9)}"
end

def block_value_in_operation # => 4 [1, 5, 3]
  "#{1 + { let q = 1; q + 2 }} #{[1, { let q = 2; q + 3 }, 3]}"
end

def block_value_next_and_return # => [10, 30]
  out = []
  for i in 1..4
    tens = { let d = i; next if d == 2; d * 10 }
    out.push(tens)
    seen = { let d = i; return out if d == 3; d }
    out.push(0) if seen > 3
  end
  "not reached"
end

# --- errors ---------------------------------------------------------------

def try_catch_value # => caught boom
  try
    throw "boom"
    "not here"
  catch e
    "caught #{e}"
  end
end

def try_finally_order # => [body, finally]
  r = []
  try
    r.push("body")
  finally
    r.push("finally")
  end
  r
end

def try_as_value # => 8080
  port = try
    int("nope")
  catch e
    8080
  end
  port
end

def postfix_rescue # => default
  int("x") rescue "default"
end

def throw_in_block_caught_outside # => stopped at 2
  try
    [1, 2, 3].each do |i|
      throw "stopped at #{i}" if i == 2
    end
    "done"
  catch e
    "#{e}"
  end
end

def return_from_try # => early
  try
    return "early"
  catch e
    "caught"
  end
  "late"
end

def next_in_block_inside_try # => [1, 3]
  r = []
  try
    [1, 2, 3].each do |i|
      next if i == 2
      r.push(i)
    end
  catch e
    r.push("error")
  end
  r
end

# --- closures and lambdas ------------------------------------------------

def closure_counter # => 3
  count = 0
  inc = fn() { count += 1 }
  inc()
  inc()
  inc()
  count
end

def lambda_pipe # => 11
  double = fn(x) { x * 2 }
  add_one = |x| { x + 1 }
  5 |> double() |> add_one()
end

def lambdas_capture_their_own_loop_value # => [0, 1, 2]
  fns = []
  for i in 0...3
    fns.push(fn() { i })
  end
  fns.map { |f| f() }
end

def reduce_with_lambda # => 10
  [1, 2, 3, 4].reduce(fn(acc, x) { acc + x }, 0)
end

def block_reads_and_writes_outer # => 6
  total = 0
  [1, 2, 3].each { |i| total += i }
  total
end

def lambda_return_leaves_the_lambda # => [1, after]
  f = fn() {
    return 1
    2
  }
  [f(), "after"]
end

def lambda_with_two_arguments # => a:1 b:9
  f = fn(a, b) { "a:#{a} b:#{b}" }
  f(1, 9)
end

# --- values ---------------------------------------------------------------

def integer_division_and_floats # => [3, 3.5, 1, -4]
  [10 / 3, 7 / 2.0, 7 % 3, -8 / 2]
end

def compound_assignment # => 12
  n = 1
  n += 2
  n *= 4
  n
end

def or_assign_and_nullish # => [first, fallback, 0]
  a = nil
  a ||= "first"
  a ||= "second"
  b = nil
  c = 0
  [a, b ?? "fallback", c ?? 5]
end

def safe_navigation # => [null, 3]
  h = nil
  s = "abc"
  [h&.length, s&.length]
end

def ranges_inclusive_exclusive # => [[1, 2, 3], [1, 2]]
  inclusive = 1..3
  exclusive = 1...3
  [inclusive, exclusive]
end

def string_interpolation_and_methods # => Hi ALICE (5) 00042
  name = "alice"
  "Hi #{name.upcase} (#{name.length}) #{"42".lpad(5, "0")}"
end

def escaped_newline_in_string # => line one|line two
  s = "line one\nline two"
  s.split("\n").join("|")
end

def array_methods # => [6, [3, 2, 1], true, [1, 2], 2]
  xs = [3, 1, 2]
  [xs.sum, xs.sort.reverse, xs.includes?(2), xs.sort.take(2), xs.index_of(2)]
end

def hash_methods # => [[a, b], 2, true, 1]
  h = {"a": 1, "b": 2}
  [h.keys, h.length, h.has_key("b"), h["a"]]
end

def hash_dig_and_default # => [deep, none]
  h = {"a": {"b": "deep"}}
  [h.dig("a", "b"), h.dig("x", "y") ?? "none"]
end

def array_destructuring_in_block # => [a1, b2]
  [["a", 1], ["b", 2]].map { |pair| "#{pair[0]}#{pair[1]}" }
end

def spread_into_array # => [1, 2, 3, 4]
  a = [1, 2]
  [...a, 3, 4]
end

def chained_blocks # => 12
  numbers = 1..4
  numbers.map { |i| i * 2 }.filter { |i| i > 2 }.reduce(fn(a, b) { a + b }, 0) - 6
end

def sort_by_and_group # => [[1, 3], [2]]
  groups = {}
  [1, 2, 3].each do |i|
    key = i % 2 == 0 ? "even" : "odd"
    groups[key] = (groups[key] ?? []) + [i]
  end
  [groups["odd"], groups["even"]]
end

def json_round_trip # => 2
  h = JSON.parse(JSON.stringify({"a": [1, 2]}))
  h["a"].length
end

def builtin_called_in_block # => [1, 2]
  ["1", "2"].map { |s| int(s) }
end

def string_built_in_loop # => abc
  out = ""
  for c in ["a", "b", "c"]
    out = out + c
  end
  out
end

def while_with_complex_condition # => 3
  i = 0
  n = 0
  while i < 10 and n < 3
    i += 1
    n += 1 if i % 2 == 1
  end
  n
end

def nested_loops_with_break_and_next # => [[1, 1], [2, 1]]
  r = []
  for i in [1, 2]
    for j in [1, 2, 3]
      next if j == 2
      break if j == 3
      r.push([i, j])
    end
  end
  r
end

def next_ending_a_catch # => [1, 3]
  kept = []
  [1, 2, 3].each do |i|
    try
      throw "skip" if i == 2
      kept.push(i)
    catch e
      next
    end
  end
  kept
end

def next_ending_a_try_body # => [1, 3]
  kept = []
  [1, 2, 3].each do |i|
    try
      kept.push(i) unless i == 2
      next
    catch e
      kept.push(0)
    end
  end
  kept
end

def next_if_ending_a_try_body # => [1, 3]
  kept = []
  [1, 2, 3].each do |i|
    try
      kept.push(i)
      next if i == 2
    catch e
      kept.push(0)
    end
  end
  kept.filter { |n| n != 2 }
end

def next_ending_a_case_in_a_try # => [a, c]
  kept = []
  ["a", "b", "c"].each do |s|
    try
      case s
      when "b"
        next
      else
        kept.push(s)
      end
    catch e
      kept.push("!")
    end
  end
  kept
end

def next_ending_a_catch_with_finally # => 1-3 / 3
  kept = []
  ran = 0
  3.times do |i|
    try
      throw "x" if i == 1
      kept.push(i + 1)
    catch e
      next
    finally
      ran += 1
    end
  end
  "#{kept.join("-")} / #{ran}"
end

def next_in_a_block_runs_finally # => 3
  ran = 0
  3.times do |i|
    try
      next if i == 1
      ran += 0
    finally
      ran += 1
    end
  end
  ran
end

def break_in_a_block_runs_finally # => 2
  ran = 0
  3.times do |i|
    try
      break if i == 1
    finally
      ran += 1
    end
  end
  ran
end

def defer_runs_after_the_body # => [body, deferred]
  log = []
  run = fn() {
    defer log.push("deferred")
    log.push("body")
  }
  run()
  log
end

def match_type_test_pattern # => int 5 / text a
  pick = fn(value) {
    match value {
      n: Int => "int #{n}",
      s: String => "text #{s}",
      _ => "other"
    }
  }
  "#{pick(5)} / #{pick("a")}"
end

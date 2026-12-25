# The context matrix's corpus: functions, blocks, closures, pattern matching,
# errors and control flow at every position (tests/context_matrix_test.rs).
#
# Same rules as cases_control_flow.sl: one behaviour per case, the comment on
# the `def` line is `"#{value}"` of the body's value, no parameters, no class
# or `def` inside a body, deterministic, `return` leaves the case.

# --- lambdas ---------------------------------------------------------------

def f_lambda_fn_form # => 6
  triple = fn(x) { x * 3 }
  triple(2)
end

def f_lambda_pipe_form # => 7
  inc = |x| { x + 1 }
  inc(6)
end

def f_lambda_zero_args # => 42
  answer = fn() { 42 }
  answer()
end

def f_lambda_three_args # => 1-2-3
  join3 = fn(a, b, c) { "#{a}-#{b}-#{c}" }
  join3(1, 2, 3)
end

def f_lambda_returns_lambda # => 15
  adder = fn(n) {
    return fn(x) { x + n }
  }
  add5 = adder(5)
  add5(10)
end

def f_lambda_curried_call # => 9
  mul = fn(a) { |b| { a * b } }
  mul(3)(3)
end

def f_lambdas_in_array # => [2, 4, 9]
  ops = [fn(x) { x + 1 }, fn(x) { x * 2 }, fn(x) { x * x }]
  [ops[0](1), ops[1](2), ops[2](3)]
end

def f_lambdas_in_hash # => 8
  ops = {"add": fn(a, b) { a + b }, "sub": fn(a, b) { a - b }}
  ops["add"](5, 6) - ops["sub"](5, 2)
end

def f_lambda_array_mapped_over # => [11, 20]
  ops = [fn(x) { x + 1 }, fn(x) { x * 2 }]
  ops.map { |op| op(10) }
end

def f_lambda_immediately_invoked # => 12
  v = (fn(x) { x * 4 })(3)
  v
end

def f_lambda_called_right_after_literal # => 12
  v = fn(x) { x * 4 }(3)
  v
end

def f_lambda_recursion_through_variable # => 120
  fact = nil
  fact = fn(n) { n <= 1 ? 1 : n * fact(n - 1) }
  fact(5)
end

def f_lambda_fib_recursion # => 55
  fib = nil
  fib = fn(n) { n < 2 ? n : fib(n - 1) + fib(n - 2) }
  fib(10)
end

def f_lambda_multiline_body # => 14
  calc = fn(x) {
    y = x * 2
    y + 4
  }
  calc(5)
end

def f_lambda_return_early # => [neg, pos]
  sign = fn(x) {
    return "neg" if x < 0

    "pos"
  }
  [sign(-1), sign(1)]
end

def f_lambda_passed_to_lambda # => 20
  apply = fn(f, x) { f(x) }
  apply(fn(v) { v * 10 }, 2)
end

def f_lambda_composition # => 21
  compose = fn(f, g) { |x| { g(f(x)) } }
  inc_then_triple = compose(fn(x) { x + 6 }, fn(x) { x * 3 })
  inc_then_triple(1)
end

def f_lambda_as_map_argument # => [1, 4, 9]
  square = fn(x) { x * x }
  [1, 2, 3].map(square)
end

def f_lambda_as_filter_argument # => [2, 4]
  even = fn(x) { x % 2 == 0 }
  [1, 2, 3, 4].filter(even)
end

# --- closures --------------------------------------------------------------

def f_closure_counter_two_calls # => [1, 2]
  count = 0
  bump = fn() {
    count += 1
    count
  }
  [bump(), bump()]
end

def f_closure_counter_factory_independent # => [2, 1]
  make = fn() {
    n = 0
    return fn() {
      n += 1
      n
    }
  }
  c1 = make()
  c2 = make()
  c1()
  [c1(), c2()]
end

def f_closure_shared_between_two_lambdas # => 15
  total = 0
  add = fn(x) { total += x }
  read = fn() { total }
  add(10)
  add(5)
  read()
end

def f_closure_sees_later_assignment # => 2
  v = 1
  get = fn() { v }
  v = 2
  get()
end

def f_closure_over_for_loop_var # => [0, 1, 2]
  fns = []
  for i in 0...3
    fns.push(fn() { i })
  end
  fns.map { |f| f() }
end

def f_closure_built_through_function # => [10, 20]
  make = fn(v) { || { v } }
  fns = [10, 20].map { |v| make(v) }
  fns.map { |f| f() }
end

def f_closure_writes_outer_from_block # => 10
  sum = 0
  [1, 2, 3, 4].each { |x| sum += x }
  sum
end

def f_closure_let_shadows_in_lambda # => [inner, outer]
  name = "outer"
  f = fn() {
    let name = "inner"
    name
  }
  [f(), name]
end

def f_closure_param_shadows_outer # => [5, 1]
  x = 1
  f = fn(x) { x * 5 }
  [f(1), x]
end

def f_closure_over_block_param_used_inside # => [a!, b!]
  ["a", "b"].map do |s|
    shout = fn() { s + "!" }
    shout()
  end
end

def f_closure_accumulator_in_hash # => {a => 2, b => 1}
  counts = {}
  tally = fn(k) { counts[k] = (counts[k] ?? 0) + 1 }
  ["a", "b", "a"].each { |k| tally(k) }
  counts
end

def f_closure_nested_three_levels # => 6
  a = 1
  outer = fn() {
    b = 2
    inner = fn() { a + b + 3 }
    inner()
  }
  outer()
end

# --- blocks ----------------------------------------------------------------

def f_block_do_end_map # => [10, 20]
  [1, 2].map do |x|
    x * 10
  end
end

def f_block_brace_map # => [10, 20]
  [1, 2].map { |x| x * 10 }
end

def f_block_map_assigned_do # => [3, 4]
  v = [1, 2].map do |x|
    x + 2
  end
  v
end

def f_block_fewer_params_each_with_index # => [a, b]
  r = []
  ["a", "b"].each_with_index { |s| r.push(s) }
  r
end

def f_block_no_params_times # => 3
  n = 0
  3.times { n += 1 }
  n
end

def f_block_two_params_hash_each # => [a=1, b=2]
  r = []
  {"a": 1, "b": 2}.each { |k, v| r.push("#{k}=#{v}") }
  r
end

def f_block_destructure_pairs # => [Ann 31, Bob 42]
  [["Ann", 31], ["Bob", 42]].map { |name, age| "#{name} #{age}" }
end

def f_block_each_with_index_two_params # => [0a, 1b]
  r = []
  ["a", "b"].each_with_index do |s, i|
    r.push("#{i}#{s}")
  end
  r
end

def f_block_nested_reads_outer # => [11, 12, 21, 22]
  base = 10
  r = []
  [1, 2].each do |i|
    [1, 2].each do |j|
      r.push(base * i + j)
    end
  end
  r
end

def f_block_nested_writes_outer # => 9
  total = 0
  [1, 2, 3].each do |i|
    [1, 2, 3].each { |j| total += 1 if i + j > 0 }
  end
  total
end

def f_block_value_is_last_expression # => [small, big]
  [1, 9].map do |x|
    if x > 5
      "big"
    else
      "small"
    end
  end
end

def f_block_hash_map_pairs # => {a => 2}
  {"a": 1}.map { |k, v| [k, v * 2] }
end

def f_block_reduce_lambda_strings # => abc
  ["a", "b", "c"].reduce(fn(acc, s) acc + s, "")
end

def f_block_one_param_reduce_gets_pair # => [0, 5]
  [5].reduce(fn(pair) pair, 0)
end

def f_block_find # => 3
  [1, 3, 5].find { |x| x > 2 }
end

def f_block_any_all # => [true, false]
  [[1, 2].any? { |x| x > 1 }, [1, 2].all? { |x| x > 1 }]
end

def f_block_sort_by_desc # => [3, 2, 1]
  [2, 3, 1].sort_by { |x| -x }
end

def f_block_upto # => [1, 2, 3]
  r = []
  1.upto(3) { |i| r.push(i) }
  r
end

# --- next / break value semantics ------------------------------------------

def f_next_in_filter_nil_drops # => [3]
  [1, 2, 3].filter do |x|
    next if x < 3
    true
  end
end

def f_break_in_map_gives_nil # => null
  [1, 2, 3].map do |x|
    break if x == 2
    x
  end
end

def f_break_in_times_side_effects # => [0, 1]
  r = []
  5.times do |i|
    break if i == 2
    r.push(i)
  end
  r
end

def f_break_in_each_with_index # => [a]
  r = []
  ["a", "b", "c"].each_with_index do |s, i|
    break if i == 1
    r.push(s)
  end
  r
end

def f_break_in_hash_each # => [a]
  r = []
  {"a": 1, "b": 2}.each do |k, v|
    break if v == 2
    r.push(k)
  end
  r
end

def f_break_from_inner_loop_only # => [[1, 1], [2, 1], [3, 1]]
  r = []
  for i in 1..3
    for j in 1..3
      break if j == 2
      r.push([i, j])
    end
  end
  r
end

def f_break_outer_with_flag # => [[1, 1], [1, 2]]
  r = []
  done = false
  for i in 1..3
    for j in 1..3
      if i == 1 && j == 3
        done = true
        break
      end
      r.push([i, j])
    end
    break if done
  end
  r
end

def f_break_in_while_true # => 4
  i = 0
  while true
    i += 1
    break if i == 4
  end
  i
end

def f_next_in_reduce_lambda_return # => 4
  [1, 2, 3].reduce(fn(acc, x) {
    return acc if x == 2

    acc + x
  }, 0)
end

# --- next / break / return at every position --------------------------------

def f_next_last_in_else_of_block # => [2]
  r = []
  [1, 2, 3].each do |i|
    if i != 2
      next
    else
      r.push(i)
    end
  end
  r
end

def f_next_inside_elsif # => [1, 3]
  r = []
  [1, 2, 3].each do |i|
    if i == 1
      r.push(i)
    elsif i == 2
      next
    else
      r.push(i)
    end
  end
  r
end

def f_next_last_in_elsif_no_else # => [1, 3]
  r = []
  [1, 2, 3].each do |i|
    if i == 3
      r.push(i)
    elsif i == 2
      next
    end
    r.push(i) if i == 1
  end
  r
end

def f_next_first_statement_unconditional # => []
  r = []
  [1, 2].each do |i|
    next
  end
  r
end

def f_next_nested_if_twice # => [1, 4]
  r = []
  [1, 2, 3, 4].each do |i|
    if i > 1
      if i < 4
        next
      end
    end
    r.push(i)
  end
  r
end

def f_next_nested_else_twice # => [3]
  r = []
  [1, 2, 3].each do |i|
    if i > 1
      if i == 3
        r.push(i)
      else
        next
      end
    else
      next
    end
  end
  r
end

def f_next_in_unless_else # => [b]
  r = []
  ["a", "b"].each do |s|
    unless s == "b"
      next
    else
      r.push(s)
    end
  end
  r
end

def f_next_in_case_when # => [1, 3]
  r = []
  [1, 2, 3].each do |i|
    case i
    when 2
      next
    else
      r.push(i)
    end
  end
  r
end

def f_next_in_case_else_last # => [2]
  r = []
  [1, 2, 3].each do |i|
    case i
    when 2 then r.push(i)
    else
      next
    end
  end
  r
end

def f_break_in_case_when # => [1]
  r = []
  [1, 2, 3].each do |i|
    case i
    when 2
      break
    else
      r.push(i)
    end
  end
  r
end

def f_next_in_match_arm_via_if # => [x, z]
  r = []
  ["x", "y", "z"].each do |s|
    kind = match s {
      "y" => "skip",
      _ => "keep"
    }
    next if kind == "skip"
    r.push(s)
  end
  r
end

def f_next_inside_try_in_loop # => [1, 3]
  r = []
  for i in [1, 2, 3]
    try
      next if i == 2
      r.push(i)
    catch e
      r.push("err")
    end
  end
  r
end

def f_break_inside_try_in_block # => [1]
  r = []
  [1, 2, 3].each do |i|
    try
      break if i == 2
      r.push(i)
    catch e
      r.push("err")
    end
  end
  r
end

def f_break_inside_catch_in_for # => [1]
  r = []
  for i in [1, 2, 3]
    try
      throw "stop" if i == 2
      r.push(i)
    catch e
      break
    end
  end
  r
end

def f_next_in_finally_order # => [t1, f1, f2, t3, f3]
  r = []
  for i in [1, 2, 3]
    try
      next if i == 2
      r.push("t#{i}")
    finally
      r.push("f#{i}")
    end
  end
  r
end

def f_break_runs_finally # => [t1, f1, f2]
  r = []
  for i in [1, 2, 3]
    try
      break if i == 2
      r.push("t#{i}")
    finally
      r.push("f#{i}")
    end
  end
  r
end

def f_break_inside_elsif # => [1]
  r = []
  [1, 2, 3].each do |i|
    if i == 1
      r.push(i)
    elsif i == 2
      break
    end
  end
  r
end

def f_next_in_if_inside_catch_not_last # => [1, 3]
  r = []
  [1, 2, 3].each do |i|
    try
      throw "x"
    catch e
      if i == 2
        next
      end
      r.push(i)
    end
  end
  r
end

def f_break_inside_finally # => [1, 2]
  r = []
  [1, 2, 3].each do |i|
    try
      r.push(i)
    finally
      break if i == 2
    end
  end
  r
end

def f_break_last_in_try_body_of_block # => [1, 2]
  r = []
  [1, 2, 3].each do |i|
    try
      r.push(i)
      break if i == 2
    catch e
      r.push(0)
    end
  end
  r
end

def f_return_after_match_in_loop # => two
  for i in [1, 2]
    v = match i {
      2 => "two",
      _ => nil
    }
    return v if v
  end
  "none"
end

def f_return_from_nested_loops # => 2-3
  for i in 1..3
    for j in 1..3
      return "#{i}-#{j}" if i * j == 6
    end
  end
  "none"
end

def f_return_inside_else_of_loop # => found b
  for s in ["a", "b"]
    if s == "a"
      r = 1
    else
      return "found #{s}"
    end
  end
  "none"
end

def f_return_inside_case # => two
  for i in [1, 2]
    case i
    when 2
      return "two"
    end
  end
  "none"
end

def f_return_from_catch_runs_finally # => caught
  try
    throw "x"
  catch e
    return "caught"
  finally
    i = 0
  end
  "after"
end

def f_return_in_block_leaves_block_only # => after
  [1, 2].each do |i|
    return "inner" if i == 1
  end
  "after"
end

def f_next_last_in_map_else # => [1, null]
  [1, 2].map do |i|
    if i == 1
      i
    else
      next
    end
  end
end

def f_next_in_while_inside_else # => [1, 3]
  r = []
  i = 0
  while i < 3
    i += 1
    if i != 2
      r.push(i)
    else
      next
    end
  end
  r
end

def f_next_in_times_else_last # => [0, 2]
  r = []
  3.times do |i|
    if i != 1
      r.push(i)
    else
      next
    end
  end
  r
end

def f_next_in_hash_each_else_last # => [a]
  r = []
  {"a": 1, "b": 2}.each do |k, v|
    if v == 1
      r.push(k)
    else
      next
    end
  end
  r
end

# --- pipelines -------------------------------------------------------------

def f_pipe_chain_three # => 22
  double = fn(x) { x * 2 }
  inc = fn(x) { x + 1 }
  10 |> double() |> inc() |> inc()
end

def f_pipe_extra_args # => 13
  add = fn(a, b) { a + b }
  3 |> add(10)
end

def f_pipe_into_def_style_builtin # => 3
  [1, 2, 3] |> len()
end

# --- comprehensions --------------------------------------------------------

def f_comprehension_filter # => [4, 6]
  [x * 2 for x in [1, 2, 3] if x > 1]
end

def f_comprehension_range # => [0, 1, 4, 9]
  [i * i for i in 0...4]
end

def f_comprehension_hash_keys # => [a, b]
  [k for k in {"a": 1, "b": 2}]
end

def f_comprehension_string_chars # => [A, B]
  [c.upcase for c in "ab"]
end

def f_comprehension_uses_outer_local # => [11, 12]
  base = 10
  [base + x for x in [1, 2]]
end

# --- pattern matching ------------------------------------------------------

def f_match_literal_int # => answer
  match 42 {
    0 => "zero",
    42 => "answer",
    _ => "other"
  }
end

def f_match_literal_string # => ok
  match "active" {
    "banned" => "no",
    "active" => "ok",
    _ => "?"
  }
end

def f_match_array_length # => two
  match [7, 8] {
    [] => "empty",
    [_] => "one",
    [_, _] => "two",
    _ => "many"
  }
end

def f_match_array_rest # => 1 then 2 more
  match [1, 2, 3] {
    [first, ...rest] => "#{first} then #{rest.length} more",
    _ => "none"
  }
end

def f_match_nested_array # => 6
  match [1, [2, 3]] {
    [a, [b, c]] => a + b + c,
    _ => 0
  }
end

def f_match_hash_binding # => Al is 3
  match {"name": "Al", "age": 3} {
    {name: n, age: a} => "#{n} is #{a}",
    _ => "none"
  }
end

def f_match_nested_hash # => Al wrote 2
  data = {"user": {"name": "Al"}, "posts": [1, 2]}
  match data {
    {user: {name: n}, posts: posts} => "#{n} wrote #{posts.length}",
    _ => "none"
  }
end

def f_match_guard_order # => [negative, zero, small, large]
  [-1, 0, 5, 50].map do |n|
    match n {
      n if n < 0 => "negative",
      0 => "zero",
      n if n < 10 => "small",
      _ => "large"
    }
  end
end

def f_match_type_patterns # => [int 1, str ab, float 1.5, bool true, other]
  [1, "ab", 1.5, true, [1]].map do |v|
    match v {
      Int: n => "int #{n}",
      String: s => "str #{s}",
      Float: f => "float #{f}",
      Bool: b => "bool #{b}",
      _ => "other"
    }
  end
end

def f_match_type_pattern_guard # => big 5
  match 5 {
    Int: n if n > 3 => "big #{n}",
    _ => "small"
  }
end

def f_match_nil_arm # => nothing
  match nil {
    nil => "nothing",
    _ => "something"
  }
end

def f_match_binding_catch_all # => got 9
  match 9 {
    0 => "zero",
    other => "got #{other}"
  }
end

def f_match_as_value_in_assignment # => LOW
  label = match 2 {
    n if n < 5 => "low",
    _ => "high"
  }
  label.upcase
end

def f_match_inside_map # => [one, two, many]
  [1, 2, 3].map do |n|
    match n {
      1 => "one",
      2 => "two",
      _ => "many"
    }
  end
end

def f_match_inside_for # => 1a2b
  out = ""
  for pair in [[1, "a"], [2, "b"]]
    out += match pair {
      [n, s] => "#{n}#{s}",
      _ => "?"
    }
  end
  out
end

def f_match_arm_calls_lambda # => 30
  triple = fn(x) { x * 3 }
  match 10 {
    n if n > 0 => triple(n),
    _ => 0
  }
end

def f_match_no_arm_matches # => true
  try
    v = match 3 {
      1 => "one"
    }
    v.nil?
  catch e
    true
  end
end

# --- errors ----------------------------------------------------------------

def f_throw_string_caught # => boom
  try
    throw "boom"
  catch e
    e
  end
end

def f_throw_hash_intact # => 404 nope
  try
    throw {"code": 404, "message": "nope"}
  catch e
    "#{e["code"]} #{e["message"]}"
  end
end

def f_throw_array_intact # => 2
  try
    throw [1, 2, 3]
  catch e
    e[1]
  end
end

def f_throw_int # => 7
  try
    throw 7
  catch e
    e
  end
end

def f_runtime_error_is_string # => string
  try
    [1][5]
  catch e
    e.class
  end
end

def f_division_by_zero_caught # => true
  try
    10 / 0
    false
  catch e
    "#{e}".downcase.includes?("division")
  end
end

def f_typed_catch_value_error # => ValueError: bad value
  try
    throw ValueError.new("bad value")
  catch ValueError e
    e.to_s
  end
end

def f_typed_catch_message # => bad key
  try
    throw KeyError.new("bad key")
  catch KeyError e
    e.message
  end
end

def f_typed_catch_base_error_catches_sub # => base got TypeError
  try
    throw TypeError.new("t")
  catch Error e
    "base got #{e.class}"
  end
end

def f_typed_catch_order_first_match # => index
  try
    throw IndexError.new("i")
  catch KeyError e
    "key"
  catch IndexError e
    "index"
  catch e
    "any"
  end
end

def f_typed_catch_falls_to_bare # => any boom
  try
    throw "boom"
  catch ValueError e
    "typed"
  catch e
    "any #{e}"
  end
end

def f_typed_catch_unmatched_rethrows # => outer
  try
    try
      throw RuntimeError.new("r")
    catch KeyError e
      "inner"
    end
  catch e
    "outer"
  end
end

def f_typed_catch_module_class_inside # => caught ledger
  MxLedger::Desk.from_here
end

def f_typed_catch_module_class_of_another_module # => caught treasury
  MxLedger::Desk.from_elsewhere
end

def f_typed_catch_qualified_name # => ledger
  try
    throw MxLedger::Refused.new("ledger")
  catch MxTreasury::Refused e
    "treasury"
  catch MxLedger::Refused e
    "ledger"
  end
end

def f_typed_catch_qualified_name_without_a_variable # => ledger
  try
    throw MxLedger::Refused.new("no")
  catch MxTreasury::Refused
    "treasury"
  catch MxLedger::Refused
    "ledger"
  end
end

def f_typed_catch_short_name_outside_the_module # => short no
  try
    throw MxLedger::Refused.new("no")
  catch Refused e
    "short #{e.message}"
  end
end

def f_domain_error_details # => 30
  try
    throw DomainError.new("low", {"needed": 30})
  catch DomainError e
    e.details["needed"]
  end
end

def f_finally_order_normal # => [try, finally, after]
  r = []
  try
    r.push("try")
  catch e
    r.push("catch")
  finally
    r.push("finally")
  end
  r.push("after")
  r
end

def f_finally_order_with_error # => [try, catch, finally]
  r = []
  try
    r.push("try")
    throw "x"
  catch e
    r.push("catch")
  finally
    r.push("finally")
  end
  r
end

def f_finally_runs_on_return # => [body, fin]
  r = []
  f = fn() {
    try
      r.push("body")
      return 1
    finally
      r.push("fin")
    end
  }
  f()
  r
end

def f_finally_return_wins # => this wins
  f = fn() {
    try
      throw "lost"
    finally
      return "this wins"
    end
  }
  f()
end

def f_nested_try_inner_catches # => [inner x, after]
  r = []
  try
    try
      throw "x"
    catch e
      r.push("inner #{e}")
    end
    r.push("after")
  catch e
    r.push("outer")
  end
  r
end

def f_rethrow_from_catch # => outer saw wrapped: x
  try
    try
      throw "x"
    catch e
      throw "wrapped: #{e}"
    end
  catch e
    "outer saw #{e}"
  end
end

def f_error_from_lambda_propagates # => caught bad 3
  check = fn(x) {
    throw "bad #{x}" if x > 2
    x
  }
  try
    [1, 2, 3].map { |x| check(x) }
  catch e
    "caught #{e}"
  end
end

def f_error_from_nested_blocks # => 2x2
  try
    [1, 2].each do |i|
      [1, 2].each do |j|
        throw "#{i}x#{j}" if i * j == 4
      end
    end
    "none"
  catch e
    e
  end
end

def f_postfix_rescue_runtime_error # => fallback
  v = [1][9].upcase rescue "fallback"
  v
end

def f_postfix_rescue_keeps_value # => 5
  v = 5 rescue 0
  v
end

def f_try_as_value_success # => 42
  v = try
    40 + 2
  catch e
    0
  end
  v
end

def f_try_as_value_failure # => -1
  v = try
    throw "nope"
  catch e
    -1
  end
  v
end

def f_try_as_tail_value # => ok
  try
    "ok"
  catch e
    "bad"
  end
end

def f_begin_rescue_ensure_aliases # => [b, r, en]
  r = []
  begin
    r.push("b")
    throw "x"
  rescue e
    r.push("r")
  ensure
    r.push("en")
  end
  r
end

def f_try_in_loop_continues # => [1, err, 3]
  [1, 2, 3].map do |i|
    try
      throw "err" if i == 2
      i
    catch e
      e
    end
  end
end

def f_catch_paren_variable # => p
  try
    throw "p"
  catch (e)
    e
  end
end

def f_error_undefined_method_message # => true
  call = fn(s) { s.no_such_method_here }
  try
    call("abc")
    false
  catch e
    "#{e}".includes?("no_such_method_here")
  end
end

# --- scoping ---------------------------------------------------------------

def f_scope_for_var_visible_after # => 3
  last = 0
  for i in [1, 2, 3]
    last = i
  end
  last
end

def f_scope_while_assignment_updates_outer # => 3
  n = 0
  while n < 3
    n += 1
  end
  n
end

def f_scope_block_assignment_updates_outer # => last c
  seen = "none"
  ["a", "b", "c"].each { |s| seen = "last #{s}" }
  seen
end

def f_scope_let_in_block_keeps_outer # => outer
  name = "outer"
  [1].each do |i|
    let name = "inner #{i}"
  end
  name
end

def f_scope_block_param_shadows_outer # => [x, 9]
  x = "x"
  r = [9].map { |x| x }
  [x, r[0]]
end

# --- operators on mixed types ----------------------------------------------

def f_int_plus_float # => 3.5
  1 + 2.5
end

def f_string_plus_int_converts # => a1
  "a" + 1
end

def f_string_plus_to_s # => a1
  "a" + 1.to_s
end

def f_string_times_int # => ababab
  "ab" * 3
end

def f_array_plus_array # => [1, 2, 3]
  [1] + [2, 3]
end

def f_compare_int_string_raises # => raised
  less = fn(a, b) { a < b }
  try
    less(1, "2")
    "no"
  catch e
    "raised"
  end
end

def f_nil_plus_raises # => raised
  add = fn(a, b) { a + b }
  try
    add(nil, 1)
    "no"
  catch e
    "raised"
  end
end

def f_equality_mixed_types # => [false, true, false]
  [1 == "1", 1 == 1.0, nil == false]
end

def f_modulo_and_pow # => [1, 8]
  [7 % 3, 2.pow(3)]
end

# --- calls, named args, spread, multiple return ----------------------------

def f_named_args_lpad_rpad # => [007, ab..]
  ["7".lpad(3, "0"), "ab".rpad(4, ".")]
end

def f_spread_into_call # => 10
  nums = [1, 2, 3]
  [...nums, 4].sum
end

def f_multiple_return_via_array # => 3 and 7
  min_max = fn(xs) { [xs.min, xs.max] }
  pair = min_max([7, 3, 5])
  "#{pair[0]} and #{pair[1]}"
end

def f_multiple_return_destructured_in_block # => [3-7]
  [[3, 7]].map { |lo, hi| "#{lo}-#{hi}" }
end

def f_string_format_through_lambda # => [   1.5,  12.25]
  money = fn(x) { x.round(2).to_s.lpad(6, " ") }
  [money(1.5), money(12.25)]
end

def f_string_join_via_lambda_map # => a, b, c
  wrap = fn(s) { s }
  ["a", "b", "c"].map(wrap).join(", ")
end

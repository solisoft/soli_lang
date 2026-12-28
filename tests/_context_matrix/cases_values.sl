# The context matrix's corpus: values and builtins (strings, numbers,
# booleans and nil, arrays, hashes, ranges, JSON, Regex, Crypto, DateTime,
# operators). Same rules as cases_control_flow.sl; every name starts with `v_`.

# --- strings: case, trim, search ------------------------------------------

def v_str_upcase # => HELLO
  "hello".upcase
end

def v_str_downcase # => hello
  "HeLLo".downcase
end

def v_str_capitalize # => Hello world
  "hello world".capitalize
end

def v_str_trim # => [a b]
  "[" + "  a b \t\n".trim + "]"
end

def v_str_lstrip_rstrip # => [x  |  y]
  "[" + "  x  ".lstrip + "|" + "  y  ".rstrip + "]"
end

def v_str_split # => [a, b, c]
  "a,b,c".split(",")
end

def v_str_split_count # => 3
  "a, b, c".split(", ").length
end

def v_str_join # => a-b-c
  ["a", "b", "c"].join("-")
end

def v_str_join_numbers # => 1, 2, 3
  [1, 2, 3].join(", ")
end

def v_str_replace_all # => b-b-b
  "a-a-a".replace("a", "b")
end

def v_str_sub_first # => HeLlo
  "Hello".sub("l", "L")
end

def v_str_gsub # => HeLLo
  "Hello".gsub("l", "L")
end

def v_str_includes # => true false
  "#{"hello".includes?("ell")} #{"hello".includes?("xyz")}"
end

def v_str_starts_ends # => true true false
  s = "report.pdf"
  "#{s.starts_with?("rep")} #{s.ends_with?(".pdf")} #{s.ends_with?(".doc")}"
end

def v_str_index_of # => 2
  "Hello".index_of("l")
end

def v_str_index_of_missing # => -1
  "Hello".index_of("z")
end

def v_str_substring # => Hel
  "Hello".substring(0, 3)
end

def v_str_substring_to_end # => llo
  "Hello".substring(2)
end

def v_str_substring_negative # => llo
  "Hello".substring(-3)
end

def v_str_index_char # => e
  "Hello"[1]
end

def v_str_index_negative # => o
  "Hello"[-1]
end

def v_str_index_out_of_range_rescue # => none
  "abc"[10] rescue "none"
end

# --- strings: padding, reverse, chars, length ------------------------------

def v_str_lpad # => 00042
  "42".lpad(5, "0")
end

def v_str_rpad # => ab...
  "ab".rpad(5, ".")
end

def v_str_lpad_default_space # => [  x]
  "[" + "x".lpad(3) + "]"
end

def v_str_lpad_shorter_width # => hello
  "hello".lpad(3, "0")
end

def v_str_center # => [*ab*]
  "[" + "ab".center(4, "*") + "]"
end

def v_str_reverse # => cba
  "abc".reverse
end

def v_str_chars # => [h, i]
  "hi".chars
end

def v_str_length # => 5
  "hello".length
end

def v_str_empty_length # => 0
  "".length
end

def v_str_unicode_length # => 5 6
  "héllo".length.to_s + " " + "héllo".bytesize.to_s
end

def v_str_emoji_length # => 1 4
  s = "😀"
  "#{s.length} #{s.bytesize}"
end

def v_str_unicode_index # => é
  "héllo"[1]
end

def v_str_unicode_upcase # => ÉCOLE
  "école".upcase
end

def v_str_lines # => [l1, l2]
  "l1\nl2".lines
end

def v_str_repeat # => ababab
  "ab" * 3
end

def v_str_truncate # => héllo...
  "héllo wörld".truncate(8)
end

def v_str_delete_prefix_suffix # => name
  "prefix-name.txt".delete_prefix("prefix-").delete_suffix(".txt")
end

def v_str_slugify # => cafe-restaurant
  "Café & Restaurant".slugify
end

def v_str_camelize # => helloWorld HelloWorld
  "#{"hello_world".camelize} #{"hello_world".camelize(true)}"
end

# --- strings: interpolation, escapes, building ------------------------------

def v_str_interp_expression # => 2 + 3 = 5
  a = 2
  b = 3
  "#{a} + #{b} = #{a + b}"
end

def v_str_interp_method_call # => HI there
  word = "hi"
  "#{word.upcase} there"
end

def v_str_interp_hash_quotes # => Name: Ann
  person = {"name": "Ann"}
  "Name: #{person["name"]}"
end

def v_str_interp_nested_string # => outer a.b
  a = "a"
  b = "b"
  "outer #{"#{a}.#{b}"}"
end

def v_str_interp_ternary # => big
  n = 10
  "#{n > 5 ? "big" : "small"}"
end

def v_str_interp_nil # => [null]
  x = nil
  "[#{x}]"
end

def v_str_single_quote_interp # => v=3
  v = 3
  'v=#{v}'
end

def v_str_escape_tab_length # => 3
  "a\tb".length
end

def v_str_escape_newline_split # => 2
  "a\nb".split("\n").length
end

def v_str_escape_quote # => say "hi"
  "say \"hi\""
end

def v_str_escape_backslash # => 3 a\b
  s = "a\\b"
  "#{s.length} #{s}"
end

def v_str_unicode_escape # => é
  "\u00e9"
end

def v_str_raw_string # => C:\dir 6
  s = r"C:\dir"
  "#{s} #{s.length}"
end

def v_str_concat_number # => Value: 42
  "Value: " + 42
end

def v_str_append_operator # => abc
  buf = "a"
  buf << "b"
  buf += "c"
  buf
end

def v_str_build_in_loop # => 0,1,2,3
  out = ""
  4.times do |i|
    out += "," unless i == 0
    out += i.to_s
  end
  out
end

def v_str_compare # => true false true
  "#{"apple" < "banana"} #{"a" == "A"} #{"abc" == "abc"}"
end

# --- strings: conversions -----------------------------------------------------

def v_str_to_i # => 42
  "42".to_i
end

def v_str_to_i_invalid # => 0
  "nope".to_i
end

def v_str_to_i_hex # => 255
  "ff".to_i(16)
end

def v_str_to_f # => 3.5
  "3.5".to_f
end

def v_int_builtin # => 43
  int("42") + 1
end

def v_float_builtin # => 4
  float("3.5") + 0.5
end

def v_str_builtin # => 55
  str(5) + str(5)
end

def v_int_parse_failure_rescue # => fallback
  int("abc") rescue "fallback"
end

def v_int_to_s # => 42!
  42.to_s + "!"
end

def v_nil_to_s # => []
  "[" + nil.to_s + "]"
end

def v_str_to_sym # => :abc
  "abc".to_sym
end

def v_str_regex_match # => [123]
  "abc123".match("\\d+")
end

def v_str_scan # => [1, 2]
  "a1b2".scan("\\d")
end

# --- numbers ------------------------------------------------------------------

def v_num_precedence # => 14
  2 + 3 * 4
end

def v_num_parens # => 20
  n = (2 + 3) * 4
  n
end

def v_num_int_division # => 3
  10 / 3
end

def v_num_float_division # => 3.5
  7 / 2.0
end

def v_num_to_f_division # => 3.5
  7.to_f / 2
end

def v_num_modulo # => 1
  10 % 3
end

def v_num_float_prints_without_zero # => 2
  1.5 + 0.5
end

def v_num_float_sum # => 0.30000000000000004
  0.1 + 0.2
end

def v_num_round # => 4
  3.5.round
end

def v_num_round_digits # => 3.14
  3.14159.round(2)
end

def v_num_round_negative_digits # => 1300
  1250.round(-2)
end

def v_num_floor_ceil # => 10 11
  "#{10.5.floor} #{10.2.ceil}"
end

def v_num_abs # => 5 2.5
  "#{(-5).abs} #{(-2.5).abs}"
end

def v_num_unary_minus_method # => -3
  -3.abs
end

def v_num_sqrt_pow # => 4 1024
  "#{16.sqrt} #{2.pow(10)}"
end

def v_num_clamp # => 5 1 3
  "#{7.clamp(1, 5)} #{(-2).clamp(1, 5)} #{3.clamp(1, 5)}"
end

def v_num_between # => true false
  "#{5.between?(1, 10)} #{11.between?(1, 10)}"
end

def v_num_predicates # => true true true true
  "#{0.zero?} #{4.even?} #{7.odd?} #{(-3).negative?}"
end

def v_num_underscores # => 1000001
  1_000_000 + 1
end

def v_num_big_int # => 9223372036854775807
  9223372036854775806 + 1
end

def v_num_overflow_raises # => overflow
  big = 9223372036854775807
  try
    big + 1
  catch e
    "overflow"
  end
end

def v_num_compound_ops # => 8
  n = 10
  n += 5
  n -= 3
  n *= 2
  n /= 3
  n %= 9
  n
end

def v_num_int_float_mix # => 3.5 float
  x = 3 + 0.5
  "#{x} #{type(x)}"
end

def v_num_type_int # => int
  type(5)
end

def v_num_equality_int_float # => true
  1 == 1.0
end

def v_num_comparison_chain # => true
  x = 5
  1 < x && x < 10
end

def v_num_times_sum # => 10
  total = 0
  5.times { |i| total += i }
  total
end

# --- booleans, nil, truthiness -------------------------------------------------

def v_nil_nil_q # => true false
  "#{nil.nil?} #{0.nil?}"
end

def v_nil_equals_null # => true
  nil == null
end

def v_blank_present # => true true true false true
  "#{"".blank?} #{"  ".blank?} #{nil.blank?} #{"a".blank?} #{"a".present?}"
end

def v_blank_collections # => true true false
  "#{[].blank?} #{{}.blank?} #{[1].blank?}"
end

def v_truthy_zero # => yes
  0 ? "yes" : "no"
end

def v_truthy_empty_string # => yes
  "" ? "yes" : "no"
end

def v_truthy_empty_array # => yes
  [] ? "yes" : "no"
end

def v_falsy_nil_false # => no no
  a = nil ? "yes" : "no"
  b = false ? "yes" : "no"
  "#{a} #{b}"
end

def v_nil_coalesce # => default 0 false
  a = nil
  b = 0
  c = false
  "#{a ?? "default"} #{b ?? 1} #{c ?? true}"
end

def v_or_default # => 0 fallback
  b = 0
  c = nil
  "#{b || 5} #{c || "fallback"}"
end

def v_or_assign # => 5 0
  a = nil
  a ||= 5
  b = 0
  b ||= 9
  "#{a} #{b}"
end

def v_or_assign_false # => true
  flag = false
  flag ||= true
  flag
end

def v_nil_assign_keeps_false # => false
  flag = false
  flag ??= true
  flag
end

def v_and_assign # => 10 null
  a = 5
  a &&= 10
  b = nil
  b &&= 10
  "#{a} #{b}"
end

def v_and_or_values # => 2 1 null
  "#{1 && 2} #{1 || 2} #{nil && 2}"
end

def v_not_keyword # => false true
  "#{not true} #{!nil}"
end

def v_and_or_keywords # => true false
  "#{true or false} #{false and true}"
end

def v_bool_equality # => true false
  "#{true == true} #{true == 1}"
end

def v_safe_navigation_nil # => null
  user = nil
  user&.name
end

def v_safe_navigation_chain # => ANN
  user = {"profile": {"name": "ann"}}
  user&.profile&.name&.upcase
end

def v_safe_navigation_missing_middle # => none
  user = {"profile": nil}
  user&.profile&.name ?? "none"
end

# --- arrays --------------------------------------------------------------------

def v_arr_push_pop # => 4 [1, 2, 3]
  xs = [1, 2, 3]
  xs.push(4)
  last = xs.pop
  "#{last} #{xs}"
end

def v_arr_shovel # => [1, 2]
  xs = [1]
  xs << 2
  xs
end

def v_arr_unshift_result # => [0, 1, 2]
  [1, 2].unshift(0)
end

def v_arr_insert # => [a, x, b]
  ["a", "b"].insert(1, "x")
end

def v_arr_map # => [2, 4, 6]
  [1, 2, 3].map { |x| x * 2 }
end

def v_arr_filter # => [3, 4]
  [1, 2, 3, 4].filter { |x| x > 2 }
end

def v_arr_select_alias # => [2, 4]
  [1, 2, 3, 4].select { |x| x.even? }
end

def v_arr_reject # => [1, 3]
  [1, 2, 3, 4].reject { |x| x.even? }
end

def v_arr_reduce # => 10
  [1, 2, 3, 4].reduce(fn(acc, x) { acc + x }, 0)
end

def v_arr_sum_min_max # => 6 1 3
  xs = [3, 1, 2]
  "#{xs.sum} #{xs.min} #{xs.max}"
end

def v_arr_empty_sum # => 0
  [].sum
end

def v_arr_float_sum # => 4
  [1.5, 2.5].sum
end

def v_arr_sort # => [1, 2, 3]
  [3, 1, 2].sort
end

def v_arr_sort_strings # => [apple, banana, cherry]
  ["cherry", "apple", "banana"].sort
end

def v_arr_sort_by # => [3, 2, 1]
  [1, 3, 2].sort_by { |x| -x }
end

def v_arr_sort_by_length # => [a, bb, ccc]
  ["ccc", "a", "bb"].sort_by { |s| s.length }
end

def v_arr_sort_does_not_mutate # => [3, 1, 2]
  xs = [3, 1, 2]
  xs.sort
  xs
end

def v_arr_reverse # => [3, 2, 1]
  [1, 2, 3].reverse
end

def v_arr_uniq # => [1, 2, 3]
  [1, 2, 1, 3, 2].uniq
end

def v_arr_flatten # => [1, 2, 3, 4]
  [1, [2, [3, 4]]].flatten
end

def v_arr_compact # => [1, 2]
  [1, nil, 2, nil].compact
end

def v_arr_take_drop # => [1, 2] [3, 4]
  xs = [1, 2, 3, 4]
  "#{xs.take(2)} #{xs.drop(2)}"
end

def v_arr_first_last # => 1 3 [1, 2] [2, 3]
  xs = [1, 2, 3]
  "#{xs.first} #{xs.last} #{xs.first(2)} #{xs.last(2)}"
end

def v_arr_first_of_empty # => null
  [].first
end

def v_arr_zip # => [[1, a], [2, b]]
  [1, 2].zip(["a", "b"])
end

def v_arr_tally # => {a => 2, b => 1}
  ["a", "b", "a"].tally()
end

def v_arr_group_by_field # => [a, b]
  rows = [{"k": "a", "n": 1}, {"k": "b", "n": 2}, {"k": "a", "n": 3}]
  rows.group_by("k").keys
end

def v_arr_sum_by_pluck # => 6 [1, 2, 3]
  rows = [{"n": 1}, {"n": 2}, {"n": 3}]
  "#{rows.sum_by("n")} #{rows.pluck("n")}"
end

def v_arr_symbol_proc # => [1, 2]
  [{"n": 1}, {"n": 2}].map(&:n)
end

def v_arr_any_all_none # => true false true
  xs = [1, 2, 3]
  "#{xs.any? { |x| x > 2 }} #{xs.all? { |x| x > 2 }} #{xs.none? { |x| x > 5 }}"
end

def v_arr_any_without_block # => true false
  "#{[1].any?} #{[].any?}"
end

def v_arr_count_block # => 2
  [1, 2, 3].count { |x| x > 1 }
end

def v_arr_find # => 3
  [1, 3, 5].find { |x| x > 2 }
end

def v_arr_find_missing # => null
  [1, 2].find { |x| x > 9 }
end

def v_arr_index_of_includes # => 1 -1 true
  xs = ["a", "b"]
  "#{xs.index_of("b")} #{xs.index_of("z")} #{xs.includes?("a")}"
end

def v_arr_empty # => true false
  "#{[].empty?} #{[0].empty?}"
end

def v_arr_negative_index # => 3 2
  xs = [1, 2, 3]
  "#{xs[-1]} #{xs[-2]}"
end

def v_arr_out_of_range_raises # => out
  [1, 2, 3][10] rescue "out"
end

def v_arr_slice # => [2, 3]
  [1, 2, 3, 4].slice(1, 3)
end

def v_arr_equality # => true false
  "#{[1, [2, 3]] == [1, [2, 3]]} #{[1, 2] == [2, 1]}"
end

def v_arr_nested_access # => 4
  grid = [[1, 2], [3, 4]]
  grid[1][1]
end

def v_arr_concat_plus # => [1, 2, 3]
  [1] + [2, 3]
end

def v_arr_difference # => [1, 3]
  [1, 2, 3, 2] - [2]
end

def v_arr_spread # => [0, 1, 2, 9]
  xs = [1, 2]
  [0, ...xs, 9]
end

def v_arr_plus_assign # => [1, 2]
  xs = [1]
  xs += [2]
  xs
end

def v_arr_index_assign # => [1, 20, 3]
  xs = [1, 2, 3]
  xs[1] = 20
  xs
end

def v_arr_words_literal # => [a, b, c]
  %w[a b c]
end

def v_arr_each_with_index # => [a0, b1]
  out = []
  ["a", "b"].each_with_index { |s, i| out.push("#{s}#{i}") }
  out
end

def v_arr_length_mixed # => 4
  [1, "a", nil, [2]].length
end

def v_arr_print_mixed # => [1, a, null, true]
  [1, "a", nil, true]
end

# --- hashes --------------------------------------------------------------------

def v_hash_print # => {a => 1, b => two}
  {"a": 1, "b": "two"}
end

def v_hash_bare_keys # => 3
  h = {name: "Al", age: 3}
  h["age"]
end

def v_hash_dot_access # => Alice
  person = {"name": "Alice"}
  person.name
end

def v_hash_missing_key # => null
  {"a": 1}["z"]
end

def v_hash_missing_dot # => null
  {"a": 1}.zzz
end

def v_hash_keys_values # => [a, b] [1, 2]
  h = {"a": 1, "b": 2}
  "#{h.keys} #{h.values}"
end

def v_hash_length # => 2
  {"a": 1, "b": 2}.length
end

def v_hash_has_key # => true false
  h = {"a": nil}
  "#{h.has_key("a")} #{h.has_key("b")}"
end

def v_hash_delete # => 1 {b => 2}
  h = {"a": 1, "b": 2}
  removed = h.delete("a")
  "#{removed} #{h}"
end

def v_hash_merge # => {a => 1, b => 3, c => 4}
  {"a": 1, "b": 2}.merge({"b": 3, "c": 4})
end

def v_hash_merge_does_not_mutate # => {a => 1}
  h = {"a": 1}
  h.merge({"b": 2})
  h
end

def v_hash_map_returns_hash # => {a => 2, b => 4}
  {"a": 1, "b": 2}.map { |k, v| [k, v * 2] }
end

def v_hash_map_texts_returns_array # => [a=1, b=2] a=1&b=2
  h = {"a": 1, "b": 2}
  texts = h.map { |k, v| "#{k}=#{v}" }
  "#{texts} #{texts.join("&")}"
end

def v_hash_map_next # => {b => 2} [null, b]
  h = {"a": 1, "b": 2}
  pairs = h.map do |k, v|
    next if v == 1

    [k, v]
  end
  names = h.map do |k, v|
    next if v == 1

    k
  end
  "#{pairs} #{names}"
end

def v_hash_map_empty # => {} []
  "#{{}.map { |k, v| [k, v] }} #{{}.map { |k, v| "#{k}=#{v}" }}"
end

def v_hash_comprehension_bare_key # => {ab => 2, c => 1}
  {word: word.length for word in ["ab", "c"]}
end

def v_hash_comprehension_keys # => {1 => 1, 3 => 9} {k1 => 1, k2 => 2}
  odd = {n => n * n for n in [1, 2, 3] if n != 2}
  named = {"k#{n}": n for n in 1..2}
  "#{odd} #{named}"
end

def v_hash_filter # => {b => 2}
  {"a": 1, "b": 2}.filter { |k, v| v > 1 }
end

def v_hash_each_order # => c=3,a=1,b=2
  out = []
  {"c": 3, "a": 1, "b": 2}.each do |k, v|
    out.push("#{k}=#{v}")
  end
  out.join(",")
end

def v_hash_insertion_order_after_set # => [z, a, m]
  h = {"z": 1}
  h["a"] = 2
  h["m"] = 3
  h.keys
end

def v_hash_dig # => 7
  {"a": {"b": {"c": 7}}}.dig("a", "b", "c")
end

def v_hash_dig_missing # => null
  {"a": {}}.dig("a", "b", "c")
end

def v_hash_fetch_default # => 0
  {"a": 1}.fetch("z", 0)
end

def v_hash_slice_except # => {a => 1} {b => 2}
  h = {"a": 1, "b": 2}
  "#{h.slice(["a"])} #{h.except(["a"])}"
end

def v_hash_transform_values # => {a => 10}
  {"a": 1}.transform_values { |v| v * 10 }
end

def v_hash_equality # => true false
  "#{{"a": 1, "b": 2} == {"b": 2, "a": 1}} #{{"a": 1} == {"a": 2}}"
end

def v_hash_nested_update # => {a => {b => 2}}
  h = {"a": {"b": 1}}
  h["a"]["b"] = 2
  h
end

def v_hash_dot_assign # => a@b
  person = {}
  person.email = "a@b"
  person["email"]
end

def v_hash_or_assign_entry # => {a => 1, b => 2}
  h = {"a": 1}
  h["a"] ||= 5
  h["b"] ||= 2
  h
end

def v_hash_counter_build # => {a => 2, b => 1}
  counts = {}
  ["a", "b", "a"].each do |w|
    counts[w] = (counts[w] ?? 0) + 1
  end
  counts
end

def v_hash_key_named_like_method # => 2048 2
  row = {"size": 2048, "key": "abc"}
  "#{row.size} #{row.size()}"
end

def v_hash_empty # => true {}
  h = {}
  "#{h.empty?} #{h}"
end

def v_hash_values_map # => [2, 4]
  {"a": 1, "b": 2}.values.map { |v| v * 2 }
end

def v_hash_int_value_sum # => 6
  total = 0
  {"a": 1, "b": 2, "c": 3}.each { |k, v| total += v }
  total
end

# --- ranges ----------------------------------------------------------------------

def v_range_inclusive # => [1, 2, 3]
  xs = (1..3).map { |i| i }
  xs
end

def v_range_exclusive # => [1, 2]
  xs = (1...3).map { |i| i }
  xs
end

def v_range_builtin # => [0, 1, 2]
  range(0, 3)
end

def v_range_for_inclusive # => 15
  total = 0
  for i in 1..5
    total += i
  end
  total
end

def v_range_for_exclusive_indexes # => [a0, b1]
  xs = ["a", "b"]
  out = []
  for i in 0...xs.length
    out.push("#{xs[i]}#{i}")
  end
  out
end

def v_range_length # => 50
  xs = (1..50).map { |i| i }
  xs.length
end

def v_range_empty_when_reversed # => []
  xs = (3..1).map { |i| i }
  xs
end

def v_range_variables # => [2, 3, 4]
  lo = 2
  hi = 4
  (lo..hi).map { |i| i }
end

# --- JSON --------------------------------------------------------------------------

def v_json_stringify # => {"a":1,"b":[1,2]}
  json_stringify({"a": 1, "b": [1, 2]})
end

def v_json_parse_access # => 2
  data = json_parse("{\"a\": [1, 2]}")
  data["a"][1]
end

def v_json_round_trip # => true
  original = {"n": 1, "s": "x", "list": [1, "two", nil], "nested": {"ok": true}}
  json_parse(json_stringify(original)) == original
end

def v_json_number_vs_string # => int string
  data = json_parse("{\"a\": 1, \"b\": \"1\"}")
  "#{type(data["a"])} #{type(data["b"])}"
end

def v_json_float # => 1.5
  json_parse("{\"x\": 1.5}")["x"]
end

def v_json_null_and_bool # => true true
  data = json_parse("{\"a\": null, \"b\": false}")
  "#{data["a"].nil?} #{data["b"] == false}"
end

def v_json_to_json # => [1,"a",null]
  [1, "a", nil].to_json
end

def v_json_escapes_quotes # => {"q":"say \"hi\""}
  json_stringify({"q": "say \"hi\""})
end

def v_json_parse_invalid_rescue # => bad
  json_parse("{nope") rescue "bad"
end

def v_json_parse_json_method # => 3
  "{\"q\": 3}".parse_json["q"]
end

# --- Regex, Crypto, Base64 ------------------------------------------------------------

def v_regex_matches # => true false
  "#{Regex.matches("^a.c$", "abc")} #{Regex.matches("^a.c$", "abcd")}"
end

def v_regex_find # => 42 3
  m = Regex.find("\\d+", "ab 42 cd")
  "#{m["match"]} #{m["start"]}"
end

def v_regex_find_all # => [1, 22]
  Regex.find_all("\\d+", "1 and 22").map { |m| m["match"] }
end

def v_regex_replace_all # => a b c
  Regex.replace_all("\\s+", "a   b  c", " ")
end

def v_regex_split # => [a, b, c]
  Regex.split(",\\s*", "a, b,c")
end

def v_regex_escape # => a\.b
  Regex.escape("a.b")
end

def v_crypto_sha256 # => ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad
  Crypto.sha256("abc")
end

def v_base64_encode # => aGVsbG8=
  Base64.encode("hello")
end

def v_base64_round_trip # => héllo
  Base64.decode(Base64.encode("héllo"))
end

# --- DateTime with a fixed instant ------------------------------------------------------

def v_dt_parse_parts # => 2024 1 15 10
  dt = DateTime.parse("2024-01-15T10:30:00Z")
  "#{dt.year} #{dt.month} #{dt.day} #{dt.hour}"
end

def v_dt_format # => 2024-01-15 10:30
  DateTime.parse("2024-01-15T10:30:00Z").format("%Y-%m-%d %H:%M")
end

def v_dt_to_unix # => 1705314600
  DateTime.parse("2024-01-15T10:30:00Z").to_unix
end

def v_dt_add_days # => 2024-02-01
  DateTime.parse("2024-01-31T00:00:00Z").add_days(1).format("%Y-%m-%d")
end

def v_dt_from_unix_iso # => 2024-01-01T00:00:00+00:00
  DateTime.from_unix(1704067200).to_iso
end

def v_dt_compare # => true
  DateTime.parse("2024-01-02") > DateTime.parse("2024-01-01")
end

def v_dt_offset_kept # => 10
  DateTime.parse("2024-01-15T10:30:00+02:00").hour
end

def v_duration_seconds # => 7200
  Duration.hours(2).total_seconds
end

def v_decimal_literal_adds_exactly # => 20.00
  price = 19.99D
  price + 0.01D
end

def v_decimal_annotation # => 2.5
  let price: Decimal = 2.50D
  price
end

def v_symbol_literal # => :ready
  :ready
end

def v_greater_equal # => [true, false, true]
  [3 >= 2, 2 >= 3, 2 >= 2]
end

def v_postfix_increment_and_decrement # => 2
  i = 1
  i++
  i++
  i--
  i
end

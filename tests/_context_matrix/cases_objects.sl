# The context matrix's corpus (tests/context_matrix_test.rs): objects.
#
# Same rules as cases_control_flow.sl. The classes, modules, interfaces and
# enums these cases use are in fixtures.sl (every name starts with `Mx`).
# A case that touches static state resets it first: the served contexts run
# every case twice in the same process.

# --- construction ----------------------------------------------------------

def o_new_with_args # => 3
  MxPoint.new(1, 2).sum
end

def o_new_to_s # => (1, 2)
  MxPoint.new(1, 2)
end

def o_new_named_args # => (5, 7)
  MxPoint.new(y: 7, x: 5)
end

def o_new_no_parens # => 0
  MxBag.new.items.length
end

def o_new_empty_parens # => bee
  MxBag.new().b
end

def o_new_field_defaults # => 1-bee
  bag = MxBag.new
  "#{bag.a}-#{bag.b}"
end

def o_new_named_fields_no_constructor # => 9-bee
  bag = MxBag.new(a: 9)
  "#{bag.a}-#{bag.b}"
end

def o_new_hash_fields_no_constructor # => 1-zed
  bag = MxBag.new({"b": "zed"})
  "#{bag.a}-#{bag.b}"
end

def o_array_default_per_instance # => 1-0
  first = MxBag.new
  first.items.push("x")
  "#{first.items.length}-#{MxBag.new.items.length}"
end

def o_default_reads_field_above # => anon:0
  MxDefaults.new.label
end

def o_constructor_default_param # => 5-1
  counter = MxCounter.new(5)
  "#{counter.count}-#{counter.step}"
end

def o_constructor_named_param # => 0-3
  counter = MxCounter.new(step: 3)
  "#{counter.count}-#{counter.step}"
end

def o_static_factory # => (0, 0)
  MxPoint.origin
end

def o_undeclared_field_is_nil # => true
  MxNode.new(1).next_node.nil?
end

# --- fields and instance methods --------------------------------------------

def o_field_read # => 4
  MxPoint.new(4, 1).x
end

def o_field_write_outside # => (10, 2)
  point = MxPoint.new(1, 2)
  point.x = 10
  point
end

def o_field_compound_write_outside # => 6
  point = MxPoint.new(1, 2)
  point.x += 5
  point.x
end

def o_method_reads_fields # => 7
  MxPoint.new(3, 4).sum
end

def o_at_method_call # => 4
  MxCounter.new(2).doubled
end

def o_mutation_visible_outside # => 3
  counter = MxCounter.new
  counter.bump
  counter.bump
  counter.bump
  counter.count
end

def o_mutation_through_alias # => 2
  counter = MxCounter.new
  same = counter
  same.bump
  same.bump
  counter.count
end

def o_instances_isolated # => 2-0
  first = MxCounter.new
  second = MxCounter.new
  first.bump
  first.bump
  "#{first.count}-#{second.count}"
end

def o_method_chaining # => 12
  MxCounter.new.bump.bump.bump_by(10).value
end

def o_chaining_returns_same_object # => true
  counter = MxCounter.new
  counter.bump.bump == counter
end

def o_field_by_name_read # => 3
  MxPoint.new(3, 9)["x"]
end

def o_field_by_name_write # => (1, 8)
  point = MxPoint.new(1, 2)
  point["y"] = 8
  point
end

def o_linked_nodes # => 6
  chain = MxNode.new(1, MxNode.new(2, MxNode.new(3)))
  total = 0
  node = chain
  while !node.nil?
    total += node.value
    node = node.next_node
  end
  total
end

# --- to_s, inspect and equality ---------------------------------------------

def o_to_s_interpolation # => at (3, 4)
  "at #{MxPoint.new(3, 4)}"
end

def o_to_s_explicit # => (3, 4)!
  MxPoint.new(3, 4).to_s + "!"
end

def o_to_s_str # => (1, 1)
  str(MxPoint.new(1, 1))
end

def o_to_s_join # => (1, 2) | (3, 4)
  [MxPoint.new(1, 2), MxPoint.new(3, 4)].join(" | ")
end

def o_to_s_string_plus # => p=(0, 0)
  "p=" + MxPoint.origin
end

def o_equality_identity # => true
  point = MxPoint.new(1, 2)
  point == point
end

def o_equality_distinct_instances # => false
  MxPoint.new(1, 2) == MxPoint.new(1, 2)
end

def o_inequality_distinct_instances # => true
  MxPoint.new(1, 2) != MxPoint.new(1, 2)
end

def o_value_object_equality # => true
  MxMoney.new(500) == MxMoney.new(500, "EUR")
end

def o_value_object_with # => 700-500
  money = MxMoney.new(500)
  more = money.plus(MxMoney.new(200))
  "#{more.cents}-#{money.cents}"
end

def o_value_object_immutable # => refused
  money = MxMoney.new(500)
  try
    money.cents = 1
    "changed"
  catch e
    "refused"
  end
end

def o_value_object_includes # => true
  [MxMoney.new(1)].includes?(MxMoney.new(1))
end

# --- inheritance -----------------------------------------------------------

def o_inherited_method # => Rex says woof
  MxDog.new("Rex").describe
end

def o_inherited_field_default # => 4
  MxDog.new("Rex").legs
end

def o_subclass_field_default_wins # => 2
  MxBird.new("Tweety").legs
end

def o_super_constructor # => Rex/mutt
  dog = MxDog.new("Rex")
  "#{dog.name}/#{dog.breed}"
end

def o_super_constructor_two_levels # => Bit/pup
  puppy = MxPuppy.new("Bit")
  "#{puppy.name}/#{puppy.breed}"
end

def o_override # => yip
  MxPuppy.new("Bit").speak
end

def o_override_seen_from_parent_method # => Bit says yip
  MxPuppy.new("Bit").describe
end

def o_three_level_inherited # => animal
  MxPuppy.new("Bit").kind
end

def o_super_method_chain # => animal>dog>puppy
  MxPuppy.new("Bit").lineage
end

def o_super_method_parent # => WOOF
  MxPuppy.new("Bit").loud_parent
end

def o_polymorphism_map # => ...,woof,yip
  [MxAnimal.new("a"), MxDog.new("b"), MxPuppy.new("c")].map { |a| a.speak }.join(",")
end

def o_class_name # => MxPuppy
  MxPuppy.new("Bit").class
end

def o_class_compares_to_class # => true
  MxPuppy.new("Bit").class == MxPuppy
end

def o_is_a_ancestor # => true
  MxPuppy.new("Bit").is_a?("MxAnimal")
end

def o_is_a_unrelated # => false
  MxPuppy.new("Bit").is_a?("MxPoint")
end

def o_is_a_parent_not_child # => false
  MxAnimal.new("a").is_a?("MxDog")
end

def o_class_value_interpolated # => <class MxPoint>
  MxPoint
end

# --- static members ----------------------------------------------------------

def o_static_field_read # => 8080
  MxConfig.PORT
end

def o_static_block_ran # => true booted
  "#{MxConfig.ready} #{MxConfig.log.join(",")}"
end

def o_static_counter # => 3
  MxCounter.reset
  counter = MxCounter.new
  counter.bump.bump
  MxCounter.new.bump
  MxCounter.total
end

def o_static_counter_in_constructor # => 2
  MxCounter.reset
  MxCounter.new
  MxCounter.new(4)
  MxCounter.made
end

def o_static_field_write_outside # => 9
  MxCounter.reset
  MxCounter.total = 9
  result = MxCounter.total
  MxCounter.reset
  result
end

def o_static_this_field # => port 8080
  MxConfig.port_label
end

def o_static_this_in_block # => 8080-1,8080-2
  MxConfig.labels.join(",")
end

def o_static_this_new # => MxCircle circle
  shape = MxCircle.build
  "#{shape.class} #{shape.kind}"
end

def o_static_this_new_in_block # => circle,circle
  MxCircle.build_many(2).map { |s| s.kind }.join(",")
end

def o_static_inherited_on_parent # => base
  MxShapeBase.build.kind
end

def o_def_self_method # => self-dot
  MxConfig.ruby_style
end

def o_class_self_block_method # => grouped
  MxConfig.grouped
end

# --- constants -------------------------------------------------------------

def o_const_dot # => 3
  MxConfig.LIMIT
end

def o_const_colons # => 3
  MxConfig::LIMIT
end

def o_const_bare_in_method # => true
  MxConfig.new.over?(4)
end

def o_const_at_field # => 3
  MxConfig.new.limit_field
end

def o_uppercase_constant_in_static # => 2
  MxConfig.kinds_count
end

def o_const_in_static_block # => [3, 6]
  MxConfig.limit_times([1, 2])
end

def o_const_reassign_refused # => refused
  try
    MxConfig.LIMIT = 4
    "changed"
  catch e
    "refused"
  end
end

# --- private and protected -------------------------------------------------

def o_private_from_inside # => 43
  MxVault.new.reveal
end

def o_private_bare_from_inside # => 44
  MxVault.new.reveal_bare
end

def o_private_from_outside_raises # => private method '_code' called for an instance of MxVault
  peek = fn(vault) { vault._code }
  try
    peek(MxVault.new)
  catch e
    e.to_s.split(" at ")[0]
  end
end

def o_protected_other_instance # => true
  MxAccount.new(10).richer_than?(MxAccount.new(5))
end

def o_protected_from_outside_raises # => true
  peek = fn(account) { account.balance }
  try
    peek(MxAccount.new(10))
    false
  catch e
    e.to_s.includes?("protected method 'balance'")
  end
end

# --- modules ---------------------------------------------------------------

def o_include_method # => hi Ada
  MxPerson.new("Ada").greet
end

def o_include_method_calls_at_method # => HI ADA
  MxPerson.new("Ada").shout
end

def o_class_method_wins_over_module # => person
  MxPerson.new("Ada").origin
end

def o_two_modules_first_wins # => hi Bo
  MxGentleman.new("Bo").greet
end

def o_two_modules_both_present # => *bows* greetable
  gent = MxGentleman.new("Bo")
  "#{gent.bow} #{gent.origin}"
end

def o_module_function_direct # => 8
  MxMath.double(4)
end

def o_module_function_sibling # => 12
  MxMath.quadruple(3)
end

def o_module_not_instantiable # => refused
  try
    MxMath.new
    "built"
  catch e
    "refused"
  end
end

def o_respond_to_included # => true
  MxPerson.new("Ada").respond_to?("greet")
end

# --- interfaces, abstract classes and enums ---------------------------------

def o_interface_method # => square 2
  MxSquare.new.draw
end

def o_interface_is_a # => true
  MxSquare.new.is_a?("MxDrawable")
end

def o_interface_implements # => true
  MxSquare.implements?("MxDrawable")
end

def o_interface_not_implemented # => false
  MxCircle.implements?("MxDrawable")
end

def o_abstract_template_method # => area 6
  MxRect.new(2, 3).describe
end

def o_abstract_not_instantiable # => refused
  try
    MxFigure.new
    "built"
  catch e
    "refused"
  end
end

def o_abstract_is_a # => true
  MxRect.new(1, 1).is_a?("MxFigure")
end

def o_enum_equality # => true false
  "#{MxColor.Red == MxColor.Red} #{MxColor.Red == MxColor.Blue}"
end

def o_enum_variant_name # => Green
  MxColor.Green.variant()
end

def o_enum_payload_equality # => true
  MxStatus.Pending("x") == MxStatus.Pending(reason: "x")
end

def o_enum_method # => waiting: kyc
  MxStatus.Pending(reason: "kyc").label()
end

def o_enum_method_unit # => live
  MxStatus.Active.label()
end

def o_enum_match # => g
  match MxColor.Green {
    MxColor.Red => "r",
    MxColor.Green => "g",
    _ => "other"
  }
end

# --- blocks, lambdas and closures over fields --------------------------------

def o_method_takes_lambda # => [2, 4, 6]
  MxList.new([1, 2, 3]).transform(fn(x) { x * 2 })
end

def o_method_calls_lambda_each # => 3:6
  sum = 0
  count = MxList.new([1, 2, 3]).each_item(fn(x) { sum += x })
  "#{count}:#{sum}"
end

def o_returned_lambda_closes_over_local # => 13
  add = MxList.new([1, 2, 3]).adder
  add(10)
end

def o_returned_lambda_closes_over_field # => 15
  scale = MxList.new([1, 2, 3, 4, 5]).scaled
  scale(3)
end

def o_returned_lambda_sees_later_mutation # => 8
  bag = MxList.new([1, 2])
  scale = bag.scaled
  bag.push(3).push(4)
  scale(2)
end

def o_next_in_method_block # => 4
  MxList.new([1, 2, 3]).total_skipping(2)
end

def o_return_in_method_block # => true
  MxList.new([1, 5, 9]).first_over(4).nil?
end

def o_return_in_method_for # => 5
  MxList.new([1, 5, 9]).first_over_for(4)
end

def o_break_in_method_block # => [1, 2]
  MxList.new([1, 2, 9, 3]).until_big(5)
end

def o_filter_on_field # => [1, 3]
  MxList.new([1, -2, 3]).positives
end

def o_block_reads_object_field # => [11, 12]
  point = MxPoint.new(10, 0)
  [1, 2].map { |i| point.x + i }
end

def o_block_mutates_object # => 3
  counter = MxCounter.new
  [1, 2, 3].each { |i| counter.bump }
  counter.count
end

def o_lambda_mutates_object # => 2
  counter = MxCounter.new
  bump = fn() { counter.bump }
  bump()
  bump()
  counter.count
end

# --- collections of objects ------------------------------------------------

def o_map_field # => [1, 3]
  [MxPoint.new(1, 2), MxPoint.new(3, 4)].map { |pt| pt.x }
end

def o_filter_by_method # => 1
  [MxPoint.new(1, 2), MxPoint.new(3, 4)].filter { |pt| pt.sum > 5 }.length
end

def o_sort_by_field # => (1, 0) (2, 0) (3, 0)
  [MxPoint.new(3, 0), MxPoint.new(1, 0), MxPoint.new(2, 0)].sort_by { |pt| pt.x }.join(" ")
end

def o_find_object # => (2, 2)
  [MxPoint.new(1, 1), MxPoint.new(2, 2)].find { |pt| pt.x == 2 }
end

def o_any_object # => true
  [MxPoint.new(1, 1), MxPoint.new(2, 2)].any? { |pt| pt.sum == 4 }
end

def o_reduce_objects # => 10
  [MxPoint.new(1, 2), MxPoint.new(3, 4)].reduce(fn(acc, pt) { acc + pt.sum }, 0)
end

def o_for_over_objects # => 3,7
  sums = []
  for pt in [MxPoint.new(1, 2), MxPoint.new(3, 4)]
    sums.push(pt.sum)
  end
  sums.join(",")
end

def o_object_in_hash # => (1, 2)
  places = {"home": MxPoint.new(1, 2)}
  places["home"]
end

def o_object_in_hash_mutated # => 2
  counters = {"a": MxCounter.new}
  counters["a"].bump
  counters["a"].bump
  counters["a"].count
end

def o_hash_of_objects_values # => [3, 7]
  places = {"a": MxPoint.new(1, 2), "b": MxPoint.new(3, 4)}
  places.values.map { |pt| pt.sum }
end

# --- arguments ---------------------------------------------------------------

def o_named_args_one # => localhost:8080
  MxOpts.new.configure(port: 8080)
end

def o_named_args_any_order # => h:1
  MxOpts.new.configure(port: 1, host: "h")
end

def o_default_args_all # => localhost:80
  MxOpts.new.configure()
end

def o_default_positional # => hello ann
  MxOpts.new.greet("ann")
end

def o_default_positional_given # => hey ann
  MxOpts.new.greet("ann", "hey")
end

# --- nil-safety and reflection -----------------------------------------------

def o_safe_nav_on_nil # => true
  missing = nil
  missing&.sum.nil?
end

def o_safe_nav_on_object # => 3
  point = MxPoint.new(1, 2)
  point&.sum
end

def o_safe_nav_chain_field # => true
  MxNode.new(1).next_node&.value.nil?
end

def o_respond_to_method # => true
  MxPoint.new(1, 2).respond_to?("sum")
end

def o_respond_to_missing # => false
  MxPoint.new(1, 2).respond_to?("nope")
end

def o_instance_variables # => 2
  MxPoint.new(1, 2).instance_variables.length
end

def o_instance_variable_get # => 2
  MxPoint.new(1, 2).instance_variable_get("@y")
end

def o_send # => 3
  MxPoint.new(1, 2).send("sum")
end

def o_method_missing # => anything/2
  poke = fn(ghost) { ghost.anything(1, 2) }
  poke(MxGhost.new)
end

def o_nil_check_on_object # => false
  MxPoint.origin.nil?
end

# --- errors ----------------------------------------------------------------

def o_method_error_caught # => plain failure
  try
    MxAccount.new(1).fail_plain
  catch e
    e
  end
end

def o_custom_error_typed_catch # => MxError: bad
  try
    throw MxError.new("bad")
  catch MxError e
    e.to_s
  end
end

def o_custom_error_parent_catch # => bad
  try
    throw MxError.new("bad")
  catch Error e
    e.message
  end
end

def o_domain_error_from_method # => short by 5 / 5
  try
    MxAccount.new(10).withdraw(15)
  catch DomainError e
    "#{e.message} / #{e.details["short"]}"
  end
end

def o_typed_catch_order # => funds
  try
    MxAccount.new(0).withdraw(1)
  catch MxError e
    "mx"
  catch MxFundsError e
    "funds"
  catch e
    "other"
  end
end

def o_error_with_fields # => 404 code 404
  try
    throw MxCodeError.new(404)
  catch MxCodeError e
    "#{e.code} #{e.message}"
  end
end

def o_error_is_a # => true
  MxCodeError.new(1).is_a?("Error")
end

def o_method_no_error_value # => 7
  MxAccount.new(10).withdraw(3)
end

def o_missing_method_caught # => true
  poke = fn(point) { point.nope }
  try
    poke(MxPoint.new(1, 2))
    false
  catch e
    e.to_s.includes?("nope")
  end
end

def o_rescue_on_method # => fallback
  MxAccount.new(1).fail_plain rescue "fallback"
end

def o_new_keyword_builds_an_instance # => Tom says ...
  cat = new MxCat("Tom")
  cat.describe
end

def o_extends_and_a_void_method # => animal:[null]:
  cat = MxCat.new("Tom")
  "#{cat.kind}:[#{cat.purr}]:"
end

def o_top_level_constant # => 4
  MX_LIMIT + 1
end

def o_static_from_the_class_constants # => a3 b3 6
  "#{MxConfig.marks.join(" ")} #{MxConfig.widest}"
end

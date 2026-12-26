# The same values must survive compilation as methods, helpers and lambdas.
def contract_array_alias # => [1, 2, 3]
  let values: Array<Int> = [1]
  first = values
  second = first
  second.push(2)
  first.push(3)
  values
end

def contract_hash_alias # => 7
  let counts: Hash<String, Int> = {"a": 1}
  other = counts
  other["b"] = 6
  counts["a"] + counts["b"]
end

def contract_dynamic_literal # => ok
  values = [1]
  values.push("ok")
  values[1]
end

def contract_named_defaults # => loop:42
  let ports: Hash<String, Int> = {"local": 42}
  MxOpts.new.configure(port: ports["local"], host: "loop")
end

def contract_optional_return # => fallback
  let input: String? = nil
  return "fallback" if input.nil?
  input.upcase
end

def contract_loop_capture # => [1, 3]
  callbacks = []
  for i in 1...4
    next if i == 2
    callbacks.push(fn() { i })
  end
  callbacks.map { |callback| callback() }
end

def contract_finally_locals # => [a, b, 7]
  events = []
  work = fn() {
    try
      return 7
    finally
      for id in ["a", "b"]
        events.push(id)
      end
    end
  }
  events.push(work())
  events
end

def contract_cleanup_scope # => [1, 2]
  seen = []
  for code in [1, 2]
    try
      for code in [3, 4]
        return 42
      end
    finally
      seen.push(code)
      next
    end
  end
  seen
end

def contract_push_result # => [[1, 2, 3, 4], [1, 2, 3, 4], [1, 2, 3, 4]]
  let xs: Array<Int> = [1]
  add = xs.push
  direct = xs.push(2)
  safe = xs&.push(3)
  bound = add(4)
  [direct, safe, bound]
end

def contract_captured_indices # => [[one, 0], [two, 1], [three, 2]]
  calls = []
  for value, idx in ["one", "two", "three"]
    calls.push(fn() { [value, idx] })
  end
  calls.map { |f| f() }
end

def contract_constrained_field # => 12/done/2
  patch = MxPatch.new(month: 12, state: "done", tags: ["a", "bcd"])
  "#{patch.month}/#{patch.state}/#{patch.tags.length}"
end

def contract_constraint_refused # => MxPatch: MxPatch.month must be between 1 and 12
  try
    MxPatch.new(month: 13)
  catch DomainError e
    e.message
  end
end

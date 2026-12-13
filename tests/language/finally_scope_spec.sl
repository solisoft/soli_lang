def _leave_nested_loop(events, action)
  defer events.push("done")
  for outer in [1, 2]
    try
      for inner in [3, 4]
        for leaf in [5, 6]
          events.push([
            outer,
            inner,
            leaf
          ])
          return 42
        end
      end
    finally
      events.push(outer)
      break if action == "break"
      next if action == "next"
    end
  end
  99
end

def _capture_cleanup(callbacks, path)
  let code = "outer"
  try
    for code in ["inner"]
      callbacks.push(fn() { code })
      return 1 if path == "return"

      throw "caught" if path == "catch"
    end
  catch code
    callbacks.push(fn() { code })
    return 2
  finally
    callbacks.push(fn() { code })
  end
  3
end

def _nested_cleanup(events)
  for n in [1, 2]
    try
      for j in [3, 4]
        try
          for k in [5, 6]
            return k
          end
        finally
          events.push(j)
          next if j == 3
        end
      end
    finally
      events.push(n)
      next if n == 1
    end
  end
  0
end

describe("lexical scope of finally") do
  test("break replaces a pending return and exits the enclosing loop") do
    events = []
    assert_eq(_leave_nested_loop(events, "break"), 99)
    assert_eq(events, [
      [1, 3, 5],
      1,
      "done"
    ])
  end

  test("next resumes the enclosing iterator without entries from abandoned loops") do
    events = []
    assert_eq(_leave_nested_loop(events, "next"), 99)
    assert_eq(events, [
      [1, 3, 5],
      1,
      [2, 3, 5],
      2,
      "done"
    ])
  end

  test("falling through preserves the original return and runs defer once") do
    events = []
    assert_eq(_leave_nested_loop(events, "return"), 42)
    assert_eq(events, [
      [1, 3, 5],
      1,
      "done"
    ])
  end

  test("each cleanup can resume its own enclosing iterator") do
    events = []
    assert_eq(_nested_cleanup(events), 5)
    assert_eq(events, [
      3,
      4,
      1,
      3,
      4,
      2
    ])
  end

  test("closures preserve distinct loop, catch and cleanup bindings") do
    callbacks = []
    assert_eq(_capture_cleanup(callbacks, "return"), 1)
    assert_eq(callbacks.map(&{ |f|
      f()
    }), ["inner", "outer"])
    callbacks = []
    assert_eq(_capture_cleanup(callbacks, "catch"), 2)
    assert_eq(callbacks.map(&{ |f|
      f()
    }), ["inner", "caught", "outer"])
    callbacks = []
    assert_eq(_capture_cleanup(callbacks, "normal"), 3)
    assert_eq(callbacks.map(&{ |f|
      f()
    }), ["inner", "outer"])
  end
end

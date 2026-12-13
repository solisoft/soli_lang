def _defer_indices(seen)
  for ch, i in "aé😀"
    defer seen.push([ch, i])
  end
end

describe("Indexed for loops") do
  test("closures keep both bindings across next and break") do
    calls = []
    for value, i in ["a", "b", "c", "d"]
      calls.push(fn() { [value, i] })
      next if i < 2
      break
    end
    assert_eq(calls.map(&{ |f|
      f()
    }), [["a", 0], ["b", 1], ["c", 2]])
  end

  test("assigning the visible range index leaves the counter alone") do
    seen = []
    for value, i in 10 .. 12
      seen.push(i)
      i = 20
      assert_eq(i, 20)
    end
    assert_eq(seen, [0, 1, 2])
  end

  test("the iterable resolves before its index shadows a local") do
    source = ["a", "b"]
    seen = []
    for value, source in source
      seen.push([value, source])
    end
    assert_eq(seen, [["a", 0], ["b", 1]])
    assert_eq(source, ["a", "b"])
  end

  test("deferred actions keep their own character and index") do
    seen = []
    _defer_indices(seen)
    assert_eq(seen, [["😀", 2], ["é", 1], ["a", 0]])
  end
end

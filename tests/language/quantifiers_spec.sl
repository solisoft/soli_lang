# `any?`, `all?`, `none?` and `one?` without a block (Ruby's): a bare read gave
# the method itself, always true in a condition.
def quantified(xs)
  [xs.any?, xs.all?, xs.none?, xs.one?]
end

def told(xs)
  if xs.any?
    return "some"
  end

  "none"
end

describe("any?, all?, none? and one?") do
  test("without a block count what is neither nil nor false") do
    assert_eq(quantified([]), [false, true, true, false])
    assert_eq(quantified([0]), [true, true, false, true])
    assert_eq(quantified([nil, false]), [false, false, true, false])
    assert_eq(quantified([nil, "a"]), [true, false, false, true])
    assert_eq(quantified(["", []]), [true, true, false, false])
  end

  test("are read with or without parentheses") do
    assert_eq([1].any?(), true)
    assert_eq([].any?(), false)
    assert_eq([1].all?(), true)
    assert_eq([].none?(), true)
    assert_eq([1].one?(), true)
    assert_eq(told([]), "none")
    assert_eq(told([1]), "some")
    assert_eq([].any? ? "some" : "none", "none")
    assert_eq(![].any?, true)
    assert_eq([[], [1]].map(&:any?), [false, true])
  end

  test("take a block") do
    assert_eq([1, 2].any? { |x| x > 1 }, true)
    assert_eq([1, 2].all? { |x| x > 1 }, false)
    assert_eq([1, 2].none? { |x| x > 2 }, true)
    assert_eq([1, 2].one? { |x| x > 1 }, true)
    xs = [1, 2, 3]
    assert_eq(xs.any?(fn(x) { x > 2 }), true)
  end

  test("a hash has entries or has none") do
    assert_eq({}.any?, false)
    assert_eq({}.all?, true)
    assert_eq({ "a": nil }.any?, true)
    assert_eq({ "a": nil }.any?(), true)
    assert_eq({ "a": 1 }.any? { |k, v| v > 1 }, false)
  end

  test("refuse what is not a function") do
    assert_raises(fn() { [1].any?(3) })
    assert_raises(fn() { { "a": 1 }.any?(3) })
  end
end

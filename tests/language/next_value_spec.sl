# `next` with a value, and `next`, `break` or `return` standing where a value
# is read.
#
# The forms are the point of these tests: soli fmt folds some of them. Blocks
# in loops, in describe and test, pass the linter's depth limit by design, and
# the last test names a variable `next` on purpose.
# soli-lint-disable smell/deep-nesting, smell/shadowed-builtin

def share_of(amount, sources)
  sources.map do |source|
    next 0 if amount < source

    amount / source
  end
end

def early_in_a_method(n)
  next "small" if n < 10

  "big"
end

def cleaned(log)
  [1, 2, 3].map do |n|
    try
      next n * 100 if n == 2
      n
    finally
      log.push(n)
    end
  end
end

describe("next with a value") do
  test("gives it for that element") do
    assert_eq(share_of(10, [2, 20, 5]), [5, 0, 2])
    assert_eq([1, 2, 3].map { |i| next [i, i] if i == 2; i }, [1, [2, 2], 3])
    assert_eq([3, 1, 2].map { |i| next -1 if i > 2; i }, [-1, 1, 2])
    assert_eq([1, 2].map { |i| next(i * 10) }, [10, 20])
    assert_eq([1, 2].map { |i| next !true if i == 1; i }, [false, 2])
  end

  test("answers a filter and a sort") do
    assert_eq([1, 2, 3, 4].filter { |i| next true if i == 1; i > 3 }, [1, 4])
    descending = [3, 1, 2].sort do |a, b|
      next 1 if a < b
      -1
    end
    assert_eq(descending, [3, 2, 1])
  end

  test("is evaluated and dropped in a loop") do
    seen = []
    kept = []
    for i in 1..3
      next seen.push(i) if i == 2

      kept.push(i)
    end
    assert_eq([seen, kept], [[2], [1, 3]])
  end

  test("leaves a function with it, as return does") do
    assert_eq([early_in_a_method(3), early_in_a_method(30)], ["small", "big"])
  end

  test("runs the finally it goes past") do
    log = []
    assert_eq(cleaned(log), [1, 200, 3])
    assert_eq(log, [1, 2, 3])
  end
end

describe("next and break where a value is read") do
  test("as an arm of a match, with a comma after it") do
    label = fn(i) { match i { 1 => next "one", 2 => next, n => "#{n}!" } }
    assert_eq([1, 2, 3].map { |i| label(i) }, ["one", nil, "3!"])
    kept = []
    for i in [1, 2, 3]
      double = match i { 2 => next, n => n * 2 }
      kept.push(double)
    end
    assert_eq(kept, [2, 6])
  end

  test("in a ternary and after ||, && and ??") do
    kept = []
    for i in [1, nil, false, 4]
      first = i ?? next
      second = first || next
      kept.push(second > 3 ? next : second)
    end
    assert_eq(kept, [1])
    assert_eq([1, 2].map { |i| i == 1 && next "hit" }, ["hit", false])
  end

  test("in the middle of an operation, a call or an array") do
    kept = []
    for i in [1, nil, 3]
      kept.push([100 + (i || next), "x"])
    end
    assert_eq(kept, [[101, "x"], [103, "x"]])
  end

  test("leaves a loop from a try, an if or a case used as a value") do
    kept = []
    for i in 1..5
      a = try
        next if i == 1
        i
      catch e
        0
      end
      b = if i == 2
        next
      else
        a * 10
      end
      c = case i
      when 4 then break
      else b + 1
      end
      kept.push(c)
    end
    assert_eq(kept, [31])
  end

  test("leaves the block, not the loop around it") do
    rounds = []
    for i in 1..2
      rounds.push([1, 2, 3].map { |n| v = try
        next 0 if n == 2
        n * i
      catch e
        nil
      end
      v })
    end
    assert_eq(rounds, [[1, 0, 3], [2, 0, 6]])
  end

  test("leaves an element out of a comprehension, or ends it") do
    assert_eq([match i { 2 => next, n => n * 10 } for i in [1, 2, 3]], [10, 30])
    assert_eq({i => (i == 2 ? next : i * i) for i in [1, 2, 3]}, {1 => 1, 3 => 9})
    outer = [[j for j in [1, 2]] for i in [1, 2, 3] if i != 2]
    assert_eq(outer, [[1, 2], [1, 2]])
  end
end

def leaves_from_an_if(n)
  size = if n > 1
    return "early"
  else
    n + 1
  end
  "then #{size}"
end

def leaves_from_an_unless(n)
  size = unless n > 1
    return "early"
  end
  "then #{size.inspect}"
end

def leaves_from_a_case(n)
  1 + case n
  when 1 then return "early"
  else n * 10
  end
end

describe("return where a value is read") do
  test("leaves the function from an if, an unless or a case") do
    assert_eq([leaves_from_an_if(3), leaves_from_an_if(1)], ["early", "then 2"])
    assert_eq([leaves_from_an_unless(1), leaves_from_an_unless(3)], ["early", "then null"])
    assert_eq([leaves_from_a_case(1), leaves_from_a_case(2)], ["early", 21])
  end
end

describe("A name next of the program's own") do
  test("is a variable, whatever follows it") do
    next = [5, 6]
    assert_eq(next[0] + next[1], 11)
    next = 4
    assert_eq([next - 1, next-1, next], [3, 3, 4])
  end
end

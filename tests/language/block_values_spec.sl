# `{ let a = 1 … a + 5 }` used as a value is worth its last statement.

def branch_of(n)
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
end

def leaves_early(n)
  doubled = {
    let t = n
    return "early" if t > 5
    t * 2
  }
  "then #{doubled}"
end

def leaves_an_operation(n)
  1 + { let t = n; return 100 if t > 5; t * 2 }
end

def match_then_comprehension(x)
  [match x { [a, b] => a, w if w > 3 => w }, [y * 2 for y in [1, 2]], match 6 { q => q }]
end

describe("A block used as a value") do
  test("is worth its last statement, not its first") do
    sum = {
      let a = 1
      let b = 2
      a + b
    }
    assert_eq(sum, 3)
  end

  test("as the body of a match arm") do
    assert_eq(branch_of(1), 30)
    assert_eq(branch_of(2), "big")
    assert_eq(branch_of(9), 9)
  end

  test("in the middle of an operation, a call or an array") do
    assert_eq(1 + { let q = 1; q + 2 }, 4)
    assert_eq([1, { let q = 2; q + 3 }, 3], [1, 5, 3])
    assert_eq("ab".rpad({ let width = 3; width + 1 }, "."), "ab..")
  end

  test("gives a lambda that keeps what it captured") do
    add = { let k = 5; fn(n) { n + k } }
    assert_eq(add(2), 7)
    squares = [1, 2, 3].map { |n| { let k = n * n; fn() { k } } }
    assert_eq(squares.map { |square| square() }, [1, 4, 9])
  end

  test("a return inside leaves the function") do
    assert_eq(leaves_early(9), "early")
    assert_eq(leaves_early(2), "then 4")
    assert_eq(leaves_an_operation(9), 100)
    assert_eq(leaves_an_operation(2), 5)
  end

  test("a next inside goes on with the loop") do
    seen = []
    for i in 1..4
      tens = { let d = i; next if d == 2; d * 10 }
      seen.push(tens)
    end
    assert_eq(seen, [10, 30, 40])
  end

  test("writes the variables around it") do
    total = 0
    result = { let step = 4; total = total + step; total }
    assert_eq([result, total], [4, 4])
  end

  test("is nil when its last statement gives nothing") do
    assert_null({ let s = 1; 5 if s == 2 })
  end
end

describe("A comprehension after a match in the same expression") do
  test("does not write over the value the match gave") do
    assert_eq(match_then_comprehension(5), [5, [2, 4], 6])
  end
end

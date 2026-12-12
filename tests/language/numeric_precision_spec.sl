describe("Numeric precision") do
  test("between? compares decimal receivers and bounds without rounding") do
    assert_eq(9007199254740993.00D.between?(0, 9007199254740992), false)
    assert_eq(9007199254740992.between?(9007199254740993.00D, 9007199254740994), false)
  end

  test("round preserves tiny values and never wraps the requested precision") do
    tiny = 0.000000000000000000000000000001
    assert(tiny > 0)
    assert(tiny.round(32) == tiny)
    assert_eq(1.25.round(4294967296), 1.25)
    assert_eq(1.25.round(-4294967296), 0.0)
  end

  test("sum_by keeps decimals and skips missing or non-numeric fields") do
    rows = [{"n": 1.25D}, {"n": 2.75D}, {"n": 1}, {}, {"n": "other"}]
    assert_eq(rows.sum_by("n"), 5.00D)
    assert_eq(type(rows.sum_by("n")), "decimal")
    assert_eq([{"n": 1.25D}, {"n": 0.5}].sum_by("n"), 1.75)
  end

  test("sum and sum_by raise on integer overflow") do
    largest = 9223372036854775807
    assert_raises("integer overflow") do
      [largest, 1].sum
    end
    assert_raises("integer overflow") do
      [{"n": largest}, {"n": 1}].sum_by("n")
    end
  end

  test("orders decimals and integers exactly above 2 to the power 53") do
    high = 9007199254740993.00D
    low = 9007199254740992
    assert(high > low)
    assert(low < high)
    assert_eq([high, low].sort, [low, high])
    assert_eq([low, high].max, high)
    assert_eq([high, low].min, low)
  end

  test("formats and allocates amounts beyond 64-bit minor units") do
    amount = Money.new(200000000000000000, "EUR")
    assert_eq(Money.format(amount), "200,000,000,000,000,000.00 €")
    shares = Money.allocate(amount, [1, 1])
    assert_eq(Money.compare(Money.add(shares[0], shares[1]), amount), 0)
  end

  test("allocates negative cents and large ratios exactly") do
    shares = Money.allocate(Money.new(-1, "EUR"), [
      1,
      2,
      0
    ])
    assert_eq(shares.map(&{ |m|
      Money.format(m)
    }), ["-0.33 €", "-0.67 €", "0.00 €"])
    largest = 9223372036854775807
    halves = Money.allocate(Money.new(1, "EUR"), [largest, largest])
    assert_eq(Money.format(halves[0]), "0.50 €")
  end
end

describe("Mixed numeric operations") do
  test("avg and avg_by include Decimal values") do
    assert_eq([1.25D, 2.75D].avg, 2.0)
    rows = [{"n": 1.25D}, {"n": 2.75D}, {"n": 5}, {}, {"n": "other"}]
    assert_eq(rows.avg_by("n"), 3.0)
    assert_eq(type(rows.avg_by("n")), "float")
  end

  test("promotes a running sum as soon as a Decimal appears") do
    largest = 9223372036854775807
    expected = 1.00D + largest + 1
    assert_eq([1.00D, largest, 1].sum, expected)
    rows = [{"n": largest}, {"n": 1.00D}, {"n": 1}]
    assert_eq(rows.sum_by("n"), expected)
  end

  test("fractional keys stay distinct through grouping and lookup") do
    rows = [{"n": 1.1}, {"n": 2.2}, {"n": 1.1}]
    assert_eq(rows.group_by("n")[1.1].len, 2)
    assert_eq(rows.count_by("n")[2.2], 1)
    assert_eq(rows.index_by("n").keys, [1.1, 2.2])
    assert_eq(rows.uniq_by("n").len, 2)
    inverted = {"a": 1.5}.map { |k, v| [v, k] }
    assert_eq(inverted[1.5], "a")
    counts = [1.1, 2.2, 1.1].tally()
    assert_eq(counts.fetch(1.1), 2)
    assert_eq(counts.delete(2.2), 1)
    assert_eq([1, 1.0, 0, -0.0].tally().keys, [1, 0])
  end

  test("mixed equality and ordering preserve all integer bits") do
    high = 9007199254740993
    low = 9007199254740992.0
    assert(high != low)
    assert(low < high)
    assert(high > low)
    assert_eq([high, low].min, low)
    assert_eq([low, high].max, high)
    assert_eq([high, low].sort, [low, high])
    assert(9223372036854775807 < 9223372036854776000.0)
    assert(-1 > -1.5)
    assert(1 < 1.5)
  end

  test("Money overflow raises a catchable error") do
    top = Money.new("79228162514264337593543950335", "EUR")
    one = Money.new(1, "EUR")
    assert_raises("decimal overflow") do
      Money.add(top, one)
    end
    assert_raises("decimal overflow") do
      Money.sub(top, Money.new(-1, "EUR"))
    end
    assert_raises("decimal overflow") do
      Money.mul(top, 2)
    end
  end
end

describe("Numeric ordering and means") do
  test("Decimal and Float ordering agrees with exact integer ordering") do
    high = 9007199254740993
    amount = 9007199254740993.00D
    low = 9007199254740992.0
    assert(amount > low)
    assert(low < amount)
    assert(-amount < -low)
    assert_eq([high, amount, low].sort, [
      low,
      high,
      amount
    ])
    assert_eq([amount, low].min, low)
    assert_eq([low, amount].max, amount)
    assert(0.1D < 0.1)
    assert(0.00D >= -0.0)
    assert(0.00D <= -0.0)
  end

  test("avg and avg_by cancel large exact values before rounding") do
    a = 9007199254740993.00D
    b = -9007199254740992.00D
    assert_eq([a, b].avg, 0.5)
    assert_eq([{"n": a}, {"n": b}].avg_by("n"), 0.5)
    assert_eq([9007199254740993, b].avg, 0.5)
    assert_eq([1.23D, 4.567D, -1.23D, -4.567D].avg, 0.0)
  end

  test("between? preserves integer precision for mixed bounds") do
    high = 9007199254740993
    low = 9007199254740992.0
    assert(!high.between?(0, low))
    assert(!low.between?(high, high))
    assert(high.between?(low, high))
  end

  test("mixed averages only round after cancellation") do
    assert_eq([9007199254740993.00D, -9007199254740992.0].avg, 0.5)
    assert_eq([9007199254740992, -9007199254740992.0, 1].avg, 1.0 / 3)
    huge = "1e308".to_f
    assert_eq([huge, huge].avg, huge)
  end

  test("an unrepresentable DateTime boundary raises") do
    assert_raises("outside the representable range") do
      DateTime.parse("2262-04-11T12:00:00Z").end_of_day
    end
  end
end

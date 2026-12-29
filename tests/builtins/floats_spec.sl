describe("Floats") do
  test("holds as many zeros as asked, and what is written into them") do
    numbers = Floats.new(4)
    numbers[0] = 1.5
    numbers[-1] = 2
    numbers[1] += 0.25
    assert_eq(numbers.to_array, [
      1.5,
      0.25,
      0.0,
      2.0
    ])
    assert_eq(numbers.length, 4)
    assert_eq([numbers[0], numbers[-2]], [1.5, 0.0])
  end

  test("comes from an array, and is compared by its numbers") do
    numbers = Floats.from_array([1, 2.5])
    assert_eq(numbers, Floats.from_array([1.0, 2.5]))
    assert_not(numbers == Floats.from_array([1.0, 2.0]))
    assert_not(numbers == [1.0, 2.5])
    assert(numbers.is_a?("Floats"))
    assert_eq(numbers.class, "Floats")
  end

  test("is one object under several names") do
    numbers = Floats.new(2)
    same = numbers
    same[0] = 7
    copy = Floats.from_array(numbers.to_array)
    copy[0] = 8
    assert_eq(numbers.to_array, [7.0, 0.0])
  end

  test("is an array in text and in JSON") do
    numbers = Floats.from_array([1, 2.5])
    assert_eq("#{numbers}", "#{[1.0, 2.5]}")
    assert_eq(numbers.inspect, [1.0, 2.5].inspect)
    assert_eq({"xs": numbers}.to_json, {"xs": [1.0, 2.5]}.to_json)
    assert_eq([numbers].inspect, [[1.0, 2.5]].inspect)
  end

  test("goes through a loop") do
    total = 0.0
    for x in Floats.from_array([
      1,
      2,
      3.5
    ])
      total += x
    end
    assert_eq(total, 6.5)
    assert_eq(Floats.new(3).fill(2).to_array.sum, 6.0)
  end

  test("refuses what is not a number, and what is outside") do
    numbers = Floats.new(2)
    assert_raises("out of bounds") do
      numbers[2]
    end
    assert_raises("out of bounds") do
      numbers[-3] = 1
    end
    assert_raises("cannot index Floats with string") do
      numbers["length"]
    end
    assert_raises("Floats holds numbers, got null") do
      numbers[0] = nil
    end
    assert_raises("from 0 on") do
      Floats.new(-1)
    end
    assert_raises("there is no memory") do
      Floats.new(1000000000000000)
    end
    assert_raises("item 1 is a null") do
      Floats.from_array([1, nil])
    end
    assert_raises("expects a number") do
      numbers.fill("a")
    end
    assert_eq(numbers.to_array, [0.0, 0.0])
  end
end

# `hash.map`: a hash of the `[key, value]` results, an array of anything else.

describe("Hash#map") do
  test("pairs make a hash") do
    assert_eq({"a": 1, "b": 2}.map { |k, v| [k, v * 2] }, {"a": 2, "b": 4})
    assert_eq({"a": 1}.map { |pair| pair }, {"a": 1})
  end

  test("anything else makes an array, in the order of the entries") do
    assert_eq({"a": 1, "b": 2}.map { |k, v| "#{k}=#{v}" }, ["a=1", "b=2"])
    assert_eq({"a": 1, "b": 2}.map { |k, v| v }, [1, 2])
    assert_eq({"a": 1, "b": 2}.map { |pair| pair[0] }, ["a", "b"])
    assert_eq({"a": 1}.map { |k, v| {"name": k, "value": v} }, [{"name": "a", "value": 1}])
    assert_eq({"a": 1}.map { |k, v| [k] }, [["a"]])
  end

  test("a longer block, a stored lambda and a named function do the same") do
    texts = {"a": 1, "b": 2}.map do |k, v|
      doubled = v * 2
      "#{k}#{doubled}"
    end
    assert_eq(texts, ["a2", "b4"])
    label = fn(k, v) { k.upcase }
    assert_eq({"a": 1, "b": 2}.map(label), ["A", "B"])

    def entry(k, v)
      [v, k]
    end

    assert_eq({"a": 1, "b": 2}.map(entry), {1: "a", 2: "b"})
  end

  test("a pair after another value stays in the array") do
    mixed = {"a": 1, "b": 2}.map { |k, v| v == 1 ? "one" : [k, v] }
    assert_eq(mixed, ["one", ["b", 2]])
  end

  test("next leaves an entry out of the hash, and gives nil in the array") do
    kept = {"a": 1, "b": 2, "c": 3}.map do |k, v|
      next if v == 1

      [k, v]
    end
    assert_eq(kept, {"b": 2, "c": 3})
    names = {"a": 1, "b": 2, "c": 3}.map do |k, v|
      next if v == 1

      k
    end
    assert_eq(names, [nil, "b", "c"])
  end

  test("no result to go by: a hash, unless the block can give no pair") do
    assert_eq({}.map { |k, v| [k, v] }, {})
    assert_eq({"a": 1}.map { |k, v| nil if v == 1 }, {})
    assert_eq({}.map { |k, v| "#{k}=#{v}" }, [])
    assert_eq({}.map { |k, v| "#{k}=#{v}" }.join("&"), "")
  end

  test("a pair whose first part cannot be a key raises") do
    assert_raises("hash key must be hashable") do
      {"a": 1}.map { |k, v| [[k], v] }
    end
  end
end

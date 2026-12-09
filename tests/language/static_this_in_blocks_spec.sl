# `this` in a block written inside a static method or a static block is the
# class, as it is in the method's own body (#1319: the VM raised
# "'this' outside of class").

class Shelf
  static PREFIX = "a"
  static seen = []

  static {
    ["x", "y"].each do |name|
      this.seen.push(name)
    end
  }

  static def pick(keys)
    keys.filter { |key| key.starts_with?(this.PREFIX) }
  end

  static def pick_do(keys)
    keys.filter do |key|
      key.starts_with?(this.PREFIX)
    end
  end

  static def nested(rows)
    rows.map { |row| row.filter { |key| key.starts_with?(this.PREFIX) } }
  end

  static def tag(key)
    "#{this.PREFIX}:#{key}"
  end

  static def tag_all(keys)
    keys.map { |key| this.tag(key) }
  end

  static def stored(keys)
    keep = fn(key) { key.starts_with?(this.PREFIX) }
    keys.filter { |key| keep(key) }
  end
end

describe("this in a block of a static method") do
  test("a brace block reads the class") do
    assert_eq(Shelf.pick([
      "ab",
      "b",
      "ac"
    ]), ["ab", "ac"])
  end

  test("a do block reads the class") do
    assert_eq(Shelf.pick_do([
      "ab",
      "b",
      "ac"
    ]), ["ab", "ac"])
  end

  test("a block in a block reads the class") do
    assert_eq(Shelf.nested([["ab", "b"], ["c", "ad"]]), [["ab"], ["ad"]])
  end

  test("a block calls another static method through this") do
    assert_eq(Shelf.tag_all(["x", "y"]), ["a:x", "a:y"])
  end

  test("a stored lambda reads the class") do
    assert_eq(Shelf.stored(["ab", "b"]), ["ab"])
  end

  test("a block in a static block reads the class") do
    assert_eq(Shelf.seen, ["x", "y"])
  end
end

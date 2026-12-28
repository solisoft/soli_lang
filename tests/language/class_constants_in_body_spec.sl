# A class's own constants, read by their bare name while its body runs, in
# its fields' defaults and in the blocks it makes.

class BodyConsts
  const KINDS = ["D", "I"]
  const LIMIT = 3
  const DOUBLE = LIMIT * 2
  static LIST = KINDS
  static COUNT = KINDS.length + LIMIT
  static MARKED = KINDS.map { |kind| "#{kind}#{LIMIT}" }
  static later = fn(kind) { KINDS.includes?(kind) }
  static from_block: Array = []
  size: Int = LIMIT
  pair: Array = [LIMIT, DOUBLE]

  static {
    this.from_block = [LIMIT, KINDS.length]
  }

  static def from_block_value
    this.from_block
  end
end

module BodyDesk
  class Ticket
    const KINDS = ["a", "b"]
    static LIST = KINDS
    static MARKED = KINDS.map { |kind| "#{kind}#{KINDS.length}" }
    size: Int = KINDS.length
  end

  private class Hidden
    const LEVEL = 7
    static HIGH = LEVEL + 1
  end

  def self.high
    Hidden.HIGH
  end
end

describe("A class's constants in its own body") do
  test("a static field reads them") do
    assert_eq(BodyConsts.LIST, ["D", "I"])
    assert_eq(BodyConsts.COUNT, 5)
    assert_eq(BodyConsts.DOUBLE, 6)
  end

  test("so does a block a static field runs or keeps") do
    assert_eq(BodyConsts.MARKED, ["D3", "I3"])
    includes = BodyConsts.later
    assert_eq([includes("D"), includes("Z")], [true, false])
  end

  test("so do a static block and an instance field's default") do
    assert_eq(BodyConsts.from_block_value, [3, 2])
    assert_eq(BodyConsts.new.size, 3)
    assert_eq(BodyConsts.new.pair, [3, 6])
  end

  test("in a class of a module too, private or not") do
    assert_eq(BodyDesk::Ticket.LIST, ["a", "b"])
    assert_eq(BodyDesk::Ticket.MARKED, ["a2", "b2"])
    assert_eq(BodyDesk::Ticket.new.size, 2)
    assert_eq(BodyDesk.high, 8)
  end
end

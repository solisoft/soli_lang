# `case` / `when` (#1320): the first `when` whose value matches the subject
# runs (a range contains it, a class is its class or an ancestor, any other
# value equals it); without a subject, the first true `when` runs.

class Animal
end

class Dog < Animal
end

def label(status)
  case status
  when "draft", "review" then "pending"
  when "published"
    "live"
  else
    "other"
  end
end

def sign(n)
  case
  when n < 0 then "negative"
  when n == 0 then "zero"
  else "positive"
  end
end

def size(n)
  case n
  when 0 ... 10 then "small"
  when 10 .. 99 then "medium"
  end
end

def kind(value)
  case value
  when Int, Float then "number"
  when String then "text"
  when Animal then "animal"
  when nil then "nothing"
  when [1, 2] then "pair"
  else "?"
  end
end

def early(n)
  case n
  when 1
    return "one"
  end

  "other"
end

def nested(a, b)
  case a
  when 1
    case b
    when 1 then "1/1"
    else "1/?"
    end
  else
    "?"
  end
end

def kept(items)
  seen = []
  for item in items
    case item
    when "skip"
      next
    when "stop"
      break
    else
      seen.push(item)
    end
  end
  seen
end

describe("case / when") do
  test("the first when whose value equals the subject runs") do
    assert_eq(label("published"), "live")
  end

  test("a when with several values matches any of them") do
    assert_eq([label("draft"), label("review")], ["pending", "pending"])
  end

  test("else runs when no when matches") do
    assert_eq(label("archived"), "other")
  end

  test("no match and no else is nil") do
    assert_null(size(100))
  end

  test("without a subject the first true when runs") do
    assert_eq([sign(-3), sign(0), sign(4)], [
      "negative",
      "zero",
      "positive"
    ])
  end

  test("a range matches what it contains, .. with its end and ... without") do
    assert_eq([size(0), size(9), size(10), size(99)], [
      "small",
      "small",
      "medium",
      "medium"
    ])
  end

  test("a class matches its instances and its descendants' instances") do
    assert_eq([kind(Dog.new), kind(Animal.new)], ["animal", "animal"])
  end

  test("a built-in type matches its values") do
    assert_eq([kind(1), kind(2.5), kind("a")], [
      "number",
      "number",
      "text"
    ])
  end

  test("nil and an array compare by value") do
    assert_eq([kind(nil), kind([1, 2]), kind([2, 1]), kind(true)], [
      "nothing",
      "pair",
      "?",
      "?"
    ])
  end

  test("it is a value") do
    word = case 5 + 1
    when 6 then "six"
    end
    assert_eq(word, "six")
  end

  test("the subject is evaluated once") do
    seen = []
    result = case seen.push(1).length
    when 0 then "none"
    when 2 then "two"
    when 1 then "one"
    end
    assert_eq([result, seen.length], ["one", 1])
  end

  test("a when value is evaluated only when the ones before it missed") do
    tried = []
    case 1
    when tried.push("a").length then "first"
    when tried.push("b").length then "second"
    end
    assert_eq(tried, ["a"])
  end

  test("return in a when leaves the function") do
    assert_eq([early(1), early(2)], ["one", "other"])
  end

  test("next and break in a when act on the loop around it") do
    assert_eq(kept(["skip", "a", "stop", "b"]), ["a"])
  end

  test("cases nest") do
    assert_eq([nested(1, 1), nested(1, 5), nested(2, 1)], [
      "1/1",
      "1/?",
      "?"
    ])
  end

  test("a case in a block gives the block its value") do
    total = [1, 2, 3].map do |i|
      case i
      when 1 then 10
      else 1
      end
    end.sum
    assert_eq(total, 12)
  end

  test("a when body assigns the variables around it") do
    level = "low"
    case 7
    when 5 .. 9
      level = "mid"
    end
    assert_eq(level, "mid")
  end
end

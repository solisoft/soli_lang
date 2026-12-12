def _defer_order(events, early)
  defer events.push("first")
  return 7 if early

  defer do
    events.push("second")
    events.push("third")
  end
  events.push("body")
  42
end

def _defer_throw(events)
  defer events.push("done")
  throw "body failed"
end

def _defer_fail(events)
  defer events.push("last")
  defer do
    throw "cleanup failed"
  end
  try
    return 1
  catch e
    events.push("caught")
  finally
    events.push("finally")
  end
end

def _defer_loop(events)
  for n in 1 .. 3
    if n > 1
      defer events.push(n)
    end
  end
  events.push("after")
end

class DeferredRecorder
  new(events)
    defer events.push("created")
    @events = events
  end

  def record
    defer @events.push("method")
    12
  end
end

describe("defer") do
  test("runs expressions and blocks in reverse order after evaluating the result") do
    events = []
    assert_eq(_defer_order(events, false), 42)
    assert_eq(events, [
      "body",
      "second",
      "third",
      "first"
    ])
  end

  test("only runs actions reached before an early return") do
    events = []
    assert_eq(_defer_order(events, true), 7)
    assert_eq(events, ["first"])
  end

  test("preserves an exception from the body") do
    events = []
    try
      _defer_throw(events)
    catch e
      events.push(e)
    end
    assert_eq(events, ["done", "body failed"])
  end

  test("a failed cleanup leaves its siblings active and escapes the function") do
    events = []
    try
      _defer_fail(events)
    catch e
      events.push(e)
    end
    assert_eq(events, [
      "finally",
      "last",
      "cleanup failed"
    ])
  end

  test("registrations inside loops wait until the function exits") do
    events = []
    _defer_loop(events)
    assert_eq(events, [
      "after",
      3,
      2
    ])
  end

  test("each closure owns its actions and reads captured locals at exit") do
    events = []
    record = fn(value) {
      defer events.push(value)
      value = value + 1
      events.push("now")
    }
    record(1)
    record(4)
    assert_eq(events, [
      "now",
      2,
      "now",
      5
    ])
  end

  test("constructors and methods retain their receiver and return value") do
    events = []
    recorder = new DeferredRecorder(events)
    assert_eq(recorder.record, 12)
    assert_eq(events, ["created", "method"])
  end
end

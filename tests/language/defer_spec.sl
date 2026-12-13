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

# One cleanup stack for the entire render, outside the per-file lambda.
def _stage_render(path, errors)
  paths = []
  defer do
    for staged in paths
      try
        File.delete(staged)
      catch error
        errors.push(error)
      end
    end
  end
  paths.push("#{path}.absent")
  [1, 2].each do |index|
    if index == 2
      throw "premature cleanup" unless file_exists(path)
      throw "second read failed"
    end
    paths.push(path)
    File.write(path, "temporary")
  end
end

describe("defer across a batch") do
  test("a handled cleanup error leaves the read error and later cleanup intact") do
    path = "/tmp/soli-defer-#{Crypto.random_token(18)}"
    errors = []
    assert_raises("second read failed") do
      _stage_render(path, errors)
    end
    assert_eq(errors.length, 1)
    assert_not(file_exists(path))
  end
end

describe("with_tempdir") do
  test("keeps a private directory alive until the outer block returns") do
    path = with_tempdir() do |dir|
      File.write("#{dir}/piece", "first")
      with_tempdir() do |nested|
        assert_ne(dir, nested)
        assert_eq(File.read("#{dir}/piece"), "first")
      end
      dir
    end
    assert_not(file_exists(path))
  end

  test("cleans up before propagating a failed second read") do
    paths = []
    assert_raises("second read failed") do
      with_tempdir() do |dir|
        paths.push("#{dir}/piece")
        File.write(paths[0], "first")
        throw "second read failed"
      end
    end
    assert_eq(paths.length, 1)
    assert_not(file_exists(paths[0]))
  end
end

def _return_through_finally(events, from_catch)
  try
    try
      throw "body" if from_catch
      return 1
    catch error
      events.push(error)
      return 2
    finally
      events.push("cleanup")
      throw "cleanup failed"
    end
  catch error
    events.push(error)
  finally
    events.push("outer")
  end
end

describe("return through a throwing finally") do
  test("bypasses its own catch and runs once") do
    events = []
    _return_through_finally(events, false)
    assert_eq(events, [
      "cleanup",
      "cleanup failed",
      "outer"
    ])
  end

  test("leaves the catch handler before cleanup") do
    events = []
    _return_through_finally(events, true)
    assert_eq(events, [
      "body",
      "cleanup",
      "cleanup failed",
      "outer"
    ])
  end
end

def _loop_cleanup(events, from_catch)
  defer events.push("function")
  for i in 1 .. 3
    try
      throw "body" if from_catch
      next if i == 1
      break
    catch error
      events.push(error)
      next if i == 1
      break
    finally
      events.push(i)
    end
  end
  events.push("outside")
end

describe("cleanup order across scopes") do
  test("next and break leave each try once") do
    events = []
    _loop_cleanup(events, false)
    assert_eq(events, [
      1,
      2,
      "outside",
      "function"
    ])
  end

  test("next and break leave each catch once") do
    events = []
    _loop_cleanup(events, true)
    assert_eq(events, [
      "body",
      1,
      "body",
      2,
      "outside",
      "function"
    ])
  end

  test("lambda cleans up before its caller handles a rethrow or observes a return") do
    events = []
    work = fn(fail) {
      defer events.push("lambda")
      try
        throw "read" if fail
        return "ok"
      catch error
        events.push(error)
        throw "rethrow"
      finally
        events.push("finally")
      end
    }
    events.push(work(false))
    try
      work(true)
    catch error
      events.push(error)
    finally
      events.push("outer")
    end
    assert_eq(events, [
      "finally",
      "lambda",
      "ok",
      "read",
      "finally",
      "lambda",
      "rethrow",
      "outer"
    ])
  end
end

def _cleanup_slots(events, mode)
  defer events.push("deferred")
  try
    throw "failure" if mode == "throw"
    return 17 if mode == "return"

    23
  finally
    for id in ["one", "two"]
      let copy = id
      events.push("#{id}:#{copy}")
    end
  end
end

describe("finally locals and pending results") do
  test("explicit and implicit results stay below loop bindings") do
    for mode in ["return", "implicit"]
      events = []
      result = _cleanup_slots(events, mode)
      assert_eq(result, mode == "return" ? 17 : 23)
      assert_eq(events, [
        "one:one",
        "two:two",
        "deferred"
      ])
    end
  end

  test("a pending exception stays below loop bindings") do
    events = []
    assert_raises("failure") do
      _cleanup_slots(events, "throw")
    end
    assert_eq(events, [
      "one:one",
      "two:two",
      "deferred"
    ])
  end
end

# HomeController: the probes a load balancer and an uptime check call.

describe("HomeController") do
  describe("GET /up") do
    # The framework answers `/up` itself (www/docs/ci-cd.md), before the
    # router: the route to `home#up` is never reached.
    test("is the built-in readiness probe") do
      response = get("/up")
      assert_eq(res_status(response), 200)
      assert_eq(res_body(response), "ready")
    end
  end

  describe("GET /health") do
    test("answers a JSON status") do
      response = get("/health")
      assert_eq(res_status(response), 200)
      assert_eq(res_json(response)["status"], "ok")
    end
  end
end

describe("Agent pilot") do
  test("serves the report with a link to the public observations") do
    response = get("/ai/pilot")
    assert_eq(res_status(response), 200)
    assert(res_body(response).includes?("data/agent-pilot.json"))
    assert(res_body(response).includes?("Confirmed tool calls"))
  end

  test("keeps the first 24 attempts separate from follow-ups") do
    rows = JSON.parse(File.read("public/data/agent-pilot.json"))
    initial = rows.filter { |row| row["phase"] == "initial" }
    assert_eq(initial.length, 24)
    passes = initial.filter { |row| row["passed"] }
    assert_eq(passes.length, 22)
    calls = initial.filter { |row| row["calls"] > 0 }
    assert_eq(calls.length, 6)
    retries = rows.filter { |row| row["phase"] == "follow-up" }
    assert_eq(retries.length, 6)
  end
end

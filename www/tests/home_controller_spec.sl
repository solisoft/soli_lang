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
    assert_eq(res_body(response).split("def place(operation, submit, lookup)").length, 5)
    assert(res_body(response).includes?("data/agent-solutions.json"))
    assert(res_body(response).includes?("data/agent-pilot.json"))
    assert(res_body(response).includes?("data/agent-duel.json"))
    assert(res_body(response).includes?("data/agent-pdf.json"))
    pdf_trials = JSON.parse(File.read("public/data/agent-pdf.json"))
    assert_eq(pdf_trials.length, 7)
    for agent in ["agy", "grok"]
      trials = pdf_trials.filter { |row| row["config"].starts_with?(agent + "/") }
      initial = trials.filter { |row| !row["retry"] }
      assert_eq(initial.length, 3)
      for row in trials
        assert_eq(row["task"], "pdf-cleanup")
        assert_eq(row["trace"].length, row["calls"])
      end
    end
    duel = JSON.parse(File.read("public/data/agent-duel.json"))
    assert_eq(duel.length, 18)
    followups = duel.filter { |row| row["config"].ends_with?("/defer") }
    assert_eq(followups.length, 2)
    for row in duel
      assert(row["passed"])
      assert(row["extra"]["passed"])
      assert_eq(row["trace"].length, row["calls"])
      assert(row["code"].includes?("defer do")) if row["config"].ends_with?("/defer")
    end
  end

  test("reports the second series separately with code, outputs and tool traces") do
    rows = JSON.parse(File.read("public/data/agent-solutions.json"))
    assert_eq(rows.length, 24)
    submitted = rows.filter { |row| row["code"].present? }
    confirmed = rows.filter { |row| row["calls"] > 0 }
    assert_eq(submitted.length, 21)
    assert_eq(confirmed.length, 9)
    for row in rows
      assert_eq(row["trace"].length, row["calls"])
      if row["code"].present?
        assert(row["passed"])
        assert_eq(row["actual"], row["expected"])
        assert_eq(row["extra"]["actual"], row["extra"]["expected"])
      else
        assert(!row["passed"])
        assert_eq(row["config"], "grok/grok-4.7/mcp")
      end
    end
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

describe("Console tour on the home page") do
  test("answers each question with a page and its two pictures") do
    body = res_body(get("/"))
    tour = console_tour()
    assert_eq(tour.length, 6)
    for stop in tour
      assert(body.includes?("id=\"answer-" + stop["id"] + "\""))
      assert(body.includes?("aria-controls=\"answer-" + stop["id"] + "\""))
      for file in [stop["id"] + ".webp", stop["id"] + "-small.webp"]
        assert(body.includes?("images/console/" + file))
        assert(File.exists("public/images/console/" + file))
      end
    end
  end

  test("opens on the first answer only") do
    body = res_body(get("/"))
    assert_eq(body.split("aria-selected=\"true\" tabindex=\"0\"").length, 2)
    assert_eq(body.split("class=\"code-window ask-answer\"").length, 7)
    assert_eq(body.split("\" hidden>").length, 6)
  end

  test("comes before the benchmarks") do
    body = res_body(get("/"))
    assert(body.index_of("id=\"tools\"") < body.index_of("id=\"benchmarks\""))
  end
end

describe("Documentation shortcuts") do
  test("the home page mounts the shared keyboard search once") do
    response = get("/")
    assert_eq(res_status(response), 200)
    body = res_body(response)
    assert_eq(body.split("id=\"searchModal\"").length, 2)
    assert(body.includes?("aria-keyshortcuts=\"Meta+K Control+K\""))
    assert(body.includes?("id=\"searchInput\""))
  end

  test("the deployment page covers the One wizard and deploy.toml") do
    response = get("/docs/development-tools/deploy")
    assert_eq(res_status(response), 200)
    body = res_body(response)
    assert(body.includes?("soli deploy --dry-run"))
    assert(body.includes?("ONE_REPO_BASE"))
    assert(body.includes?("SOLI_DEPLOY_API_KEY"))
  end
end

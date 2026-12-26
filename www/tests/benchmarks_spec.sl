# The benchmarks page draws public/data/benchmarks.json. docs/benchmarks.md is
# the copy that ships in every new app: it must carry the same figures.
def _with_commas(number)
  return str(number) if number < 1000

  "#{number / 1000},#{str(number % 1000).lpad(3, "0")}"
end

# Every result of every test, as { "where", "rps", "p99", … }.
def _all_results
  per_test = benchmark_data()["workloads"].map do |workload|
    workload["results"].keys.map { |id| workload["results"][id].merge({"where": "#{workload["id"]}/#{id}"}) }
  end
  per_test.flatten
end

describe("Benchmarks") do
  test("the page serves the figures, the menus' script and each stack's code") do
    response = get("/docs/getting-started/benchmarks")
    assert_eq(res_status(response), 200)
    body = res_body(response)
    assert(body.includes?("id=\"bm-data\""))
    assert(body.includes?("js/benchmarks.js"))
    own_code = benchmark_data()["stacks"].filter do |stack|
      stack["variant_of"].nil? && stack["id"] != "soli_uncached"
    end
    for read in ["json", "template", "db", "db_template"]
      without_code = own_code.filter { |stack| !body.includes?("data-code=\"#{read}\" data-stack=\"#{stack["id"]}\"") }
      assert_eq(without_code.map(&{ |stack|
        stack["id"]
      }), [])
    end
  end

  test("every result names a known stack and has its three figures") do
    assert_eq(benchmark_data()["workloads"].length, 7)
    known = benchmark_data()["stacks"].map { |stack| stack["id"] }
    unknown = _all_results().filter { |result| !known.includes?(result["where"].split("/")[1]) }
    assert_eq(unknown.map(&{ |result|
      result["where"]
    }), [])

    measured = _all_results().filter { |result| result["pending"].nil? }
    incomplete = measured.filter { |result| result["rps"] <= 0 || result["p99"] <= 0 || result["cpu"] <= 0 }
    assert_eq(incomplete.map(&{ |result|
      result["where"]
    }), [])
  end

  test("nothing preliminary is published") do
    unsettled = _all_results().filter { |result| result["preliminary"].present? || result["pending"].present? }
    assert_eq(unsettled.map(&{ |result|
      result["where"]
    }), [])
  end

  test("the markdown page carries the same figures") do
    source = File.read("docs/benchmarks.md")
    absent = _all_results().filter { |result| !source.includes?(_with_commas(result["rps"] ?? 0)) }
    assert_eq(absent.map(&{ |result|
      result["where"]
    }), [])
  end
end

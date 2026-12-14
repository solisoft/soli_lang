# Exercise the exact executable running this suite from a disposable project.
def _quality_cli(folder, command, flag)
  System.run_sync([
    "sh",
    "-c",
    "cd \"$1\" && exec \"$SOLI_TEST_EXE\" \"$2\" \"$3\"",
    "quality-spec",
    folder,
    command,
    flag
  ])
end

describe("Project quality CLI") do
  test("checks a saved contract and refuses a missing browser suite") do
    folder = System.run_sync(["mktemp", "-d"]).stdout.trim
    assert(folder.present?)
    defer do
      System.run_sync([
        "rm",
        "-rf",
        folder
      ])
    end
    System.run_sync(["mkdir", "#{folder}/src"])
    barf("#{folder}/src/order.sl", "struct Order\n  amount: Float\nend\n")
    saved = _quality_cli(folder, "quality", "--baseline")
    assert_eq(saved.exit_code, 0)
    assert_contains(saved.stdout, "soli-contracts.json")
    assert(File.exists("#{folder}/soli-contracts.json"))
    missing = _quality_cli(folder, "quality", "--ci")
    assert_eq(missing.exit_code, 1)
    assert_contains(missing.stderr, "browser_path")
    barf("#{folder}/src/order.sl", "struct Order\n  amount: String\nend\n")
    changed = _quality_cli(folder, "quality", "--ci")
    assert_eq(changed.exit_code, 1)
    assert_contains(changed.stderr, "Order: contract changed")
  end

  test("reads domain edges from the code and reports a cycle") do
    folder = System.run_sync(["mktemp", "-d"]).stdout.trim
    assert(folder.present?)
    defer do
      System.run_sync([
        "rm",
        "-rf",
        folder
      ])
    end
    System.run_sync(["mkdir", "#{folder}/src"])
    barf(
      "#{folder}/src/domains.sl",
      "module A\n  def load()\n    B::Two.new()\n  end\nend\nmodule B\n  def load()\n    A::One.new()\n  end\nend\n"
    )
    graph = _quality_cli(folder, "graph", "--domains")
    assert_eq(graph.exit_code, 0)
    assert_eq(JSON.parse(graph.stdout)["A"], ["B"])
    cycles = _quality_cli(folder, "lint", "--cycles")
    assert_eq(cycles.exit_code, 1)
    assert_contains(cycles.stderr, "A -> B -> A")
    barf("#{folder}/soli.toml", "[architecture]\nstrict = true\n")
    assert_contains(_quality_cli(folder, "lint", "--architecture").stderr, "missing [contexts]")
    assert_contains(_quality_cli(folder, "bench", "--check").stderr, "missing [performance]")
  end

  test("finds repeated bodies and functions over the branch limit") do
    folder = System.run_sync(["mktemp", "-d"]).stdout.trim
    assert(folder.present?)
    defer do
      System.run_sync([
        "rm",
        "-rf",
        folder
      ])
    end
    System.run_sync(["mkdir", "#{folder}/src"])
    barf("#{folder}/soli.toml", "[quality]\nmin_duplicate_statements = 2\nmax_complexity = 1\n")
    first = "def first(x)\n let a = x + 1\n return a\nend\n"
    second = "def second(y)\n let b = y + 1\n return b\nend\n"
    choose = "def choose(n)\n if n\n return 1\n end\nend"
    barf("#{folder}/src/fees.sl", first + second + choose)
    duplicates = _quality_cli(folder, "lint", "--duplicates")
    assert_eq(duplicates.exit_code, 1)
    assert_contains(duplicates.stderr, "second: duplicate body")
    complexity = _quality_cli(folder, "lint", "--complexity")
    assert_eq(complexity.exit_code, 1)
    assert_contains(complexity.stderr, "choose: complexity")
  end

  test("finds small functions without changing the project's threshold") do
    folder = System.run_sync(["mktemp", "-d"]).stdout.trim
    assert(folder.present?)
    defer do
      System.run_sync([
        "rm",
        "-rf",
        folder
      ])
    end
    System.run_sync(["mkdir", "#{folder}/src"])
    first = "def fee(x)\n let a = x + 1\n a = a * 2\n a = a + 1\n return a\nend\n"
    second = "def tax(y)\n let b = y + 1\n b = b * 2\n b = b + 1\n return b\nend\n"
    barf("#{folder}/src/fees.sl", first + second)
    scan = System.run_sync([
      "sh",
      "-c",
      "cd \"$1\" && exec \"$SOLI_TEST_EXE\" lint --duplicates --min-statements 4",
      "quality-spec",
      folder
    ])
    assert_eq(scan.exit_code, 1)
    assert_contains(scan.stderr, "tax: duplicate body")
    assert_eq(_quality_cli(folder, "lint", "--duplicates").exit_code, 0)
  end
end

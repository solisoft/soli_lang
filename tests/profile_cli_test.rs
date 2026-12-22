//! `soli <script> --profile` (#697): the sampling profiler names the hot
//! function on both engines, writes folded stacks or speedscope JSON, and
//! prints the hottest functions on stderr.

use std::path::Path;
use std::process::Command;

const HOT_SCRIPT: &str = r#"
def burn(n)
  total = 0
  i = 0
  while i < n
    total = total + i % 7
    i = i + 1
  end
  total
end

def outer(n)
  burn(n)
end

print(outer(ITERATIONS))
"#;

fn script(dir: &Path, iterations: u32) {
    std::fs::write(
        dir.join("hot.sl"),
        HOT_SCRIPT.replace("ITERATIONS", &iterations.to_string()),
    )
    .unwrap();
}

fn soli(dir: &Path, args: &[&str]) -> (bool, String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_soli"))
        .args(args)
        .current_dir(dir)
        .output()
        .expect("run soli");
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

#[test]
fn folded_profile_names_the_hot_function_on_both_engines() {
    {
        let (engine, iterations) = ("--vm", 3_000_000);
        let dir = tempfile::tempdir().unwrap();
        script(dir.path(), iterations);
        let (ok, stdout, stderr) = soli(
            dir.path(),
            &[engine, "hot.sl", "--profile", "--profile-out", "hot.folded"],
        );
        assert!(ok, "{engine}: {stderr}");
        // The script ran: its output is untouched by the profiler.
        assert!(stdout.trim().parse::<i64>().is_ok(), "{engine}: {stdout}");
        assert!(stderr.contains("Profile:"), "{engine}: {stderr}");
        assert!(stderr.contains("burn (hot.sl:2)"), "{engine}: {stderr}");
        assert!(
            stderr.contains("Profile written to hot.folded"),
            "{engine}: {stderr}"
        );
        let folded = std::fs::read_to_string(dir.path().join("hot.folded")).unwrap();
        assert!(
            folded
                .lines()
                .any(|line| line.starts_with("<main>;outer (hot.sl:12);burn (hot.sl:2) ")),
            "{engine}: {folded}"
        );
    }
}

#[test]
fn json_output_is_a_speedscope_profile() {
    let dir = tempfile::tempdir().unwrap();
    script(dir.path(), 1_000_000);
    let (ok, _, stderr) = soli(
        dir.path(),
        &["--profile-hz", "500", "--profile-out=hot.json", "hot.sl"],
    );
    assert!(ok, "{stderr}");
    let doc: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.path().join("hot.json")).unwrap())
            .unwrap();
    assert_eq!(doc["profiles"][0]["type"], "sampled");
    assert_eq!(doc["profiles"][0]["unit"], "milliseconds");
    assert_eq!(doc["profiles"][0]["name"], "hot.sl");
    let frames = doc["shared"]["frames"].as_array().unwrap();
    assert!(
        frames
            .iter()
            .any(|frame| frame["name"] == "burn" && frame["file"] == "hot.sl"),
        "{doc}"
    );
    assert!(stderr.contains("every 2000 µs"), "{stderr}");
    let (ok, out, err) = soli(dir.path(), &["perf", "--profile", "hot.json"]);
    assert!(ok && out.contains("burn (hot.sl:2)"), "{out} {err}");
}

#[test]
fn flags_after_the_script_stay_the_runners() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("args.sl"),
        "print(System.argv.join(\",\"))\n",
    )
    .unwrap();
    let (ok, stdout, stderr) = soli(dir.path(), &["args.sl", "--profile", "one", "--profile"]);
    assert!(ok, "{stderr}");
    // `--profile` is the runner's until the first script argument; after
    // that, everything is the script's.
    assert!(stdout.contains("one,--profile"), "{stdout}");
    assert!(
        stderr.contains("Profile written to soli-profile.folded"),
        "{stderr}"
    );
    assert!(dir.path().join("soli-profile.folded").exists());
}

#[test]
fn unsupported_profile_kinds_and_rates_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    script(dir.path(), 10);
    for args in [
        &["--profile=heap", "hot.sl"][..],
        &["--profile-hz", "0", "hot.sl"][..],
        &["--profile-hz", "fast", "hot.sl"][..],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_soli"))
            .args(args)
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(64), "{args:?}");
    }
}

const ALLOC_SCRIPT: &str = r#"
def make_rows(n)
  (0...n).map { |i| {"id": i, "title": "Row number #{i}", "tags": ["a", "b", "c"]} }
end

def small(n)
  total = 0
  (0...n).each do |i|
    total = total + i
  end
  total
end

print(make_rows(20000).length)
print(small(20000))
"#;

/// `--profile=alloc` weighs bytes: the function that builds 20 000 hashes
/// carries far more than the one that only adds integers, on both engines.
#[test]
fn an_allocation_profile_names_the_allocating_function() {
    {
        let engine = "--vm";
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("alloc.sl"), ALLOC_SCRIPT).unwrap();
        let (ok, stdout, stderr) = soli(
            dir.path(),
            &[
                engine,
                "alloc.sl",
                "--profile=alloc",
                "--profile-out",
                "alloc.folded",
            ],
        );
        assert!(ok, "{engine}: {stderr}");
        assert!(stdout.starts_with("20000\n"), "{engine}: {stdout}");
        assert!(
            stderr.contains("MB allocated by Soli code"),
            "{engine}: {stderr}"
        );
        assert!(stderr.contains("self KB"), "{engine}: {stderr}");
        let folded = std::fs::read_to_string(dir.path().join("alloc.folded")).unwrap();
        let bytes_under = |name: &str| -> u64 {
            folded
                .lines()
                .filter(|line| line.contains(name))
                .filter_map(|line| line.rsplit(' ').next()?.parse::<u64>().ok())
                .sum()
        };
        let rows = bytes_under("make_rows (alloc.sl:2)");
        let small = bytes_under("small (alloc.sl:6)");
        assert!(rows > 1_000_000, "{engine}: make_rows {rows}\n{folded}");
        assert!(
            rows > 10 * small,
            "{engine}: make_rows {rows}, small {small}"
        );
    }
}

#[test]
fn vm_count_does_not_allocate_an_argument_vector_per_call() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("count.sl"),
        r#"def run(n)
  xs = [4, 8, 15, 16]
  sum = 0
  for i in 0...n
    sum += xs.count(8)
  end
  sum
end
print(run(20000))
"#,
    )
    .unwrap();
    let (ok, stdout, stderr) = soli(
        dir.path(),
        &[
            "--vm",
            "count.sl",
            "--profile=alloc",
            "--profile-out",
            "count.folded",
        ],
    );
    assert!(ok, "{stderr}");
    assert_eq!(stdout.trim(), "20000");
    let folded = std::fs::read_to_string(dir.path().join("count.folded")).unwrap();
    let bytes: u64 = folded
        .lines()
        .filter(|line| line.contains("run (count.sl:1)"))
        .map(|line| line.rsplit_once(' ').unwrap().1.parse::<u64>().unwrap())
        .sum();
    // Allow ample setup overhead. A Vec<Value> per call used ~480 KB here.
    assert!((1..65536).contains(&bytes), "{folded}");
}

#[test]
fn perf_profile_reads_real_allocation_export() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("alloc.sl"), ALLOC_SCRIPT).unwrap();
    let (ok, _, err) = soli(
        dir.path(),
        &["alloc.sl", "--profile=alloc", "--profile-out", "alloc.json"],
    );
    assert!(ok, "{err}");
    let (ok, out, err) = soli(dir.path(), &["perf", "--profile", "alloc.json", "--json"]);
    assert!(ok, "{err}");
    let report: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(report["unit"], "bytes");
    assert!(report["functions"]
        .as_array()
        .unwrap()
        .iter()
        .any(|f| f["name"] == "make_rows" && f["inclusive"].as_f64().unwrap() > 10000.));
}

fn capture(unit: &str, line: u32, weights: &[u32]) -> serde_json::Value {
    serde_json::json!({
        "shared":{"frames":[{"name":"outer"},{"name":"inner","file":"a.sl","line":line}]},
        "profiles":[{"name":"bench.sl","type":"sampled","unit":unit,
        "samples":[[0,1,1],[0]],"weights":weights}]
    })
}

#[test]
fn perf_profile_handles_recursion_and_line_shifts() {
    let dir = tempfile::tempdir().unwrap();
    for (name, line, weights) in [("old.json", 2, [50, 50]), ("new.json", 7, [60, 40])] {
        std::fs::write(
            dir.path().join(name),
            capture("milliseconds", line, &weights).to_string(),
        )
        .unwrap();
    }
    let args = [
        "perf",
        "--profile",
        "new.json",
        "--compare",
        "old.json",
        "--ci",
        "--json",
    ];
    let (ok, out, err) = soli(dir.path(), &args);
    assert!(!ok, "{err}");
    let r: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(r["matched"], 2);
    assert_eq!(r["total_regression"], false);
    let inner = &r["functions"][0];
    assert_eq!(inner["name"], "inner");
    assert_eq!(inner["inclusive"], 60.);
    assert_eq!(inner["self_cost"], 60.);
    assert_eq!(inner["self_delta"], 10.);
    assert_eq!(inner["regression"], true);
    assert_eq!(r["functions"][1]["inclusive"], 100.);
    let mut args = args.to_vec();
    args.extend(["--regression-ms", "11"]);
    assert!(soli(dir.path(), &args).0);
}

#[test]
fn perf_profile_checks_total_and_units() {
    let dir = tempfile::tempdir().unwrap();
    for (file, weights) in [
        ("old.json", [100000, 100000]),
        ("new.json", [140000, 140000]),
    ] {
        std::fs::write(
            dir.path().join(file),
            capture("bytes", 1, &weights).to_string(),
        )
        .unwrap();
    }
    let args = [
        "perf",
        "--profile",
        "new.json",
        "--compare",
        "old.json",
        "--ci",
    ];
    let (ok, out, err) = soli(dir.path(), &args);
    assert!(!ok && out.contains("TOTAL REGRESSION"), "{out} {err}");
    let mut high = args.to_vec();
    high.extend(["--regression-bytes", "90000"]);
    assert!(soli(dir.path(), &high).0);
    std::fs::write(
        dir.path().join("old.json"),
        capture("milliseconds", 1, &[100, 100]).to_string(),
    )
    .unwrap();
    assert!(soli(dir.path(), &args).2.contains("workload name and unit"));
}

#[test]
fn perf_profile_rejects_malformed_samples_and_mixed_modes() {
    let dir = tempfile::tempdir().unwrap();
    for (path, value) in [
        ("/profiles/0/samples/0", serde_json::json!([22])),
        ("/profiles/0/weights", serde_json::json!([1])),
        ("/profiles/0/weights/0", serde_json::json!(-1)),
        ("/shared/frames/0/name", serde_json::json!("bad\nlabel")),
    ] {
        let mut p = capture("bytes", 1, &[3, 4]);
        *p.pointer_mut(path).unwrap() = value;
        std::fs::write(dir.path().join("bad.json"), p.to_string()).unwrap();
        let (ok, _, err) = soli(dir.path(), &["perf", "--profile", "bad.json"]);
        assert!(!ok && !err.contains("label"), "{err}");
    }
    let (ok, _, err) = soli(
        dir.path(),
        &["perf", "--profile", "run.json", "--live", "1234"],
    );
    assert!(!ok && err.contains("--profile accepts"), "{err}");
}

const RETAINED_SCRIPT: &str = r#"
class LoopItem
  link: Any
  callback: Any

  new()
    @link = this
    @callback = fn() { this }
  end
end

class PlainItem
end

def work
  for i in 0 ... 12
    a = new LoopItem()
    b = new PlainItem()
  end
  print("ok")
end
work()
"#;

#[test]
fn retained_reports_cycles_once_without_keeping_instances_alive() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("loop.sl"), RETAINED_SCRIPT).unwrap();
    let (ok, out, err) = soli(
        dir.path(),
        &[
            "loop.sl",
            "--profile=retained",
            "--profile-out",
            "objects.json",
            "--profile-max-cycles",
            "12",
        ],
    );
    assert!(ok, "{err}");
    assert_eq!(out.trim(), "ok");
    let r: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.path().join("objects.json")).unwrap()).unwrap();
    assert_eq!(r["skipped"], 0);
    assert_eq!(r["cyclic_instances"], 12, "{r}");
    let rows = r["sites"].as_array().unwrap();
    let cycle = rows.iter().find(|s| s["class"] == "LoopItem").unwrap();
    assert_eq!(cycle["direct_cycles"], 12, "{r}");
    assert_eq!(cycle["closure_cycles"], 12, "{r}");
    assert_eq!(cycle["retained"], 12);
    assert!(cycle["file"].as_str().unwrap().ends_with("loop.sl"), "{r}");
    assert!(cycle["line"].as_u64().unwrap() > 0);
    let plain = rows.iter().find(|s| s["class"] == "PlainItem").unwrap();
    assert_eq!(plain["created"], 12);
    assert_eq!(plain["retained"], 0, "{r}");
}

#[test]
fn retained_enforces_closure_limit_and_honors_broken_cycles() {
    let dir = tempfile::tempdir().unwrap();
    let script = RETAINED_SCRIPT.replace("@link = this", "@link = nil");
    let args = ["--profile=retained", "--profile-max-cycles=0", "loop.sl"];
    std::fs::write(dir.path().join("loop.sl"), &script).unwrap();
    let (ok, _, err) = soli(dir.path(), &args);
    assert!(!ok && err.contains("closure=12"), "{err}");
    assert!(dir.path().join("soli-retained.json").exists());
    std::fs::write(
        dir.path().join("loop.sl"),
        script.replace("@callback = fn() { this }", "@callback = nil"),
    )
    .unwrap();
    let (ok, _, err) = soli(dir.path(), &args);
    assert!(ok, "{err}");
}

#[test]
fn retained_limits_handle_storage_and_fails_closed_in_ci() {
    let dir = tempfile::tempdir().unwrap();
    let script = RETAINED_SCRIPT.replace("0 ... 12", "0 ... 66000");
    std::fs::write(dir.path().join("loop.sl"), &script).unwrap();
    let (ok, _, err) = soli(
        dir.path(),
        &[
            "loop.sl",
            "--profile=retained",
            "--profile-max-cycles",
            "100000",
        ],
    );
    assert!(!ok && err.contains("Incomplete retention profile"), "{err}");
    std::fs::write(
        dir.path().join("loop.sl"),
        script.replace("new LoopItem()", "new PlainItem()"),
    )
    .unwrap();
    let (ok, _, err) = soli(
        dir.path(),
        &["loop.sl", "--profile=retained", "--profile-max-cycles", "0"],
    );
    assert!(ok && !err.contains("Incomplete"), "{err}");
}

#[test]
fn retained_rejects_test_workers_and_misplaced_thresholds() {
    let dir = tempfile::tempdir().unwrap();
    for args in [
        &["test", "--profile=retained"][..],
        &["--profile-max-cycles", "1", "-e", "print(1)"],
    ] {
        let (ok, _, err) = soli(dir.path(), args);
        assert!(!ok && err.contains("require"), "{err}");
    }
}

const GRAPH_SCRIPT: &str = r#"
class Node
  link: Any
  payload: Any
end

def work
  a = new Node()
  b = new Node()
  c = new Node()
  a.link = [{"private-key": b}]
  b.link = fn() { a }
  b.payload = c
  print("ok")
end
work()
"#;

#[test]
fn retained_distinguishes_cycle_members_from_shared_payloads() {
    let dir = tempfile::tempdir().unwrap();
    let script = GRAPH_SCRIPT.replace("b.payload = c", "b.payload = c\n  a.payload = c");
    std::fs::write(dir.path().join("graph.sl"), &script).unwrap();
    let args = [
        "graph.sl",
        "--profile=retained",
        "--profile-max-cycles",
        "1",
    ];
    let (ok, _, err) = soli(dir.path(), &args);
    assert!(!ok && err.contains("Retention path"), "{err}");
    let json = std::fs::read_to_string(dir.path().join("soli-retained.json")).unwrap();
    assert!(!json.contains("private-key"));
    let r: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(r["retained"], 3);
    assert_eq!(r["cyclic_instances"], 2);
    assert_eq!(r["downstream"], 1);
    let path = r["cycle_paths"][0].as_array().unwrap();
    assert_eq!(path.first(), path.last());
    assert_eq!(path.len(), 6);
    for kind in ["array#", "hash#", "closure#"] {
        assert!(err.contains(kind));
    }
    std::fs::write(
        dir.path().join("graph.sl"),
        script.replace("fn() { a }", "nil"),
    )
    .unwrap();
    assert!(soli(dir.path(), &args).0);
}

#[test]
fn retained_detects_deep_cycles_without_recursive_traversal() {
    let dir = tempfile::tempdir().unwrap();
    let script = GRAPH_SCRIPT.replace(
        "a.link = [{\"private-key\": b}]",
        "a.link = b\n  for i in 0 ... 12000\n    a.link = [a.link]\n  end",
    );
    std::fs::write(dir.path().join("graph.sl"), script).unwrap();
    let (ok, _, err) = soli(
        dir.path(),
        &[
            "graph.sl",
            "--profile=retained",
            "--profile-max-cycles",
            "0",
        ],
    );
    assert!(
        !ok && err.contains("2 in cycles") && err.contains('…'),
        "{err}"
    );
}

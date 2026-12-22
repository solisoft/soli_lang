use serde_json::Value;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};

fn perf() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_soli"));
    command.env("SOLI_NO_PIN", "1").arg("perf");
    command
}

fn input(text: &str, args: &[&str], success: bool) -> String {
    let mut child = perf()
        .args(["--metrics", "-"])
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // A bad flag or baseline is refused before stdin is read.
    if let Err(error) = child.stdin.take().unwrap().write_all(text.as_bytes()) {
        assert_eq!(error.kind(), std::io::ErrorKind::BrokenPipe);
    }
    let result = child.wait_with_output().unwrap();
    let output = format!(
        "{}{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(result.status.success(), success, "{output}");
    output
}

#[test]
fn perf_metrics_compares_histograms_and_preserves_live_gauges() {
    fn sample(count: u64, fast: u64, sum: u64, depth: u64) -> String {
        format!(
            r#"soli_http_queue_depth {depth}
soli_http_queue_capacity 10
soli_http_queue_rejections_total 3
soli_http_queue_duration_seconds_bucket{{le="0.25"}} {fast}
soli_http_queue_duration_seconds_bucket{{le="+Inf"}} {count}
soli_http_queue_duration_seconds_count {count}
soli_http_queue_duration_seconds_sum {sum}
"#
        )
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("before.prom");
    std::fs::write(&path, sample(200, 100, 60, 8)).unwrap();
    let args = ["--compare", path.to_str().unwrap(), "--json", "--ci"];
    let result = input(&sample(220, 118, 62, 2), &args, true);
    let json: Value = serde_json::from_str(&result).unwrap();
    assert_eq!(json["scope"], "interval");
    assert_eq!(json["queue_depth"], 2);
    assert_eq!(json["timings"][0]["count"], 20);
    assert_eq!(json["timings"][0]["mean_ms"], 100.0);
    assert_eq!(json["timings"][0]["p95_lower_ms"], 250.0);
    assert!(json["timings"][0]["p95_upper_ms"].is_null());
    assert_eq!(json["findings"][0]["code"], "slow");
    assert!(input(&sample(12, 10, 1, 1), &args, false).contains("decreased"));
    assert!(input(
        &sample(220, 118, 62, 2).replace("0.25", "0.1"),
        &args,
        false
    )
    .contains("shape"));
}

#[test]
fn perf_metrics_distinguishes_recovered_attempts_and_final_errors() {
    let attempts = r#"soli_http_client_attempt_duration_seconds_sum{dependency="catalog",method="GET",outcome="5xx"} 0.02
soli_http_client_attempt_duration_seconds_count{dependency="catalog",method="GET",outcome="5xx"} 1
custom_request{user="private-user"} 6
"#;
    let warning = input(attempts, &["--ci"], true);
    assert!(warning.contains("attempt_failure") && !warning.contains("private-user"));
    let text = format!(
        "{attempts}{}",
        r#"soli_http_client_request_duration_seconds_sum{dependency="catalog",method="GET",outcome="deadline"} 2
soli_http_client_request_duration_seconds_count{dependency="catalog",method="GET",outcome="deadline"} 1
soli_http_request_duration_seconds_count{method="GET",route="orders#index",status_class="5xx"} 1
soli_http_request_duration_seconds_sum{method="GET",route="orders#index",status_class="5xx"} 2.4
"#
    );
    let output = input(&text, &["--json", "--ci"], false);
    let json: Value = serde_json::from_str(&output).unwrap();
    assert_eq!(json["timings"][0]["target"], "orders#index");
    assert_eq!(json["findings"].as_array().unwrap().len(), 3);
    assert!(output.contains("deadline") && output.contains("route_error"));
    assert!(!output.contains("private-user"));
}

#[test]
fn perf_metrics_rejects_bad_inputs_without_echoing_samples() {
    for sample in [
        "<html>private-token",
        "soli_db_query_duration_seconds_sum NaN",
        "soli_http_requests_total -1",
        "soli_http_queue_duration_seconds_count 1",
        "soli_http_requests_total 1\nsoli_http_requests_total 2",
    ] {
        assert!(!input(sample, &[], false).contains("private-token"));
    }
    assert!(input("soli_http_requests_total 12", &[], true).contains("no_timings"));
    for flags in [
        ["--live", "0"],
        ["--seconds", "2"],
        ["--route", "/orders"],
        ["--slow-ms", "0"],
    ] {
        assert_eq!(
            perf()
                .args(["--metrics", "-"])
                .args(flags)
                .output()
                .unwrap()
                .status
                .code(),
            Some(64)
        );
    }
}

#[test]
fn perf_metrics_live_uses_two_authenticated_local_scrapes() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let mock = std::thread::spawn(move || {
        for n in [8, 10] {
            let (mut stream, _) = listener.accept().unwrap();
            let headers = BufReader::new(&stream)
                .lines()
                .map_while(Result::ok)
                .take_while(|line| !line.is_empty())
                .collect::<Vec<_>>()
                .join("\n");
            assert!(headers.starts_with("GET /_metrics "));
            assert!(headers.contains("Bearer sample-secret"));
            let body = format!("soli_http_worker_timeouts_total {n}\n");
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    let result = perf()
        .args(["--live", &port.to_string(), "--seconds", "1", "--ci"])
        .env("SOLI_METRICS_TOKEN", "sample-secret")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(1));
    let out = String::from_utf8_lossy(&result.stdout);
    assert!(
        out.contains("soli_http_worker_timeouts_total=2"),
        "{result:?}"
    );
    assert!(!out.contains("sample-secret"));
    mock.join().unwrap();
}

fn timing(handler: &str, count: u64, sum: f64) -> String {
    let labels = format!(r#"method="GET",route="{handler}",status_class="2xx""#);
    format!("soli_http_request_duration_seconds_count{{{labels}}} {count}\nsoli_http_request_duration_seconds_sum{{{labels}}} {sum}\n")
}

#[test]
fn perf_metrics_compares_like_requests_despite_volume_changes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("stable.json");
    let stable = timing("orders#index", 100, 10.)
        + &timing("cart#show", 500, 5.)
        + &timing("old#index", 50, 3.);
    std::fs::write(&path, input(&stable, &["--json", "--release", "v1"], true)).unwrap();
    let args = [
        "--json",
        "--baseline",
        path.to_str().unwrap(),
        "--release",
        "v2",
        "--ci",
    ];
    // The global average rises as more traffic goes to the slower route.
    // The fast route increased by 50% but only 5 ms.
    let mixed = timing("orders#index", 500, 50.)
        + &timing("cart#show", 100, 1.5)
        + &timing("new#index", 50, 12.);
    let json: Value = serde_json::from_str(&input(&mixed, &args, true)).unwrap();
    assert_eq!(json["release"], "v2");
    let c = &json["comparison"];
    assert_eq!(c["baseline_release"], "v1");
    assert_eq!(c["compared"], 2);
    assert_eq!(c["new_series"], 1);
    assert_eq!(c["missing_series"], 1);
    assert_eq!(c["regressions"], serde_json::json!([]));
    let slower = timing("orders#index", 200, 26.);
    let json: Value = serde_json::from_str(&input(&slower, &args, false)).unwrap();
    let change = &json["comparison"]["regressions"][0];
    assert_eq!(change["target"], "orders#index");
    assert_eq!(change["statistic"], "mean");
    assert_eq!(change["increase_ms"], 30.);
    assert_eq!(json["findings"][0]["code"], "latency_regression");
    let mut relaxed = args.to_vec();
    relaxed.extend(["--regression-pct", "40"]);
    input(&slower, &relaxed, true);
    let insufficient = input(&timing("orders#index", 5, 0.7), &args, false);
    assert!(insufficient.contains("no_comparable_series"));
    let different = slower.replace("2xx", "3xx");
    assert!(input(&different, &args, false).contains("no_comparable_series"));
}

#[test]
fn perf_metrics_only_flags_a_proven_p95_shift() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("before.json");
    let sample = |fast: u64, middle: u64| {
        let mut text = timing("orders#index", 100, 8.);
        for (bound, n) in [("0.1", fast), ("0.25", middle), ("+Inf", 100)] {
            text.push_str(&format!("soli_http_request_duration_seconds_bucket{{method=\"GET\",route=\"orders#index\",status_class=\"2xx\",le=\"{bound}\"}} {n}\n"));
        }
        text
    };
    std::fs::write(&path, input(&sample(96, 100), &["--json"], true)).unwrap();
    let args = ["--json", "--baseline", path.to_str().unwrap(), "--ci"];
    input(&sample(94, 99), &args, true);
    let result = input(&sample(91, 94), &args, false);
    let json: Value = serde_json::from_str(&result).unwrap();
    let change = &json["comparison"]["regressions"][0];
    assert_eq!(change["statistic"], "p95_bounds");
    assert_eq!(change["increase_ms"], 150.);
}

#[test]
fn perf_metrics_rejects_restarted_process_and_bad_baselines() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("before");
    let file = path.to_str().unwrap();
    let old = "soli_metrics_start_time_seconds 10.1\nsoli_http_requests_total 2\n";
    let new = "soli_metrics_start_time_seconds 11.1\nsoli_http_requests_total 9\n";
    std::fs::write(&path, old).unwrap();
    assert!(input(new, &["--compare", file], false).contains("process changed"));
    std::fs::write(&path, "private-value").unwrap();
    assert!(!input(new, &["--baseline", file], false).contains("private-value"));
    for flags in [
        ["--windows", "2"],
        ["--min-samples", "4"],
        ["--release", "bad\nname"],
    ] {
        assert_eq!(
            perf()
                .args(["--metrics", "-"])
                .args(flags)
                .output()
                .unwrap()
                .status
                .code(),
            Some(64)
        );
    }
}

#[test]
fn perf_metrics_windows_share_boundaries_and_keep_earlier_ci_failures() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let mock = std::thread::spawn(move || {
        for (n, timeouts) in [(12, 1), (15, 2), (22, 2)] {
            let (mut stream, _) = listener.accept().unwrap();
            for line in BufReader::new(&stream).lines().map_while(Result::ok) {
                if line.is_empty() {
                    break;
                }
            }
            let body = format!(
                "soli_http_requests_total {n}\nsoli_http_worker_timeouts_total {timeouts}\n"
            );
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    let result = perf()
        .args([
            "--live",
            &port.to_string(),
            "--windows",
            "2",
            "--seconds",
            "1",
            "--ci",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(1));
    let rows: Vec<Value> = String::from_utf8(result.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["requests"], 3);
    assert_eq!(rows[1]["requests"], 7);
    assert_eq!(rows[1]["window"], 2);
    assert_eq!(rows[0]["findings"][0]["code"], "worker_timeout");
    assert_eq!(rows[1]["findings"][0]["code"], "no_timings");
    mock.join().unwrap();
}

#[test]
fn perf_metrics_process_limits_use_elapsed_time_and_signed_rss_changes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("before.prom");
    std::fs::write(&path, "soli_metrics_elapsed_seconds 5\nsoli_process_cpu_seconds_total 12\nsoli_process_resident_memory_bytes 4194304\n").unwrap();
    let before = path.to_str().unwrap();
    let after = "soli_metrics_elapsed_seconds 7\nsoli_process_cpu_seconds_total 15\nsoli_process_resident_memory_bytes 2097152\n";
    let out = input(
        after,
        &[
            "--compare",
            before,
            "--json",
            "--ci",
            "--max-cpu-pct",
            "150",
            "--max-rss-mib",
            "2",
        ],
        true,
    );
    let report: Value = serde_json::from_str(&out).unwrap();
    let p = &report["process"];
    assert_eq!(p["interval_seconds"], 2.);
    assert_eq!(p["cpu_seconds"], 3.);
    assert_eq!(p["cpu_pct"], 150.);
    assert_eq!(p["rss_bytes"], 2097152);
    assert_eq!(p["rss_delta_bytes"], -2097152);
    let failure = input(
        after,
        &[
            "--compare",
            before,
            "--ci",
            "--max-cpu-pct",
            "149",
            "--max-rss-mib",
            "1",
        ],
        false,
    );
    assert!(failure.contains("cpu_limit") && failure.contains("rss_limit"));
    assert!(failure.contains("change -2.00 MiB"));
    for bad in [
        after.replace("total 15", "total 11"),
        after.replace("seconds 7", "seconds 5"),
    ] {
        assert!(input(&bad, &["--compare", before], false).contains("metrics decreased"));
    }
}

#[test]
fn perf_metrics_process_handles_legacy_and_missing_measurements() {
    let legacy = "soli_http_requests_total 2\n";
    assert!(input(legacy, &["--ci", "--max-rss-mib", "20"], false)
        .contains("process_metric_unavailable"));
    let out = input("soli_process_cpu_seconds_total 3\n", &["--json"], true);
    let report: Value = serde_json::from_str(&out).unwrap();
    assert!(report["process"]["cpu_pct"].is_null());
    assert_eq!(report["process"]["cpu_seconds"], 3.);
    for value in ["NaN", "-1", "inf"] {
        input(
            &format!("soli_process_cpu_seconds_total {value}\n"),
            &[],
            false,
        );
    }
    input(
        "soli_process_resident_memory_bytes 1\nsoli_process_resident_memory_bytes 2\n",
        &[],
        false,
    );
    assert!(input(legacy, &["--max-cpu-pct", "10"], false).contains("requires --live"));
}

fn retention(values: [u64; 7]) -> String {
    [
        "requests",
        "created",
        "retained",
        "cycles",
        "skipped",
        "rechecked",
        "survived",
    ]
    .iter()
    .zip(values)
    .map(|(key, n)| format!("soli_http_retention_{key}_total {n}\n"))
    .collect()
}

#[test]
fn perf_metrics_retention_counts_new_cycles_and_previous_survivors_separately() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("before.prom");
    std::fs::write(&path, retention([3, 8, 7, 5, 0, 0, 0])).unwrap();
    let args = [
        "--compare",
        path.to_str().unwrap(),
        "--max-cycles",
        "0",
        "--json",
        "--ci",
    ];
    let result = input(&retention([4, 9, 7, 5, 0, 7, 5]), &args, true);
    let json: Value = serde_json::from_str(&result).unwrap();
    assert_eq!(json["retention"]["cycles"], 0);
    assert_eq!(json["retention"]["survived"], 5);
    assert_eq!(json["retention"]["rechecked"], 7);
    let bad = retention([5, 12, 9, 6, 0, 7, 5]);
    assert!(input(&bad, &args, false).contains("retention_cycles"));
    input(&bad, &["--ci", "--max-cycles", "6"], true);
    input(&bad, &["--ci"], true);
}

#[test]
fn perf_metrics_retention_budget_needs_complete_measurements() {
    let args = ["--ci", "--max-cycles", "0"];
    for sample in [
        "soli_http_requests_total 3\n".to_string(),
        retention([0; 7]),
    ] {
        assert!(input(&sample, &args, false).contains("retention_unavailable"));
    }
    assert!(input(&retention([1, 1, 0, 0, 1, 0, 0]), &args, false).contains("retention_incomplete"));
    for sample in [
        retention([1, 3, 1, 2, 0, 0, 0]),
        "soli_http_retention_cycles_total 0\n".to_string(),
    ] {
        assert!(input(&sample, &args, false).contains("inconsistent HTTP retention"));
    }
}

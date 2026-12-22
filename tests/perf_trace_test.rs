use serde_json::{json, Value};
use std::io::Write;
use std::process::{Command, Stdio};

fn trace(doc: Value, args: &[&str], code: i32) -> String {
    let mut child = Command::new(env!("CARGO_BIN_EXE_soli"))
        .env("SOLI_NO_PIN", "1")
        .env("SOLI_HTTP_DEPENDENCIES", "billing=https://example.com")
        .args(["perf", "--trace", "-"])
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // A bad flag or baseline is refused before stdin is read.
    if let Err(error) = child
        .stdin
        .take()
        .unwrap()
        .write_all(doc.to_string().as_bytes())
    {
        assert_eq!(error.kind(), std::io::ErrorKind::BrokenPipe);
    }
    let result = child.wait_with_output().unwrap();
    assert_eq!(result.status.code(), Some(code), "{result:?}");
    let text = String::from_utf8(result.stdout).unwrap();
    assert!(
        !text.contains("private") && !String::from_utf8_lossy(&result.stderr).contains("private")
    );
    text
}

#[test]
fn perf_trace_chrome_unions_overlapping_and_nested_windows() {
    let doc = json!({"traceEvents":[
        {"cat":"request","name":"GET /private","ph":"X","ts":0,"dur":100},
        {"cat":"action","name":"orders#index","ph":"X","ts":2,"dur":98},
        {"cat":"db","name":"SELECT private","ph":"X","ts":5,"dur":35,"args":{"meta":"sql:0123456789abcdef"}},
        {"cat":"http","name":"GET https://example.com/private","ph":"X","ts":20,"dur":40},
        {"cat":"http","name":"GET https://example.com/?private","ph":"X","ts":30,"dur":40},
        {"cat":"view","name":"private","ph":"X","ts":80,"dur":30},
        {"cat":"partial","name":"private","ph":"X","ts":85,"dur":5}
    ]});
    let raw = trace(doc.clone(), &["--json"], 0);
    let out: Value = serde_json::from_str(&raw).unwrap();
    let r = &out["requests"][0];
    assert_eq!(r["handler"], "orders#index");
    assert_eq!(r["covered_us"], 85);
    assert_eq!(r["outside_groups_us"], 15);
    assert_eq!(r["groups"][0]["target"], "GET billing");
    assert_eq!(r["groups"][0]["covered_us"], 50);
    assert_eq!(r["groups"][1]["target"], "sql:0123456789abcdef");
    assert_eq!(r["groups"][2]["covered_us"], 20);
    assert!(trace(doc, &[], 0).contains("orders#index"));
}

#[test]
fn perf_trace_otlp_links_out_of_order_spans_and_separates_requests() {
    let id = "11111111111111111111111111111111";
    let span = |n: u64, parent: u64, kind: &str, name: &str| {
        json!({
            "traceId":id,"spanId":format!("{n:016x}"),"parentSpanId":format!("{parent:016x}"),
            "name":name,"startTimeUnixNano":"1760000000000000000","endTimeUnixNano":"1760000000000090000",
            "attributes":[{"key":"soli.span.kind","value":{"stringValue":kind}}]
        })
    };
    let mut root = span(1, 9, "request", "GET /private");
    root["attributes"]
        .as_array_mut()
        .unwrap()
        .push(json!({"key":"http.response.status_code","value":{"intValue":"503"}}));
    let doc = json!({"resourceSpans":[{"scopeSpans":[{"spans":[
        span(3,2,"db","SELECT private"),span(2,1,"action","users#show"),
        root,span(4,2,"request","GET /private"),span(5,4,"action","items#list"),
        span(6,7,"db","SELECT private"),span(7,6,"db","SELECT private")
    ]}]}]});
    let raw = trace(doc.clone(), &["--json", "--ci", "--trace-id", id], 1);
    let out: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(out["unlinked_spans"], 2);
    assert_eq!(out["requests"][0]["covered_us"], 90);
    assert_eq!(out["requests"][0]["groups"][0]["target"], "SELECT");
    assert_eq!(out["requests"][1]["handler"], "items#list");
    assert_eq!(out["requests"][1]["covered_us"], 0);
    trace(doc, &["--trace-id", "22222222222222222222222222222222"], 1);
}

#[test]
fn perf_trace_rejects_bad_data_and_conflicting_modes() {
    trace(json!({"traceEvents":[]}), &[], 1);
    trace(
        json!({"traceEvents":[{"ph":"X","cat":"request","ts":u64::MAX,"dur":1}]}),
        &[],
        1,
    );
    trace(json!({}), &["--live", "5011"], 64);
    trace(json!({}), &["--route", "/orders"], 64);
}

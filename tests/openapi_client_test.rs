//! Exercise the generated module in the same VM as a consuming project.
use serde_json::{json, Value};
use std::fs;
use std::path::Path;
use std::process::{Command, Output};

type Test = Result<(), Box<dyn std::error::Error>>;

fn run(root: &Path, args: &[&str]) -> std::io::Result<Output> {
    Command::new(env!("CARGO_BIN_EXE_soli"))
        .current_dir(root)
        .env("SOLI_NO_PIN", "1")
        .args(args)
        .output()
}

fn spec() -> Value {
    json!({"openapi":"3.1.0","paths":{"/items/{id}":{
        "parameters":[{"$ref":"#/components/parameters/id"},{"in":"query","name":"enabled","required":true}],
        "post":{"operationId":"save_item","parameters":[
            {"in":"query","name":"enabled","schema":{"type":"boolean"}},
            {"in":"query","name":"tags","schema":{"type":"array","items":{"type":"string"}}},
            {"in":"header","name":"X-Org","required":true,"schema":{"type":"string"}}
        ],"requestBody":{"$ref":"#/components/requestBodies/payload"},"responses":{"204":{"description":"OK"}}}
    }},"components":{"parameters":{"id":{"name":"id","in":"path","required":true,"schema":{"type":"string"}}},
        "requestBodies":{"payload":{"required":true,"content":{"application/json":{"schema":{"type":"string"}}}}}}})
}

#[test]
fn openapi_generated_client_prepares_requests_and_inherits_parameters() -> Test {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let mut doc = spec();
    doc["paths"]["/odd"] = json!({"get":{"operationId":"a-#{throw_me()}","responses":{}}});
    fs::write(root.join("spec.json"), doc.to_string())?;
    let generated = run(root, &["openapi", "--soli", "spec.json"])?;
    assert!(
        generated.status.success(),
        "{}",
        String::from_utf8_lossy(&generated.stderr)
    );
    fs::write(root.join("client.sl"), generated.stdout)?;
    fs::write(
        root.join("main.sl"),
        r#"import { SoliClient } from "./client"
c = SoliClient.new("https://example.test/api/", {"X-Org": "acme"})
req = c.prepare("save_item", {"path":{"id":"a/b"},"query":{"tags":["a & b","é"],"enabled":false},"body":"ok"})
print(JSON.stringify(req))
"#,
    )?;
    let result = run(root, &["main.sl"])?;
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let req: Value = serde_json::from_slice(&result.stdout)?;
    assert_eq!(
        req["url"],
        "https://example.test/api/items/a%2Fb?enabled=false&tags=a%20%26%20b&tags=%C3%A9"
    );
    assert_eq!(req["method"], "POST");
    assert_eq!(req["headers"]["X-Org"], "acme");
    assert_eq!(req["headers"]["Content-Type"], "application/json");
    assert_eq!(req["body"], "\"ok\"");
    let ts = run(root, &["openapi", "--typescript", "spec.json"])?;
    let text = String::from_utf8(ts.stdout)?;
    assert!(
        text.contains("path: { \"id\": string;")
            && text.contains("\"enabled\"?: boolean;")
            && text.contains("query.append(\"tags\"")
            && text.contains("body: string;"),
        "{text}"
    );
    let mut changed = doc.clone();
    changed["paths"]["/items/{id}"]["post"]["parameters"][1]["explode"] = json!(false);
    fs::write(root.join("changed.json"), changed.to_string())?;
    let check = run(root, &["openapi", "--check", "spec.json", "changed.json"])?;
    assert_eq!(check.status.code(), Some(1));
    doc["components"]["parameters"]["id"]["schema"]["type"] = json!("integer");
    fs::write(root.join("changed.json"), doc.to_string())?;
    let check = run(root, &["openapi", "--check", "spec.json", "changed.json"])?;
    assert_eq!(check.status.code(), Some(1));
    assert!(String::from_utf8(check.stderr)?.contains("parameters"));
    Ok(())
}

#[test]
fn openapi_invalid_metadata_never_produces_a_partial_client() -> Test {
    let dir = tempfile::tempdir()?;
    for (pointer, value) in [
        (
            "/components/parameters/id",
            json!({"$ref":"#/components/parameters/id"}),
        ),
        (
            "/components/parameters/id",
            json!({"$ref":"https://example.test/item"}),
        ),
        ("/paths/~1items~1{id}/parameters", json!([])),
        (
            "/components/requestBodies/payload/content",
            json!({"text/plain":{}}),
        ),
        ("/paths/~1items~1{id}/post/parameters/1/in", json!("cookie")),
    ] {
        let mut doc = spec();
        *doc.pointer_mut(pointer).ok_or("bad fixture")? = value;
        fs::write(dir.path().join("spec.json"), doc.to_string())?;
        let output = run(dir.path(), &["openapi", "--soli", "spec.json"])?;
        assert_eq!(output.status.code(), Some(1), "{doc}");
        assert!(output.stdout.is_empty());
    }
    Ok(())
}

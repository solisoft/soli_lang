//! Project the redacted CI report into SARIF. Never embed raw tool output,
//! source snippets, application logs or checkout paths.
use super::*;
use solilang::error::codes;
use std::collections::BTreeMap;

fn location(d: &Value) -> Option<Value> {
    let file = d["file"].as_str()?.replace('\\', "/");
    if file.contains(':') || file.split('/').any(|p| matches!(p, "" | "." | "..")) {
        return None;
    }
    let uri = file
        .split('/')
        .map(urlencoding::encode)
        .collect::<Vec<_>>()
        .join("/");
    let mut physical = json!({"artifactLocation":{"uri":uri}});
    if let Some(line) = d["line"].as_u64().filter(|n| *n > 0) {
        physical["region"] = json!({"startLine":line});
        if let Some(col) = d["column"].as_u64().filter(|n| *n > 0) {
            physical["region"]["startColumn"] = json!(col);
        }
    }
    Some(json!({"physicalLocation":physical}))
}

pub(super) fn description(id: &str) -> String {
    if id == "format" {
        return "Run soli fmt to format this file.".into();
    }
    if let Some(code) = codes::by_code(id) {
        return format!("{} (soli explain {id})", code.title);
    }
    if let Some(rule) = codes::lint_rule(id) {
        return rule.summary.into();
    }
    format!("Soli diagnostic {id}")
}

pub(super) fn render(report: &Value) -> Value {
    let mut rules = BTreeMap::new();
    let mut results = Vec::new();
    let mut notifications = Vec::new();
    for d in report["diagnostics"].as_array().into_iter().flatten() {
        let id = d["code"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or("soli/diagnostic");
        let text = description(id);
        let level = match d["severity"].as_str() {
            Some("warning") => "warning",
            Some("info" | "note") => "note",
            _ => "error",
        };
        let Some(primary) = location(d) else {
            notifications.push(json!({"level":level,"message":{"text":text}}));
            continue;
        };
        rules
            .entry(id)
            .or_insert_with(|| json!({"id":id,"shortDescription":{"text":text}}));
        let mut result = json!({"ruleId":id,"message":{"text":text},"level":level,
            "locations":[primary],"properties":{"existing":d["existing"]==true}});
        let related: Vec<_> = d["related"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(location)
            .collect();
        if !related.is_empty() {
            result["relatedLocations"] = json!(related);
        }
        results.push(result);
    }
    for step in report["steps"].as_array().into_iter().flatten() {
        if step["status"] == "passed" || step["status"] == "skipped" {
            continue;
        }
        let id = step["id"].as_str().unwrap_or("ci");
        let status = step["status"].as_str().unwrap_or("incomplete");
        let mut text = format!("Soli {id} {status}");
        if let Some(reason) = step["reason"].as_str() {
            text.push_str(&format!(" ({reason})"));
        }
        notifications.push(json!({"level":"error","message":{"text":text}}));
    }
    if let Some(reason) = report["reason"].as_str() {
        notifications.push(
            json!({"level":"error","message":{"text":format!("Soli CI incomplete ({reason})")}}),
        );
    }
    let exit = report["exit"].as_i64().unwrap_or(2);
    json!({
        "$schema":"https://json.schemastore.org/sarif-2.1.0.json","version":"2.1.0",
        "runs":[{
            "tool":{"driver":{"name":"Soli CI","version":env!("CARGO_PKG_VERSION"),
                "rules":rules.into_values().collect::<Vec<_>>()}},
            "columnKind":"unicodeCodePoints",
            "invocations":[{"executionSuccessful":exit!=2,"exitCode":exit,
                "toolExecutionNotifications":notifications}],
            "properties":{"status":report["status"],"selection":report["selection"],"profile":report["profile"]},
            "results":results
        }]
    })
}

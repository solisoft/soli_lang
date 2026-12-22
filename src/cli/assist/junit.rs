//! One suite per spec, plus CI failures that have no matching test result.
use serde_json::Value;
use solilang::interpreter::builtins::test_report::xml_escape;
use std::collections::BTreeMap;

#[derive(Default)]
struct Suite {
    tests: usize,
    failures: usize,
    errors: usize,
    skipped: usize,
    seconds: f64,
    body: String,
}

impl Suite {
    fn counts(&self) -> String {
        format!(
            r#"tests="{}" failures="{}" errors="{}" skipped="{}" time="{:.6}""#,
            self.tests, self.failures, self.errors, self.skipped, self.seconds
        )
    }

    fn case(
        &mut self,
        class: &str,
        name: &str,
        file: Option<&str>,
        seconds: f64,
        status: &str,
        message: &str,
    ) {
        self.tests += 1;
        self.seconds += seconds;
        self.body.push_str(&format!(
            r#"    <testcase classname="{}" name="{}" time="{seconds:.6}""#,
            xml_escape(class),
            xml_escape(name)
        ));
        if let Some(file) = file {
            self.body
                .push_str(&format!(r#" file="{}""#, xml_escape(file)));
        }
        self.body.push('>');
        let tag = match status {
            "failed" => {
                self.failures += 1;
                Some("failure")
            }
            "skipped" => {
                self.skipped += 1;
                Some("skipped")
            }
            "passed" => None,
            _ => {
                self.errors += 1;
                Some("error")
            }
        };
        if let Some(tag) = tag {
            // Some readers use the attribute, GitLab displays the element text.
            let message = xml_escape(message);
            self.body
                .push_str(&format!(r#"<{tag} message="{message}">{message}</{tag}>"#));
        }
        self.body.push_str("</testcase>\n");
    }
}

pub(super) fn render(report: &Value) -> String {
    let mut suites = BTreeMap::<&str, Suite>::new();
    let mut checks = Suite::default();
    for step in report["steps"].as_array().into_iter().flatten() {
        let id = step["id"].as_str().unwrap_or("ci");
        let status = step["status"].as_str().unwrap_or("incomplete");
        let mut test_failed = false;
        for case in step["counts"]["cases"].as_array().into_iter().flatten() {
            let file = case["file"].as_str().unwrap_or("tests");
            let name = case["name"].as_str().unwrap_or("test");
            let class = match case["class"].as_str() {
                Some(s) if !s.is_empty() => format!("{file} › {s}"),
                _ => file.to_string(),
            };
            let outcome = case["status"].as_str().unwrap_or("incomplete");
            test_failed |= outcome == "failed";
            suites.entry(file).or_default().case(
                &class,
                name,
                Some(file),
                case["ms"].as_f64().unwrap_or_default() / 1000.0,
                outcome,
                match outcome {
                    "failed" => "Test failed. Run soli test locally for details.",
                    "skipped" => "Test skipped or pending",
                    _ => outcome,
                },
            );
        }
        if (status == "passed" && id != "mutation") || (status == "failed" && test_failed) {
            continue;
        }
        // A test gate is distinct from the assertions. Avoid counting test durations twice.
        let seconds = if id == "test" {
            0.0
        } else {
            step["elapsed_ms"].as_f64().unwrap_or_default() / 1000.0
        };
        let fallback = format!("Soli {id} {status}");
        checks.case(
            "Soli CI",
            id,
            None,
            seconds,
            status,
            step["reason"].as_str().unwrap_or(&fallback),
        );
    }
    if let Some(reason) = report["reason"].as_str() {
        checks.case("Soli CI", "ci", None, 0.0, "incomplete", reason);
    }
    if checks.tests > 0 {
        suites.insert("Soli CI", checks);
    }
    let mut total = Suite::default();
    for (name, suite) in suites {
        total.tests += suite.tests;
        total.failures += suite.failures;
        total.errors += suite.errors;
        total.skipped += suite.skipped;
        total.seconds += suite.seconds;
        total.body.push_str(&format!(
            "  <testsuite name=\"{}\" {}>\n",
            xml_escape(name),
            suite.counts()
        ));
        total.body.push_str(&suite.body);
        total.body.push_str("  </testsuite>\n");
    }
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<testsuites {}>\n{}</testsuites>\n",
        total.counts(),
        total.body
    )
}

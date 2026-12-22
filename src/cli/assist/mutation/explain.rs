//! Attribute detections to observed failed cases, never to static call sites.
use super::*;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use solilang::ast::expr::Argument;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Case {
    id: String,
    file: String,
    number: usize,
    line: Option<u32>,
    assertions: u64,
    ambiguous: bool,
}

impl Case {
    pub fn valid(&self) -> bool {
        self.id.len() == 64
            && self.id.bytes().all(|b| b.is_ascii_hexdigit())
            && self.number > 0
            && valid_path(&self.file)
    }

    fn location(&self) -> Value {
        json!({"file":self.file,"number":self.number,"line":self.line,"assertions":(!self.ambiguous).then_some(self.assertions)})
    }
}

fn valid_path(file: &str) -> bool {
    let path = Path::new(file);
    !file.is_empty()
        && path
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)))
        && allowed(path)
}

fn id(case: &Value) -> String {
    format!(
        "{:x}",
        Sha256::digest(json!([case["file"], case["class"], case["name"]]).to_string())
    )
}

// Only a unique literal declaration in this file can supply a source line.
fn lines(path: &Path) -> BTreeMap<String, Option<u32>> {
    let mut result = BTreeMap::new();
    if let Some(program) = fs::read_to_string(path)
        .ok()
        .and_then(|s| solilang::parse(&s).ok())
    {
        walk::walk_program(&program, &mut |_| {}, &mut |expr| {
            let Some(("test" | "it" | "scenario", args)) = security::bare_call(expr) else {
                return;
            };
            let Some(Argument::Positional(arg)) = args.first() else {
                return;
            };
            if let ExprKind::StringLiteral(name) = &arg.kind {
                result
                    .entry(name.clone())
                    .and_modify(|line| *line = None)
                    .or_insert(Some(expr.span.line));
            }
        });
    }
    result
}

pub(super) type Detectors = BTreeMap<usize, Vec<Case>>;

#[derive(Default)]
pub(super) struct Evidence {
    pub inventory: BTreeMap<String, Case>,
    pub failures: Vec<Vec<Case>>,
}

impl Evidence {
    pub fn collect(&mut self, root: &Path, counts: &Value) {
        let mut current = String::new();
        let mut declarations = BTreeMap::new();
        let mut number = 0;
        for case in counts["cases"].as_array().into_iter().flatten() {
            let Some(path) = case["file"].as_str() else {
                continue;
            };
            let file = path
                .strip_prefix("./")
                .unwrap_or(path)
                .replace(std::path::MAIN_SEPARATOR, "/");
            if !valid_path(&file) {
                continue;
            }
            if current != file {
                current.clone_from(&file);
                declarations = lines(&root.join(&file));
                number = 0;
            }
            number += 1;
            let key = id(case);
            let line = case["name"]
                .as_str()
                .and_then(|n| declarations.get(n))
                .copied()
                .flatten();
            self.inventory
                .entry(key.clone())
                .and_modify(|c| c.ambiguous = true)
                .or_insert(Case {
                    id: key,
                    file,
                    number,
                    line,
                    assertions: case["assertions"].as_u64().unwrap_or_default(),
                    ambiguous: false,
                });
        }
    }

    pub fn detectors(&self) -> Detectors {
        self.failures
            .iter()
            .enumerate()
            .filter(|(_, cases)| !cases.is_empty())
            .map(|(i, cases)| (i, cases.clone()))
            .collect()
    }

    pub fn attach(&self, report: &mut Value, previous: Option<&Detectors>) {
        let compared = report["history"]["latest"]["score_delta_pp"].is_number();
        for (i, row) in report["mutations"]
            .as_array_mut()
            .into_iter()
            .flatten()
            .enumerate()
        {
            if row["status"] == "killed" {
                let cases: Vec<_> = self.failures[i].iter().map(Case::location).collect();
                row["detected_by"] = json!(cases);
                continue;
            }
            if row["status"] != "survived" {
                continue;
            }
            let mut tests = Vec::new();
            let message = if row["new_survivor"] == true {
                if let Some(old) = previous.and_then(|m| m.get(&i)) {
                    for case in old {
                        let mut test = case.location();
                        let (status, detail) = match self.inventory.get(&case.id) {
                            _ if case.ambiguous => (
                                "ambiguous",
                                "Duplicate reference identities prevent a unique match.",
                            ),
                            None => (
                                "not_found",
                                "No matching test ran. Check for a removal, move or rename.",
                            ),
                            Some(now) if now.ambiguous => {
                                ("ambiguous", "Multiple current tests share this identity.")
                            }
                            Some(now) => {
                                test["current"] = now.location();
                                if now.assertions < case.assertions {
                                    ("fewer_assertions","The matching test now passes the mutation and ran fewer assertions on unmodified code.")
                                } else {
                                    ("passed","The matching test now passes the mutation. Check its inputs and assertions.")
                                }
                            }
                        };
                        test["status"] = json!(status);
                        test["message"] = json!(detail);
                        tests.push(test);
                    }
                    "These reference tests failed on this mutation."
                } else {
                    "The reference detected this mutation but has no test details. Use --baseline REF or record with --explain."
                }
            } else if row["baseline_status"] == "survived" || compared {
                "Both suites passed this mutation. Check the suggested case."
            } else {
                "No current test failed on this mutation. No comparable reference is available."
            };
            row["explanation"] = json!({"message":message,"tests":tests});
        }
    }
}

pub(super) fn failed(counts: &Value, inventory: &BTreeMap<String, Case>) -> Vec<Case> {
    let mut failures = Vec::new();
    let mut numbers = BTreeMap::new();
    for case in counts["cases"].as_array().into_iter().flatten() {
        let number = numbers.entry(case["file"].as_str()).or_insert(0usize);
        *number += 1;
        if case["status"] != "failed" {
            continue;
        }
        if let Some(mut found) = inventory.get(&id(case)).cloned() {
            if found.ambiguous {
                // Use the failing occurrence, not the first matching identity.
                found.number = *number;
                found.line = None;
            }
            failures.push(found);
        }
    }
    failures
}

pub(super) fn display(row: &Value) {
    for case in row["detected_by"].as_array().into_iter().flatten() {
        println!("  Detected by {}", location(case));
    }
    let explanation = &row["explanation"];
    if let Some(message) = explanation["message"].as_str() {
        println!("  {message}");
        for test in explanation["tests"].as_array().into_iter().flatten() {
            println!(
                "    {}  {}",
                location(test),
                test["message"].as_str().unwrap_or_default()
            );
            if let Some(now) = test.get("current") {
                println!(
                    "    Current {}  (assertions {} → {})",
                    location(now),
                    test["assertions"],
                    now["assertions"]
                );
            }
        }
    }
}

fn location(case: &Value) -> String {
    match case["line"].as_u64() {
        Some(line) => format!("{}:{line}", case["file"]),
        None => format!("{} test #{}", case["file"], case["number"]),
    }
}

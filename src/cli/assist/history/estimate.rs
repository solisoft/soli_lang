//! Read-only estimates from recent successful runs. Old records have only test timings.
use super::*;

#[derive(Serialize, Deserialize)]
pub(super) struct Timing {
    profile: String,
    fixes: bool,
    mutation_key: Option<String>,
    steps_ms: BTreeMap<String, u64>,
}

fn mutation_key(report: &Value, config: Option<&mutation::ci::Config>) -> Result<Option<String>> {
    let Some(config) = config else {
        return Ok(None);
    };
    let step = report["steps"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|step| step["id"] == "mutation")
        .ok_or("invalid_mutation_report")?;
    // Avoid persisting Git arguments or mutation sources in history.
    let bytes = serde_json::to_vec(&(
        config,
        &step["selected"],
        &report["test_plan"]["summary"]["eligible_files"],
    ))
    .map_err(redact("invalid_mutation_report"))?;
    Ok(Some(format!("{:x}", Sha256::digest(bytes))))
}

impl Timing {
    pub(super) fn capture(report: &Value, mutation: Option<&mutation::ci::Config>) -> Result<Self> {
        let steps_ms = report["steps"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|s| s["status"] == "passed" && s["id"] != "test")
            .filter_map(|s| Some((s["id"].as_str()?.to_owned(), s["elapsed_ms"].as_u64()?)))
            .collect();
        Ok(Self {
            profile: report["profile"].as_str().unwrap_or_default().into(),
            fixes: report.get("fixes").is_some(),
            mutation_key: mutation_key(report, mutation)?,
            steps_ms,
        })
    }
}

fn summary(values: impl Iterator<Item = u64>) -> Value {
    let mut times: Vec<_> = values.take(WINDOW).collect();
    let n = times.len();
    if n == 0 {
        return json!({"median_ms":null,"samples":0,"confidence":"unavailable"});
    }
    times.sort_unstable();
    let low = times[(n - 1) / 2];
    let median = low + (times[n / 2] - low) / 2;
    let spread = times[n - 1] - times[0];
    let confidence = if n < MIN_SAMPLES || spread > median {
        "low"
    } else if n >= 5 && spread <= median / 2 {
        "high"
    } else {
        "medium"
    };
    json!({"median_ms":median,"samples":n,"confidence":confidence,"min_ms":times[0],"max_ms":times[n-1]})
}

impl History {
    pub(in crate::cli::assist) fn estimate(
        &self,
        report: &mut Value,
        mutation: Option<&mutation::ci::Config>,
    ) -> Result<()> {
        let key = plan_key(report);
        let mutation = mutation_key(report, mutation)?;
        let verified = self.runs.iter().filter(|r| r.status == "verified");
        let matches_plan = |r: &Run| r.plan == key && r.selection == report["selection"];
        let matching = verified.clone().filter_map(|r| {
            let timing = r.timing.as_ref()?;
            (timing.profile == report["profile"] && !timing.fixes).then_some((r, timing))
        });
        let total = summary(
            matching
                .clone()
                .filter(|(r, t)| matches_plan(r) && t.mutation_key == mutation)
                .map(|(r, _)| r.elapsed_ms),
        );
        let mut steps = json!({});
        for step in report["steps"].as_array().into_iter().flatten() {
            let Some(id) = step["id"].as_str() else {
                continue;
            };
            if step["status"] == "skipped" {
                steps[id] = json!({"median_ms":null,"samples":0,"confidence":"skipped"});
            } else if id == "test" {
                let mut test = summary(
                    matching
                        .clone()
                        .filter(|(r, _)| matches_plan(r))
                        .filter_map(|(r, _)| r.test_ms),
                );
                if test["samples"] == 0 {
                    test = summary(
                        verified
                            .clone()
                            .filter(|r| r.timing.is_none() && matches_plan(r))
                            .filter_map(|r| r.test_ms),
                    );
                    if test["samples"] != 0 {
                        test["legacy"] = json!(true);
                        test["confidence"] = json!("low");
                    }
                }
                steps[id] = test;
            } else {
                steps[id] = summary(
                    matching
                        .clone()
                        .filter(|(_, t)| id != "mutation" || t.mutation_key == mutation)
                        .filter_map(|(_, t)| t.steps_ms.get(id).copied()),
                );
            }
        }
        report["estimate"] = json!({"method":"median","total":total,"steps":steps});
        Ok(())
    }
}

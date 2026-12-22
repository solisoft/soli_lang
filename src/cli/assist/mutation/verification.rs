//! Run each generated assertion alone against the original and the survivor.
use super::*;
use std::io::Write;

pub(super) struct Probe<'a> {
    file: String,
    assertion: &'a str,
}

impl Probe<'_> {
    pub(super) fn write(&self, root: &Path) -> Result<Value> {
        fs::create_dir_all(root.join("tests")).map_err(redact("probe_write_failed"))?;
        let mut file =
            fs::File::create_new(root.join(&self.file)).map_err(redact("probe_write_failed"))?;
        writeln!(file, "describe(\"Soli mutation\") do\n  test(\"suggested assertion\") do\n    {}\n  end\nend", self.assertion)
            .map_err(redact("probe_write_failed"))?;
        Ok(json!({"test_files":[self.file]}))
    }
}

fn check(
    root: &Path,
    change: &Mutation,
    assertion: &str,
    timeout: Duration,
    budget: budget::Budget,
) -> Result<Value> {
    let probe = Probe {
        file: format!(
            "tests/soli_mutation_{}_spec.sl",
            uuid::Uuid::new_v4().simple()
        ),
        assertion,
    };
    let original = isolated_suite(root, None, Some(timeout), Some(&probe), budget)?;
    let counts = &original["counts"];
    let expected = identities(counts)?;
    if expected.len() != 1 || counts["cases"][0]["name"] != "suggested assertion" {
        return Err("unexpected_probe_inventory");
    }
    match classify(&original, &expected)? {
        "killed" => return Ok(json!({"status":"rejected","reason":"original_failed"})),
        _ if counts["assertions"] != 1 => return Err("unexpected_assertion_count"),
        _ => {}
    }
    let mutant = isolated_suite(root, Some(change), Some(timeout), Some(&probe), budget)?;
    Ok(if classify(&mutant, &expected)? == "killed" {
        json!({"status":"verified"})
    } else {
        json!({"status":"rejected","reason":"mutant_passed"})
    })
}

pub(super) fn run(
    root: &Path,
    plan: &[Mutation],
    rows: &mut [Value],
    timeout: Duration,
    options: Options<'_>,
) -> Result<Value> {
    if let Some(session) = options.resume {
        session.restore_checks(rows)?;
    }
    let tasks = plan
        .iter()
        .zip(rows.iter_mut())
        .filter(|(_, r)| r["status"] == "survived" && r["suggestion"]["verification"].is_null())
        .collect();
    parallel(tasks, options, |(change, row)| {
        let hint = &mut row["suggestion"];
        hint["verification"] = match hint["assertion"].as_str() {
            Some(assertion) => check(root, change, assertion, timeout, options.budget)
                .unwrap_or_else(|reason| json!({"status":"inconclusive","reason":reason})),
            None => json!({"status":"skipped","reason":"no_assertion"}),
        };
    })?;
    if let Some(session) = options.resume {
        session.save_checks(rows)?;
    }
    if verify::interrupted() {
        return Err("interrupted");
    }
    if options.budget.expired() {
        for row in rows
            .iter_mut()
            .filter(|r| r["status"] == "survived" && r["suggestion"]["verification"].is_null())
        {
            row["suggestion"]["verification"] =
                json!({"status":"skipped","reason":"budget_exhausted"});
        }
    }
    let mut summary = json!({});
    for status in ["verified", "rejected", "inconclusive", "skipped"] {
        summary[status] = json!(rows
            .iter()
            .filter(|row| row["suggestion"]["verification"]["status"] == status)
            .count());
    }
    Ok(summary)
}

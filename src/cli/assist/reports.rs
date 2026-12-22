//! Publish the three views of one completed CI run.
use super::*;
use std::{fs, io::Write};

const FILES: [&str; 3] = ["report.json", "soli.sarif", "junit.xml"];

// Check every destination before edits and again after running application code.
pub(super) fn validate(dir: &Path) -> Result<()> {
    validate_files(dir, &FILES)
}

pub(super) fn validate_files(dir: &Path, names: &[&str]) -> Result<()> {
    for parent in dir.ancestors().filter(|p| !p.as_os_str().is_empty()) {
        if parent.is_symlink()
            || (parent.try_exists().map_err(redact("invalid_report_dir"))? && !parent.is_dir())
        {
            return Err("invalid_report_dir");
        }
    }
    for name in names {
        let path = dir.join(name);
        if path.is_symlink()
            || (path.try_exists().map_err(redact("invalid_report_dir"))? && !path.is_file())
        {
            return Err("invalid_report_dir");
        }
    }
    Ok(())
}

pub(super) fn publish(dir: &Path, report: &mut Value) -> Result<String> {
    let xml = junit::render(report);
    strip_cases(report);
    validate(dir)?;
    fs::create_dir_all(dir).map_err(redact("report_write_failed"))?;
    let mut pending = Vec::new();
    let json = format!("{report}\n");
    let sarif = format!("{}\n", sarif::render(report));
    for (name, text) in FILES
        .into_iter()
        .zip([json.as_str(), sarif.as_str(), xml.as_str()])
    {
        let mut file =
            tempfile::NamedTempFile::new_in(dir).map_err(redact("report_write_failed"))?;
        file.write_all(text.as_bytes())
            .map_err(redact("report_write_failed"))?;
        pending.push((file, dir.join(name)));
    }
    for (file, path) in pending {
        file.persist(path).map_err(redact("report_write_failed"))?;
    }
    Ok(xml)
}

pub(super) fn strip_cases(report: &mut Value) {
    // Keep individual test identities out of JSON and SARIF.
    for step in report["steps"].as_array_mut().into_iter().flatten() {
        if let Some(counts) = step.get_mut("counts").and_then(Value::as_object_mut) {
            counts.remove("cases");
        }
    }
}

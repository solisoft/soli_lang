//! Single-file offline report. Project data never enters executable markup.
use super::*;
use std::io::Write;

const NAME: &str = "soli-mutation.html";
const HISTORY: &str = "soli-mutation-history.html";
const WRITE: &str = "report_write_failed";

pub(super) fn validate() -> Result<()> {
    reports::validate_files(Path::new("tmp"), &[NAME])
}

pub(super) fn publish(report: &Value) -> Result<String> {
    let name = if report["scope"] == "mutation_history" {
        HISTORY
    } else {
        NAME
    };
    reports::validate_files(Path::new("tmp"), &[name])?;
    fs::create_dir_all("tmp").map_err(redact(WRITE))?;
    let mut file = tempfile::NamedTempFile::new_in("tmp").map_err(redact(WRITE))?;
    // Escape the opening angle bracket even inside JSON strings so a filename
    // cannot terminate the inert script element.
    let data = report.to_string().replace('<', "\\u003c");
    let scripts = format!(
        r#"<script type="application/json" id="data">{data}</script>
<script>{}</script>"#,
        include_str!("report.js")
    );
    let page = include_str!("report.html").replacen("{{SCRIPTS}}", &scripts, 1);
    file.write_all(page.as_bytes()).map_err(redact(WRITE))?;
    file.flush().map_err(redact(WRITE))?;
    let path = format!("tmp/{name}");
    file.persist(&path).map_err(redact(WRITE))?;
    Ok(path)
}

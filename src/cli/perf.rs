//! Inspect an existing dev request without replaying it or printing binds.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use solilang::dev_agent::{discovery, http::DevClient};
use std::time::Duration;

#[derive(Default)]
pub struct Options {
    pub route: Option<String>,
    pub compare: Option<String>,
    pub ci: bool,
    pub json: bool,
}

#[derive(Serialize, Deserialize)]
struct Report {
    method: String,
    path: String,
    status: u16,
    elapsed_us: u64,
    query_count: usize,
    db_us: u64,
    view_us: u64,
    middleware_us: u64,
    http_us: u64,
    kv_us: u64,
    n_plus_one_groups: usize,
    overlapping_groups: usize,
}

#[derive(Serialize)]
struct Delta {
    elapsed_us: i128,
    query_count: i128,
}

impl Report {
    fn compare(&self, before: &Self) -> Result<Delta, String> {
        if self.method != before.method || self.path != before.path || self.status != before.status
        {
            return Err("baseline must match the method, path and response status".into());
        }
        Ok(Delta {
            elapsed_us: i128::from(self.elapsed_us) - i128::from(before.elapsed_us),
            query_count: self.query_count as i128 - before.query_count as i128,
        })
    }

    fn print(&self, delta: Option<&Delta>) {
        println!(
            "{} {}   HTTP {}   {:.3} ms",
            self.method,
            self.path,
            self.status,
            self.elapsed_us as f64 / 1000.
        );
        for (name, us) in [
            ("Database", self.db_us),
            ("Views", self.view_us),
            ("Middleware", self.middleware_us),
            ("HTTP", self.http_us),
            ("KV", self.kv_us),
        ] {
            println!("  {name:<12} {:>9.3} ms", us as f64 / 1000.);
        }
        println!(
            "Queries  {}    N+1 groups  {}    Possible redundant read groups  {}",
            self.query_count, self.n_plus_one_groups, self.overlapping_groups
        );
        if self.overlapping_groups > 0 {
            println!("Check the DB panel for repeated reads. Verify ordering and freshness before sharing results.");
        } else if self.n_plus_one_groups > 0 {
            println!("Check the DB panel for loops. Consider includes for related models.");
        }
        if let Some(delta) = delta {
            println!(
                "Change  {:+.3} ms    Query count  {:+}",
                delta.elapsed_us as f64 / 1000.,
                delta.query_count
            );
        }
    }
}

fn get(client: &DevClient, path: &str) -> Result<Value, String> {
    let response = client.get(path)?;
    if response.status != 200 {
        return Err(format!(
            "dev server returned HTTP {} while reading request history",
            response.status
        ));
    }
    serde_json::from_slice(&response.body).map_err(|e| e.to_string())
}

fn inspect(options: &Options) -> Result<bool, String> {
    let dir = std::env::current_dir().map_err(|e| e.to_string())?;
    let info = discovery::read(&dir)?;
    let client = DevClient {
        port: info.port,
        dev_token: None,
        timeout: Duration::from_secs(5),
    };
    let list = get(&client, "/__solidev/requests")?;
    let request = list["requests"]
        .as_array()
        .ok_or("invalid dev request list")?
        .iter()
        .find(|row| {
            options.route.as_ref().is_none_or(|target| {
                row["path"] == target.as_str() || row["route"] == target.as_str()
            })
        })
        .ok_or("no matching request in the dev buffer; visit the route first")?;
    let id = request["id"].as_str().ok_or("missing request id")?;
    let detail = get(
        &client,
        &format!("/__solidev/requests/{}", urlencoding::encode(id)),
    )?;
    let report: Report = serde_json::from_value(detail["performance"].clone()).map_err(|error| {
        format!("invalid performance data ({error}). Restart the dev server with this version of Soli")
    })?;
    let delta = options
        .compare
        .as_ref()
        .map(|file| {
            let bytes = std::fs::read(file).map_err(|e| format!("{file}: {e}"))?;
            let before =
                serde_json::from_slice(&bytes).map_err(|e| format!("invalid baseline: {e}"))?;
            report.compare(&before)
        })
        .transpose()?;
    if options.json {
        let mut output = serde_json::to_value(&report).map_err(|e| e.to_string())?;
        if let Some(change) = &delta {
            output["change"] = serde_json::to_value(change).map_err(|e| e.to_string())?;
        }
        println!("{output}");
    } else {
        report.print(delta.as_ref());
    }
    Ok(options.ci
        && (report.status >= 400
            || report.n_plus_one_groups > 0
            || report.overlapping_groups > 0
            || delta.is_some_and(|d| d.query_count > 0)))
}

pub(super) fn run(options: &Options) {
    match inspect(options) {
        Ok(false) => (),
        Ok(true) => std::process::exit(1),
        Err(error) => {
            eprintln!("soli perf: {error}");
            std::process::exit(1);
        }
    }
}

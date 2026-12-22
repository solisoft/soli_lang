//! Low-cardinality HTTP client metrics. Only configured aliases leave this
//! module. Request URLs, response text and circuit names never become tags.
use crate::metrics::{metrics_enabled, ClientPhase, Metrics};
use std::collections::HashMap;
use std::sync::OnceLock;
use web_time::Instant;

type Dependencies = HashMap<url::Origin, String>;

fn parse_dependencies(raw: &str) -> Dependencies {
    let mut names = Dependencies::new();
    for entry in raw.split(',').take(32) {
        let Some((name, origin)) = entry.split_once('=') else {
            continue;
        };
        let name = name.trim();
        if name.is_empty()
            || name.len() > 48
            || name == "other"
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        {
            continue;
        }
        let Ok(url) = reqwest::Url::parse(origin.trim()) else {
            continue;
        };
        if !matches!(url.scheme(), "http" | "https")
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || url.path() != "/"
        {
            continue;
        }
        names.insert(url.origin(), name.to_owned());
    }
    names
}

fn dependency<'a>(names: &'a Dependencies, raw: &str) -> &'a str {
    if names.is_empty() {
        return "other";
    }
    reqwest::Url::parse(raw)
        .ok()
        .and_then(|url| names.get(&url.origin()))
        .map_or("other", String::as_str)
}

/// The same safe origin alias is used for metrics and offline trace reports.
pub fn dependency_name(url: &str) -> &'static str {
    static NAMES: OnceLock<Dependencies> = OnceLock::new();
    let names = NAMES.get_or_init(|| {
        parse_dependencies(&crate::platform::env::var("SOLI_HTTP_DEPENDENCIES").unwrap_or_default())
    });
    dependency(names, url)
}

pub(super) fn status_outcome(status: reqwest::StatusCode) -> &'static str {
    match status.as_u16() {
        429 => "429",
        100..=199 => "1xx",
        200..=299 => "2xx",
        300..=399 => "3xx",
        400..=499 => "4xx",
        500..=599 => "5xx",
        _ => "other",
    }
}

/// A dropped send is a real attempt too (outer deadline or stream cancel).
pub(super) struct Timer<'a> {
    phase: ClientPhase,
    method: &'a str,
    sample: Option<(Instant, &'static str)>,
    pub outcome: &'static str,
}

impl<'a> Timer<'a> {
    pub fn start(phase: ClientPhase, method: &'a str, url: &str) -> Self {
        let sample = metrics_enabled().then(|| (Instant::now(), dependency_name(url)));
        Self {
            phase,
            method,
            sample,
            outcome: "cancelled",
        }
    }
}

impl Drop for Timer<'_> {
    fn drop(&mut self) {
        if let Some((start, name)) = self.sample {
            Metrics::global().record_http_client(
                self.phase,
                name,
                self.method,
                self.outcome,
                start.elapsed(),
            );
        }
    }
}

pub(super) trait MeasuredSend {
    async fn send_measured(self, method: &str, url: &str) -> reqwest::Result<reqwest::Response>;
}

impl MeasuredSend for reqwest::RequestBuilder {
    async fn send_measured(self, method: &str, url: &str) -> reqwest::Result<reqwest::Response> {
        let mut timer = Timer::start(ClientPhase::Attempt, method, url);
        let result = self.send().await;
        timer.outcome = match &result {
            Ok(response) => status_outcome(response.status()),
            Err(e) if e.is_timeout() => "timeout",
            #[cfg(not(target_arch = "wasm32"))]
            Err(e) if e.is_connect() => "connect_error",
            // ignored: a metric label; the caller gets the error
            Err(_) => "error",
        };
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_exact_origins_get_a_stable_alias() {
        let names =
            parse_dependencies("catalog=https://EXAMPLE.com:443, dev=http://localhost:3000/");
        assert_eq!(
            dependency(
                &names,
                "https://user:pass@example.com/orders/123?token=secret"
            ),
            "catalog"
        );
        assert_eq!(dependency(&names, "http://localhost:3000/api"), "dev");
        for raw in [
            "https://example.com:8443",
            "http://example.com",
            "https://example.com.evil",
            "https://example.com@evil.test/",
            "garbage",
        ] {
            assert_eq!(dependency(&names, raw), "other");
        }
    }

    #[test]
    fn invalid_config_and_excess_entries_cannot_create_series() {
        assert!(parse_dependencies("x=y,tag:1=https://a,foo=http://a/path,bar=https://user:pass@a,api=https://a?b,abc=file:///").is_empty());
        let raw = (0..100)
            .map(|i| format!("name{i}=https://host{i}.test"))
            .collect::<Vec<_>>()
            .join(",");
        assert_eq!(parse_dependencies(&raw).len(), 32);
    }
}

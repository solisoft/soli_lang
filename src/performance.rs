//! Request performance is measured on the worker that owns the query log.
//! Only the allow-listed projection below crosses into a test report. Never
//! serialize LoggedQuery (statement text, binds and tenant reasons are private).
use crate::interpreter::builtins::model::query_log::{self, LoggedQuery};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::sync::OnceLock;

mod runner;
pub(crate) use runner::{assert_under, receive, request_override};
pub use runner::{finish, start, Options};

/// Shared with the older HTTP probe in `soli quality --bench`.
#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub url: String,
    pub samples: Option<usize>,
    pub max_p95_ms: Option<f64>,
    pub max_p99_ms: Option<f64>,
    pub max_rss_mb: Option<f64>,
    pub max_cpu_percent: Option<f64>,
    pub max_regression_percent: Option<f64>,
    #[serde(default)]
    pub endpoints: BTreeMap<String, Limits>,
    #[serde(flatten)]
    pub limits: Limits,
}

#[derive(Default, Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    pub max_queries: Option<u64>,
    pub max_documents_loaded: Option<u64>,
    pub max_documents_instantiated: Option<u64>,
    pub max_documents_scanned: Option<u64>,
    pub max_db_bytes: Option<u64>,
    pub max_db_time_ms: Option<u64>,
    pub slow_query_ms: Option<u64>,
    pub slow_request_ms: Option<u64>,
}

impl Limits {
    fn overlay(&mut self, other: &Self) {
        macro_rules! merge {
            ($($key:ident),*) => { $(self.$key = other.$key.or(self.$key);)* };
        }
        merge!(
            max_queries,
            max_documents_loaded,
            max_documents_instantiated,
            max_documents_scanned,
            max_db_bytes,
            max_db_time_ms,
            slow_query_ms,
            slow_request_ms
        );
    }
}

impl Config {
    #[cfg(not(target_arch = "wasm32"))]
    pub fn load(root: &std::path::Path) -> Result<Self, String> {
        #[derive(Deserialize)]
        struct Project {
            #[serde(default)]
            performance: Config,
        }
        let text = match std::fs::read_to_string(root.join("soli.toml")) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e.to_string()),
        };
        toml::from_str::<Project>(&text)
            .map(|p| p.performance)
            .map_err(|e| format!("soli.toml [performance] {e}"))
    }

    fn for_request(&self, endpoint: &str, overrides: Option<&Limits>) -> Limits {
        let mut limits = self.limits.clone();
        if let Some(local) = self.endpoints.get(endpoint) {
            limits.overlay(local);
        }
        if let Some(local) = overrides {
            limits.overlay(local);
        }
        limits
    }
}

static CONFIG: OnceLock<Config> = OnceLock::new();
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn configure(root: &std::path::Path) {
    CONFIG.get_or_init(|| {
        Config::load(root).unwrap_or_else(|e| {
            eprintln!("Performance configuration ignored. {e}");
            Config::default()
        })
    });
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Metrics {
    pub documents_returned: Option<u64>,
    pub documents_scanned: Option<u64>,
    pub db_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub execution_time_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_hit: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub plan: Vec<String>,
}

impl Metrics {
    pub fn rows(n: usize) -> Self {
        Self {
            documents_returned: Some(n as u64),
            ..Self::default()
        }
    }

    // Counters describe the entire statement, on the initial batch only.
    // The transport accumulates actual batch sizes, even on a cache hit.
    pub fn cursor(json: &serde_json::Value, bytes: usize) -> Self {
        let stats = json
            .get("stats")
            .or_else(|| json.pointer("/extra/stats"))
            .unwrap_or(json);
        let plan = stats
            .pointer("/plan/nodes")
            .or_else(|| json.pointer("/plan/nodes"))
            .and_then(|nodes| nodes.as_array())
            .into_iter()
            .flatten()
            .take(32)
            .filter_map(|node| node.get("type")?.as_str())
            .filter(|kind| {
                matches!(
                    *kind,
                    "IndexScan"
                        | "FullScan"
                        | "Filter"
                        | "Sort"
                        | "Limit"
                        | "Return"
                        | "Aggregate"
                        | "Collect"
                        | "Join"
                        | "EnumerateCollectionNode"
                        | "IndexNode"
                        | "FilterNode"
                        | "SortNode"
                        | "LimitNode"
                        | "ReturnNode"
                        | "CollectNode"
                )
            })
            .map(str::to_owned)
            .collect();
        Self {
            documents_returned: json
                .get("result")
                .and_then(|v| v.as_array())
                .map(|r| r.len() as u64),
            documents_scanned: stats
                .get("documents_scanned")
                .or_else(|| stats.get("documentsScanned"))
                .and_then(|v| v.as_u64()),
            db_bytes: Some(bytes as u64),
            execution_time_ms: stats
                .get("execution_time_ms")
                .or_else(|| json.get("executionTimeMs"))
                .and_then(|v| v.as_f64()),
            cache_hit: stats
                .get("cache_hit")
                .or_else(|| json.get("cached"))
                .and_then(|v| v.as_bool()),
            plan,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Query {
    pub id: usize,
    pub collection: String,
    pub duration_ms: f64,
    pub documents_instantiated: u64,
    pub source: Option<String>,
    #[serde(flatten)]
    pub metrics: Metrics,
    pub warnings: Vec<Warning>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Warning {
    pub code: String,
    pub confidence: String,
    pub query_id: Option<usize>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Violation {
    pub metric: String,
    pub actual: Option<f64>,
    pub budget: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Report {
    pub endpoint: String,
    pub request_time_ms: f64,
    pub query_count: usize,
    pub documents_loaded: Option<u64>,
    pub documents_returned: Option<u64>,
    pub documents_instantiated: u64,
    pub documents_scanned: Option<u64>,
    pub db_bytes: Option<u64>,
    pub db_time_ms: f64,
    pub n_plus_one_count: usize,
    pub overfetch_count: usize,
    pub queries: Vec<Query>,
    pub most_expensive_query: Option<Query>,
    pub slow_queries: Vec<Query>,
    pub performance_warnings: Vec<Warning>,
    pub budget_violations: Vec<Violation>,
    pub truncated: bool,
    pub slow_request: bool,
}

fn warning(code: &str, id: Option<usize>, heuristic: bool) -> Warning {
    Warning {
        code: code.into(),
        confidence: if heuristic { "heuristic" } else { "observed" }.into(),
        query_id: id,
    }
}

// A restricted identifier only. Never fall back to a fragment of a statement.
fn collection(statement: &str) -> String {
    static COLLECTION: OnceLock<regex::Regex> = OnceLock::new();
    let pattern = COLLECTION.get_or_init(|| {
        regex::Regex::new(concat!(
            r#"(?i)^\s*(?:FOR\s+\w+\s+IN\s+`?|(?:GET|PUT|POST|PATCH)\s+|"#,
            r#"(?:SELECT\b[^'";]*?\bFROM|INSERT\s+INTO|DELETE\s+FROM|DELETE|UPDATE)\s+[`"]?)"#,
            r#"([a-z_][a-z_0-9]{0,95})\b"#,
        ))
        .expect("constant query pattern")
    });
    pattern
        .captures(statement)
        .map(|c| c[1].to_owned())
        .unwrap_or_else(|| "—".into())
}

pub(crate) fn report(log: &[LoggedQuery], n1: usize, elapsed_ms: f64) -> Report {
    let (endpoint, overrides, totals) = query_log::context();
    let limits = CONFIG
        .get_or_init(Config::default)
        .for_request(&endpoint, overrides.as_ref());
    let mut report = Report {
        endpoint,
        request_time_ms: elapsed_ms,
        query_count: log.len() + query_log::dropped(),
        documents_loaded: totals.returned,
        documents_returned: totals.returned,
        documents_scanned: totals.scanned,
        db_bytes: totals.bytes,
        db_time_ms: totals.ms,
        documents_instantiated: totals.instantiated,
        n_plus_one_count: n1,
        truncated: query_log::dropped() > 0,
        slow_request: elapsed_ms > limits.slow_request_ms.unwrap_or(500) as f64,
        ..Report::default()
    };
    let max_loaded = limits.max_documents_loaded.unwrap_or(1000);
    let mut seen = HashMap::new();
    for (i, q) in log.iter().enumerate() {
        let id = i + 1;
        let mut warnings = Vec::new();
        let metrics = &q.metrics;
        let name = collection(&q.query);
        if metrics.documents_returned.is_some_and(|n| n > max_loaded) {
            warnings.push(warning("excessive-results", Some(id), false));
            if name != "—"
                && !q
                    .query
                    .split_ascii_whitespace()
                    .any(|w| w.eq_ignore_ascii_case("limit"))
            {
                warnings.push(warning("unbounded-query", Some(id), true));
            }
        }
        if let (Some(scanned), Some(returned)) =
            (metrics.documents_scanned, metrics.documents_returned)
        {
            if scanned > limits.max_documents_scanned.unwrap_or(10000)
                && scanned >= returned.max(1).saturating_mul(100)
            {
                warnings.push(warning("scan-amplification", Some(id), true));
            }
        }
        if q.hydrated > limits.max_documents_instantiated.unwrap_or(max_loaded) {
            warnings.push(warning("mass-hydration", Some(id), false));
        }
        for code in &q.in_memory {
            warnings.push(warning(code, Some(id), true));
        }
        if !warnings.is_empty() {
            report.overfetch_count += 1;
        }
        // Compare both the template and every bind. The N+1 detector deliberately
        // groups different binds, so its grouping is unsuitable here.
        let mut binds: Vec<_> = q.bind_vars.iter().flatten().collect();
        binds.sort_unstable_by_key(|(k, _)| *k);
        let write = crate::interpreter::builtins::solidb::sdbql_is_data_modification(&q.query)
            || (q.document_op && !q.query.starts_with("GET "));
        if write {
            seen.clear();
        }
        if !write
            && !q.document_op
            && !binds
                .iter()
                .any(|(_, v)| v.as_str().is_some_and(|s| s.contains("… (")))
            && seen
                .insert((&q.query, binds, q.replica, q.tenant_bypass.as_deref()), id)
                .is_some()
        {
            warnings.push(warning("repeated-query", Some(id), false));
        }
        if q.duration_ms > limits.slow_query_ms.unwrap_or(100) as f64 {
            warnings.push(warning("slow-query", Some(id), false));
        }
        report.performance_warnings.extend(warnings.iter().cloned());
        let query = Query {
            id,
            collection: name,
            duration_ms: q.duration_ms,
            documents_instantiated: q.hydrated,
            source: q.source.clone(),
            metrics: metrics.clone(),
            warnings,
        };
        if query.duration_ms > limits.slow_query_ms.unwrap_or(100) as f64 {
            report.slow_queries.push(query.clone());
        }
        report.queries.push(query);
    }
    report.most_expensive_query = report
        .queries
        .iter()
        .max_by(|a, b| a.duration_ms.total_cmp(&b.duration_ms))
        .cloned();
    if report.slow_request {
        report
            .performance_warnings
            .push(warning("slow-request", None, false));
    }
    report.check_limits(&limits);
    report
}

impl Report {
    fn check_limits(&mut self, limits: &Limits) {
        for (metric, actual, budget) in [
            (
                "query_count",
                Some(self.query_count as f64),
                limits.max_queries,
            ),
            (
                "documents_loaded",
                self.documents_loaded.map(|n| n as f64),
                limits.max_documents_loaded,
            ),
            (
                "documents_instantiated",
                Some(self.documents_instantiated as f64),
                limits.max_documents_instantiated,
            ),
            (
                "documents_scanned",
                self.documents_scanned.map(|n| n as f64),
                limits.max_documents_scanned,
            ),
            (
                "db_bytes",
                self.db_bytes.map(|n| n as f64),
                limits.max_db_bytes,
            ),
            ("db_time_ms", Some(self.db_time_ms), limits.max_db_time_ms),
            (
                "request_time_ms",
                Some(self.request_time_ms),
                limits.slow_request_ms,
            ),
            (
                "slowest_query_ms",
                Some(
                    self.most_expensive_query
                        .as_ref()
                        .map_or(0., |q| q.duration_ms),
                ),
                limits.slow_query_ms,
            ),
        ] {
            if let Some(budget) = budget {
                if actual.is_none_or(|value| value > budget as f64) {
                    self.budget_violations.push(Violation {
                        metric: metric.into(),
                        actual,
                        budget,
                    });
                }
            }
        }
    }

    /// Keep a bounded test HTTP header. Preserve totals, decisions and
    /// representatives of each cost dimension even for pathological loops.
    pub(crate) fn header(mut self) -> String {
        use base64::Engine;
        if self.queries.len() > 32 {
            self.truncated = true;
            let mut ids = Vec::new();
            for metric in [
                "documents_loaded",
                "documents_instantiated",
                "documents_scanned",
                "db_bytes",
                "db_time_ms",
            ] {
                let mut ranked: Vec<_> = self.queries.iter().collect();
                ranked.sort_by(|a, b| b.cost(metric).total_cmp(&a.cost(metric)));
                ids.extend(ranked.iter().take(3).map(|q| q.id));
            }
            self.queries
                .sort_by_key(|q| (!ids.contains(&q.id), q.warnings.is_empty(), q.id));
            self.queries.truncate(32);
        }
        if self.slow_queries.len() > 8 {
            self.truncated = true;
            self.slow_queries.truncate(8);
        }
        if self.performance_warnings.len() > 64 {
            self.truncated = true;
            self.performance_warnings.truncate(64);
        }
        loop {
            let bytes = serde_json::to_vec(&self).expect("finite query counters");
            if bytes.len() <= 24576 || self.queries.is_empty() {
                return base64::engine::general_purpose::STANDARD.encode(bytes);
            }
            self.truncated = true;
            self.queries.truncate(self.queries.len() / 2);
            self.slow_queries.truncate(3);
            self.performance_warnings.truncate(16);
        }
    }
}

impl Query {
    fn cost(&self, metric: &str) -> f64 {
        match metric {
            "documents_instantiated" => self.documents_instantiated as f64,
            "documents_loaded" => self.metrics.documents_returned.map_or(-1., |v| v as f64),
            "documents_scanned" => self.metrics.documents_scanned.map_or(-1., |v| v as f64),
            "db_bytes" => self.metrics.db_bytes.map_or(-1., |v| v as f64),
            _ => self.duration_ms,
        }
    }
}

// The explicitly raw response API returns a JSON string unchanged. Walk its
// result array without ever building another copy of a document.
impl Metrics {
    pub(crate) fn raw(text: &str) -> Self {
        #[derive(Deserialize)]
        struct Envelope {
            #[serde(deserialize_with = "count")]
            result: u64,
            stats: Option<Stats>,
            cached: Option<bool>,
            #[serde(rename = "executionTimeMs")]
            execution: Option<f64>,
        }
        #[derive(Deserialize)]
        struct Stats {
            documents_scanned: Option<u64>,
        }
        fn count<'de, D: serde::Deserializer<'de>>(d: D) -> Result<u64, D::Error> {
            struct Rows;
            impl<'de> serde::de::Visitor<'de> for Rows {
                type Value = u64;
                fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                    f.write_str("a result array")
                }
                fn visit_seq<A: serde::de::SeqAccess<'de>>(
                    self,
                    mut seq: A,
                ) -> Result<u64, A::Error> {
                    let mut n = 0;
                    while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {
                        n += 1;
                    }
                    Ok(n)
                }
            }
            d.deserialize_seq(Rows)
        }
        let mut metrics = Self {
            db_bytes: Some(text.len() as u64),
            ..Self::default()
        };
        if let Ok(env) = serde_json::from_str::<Envelope>(text) {
            metrics.documents_returned = Some(env.result);
            metrics.documents_scanned = env.stats.and_then(|s| s.documents_scanned);
            metrics.cache_hit = env.cached;
            metrics.execution_time_ms = env.execution;
        }
        metrics
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn aggregate_and_unknown_are_distinct_from_zero() {
        query_log::clear();
        let data = json!({"result":[1],"stats":{"documents_scanned":400000,"plan":{"nodes":[{"type":"FullScan","value":"private"},{"type":"private"}]}}});
        let stats = Metrics::cursor(&data, 116);
        query_log::measured("FOR d IN samples RETURN COUNT(d)".into(), None, 4., stats);
        let r = report(&query_log::snapshot(), 0, 8.);
        assert_eq!(r.documents_scanned, Some(400000));
        assert_eq!(r.documents_loaded, Some(1));
        assert_eq!(r.documents_instantiated, 0);
        assert_eq!(r.db_bytes, Some(116));
        assert_eq!(r.performance_warnings[0].code, "scan-amplification");
        assert_eq!(r.queries[0].metrics.plan, ["FullScan"]);
        assert!(!serde_json::to_string(&r).unwrap().contains("private"));
        query_log::measured("RETURN 1".into(), None, 0., Metrics::rows(1));
        let mixed = report(&query_log::snapshot(), 0, 10.);
        assert_eq!((mixed.documents_scanned, mixed.db_bytes), (None, None));
        assert_eq!(mixed.documents_loaded, Some(2));
        query_log::clear();
        let empty = report(&[], 0, 1.);
        assert_eq!(
            (empty.documents_scanned, empty.db_bytes),
            (Some(0), Some(0))
        );
        assert_eq!(empty.query_count, 0);
    }

    #[test]
    fn different_binds_are_not_repeated_reads_and_reports_drop_secrets() {
        query_log::clear();
        for value in ["secret", "different", "secret"] {
            query_log::measured(
                "FOR x IN samples FILTER x.name==@key RETURN 'private'".into(),
                Some(HashMap::from([("key".into(), json!(value))])),
                2.,
                Metrics::rows(1),
            );
        }
        let r = report(&query_log::snapshot(), 1, 7.);
        assert_eq!(r.performance_warnings.len(), 1);
        assert_eq!(r.performance_warnings[0].code, "repeated-query");
        assert_eq!(r.performance_warnings[0].query_id, Some(3));
        assert_eq!(r.n_plus_one_count, 1);
        let public = serde_json::to_string(&r).unwrap();
        for key in ["secret", "different", "private", "@key"] {
            assert!(!public.contains(key));
        }
        query_log::clear();
    }

    #[test]
    fn report_header_is_bounded_and_totals_survive_truncation() {
        use base64::Engine;
        query_log::clear();
        for i in 0..100 {
            query_log::measured(
                "FOR x IN samples RETURN x".into(),
                None,
                i as f64,
                Metrics::rows(i),
            );
        }
        let header = report(&query_log::snapshot(), 1, 5000.).header();
        assert!(header.len() <= 32768);
        let r: Report = serde_json::from_slice(
            &base64::engine::general_purpose::STANDARD
                .decode(header)
                .unwrap(),
        )
        .unwrap();
        assert!(r.truncated);
        assert_eq!(r.query_count, 100);
        assert_eq!(r.documents_loaded, Some(4950));
        assert!(r.queries.iter().any(|q| q.id == 100));
        assert_eq!(r.most_expensive_query.unwrap().id, 100);
        query_log::clear();
    }

    #[test]
    fn collection_extraction_never_labels_a_string_literal_as_a_collection() {
        assert_eq!(collection(r#"FOR d IN "secret" RETURN d"#), "—");
        assert_eq!(
            collection("FOR doc IN samples FILTER doc.name=='private' RETURN doc"),
            "samples"
        );
        assert_eq!(collection("GET samples"), "samples");
        assert_eq!(
            collection(r#"SELECT doc FROM "samples" WHERE key = $1"#),
            "samples"
        );
    }

    #[test]
    fn raw_results_are_counted_without_materializing_their_values() {
        let text = r#"{"result":[{"list":[1,2]},null,3],"stats":{"documents_scanned":0}}"#;
        let m = Metrics::raw(text);
        assert_eq!(m.documents_returned, Some(3));
        assert_eq!(m.documents_scanned, Some(0));
        assert_eq!(m.db_bytes, Some(text.len() as u64));
    }

    #[test]
    fn limits_inherit_and_overrides_do_not_mutate_the_next_request() {
        let config: Config = toml::from_str(
            r#"
max_queries=10
max_documents_loaded=20
[endpoints."GET /scores/:id"]
max_queries=2
"#,
        )
        .unwrap();
        let local = Limits {
            max_documents_loaded: Some(50),
            ..Limits::default()
        };
        let a = config.for_request("GET /scores/:id", Some(&local));
        assert_eq!((a.max_queries, a.max_documents_loaded), (Some(2), Some(50)));
        let b = config.for_request("GET /page", None);
        assert_eq!(
            (b.max_queries, b.max_documents_loaded),
            (Some(10), Some(20))
        );
        assert!(toml::from_str::<Config>("max_queris=0").is_err());
    }
}

//! Process-wide ring buffer of recent per-request dev snapshots.
//!
//! The dev bar's "requests" panel lists every route a page touched. Clicking a
//! row inspects that request's panels (db / http / kv / flame), but those
//! XHR/HTMx sub-requests are separate responses that never carry a dev bar — so
//! their per-request detail would otherwise be discarded. In `--dev`, each
//! request stashes its [`DevBarContext`] snapshot here keyed by a request id,
//! and the `/__solidev/request/:id` endpoint re-renders it on demand.
//!
//! Bounded to [`CAP`] entries (oldest evicted) so a long-lived dev server can't
//! grow without limit. Dev-only: nothing writes here unless `--dev` is on.

use std::collections::VecDeque;

use crate::interpreter::value::SoliStr;
use crate::serve::dev_bar::DevBarContext;
use crate::serve::tenant::TenantValue;
use crate::serve::Peer;

/// Max snapshots retained. A page plus its handful of XHR/HTMx calls fits many
/// times over; older requests age out.
pub(crate) const CAP: usize = 64;

/// Per application: a snapshot carries that request's queries, HTTP calls and
/// timings, and the dev bar of one app must not list another's traffic.
static STORE: TenantValue<VecDeque<(String, i64, DevBarContext)>> =
    TenantValue::new(|| VecDeque::with_capacity(CAP));

/// Record a request's snapshot, evicting the oldest once at capacity.
pub fn put(id: String, ctx: DevBarContext) {
    STORE.write(|q| {
        if q.len() >= CAP {
            q.pop_front();
        }
        q.push_back((id, chrono::Utc::now().timestamp_millis(), ctx));
    });
}

/// Fetch a stored snapshot by request id (clone; `None` if aged out / unknown).
pub fn get(id: &str) -> Option<DevBarContext> {
    STORE.read(|q| {
        q.iter()
            .rev()
            .find(|(rid, _, _)| rid == id)
            .map(|(_, _, ctx)| ctx.clone())
    })
}

/// Map every stored snapshot, oldest first, without cloning the snapshots.
/// Feeds `GET /__solidev/requests`.
pub fn map_all<T>(f: impl Fn(&str, &DevBarContext) -> T) -> Vec<T> {
    STORE.read(|q| q.iter().map(|(id, _, ctx)| f(id, ctx)).collect())
}

/// How long each function of the application took in the stored requests, and
/// how many they are. A query, a view or a call to another service is not the
/// time of the function that waits for it.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn times() -> (usize, crate::zeus_advice::Times) {
    let mut times = crate::zeus_advice::Times::in_ms();
    let requests = STORE.read(|q| {
        for (_, _, ctx) in q.iter() {
            let mut elsewhere = ctx.elapsed_us;
            for (place, us, calls) in own_times(&ctx.spans) {
                if let Some((file, line)) = place.rsplit_once(':') {
                    if let Ok(line) = line.parse() {
                        times.add(file, line, us as f64 / 1000.0, calls);
                        elsewhere = elsewhere.saturating_sub(us);
                    }
                }
            }
            times.add_elsewhere(elsewhere as f64 / 1000.0);
        }
        q.len()
    });
    (requests, times)
}

/// The time and the calls of each function, without what it calls. A block is
/// a part of the function that holds it.
#[cfg(not(target_arch = "wasm32"))]
fn own_times(spans: &[soli_metrics::span_log::SpanRecord]) -> Vec<(&str, u64, u64)> {
    use soli_metrics::span_log::SpanKind::Fn;
    use std::collections::HashMap;

    let by_id: HashMap<u32, usize> = spans.iter().enumerate().map(|(i, s)| (s.id, i)).collect();
    let parent = |i: usize| spans[i].parent.and_then(|id| by_id.get(&id).copied());
    let mut own: Vec<u64> = spans
        .iter()
        .map(|span| span.end_us.saturating_sub(span.start_us))
        .collect();
    let whole = own.clone();
    for (i, time) in whole.into_iter().enumerate() {
        if let Some(parent) = parent(i) {
            own[parent] = own[parent].saturating_sub(time);
        }
    }
    let mut found: HashMap<&str, (u64, u64)> = HashMap::new();
    for i in (0..spans.len()).filter(|&i| spans[i].kind == Fn) {
        let is_block = |i: usize| spans[i].kind == Fn && spans[i].name == "<anonymous>";
        let mut holder = Some(i);
        // A parent is always older, so this ends; a damaged list must too.
        for _ in 0..spans.len() {
            match holder {
                Some(at) if is_block(at) => holder = parent(at),
                _ => break,
            }
        }
        let Some(holder) = holder.filter(|&at| spans[at].kind == Fn && !is_block(at)) else {
            continue;
        };
        if let Some(place) = spans[holder].meta.as_deref() {
            let time = found.entry(place).or_default();
            time.0 += own[i];
            time.1 += u64::from(holder == i);
        }
    }
    found
        .into_iter()
        .map(|(place, (us, calls))| (place, us, calls))
        .collect()
}

/// Only request metadata is sent to the live feed. No raw payloads or headers.
pub(super) fn events() -> serde_json::Value {
    STORE.read(|q| {
        let rows: Vec<_> = q
            .iter()
            .rev()
            .map(|(id, at, ctx)| {
                serde_json::json!({
                    "id":id,"at":at,"method":ctx.method,"path":ctx.path,"route":ctx.route,
                    "status":ctx.status,"elapsed_us":ctx.elapsed_us,"query_count":ctx.queries.len(),
                    "warnings":ctx.warnings.len(),"outgoing":ctx.http_requests.len()
                })
            })
            .collect();
        serde_json::json!({"requests":rows,"capacity":CAP})
    })
}

/// The raw wire fields of a captured request, enough to re-dispatch it through
/// the real worker path. Stored alongside the [`DevBarContext`] snapshot (keyed
/// by the same request id) so the dev bar's "replay" button can reproduce a bug
/// server-side. Dev-only; nothing captures this in production.
#[derive(Clone)]
pub(crate) struct RawRequest {
    pub method: String,
    pub path: SoliStr,
    pub query: Vec<(SoliStr, SoliStr)>,
    pub headers: hyper::header::HeaderMap,
    pub body: String,
    pub peer: Peer,
}

/// Per application, like [`STORE`]: replaying a captured request re-dispatches
/// it through the worker path, and that has to be its own application's.
static RAW_STORE: TenantValue<VecDeque<(String, RawRequest)>> =
    TenantValue::new(|| VecDeque::with_capacity(CAP));

/// Record a request's raw fields for later replay, evicting the oldest at capacity.
pub(crate) fn put_raw(id: String, raw: RawRequest) {
    RAW_STORE.write(|q| {
        if q.len() >= CAP {
            q.pop_front();
        }
        q.push_back((id, raw));
    });
}

/// Fetch a captured raw request by id (clone; `None` if aged out / unknown).
pub(crate) fn get_raw(id: &str) -> Option<RawRequest> {
    RAW_STORE.read(|q| {
        q.iter()
            .rev()
            .find(|(rid, _)| rid == id)
            .map(|(_, raw)| raw.clone())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_raw(path: &str) -> RawRequest {
        RawRequest {
            method: "POST".to_string(),
            path: path.into(),
            query: vec![("q".into(), "1".into())],
            headers: hyper::header::HeaderMap::new(),
            body: "hello".to_string(),
            peer: Peer::named("127.0.0.1"),
        }
    }

    #[test]
    fn raw_round_trips_by_id() {
        put_raw("replay-round-trip-id".to_string(), sample_raw("/posts"));
        let got = get_raw("replay-round-trip-id").expect("stored raw request");
        assert_eq!(got.method, "POST");
        assert_eq!(got.path, "/posts");
        assert_eq!(got.body, "hello");
        assert_eq!(got.query, vec![("q".into(), "1".into())]);
    }

    #[test]
    fn raw_unknown_id_is_none() {
        assert!(get_raw("replay-never-stored-id").is_none());
    }

    #[test]
    fn a_function_has_its_own_time_and_that_of_its_blocks() {
        use soli_metrics::span_log::{SpanKind, SpanRecord};
        let span =
            |id, parent, kind, name: &str, (start_us, end_us), meta: Option<&str>| SpanRecord {
                id,
                parent,
                name: name.to_string(),
                kind,
                start_us,
                end_us,
                meta: meta.map(str::to_string),
                render_id: None,
            };
        let (page, sums) = (Some("app/page.sl:3"), Some("app/sums.sl:2"));
        let spans = [
            span(1, None, SpanKind::Action, "page#index", (0, 1000), None),
            span(2, Some(1), SpanKind::Fn, "index", (0, 900), page),
            span(3, Some(2), SpanKind::Db, "FOR x IN y", (0, 300), None),
            span(4, Some(2), SpanKind::Fn, "sum", (300, 400), sums),
            span(5, Some(2), SpanKind::Fn, "<anonymous>", (400, 800), page),
            span(6, Some(5), SpanKind::Fn, "sum", (500, 550), sums),
            span(7, Some(1), SpanKind::Fn, "<anonymous>", (900, 950), page),
        ];
        let mut times = own_times(&spans);
        times.sort_unstable();
        // 900 µs less the query, the calls and the block, and the block less
        // its call. A block that no function holds belongs to nobody.
        assert_eq!(
            times,
            [("app/page.sl:3", 450, 1), ("app/sums.sl:2", 150, 2)]
        );
    }
}

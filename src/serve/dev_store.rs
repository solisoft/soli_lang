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
}

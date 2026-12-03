//! Host runtime hooks installed by `solilang` so `soli-solidb` can drive
//! async futures on the worker's DB runtime, access the shared HTTP client,
//! and record durable writes without depending on `interpreter::builtins`.

use std::future::Future;
use std::pin::Pin;
use std::sync::OnceLock;

/// Callbacks supplied by the host runtime (`solilang`).
#[derive(Clone, Copy)]
pub struct SolidbHooks {
    pub block_on_unit: fn(Pin<Box<dyn Future<Output = ()> + '_>>),
    pub db_http_client: fn() -> reqwest::Client,
    pub is_loopback_host: fn(&str) -> bool,
    pub current_db_timeout: fn() -> Option<web_time::Duration>,
    pub mark_durable_write: fn(),
    pub mark_if_sdbql_writes: fn(&str),
    pub db_scheme_and_host: fn() -> (String, String),
    /// `None` with no tenant chosen on a connection with one database per
    /// tenant: the HTTP path then says so.
    pub database_name: fn() -> Option<String>,
    pub normalize_key: fn(&str) -> String,
}

static HOOKS: OnceLock<SolidbHooks> = OnceLock::new();

/// Install host runtime hooks. First call wins.
pub fn set(hooks: SolidbHooks) {
    let _ = HOOKS.set(hooks);
}

pub(crate) fn block_on_db<F: Future>(future: F) -> F::Output {
    let mut slot: Option<F::Output> = None;
    {
        let slot_ref = &mut slot;
        let boxed: Pin<Box<dyn Future<Output = ()> + '_>> = Box::pin(async move {
            *slot_ref = Some(future.await);
        });
        let hook = HOOKS
            .get()
            .expect("soli-solidb: SolidbHooks not installed before DB call");
        (hook.block_on_unit)(boxed);
    }
    slot.expect("soli-solidb: block_on_unit did not complete future")
}

#[inline]
pub(crate) fn db_http_client() -> reqwest::Client {
    let hook = HOOKS
        .get()
        .expect("soli-solidb: SolidbHooks not installed before HTTP call");
    (hook.db_http_client)()
}

#[inline]
pub(crate) fn is_loopback_host(host: &str) -> bool {
    if let Some(h) = HOOKS.get() {
        return (h.is_loopback_host)(host);
    }
    let trimmed = host.trim();
    let h = if let Some(rest) = trimmed.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        trimmed.split(':').next().unwrap_or("")
    };
    matches!(
        h.to_ascii_lowercase().as_str(),
        "localhost" | "127.0.0.1" | "::1"
    )
}

#[inline]
pub(crate) fn current_db_timeout() -> Option<web_time::Duration> {
    HOOKS.get().and_then(|h| (h.current_db_timeout)())
}

#[inline]
pub(crate) fn mark_durable_write() {
    if let Some(h) = HOOKS.get() {
        (h.mark_durable_write)();
    }
}

#[inline]
pub(crate) fn mark_if_sdbql_writes(sdbql: &str) {
    if let Some(h) = HOOKS.get() {
        (h.mark_if_sdbql_writes)(sdbql);
    }
}

#[cfg(feature = "solidb-driver")]
#[inline]
pub(crate) fn db_scheme_and_host() -> (String, String) {
    HOOKS
        .get()
        .map(|h| (h.db_scheme_and_host)())
        .unwrap_or_else(|| ("http".to_string(), "localhost:6745".to_string()))
}

#[cfg(feature = "solidb-driver")]
#[inline]
pub(crate) fn database_name() -> Option<String> {
    HOOKS
        .get()
        .map_or_else(|| Some("default".to_string()), |h| (h.database_name)())
}

#[cfg(feature = "solidb-driver")]
#[inline]
pub(crate) fn normalize_key(key: &str) -> String {
    if let Some(h) = HOOKS.get() {
        return (h.normalize_key)(key);
    }
    key.rsplit('/').next().unwrap_or(key).to_string()
}

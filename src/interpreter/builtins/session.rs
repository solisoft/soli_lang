//! Session management for Solilang.
//!
//! Provides session storage with pluggable backends (in-memory, disk, SolidB, SoliKV).
//!
//! Default backend is in-memory. Use session.configure() to switch.

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::BuildHasher;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use web_time::{Duration, Instant};

use crate::interpreter::value::HashPairs;
use crate::serve::tenant::TenantValue;

use serde_json::Value as JsonValue;
use uuid::Uuid;

use crate::interpreter::builtins::model::db_config::is_loopback_host as is_loopback_session_host;
use crate::interpreter::environment::Environment;
use crate::interpreter::value::{NativeFunction, Value};
use crate::interpreter::value_json::{json_ref_to_value_or_null as json_to_value, value_to_json};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum SessionDriver {
    #[default]
    InMemory,
    Disk,
    Solidb,
    Solikv,
    /// Encrypted client-side cookie store (no server-side storage).
    Cookie,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum SameSite {
    #[default]
    Lax,
    Strict,
    None,
}

impl std::fmt::Display for SameSite {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SameSite::Lax => write!(f, "Lax"),
            SameSite::Strict => write!(f, "Strict"),
            SameSite::None => write!(f, "None"),
        }
    }
}

impl std::str::FromStr for SameSite {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "strict" => Ok(SameSite::Strict),
            "none" => Ok(SameSite::None),
            "lax" | "" => Ok(SameSite::Lax),
            _ => Err(format!("Unknown SameSite value: {}", s)),
        }
    }
}

impl std::fmt::Display for SessionDriver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SessionDriver::InMemory => write!(f, "in_memory"),
            SessionDriver::Disk => write!(f, "disk"),
            SessionDriver::Solidb => write!(f, "solidb"),
            SessionDriver::Solikv => write!(f, "solikv"),
            SessionDriver::Cookie => write!(f, "cookie"),
        }
    }
}

impl std::str::FromStr for SessionDriver {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "in_memory" | "inmemory" | "memory" => Ok(SessionDriver::InMemory),
            "disk" | "file" => Ok(SessionDriver::Disk),
            "solidb" | "soliddb" | "db" => Ok(SessionDriver::Solidb),
            "solikv" | "kv" | "redis" => Ok(SessionDriver::Solikv),
            "cookie" | "encrypted_cookie" => Ok(SessionDriver::Cookie),
            _ => Err(format!("Unknown session driver: {}", s)),
        }
    }
}

pub trait SessionStore: Send + Sync {
    fn get_or_create(&self, session_id: &str) -> String;
    fn create_session(&self) -> String;
    fn get(&self, session_id: &str, key: &str) -> Option<JsonValue>;
    fn set(&self, session_id: &str, key: &str, value: JsonValue);
    fn delete(&self, session_id: &str, key: &str) -> Option<JsonValue>;
    fn destroy(&self, session_id: &str);
    fn regenerate(&self, old_id: &str) -> String;
    fn cleanup(&self);
    fn driver_name(&self) -> &'static str;

    /// Where the processes of an application count its rate limits together:
    /// a store that all of them reach has one.
    fn counters(&self) -> Option<&dyn super::rate_limit_shared::Counters> {
        None
    }

    /// Does a session with this id exist, without creating one?
    ///
    /// The default probes with `get`, which every store implements as a
    /// non-creating read, so a store that has nothing better to offer is still
    /// correct — it simply cannot tell an existing-but-empty session from a
    /// missing one, and treats both as missing. That is the safe direction:
    /// worst case the session is re-created lazily on the next write, exactly
    /// as a cookie-less request already behaves.
    fn exists(&self, session_id: &str) -> bool {
        self.get(session_id, "__soli_probe__").is_some()
    }

    /// The stable id of the live session this raw cookie value names, or
    /// `None` when it names none. Never creates a session or installs
    /// per-request state, so it is safe outside the request pipeline (the tus
    /// endpoint answers before routing). ID drivers answer the id itself; the
    /// cookie driver answers the id sealed inside the payload, which — unlike
    /// the payload — survives every session write.
    fn existing_id(&self, raw: &str) -> Option<String> {
        (is_valid_session_id(raw) && self.exists(raw)).then(|| raw.to_string())
    }

    /// One read-only round-trip that exercises the backing store's pooled
    /// connection. Used both to anchor the connection at boot (via
    /// `spawn_session_readiness_probe`) and to keep it from idling out between
    /// requests (via `spawn_session_keep_warm`). Defaults to a no-op (`Ok`)
    /// for stores with no network backend; network-backed stores override it.
    /// MUST never write or mutate any session state.
    fn warm_ping(&self) -> Result<(), String> {
        Ok(())
    }

    /// Cookie-driver only: the sealed outgoing cookie value when the session
    /// changed during this request (or the incoming blob was replaced), else
    /// None. ID-based stores never emit a payload-bearing cookie, so the
    /// default is None.
    fn outgoing_cookie_value(&self) -> Option<String> {
        None
    }
}

/// Keep the session store's pooled connection alive on a quiet server.
///
/// The session store shares the model DB's HTTP client pool (`get_http_client`),
/// but `spawn_db_keep_warm` only pings the *model* DB host. When the session
/// DB is a different host — or a SoliKV store with its own TCP pool — nothing
/// exercises that connection. It idles out (client `pool_idle_timeout`, a
/// NAT/LB cutoff, or the peer closing keep-alive) and the next request pays a
/// cold reconnect: DNS + TCP + TLS for SoliDB. That surfaces as intermittent
/// latency spikes on otherwise-trivial routes (e.g. a `/session/ping`
/// heartbeat jumping from ~6ms to ~70ms).
///
/// This mirrors `spawn_db_keep_warm`: a periodic read-only ping, well inside
/// the pool idle window and typical NAT/LB limits. Only spawned for
/// network-backed drivers; the in-memory/disk stores have nothing to warm.
/// Disable with `SOLI_SESSION_KEEP_WARM=0`. Logs only on state transitions
/// (ok→fail, fail→ok) so an unreachable store doesn't spam one line per tick.
/// Says whether the ping runs.
pub fn spawn_session_keep_warm(runtime: tokio::runtime::Handle) -> bool {
    let setting = crate::platform::env::var("SOLI_SESSION_KEEP_WARM").ok();
    let store = get_current_store();
    if !keeps_warm(store.driver_name(), setting.as_deref()) {
        return false;
    }
    // The SoliDB session store reuses the shared HTTP client, so the same
    // pool-idle window governs it; ping well before that, and never slower
    // than 60s so NAT/LB idle state (relevant to SoliKV's own pool too) stays
    // fresh. Matches `spawn_db_keep_warm`'s cadence.
    let idle_secs = crate::interpreter::builtins::http_class::db_pool_idle_secs();
    let interval_secs = idle_secs.saturating_sub(10).clamp(5, 60);
    let driver = store.driver_name();
    // A dedicated OS thread (not a tokio task): `warm_ping` is blocking for
    // both drivers — SoliDB's `ping` drives the shared async client via
    // `block_on`, and SoliKV's pool is synchronous TCP.
    std::thread::Builder::new()
        .name("session-keep-warm".to_string())
        .spawn(move || {
            // See `spawn_session_readiness_probe`: drive block_on on the same
            // runtime the shared reqwest client was built in, not a per-thread
            // fallback (which would stall each ping to the full timeout).
            crate::serve::set_tokio_handle(runtime);
            let mut was_ok = true;
            loop {
                std::thread::sleep(std::time::Duration::from_secs(interval_secs));
                let outcome = store.warm_ping();
                if let Some(change) = keep_warm_change(was_ok, &outcome) {
                    eprintln!(
                        "{} Session keep-warm ({}): {}",
                        crate::serve::log_timestamp(),
                        driver,
                        change
                    );
                }
                was_ok = outcome.is_ok();
            }
        })
        .is_ok()
}

/// Only network-backed stores hold a connection that can go cold.
fn over_the_network(driver: &str) -> bool {
    matches!(driver, "solidb" | "solikv")
}

fn keeps_warm(driver: &str, setting: Option<&str>) -> bool {
    over_the_network(driver) && setting != Some("0")
}

/// What to log after a ping: the first failure, and the recovery.
fn keep_warm_change(was_ok: bool, outcome: &Result<(), String>) -> Option<String> {
    match outcome {
        Ok(()) => (!was_ok).then(|| "connection recovered".to_string()),
        Err(e) => was_ok.then(|| format!("ping failed ({e}); retrying silently")),
    }
}

/// Whether the session store's backing connection has been warmed (an initial
/// round-trip succeeded). For drivers with no network backend (in-memory,
/// disk) there is nothing to warm, so this is set true at boot immediately.
/// The built-in `/up` readiness probe (see `serve::handle_request`) reports
/// 503 until this flips true, so soli-proxy's blue/green deploy keeps serving
/// the old slot until the new slot can actually reach the session store —
/// closing the "promoted-but-cold" window where the first requests stall to
/// the HTTP client timeout (~10s).
static SESSION_READY: AtomicBool = AtomicBool::new(false);

/// Read the session-store readiness flag (see [`SESSION_READY`]).
pub fn session_store_ready() -> bool {
    SESSION_READY.load(Ordering::Relaxed)
}

/// Mark the session store ready. Idempotent.
pub fn mark_session_store_ready() {
    SESSION_READY.store(true, Ordering::Relaxed);
}

/// Drive the session store to a ready state at boot, then report it via
/// `session_store_ready()` (surfaced at `/up`).
///
/// For non-network drivers there is nothing to warm — mark ready and return.
/// For network-backed drivers (SoliDB, SoliKV) spawn a detached thread that
/// retries a read-only `warm_ping` with capped backoff until the first
/// success, then flips the flag. This both anchors a live pooled connection
/// before traffic arrives (replacing the old fire-and-forget one-shot
/// `warm()`) and gives the proxy an honest readiness signal: the slot is not
/// "ready" until it can actually complete a session round-trip. Retrying
/// (rather than a single attempt) means a session DB that is briefly
/// unreachable at boot still becomes ready once it recovers, instead of
/// leaving the slot permanently cold.
pub fn spawn_session_readiness_probe(runtime: tokio::runtime::Handle) {
    let store = get_current_store();
    // Non-network stores are always immediately ready.
    if !over_the_network(store.driver_name()) {
        mark_session_store_ready();
        return;
    }
    let driver = store.driver_name();
    // A dedicated OS thread (not a tokio task): `warm_ping` is blocking for
    // both network drivers — it drives the shared async client via `block_on`
    // on the long-lived runtime handle, so the connection driver is owned and
    // polled there rather than under a transient runtime.
    std::thread::Builder::new()
        .name("session-warm".to_string())
        .spawn(move || {
            // Install the server's runtime handle on THIS thread so `block_on`
            // (solidb_http) drives the shared reqwest client on the same
            // runtime it was built in. Without this the thread-local handle is
            // unset and block_on uses a per-thread fallback runtime; a reqwest
            // client used across runtimes stalls its first request to the full
            // ~10s timeout before recovering — the boot delay seen at `/up`.
            crate::serve::set_tokio_handle(runtime);
            let say = |line: String| {
                eprintln!(
                    "{} Session store warmup ({}): {}",
                    crate::serve::log_timestamp(),
                    driver,
                    line
                );
            };
            say("starting…".to_string());
            warm_until_ready(&*store, std::thread::sleep, say);
            mark_session_store_ready();
        })
        .ok();
}

/// Ping `store` until it answers, waiting longer between two tries (up to 2 s)
/// and logging the first failure only.
fn warm_until_ready(
    store: &dyn SessionStore,
    mut sleep: impl FnMut(Duration),
    mut say: impl FnMut(String),
) {
    let started = Instant::now();
    let mut delay = Duration::from_millis(200);
    let mut attempts: u32 = 1;
    while let Err(e) = store.warm_ping() {
        if attempts == 1 {
            say(format!(
                "not ready yet ({e}); retrying silently until reachable"
            ));
        }
        attempts += 1;
        sleep(delay);
        delay = (delay * 2).min(Duration::from_secs(2));
    }
    say(format!(
        "ready ({:.1}ms, {attempts} attempt(s))",
        started.elapsed().as_secs_f64() * 1000.0
    ));
}

// SEC-038a: the previous `SessionStoreManager` cached one Arc<dyn SessionStore>
// at first access. `configure_session` updated CURRENT_STORE
// but the manager's cached pointer never moved, so a runtime call like
// `session_configure({"driver": "disk"})` was a silent no-op for dispatch.
// Helpers now go straight through `get_current_store()` per call, which reads
// the live `RwLock` and picks up backend swaps. The extra `RwLock::read +
// Arc::clone` per session op is negligible compared to the underlying store
// work (HashMap lookup or RESP/HTTP round-trip).

#[derive(Clone)]
pub struct SessionConfig {
    pub driver: SessionDriver,
    pub path: Option<String>,
    pub solidb_host: Option<String>,
    pub solidb_database: Option<String>,
    pub solidb_collection: Option<String>,
    /// SEC-025: API key passed to the SoliDB session backend so worker
    /// → SoliDB calls authenticate. Reads `SOLI_SOLIDB_API_KEY`, falling
    /// back to `SOLIDB_API_KEY` (the same key the Model layer uses) when
    /// the session-specific override isn't set — common-case operators
    /// only need to configure it once.
    pub solidb_api_key: Option<String>,
    /// SEC-025: basic-auth username for SoliDB sessions. Reads
    /// `SOLI_SOLIDB_USERNAME`, falling back to `SOLIDB_USERNAME`.
    pub solidb_username: Option<String>,
    /// SEC-025: basic-auth password for SoliDB sessions. Reads
    /// `SOLI_SOLIDB_PASSWORD`, falling back to `SOLIDB_PASSWORD`.
    pub solidb_password: Option<String>,
    pub solikv_host: Option<String>,
    pub solikv_port: Option<u16>,
    pub solikv_token: Option<String>,
    /// Operator secret for the encrypted `cookie` driver (min 32 chars).
    /// Reads `SOLI_SESSION_SECRET`. The AES key is HKDF-derived from it, so
    /// rotating the secret invalidates every outstanding session cookie.
    pub secret: Option<String>,
    pub ttl: u64,
    pub same_site: SameSite,
    pub host_prefix: bool,
}

impl Default for SessionConfig {
    fn default() -> Self {
        let driver = crate::platform::env::var("SOLI_SESSION_DRIVER")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(SessionDriver::InMemory);

        let path = crate::platform::env::var("SOLI_SESSION_PATH").ok();
        let solidb_host = crate::platform::env::var("SOLI_SOLIDB_HOST").ok();
        let solidb_database = crate::platform::env::var("SOLI_SOLIDB_DATABASE").ok();
        let solidb_collection = crate::platform::env::var("SOLI_SOLIDB_COLLECTION").ok();
        // SEC-025: prefer session-specific overrides, fall back to the
        // generic SOLIDB_* credentials the Model layer already reads.
        let solidb_api_key = crate::platform::env::var("SOLI_SOLIDB_API_KEY")
            .ok()
            .or_else(|| crate::platform::env::var("SOLIDB_API_KEY").ok())
            .filter(|t| !t.is_empty());
        let solidb_username = crate::platform::env::var("SOLI_SOLIDB_USERNAME")
            .ok()
            .or_else(|| crate::platform::env::var("SOLIDB_USERNAME").ok())
            .filter(|t| !t.is_empty());
        let solidb_password = crate::platform::env::var("SOLI_SOLIDB_PASSWORD")
            .ok()
            .or_else(|| crate::platform::env::var("SOLIDB_PASSWORD").ok())
            .filter(|t| !t.is_empty());
        let solikv_host = crate::platform::env::var("SOLI_SOLIKV_HOST").ok();
        let solikv_port = crate::platform::env::var("SOLI_SOLIKV_PORT")
            .ok()
            .and_then(|p| p.parse().ok());
        let solikv_token = crate::platform::env::var("SOLI_SOLIKV_TOKEN")
            .ok()
            .filter(|t| !t.is_empty());
        let secret = crate::platform::env::var("SOLI_SESSION_SECRET")
            .ok()
            .filter(|t| !t.is_empty());
        let ttl = crate::platform::env::var("SOLI_SESSION_TTL")
            .ok()
            .and_then(|t| t.parse().ok())
            .unwrap_or(86400);
        let same_site = crate::platform::env::var("SOLI_SESSION_SAMESITE")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(SameSite::Lax);
        let host_prefix = crate::platform::env::var("SOLI_SESSION_HOST_PREFIX")
            .ok()
            .map(|v| v == "1" || v.to_lowercase() == "true")
            .unwrap_or(false);

        Self {
            driver,
            path,
            solidb_host,
            solidb_database,
            solidb_collection,
            solidb_api_key,
            solidb_username,
            solidb_password,
            solikv_host,
            solikv_port,
            solikv_token,
            secret,
            ttl,
            same_site,
            host_prefix,
        }
    }
}

impl SessionConfig {
    fn has_solidb_auth(&self) -> bool {
        self.solidb_api_key.is_some()
            || (self.solidb_username.is_some() && self.solidb_password.is_some())
    }

    pub fn create_store(&self) -> Result<Arc<dyn SessionStore>, String> {
        let setting = crate::platform::env::var("SOLI_SESSION_ALLOW_INSECURE_HTTP").ok();
        self.create_store_where(insecure_session_store_allowed(
            crate::interpreter::builtins::http_class::ssrf_test_mode(),
            setting.as_deref(),
        ))
    }

    fn create_store_where(&self, insecure: bool) -> Result<Arc<dyn SessionStore>, String> {
        // SEC-038: every store honors `SOLI_SESSION_TTL`. Previously
        // each backend hardcoded 24h, so operators who set
        // SOLI_SESSION_TTL=300 silently got 24h sessions.
        let max_age = Duration::from_secs(self.ttl);
        match self.driver {
            SessionDriver::InMemory => {
                Ok(Arc::new(InMemorySessionStore::new().with_max_age(max_age)))
            }
            SessionDriver::Disk => {
                let path = self
                    .path
                    .clone()
                    .unwrap_or_else(|| "./sessions".to_string());
                let store = crate::interpreter::builtins::session_disk::DiskSessionStore::new(
                    std::path::PathBuf::from(path),
                )
                .map_err(|e| format!("Failed to create disk session store: {}", e))?
                .with_max_age(max_age);
                Ok(Arc::new(store))
            }
            SessionDriver::Solidb => {
                let host = self
                    .solidb_host
                    .clone()
                    .unwrap_or_else(|| "localhost:8080".to_string());
                let database = self
                    .solidb_database
                    .clone()
                    .unwrap_or_else(|| "solidb".to_string());

                // SEC-025: refuse plaintext-HTTP non-loopback session storage,
                // and require auth. Sessions hold authenticated `user_id`s,
                // so anyone on the network path between the app and SoliDB
                // could otherwise read or forge user identity.
                if !insecure {
                    check_solidb_host(&host, self.has_solidb_auth())?;
                }

                let mut store =
                    crate::interpreter::builtins::session_solidb::SolidbSessionStore::new(
                        host, database,
                    );
                if let Some(collection) = self.solidb_collection.clone() {
                    store = store.with_collection(collection);
                }
                let store = store
                    .with_auth(
                        self.solidb_api_key.clone(),
                        self.solidb_username.clone(),
                        self.solidb_password.clone(),
                    )
                    .with_max_age(max_age);
                Ok(Arc::new(store))
            }
            SessionDriver::Solikv => {
                let host = self
                    .solikv_host
                    .clone()
                    .unwrap_or_else(|| "localhost".to_string());
                let port = self.solikv_port.unwrap_or(6380);

                // SEC-026: SoliKV's RESP transport is plaintext TCP — the
                // `auth_token` is sent as a `AUTH` command in the clear,
                // so a passive sniff equals full session takeover. There
                // is no rustls path on `RespPool`; refuse non-loopback
                // hosts unless the operator explicitly opts in (same
                // `SOLI_SESSION_ALLOW_INSECURE_HTTP` knob as SEC-025).
                if !insecure {
                    check_solikv_host(&host)?;
                }

                let store = crate::interpreter::builtins::session_solikv::SolikvSessionStore::new(
                    host,
                    port,
                    self.solikv_token.clone(),
                )
                .with_ttl(self.ttl);
                Ok(Arc::new(store))
            }
            SessionDriver::Cookie => {
                let secret = self
                    .secret
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        "cookie session driver requires a secret: set SOLI_SESSION_SECRET \
                     (32+ random characters) or pass {\"secret\": ...} to session_configure"
                            .to_string()
                    })?;
                let store = crate::interpreter::builtins::session_cookie::CookieSessionStore::new(
                    secret, self.ttl,
                )?;
                Ok(Arc::new(store))
            }
        }
    }
}

fn check_solidb_host(host: &str, has_auth: bool) -> Result<(), String> {
    if is_loopback_session_host(host) {
        return Ok(());
    }
    if !host.starts_with("https://") {
        return Err(format!(
            "SoliDB session storage refuses plaintext HTTP for non-loopback host '{}'. \
             Use https:// or set SOLI_SESSION_ALLOW_INSECURE_HTTP=1 (only when the network path is trusted).",
            host
        ));
    }
    if !has_auth {
        return Err(format!(
            "SoliDB session storage requires authentication for non-loopback host '{}'. \
             Set SOLI_SOLIDB_API_KEY or SOLI_SOLIDB_USERNAME / SOLI_SOLIDB_PASSWORD, or set SOLI_SESSION_ALLOW_INSECURE_HTTP=1.",
            host
        ));
    }
    Ok(())
}

fn check_solikv_host(host: &str) -> Result<(), String> {
    if is_loopback_session_host(host) {
        return Ok(());
    }
    Err(format!(
        "SoliKV session storage is plaintext TCP and refuses non-loopback host '{}'. \
         Move SoliKV to loopback or set SOLI_SESSION_ALLOW_INSECURE_HTTP=1 (only when the network path is trusted).",
        host
    ))
}

/// SEC-025: true when the operator has explicitly opted into plaintext /
/// no-auth session storage via `SOLI_SESSION_ALLOW_INSECURE_HTTP=1`, or in a
/// test run. Use sparingly — this disables the same-VPC TLS/auth requirement.
fn insecure_session_store_allowed(test_run: bool, setting: Option<&str>) -> bool {
    test_run || matches!(setting, Some("1" | "true" | "yes"))
}

/// Session settings for the application on this thread.
///
/// Per application, and among the most consequential: the TTL, the cookie
/// attributes and — through `SOLI_SESSION_SECRET` — the key that seals a
/// cookie-driver session. Two applications sharing this would share the
/// sealing key, which means either could mint a session the other trusts.
static SESSION_CONFIG: TenantValue<SessionConfig> =
    TenantValue::read_mostly(SessionConfig::default);

/// The live session store for the application on this thread.
///
/// SEC-038: built from the env-derived config so `SOLI_SESSION_TTL` is honored
/// from the first request, not just after an explicit `session_configure`
/// call. Falls back to a TTL-aware in-memory store if the configured backend
/// errors at boot.
///
/// Per application for the same reason as the config, and one more: a session
/// id is looked up by key, so a shared store would resolve one application's id
/// inside another.
static CURRENT_STORE: TenantValue<Arc<dyn SessionStore>> = TenantValue::read_mostly(default_store);

fn default_store() -> Arc<dyn SessionStore> {
    let cfg = SessionConfig::default();
    cfg.create_store().unwrap_or_else(|e| {
        // Loud, not silent: a misconfigured driver (missing secret, bad
        // SoliDB host) downgrading to in-memory is exactly the kind of
        // surprise an operator needs to see in the logs.
        eprintln!(
            "[session] falling back to in_memory driver: {} (requested driver: {})",
            e, cfg.driver
        );
        Arc::new(InMemorySessionStore::new().with_max_age(Duration::from_secs(cfg.ttl)))
    })
}

pub fn get_session_config() -> SessionConfig {
    SESSION_CONFIG.read(|cfg| cfg.clone())
}

pub fn configure_session(config: SessionConfig) -> Result<(), String> {
    // Built before either lock is taken: `create_store` can reach SoliDB or
    // SoliKV, and neither of these values should be held across that.
    let store = config.create_store()?;
    CURRENT_STORE.write(|current| *current = store);
    SESSION_CONFIG.write(|cfg| *cfg = config);
    Ok(())
}

pub fn get_current_store() -> Arc<dyn SessionStore> {
    CURRENT_STORE.read(Arc::clone)
}

/// Session data with expiration.
/// Stores data as JSON values for thread safety.
#[derive(Clone)]
struct Session {
    data: HashMap<String, JsonValue>,
    last_accessed: Instant,
    /// When the session began, for the absolute lifetime
    /// (`SOLI_SESSION_MAX_LIFETIME`, see `session_lifetime`).
    created: Instant,
}

impl Session {
    fn new() -> Self {
        let now = Instant::now();
        Self {
            data: HashMap::new(),
            last_accessed: now,
            created: now,
        }
    }

    fn touch(&mut self) {
        self.last_accessed = Instant::now();
    }

    /// Idle past `max_age`, or past the absolute lifetime.
    fn is_expired(&self, max_age: Duration) -> bool {
        ended(
            self.last_accessed.elapsed(),
            max_age,
            self.created.elapsed(),
            super::session_lifetime::max_lifetime_secs(),
        )
    }

    /// A quarter of the TTL has passed since the last refresh.
    fn wants_refresh(&self, max_age: Duration) -> bool {
        past_quarter(self.last_accessed.elapsed(), max_age)
    }
}

fn ended(idle: Duration, max_age: Duration, age: Duration, max_lifetime_secs: u64) -> bool {
    let outlived = max_lifetime_secs > 0 && age > Duration::from_secs(max_lifetime_secs);
    idle > max_age || outlived
}

fn past_quarter(idle: Duration, max_age: Duration) -> bool {
    idle > max_age / 4
}

/// Thread-safe in-memory session store.
///
/// In production (the common case when apps do not call `session_configure`),
/// this store must not grow unbounded. Three things keep it in check:
///
/// * an expiry sweep, triggered every 1000th new session or every 30s of wall
///   time. It is armed from `create_session` and `exists` too, because the
///   serve path never calls `get_or_create` — before that, a server's expired
///   sessions were never removed at all;
/// * the map is split into `IN_MEMORY_SESSION_SHARDS` independently locked
///   shards, so the sweep holds one shard at a time instead of stalling every
///   request behind a single write lock;
/// * a hard cap (`SOLI_SESSION_MAX_IN_MEMORY`, default 100 000, `0` = no cap).
///   A new session past the cap evicts the expired sessions of a shard first,
///   then the least recently used tenth of it.
pub struct InMemorySessionStore {
    shards: Box<[RwLock<HashMap<String, Session>>]>,
    hasher: std::collections::hash_map::RandomState,
    /// Sessions across all shards. Adjusted under the shard's write lock, by
    /// exactly what that lock's holder inserted or removed.
    len: AtomicUsize,
    max_age: Duration,
    /// `0` means no cap.
    max_sessions: usize,
    insert_counter: AtomicU64,
    cleanup_interval: Duration,
    /// Origin for `last_cleanup_ms`, so the time trigger is one atomic load.
    epoch: Instant,
    last_cleanup_ms: AtomicU64,
    /// Set while a sweep runs, so concurrent triggers don't sweep twice.
    sweeping: AtomicBool,
}

/// Independently locked shards of the in-memory session map.
const IN_MEMORY_SESSION_SHARDS: usize = 16;

/// Default for `SOLI_SESSION_MAX_IN_MEMORY`.
const DEFAULT_MAX_IN_MEMORY_SESSIONS: usize = 100_000;

fn max_in_memory_sessions_from_env() -> usize {
    max_in_memory_sessions(
        crate::platform::env::var("SOLI_SESSION_MAX_IN_MEMORY")
            .ok()
            .as_deref(),
    )
}

fn max_in_memory_sessions(setting: Option<&str>) -> usize {
    setting
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(DEFAULT_MAX_IN_MEMORY_SESSIONS)
}

type SessionShard = HashMap<String, Session>;

impl InMemorySessionStore {
    fn new() -> Self {
        let shards: Vec<RwLock<SessionShard>> = (0..IN_MEMORY_SESSION_SHARDS)
            .map(|_| RwLock::new(HashMap::new()))
            .collect();
        Self {
            shards: shards.into_boxed_slice(),
            hasher: std::collections::hash_map::RandomState::new(),
            len: AtomicUsize::new(0),
            max_age: Duration::from_secs(24 * 60 * 60),
            max_sessions: max_in_memory_sessions_from_env(),
            insert_counter: AtomicU64::new(0),
            cleanup_interval: IN_MEMORY_SESSION_CLEANUP_INTERVAL,
            epoch: Instant::now(),
            last_cleanup_ms: AtomicU64::new(0),
            sweeping: AtomicBool::new(false),
        }
    }

    /// SEC-038: thread `SOLI_SESSION_TTL` into the in-memory store so
    /// short-session apps don't silently fall back to 24h.
    pub fn with_max_age(mut self, max_age: Duration) -> Self {
        self.max_age = max_age;
        self
    }

    /// Cap the number of sessions held (`0` = no cap).
    pub fn with_max_sessions(mut self, max_sessions: usize) -> Self {
        self.max_sessions = max_sessions;
        self
    }

    #[cfg(test)]
    fn with_cleanup_interval(mut self, interval: Duration) -> Self {
        self.cleanup_interval = interval;
        self
    }

    /// Sessions currently held, expired or not.
    pub fn session_count(&self) -> usize {
        self.len.load(Ordering::Relaxed)
    }

    fn shard_index(&self, session_id: &str) -> usize {
        (self.hasher.hash_one(session_id) as usize) % self.shards.len()
    }

    fn read_shard(&self, session_id: &str) -> std::sync::RwLockReadGuard<'_, SessionShard> {
        self.shards[self.shard_index(session_id)]
            .read()
            .unwrap_or_else(|p| p.into_inner())
    }

    fn write_shard_at(&self, index: usize) -> std::sync::RwLockWriteGuard<'_, SessionShard> {
        self.shards[index]
            .write()
            .unwrap_or_else(|p| p.into_inner())
    }

    fn write_shard(&self, session_id: &str) -> std::sync::RwLockWriteGuard<'_, SessionShard> {
        self.write_shard_at(self.shard_index(session_id))
    }

    fn live_mut<'a>(&self, shard: &'a mut SessionShard, id: &str) -> Option<&'a mut Session> {
        shard
            .get_mut(id)
            .filter(|session| !session.is_expired(self.max_age))
    }

    fn now_ms(&self) -> u64 {
        self.epoch.elapsed().as_millis() as u64
    }

    /// Sweep expired sessions when the count or time trigger is due.
    fn maybe_cleanup(&self, count_trigger: bool) {
        let due_by_time = self
            .now_ms()
            .saturating_sub(self.last_cleanup_ms.load(Ordering::Relaxed))
            >= self.cleanup_interval.as_millis() as u64;
        if count_trigger || due_by_time {
            self.cleanup();
        }
    }

    /// Store `session` under `session_id`, making room first when the store
    /// is at its cap.
    fn insert(&self, session_id: String, session: Session) {
        let count = self.insert_counter.fetch_add(1, Ordering::Relaxed);
        self.maybe_cleanup(count.is_multiple_of(1000));

        if self.max_sessions > 0 && self.len.load(Ordering::Relaxed) >= self.max_sessions {
            self.evict_for(&session_id);
        }

        let mut shard = self.write_shard(&session_id);
        if shard.insert(session_id, session).is_none() {
            self.len.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Make room for one session: starting at the shard `session_id` lands
    /// in, drop that shard's expired sessions, or failing any, its least
    /// recently used tenth. Only one shard is locked at a time.
    fn evict_for(&self, session_id: &str) {
        let start = self.shard_index(session_id);
        for offset in 0..self.shards.len() {
            let mut shard = self.write_shard_at((start + offset) % self.shards.len());
            let before = shard.len();
            shard.retain(|_, session| !session.is_expired(self.max_age));
            let mut removed = before - shard.len();

            if removed == 0 && !shard.is_empty() {
                let batch = (shard.len() / 10).max(1);
                let mut by_age: Vec<(Instant, String)> = shard
                    .iter()
                    .map(|(id, session)| (session.last_accessed, id.clone()))
                    .collect();
                by_age.sort_unstable_by_key(|(accessed, _)| *accessed);
                by_age.truncate(batch);
                removed = by_age.len();
                for (_, id) in by_age {
                    shard.remove(&id);
                }
            }

            if removed > 0 {
                self.len.fetch_sub(removed, Ordering::Relaxed);
                return;
            }
        }
    }

    fn remove(&self, session_id: &str) -> Option<Session> {
        let mut shard = self.write_shard(session_id);
        let removed = shard.remove(session_id);
        if removed.is_some() {
            self.len.fetch_sub(1, Ordering::Relaxed);
        }
        removed
    }
}

/// How often the in-memory session store will voluntarily run expiry cleanup,
/// even if the request counter has not yet hit the old 1000-request threshold.
/// This is critical for low-traffic prod deployments (or "just testing" a
/// complex app) that use the default in_memory driver and would otherwise
/// accumulate sessions for a very long time.
const IN_MEMORY_SESSION_CLEANUP_INTERVAL: Duration = Duration::from_secs(30);

impl SessionStore for InMemorySessionStore {
    fn exists(&self, session_id: &str) -> bool {
        // Every request carrying a session cookie passes here, so this is what
        // arms the time-based sweep on a server that mints few sessions.
        self.maybe_cleanup(false);
        let refresh = match self.read_shard(session_id).get(session_id) {
            Some(session) if !session.is_expired(self.max_age) => {
                // A read keeps the session alive too (the TTL moved only on
                // writes), refreshed once a quarter of the TTL has passed.
                session.wants_refresh(self.max_age)
            }
            _ => return false,
        };
        if refresh {
            if let Some(session) = self.write_shard(session_id).get_mut(session_id) {
                session.touch();
            }
        }
        true
    }

    fn get_or_create(&self, session_id: &str) -> String {
        if self.exists(session_id) {
            return session_id.to_string();
        }
        let new_id = Uuid::new_v4().to_string();
        self.insert(new_id.clone(), Session::new());
        new_id
    }

    fn create_session(&self) -> String {
        let session_id = Uuid::new_v4().to_string();
        self.insert(session_id.clone(), Session::new());
        session_id
    }

    fn get(&self, session_id: &str, key: &str) -> Option<JsonValue> {
        self.read_shard(session_id)
            .get(session_id)
            // Expiry is checked on read, not only by the periodic sweep. The
            // sweep runs every 30s (or every 1000th new session), so a session
            // stayed usable for up to half a minute past its TTL — the disk,
            // SoliDB and SoliKV drivers already checked on read.
            .filter(|session| !session.is_expired(self.max_age))
            .and_then(|s| s.data.get(key).cloned())
    }

    fn set(&self, session_id: &str, key: &str, value: JsonValue) {
        let mut shard = self.write_shard(session_id);
        if let Some(session) = self.live_mut(&mut shard, session_id) {
            session.touch();
            session.data.insert(key.to_string(), value);
        }
    }

    fn delete(&self, session_id: &str, key: &str) -> Option<JsonValue> {
        let mut shard = self.write_shard(session_id);
        let session = self.live_mut(&mut shard, session_id)?;
        session.touch();
        session.data.remove(key)
    }

    fn destroy(&self, session_id: &str) {
        self.remove(session_id);
    }

    fn regenerate(&self, old_id: &str) -> String {
        let new_id = Uuid::new_v4().to_string();
        let mut session = self
            .remove(old_id)
            .filter(|session| !session.is_expired(self.max_age))
            .unwrap_or_else(Session::new);
        // A new session: its absolute lifetime starts again.
        session.created = Instant::now();
        session.touch();
        self.insert(new_id.clone(), session);
        new_id
    }

    fn cleanup(&self) {
        if self
            .sweeping
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            return; // another thread is sweeping right now
        }
        // Stamp first, so the time trigger doesn't fire on every call while
        // this sweep walks the shards.
        self.last_cleanup_ms.store(self.now_ms(), Ordering::Relaxed);
        for index in 0..self.shards.len() {
            let mut shard = self.write_shard_at(index);
            let before = shard.len();
            shard.retain(|_, session| !session.is_expired(self.max_age));
            self.len.fetch_sub(before - shard.len(), Ordering::Relaxed);
        }
        self.sweeping.store(false, Ordering::Release);
    }

    fn driver_name(&self) -> &'static str {
        "in_memory"
    }
}

// Thread-local current session ID (set per-request from cookie).
crate::request_local! {
    static CURRENT_SESSION_ID: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// Set the current session ID for this request.
pub fn set_current_session_id(session_id: Option<String>) {
    CURRENT_SESSION_ID.with(|id| {
        *id.borrow_mut() = session_id;
    });
}

/// Get the current session ID for this request.
pub fn get_current_session_id() -> Option<String> {
    soli_ctx::render_reads::note_request();
    CURRENT_SESSION_ID.with(|id| id.borrow().clone())
}

// Response cookies accumulated during request handling via set_cookie().
// Tuple: (name, value, attribute suffix like "; Path=/; HttpOnly") — the
// attributes are validated and rendered at set time, emitted verbatim.
crate::request_local! {
    static RESPONSE_COOKIES: RefCell<Vec<(String, String, String)>> =
        const { RefCell::new(Vec::new()) };
}

/// Clear any response cookies accumulated from a previous request.
pub fn clear_response_cookies() {
    RESPONSE_COOKIES.with(|c| c.borrow_mut().clear());
}

/// Reject cookie name/value characters that would let a caller inject extra
/// cookie attributes (`;`) or split/abort the `Set-Cookie` header
/// (CR/LF/NUL/control chars). The name additionally must be a token (no `=`
/// or whitespace). Blocks both the cookie-attribute-injection (scope widening)
/// and the header-injection DoS at the source.
fn validate_cookie_pair(name: &str, value: &str) -> Result<(), String> {
    let has_ctl_or_semi = |s: &str| s.bytes().any(|b| b < 0x20 || b == 0x7f || b == b';');
    if name.is_empty() {
        return Err("set_cookie() name must not be empty".to_string());
    }
    if has_ctl_or_semi(name) || name.bytes().any(|b| b == b'=' || b == b' ') {
        return Err(
            "set_cookie() name contains a forbidden character (control char, ';', '=', or space)"
                .to_string(),
        );
    }
    if has_ctl_or_semi(value) {
        return Err(
            "set_cookie() value contains a forbidden character (control char or ';')".to_string(),
        );
    }
    Ok(())
}

/// Store a response cookie with a pre-validated attribute suffix.
pub fn set_response_cookie_with_attrs(name: &str, value: &str, attrs: &str) {
    // Trip the response cache dirty flag so a stale cached body
    // can't be returned without the new Set-Cookie header.
    crate::template::response_cache::mark_response_dirty();
    RESPONSE_COOKIES.with(|c| {
        c.borrow_mut()
            .push((name.to_string(), value.to_string(), attrs.to_string()))
    });
}

/// Drain all accumulated response cookies (called in `serve::finalize::finish`).
pub fn take_response_cookies() -> Vec<(String, String, String)> {
    RESPONSE_COOKIES.with(|c| std::mem::take(&mut *c.borrow_mut()))
}

/// Last-written value of a response cookie set earlier in this request, if
/// any. Lets `read_cookie` honor the same-request read-your-write contract
/// without waiting for the value to round-trip through the browser.
pub fn peek_response_cookie(name: &str) -> Option<String> {
    RESPONSE_COOKIES.with(|c| {
        c.borrow()
            .iter()
            .rev()
            .find(|(n, _, _)| n == name)
            .map(|(_, v, _)| v.clone())
    })
}

/// Parse a Cookie header string into a HashMap of name -> value.
pub fn parse_cookies_from_header(cookie_header: Option<&str>) -> HashMap<String, String> {
    let mut cookies = HashMap::new();
    let header = match cookie_header {
        Some(h) => h,
        None => return cookies,
    };
    for cookie in header.split(';') {
        let cookie = cookie.trim();
        if cookie.is_empty() {
            continue;
        }
        if let Some(pos) = cookie.find('=') {
            let name = cookie[..pos].trim().to_string();
            let value = cookie[pos + 1..].trim().to_string();
            // The first of two cookies with one name wins, as in Rack: a
            // browser sends the most specific path, then the oldest, first.
            // The last one won, which is the one a sibling subdomain can plant
            // (cookie tossing), forcing its session on the user.
            if !name.is_empty() {
                cookies.entry(name).or_insert(value);
            }
        }
    }
    cookies
}

/// Parse a Cookie header directly into Soli `HashPairs`, ready to drop into
/// the request hash. Same parsing rules as `parse_cookies_from_header`
/// (split on `;`, trim name and value, first duplicate wins) without the
/// intermediate `HashMap` — the request path parses the header exactly once.
pub fn parse_cookie_pairs(cookie_header: Option<&str>) -> HashPairs {
    use crate::interpreter::value::HashKey;
    let mut pairs = HashPairs::default();
    let header = match cookie_header {
        Some(h) => h,
        None => return pairs,
    };
    for cookie in header.split(';') {
        let cookie = cookie.trim();
        if cookie.is_empty() {
            continue;
        }
        if let Some(pos) = cookie.find('=') {
            let name = cookie[..pos].trim();
            let value = cookie[pos + 1..].trim();
            // First duplicate wins: see `parse_cookies_from_header`.
            if !name.is_empty() && !pairs.contains_key(&HashKey::String(name.into())) {
                pairs.insert(HashKey::String(name.into()), Value::String(value.into()));
            }
        }
    }
    pairs
}

/// Derive the session ID from an already-parsed cookie map (the single-parse
/// request path). SEC-077 precedence preserved: `__Host-session_id` wins over
/// plain `session_id` when both are present.
pub fn session_id_from_cookie_pairs(cookies: &HashPairs) -> Option<String> {
    use crate::interpreter::value::StrKey;
    let read = |name: &str| match cookies.get(&StrKey(name)) {
        Some(Value::String(s)) => Some(s.clone()),
        _ => None,
    };
    read("__Host-session_id")
        .or_else(|| read("session_id"))
        .map(|s| s.to_string())
}

/// Get or create a session for the given cookie value.
/// Returns the session ID to use (may be new if expired or invalid).
///
/// SEC-053: validates the cookie value against the UUID-v4 hyphenated
/// shape we generate before passing it to any backend. Without this
/// check, an attacker-controlled cookie could push very long strings
/// (memory amplification on the in-memory / SoliKV stores) or values
/// containing control bytes (log injection in `eprintln!` paths) into
/// the backend layer. Only the disk store had its own input
/// validation; centralising it here closes the gap for every
/// implementor.
#[cfg(test)]
pub fn ensure_session(cookie_session_id: Option<&str>) -> String {
    let store = get_current_store();
    // The cookie driver's "session ID" is the sealed payload itself, which is
    // never UUID-shaped — it gets its own plausibility guard (length cap +
    // base64url alphabet) with the same SEC-053 goals.
    if store.driver_name() == "cookie" {
        return match cookie_session_id {
            Some(v)
                if crate::interpreter::builtins::session_cookie::is_plausible_sealed_value(v) =>
            {
                store.get_or_create(v)
            }
            _ => store.create_session(),
        };
    }
    match cookie_session_id {
        Some(id) if is_valid_session_id(id) => store.get_or_create(id),
        _ => store.create_session(),
    }
}

/// Resolve the session for a request without creating one on a miss.
///
/// `ensure_session` answers a cookie that names no known session by minting and
/// **persisting** a fresh empty one — an insert in memory, a file on disk, a
/// document in SoliDB, a `SET` in SoliKV. A cookie-less request is already
/// handled lazily (nothing exists until the first write), so the only thing a
/// well-formed-but-unknown id bought was unauthenticated storage growth:
/// `curl -H "Cookie: session_id=$(uuidgen)"` in a loop wrote a session per
/// request, unbounded, with the disk driver additionally rescanning the whole
/// directory every thousandth request.
///
/// Returning `None` here puts an unknown cookie on the same lazy path as no
/// cookie at all: it costs nothing until the app actually stores something.
/// The session a WebSocket or LiveView frame runs under, from the session
/// cookie its socket was opened with.
///
/// With the cookie driver the session *is* the sealed cookie, and its state
/// lives in a thread-local for the length of a request: a realtime frame has
/// to put its own there, and take whatever the last request left away —
/// otherwise the handler read the previous visitor's session on that worker
/// (`session_get("user_id")` answered for somebody else). The other drivers
/// look a session up by id on each read, so the id is held to its format
/// here and nothing is fetched per frame.
pub fn resolve_realtime_session(cookie_session_id: Option<&str>) -> Option<String> {
    crate::interpreter::builtins::session_cookie::clear_request_state();
    let cookie_session_id = cookie_session_id?;
    if get_current_store().driver_name() == "cookie" {
        return resolve_existing_session(Some(cookie_session_id));
    }
    is_valid_session_id(cookie_session_id).then(|| cookie_session_id.to_string())
}

pub fn resolve_existing_session(cookie_session_id: Option<&str>) -> Option<String> {
    let cookie_session_id = cookie_session_id?;
    let store = get_current_store();

    if store.driver_name() == "cookie" {
        // The cookie driver's "id" is the sealed payload; opening it is the
        // whole read, and there is nothing to persist on a miss.
        return crate::interpreter::builtins::session_cookie::is_plausible_sealed_value(
            cookie_session_id,
        )
        .then(|| store.get_or_create(cookie_session_id));
    }

    if !is_valid_session_id(cookie_session_id) {
        return None;
    }
    // A store that does not answer leaves the id as it is: a request that uses
    // its session raises, it does not run as a visitor who signed out.
    on_store(|store| store.exists(cookie_session_id))
        .unwrap_or(true)
        .then(|| cookie_session_id.to_string())
}

/// Run one call of the session store, and raise what it could not do: a
/// session read from a store that is down is not an empty session.
pub fn on_store<T>(call: impl FnOnce(&dyn SessionStore) -> T) -> Result<T, String> {
    use super::{session_lifetime as lifetime, session_request_cache as memo};
    if memo::in_request() {
        if let Some(failure) = lifetime::failure() {
            return Err(failure);
        }
    } else {
        lifetime::clear_failure();
    }
    let answer = call(&*get_current_store());
    match lifetime::failure() {
        Some(failure) => Err(failure),
        None => Ok(answer),
    }
}

/// The id of the session to write to, created when there is none.
fn id_to_write() -> Result<String, String> {
    if let Some(id) = get_current_session_id() {
        return Ok(id);
    }
    let id = on_store(|store| store.create_session())?;
    set_current_session_id(Some(id.clone()));
    Ok(id)
}

/// The stable id of the live session a request's `Cookie` header names, or
/// `None` — for code that answers before the request pipeline resolved a
/// session. The value matches what [`get_current_session_id`] reports once a
/// request is inside the pipeline, under every driver.
pub fn existing_session_id_from_cookie(cookie_header: Option<&str>) -> Option<String> {
    let raw = extract_session_id_from_cookie(cookie_header)?;
    get_current_store().existing_id(&raw)
}

/// SEC-053: a session ID must be a UUID-v4 in 36-char hyphenated form
/// (the exact shape every store mints via `Uuid::new_v4().to_string()`).
/// Anything else — too long, wrong alphabet, embedded control bytes,
/// path-traversal — gets rejected here so the backends only ever see
/// well-formed IDs.
pub fn is_valid_session_id(id: &str) -> bool {
    id.len() == 36 && Uuid::parse_str(id).is_ok()
}

/// Extract session ID from Cookie header. SEC-077: when the deployment runs
/// with `SOLI_SESSION_HOST_PREFIX=1`, the server emits the cookie under the
/// `__Host-session_id` name; this read path now accepts both that prefixed
/// form and the plain `session_id` form so requests are still recognised.
/// `__Host-session_id` takes precedence when both are present (the prefixed
/// cookie carries the `__Host-` browser guarantees, so prefer it over a
/// plain replay smuggled in by an attacker on the same host).
pub fn extract_session_id_from_cookie(cookie_header: Option<&str>) -> Option<String> {
    let cookies = cookie_header?;
    let mut host_prefixed: Option<String> = None;
    let mut plain: Option<String> = None;
    for cookie in cookies.split(';') {
        let cookie = cookie.trim();
        // First duplicate wins: see `parse_cookies_from_header`.
        if let Some(value) = cookie.strip_prefix("__Host-session_id=") {
            host_prefixed.get_or_insert_with(|| value.to_string());
        } else if let Some(value) = cookie.strip_prefix("session_id=") {
            plain.get_or_insert_with(|| value.to_string());
        }
    }
    host_prefixed.or(plain)
}

/// Create Set-Cookie header value for session.
///
/// SEC-038: `Max-Age` reflects the configured `SOLI_SESSION_TTL` so the
/// browser drops the cookie on the same schedule the server expires the
/// stored session. The previous hardcoded 86400 silently kept cookies
/// alive for 24h regardless of the operator's TTL setting.
///
/// SEC-079: when the configured `SameSite` is `None`, the `Secure` flag is
/// forced on regardless of the caller-detected request scheme. Browsers
/// reject `SameSite=None` cookies that lack `Secure`, so the previous
/// behaviour silently emitted a cookie the browser would refuse — leaving
/// session-bearing cross-site flows broken under HTTP and tempting
/// operators into insecure workarounds. Self-correcting (always Secure on
/// SameSite=None) is preferable to hard-failing startup; the docs reflect
/// the implicit pairing.
pub fn create_session_cookie(session_id: &str, secure: bool) -> String {
    let (max_age, same_site, host_prefix) =
        SESSION_CONFIG.read(|cfg| (cfg.ttl, cfg.same_site, cfg.host_prefix));
    // SEC-079: SameSite=None requires Secure per browser policy.
    let secure = secure || same_site == SameSite::None;
    let secure_flag = if secure { "; Secure" } else { "" };
    let cookie_name = if host_prefix && secure {
        "__Host-session_id"
    } else {
        "session_id"
    };
    format!(
        "{}={}; Path=/; HttpOnly; SameSite={}; Max-Age={}{}",
        cookie_name, session_id, same_site, max_age, secure_flag
    )
}

/// Return a Set-Cookie header value iff the active session ID differs from
/// the one the client sent — i.e. we created a session lazily, the cookie
/// was expired/invalid and `ensure_session` minted a replacement, or the
/// controller called `session_regenerate`. Returns None when no cookie
/// refresh is needed.
pub fn session_cookie_if_changed(
    current: Option<&str>,
    cookie: Option<&str>,
    secure: bool,
) -> Option<String> {
    match current {
        Some(sid) if Some(sid) != cookie => Some(create_session_cookie(sid, secure)),
        _ => None,
    }
}

/// Driver-aware Set-Cookie decision for the end of a request.
///
/// ID-based drivers emit a cookie only when the session ID changed (lazy
/// creation, expired/invalid replacement, `session_regenerate`) — the
/// existing `session_cookie_if_changed` rule. The cookie driver instead
/// carries the whole payload in the cookie, so it emits whenever the session
/// was written to (or the incoming blob had to be replaced); comparing IDs
/// would be meaningless there because the resolved ID (an internal UUID)
/// never equals the sealed cookie value.
pub fn finalize_session_cookie(
    current: Option<&str>,
    cookie: Option<&str>,
    secure: bool,
) -> Option<String> {
    // Read in place, on every request: a clone of the store would have every
    // core write to its reference count.
    let sealed = CURRENT_STORE
        .read(|store| (store.driver_name() == "cookie").then(|| store.outgoing_cookie_value()));
    match sealed {
        Some(sealed) => sealed.map(|sealed| create_session_cookie(&sealed, secure)),
        None => session_cookie_if_changed(current, cookie, secure),
    }
}

/// Serializes the tests that swap the session store or config with those that
/// need `get_current_store()` to stay the same store for their whole run — in
/// this module and in its neighbours (`flash`).
#[cfg(test)]
pub(crate) static SESSION_STORE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Store `value` under `key` in the current session, creating the session on
/// first write so a first-time visitor (no Cookie header) still gets a
/// persisted session and a Set-Cookie. What `session_set` and `flash` share.
pub fn write_session_value(key: &str, value: JsonValue) -> Result<(), String> {
    let id = id_to_write()?;
    on_store(|store| store.set(&id, key, value))
}

/// Register session builtins in the given environment.
pub fn register_session_builtins(env: &mut Environment) {
    // session_get(key) -> Value or null
    env.define(
        "session_get".to_string(),
        Value::NativeFunction(NativeFunction::new("session_get", Some(1), |args| {
            let key = match &args[0] {
                Value::String(s) => s.clone(),
                other => {
                    return Err(format!(
                        "session_get() expects string key, got {}",
                        other.type_name()
                    ))
                }
            };

            let session_id = get_current_session_id();
            match session_id {
                Some(id) => Ok(on_store(|store| store.get(&id, &key))?
                    .map(|json| json_to_value(&json))
                    .unwrap_or(Value::Null)),
                None => Ok(Value::Null),
            }
        })),
    );

    // session_set(key, value) -> null
    env.define(
        "session_set".to_string(),
        Value::NativeFunction(NativeFunction::new("session_set", Some(2), |args| {
            let key = match &args[0] {
                Value::String(s) => s.clone(),
                other => {
                    return Err(format!(
                        "session_set() expects string key, got {}",
                        other.type_name()
                    ))
                }
            };

            let value = &args[1];
            let json_value = value_to_json(value)?;
            write_session_value(&key, json_value)?;

            Ok(Value::Null)
        })),
    );

    // session_delete(key) -> deleted value or null
    env.define(
        "session_delete".to_string(),
        Value::NativeFunction(NativeFunction::new("session_delete", Some(1), |args| {
            let key = match &args[0] {
                Value::String(s) => s.clone(),
                other => {
                    return Err(format!(
                        "session_delete() expects string key, got {}",
                        other.type_name()
                    ))
                }
            };

            if let Some(id) = get_current_session_id() {
                return Ok(on_store(|store| store.delete(&id, &key))?
                    .map(|json| json_to_value(&json))
                    .unwrap_or(Value::Null));
            }

            Ok(Value::Null)
        })),
    );

    // session_destroy() -> null
    env.define(
        "session_destroy".to_string(),
        Value::NativeFunction(NativeFunction::new("session_destroy", Some(0), |_args| {
            if let Some(id) = get_current_session_id() {
                let driver = on_store(|store| {
                    store.destroy(&id);
                    store.driver_name()
                })?;
                // An empty session takes its place, as Rails' `reset_session`
                // does. The request went on with the dead id, so a
                // `session_set` or `flash` after the destroy was written
                // nowhere, and no Set-Cookie told the client its id was gone.
                // The new id differs from the cookie, so the end of the
                // request sends one. (The cookie driver replaces its own
                // state in `destroy` and keeps the id it resolved.)
                if driver != "cookie" {
                    set_current_session_id(Some(on_store(|store| store.create_session())?));
                }
            }
            Ok(Value::Null)
        })),
    );

    // session_id() -> String
    env.define(
        "session_id".to_string(),
        Value::NativeFunction(NativeFunction::new("session_id", Some(0), |_args| {
            Ok(get_current_session_id()
                .map(|s| Value::String(s.into()))
                .unwrap_or(Value::Null))
        })),
    );

    // session_regenerate() -> String (new ID)
    env.define(
        "session_regenerate".to_string(),
        Value::NativeFunction(NativeFunction::new(
            "session_regenerate",
            Some(0),
            |_args| {
                let new_id = match get_current_session_id() {
                    Some(old_id) => on_store(|store| store.regenerate(&old_id))?,
                    None => on_store(|store| store.create_session())?,
                };
                set_current_session_id(Some(new_id.clone()));
                Ok(Value::String(new_id.into()))
            },
        )),
    );

    // session_has(key) -> Bool
    env.define(
        "session_has".to_string(),
        Value::NativeFunction(NativeFunction::new("session_has", Some(1), |args| {
            let key = match &args[0] {
                Value::String(s) => s.clone(),
                other => {
                    return Err(format!(
                        "session_has() expects string key, got {}",
                        other.type_name()
                    ))
                }
            };

            if let Some(id) = get_current_session_id() {
                return Ok(Value::Bool(
                    on_store(|store| store.get(&id, &key))?.is_some(),
                ));
            }

            Ok(Value::Bool(false))
        })),
    );

    // session_driver() -> String
    env.define(
        "session_driver".to_string(),
        Value::NativeFunction(NativeFunction::new("session_driver", Some(0), |_args| {
            Ok(Value::String(
                get_current_store().driver_name().to_string().into(),
            ))
        })),
    );

    // session_configure(options) -> Bool
    env.define(
        "session_configure".to_string(),
        Value::NativeFunction(NativeFunction::new("session_configure", Some(1), |args| {
            let options = match &args[0] {
                Value::Hash(h) => h.borrow().clone(),
                other => {
                    return Err(format!(
                        "session_configure() expects hash options, got {}",
                        other.type_name()
                    ))
                }
            };

            let mut config = get_session_config();

            for (k, v) in options.iter() {
                let key = match k {
                    crate::interpreter::value::HashKey::String(s) => s.clone(),
                    _ => continue,
                };

                match key.as_ref() {
                    "driver" => {
                        if let Value::String(s) = v {
                            config.driver = s.parse().map_err(|e: String| e)?;
                        }
                    }
                    "path" => {
                        if let Value::String(s) = v {
                            config.path = Some(s.clone().to_string());
                        }
                    }
                    "solidb_host" | "solidb_addr" => {
                        if let Value::String(s) = v {
                            config.solidb_host = Some(s.clone().to_string());
                        }
                    }
                    "solidb_database" | "database" => {
                        if let Value::String(s) = v {
                            config.solidb_database = Some(s.clone().to_string());
                        }
                    }
                    "solidb_collection" | "collection" => {
                        if let Value::String(s) = v {
                            config.solidb_collection = Some(s.clone().to_string());
                        }
                    }
                    "solidb_api_key" | "api_key" => {
                        if let Value::String(s) = v {
                            config.solidb_api_key = Some(s.clone().to_string());
                        }
                    }
                    "solidb_username" | "username" => {
                        if let Value::String(s) = v {
                            config.solidb_username = Some(s.clone().to_string());
                        }
                    }
                    "solidb_password" | "password" => {
                        if let Value::String(s) = v {
                            config.solidb_password = Some(s.clone().to_string());
                        }
                    }
                    "solikv_host" => {
                        if let Value::String(s) = v {
                            config.solikv_host = Some(s.clone().to_string());
                        }
                    }
                    "solikv_port" | "port" => {
                        if let Value::Int(i) = v {
                            let port = u16::try_from(*i)
                                .ok()
                                .filter(|port| *port > 0)
                                .ok_or_else(|| format!("session_configure: port {} is out of range", i))?;
                            config.solikv_port = Some(port);
                        }
                    }
                    "solikv_token" | "token" => {
                        if let Value::String(s) = v {
                            config.solikv_token = Some(s.clone().to_string());
                        }
                    }
                    "secret" => {
                        if let Value::String(s) = v {
                            config.secret = Some(s.clone().to_string());
                        }
                    }
                    "ttl" => {
                        if let Value::Int(i) = v {
                            // A negative TTL became a huge u64 (sessions that
                            // never expire).
                            if *i <= 0 {
                                return Err(format!(
                                    "session_configure: ttl must be a positive number of seconds, got {}",
                                    i
                                ));
                            }
                            config.ttl = *i as u64;
                        }
                    }
                    _ => {}
                }
            }

            configure_session(config)?;
            Ok(Value::Bool(true))
        })),
    );

    // session_config() -> Hash
    env.define(
        "session_config".to_string(),
        Value::NativeFunction(NativeFunction::new("session_config", Some(0), |_args| {
            let config = get_session_config();
            let mut hash: HashPairs = HashPairs::default();

            hash.insert(
                crate::interpreter::value::HashKey::String("driver".into()),
                Value::String(config.driver.to_string().into()),
            );

            if let Some(ref path) = config.path {
                hash.insert(
                    crate::interpreter::value::HashKey::String("path".into()),
                    Value::String(path.clone().into()),
                );
            }
            if let Some(ref host) = config.solidb_host {
                hash.insert(
                    crate::interpreter::value::HashKey::String("solidb_host".into()),
                    Value::String(host.clone().into()),
                );
            }
            if let Some(ref db) = config.solidb_database {
                hash.insert(
                    crate::interpreter::value::HashKey::String("solidb_database".into()),
                    Value::String(db.clone().into()),
                );
            }
            if let Some(ref col) = config.solidb_collection {
                hash.insert(
                    crate::interpreter::value::HashKey::String("solidb_collection".into()),
                    Value::String(col.clone().into()),
                );
            }
            if let Some(ref host) = config.solikv_host {
                hash.insert(
                    crate::interpreter::value::HashKey::String("solikv_host".into()),
                    Value::String(host.clone().into()),
                );
            }
            if let Some(port) = config.solikv_port {
                hash.insert(
                    crate::interpreter::value::HashKey::String("solikv_port".into()),
                    Value::Int(port as i64),
                );
            }
            // Whether a token is set, not the token: this hash reaches app
            // code, and from there a debug view or a log.
            if config.solikv_token.is_some() {
                hash.insert(
                    crate::interpreter::value::HashKey::String("solikv_token".into()),
                    Value::String("[set]".into()),
                );
            }
            hash.insert(
                crate::interpreter::value::HashKey::String("ttl".into()),
                Value::Int(config.ttl as i64),
            );

            Ok(Value::Hash(Rc::new(RefCell::new(hash))))
        })),
    );

    // csrf_token() -> String — the per-session CSRF token, created on first
    // use. `csrf_field()` / `csrf_meta_tag()` in views and the scaffolded
    // forms embed it; the server verifies it on state-changing requests
    // whenever the client sends one (`_csrf_token` param / `X-CSRF-Token`
    // header).
    env.define(
        "csrf_token".to_string(),
        Value::NativeFunction(NativeFunction::new("csrf_token", Some(0), |_args| {
            Ok(Value::String(ensure_csrf_token()?.into()))
        })),
    );
}

/// Session key holding the per-session CSRF token.
pub const CSRF_SESSION_KEY: &str = "_csrf_token";

/// Read the current session's CSRF token without creating one. Used by the
/// server's verification path: a request that never embedded a token has
/// nothing to verify against.
pub fn current_csrf_token() -> Result<Option<String>, String> {
    let Some(id) = get_current_session_id() else {
        return Ok(None);
    };
    Ok(on_store(|store| store.get(&id, CSRF_SESSION_KEY))?
        .and_then(|json| json.as_str().map(str::to_string)))
}

/// Get-or-create the current session's CSRF token (lazily creating the
/// session itself, like `session_set`, so a first-time visitor's form still
/// round-trips).
pub fn ensure_csrf_token() -> Result<String, String> {
    // The token makes the rendered page per-session: never serve it from the
    // static-response cache.
    crate::template::response_cache::mark_response_dirty();
    if let Some(existing) = current_csrf_token()? {
        return Ok(existing);
    }
    let token = Uuid::new_v4().simple().to_string();
    let id = id_to_write()?;
    on_store(|store| store.set(&id, CSRF_SESSION_KEY, JsonValue::String(token.clone())))?;
    Ok(token)
}

/// Register cookie-related builtins (set_cookie) that are available in all
/// contexts (controllers, views, middleware).
pub fn register_cookie_builtins(env: &mut Environment) {
    // set_cookie(name, value, options?) -> Null
    env.define(
        "set_cookie".to_string(),
        Value::NativeFunction(NativeFunction::new("set_cookie", None, |args| {
            use super::cookie_jar::SealMode;
            let name = match args.first() {
                Some(Value::String(s)) => s.clone(),
                Some(other) => {
                    return Err(format!(
                        "set_cookie() expects string name, got {}",
                        other.type_name()
                    ))
                }
                None => return Err("set_cookie() requires a name".to_string()),
            };
            // Sealing options are consumed before the value is read: in
            // sealed modes the value may be any JSON-serializable Soli value,
            // not just a string.
            let (seal_mode, seal_max_age) = match args.get(2) {
                Some(Value::Hash(options)) => seal_options(&options.borrow())?,
                _ => (SealMode::Plain, None),
            };
            let value = match seal_mode {
                SealMode::Plain => match args.get(1) {
                    Some(Value::String(s)) => s.to_string(),
                    Some(other) => {
                        return Err(format!(
                            "set_cookie() expects string value, got {} (pass {{\"signed\": true}} \
                             or {{\"encrypted\": true}} to store structured values)",
                            other.type_name()
                        ))
                    }
                    None => return Err("set_cookie() requires a value".to_string()),
                },
                SealMode::Encrypted | SealMode::Signed => {
                    let raw = args
                        .get(1)
                        .ok_or_else(|| "set_cookie() requires a value".to_string())?;
                    let json = crate::interpreter::value::value_to_json(raw)?;
                    let jar = super::cookie_jar::current_jar()?;
                    if seal_mode == SealMode::Encrypted {
                        jar.seal_encrypted(&name, &json, seal_max_age)?
                    } else {
                        jar.seal_signed(&name, &json, seal_max_age)?
                    }
                }
            };
            validate_cookie_pair(&name, &value)?;
            let attrs = match args.get(2) {
                // Build from an empty option set rather than hardcoding the
                // string: the hardcoded form skipped `build_cookie_attributes`
                // and with it `SOLI_FORCE_SECURE_COOKIES`, so a two-argument
                // `set_cookie("remember_me", token)` shipped a credential with
                // no `Secure` even when the operator had declared the app
                // TLS-only. An empty set yields the same `; Path=/`.
                None | Some(Value::Null) => {
                    build_cookie_attributes(&crate::interpreter::value::HashPairs::default())?
                }
                Some(Value::Hash(options)) => build_cookie_attributes(&options.borrow())?,
                Some(other) => {
                    return Err(format!(
                        "set_cookie() options must be a hash, got {}",
                        other.type_name()
                    ))
                }
            };
            set_response_cookie_with_attrs(&name, &value, &attrs);
            Ok(Value::Null)
        })),
    );
}

/// Extract the sealing directives from `set_cookie`'s options hash:
/// `"encrypted"`/`"signed"` booleans (mutually exclusive) plus the `max_age`
/// the sealed payload embeds as its own expiry. Attribute keys are validated
/// separately by `build_cookie_attributes`.
fn seal_options(
    options: &crate::interpreter::value::HashPairs,
) -> Result<(super::cookie_jar::SealMode, Option<u64>), String> {
    use super::cookie_jar::SealMode;
    use crate::interpreter::value::HashKey;

    let mut mode = SealMode::Plain;
    let mut max_age = None;
    for (k, v) in options.iter() {
        let HashKey::String(key) = k else {
            return Err("set_cookie() option keys must be strings".to_string());
        };
        match key.as_ref() {
            "encrypted" | "signed" => match v {
                Value::Bool(true) => {
                    if mode != SealMode::Plain {
                        return Err(
                            "set_cookie() options \"encrypted\" and \"signed\" are mutually exclusive"
                                .to_string(),
                        );
                    }
                    mode = if key.as_ref() == "encrypted" {
                        SealMode::Encrypted
                    } else {
                        SealMode::Signed
                    };
                }
                Value::Bool(false) => {}
                other => {
                    return Err(format!(
                        "set_cookie() {} must be a boolean, got {}",
                        key,
                        other.type_name()
                    ))
                }
            },
            "max_age" => {
                if let Value::Int(n) = v {
                    if *n >= 0 {
                        max_age = Some(*n as u64);
                    }
                }
                // Invalid max_age raises in build_cookie_attributes.
            }
            _ => {}
        }
    }
    Ok((mode, max_age))
}

/// Render `set_cookie`'s options hash into a validated Set-Cookie attribute
/// suffix. Supported keys: `path` (default "/"), `max_age` (seconds; 0
/// expires the cookie immediately), `expires` (RFC-1123 date string),
/// `http_only`, `secure` (booleans), `same_site` ("Lax"/"Strict"/"None"),
/// `domain`; `encrypted`/`signed` are accepted but handled upstream by
/// `seal_options`. Unknown keys raise so typos can't silently weaken a cookie.
fn build_cookie_attributes(
    options: &crate::interpreter::value::HashPairs,
) -> Result<String, String> {
    use crate::interpreter::value::HashKey;

    let string_attr = |v: &Value, key: &str| -> Result<String, String> {
        match v {
            Value::String(s) => {
                let has_ctl_or_semi = s.bytes().any(|b| b < 0x20 || b == 0x7f || b == b';');
                if has_ctl_or_semi {
                    return Err(format!(
                        "set_cookie() {} contains a forbidden character (control char or ';')",
                        key
                    ));
                }
                Ok(s.to_string())
            }
            other => Err(format!(
                "set_cookie() {} must be a string, got {}",
                key,
                other.type_name()
            )),
        }
    };

    let mut path = "/".to_string();
    let mut attrs = String::new();
    let mut secure = false;
    let mut same_site: Option<&'static str> = None;

    for (k, v) in options.iter() {
        let HashKey::String(key) = k else {
            return Err("set_cookie() option keys must be strings".to_string());
        };
        match key.as_ref() {
            "path" => path = string_attr(v, "path")?,
            "max_age" => match v {
                Value::Int(n) if *n >= 0 => attrs.push_str(&format!("; Max-Age={}", n)),
                _ => {
                    return Err(
                        "set_cookie() max_age must be a non-negative integer (seconds)"
                            .to_string(),
                    )
                }
            },
            "expires" => attrs.push_str(&format!("; Expires={}", string_attr(v, "expires")?)),
            "http_only" => {
                if matches!(v, Value::Bool(true)) {
                    attrs.push_str("; HttpOnly");
                }
            }
            "secure" => secure = matches!(v, Value::Bool(true)),
            "same_site" => {
                let raw = string_attr(v, "same_site")?;
                same_site = Some(match raw.to_ascii_lowercase().as_str() {
                    "lax" => "Lax",
                    "strict" => "Strict",
                    "none" => "None",
                    _ => {
                        return Err(format!(
                            "set_cookie() same_site must be \"Lax\", \"Strict\" or \"None\", got \"{}\"",
                            raw
                        ))
                    }
                });
            }
            "domain" => attrs.push_str(&format!("; Domain={}", string_attr(v, "domain")?)),
            // Sealing directives, consumed upstream by `seal_options` before
            // the value was sealed — they are not Set-Cookie attributes.
            "encrypted" | "signed" => {}
            other => {
                return Err(format!(
                    "set_cookie() unknown option \"{}\" (path, max_age, expires, http_only, secure, same_site, domain, encrypted, signed)",
                    other
                ))
            }
        }
    }

    if let Some(value) = same_site {
        attrs.push_str(&format!("; SameSite={}", value));
    }

    // Two reasons a cookie gets `Secure` beyond the caller asking for it:
    //
    // - SEC-079: browsers reject `SameSite=None` without `Secure`, so a
    //   cookie built that way would be silently dropped. The session-cookie
    //   builder has always self-corrected here; `set_cookie` did not, which
    //   made the footgun reachable from application code.
    // - SEC-028: `enable_force_secure_cookies()` /
    //   `SOLI_FORCE_SECURE_COOKIES=1` is the operator saying "this app is
    //   always behind TLS". That used to cover only the framework's own
    //   `session_id` cookie, leaving every application credential —
    //   remember-me tokens above all — to be transmitted in the clear on any
    //   plaintext request. The knob means the whole jar.
    if secure
        || same_site == Some("None")
        || super::secure_cookies::is_force_secure_cookies_enabled()
    {
        attrs.push_str("; Secure");
    }

    Ok(format!("; Path={}{}", path, attrs))
}

#[cfg(test)]
mod cookie_attribute_tests {
    use super::build_cookie_attributes;
    use crate::interpreter::value::HashPairs;
    use std::sync::atomic::Ordering;

    /// The two-argument `set_cookie` builds from an empty option set, so it must
    /// pick up `SOLI_FORCE_SECURE_COOKIES` like every other path. It used to
    /// hardcode `"; Path=/"` and skip this function entirely, shipping
    /// application credentials with no `Secure` on a TLS-only app.
    ///
    /// One `#[test]`: the flag is process-global.
    #[test]
    fn empty_options_honour_force_secure_cookies() {
        let flag = crate::interpreter::builtins::secure_cookies::force_secure_flag();

        flag.store(false, Ordering::Relaxed);
        let plain = build_cookie_attributes(&HashPairs::default()).unwrap();
        assert_eq!(plain, "; Path=/", "no options, no forcing");

        flag.store(true, Ordering::Relaxed);
        let forced = build_cookie_attributes(&HashPairs::default()).unwrap();
        assert_eq!(forced, "; Path=/; Secure", "forcing must reach this path");

        flag.store(false, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    //! End-to-end integration tests for the session layer.
    //!
    //! These exercise the actual native-function closures that the interpreter
    //! invokes, driving the same get_current_store() + CURRENT_SESSION_ID thread-local
    //! that a real HTTP request uses. They simulate the request lifecycle
    //! (resolve cookie → run handler → diff IDs for Set-Cookie) without
    //! standing up a full interpreter + router.
    //!
    //! Regression coverage:
    //! - session_set on a request with no Cookie header must persist and
    //!   cause a Set-Cookie to be emitted (previously a silent no-op).
    //! - session_regenerate must emit a Set-Cookie carrying the new ID,
    //!   otherwise the client's cookie points at a deleted session after
    //!   login (previously the new ID was dropped on the floor).
    use super::*;
    use serde_json::json;

    /// Look up a registered native function by name and invoke it.
    fn call_fn(env: &Environment, name: &str, args: &[Value]) -> Result<Value, String> {
        match env.get(name) {
            Some(Value::NativeFunction(f)) => (f.func)(args),
            other => panic!("expected NativeFunction for {name}, got {other:?}"),
        }
    }

    fn fresh_env() -> Environment {
        // Reset the thread-local so tests sharing a thread don't leak state.
        set_current_session_id(None);
        let mut env = Environment::new();
        register_session_builtins(&mut env);
        env
    }

    fn options_hash(pairs: &[(&str, Value)]) -> crate::interpreter::value::HashPairs {
        use crate::interpreter::value::HashKey;
        let mut map = crate::interpreter::value::HashPairs::default();
        for (k, v) in pairs {
            map.insert(HashKey::String((*k).into()), v.clone());
        }
        map
    }

    /// set_cookie's options hash renders into a validated attribute suffix
    /// (remember-me cookies need Max-Age + HttpOnly + SameSite).
    #[test]
    fn cookie_attributes_render_and_validate() {
        let attrs = build_cookie_attributes(&options_hash(&[
            ("max_age", Value::Int(2_592_000)),
            ("http_only", Value::Bool(true)),
            ("same_site", Value::String("lax".into())),
        ]))
        .unwrap();
        assert!(attrs.starts_with("; Path=/"));
        assert!(attrs.contains("; Max-Age=2592000"));
        assert!(attrs.contains("; HttpOnly"));
        assert!(attrs.contains("; SameSite=Lax"));

        // max_age 0 expires immediately (logout path).
        let attrs = build_cookie_attributes(&options_hash(&[("max_age", Value::Int(0))])).unwrap();
        assert!(attrs.contains("; Max-Age=0"));

        // Injection through an attribute value is rejected.
        let err = build_cookie_attributes(&options_hash(&[(
            "path",
            Value::String("/; Secure".into()),
        )]))
        .unwrap_err();
        assert!(err.contains("forbidden character"), "got: {err}");

        // Unknown keys raise instead of silently weakening the cookie.
        let err =
            build_cookie_attributes(&options_hash(&[("httponly", Value::Bool(true))])).unwrap_err();
        assert!(err.contains("unknown option"), "got: {err}");

        // Bad SameSite value raises.
        let err = build_cookie_attributes(&options_hash(&[(
            "same_site",
            Value::String("sideways".into()),
        )]))
        .unwrap_err();
        assert!(err.contains("same_site"), "got: {err}");
    }

    /// SEC-079, now on the application jar too: a `SameSite=None` cookie
    /// without `Secure` is dropped by every modern browser. `set_cookie` used
    /// to emit exactly that shape, so the cookie silently never arrived.
    #[test]
    fn set_cookie_samesite_none_implies_secure() {
        let attrs = build_cookie_attributes(&options_hash(&[(
            "same_site",
            Value::String("none".into()),
        )]))
        .unwrap();
        assert!(attrs.contains("; SameSite=None"), "{attrs}");
        assert!(attrs.contains("; Secure"), "{attrs}");
        assert_eq!(attrs.matches("Secure").count(), 1, "{attrs}");
    }

    /// SEC-028 widened: the "always behind TLS" operator switch has to cover
    /// application cookies, not just the framework's `session_id`. The
    /// scaffolded remember-me token is a 30-day credential and was the
    /// motivating case — it was emitted without `Secure`.
    #[test]
    fn force_secure_cookies_applies_to_application_cookies() {
        use std::sync::atomic::Ordering;

        let plain =
            build_cookie_attributes(&options_hash(&[("http_only", Value::Bool(true))])).unwrap();
        assert!(!plain.contains("Secure"), "{plain}");

        super::super::secure_cookies::FORCE_SECURE_COOKIES.store(true, Ordering::Relaxed);
        let forced =
            build_cookie_attributes(&options_hash(&[("http_only", Value::Bool(true))])).unwrap();
        super::super::secure_cookies::FORCE_SECURE_COOKIES.store(false, Ordering::Relaxed);

        assert!(forced.contains("; Secure"), "{forced}");
        assert_eq!(forced.matches("Secure").count(), 1, "{forced}");
    }

    /// The attribute suffix survives the store → drain round-trip that the
    /// response writer consumes.
    #[test]
    fn response_cookies_carry_attributes() {
        clear_response_cookies();
        set_response_cookie_with_attrs("plain", "v", "; Path=/");
        set_response_cookie_with_attrs("remember", "abc", "; Path=/; Max-Age=60; HttpOnly");
        let drained = take_response_cookies();
        assert_eq!(drained.len(), 2);
        assert_eq!(drained[0].2, "; Path=/");
        assert_eq!(drained[1].2, "; Path=/; Max-Age=60; HttpOnly");
    }

    /// SEC-025: loopback host detection accepts the names that
    /// `is_blocked_host` does in the SSRF guard.
    #[test]
    fn loopback_session_host_accepts_known_loopbacks() {
        for host in [
            "127.0.0.1",
            "localhost",
            "localhost:8080",
            "http://127.0.0.1:6745",
            "https://localhost",
            "user:pass@127.0.0.1:8080",
            "[::1]",
            "[::1]:8080",
            "::1",
            "127.0.0.1/",
            "localhost.local",
        ] {
            assert!(
                is_loopback_session_host(host),
                "expected `{}` to be loopback",
                host
            );
        }
    }

    /// SEC-025: non-loopback hosts must be flagged as remote so the
    /// gate refuses plaintext / no-auth traffic.
    #[test]
    fn loopback_session_host_rejects_remote() {
        for host in [
            "db.internal:8080",
            "10.0.0.1:8080",
            "http://example.com",
            "https://soli.example.com:6745",
            "192.168.1.1",
        ] {
            assert!(
                !is_loopback_session_host(host),
                "expected `{}` to NOT be loopback",
                host
            );
        }
    }

    /// First-time visitor: no Cookie header, handler writes to the session.
    /// session_set must create a session on demand, persist the value, and
    /// leave the thread-local pointing at the new ID so `serve::finalize::finish`
    /// can emit Set-Cookie.
    #[test]
    fn session_set_lazily_creates_session_when_no_cookie() {
        let _guard = GLOBAL_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let env = fresh_env();
        let cookie_session_id: Option<String> = None;
        set_current_session_id(cookie_session_id.clone());

        call_fn(
            &env,
            "session_set",
            &[Value::String("user_id".into()), Value::Int(42)],
        )
        .unwrap();

        let current = get_current_session_id().expect("session should be created lazily");
        assert_eq!(
            get_current_store().get(&current, "user_id"),
            Some(json!(42)),
            "value must persist under the newly created session"
        );

        // Simulate `serve::finalize::finish`: Set-Cookie must carry the new ID.
        let cookie = session_cookie_if_changed(Some(&current), cookie_session_id.as_deref(), false)
            .expect("expected Set-Cookie for lazily created session");
        assert!(cookie.contains(&format!("session_id={current}")));
    }

    /// session_regenerate on login rotates the ID, migrates data, and
    /// destroys the old ID. The response must carry a Set-Cookie for
    /// the new ID, or the browser keeps using the deleted cookie.
    #[test]
    fn session_regenerate_migrates_data_and_emits_new_cookie() {
        let _guard = GLOBAL_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let env = fresh_env();

        // Prime a session as if an earlier request had created one.
        let old_id = get_current_store().create_session();
        get_current_store().set(&old_id, "flash", json!("hello"));
        set_current_session_id(Some(old_id.clone()));
        let cookie_session_id = Some(old_id.clone());

        // Login-style flow: regenerate, then write user_id.
        let new_id = match call_fn(&env, "session_regenerate", &[]).unwrap() {
            Value::String(s) => s,
            other => panic!("expected String session id, got {other:?}"),
        };
        assert_ne!(&*new_id, old_id.as_str(), "regenerate must mint a new ID");

        call_fn(
            &env,
            "session_set",
            &[Value::String("user_id".into()), Value::Int(42)],
        )
        .unwrap();

        assert!(
            get_current_store().get(&old_id, "flash").is_none(),
            "old session ID must be destroyed after regenerate"
        );
        assert_eq!(
            get_current_store().get(&new_id, "flash"),
            Some(json!("hello")),
            "data must move from old ID to new ID"
        );
        assert_eq!(get_current_store().get(&new_id, "user_id"), Some(json!(42)));
        assert_eq!(get_current_session_id().as_deref(), Some(new_id.as_ref()));

        let cookie = session_cookie_if_changed(
            get_current_session_id().as_deref(),
            cookie_session_id.as_deref(),
            true,
        )
        .expect("expected Set-Cookie carrying the rotated ID");
        assert!(cookie.contains(&format!("session_id={new_id}")));
        assert!(cookie.contains("Secure"), "secure flag must propagate");
    }

    /// session_regenerate with no prior session (e.g. first-request login)
    /// should still produce a usable, cookie-emitted session.
    #[test]
    fn session_regenerate_creates_session_when_none_active() {
        let _guard = GLOBAL_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let env = fresh_env();
        set_current_session_id(None);

        let new_id = match call_fn(&env, "session_regenerate", &[]).unwrap() {
            Value::String(s) => s,
            other => panic!("expected String, got {other:?}"),
        };
        assert_eq!(get_current_session_id().as_deref(), Some(new_id.as_ref()));
        assert!(session_cookie_if_changed(Some(&new_id), None, false).is_some());
    }

    /// Across two simulated requests, a session written on request #1 must
    /// be readable on request #2 when the client echoes the cookie.
    #[test]
    fn session_persists_across_requests_via_cookie() {
        let _guard = GLOBAL_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let env = fresh_env();

        // --- Request 1: no cookie, handler writes user_id.
        set_current_session_id(None);
        call_fn(
            &env,
            "session_set",
            &[Value::String("user_id".into()), Value::Int(42)],
        )
        .unwrap();
        let issued_id = get_current_session_id().expect("request 1 must create a session");
        set_current_session_id(None); // end of request 1

        // --- Request 2: client sends the cookie back.
        let cookie_session_id = Some(issued_id.clone());
        let resolved = ensure_session(cookie_session_id.as_deref());
        assert_eq!(
            resolved, issued_id,
            "ensure_session must reuse an existing cookie ID"
        );
        set_current_session_id(Some(resolved.clone()));

        let got = call_fn(&env, "session_get", &[Value::String("user_id".into())]).unwrap();
        match got {
            Value::Int(n) => assert_eq!(n, 42),
            other => panic!("expected stored user_id, got {other:?}"),
        }

        // No Set-Cookie on request 2 since the ID didn't change.
        assert!(session_cookie_if_changed(
            get_current_session_id().as_deref(),
            cookie_session_id.as_deref(),
            false,
        )
        .is_none());
    }

    /// ensure_session mints a replacement when the cookie's ID is unknown
    /// (e.g. after a server restart). `serve::finalize::finish` must notice and
    /// refresh the client's cookie.
    #[test]
    fn unknown_cookie_id_triggers_replacement_and_set_cookie() {
        let _guard = GLOBAL_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _env = fresh_env();
        let stale = "00000000-0000-0000-0000-000000000000".to_string();
        let cookie_session_id = Some(stale.clone());

        let resolved = ensure_session(cookie_session_id.as_deref());
        assert_ne!(resolved, stale, "unknown cookie ID must be replaced");
        set_current_session_id(Some(resolved.clone()));

        let cookie =
            session_cookie_if_changed(Some(&resolved), cookie_session_id.as_deref(), false)
                .expect("Set-Cookie must be emitted when the cookie ID was replaced");
        assert!(cookie.contains(&format!("session_id={resolved}")));
    }

    /// Install this tenant's session config outright.
    fn put_config(next: SessionConfig) {
        SESSION_CONFIG.write(|cfg| *cfg = next);
    }

    /// Serialize tests that mutate the tenant's session config or store. Every
    /// test here runs on the primary tenant, and cargo runs a module's tests in
    /// parallel by default,
    /// and these globals are read by every other test in this module.
    /// Taken BOTH by the tests that mutate the globals AND by the lifecycle
    /// tests above that depend on `get_current_store()` returning the same
    /// store for their whole duration — without the latter,
    /// `configure_session_swaps_store_at_runtime` racing a lifecycle test
    /// makes its session data vanish mid-test (observed as a flaky
    /// "data must move from old ID to new ID" failure).
    use super::SESSION_STORE_TEST_LOCK as GLOBAL_LOCK;

    /// SEC-038: SOLI_SESSION_TTL must drive Set-Cookie's Max-Age and the
    /// in-memory store's expiry, not silently fall back to 24h.
    #[test]
    fn session_ttl_threads_through_to_cookie_and_store() {
        let _guard = GLOBAL_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let prev = get_session_config();
        SESSION_CONFIG.write(|cfg| cfg.ttl = 300);
        let cookie = create_session_cookie("abc", false);
        assert!(
            cookie.contains("Max-Age=300"),
            "expected Max-Age=300 from configured TTL, got: {}",
            cookie
        );

        // The in-memory store created via SessionConfig::create_store
        // must honor the TTL — verify by constructing a short-TTL config
        // and checking is_expired sees a near-zero max_age.
        let mut short = prev.clone();
        short.ttl = 0;
        let store = short.create_store().expect("in-memory store");
        // Drive a get_or_create + immediate cleanup; with ttl=0 every
        // session is immediately expired and pruned.
        let id = store.create_session();
        store.cleanup();
        assert!(
            store.get(&id, "anything").is_none(),
            "ttl=0 must expire newly created session on cleanup"
        );

        // Restore.
        put_config(prev);
    }

    /// SEC-079: SameSite=Lax / Strict cookies follow the caller's request-
    /// scheme detection (no Secure on plain HTTP); SameSite=None always
    /// carries Secure even when the caller passes `secure=false`, because
    /// browsers reject `SameSite=None` without `Secure`.
    #[test]
    fn samesite_lax_omits_secure_on_plain_http() {
        let _guard = GLOBAL_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let prev = get_session_config();
        SESSION_CONFIG.write(|cfg| cfg.same_site = SameSite::Lax);
        let cookie = create_session_cookie("abc", false);
        assert!(cookie.contains("SameSite=Lax"), "{}", cookie);
        assert!(!cookie.contains("Secure"), "{}", cookie);
        put_config(prev);
    }

    #[test]
    fn samesite_strict_omits_secure_on_plain_http() {
        let _guard = GLOBAL_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let prev = get_session_config();
        SESSION_CONFIG.write(|cfg| cfg.same_site = SameSite::Strict);
        let cookie = create_session_cookie("abc", false);
        assert!(cookie.contains("SameSite=Strict"), "{}", cookie);
        assert!(!cookie.contains("Secure"), "{}", cookie);
        put_config(prev);
    }

    #[test]
    fn samesite_none_forces_secure_even_on_plain_http() {
        // SEC-079: a `SameSite=None` cookie without `Secure` is rejected by
        // every modern browser; emit Secure regardless of the caller's
        // scheme detection so the cookie stays useful.
        let _guard = GLOBAL_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let prev = get_session_config();
        SESSION_CONFIG.write(|cfg| cfg.same_site = SameSite::None);
        let cookie = create_session_cookie("abc", false);
        assert!(cookie.contains("SameSite=None"), "{}", cookie);
        assert!(
            cookie.contains("; Secure"),
            "SameSite=None must always carry Secure: {}",
            cookie
        );
        put_config(prev);
    }

    #[test]
    fn samesite_none_secure_idempotent_when_caller_already_secure() {
        // The auto-Secure for SameSite=None must not double up the flag
        // when the caller already detected HTTPS.
        let _guard = GLOBAL_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let prev = get_session_config();
        SESSION_CONFIG.write(|cfg| cfg.same_site = SameSite::None);
        let cookie = create_session_cookie("abc", true);
        assert_eq!(
            cookie.matches("Secure").count(),
            1,
            "Secure must appear exactly once: {}",
            cookie
        );
        put_config(prev);
    }

    /// SEC-038a: configure_session must swap the live store at runtime.
    /// Previously the lazily-built SessionStoreManager cached one Arc clone
    /// at first access, so dispatch kept going to the original store
    /// regardless of subsequent configure_session() calls.
    #[test]
    fn configure_session_swaps_store_at_runtime() {
        let _guard = GLOBAL_LOCK.lock().unwrap_or_else(|p| p.into_inner());

        // Snapshot and rebuild the default store so the test starts clean.
        let prev_cfg = get_session_config();
        configure_session(prev_cfg.clone()).expect("reset to default config");

        let store_before = get_current_store();
        let id = store_before.create_session();
        store_before.set(&id, "marker", json!("before-swap"));
        assert_eq!(store_before.get(&id, "marker"), Some(json!("before-swap")));

        // Swap to a fresh in-memory store via configure_session — same
        // driver, but a brand-new instance. After the swap, the old key
        // must be invisible because dispatch goes through the new store.
        let mut next_cfg = prev_cfg.clone();
        next_cfg.driver = SessionDriver::InMemory;
        configure_session(next_cfg).expect("swap to fresh in-memory store");

        let store_after = get_current_store();
        assert!(
            !Arc::ptr_eq(&store_before, &store_after),
            "configure_session must replace the underlying store"
        );
        assert!(
            store_after.get(&id, "marker").is_none(),
            "post-swap dispatch must hit the new store, not the cached old one"
        );

        // Restore.
        configure_session(prev_cfg).expect("restore previous config");
    }

    /// End-to-end flow for the encrypted cookie driver, driving the same
    /// builtins + finalize path a real request uses: a write on request 1
    /// emits a sealed Set-Cookie; echoing that value on request 2 restores
    /// the session with no server-side state and no cookie re-emission.
    #[test]
    fn cookie_driver_round_trips_session_through_sealed_cookie() {
        let _guard = GLOBAL_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let env = fresh_env();
        let prev_cfg = get_session_config();
        let mut cfg = prev_cfg.clone();
        cfg.driver = SessionDriver::Cookie;
        cfg.secret = Some("0123456789abcdef0123456789abcdef".to_string());
        configure_session(cfg).expect("cookie store must build from a valid secret");

        // --- Request 1: no cookie, handler writes user_id.
        crate::interpreter::builtins::session_cookie::clear_request_state();
        set_current_session_id(None);
        call_fn(
            &env,
            "session_set",
            &[Value::String("user_id".into()), Value::Int(42)],
        )
        .unwrap();
        let set_cookie = finalize_session_cookie(get_current_session_id().as_deref(), None, false)
            .expect("a session write must emit a sealed Set-Cookie");
        let sealed = set_cookie
            .strip_prefix("session_id=")
            .and_then(|rest| rest.split(';').next())
            .expect("session_id cookie in Set-Cookie header")
            .to_string();
        assert!(
            sealed.starts_with("v1."),
            "cookie must carry the sealed payload, got: {sealed}"
        );
        // The thread-local session ID is the internal UUID, never the blob.
        let internal_id = get_current_session_id().expect("session created lazily");
        assert!(is_valid_session_id(&internal_id));
        assert_ne!(internal_id, sealed);

        // --- Request 2: client echoes the sealed cookie back.
        crate::interpreter::builtins::session_cookie::clear_request_state();
        let resolved = ensure_session(Some(&sealed));
        assert_eq!(
            resolved, internal_id,
            "opening the sealed cookie must restore the same session identity"
        );
        set_current_session_id(Some(resolved.clone()));
        let got = call_fn(&env, "session_get", &[Value::String("user_id".into())]).unwrap();
        match got {
            Value::Int(n) => assert_eq!(n, 42),
            other => panic!("expected stored user_id, got {other:?}"),
        }
        // Read-only request: nothing changed, so no Set-Cookie re-emission.
        assert!(finalize_session_cookie(Some(&resolved), Some(&sealed), false).is_none());

        configure_session(prev_cfg).expect("restore previous config");
    }

    #[test]
    fn session_cookie_if_changed_respects_matches_and_absence() {
        assert!(session_cookie_if_changed(None, None, false).is_none());
        assert!(session_cookie_if_changed(None, Some("a"), false).is_none());
        assert!(session_cookie_if_changed(Some("a"), Some("a"), false).is_none());
        assert!(session_cookie_if_changed(Some("a"), Some("b"), false).is_some());
        assert!(session_cookie_if_changed(Some("a"), None, false).is_some());
    }

    #[test]
    fn is_valid_session_id_accepts_freshly_minted_uuid() {
        // SEC-053: every store mints IDs via Uuid::new_v4().to_string();
        // the validator must pass them.
        for _ in 0..8 {
            let id = Uuid::new_v4().to_string();
            assert!(
                is_valid_session_id(&id),
                "freshly minted UUID rejected: {id:?}"
            );
        }
    }

    #[test]
    fn is_valid_session_id_rejects_attacker_shapes() {
        // SEC-053: too long, wrong length, control bytes, traversal,
        // empty — all rejected.
        let too_long = "a".repeat(1024);
        for bad in [
            "",
            "abc",
            "../etc/passwd",
            "session\rinjected",
            "session\nlog",
            "00000000-0000-0000-0000-00000000000",   // 35 chars
            "00000000-0000-0000-0000-0000000000000", // 37 chars
            "ZZZZZZZZ-0000-0000-0000-000000000000",  // bad alphabet
            too_long.as_str(),
        ] {
            assert!(!is_valid_session_id(bad), "expected reject: {bad:?}");
        }
    }

    #[test]
    fn ensure_session_mints_new_when_cookie_id_is_invalid() {
        // SEC-053: an invalid cookie value must not flow into the
        // backend — ensure_session should treat it as no cookie and
        // mint a fresh ID.
        let _guard = GLOBAL_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        set_current_session_id(None);
        let resolved = ensure_session(Some("../etc/passwd\r\n"));
        assert!(
            is_valid_session_id(&resolved),
            "ensure_session returned non-UUID for malformed cookie: {resolved:?}"
        );
    }

    #[test]
    fn extract_session_id_from_cookie_parses_common_shapes() {
        assert_eq!(extract_session_id_from_cookie(None), None);
        assert_eq!(extract_session_id_from_cookie(Some("")), None);
        assert_eq!(
            extract_session_id_from_cookie(Some("session_id=abc")),
            Some("abc".to_string())
        );
        assert_eq!(
            extract_session_id_from_cookie(Some("foo=1; session_id=abc; bar=2")),
            Some("abc".to_string())
        );
        assert_eq!(extract_session_id_from_cookie(Some("foo=1; bar=2")), None);
    }

    #[test]
    fn extract_session_id_from_cookie_reads_host_prefixed_name() {
        // SEC-077: when SOLI_SESSION_HOST_PREFIX=1 the server emits the cookie
        // under `__Host-session_id`; the read path must accept it.
        assert_eq!(
            extract_session_id_from_cookie(Some("__Host-session_id=xyz")),
            Some("xyz".to_string())
        );
        assert_eq!(
            extract_session_id_from_cookie(Some("foo=1; __Host-session_id=xyz; bar=2")),
            Some("xyz".to_string())
        );
    }

    /// Cookie tossing: a sibling subdomain plants a second `session_id`,
    /// which the browser sends after the real one. The first wins, as in Rack.
    #[test]
    fn the_first_of_two_cookies_with_one_name_wins() {
        let header = Some("session_id=real; theme=dark; session_id=planted");
        assert_eq!(
            extract_session_id_from_cookie(header).as_deref(),
            Some("real")
        );
        assert_eq!(
            parse_cookies_from_header(header)
                .get("session_id")
                .map(String::as_str),
            Some("real")
        );
        let pairs = parse_cookie_pairs(header);
        assert_eq!(
            session_id_from_cookie_pairs(&pairs).as_deref(),
            Some("real")
        );
    }

    #[test]
    fn extract_session_id_from_cookie_prefers_host_prefixed_over_plain() {
        // SEC-077: if both names are present, the `__Host-` cookie wins
        // because it carries the browser-enforced Secure / Path=/ / no-Domain
        // guarantees that the plain name lacks.
        assert_eq!(
            extract_session_id_from_cookie(Some("session_id=plain; __Host-session_id=prefixed")),
            Some("prefixed".to_string())
        );
        assert_eq!(
            extract_session_id_from_cookie(Some("__Host-session_id=prefixed; session_id=plain")),
            Some("prefixed".to_string())
        );
    }

    #[test]
    fn session_driver_returns_current_driver() {
        let _guard = GLOBAL_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let env = fresh_env();
        let result = call_fn(&env, "session_driver", &[]).unwrap();
        match result {
            Value::String(s) => assert_eq!(s.as_str(), "in_memory"),
            other => panic!("expected String driver name, got {:?}", other),
        }
    }

    #[test]
    fn session_config_returns_hash() {
        let _guard = GLOBAL_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let env = fresh_env();
        let result = call_fn(&env, "session_config", &[]).unwrap();
        match result {
            Value::Hash(_) => {}
            other => panic!("expected Hash config, got {:?}", other),
        }
    }

    #[test]
    fn session_has_returns_true_for_existing_key() {
        let _guard = GLOBAL_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let env = fresh_env();
        set_current_session_id(None);

        call_fn(
            &env,
            "session_set",
            &[Value::String("key".into()), Value::Int(1)],
        )
        .unwrap();

        let result = call_fn(&env, "session_has", &[Value::String("key".into())]).unwrap();
        match result {
            Value::Bool(b) => assert!(b),
            other => panic!("expected Bool, got {:?}", other),
        }

        let result = call_fn(&env, "session_has", &[Value::String("nonexistent".into())]).unwrap();
        match result {
            Value::Bool(b) => assert!(!b),
            other => panic!("expected Bool, got {:?}", other),
        }
    }

    #[test]
    fn session_delete_returns_previous_value() {
        let _guard = GLOBAL_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let env = fresh_env();
        set_current_session_id(None);

        call_fn(
            &env,
            "session_set",
            &[Value::String("to_delete".into()), Value::Int(42)],
        )
        .unwrap();

        let result = call_fn(&env, "session_delete", &[Value::String("to_delete".into())]).unwrap();

        match result {
            Value::Int(n) => assert_eq!(n, 42),
            other => panic!("expected deleted Int value, got {:?}", other),
        }

        let result = call_fn(&env, "session_delete", &[Value::String("to_delete".into())]).unwrap();
        match result {
            Value::Null => {}
            other => panic!("expected Null for deleted key, got {:?}", other),
        }
    }
}

#[cfg(test)]
#[path = "session_tests.rs"]
mod more_tests;

#[cfg(test)]
#[path = "session_store_tests.rs"]
pub(crate) mod store_tests;

#[cfg(test)]
mod unknown_cookie_tests {
    use super::*;

    /// The growth primitive: any client could send a fresh well-formed UUID per
    /// request and have the server mint and persist an empty session each time,
    /// with no cap. `resolve_existing_session` answers `None` instead, putting
    /// an unknown cookie on the same lazy path as no cookie at all.
    #[test]
    fn an_unknown_session_id_creates_nothing() {
        let store = InMemorySessionStore::new();
        let unknown = Uuid::new_v4().to_string();

        assert!(!store.exists(&unknown), "nothing should exist yet");
        assert!(!store.exists(&unknown), "probing must not create it either");
    }

    /// A real session is still found, or every logged-in request would lose its
    /// session on the next hop.
    #[test]
    fn a_known_session_id_is_found() {
        let store = InMemorySessionStore::new();
        let id = store.create_session();
        assert!(store.exists(&id));
    }

    /// A malformed id never reaches the backend (SEC-053) and is not a session.
    #[test]
    fn a_malformed_session_id_is_not_a_session() {
        assert!(!is_valid_session_id("../../etc/passwd"));
        assert!(!is_valid_session_id(""));
        assert!(is_valid_session_id(&Uuid::new_v4().to_string()));
    }

    /// Expiry is honoured on read, not only by the periodic sweep — the sweep
    /// runs every 30s, so a session outlived its TTL by up to that long.
    #[test]
    fn an_expired_session_is_neither_readable_nor_present() {
        let store = InMemorySessionStore::new().with_max_age(Duration::from_millis(1));
        let id = store.create_session();
        store.set(&id, "user_id", JsonValue::from(7));
        assert_eq!(store.get(&id, "user_id"), Some(JsonValue::from(7)));

        std::thread::sleep(Duration::from_millis(5));
        assert_eq!(
            store.get(&id, "user_id"),
            None,
            "expired data must not read"
        );
        assert!(!store.exists(&id), "an expired session is not present");
    }

    /// The serve path mints sessions with `create_session`, never
    /// `get_or_create`; the expiry sweep must run from there, or a server's
    /// expired sessions are never removed.
    #[test]
    fn creating_a_session_sweeps_expired_ones() {
        let store = InMemorySessionStore::new()
            .with_max_age(Duration::from_millis(1))
            .with_max_sessions(0)
            .with_cleanup_interval(Duration::ZERO);
        store.create_session();
        store.create_session();
        std::thread::sleep(Duration::from_millis(5));

        store.create_session();
        assert_eq!(store.session_count(), 1, "expired sessions must be removed");
    }

    /// A request that only reads its cookie arms the sweep too.
    #[test]
    fn probing_a_session_sweeps_expired_ones() {
        let store = InMemorySessionStore::new()
            .with_max_age(Duration::from_millis(1))
            .with_max_sessions(0)
            .with_cleanup_interval(Duration::ZERO);
        let id = store.create_session();
        std::thread::sleep(Duration::from_millis(5));

        assert!(!store.exists(&id));
        assert_eq!(store.session_count(), 0);
    }

    /// Past the cap, a new session evicts old ones instead of growing the map.
    #[test]
    fn the_store_never_holds_more_than_its_cap() {
        let store = InMemorySessionStore::new().with_max_sessions(10);
        let mut last = String::new();
        for _ in 0..200 {
            last = store.create_session();
            assert!(store.session_count() <= 10, "cap exceeded");
        }
        assert!(store.exists(&last), "the newest session survives eviction");
    }

    /// Destroy and regenerate keep the count honest.
    #[test]
    fn destroy_and_regenerate_keep_the_count() {
        let store = InMemorySessionStore::new().with_max_sessions(0);
        let first = store.create_session();
        store.set(&first, "user_id", JsonValue::from(1));
        let moved = store.regenerate(&first);
        assert_eq!(store.session_count(), 1);
        assert_eq!(store.get(&moved, "user_id"), Some(JsonValue::from(1)));
        store.destroy(&moved);
        assert_eq!(store.session_count(), 0);
    }
}

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use uuid::Uuid;

use crate::solidb_http::{ConditionalWrite, SoliDBClient, SoliDBError};

use super::model::crud;
use super::rate_limit_shared::{Counters, Held};
use super::session::SessionStore;
use super::session_lifetime::{self as lifetime, id_lock};
use super::session_request_cache as request_cache;

#[derive(Clone, Serialize, Deserialize)]
struct SessionDocument {
    #[serde(rename = "_key")]
    key: String,
    data: HashMap<String, JsonValue>,
    created_at: i64,
    last_accessed: i64,
    /// The revision that was read, which a write replaces (`update_if`).
    #[serde(rename = "_rev", default, skip_serializing)]
    rev: Option<String>,
}

impl SessionDocument {
    fn new(key: String) -> Self {
        let now = lifetime::now_ms();
        Self {
            key,
            data: HashMap::new(),
            created_at: now,
            last_accessed: now,
            rev: None,
        }
    }

    fn touch(&mut self) {
        self.last_accessed = lifetime::now_ms();
    }

    /// Not idle past `max_age`, and not past the absolute lifetime.
    fn is_live(&self, max_age: Duration) -> bool {
        lifetime::live(
            self.last_accessed,
            self.created_at,
            lifetime::now_ms(),
            max_age,
            lifetime::max_lifetime_secs(),
        )
    }
}

pub struct SolidbSessionStore {
    host: String,
    database: String,
    collection: String,
    max_age: Duration,
    request_counter: AtomicU64,
    /// Unix seconds of the last sweep of expired sessions (`cleanup_due`).
    last_cleanup: AtomicU64,
    /// The same for the counters of the rate limits.
    last_count_sweep: AtomicU64,
    /// SEC-025: authenticate worker → SoliDB calls so a network attacker
    /// (or an unrelated tenant on the same DB) can't read or forge
    /// session documents. At most one of {api_key} or {username+password}
    /// is honored (JWT priority is applied inside `SoliDBClient`).
    api_key: Option<String>,
    username: Option<String>,
    password: Option<String>,
}

impl SolidbSessionStore {
    pub fn new(host: String, database: String) -> Self {
        Self {
            host,
            database,
            collection: "sessions".to_string(),
            max_age: Duration::from_secs(24 * 60 * 60),
            request_counter: AtomicU64::new(0),
            last_cleanup: AtomicU64::new(lifetime::now_secs()),
            last_count_sweep: AtomicU64::new(lifetime::now_secs()),
            api_key: None,
            username: None,
            password: None,
        }
    }

    pub fn with_collection(mut self, collection: String) -> Self {
        self.collection = collection;
        self
    }

    /// SEC-038: thread `SOLI_SESSION_TTL` into the SoliDB store so the
    /// document-age expiry matches the operator-configured TTL instead
    /// of falling back to 24h.
    pub fn with_max_age(mut self, max_age: Duration) -> Self {
        self.max_age = max_age;
        self
    }

    /// SEC-025: install auth credentials. Pass `(Some(key), None, None)`
    /// for API-key auth or `(None, Some(user), Some(pass))` for basic
    /// auth. Other combinations leave the request unauthenticated and
    /// are intended for loopback / test runs only.
    pub fn with_auth(
        mut self,
        api_key: Option<String>,
        username: Option<String>,
        password: Option<String>,
    ) -> Self {
        self.api_key = api_key;
        self.username = username;
        self.password = password;
        self
    }

    fn create_client(&self) -> Result<SoliDBClient, SoliDBError> {
        Self::build_client(
            &self.host,
            &self.database,
            &self.api_key,
            &self.username,
            &self.password,
        )
    }

    /// Build a client from owned config, so it can be called off the
    /// request thread (where `&self` isn't available) — see `spawn_cleanup`.
    fn build_client(
        host: &str,
        database: &str,
        api_key: &Option<String>,
        username: &Option<String>,
        password: &Option<String>,
    ) -> Result<SoliDBClient, SoliDBError> {
        let mut client = SoliDBClient::connect(host)?;
        client.set_database(database);
        if let Some(key) = api_key {
            client = client.with_api_key(key);
        } else if let (Some(u), Some(p)) = (username, password) {
            client = client.with_basic_auth(u, p);
        }
        Ok(client)
    }

    /// Delete the rate limit counters whose window has passed.
    fn purge_counters(client: &SoliDBClient) {
        let sdbql =
            format!("FOR doc IN {COUNTERS} FILTER doc.ends < @now REMOVE doc IN {COUNTERS}");
        let now = HashMap::from([("now".to_string(), serde_json::json!(lifetime::now_ms()))]);
        if let Err(e) = client.query(&sdbql, Some(now)) {
            eprintln!("Rate limit cleanup failed: {}", e);
        }
    }

    /// Delete every expired session in one server-side bulk `REMOVE`,
    /// instead of listing up to 1000 docs and firing a separate blocking
    /// HTTP DELETE per expired key. The collection name is operator-set
    /// (never user input), so interpolating it is safe and matches how the
    /// model layer builds SDBQL; the cutoff is a bind var.
    fn purge_expired(client: &SoliDBClient, collection: &str, max_age: Duration) {
        // Idle past the TTL, or created before the absolute lifetime allows.
        let now = lifetime::now_ms();
        let cutoff_ms = lifetime::used_since(now, max_age);
        let born_ms = lifetime::born_since(now, lifetime::max_lifetime_secs());
        let sdbql = format!(
            "FOR doc IN {collection} FILTER doc.last_accessed < @cutoff OR doc.created_at < @born \
             REMOVE doc IN {collection}"
        );
        let mut bind_vars = HashMap::new();
        bind_vars.insert("cutoff".to_string(), serde_json::json!(cutoff_ms));
        bind_vars.insert("born".to_string(), serde_json::json!(born_ms));
        if let Err(e) = client.query(&sdbql, Some(bind_vars)) {
            eprintln!("Session cleanup failed: {}", e);
        }
    }

    /// Run expired-session GC off the request path. Previously `cleanup`
    /// ran synchronously inside `get_or_create` on every 1000th request,
    /// firing up to 1000 sequential blocking SoliDB round-trips — which
    /// stalled whichever request happened to be the 1000th for seconds
    /// with the CPU otherwise idle. Now it's one bulk query on a detached
    /// thread, so no user request ever waits on GC.
    fn spawn_cleanup(&self) {
        let (collection, max_age) = (self.collection.clone(), self.max_age);
        self.spawn(move |client| Self::purge_expired(client, &collection, max_age));
    }

    fn spawn(&self, sweep: impl FnOnce(&SoliDBClient) + Send + 'static) {
        let host = self.host.clone();
        let database = self.database.clone();
        let api_key = self.api_key.clone();
        let username = self.username.clone();
        let password = self.password.clone();

        std::thread::spawn(move || {
            match Self::build_client(&host, &database, &api_key, &username, &password) {
                Ok(client) => sweep(&client),
                Err(e) => eprintln!("Session cleanup: failed to connect to SoliDB: {}", e),
            }
        });
    }

    fn load_session(&self, session_id: &str) -> Result<Option<SessionDocument>, String> {
        let client = self.create_client().map_err(|e| e.to_string())?;
        let doc = client
            .get(&self.collection, session_id)
            .map_err(|e| e.to_string())?;

        match doc {
            Some(d) => {
                let doc: SessionDocument = serde_json::from_value(d)
                    .map_err(|e| format!("Failed to deserialize session: {}", e))?;
                Ok(Some(doc))
            }
            None => Ok(None),
        }
    }

    fn load_live(&self, session_id: &str) -> Option<SessionDocument> {
        lifetime::read_or_log(self.load_session(session_id))
            .flatten()
            .filter(|session| session.is_live(self.max_age))
    }

    /// This store's key in the per-request session memo.
    fn memo_id(&self) -> usize {
        self as *const Self as usize
    }

    /// Read a session through the per-request memo (see
    /// `session_request_cache`): the first read in a request loads it, the
    /// rest answer from memory. Writes do not come through here.
    fn read_session<R>(
        &self,
        session_id: &str,
        f: impl Fn(Option<&SessionDocument>) -> R,
    ) -> Option<R> {
        if let Some(hit) =
            request_cache::with_cached::<SessionDocument, _>(self.memo_id(), session_id, &f)
        {
            return Some(hit);
        }
        let loaded = lifetime::read_or_log(self.load_session(session_id))?;
        let answer = f(loaded.as_ref());
        request_cache::remember(self.memo_id(), session_id, loaded);
        Some(answer)
    }

    // The session's own writes do not arm the durable-write tripwire
    // (`crud::without_durable_mark`): they are the framework's, and a re-run
    // of the handler on the tree-walker writes the same session again. A
    // handler that set a session key and then raised its own error would
    // otherwise be demoted for good, as if it had written app data.
    fn save_session(&self, session: &SessionDocument) -> Result<ConditionalWrite, String> {
        let client = self.create_client().map_err(|e| e.to_string())?;
        let doc_value = serde_json::to_value(session)
            .map_err(|e| format!("Failed to serialize session: {}", e))?;
        let read = session.rev.as_deref();

        crud::without_durable_mark(|| {
            client.update_if(&self.collection, &session.key, &doc_value, read)
        })
        .map_err(|e| e.to_string())
    }

    fn delete_document(&self, collection: &str, key: &str) -> Result<(), String> {
        let client = self.create_client().map_err(|e| e.to_string())?;
        crud::without_durable_mark(|| client.delete_existing(collection, key))
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    fn insert_session(&self, session: &SessionDocument) -> Result<(), String> {
        let client = self.create_client().map_err(|e| e.to_string())?;
        let doc_value = serde_json::to_value(session)
            .map_err(|e| format!("Failed to serialize session: {}", e))?;

        crud::without_durable_mark(|| {
            client.insert(&self.collection, Some(&session.key), doc_value)
        })
        .map_err(|e| e.to_string())?;
        Ok(())
    }
}

impl SolidbSessionStore {
    /// Change a session that still exists, under its id's lock: a write that
    /// loaded the session before a `destroy`/`regenerate` and saved it after
    /// brought it back. The memo is dropped rather than trusted — the stored
    /// document is whatever SoliDB's merging update made of ours.
    fn update<R>(&self, session_id: &str, change: impl Fn(&mut SessionDocument) -> R) -> Option<R> {
        let _guard = id_lock(session_id);
        request_cache::forget(self.memo_id(), session_id);
        lifetime::rewrite(
            || self.load_live(session_id),
            |session| {
                session.touch();
                change(session)
            },
            |session| self.save_session(session),
        )
        .map(|(_, result)| result)
    }
}

/// The collection of the rate limits, beside the sessions.
const COUNTERS: &str = "_rate_limits";

/// A counter is `{app, count, ends}`: `ends` is when nothing of it counts any
/// more, in milliseconds.
impl Counters for SolidbSessionStore {
    fn load(&self, key: &str) -> Result<Option<Held>, String> {
        let client = self.create_client().map_err(|e| e.to_string())?;
        let doc = client.get(COUNTERS, key);
        // No collection yet: the first write creates it.
        let doc = doc.or_else(|e| match e.is_collection_not_found() {
            true => Ok(None),
            false => Err(e.to_string()),
        })?;
        Ok(doc.map(|doc| Held {
            text: doc["count"].as_str().unwrap_or_default().to_string(),
            revision: doc["_rev"].as_str().map(str::to_string),
        }))
    }

    fn save(
        &self,
        key: &str,
        text: &str,
        over: Option<&Held>,
        ttl: u64,
    ) -> Result<ConditionalWrite, String> {
        let client = self.create_client().map_err(|e| e.to_string())?;
        let app = key.split(':').next();
        let ends = lifetime::now_ms() + ttl as i64 * 1000;
        let doc = serde_json::json!({"app": app, "count": text, "ends": ends});
        let Some(held) = over else {
            if lifetime::cleanup_due(&self.last_count_sweep, lifetime::now_secs()) {
                self.spawn(Self::purge_counters);
            }
            return crud::without_durable_mark(|| client.insert_new(COUNTERS, key, doc))
                .map_err(|e| e.to_string());
        };
        crud::without_durable_mark(|| {
            client.update_if(COUNTERS, key, &doc, held.revision.as_deref())
        })
        .map_err(|e| e.to_string())
    }

    fn remove(&self, key: &str) -> Result<(), String> {
        self.delete_document(COUNTERS, key)
    }

    fn remove_all(&self, app: &str) -> Result<(), String> {
        let client = self.create_client().map_err(|e| e.to_string())?;
        let sdbql =
            format!("FOR doc IN {COUNTERS} FILTER doc.app == @app REMOVE doc IN {COUNTERS}");
        let app = HashMap::from([("app".to_string(), serde_json::json!(app))]);
        match crud::without_durable_mark(|| client.query(&sdbql, Some(app))) {
            Err(e) if !e.is_collection_not_found() => Err(e.to_string()),
            _ => Ok(()),
        }
    }
}

impl SessionStore for SolidbSessionStore {
    fn get_or_create(&self, session_id: &str) -> String {
        let count = self.request_counter.fetch_add(1, Ordering::Relaxed);
        if count.is_multiple_of(1000) {
            self.spawn_cleanup();
        }

        let live = self
            .read_session(session_id, |session| {
                session.is_some_and(|session| session.is_live(self.max_age))
            })
            .unwrap_or(false);
        if live {
            return session_id.to_string();
        }

        let new_id = Uuid::new_v4().to_string();
        let session = SessionDocument::new(new_id.clone());
        match self.insert_session(&session) {
            Ok(()) => request_cache::remember(self.memo_id(), &new_id, Some(session)),
            Err(e) => lifetime::failed("create", e),
        }
        new_id
    }

    fn create_session(&self) -> String {
        // Expired sessions are swept from here, at most once a minute: the
        // sweep ran only from `get_or_create`, which the server never calls,
        // so the collection grew for good.
        if lifetime::cleanup_due(&self.last_cleanup, lifetime::now_secs()) {
            self.spawn_cleanup();
        }
        let session_id = Uuid::new_v4().to_string();
        let session = SessionDocument::new(session_id.clone());
        match self.insert_session(&session) {
            Ok(()) => request_cache::remember(self.memo_id(), &session_id, Some(session)),
            Err(e) => lifetime::failed("create", e),
        }
        session_id
    }

    fn get(&self, session_id: &str, key: &str) -> Option<JsonValue> {
        self.read_session(session_id, |session| {
            session
                .filter(|session| session.is_live(self.max_age))
                .and_then(|s| s.data.get(key).cloned())
        })
        .flatten()
    }

    /// See `DiskSessionStore::exists`: the trait default cannot see a session
    /// through a per-key `get`.
    fn exists(&self, session_id: &str) -> bool {
        let stamp = self
            .read_session(session_id, |session| {
                session
                    .filter(|session| session.is_live(self.max_age))
                    .map(|session| session.last_accessed)
            })
            .flatten();
        let Some(last_accessed) = stamp else {
            return false;
        };
        // A read keeps the session alive too, refreshed once a quarter of the
        // TTL has passed.
        if lifetime::needs_refresh(
            lifetime::secs(last_accessed),
            lifetime::now_secs(),
            self.max_age.as_secs(),
        ) {
            self.update(session_id, |_| ());
        }
        true
    }

    // Writes keep their fresh load-modify-save, and then drop the memo rather
    // than trust it: the stored document is whatever SoliDB's merging update
    // made of ours, so the next read in this request reloads it.
    fn set(&self, session_id: &str, key: &str, value: JsonValue) {
        self.update(session_id, |session| {
            session.data.insert(key.to_string(), value.clone());
        });
    }

    fn delete(&self, session_id: &str, key: &str) -> Option<JsonValue> {
        self.update(session_id, |session| session.data.remove(key))
            .flatten()
    }

    fn destroy(&self, session_id: &str) {
        let _guard = id_lock(session_id);
        request_cache::forget(self.memo_id(), session_id);
        // One another process has just destroyed is as gone as it should be.
        if let Err(e) = self.delete_document(&self.collection, session_id) {
            lifetime::failed("destroy", e);
        }
    }

    fn regenerate(&self, old_id: &str) -> String {
        let old_session = {
            let _guard = id_lock(old_id);
            self.load_live(old_id)
        };
        if lifetime::failure().is_some() {
            return old_id.to_string();
        }
        let new_id = Uuid::new_v4().to_string();

        if let Some(mut session) = old_session {
            session.key = new_id.clone();
            // A new session: its absolute lifetime starts again.
            session.created_at = lifetime::now_ms();
            session.touch();
            match self.insert_session(&session) {
                Ok(()) => request_cache::remember(self.memo_id(), &new_id, Some(session)),
                Err(e) => lifetime::failed("create", e),
            }
        } else {
            let session = SessionDocument::new(new_id.clone());
            match self.insert_session(&session) {
                Ok(()) => request_cache::remember(self.memo_id(), &new_id, Some(session)),
                Err(e) => lifetime::failed("create", e),
            }
        }

        // The old session stays until the new one is written.
        if lifetime::failure().is_none() {
            self.destroy(old_id);
        }
        new_id
    }

    fn cleanup(&self) {
        if let Ok(client) = self.create_client() {
            crud::without_durable_mark(|| {
                Self::purge_expired(&client, &self.collection, self.max_age)
            });
        }
    }

    fn driver_name(&self) -> &'static str {
        "solidb"
    }

    fn counters(&self) -> Option<&dyn Counters> {
        Some(self)
    }

    /// Read-only `RETURN 1` over the pooled connection — keeps the shared
    /// HTTP client's keep-alive to the session host from idling out. See
    /// `session::spawn_session_keep_warm`.
    fn warm_ping(&self) -> Result<(), String> {
        let client = self.create_client().map_err(|e| e.to_string())?;
        // Short per-attempt timeout: the readiness/keep-warm loops retry, so a
        // probe that stalls should fail fast and let the next attempt catch the
        // store once reachable — rather than riding the shared client's ~10s
        // default timeout on a single attempt.
        client
            .ping_with_timeout(Some(std::time::Duration::from_secs(2)))
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The session's writes are the framework's: a handler that set a
    /// session key and then raised is still re-run, not demoted as if it had
    /// written app data. The writes mark before the request goes out, so an
    /// unreachable host shows it.
    #[test]
    fn session_writes_do_not_arm_the_durable_write_tripwire() {
        // The store calls out through a hook the binary installs; without this
        // the test only passed after one that had installed it.
        crate::install_runtime_hooks();
        let store = SolidbSessionStore::new("127.0.0.1:1".to_string(), "test_db".to_string());
        crud::clear_durable_commit();
        let id = store.create_session();
        store.destroy(&id);
        let _ = store.regenerate(&id);
        store.cleanup();
        assert!(!crud::had_durable_commit());
    }

    /// A counter of the rate limits goes once its window has passed: the first
    /// one of a minute sweeps the others.
    #[test]
    fn a_new_counter_sweeps_at_most_once_a_minute() -> Result<(), String> {
        let fake = super::super::session::store_tests::Fake::solidb()?;
        let store = fake.solidb_store();
        store.save("app:1", "[]", None, 60)?;
        assert_eq!(fake.queries(), 0);
        store.last_count_sweep.store(0, Ordering::Relaxed);
        store.save("app:2", "[]", None, 60)?;
        let query = fake.swept().ok_or("no sweep")?;
        let sdbql = query["query"].as_str().unwrap_or_default();
        assert!(sdbql.starts_with("FOR doc IN _rate_limits FILTER doc.ends < @now"));
        let now = query["bindVars"]["now"].as_i64().unwrap_or_default();
        assert!((lifetime::now_ms() - now).abs() < 5_000, "{now}");

        let counter = fake.session("app:2").unwrap_or_default();
        assert_eq!(
            (&counter["app"], &counter["count"]),
            (&"app".into(), &"[]".into())
        );
        let lasts = counter["ends"].as_i64().unwrap_or_default() - lifetime::now_ms();
        assert!((55_000..=60_000).contains(&lasts), "{lasts}");
        Ok(())
    }

    #[test]
    fn a_collection_nobody_wrote_to_holds_no_counter() -> Result<(), String> {
        use super::super::session::store_tests::{nobody, Fake};
        let fake = Fake::solidb()?;
        fake.has_no_collection(true);
        let store = fake.solidb_store();
        assert!(store.load("app:1")?.is_none());
        assert_eq!(store.remove_all("app"), Ok(()));
        let away = SolidbSessionStore::new(format!("127.0.0.1:{}", nobody()?), "app".to_string());
        assert!(away.load("app:1").is_err() && away.remove_all("app").is_err());
        Ok(())
    }

    /// Creating a session sweeps once the last sweep is a minute old.
    #[test]
    fn creating_a_session_sweeps_at_most_once_a_minute() -> Result<(), String> {
        let fake = super::super::session::store_tests::Fake::solidb()?;
        let store = fake.solidb_store();
        store.create_session();
        assert_eq!(fake.queries(), 0);
        store.last_cleanup.store(0, Ordering::Relaxed);
        store.create_session();
        fake.swept().ok_or("no sweep")?;
        store.create_session();
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(fake.queries(), 1);
        Ok(())
    }
}

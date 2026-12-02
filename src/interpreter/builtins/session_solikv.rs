use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use uuid::Uuid;

use super::resp::{RespPool, RespValue};
use super::session::SessionStore;
use super::session_lifetime::{self as lifetime, id_lock};
use super::session_request_cache as request_cache;

const DEFAULT_TTL_SECONDS: u64 = 86400;

#[derive(Clone, Serialize, Deserialize)]
struct SessionData {
    data: HashMap<String, JsonValue>,
    created_at: i64,
    last_accessed: i64,
}

impl SessionData {
    fn new() -> Self {
        let now = chrono::Utc::now().timestamp_millis();
        Self {
            data: HashMap::new(),
            created_at: now,
            last_accessed: now,
        }
    }

    fn touch(&mut self) {
        self.last_accessed = chrono::Utc::now().timestamp_millis();
    }

    /// Not idle past `ttl` seconds, and not past the absolute lifetime.
    fn is_live(&self, ttl: u64) -> bool {
        let now = chrono::Utc::now().timestamp_millis();
        let age_ms = (now - self.last_accessed).max(0) as u64;
        Duration::from_millis(age_ms) < Duration::from_secs(ttl)
            && !lifetime::outlived(
                (self.created_at.max(0) / 1000) as u64,
                (now.max(0) / 1000) as u64,
                lifetime::max_lifetime_secs(),
            )
    }
}

pub struct SolikvSessionStore {
    pool: RespPool,
    prefix: String,
    ttl: u64,
    request_counter: AtomicU64,
}

impl SolikvSessionStore {
    pub fn new(host: String, port: u16, token: Option<String>) -> Self {
        Self {
            pool: RespPool::new(host, port, token),
            prefix: "soli:session:".to_string(),
            ttl: DEFAULT_TTL_SECONDS,
            request_counter: AtomicU64::new(0),
        }
    }

    /// SEC-038: thread `SOLI_SESSION_TTL` into the SoliKV store so the
    /// `EX` argument on `SET` and the local age check match the
    /// operator-configured TTL instead of the hardcoded 24h default.
    pub fn with_ttl(mut self, ttl_secs: u64) -> Self {
        self.ttl = ttl_secs;
        self
    }

    fn session_key(&self, session_id: &str) -> String {
        format!("{}{}", self.prefix, session_id)
    }

    fn load_live(&self, session_id: &str) -> Option<SessionData> {
        lifetime::read_or_log(self.fetch_session(session_id))
            .flatten()
            .filter(|session| session.is_live(self.ttl))
    }

    /// `load_session`, keeping a transport error apart from "no session" so
    /// only a real answer is remembered by the per-request memo.
    fn fetch_session(&self, session_id: &str) -> Result<Option<SessionData>, String> {
        let key = self.session_key(session_id);
        let val = self.pool.execute(&["GET", &key])?;

        Ok(match val {
            RespValue::BulkString(s) => serde_json::from_str(&s).ok(),
            _ => None,
        })
    }

    /// This store's key in the per-request session memo.
    fn memo_id(&self) -> usize {
        self as *const Self as usize
    }

    /// Read a session through the per-request memo (see
    /// `session_request_cache`): the first read in a request loads it, the
    /// rest answer from memory. A transport error reads as "no session", as
    /// `load_session` always did. Writes do not come through here.
    fn read_session<R>(&self, session_id: &str, f: impl Fn(Option<&SessionData>) -> R) -> R {
        if let Some(hit) =
            request_cache::with_cached::<SessionData, _>(self.memo_id(), session_id, &f)
        {
            return hit;
        }
        match self.fetch_session(session_id) {
            Ok(loaded) => {
                let answer = f(loaded.as_ref());
                request_cache::remember(self.memo_id(), session_id, loaded);
                answer
            }
            Err(e) => {
                lifetime::read_or_log::<()>(Err(e));
                f(None)
            }
        }
    }

    fn save_session(&self, session_id: &str, session: &SessionData) -> Result<(), String> {
        let key = self.session_key(session_id);
        let value = serde_json::to_string(session)
            .map_err(|e| format!("Failed to serialize session: {}", e))?;

        let ttl_str = self.ttl.to_string();
        self.pool
            .execute(&["SET", &key, &value, "EX", &ttl_str])
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    fn delete_session(&self, session_id: &str) {
        let key = self.session_key(session_id);
        if let Err(e) = self.pool.execute(&["DEL", &key]) {
            lifetime::failed("destroy", e);
        }
    }
}

impl SolikvSessionStore {
    /// Change a session that still exists, under its id's lock: a write that
    /// loaded the session before a `destroy`/`regenerate` and saved it after
    /// brought it back, `user_id` included.
    fn update<R>(&self, session_id: &str, change: impl FnOnce(&mut SessionData) -> R) -> Option<R> {
        let _guard = id_lock(session_id);
        request_cache::forget(self.memo_id(), session_id);
        let mut session = self.load_live(session_id)?;
        session.touch();
        let result = change(&mut session);
        match self.save_session(session_id, &session) {
            Ok(()) => request_cache::remember(self.memo_id(), session_id, Some(session)),
            Err(e) => lifetime::failed("save", e),
        }
        Some(result)
    }
}

impl SessionStore for SolikvSessionStore {
    fn get_or_create(&self, session_id: &str) -> String {
        let count = self.request_counter.fetch_add(1, Ordering::Relaxed);
        if count.is_multiple_of(1000) {
            self.cleanup();
        }

        let live = self.read_session(session_id, |session| {
            session.is_some_and(|session| session.is_live(self.ttl))
        });
        if live {
            return session_id.to_string();
        }

        let new_id = Uuid::new_v4().to_string();
        let session = SessionData::new();
        match self.save_session(&new_id, &session) {
            Ok(()) => request_cache::remember(self.memo_id(), &new_id, Some(session)),
            Err(e) => lifetime::failed("create", e),
        }
        new_id
    }

    fn create_session(&self) -> String {
        let session_id = Uuid::new_v4().to_string();
        let session = SessionData::new();
        match self.save_session(&session_id, &session) {
            Ok(()) => request_cache::remember(self.memo_id(), &session_id, Some(session)),
            Err(e) => lifetime::failed("create", e),
        }
        session_id
    }

    fn get(&self, session_id: &str, key: &str) -> Option<JsonValue> {
        self.read_session(session_id, |session| {
            session
                .filter(|session| session.is_live(self.ttl))
                .and_then(|s| s.data.get(key).cloned())
        })
    }

    /// See `DiskSessionStore::exists`: the trait default cannot see a session
    /// through a per-key `get`.
    fn exists(&self, session_id: &str) -> bool {
        let stamp = self.read_session(session_id, |session| {
            session
                .filter(|session| session.is_live(self.ttl))
                .map(|session| session.last_accessed)
        });
        let Some(last_accessed) = stamp else {
            return false;
        };
        // A read keeps the session (and its key's TTL) alive too, refreshed
        // once a quarter of the TTL has passed.
        if lifetime::needs_refresh(
            (last_accessed.max(0) / 1000) as u64,
            lifetime::now_secs(),
            self.ttl,
        ) {
            self.update(session_id, |_| ());
        }
        true
    }

    // Writes keep their fresh load-modify-save. `SET` stores exactly the
    // document written, so a successful save refreshes the memo with it.
    fn set(&self, session_id: &str, key: &str, value: JsonValue) {
        self.update(session_id, |session| {
            session.data.insert(key.to_string(), value);
        });
    }

    fn delete(&self, session_id: &str, key: &str) -> Option<JsonValue> {
        self.update(session_id, |session| session.data.remove(key))
            .flatten()
    }

    fn destroy(&self, session_id: &str) {
        let _guard = id_lock(session_id);
        request_cache::forget(self.memo_id(), session_id);
        self.delete_session(session_id);
    }

    fn regenerate(&self, old_id: &str) -> String {
        let _guard = id_lock(old_id);
        let old_session = self.load_live(old_id);
        if lifetime::failure().is_some() {
            return old_id.to_string();
        }
        let new_id = Uuid::new_v4().to_string();

        if let Some(mut session) = old_session {
            // A new session: its absolute lifetime starts again.
            session.created_at = chrono::Utc::now().timestamp_millis();
            session.touch();
            match self.save_session(&new_id, &session) {
                Ok(()) => request_cache::remember(self.memo_id(), &new_id, Some(session)),
                Err(e) => lifetime::failed("create", e),
            }
        } else {
            let session = SessionData::new();
            match self.save_session(&new_id, &session) {
                Ok(()) => request_cache::remember(self.memo_id(), &new_id, Some(session)),
                Err(e) => lifetime::failed("create", e),
            }
        }

        // The old session stays until the new one is written.
        if lifetime::failure().is_none() {
            self.delete_session(old_id);
        }
        new_id
    }

    fn cleanup(&self) {
        // SoliKV handles TTL automatically via EX, so cleanup is a no-op
        // But we can iterate and delete expired sessions if needed
    }

    fn driver_name(&self) -> &'static str {
        "solikv"
    }

    /// `PING` over a pooled TCP connection — exercises the SoliKV pool so a
    /// NAT/LB or server-side idle cutoff doesn't silently drop the socket
    /// between requests. See `session::spawn_session_keep_warm`.
    fn warm_ping(&self) -> Result<(), String> {
        self.pool.execute(&["PING"]).map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_solikv_store_creation() {
        let store = SolikvSessionStore::new("localhost".to_string(), 6380, None);
        assert_eq!(store.driver_name(), "solikv");
    }
}

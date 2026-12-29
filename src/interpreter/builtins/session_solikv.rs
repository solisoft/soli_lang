use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use uuid::Uuid;

use super::rate_limit_shared::{Counters, Held};
use super::resp::{RespPool, RespValue};
use super::session::SessionStore;
use super::session_lifetime::{self as lifetime, id_lock};
use super::session_request_cache as request_cache;
use crate::solidb_http::ConditionalWrite;

const DEFAULT_TTL_SECONDS: u64 = 86400;

/// Write `ARGV[2]` over `ARGV[1]` (empty: over nothing) and over no other
/// value. Answers 1 when it did, 0 when the key holds something else, -1 when
/// it holds nothing any more.
const REPLACE: &str = "local held = redis.call('GET', KEYS[1]) or '' \
     if held ~= ARGV[1] then return held == '' and -1 or 0 end \
     redis.call('SET', KEYS[1], ARGV[2], 'EX', ARGV[3]) \
     return 1";

#[derive(Clone, Serialize, Deserialize)]
struct SessionData {
    data: HashMap<String, JsonValue>,
    created_at: i64,
    last_accessed: i64,
}

impl SessionData {
    fn new() -> Self {
        let now = lifetime::now_ms();
        Self {
            data: HashMap::new(),
            created_at: now,
            last_accessed: now,
        }
    }

    fn touch(&mut self) {
        self.last_accessed = lifetime::now_ms();
    }

    /// Not idle past `ttl` seconds, and not past the absolute lifetime.
    fn is_live(&self, ttl: u64) -> bool {
        lifetime::live(
            self.last_accessed,
            self.created_at,
            lifetime::now_ms(),
            Duration::from_secs(ttl),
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

    /// The live session of this id, with the text it was read from.
    fn load_live(&self, session_id: &str) -> Option<(String, SessionData)> {
        let text = lifetime::read_or_log(self.fetch(&self.session_key(session_id))).flatten()?;
        let session: SessionData = serde_json::from_str(&text).ok()?;
        session.is_live(self.ttl).then_some((text, session))
    }

    /// `load_session`, keeping a transport error apart from "no session" so
    /// only a real answer is remembered by the per-request memo.
    fn fetch_session(&self, session_id: &str) -> Result<Option<SessionData>, String> {
        let text = self.fetch(&self.session_key(session_id))?;
        Ok(text.and_then(|text| serde_json::from_str(&text).ok()))
    }

    fn fetch(&self, key: &str) -> Result<Option<String>, String> {
        Ok(match self.pool.execute(&["GET", key])? {
            RespValue::BulkString(text) => Some(text),
            _ => None,
        })
    }

    /// See [`REPLACE`].
    fn replace(
        &self,
        key: &str,
        read: &str,
        text: &str,
        ttl: u64,
    ) -> Result<ConditionalWrite, String> {
        let ttl = ttl.to_string();
        let answer = self
            .pool
            .execute(&["EVAL", REPLACE, "1", key, read, text, &ttl])?;
        match answer.as_i64() {
            Some(1) => Ok(ConditionalWrite::Written),
            Some(0) => Ok(ConditionalWrite::Changed),
            Some(-1) => Ok(ConditionalWrite::Gone),
            _ => Err(format!("unexpected answer to a write: {answer:?}")),
        }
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
        let value = to_text(session)?;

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

fn to_text(session: &SessionData) -> Result<String, String> {
    serde_json::to_string(session).map_err(|e| format!("Failed to serialize session: {}", e))
}

impl SolikvSessionStore {
    /// Change a session that still exists, under its id's lock: a write that
    /// loaded the session before a `destroy`/`regenerate` and saved it after
    /// brought it back, `user_id` included.
    fn update<R>(&self, session_id: &str, change: impl Fn(&mut SessionData) -> R) -> Option<R> {
        let _guard = id_lock(session_id);
        request_cache::forget(self.memo_id(), session_id);
        let key = self.session_key(session_id);
        let ((_, session), result) = lifetime::rewrite(
            || self.load_live(session_id),
            |(_, session)| {
                session.touch();
                change(session)
            },
            |(read, session)| self.replace(&key, read, &to_text(session)?, self.ttl),
        )?;
        request_cache::remember(self.memo_id(), session_id, Some(session));
        Some(result)
    }
}

const COUNTERS: &str = "soli:limit:";

impl Counters for SolikvSessionStore {
    fn load(&self, key: &str) -> Result<Option<Held>, String> {
        let text = self.fetch(&format!("{COUNTERS}{key}"))?;
        Ok(text.map(|text| Held {
            revision: Some(text.clone()),
            text,
        }))
    }

    fn save(
        &self,
        key: &str,
        text: &str,
        over: Option<&Held>,
        ttl: u64,
    ) -> Result<ConditionalWrite, String> {
        let read = over.map_or("", |held| &held.text);
        self.replace(&format!("{COUNTERS}{key}"), read, text, ttl)
    }

    fn remove(&self, key: &str) -> Result<(), String> {
        let key = format!("{COUNTERS}{key}");
        self.pool.execute(&["DEL", &key]).map(|_| ())
    }

    fn remove_all(&self, app: &str) -> Result<(), String> {
        let pattern = format!("{COUNTERS}{app}*");
        let mut cursor = "0".to_string();
        loop {
            let page = ["SCAN", &cursor, "MATCH", &pattern, "COUNT", "1000"];
            let RespValue::Array(page) = self.pool.execute(&page)? else {
                return Err("unexpected answer to SCAN".to_string());
            };
            if let Some(RespValue::Array(keys)) = page.get(1) {
                for key in keys.iter().filter_map(RespValue::as_str) {
                    self.pool.execute(&["DEL", key])?;
                }
            }
            match page.first().and_then(RespValue::as_str) {
                None | Some("0") => return Ok(()),
                Some(next) => cursor = next.to_string(),
            }
        }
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
            lifetime::secs(last_accessed),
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
        self.delete_session(session_id);
    }

    fn regenerate(&self, old_id: &str) -> String {
        let _guard = id_lock(old_id);
        let old_session = self.load_live(old_id);
        if lifetime::failure().is_some() {
            return old_id.to_string();
        }
        let new_id = Uuid::new_v4().to_string();

        if let Some((_, mut session)) = old_session {
            // A new session: its absolute lifetime starts again.
            session.created_at = lifetime::now_ms();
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

    fn counters(&self) -> Option<&dyn Counters> {
        Some(self)
    }

    /// `PING` over a pooled TCP connection — exercises the SoliKV pool so a
    /// NAT/LB or server-side idle cutoff doesn't silently drop the socket
    /// between requests. See `session::spawn_session_keep_warm`.
    fn warm_ping(&self) -> Result<(), String> {
        self.pool.execute(&["PING"]).map(|_| ())
    }
}

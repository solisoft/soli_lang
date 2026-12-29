//! The stores that answer from a server, against one that lives in the test:
//! the same contract for both (#1161).

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use serde_json::{json, Value};

use super::super::session_lifetime as lifetime;
use super::super::session_request_cache::RequestSessionCache;
use super::super::session_solidb::SolidbSessionStore;
use super::super::session_solikv::SolikvSessionStore;
use super::{is_valid_session_id, SessionStore};

type Outcome = Result<(), String>;

const MAX_AGE: Duration = Duration::from_secs(100);
const DAY_MS: i64 = 86_400_000;
const UNKNOWN: &str = "22222222-2222-4222-8222-222222222222";

/// What a server holds and has been asked.
#[derive(Default)]
pub(crate) struct Held {
    sessions: HashMap<String, Value>,
    /// Every request, as `METHOD path` or as the command's words.
    asked: Vec<String>,
    /// The bodies of the queries.
    queries: Vec<Value>,
    refuses_writes: bool,
    /// Nobody has written to the collection yet.
    no_collection: bool,
    /// What another process does between the next reads and the writes that
    /// follow them.
    meanwhile: Vec<Meanwhile>,
    revision: u64,
}

/// A write of another process, to the document that was just read.
#[derive(Clone)]
pub(crate) enum Meanwhile {
    Writes(Value),
    Destroys,
}

impl Held {
    fn answers(&mut self, writes: bool, request: String) -> bool {
        self.asked.push(request);
        !(writes && self.refuses_writes)
    }

    /// Store a document as SoliDB does: merged into the one there is, under a
    /// new revision.
    fn store(&mut self, key: &str, document: Value) {
        self.revision += 1;
        if !document.is_object() {
            self.sessions.insert(key.to_string(), document);
            return;
        }
        let held = self.sessions.entry(key.to_string()).or_insert(json!({}));
        for (name, value) in document.as_object().into_iter().flatten() {
            held[name] = value.clone();
        }
        held["_rev"] = json!(format!("r{}", self.revision));
    }

    /// Answer a read, then let the other process act.
    fn read(&mut self, key: &str) -> Option<Value> {
        let read = self.sessions.get(key).cloned();
        if !self.meanwhile.is_empty() {
            match self.meanwhile.remove(0) {
                Meanwhile::Writes(data) => self.store(key, data),
                Meanwhile::Destroys => {
                    self.sessions.remove(key);
                }
            }
        }
        read
    }
}

pub(crate) struct Fake {
    held: Arc<Mutex<Held>>,
    port: u16,
}

impl Fake {
    fn serving(serve: fn(TcpStream, &Mutex<Held>) -> std::io::Result<()>) -> std::io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let port = listener.local_addr()?.port();
        let held = Arc::new(Mutex::new(Held::default()));
        let shared = held.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let held = shared.clone();
                std::thread::spawn(move || serve(stream, &held));
            }
        });
        Ok(Fake { held, port })
    }

    pub(crate) fn solidb() -> Result<Self, String> {
        crate::install_runtime_hooks();
        Self::serving(answer_http).map_err(|e| e.to_string())
    }

    pub(crate) fn solikv() -> Result<Self, String> {
        Self::serving(answer_resp).map_err(|e| e.to_string())
    }

    pub(crate) fn solidb_store(&self) -> SolidbSessionStore {
        SolidbSessionStore::new(format!("127.0.0.1:{}", self.port), "app".to_string())
            .with_max_age(MAX_AGE)
    }

    pub(crate) fn solikv_store(&self) -> SolikvSessionStore {
        SolikvSessionStore::new("127.0.0.1".to_string(), self.port, None)
            .with_ttl(MAX_AGE.as_secs())
    }

    fn held(&self) -> MutexGuard<'_, Held> {
        self.held.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub(crate) fn session(&self, id: &str) -> Option<Value> {
        self.held().sessions.get(id).cloned()
    }

    /// A session of user 7, last used and created this long ago.
    fn put(&self, id: &str, idle_secs: i64, created_ms: i64) {
        let now = lifetime::now_ms();
        let session = json!({
            "_key": id,
            "_rev": "r0",
            "data": {"user_id": 7},
            "last_accessed": now - idle_secs * 1000,
            "created_at": now - created_ms,
        });
        self.held().sessions.insert(id.to_string(), session);
    }

    /// How long ago the session was used, or created, in seconds.
    fn since(&self, id: &str, stamp: &str) -> Option<i64> {
        let at = self.session(id)?.get(stamp)?.as_i64()?;
        Some((lifetime::now_ms() - at) / 1000)
    }

    /// What another process does after each of the next reads.
    pub(crate) fn meanwhile(&self, acts: &[Meanwhile]) {
        self.held().meanwhile = acts.to_vec();
    }

    pub(crate) fn has_no_collection(&self, none: bool) {
        self.held().no_collection = none;
    }

    pub(crate) fn refuses_writes(&self, refuses: bool) {
        self.held().refuses_writes = refuses;
    }

    pub(crate) fn asked(&self, what: &str) -> usize {
        let held = self.held();
        held.asked.iter().filter(|a| a.starts_with(what)).count()
    }

    /// The first query, once the sweep's thread has sent it.
    pub(crate) fn swept(&self) -> Option<Value> {
        for _ in 0..400 {
            if let Some(query) = self.held().queries.first() {
                return Some(query.clone());
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        None
    }

    pub(crate) fn queries(&self) -> usize {
        self.held().queries.len()
    }
}

fn header<'a>(head: &'a [String], name: &str) -> Option<&'a str> {
    head.iter().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        key.eq_ignore_ascii_case(name).then(|| value.trim())
    })
}

fn answer_http(stream: TcpStream, held: &Mutex<Held>) -> std::io::Result<()> {
    let mut reader = BufReader::new(&stream);
    let mut head = Vec::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 || line == "\r\n" {
            break;
        }
        head.push(line.trim_end().to_string());
    }
    let length = header(&head, "content-length").and_then(|n| n.parse().ok());
    let mut body = vec![0; length.unwrap_or(0)];
    reader.read_exact(&mut body)?;
    let body: Value = serde_json::from_slice(&body).unwrap_or_default();

    let first = head.first().cloned().unwrap_or_default();
    let mut words = first.split(' ');
    let method = words.next().unwrap_or_default();
    let path = words.next().unwrap_or_default();
    let (status, answer) = {
        let mut held = held.lock().unwrap_or_else(|p| p.into_inner());
        for name in ["x-api-key", "authorization"] {
            if let Some(value) = header(&head, name) {
                held.asked.push(format!("{name} {value}"));
            }
        }
        let key = path.rsplit('/').next().unwrap_or_default();
        let key = key.replace("%3A", ":");
        let query = path.ends_with("/cursor");
        let writes = method != "GET" && !query;
        if !held.answers(writes, format!("{method} {path}")) {
            (503, json!({"error": "no room"}))
        } else if held.no_collection && (query || method != "POST") {
            (404, json!({"type": "CollectionNotFound"}))
        } else if query {
            held.queries.push(body);
            (200, json!({"result": [], "has_more": false}))
        } else {
            match method {
                "GET" => match held.read(&key) {
                    Some(session) => (200, session),
                    None => (404, json!({"type": "DocumentNotFound"})),
                },
                "POST" => {
                    let key = body["_key"].as_str().unwrap_or_default().to_string();
                    if held.sessions.contains_key(&key) {
                        (409, json!({"type": "ConflictError"}))
                    } else {
                        held.store(&key, body);
                        (201, json!({}))
                    }
                }
                _ if !held.sessions.contains_key(&key) => {
                    (404, json!({"type": "DocumentNotFound"}))
                }
                "PUT" => {
                    let expected = header(&head, "if-match").map(|rev| rev.trim_matches('"'));
                    if expected.is_some_and(|rev| held.sessions[&key]["_rev"] != rev) {
                        (409, json!({"type": "ConflictError"}))
                    } else {
                        held.store(&key, body);
                        (200, json!({}))
                    }
                }
                _ => {
                    held.sessions.remove(&key);
                    (200, json!({}))
                }
            }
        }
    };
    let answer = answer.to_string();
    write!(
        &stream,
        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",
        answer.len()
    )
}

fn answer_resp(stream: TcpStream, held: &Mutex<Held>) -> std::io::Result<()> {
    let mut reader = BufReader::new(&stream);
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            return Ok(());
        }
        let count: usize = line.trim_start_matches('*').trim().parse().unwrap_or(0);
        let mut words = Vec::new();
        for _ in 0..count {
            let mut length = String::new();
            reader.read_line(&mut length)?;
            let length: usize = length.trim_start_matches('$').trim().parse().unwrap_or(0);
            let mut word = vec![0; length + 2];
            reader.read_exact(&mut word)?;
            word.truncate(length);
            words.push(String::from_utf8_lossy(&word).into_owned());
        }
        let word = |n: usize| words.get(n).map_or("", String::as_str);
        let key = word(1).trim_start_matches("soli:session:");
        let answer = {
            let mut held = held.lock().unwrap_or_else(|p| p.into_inner());
            let writes = matches!(word(0), "SET" | "DEL" | "EVAL");
            let said = match word(0) {
                "SET" => format!("SET {} {} {}", word(1), word(3), word(4)),
                "EVAL" => format!("EVAL {} EX {}", word(3), word(6)),
                _ => words.join(" "),
            };
            if !held.answers(writes, said) {
                "-ERR no room\r\n".to_string()
            } else {
                match word(0) {
                    "GET" => match held.read(key) {
                        Some(session) => {
                            let session = session.to_string();
                            format!("${}\r\n{session}\r\n", session.len())
                        }
                        None => "$-1\r\n".to_string(),
                    },
                    // The one script there is: write over what was read.
                    "EVAL" => {
                        let key = word(3).trim_start_matches("soli:session:");
                        let there = held.sessions.get(key).map(Value::to_string);
                        if there.as_deref().unwrap_or_default() == word(4) {
                            held.sessions.remove(key);
                            held.store(key, serde_json::from_str(word(5)).unwrap_or_default());
                            ":1\r\n".to_string()
                        } else if there.is_some() {
                            ":0\r\n".to_string()
                        } else {
                            ":-1\r\n".to_string()
                        }
                    }
                    "SET" => {
                        let session = serde_json::from_str(word(2)).unwrap_or_default();
                        held.sessions.insert(key.to_string(), session);
                        "+OK\r\n".to_string()
                    }
                    "SCAN" => {
                        let ours = word(3).trim_end_matches('*');
                        let keys = held.sessions.keys().filter(|key| key.starts_with(ours));
                        let keys: Vec<String> = keys
                            .map(|key| format!("${}\r\n{key}\r\n", key.len()))
                            .collect();
                        format!("*2\r\n$1\r\n0\r\n*{}\r\n{}", keys.len(), keys.concat())
                    }
                    "DEL" => {
                        held.sessions.remove(key);
                        ":1\r\n".to_string()
                    }
                    _ => "+OK\r\n".to_string(),
                }
            }
        };
        (&stream).write_all(answer.as_bytes())?;
    }
}

/// The failure of the store since the last call.
fn failure() -> String {
    let said = lifetime::failure().unwrap_or_default();
    lifetime::clear_failure();
    said
}

/// What any store that answers from a server does with a session.
fn keeps_the_contract(store: &dyn SessionStore, fake: &Fake) {
    lifetime::clear_failure();

    // A key is written, read and answered as it is deleted.
    let id = store.create_session();
    assert!(
        is_valid_session_id(&id) && fake.session(&id).is_some(),
        "{id}"
    );
    assert!(store.exists(&id));
    assert_eq!(store.get(&id, "k"), None);
    store.set(&id, "k", json!(5));
    assert_eq!(store.get(&id, "k"), Some(json!(5)));
    assert_eq!(store.delete(&id, "k"), Some(json!(5)));
    assert_eq!(store.delete(&id, "k"), None);
    assert_eq!(store.get(&id, "k"), None);
    assert_eq!(store.get_or_create(&id), id);
    let other = store.get_or_create(UNKNOWN);
    assert!(is_valid_session_id(&other) && other != UNKNOWN);
    assert!(fake.session(&other).is_some());

    // A use keeps it alive; a read does once a quarter of the TTL has passed.
    for (id, idle) in [("read", 20), ("stale", 60), ("set", 60), ("delete", 60)] {
        fake.put(id, idle, DAY_MS);
    }
    assert!(store.exists("read") && store.exists("stale"));
    store.set("set", "k", json!(1));
    assert_eq!(store.delete("delete", "k"), None);
    assert!(fake.since("read", "last_accessed") >= Some(20));
    for id in ["stale", "set", "delete"] {
        assert!(fake.since(id, "last_accessed") < Some(5), "{id}");
    }

    // An expired one is not read, written nor carried over.
    for (idle, created) in [(101, DAY_MS), (0, 31 * DAY_MS)] {
        fake.put("expired", idle, created);
        let before = fake.session("expired");
        assert!(!store.exists("expired"));
        assert_eq!(store.get("expired", "user_id"), None);
        store.set("expired", "seen", json!(1));
        assert_eq!(store.delete("expired", "user_id"), None);
        assert_eq!(fake.session("expired"), before);
        assert_ne!(store.get_or_create("expired"), "expired");
        let moved = store.regenerate("expired");
        assert!(store.exists(&moved));
        assert_eq!(store.get(&moved, "user_id"), None);
    }

    // `regenerate` moves the data to a session that starts now.
    fake.put("old", 50, DAY_MS);
    let moved = store.regenerate("old");
    assert!(is_valid_session_id(&moved), "{moved}");
    assert_eq!(store.get(&moved, "user_id"), Some(json!(7)));
    assert_eq!(fake.session("old"), None);
    for stamp in ["created_at", "last_accessed"] {
        assert!(fake.since(&moved, stamp) < Some(5), "{stamp}");
    }

    store.destroy(&moved);
    assert_eq!(fake.session(&moved), None);
    assert!(!store.exists(&moved));
    assert_eq!(store.warm_ping(), Ok(()));
    assert_eq!(failure(), "");

    // A write that is refused is said, and the session it would replace stays.
    fake.put("kept", 0, DAY_MS);
    fake.refuses_writes(true);
    store.set("kept", "k", json!(1));
    assert!(failure().starts_with("Failed to save a session"));
    store.destroy("kept");
    assert!(failure().starts_with("Failed to destroy a session"));
    store.create_session();
    assert!(failure().starts_with("Failed to create a session"));
    store.get_or_create(UNKNOWN);
    assert!(failure().starts_with("Failed to create a session"));
    for id in ["kept", UNKNOWN] {
        store.regenerate(id);
        assert!(failure().starts_with("Failed to create a session"));
    }
    fake.refuses_writes(false);
    assert!(store.exists("kept"));
}

/// Another process has the same session (#1342): what it wrote since the read
/// is kept, and a session it destroyed is not brought back.
fn lets_the_other_process_write(store: &dyn SessionStore, fake: &Fake) {
    lifetime::clear_failure();
    let theirs = |key: &str| {
        let now = lifetime::now_ms();
        Meanwhile::Writes(json!({
            "_key": "both",
            "data": {"user_id": 7, key: true},
            "last_accessed": now,
            "created_at": now,
        }))
    };
    fake.put("both", 0, DAY_MS);
    fake.meanwhile(&[theirs("a"), theirs("b")]);
    store.set("both", "ours", json!(1));
    for (key, value) in [("ours", Some(json!(1))), ("b", Some(json!(true)))] {
        assert_eq!(store.get("both", key), value, "{key}");
    }
    fake.meanwhile(&[theirs("cart")]);
    assert_eq!(store.delete("both", "cart"), Some(json!(true)));
    assert_eq!(store.get("both", "cart"), None);
    assert_eq!(store.get("both", "user_id"), Some(json!(7)));

    // A write, a removal and a refresh, each after the session was read.
    for write in [
        |store: &dyn SessionStore| store.set("both", "k", json!(1)),
        |store: &dyn SessionStore| assert_eq!(store.delete("both", "user_id"), None),
        |store: &dyn SessionStore| {
            store.exists("both");
        },
    ] {
        fake.put("both", 60, DAY_MS);
        fake.meanwhile(&[Meanwhile::Destroys]);
        write(store);
        assert_eq!(fake.session("both"), None);
    }

    // Two processes that destroy it both succeed.
    store.destroy("both");
    assert_eq!(failure(), "");

    // Never quiet for long enough: said, not looped on for good.
    fake.put("both", 0, DAY_MS);
    fake.meanwhile(&vec![theirs("busy"); lifetime::MAX_TRIES + 5]);
    store.set("both", "late", json!(1));
    assert!(failure().starts_with("Failed to save a session"));
    fake.meanwhile(&[]);
    assert_eq!(store.get("both", "late"), None);
    store.destroy("both");
}

/// In a request, a session is loaded once, and a write is seen after it.
fn remembers_in_a_request(store: &dyn SessionStore, fake: &Fake, neighbour: &dyn SessionStore) {
    let reads = || fake.asked("GET");
    fake.put("mine", 0, DAY_MS);
    let _request = RequestSessionCache::begin();
    let before = reads();
    assert!(store.exists("mine"));
    assert_eq!(store.get("mine", "user_id"), Some(json!(7)));
    assert_eq!(reads(), before + 1);
    assert!(!neighbour.exists("mine"), "another store's memo");
    store.set("mine", "k", json!(1));
    assert_eq!(store.get("mine", "k"), Some(json!(1)));
    store.destroy("mine");
    assert!(!store.exists("mine"));

    let before = reads();
    let made = [
        store.create_session(),
        store.get_or_create(UNKNOWN),
        store.regenerate(UNKNOWN),
    ];
    let loaded = reads();
    assert!(
        loaded <= before + 2,
        "only the unknown session is looked up"
    );
    assert!(made.iter().all(|id| store.exists(id)));
    assert_eq!(reads(), loaded);
}

/// No answer is not an empty one.
fn says_when_nobody_answers(store: &dyn SessionStore) {
    lifetime::clear_failure();
    assert!(store.warm_ping().is_err());
    assert!(!store.exists(UNKNOWN));
    assert!(failure().starts_with("Failed to read a session"));
    assert_eq!(store.get(UNKNOWN, "k"), None);
    assert!(failure().starts_with("Failed to read a session"));
    assert_eq!(store.regenerate(UNKNOWN), UNKNOWN, "the old one stays");
    assert!(failure().starts_with("Failed to read a session"));
}

pub(crate) fn nobody() -> Result<u16, String> {
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    Ok(port)
}

#[test]
fn solidb_keeps_the_session_contract() -> Outcome {
    let (fake, other) = (Fake::solidb()?, Fake::solidb()?);
    let store = fake.solidb_store();
    keeps_the_contract(&store, &fake);
    lets_the_other_process_write(&store, &fake);
    remembers_in_a_request(&store, &fake, &other.solidb_store());
    says_when_nobody_answers(&SolidbSessionStore::new(
        format!("127.0.0.1:{}", nobody()?),
        "app".to_string(),
    ));
    assert_eq!(store.driver_name(), "solidb");
    assert!(store.counters().is_some());
    Ok(())
}

#[test]
fn solikv_keeps_the_session_contract() -> Outcome {
    let (fake, other) = (Fake::solikv()?, Fake::solikv()?);
    let store = fake.solikv_store();
    keeps_the_contract(&store, &fake);
    lets_the_other_process_write(&store, &fake);
    remembers_in_a_request(&store, &fake, &other.solikv_store());
    says_when_nobody_answers(&SolikvSessionStore::new(
        "127.0.0.1".to_string(),
        nobody()?,
        None,
    ));
    assert_eq!(store.driver_name(), "solikv");
    assert!(store.counters().is_some());
    Ok(())
}

#[test]
fn solidb_is_asked_for_the_collection_with_the_credentials() -> Outcome {
    let fake = Fake::solidb()?;
    let with = |key: Option<&str>, user: Option<&str>, password: Option<&str>| {
        let owned = |s: Option<&str>| s.map(str::to_string);
        fake.solidb_store()
            .with_auth(owned(key), owned(user), owned(password))
    };
    fake.solidb_store().create_session();
    assert_eq!(fake.asked("POST /_api/database/app/document/sessions"), 1);
    assert_eq!(fake.asked("x-api-key") + fake.asked("authorization"), 0);

    with(None, None, None)
        .with_collection("visits".to_string())
        .create_session();
    assert_eq!(fake.asked("POST /_api/database/app/document/visits"), 1);

    with(Some("k1"), Some("u"), Some("p")).create_session();
    assert_eq!(fake.asked("x-api-key k1"), 1);
    with(None, Some("u"), Some("p")).create_session();
    assert_eq!(fake.asked("authorization Basic dTpw"), 1);
    with(None, Some("u"), None).create_session();
    assert_eq!(fake.asked("authorization"), 1);
    Ok(())
}

#[test]
fn solikv_is_given_the_ttl_and_the_token() -> Outcome {
    let fake = Fake::solikv()?;
    let id = fake.solikv_store().create_session();
    assert_eq!(fake.asked(&format!("SET soli:session:{id} EX 100")), 1);
    assert_eq!(fake.asked("AUTH"), 0);

    let token = Some("t1".to_string());
    let store = SolikvSessionStore::new("127.0.0.1".to_string(), fake.port, token);
    let id = store.create_session();
    assert_eq!(fake.asked("AUTH t1"), 1);
    let day = format!("SET soli:session:{id} EX 86400");
    assert_eq!(fake.asked(&day), 1, "a day unless it is told");
    Ok(())
}

/// The sweep's query, and how old a session it deletes is, in seconds.
fn sweep(query: &Value) -> Option<(String, i64, i64)> {
    let ago = |name: &str| Some((lifetime::now_ms() - query["bindVars"][name].as_i64()?) / 1000);
    Some((
        query["query"].as_str()?.to_string(),
        ago("cutoff")?,
        ago("born")?,
    ))
}

#[test]
fn solidb_sweeps_what_has_expired() -> Outcome {
    let fake = Fake::solidb()?;
    fake.solidb_store()
        .with_collection("visits".to_string())
        .cleanup();
    let query = fake.held().queries.first().cloned().unwrap_or_default();
    let (sdbql, idle, born) = sweep(&query).ok_or("no sweep")?;
    assert!(sdbql.starts_with("FOR doc IN visits FILTER"), "{sdbql}");
    assert!((99..110).contains(&idle), "{idle}");
    let lifetime = lifetime::max_lifetime_secs() as i64;
    if lifetime > 0 {
        assert!((lifetime - 1..lifetime + 10).contains(&born), "{born}");
    }
    Ok(())
}

#[test]
fn solidb_sweeps_beside_the_first_request() -> Outcome {
    let fake = Fake::solidb()?;
    let store = fake.solidb_store();
    store.get_or_create(UNKNOWN);
    let query = fake.swept().ok_or("no sweep")?;
    let (_, idle, _) = sweep(&query).ok_or("another query")?;
    assert!((99..110).contains(&idle), "{idle}");
    store.get_or_create(UNKNOWN);
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(fake.queries(), 1);
    Ok(())
}

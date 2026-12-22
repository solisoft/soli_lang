//! What the mutants of `session*.rs` showed no test saw (#1161).

use std::sync::atomic::AtomicU32;

use super::super::{cookie_jar, session_cookie, session_lifetime as lifetime};
use super::*;
use crate::interpreter::value::HashKey;
use crate::serve::tenant::{self, TenantId};
use serde_json::json;

type Outcome = Result<(), String>;

const SECRET: &str = "0123456789abcdef0123456789abcdef";

/// An application of its own for this test: its store and its configuration
/// are nobody else's.
struct Restored(TenantId);

fn restored() -> Restored {
    let before = tenant::current_id();
    tenant::bind_current(tenant::register("session-tests".into()));
    forget_request();
    Restored(before)
}

fn forget_request() {
    set_current_session_id(None);
    session_cookie::clear_request_state();
    lifetime::clear_failure();
    clear_response_cookies();
}

impl Drop for Restored {
    fn drop(&mut self) {
        tenant::bind_current(self.0);
        forget_request();
    }
}

fn use_store(store: impl SessionStore + 'static) {
    CURRENT_STORE.write(|current| *current = Arc::new(store));
}

fn use_driver(driver: SessionDriver) -> Outcome {
    configure_session(SessionConfig {
        driver,
        secret: Some(SECRET.to_string()),
        ..get_session_config()
    })
}

/// A store that keeps one session, `known`, and counts its pings: the first
/// `down` of them fail.
#[derive(Default)]
struct Stub {
    driver: &'static str,
    down: u32,
    pings: Arc<AtomicU32>,
    fails: bool,
}

const KNOWN: &str = "11111111-1111-4111-8111-111111111111";
const UNKNOWN: &str = "22222222-2222-4222-8222-222222222222";

impl SessionStore for Stub {
    fn get_or_create(&self, session_id: &str) -> String {
        session_id.to_string()
    }
    fn create_session(&self) -> String {
        if self.fails {
            lifetime::failed("create", "no store");
        }
        KNOWN.to_string()
    }
    fn get(&self, session_id: &str, _key: &str) -> Option<JsonValue> {
        (session_id == KNOWN).then(|| json!("here"))
    }
    fn set(&self, _session_id: &str, _key: &str, _value: JsonValue) {}
    fn delete(&self, _session_id: &str, _key: &str) -> Option<JsonValue> {
        None
    }
    fn destroy(&self, _session_id: &str) {}
    fn regenerate(&self, old_id: &str) -> String {
        old_id.to_string()
    }
    fn cleanup(&self) {}
    fn driver_name(&self) -> &'static str {
        self.driver
    }
    fn warm_ping(&self) -> Result<(), String> {
        let ping = self.pings.fetch_add(1, Ordering::SeqCst);
        if ping < self.down {
            Err(format!("down {ping}"))
        } else {
            Ok(())
        }
    }
}

fn text(value: &str) -> Value {
    Value::String(value.into())
}

fn hash(pairs: &[(&str, Value)]) -> HashPairs {
    pairs
        .iter()
        .map(|(key, value)| (HashKey::String((*key).into()), value.clone()))
        .collect()
}

fn options(pairs: &[(&str, Value)]) -> Value {
    Value::Hash(Rc::new(RefCell::new(hash(pairs))))
}

fn call(name: &str, args: &[Value]) -> Result<Value, String> {
    let mut env = Environment::new();
    register_session_builtins(&mut env);
    register_cookie_builtins(&mut env);
    match env.get(name) {
        Some(Value::NativeFunction(f)) => (f.func)(args),
        _ => Err(format!("{name} is not registered")),
    }
}

fn error_of<T>(outcome: Result<T, String>) -> String {
    outcome.err().unwrap_or_default()
}

// ---- names -------------------------------------------------------------

#[test]
fn every_name_of_a_driver_and_of_a_same_site_is_read() {
    for (names, driver) in [
        (&["in_memory", "inmemory", "MEMORY"][..], "in_memory"),
        (&["disk", "file"], "disk"),
        (&["solidb", "soliddb", "db"], "solidb"),
        (&["solikv", "kv", "redis"], "solikv"),
        (&["cookie", "encrypted_cookie"], "cookie"),
    ] {
        for name in names {
            let read = name.parse::<SessionDriver>().map(|d| d.to_string());
            assert_eq!(read.as_deref(), Ok(driver), "{name}");
        }
    }
    assert!("memcached".parse::<SessionDriver>().is_err());
    for (name, same_site) in [
        ("Strict", "Strict"),
        ("none", "None"),
        ("lax", "Lax"),
        ("", "Lax"),
    ] {
        let read = name.parse::<SameSite>().map(|s| s.to_string());
        assert_eq!(read.as_deref(), Ok(same_site), "{name:?}");
    }
    assert!("sideways".parse::<SameSite>().is_err());
}

// ---- the trait's defaults ----------------------------------------------

#[test]
fn a_store_without_more_to_say_knows_a_session_by_reading_it() {
    let store = Stub::default();
    assert!(store.exists(KNOWN));
    assert!(!store.exists(UNKNOWN));
    assert_eq!(store.existing_id(KNOWN).as_deref(), Some(KNOWN));
    assert_eq!(store.existing_id(UNKNOWN), None);
    assert_eq!(store.existing_id("not an id"), None);
    assert_eq!(store.outgoing_cookie_value(), None);
}

// ---- warming -----------------------------------------------------------

#[test]
fn only_a_store_over_the_network_is_kept_warm() {
    assert!(keeps_warm("solidb", None));
    assert!(keeps_warm("solikv", Some("1")));
    assert!(!keeps_warm("solidb", Some("0")));
    assert!(!keeps_warm("disk", None));
    assert!(!keeps_warm("in_memory", Some("1")));
}

#[test]
fn the_ping_runs_for_a_store_over_the_network_only() -> Outcome {
    let _restored = restored();
    let runtime = tokio::runtime::Runtime::new().map_err(|e| e.to_string())?;
    use_store(Stub {
        driver: "disk",
        ..Stub::default()
    });
    assert!(!spawn_session_keep_warm(runtime.handle().clone()));
    use_store(Stub {
        driver: "solidb",
        ..Stub::default()
    });
    assert!(spawn_session_keep_warm(runtime.handle().clone()));
    Ok(())
}

#[test]
fn a_change_is_logged_once() {
    let down = Err("refused".to_string());
    assert_eq!(keep_warm_change(true, &Ok(())), None);
    assert_eq!(keep_warm_change(false, &down), None);
    let lost = keep_warm_change(true, &down).unwrap_or_default();
    assert!(lost.contains("refused"), "{lost}");
    assert_eq!(
        keep_warm_change(false, &Ok(())).as_deref(),
        Some("connection recovered")
    );
}

#[test]
fn warming_waits_longer_each_time_and_says_the_first_failure() {
    let store = Stub {
        down: 6,
        ..Stub::default()
    };
    let (mut waited, mut said) = (Vec::new(), Vec::new());
    warm_until_ready(
        &store,
        |delay| waited.push(delay.as_millis()),
        |line| said.push(line),
    );
    assert_eq!(waited, [200, 400, 800, 1_600, 2_000, 2_000]);
    assert_eq!(said.len(), 2, "{said:?}");
    assert!(said[0].starts_with("not ready yet (down 0)"), "{said:?}");
    // A stub answers at once and no delay is slept here, but a loaded
    // machine takes more than 0.0.
    let took = said[1]
        .strip_prefix("ready (")
        .and_then(|rest| rest.split_once("ms, "))
        .and_then(|(ms, _)| ms.parse::<f64>().ok());
    assert!(took.is_some_and(|ms| ms < 200.0), "{said:?}");
    assert!(said[1].ends_with(" 7 attempt(s))"), "{said:?}");
}

#[test]
fn a_server_is_ready_once_its_store_has_answered() -> Outcome {
    let _restored = restored();
    let runtime = tokio::runtime::Runtime::new().map_err(|e| e.to_string())?;
    let wait = || {
        for _ in 0..400 {
            if session_store_ready() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    };
    SESSION_READY.store(false, Ordering::Relaxed);
    assert!(!session_store_ready());
    mark_session_store_ready();
    assert!(session_store_ready());

    // Nothing to reach: ready at once, and never pinged.
    SESSION_READY.store(false, Ordering::Relaxed);
    let pings = Arc::new(AtomicU32::new(0));
    use_store(Stub {
        driver: "disk",
        pings: pings.clone(),
        ..Stub::default()
    });
    spawn_session_readiness_probe(runtime.handle().clone());
    assert!(session_store_ready());
    assert_eq!(pings.load(Ordering::SeqCst), 0);

    SESSION_READY.store(false, Ordering::Relaxed);
    use_store(Stub {
        driver: "solidb",
        down: 1,
        pings: pings.clone(),
        ..Stub::default()
    });
    spawn_session_readiness_probe(runtime.handle().clone());
    assert!(wait(), "never ready");
    assert_eq!(pings.load(Ordering::SeqCst), 2);
    Ok(())
}

// ---- which stores are refused -------------------------------------------

#[test]
fn a_store_away_from_this_machine_is_encrypted_and_authenticated() {
    for host in ["localhost:8080", "http://127.0.0.1:6745", "[::1]:8080"] {
        assert_eq!(check_solidb_host(host, false), Ok(()), "{host}");
        assert_eq!(check_solikv_host(host), Ok(()), "{host}");
    }
    assert_eq!(check_solidb_host("https://db.example.com", true), Ok(()));
    let plain = error_of(check_solidb_host("http://db.example.com", true));
    assert!(plain.contains("refuses plaintext HTTP"), "{plain}");
    let open = error_of(check_solidb_host("https://db.example.com", false));
    assert!(open.contains("requires authentication"), "{open}");
    let kv = error_of(check_solikv_host("kv.example.com"));
    assert!(kv.contains("plaintext TCP"), "{kv}");
}

#[test]
fn the_configured_store_is_checked() {
    let config = |driver| SessionConfig {
        driver,
        solidb_host: Some("http://db.example.com".to_string()),
        solikv_host: Some("kv.example.com".to_string()),
        ..SessionConfig::default()
    };
    let refused = |driver| error_of(config(driver).create_store_where(false).map(|_| ()));
    let solidb = refused(SessionDriver::Solidb);
    assert!(solidb.contains("refuses plaintext HTTP"), "{solidb}");
    let solikv = refused(SessionDriver::Solikv);
    assert!(solikv.contains("plaintext TCP"), "{solikv}");
    for driver in [SessionDriver::Solidb, SessionDriver::Solikv] {
        assert!(config(driver).create_store_where(true).is_ok());
    }
}

#[test]
fn an_insecure_store_is_opted_into_by_name_or_by_a_test_run() {
    for yes in ["1", "true", "yes"] {
        assert!(insecure_session_store_allowed(false, Some(yes)));
    }
    for no in [None, Some("0"), Some("")] {
        assert!(!insecure_session_store_allowed(false, no));
        assert!(insecure_session_store_allowed(true, no));
    }
}

#[test]
fn a_key_or_a_user_and_its_password_authenticate() {
    let some = || Some("x".to_string());
    let auth = |key, user, password| {
        SessionConfig {
            solidb_api_key: key,
            solidb_username: user,
            solidb_password: password,
            ..SessionConfig::default()
        }
        .has_solidb_auth()
    };
    assert!(auth(some(), None, None));
    assert!(auth(None, some(), some()));
    assert!(!auth(None, some(), None));
    assert!(!auth(None, None, some()));
    assert!(!auth(None, None, None));
}

#[test]
fn a_cookie_store_needs_its_secret() -> Outcome {
    let _restored = restored();
    use_driver(SessionDriver::Cookie)?;
    assert_eq!(get_current_store().driver_name(), "cookie");
    for secret in [None, Some(String::new())] {
        let refused = SessionConfig {
            driver: SessionDriver::Cookie,
            secret,
            ..SessionConfig::default()
        };
        let said = error_of(refused.create_store().map(|_| ()));
        assert!(said.contains("SOLI_SESSION_SECRET"), "{said}");
    }
    Ok(())
}

// ---- the in-memory store ------------------------------------------------

#[test]
fn a_session_ends_past_its_ttl_or_its_lifetime() {
    let s = Duration::from_secs;
    assert!(!ended(s(10), s(10), s(10), 0));
    assert!(ended(s(11), s(10), s(11), 0));
    assert!(!ended(s(1), s(10), s(20), 20));
    assert!(ended(s(1), s(10), s(21), 20));
    assert!(!ended(s(1), s(10), s(1_000_000), 0));
    assert!(!past_quarter(s(25), s(100)));
    assert!(past_quarter(s(26), s(100)));
}

#[test]
fn the_cap_is_read_from_the_environment() {
    assert_eq!(max_in_memory_sessions(None), 100_000);
    assert_eq!(max_in_memory_sessions(Some("junk")), 100_000);
    assert_eq!(max_in_memory_sessions(Some(" 12 ")), 12);
    if std::env::var_os("SOLI_SESSION_MAX_IN_MEMORY").is_none() {
        assert_eq!(max_in_memory_sessions_from_env(), 100_000);
    }
}

fn idle(seconds: u64) -> Session {
    let mut session = Session::new();
    let now = session.last_accessed;
    session.last_accessed = now.checked_sub(Duration::from_secs(seconds)).unwrap_or(now);
    session
}

/// Put `session` in the store's map, as it is.
fn put(store: &InMemorySessionStore, id: &str, session: Session) {
    store.write_shard(id).insert(id.to_string(), session);
    store.len.fetch_add(1, Ordering::Relaxed);
}

fn idle_for(store: &InMemorySessionStore, id: &str) -> Option<u64> {
    let shard = store.read_shard(id);
    shard
        .get(id)
        .map(|session| session.last_accessed.elapsed().as_secs())
}

#[test]
fn a_use_keeps_a_session_alive() {
    let store = InMemorySessionStore::new().with_max_age(Duration::from_secs(100));
    for (id, seconds) in [("read", 20), ("stale", 60), ("set", 60), ("delete", 60)] {
        put(&store, id, idle(seconds));
    }
    assert!(store.exists("read") && store.exists("stale"));
    store.set("set", "k", json!(1));
    assert_eq!(store.delete("delete", "k"), None);
    assert_eq!(idle_for(&store, "read"), Some(20), "not a quarter yet");
    for id in ["stale", "set", "delete"] {
        assert!(idle_for(&store, id) < Some(5), "{id}");
    }
    let moved = store.regenerate("read");
    assert!(idle_for(&store, &moved) < Some(5));
}

#[test]
fn an_expired_session_in_memory_is_not_brought_back() {
    let store = InMemorySessionStore::new().with_max_age(Duration::from_secs(100));
    let expired = || {
        let mut session = idle(101);
        session.data.insert("user_id".to_string(), json!(7));
        let id = Uuid::new_v4().to_string();
        put(&store, &id, session);
        id
    };
    let id = expired();
    assert_eq!(store.get(&id, "user_id"), None);
    store.set(&id, "seen", json!(1));
    assert_eq!(store.delete(&id, "user_id"), None);
    assert!(!store.exists(&id));
    assert_ne!(store.get_or_create(&id), id);
    let moved = store.regenerate(&expired());
    assert_eq!(store.get(&moved, "user_id"), None);
}

#[test]
fn a_key_is_answered_as_it_is_deleted() {
    let store = InMemorySessionStore::new();
    let id = store.create_session();
    store.set(&id, "k", json!(5));
    assert_eq!(store.delete(&id, "k"), Some(json!(5)));
    assert_eq!(store.delete(&id, "k"), None);
    assert_eq!(store.get(&id, "k"), None);
    assert_eq!(store.get_or_create(&id), id);
    let other = store.get_or_create(UNKNOWN);
    assert!(is_valid_session_id(&other) && other != UNKNOWN);
    assert!(store.exists(&other));
    assert_eq!(store.driver_name(), "in_memory");
}

#[test]
fn sessions_spread_over_the_shards() {
    let store = InMemorySessionStore::new().with_max_sessions(0);
    for _ in 0..400 {
        store.create_session();
    }
    let used = store
        .shards
        .iter()
        .filter(|shard| shard.read().is_ok_and(|shard| !shard.is_empty()));
    assert_eq!(used.count(), IN_MEMORY_SESSION_SHARDS);
    assert_eq!(store.session_count(), 400, "no cap: none evicted");
}

#[test]
fn nothing_is_evicted_below_the_cap() {
    let store = InMemorySessionStore::new().with_max_sessions(10);
    let ids: Vec<String> = (0..10).map(|_| store.create_session()).collect();
    assert_eq!(store.session_count(), 10);
    assert!(ids.iter().all(|id| store.exists(id)));
    store.create_session();
    assert_eq!(store.session_count(), 10);
}

#[test]
fn a_full_shard_gives_up_its_least_recent_tenth() {
    let store = InMemorySessionStore::new().with_max_age(Duration::from_secs(1_000));
    let mut ids = Vec::new();
    let shard = store.shard_index(KNOWN);
    for n in 0.. {
        let id = format!("session-{n}");
        if store.shard_index(&id) == shard {
            put(&store, &id, idle(100 + ids.len() as u64));
            ids.push(id);
        }
        if ids.len() == 40 {
            break;
        }
    }
    store.evict_for(KNOWN);
    let left: Vec<&String> = ids.iter().filter(|id| store.exists(id)).collect();
    assert_eq!(left, ids[..36].iter().collect::<Vec<_>>());
    assert_eq!(store.session_count(), 36);
}

#[test]
fn expired_sessions_leave_before_live_ones() {
    let store = InMemorySessionStore::new().with_max_age(Duration::from_secs(100));
    let shard = store.shard_index(KNOWN);
    let here: Vec<String> = (0..)
        .map(|n| format!("session-{n}"))
        .filter(|id| store.shard_index(id) == shard)
        .take(5)
        .collect();
    for (n, id) in here.iter().enumerate() {
        put(&store, id, idle(if n < 2 { 101 } else { 50 }));
    }
    store.evict_for(KNOWN);
    assert_eq!(store.session_count(), 3);
    assert!(here[2..].iter().all(|id| idle_for(&store, id).is_some()));
}

/// A shard with nothing to give: the next ones are asked, all the way round.
#[test]
fn room_is_made_in_any_shard() {
    for shard in 0..IN_MEMORY_SESSION_SHARDS {
        let store = InMemorySessionStore::new();
        let only = (0..)
            .map(|n| format!("session-{n}"))
            .find(|id| store.shard_index(id) == shard)
            .unwrap_or_default();
        for start in 0..IN_MEMORY_SESSION_SHARDS {
            put(&store, &only, idle(0));
            let asked = (0..)
                .map(|n| format!("asked-{n}"))
                .find(|id| store.shard_index(id) == start)
                .unwrap_or_default();
            store.evict_for(&asked);
            assert_eq!(store.session_count(), 0, "from {start} to {shard}");
        }
    }
}

#[test]
fn a_sweep_keeps_the_count_and_the_live_sessions() {
    let store = InMemorySessionStore::new().with_max_age(Duration::from_secs(100));
    for n in 0..20 {
        put(&store, &format!("live-{n}"), idle(50));
        put(&store, &format!("dead-{n}"), idle(101));
    }
    store.cleanup();
    assert_eq!(store.session_count(), 20);
    assert!((0..20).all(|n| store.exists(&format!("live-{n}"))));
}

#[test]
fn a_sweep_waits_for_its_interval() {
    let dead_after = |interval: Duration, count_trigger: bool| {
        let store = InMemorySessionStore::new()
            .with_max_age(Duration::from_secs(100))
            .with_cleanup_interval(interval);
        put(&store, "dead", idle(101));
        std::thread::sleep(Duration::from_millis(20));
        store.maybe_cleanup(count_trigger);
        store.session_count()
    };
    let hour = Duration::from_secs(3_600);
    assert_eq!(dead_after(hour, false), 1);
    assert_eq!(dead_after(hour, true), 0);
    assert_eq!(dead_after(Duration::from_millis(10), false), 0);
}

#[test]
fn the_interval_counts_from_the_last_sweep() {
    let store = InMemorySessionStore::new()
        .with_max_age(Duration::from_secs(100))
        .with_cleanup_interval(Duration::from_millis(200));
    std::thread::sleep(Duration::from_millis(220));
    store.maybe_cleanup(false);
    put(&store, "dead", idle(101));
    store.maybe_cleanup(false);
    assert_eq!(store.session_count(), 1, "just swept");
    std::thread::sleep(Duration::from_millis(220));
    store.maybe_cleanup(false);
    assert_eq!(store.session_count(), 0);
}

// ---- cookies -------------------------------------------------------------

#[test]
fn a_cookie_holds_what_cannot_split_it() {
    for (name, value) in [
        ("a", ""),
        ("a", "b c"),
        ("a", "b=c"),
        ("a", "~"),
        ("a\u{e9}", "\u{e9}"),
    ] {
        assert_eq!(
            validate_cookie_pair(name, value),
            Ok(()),
            "{name:?} {value:?}"
        );
    }
    for value in ["a;b", "a\r", "a\n", "a\0", "a\u{1f}", "a\u{7f}"] {
        assert!(validate_cookie_pair("a", value).is_err(), "{value:?}");
        assert!(validate_cookie_pair(value, "a").is_err(), "{value:?}");
        let path = build_cookie_attributes(&hash(&[("path", text(value))]));
        assert!(path.is_err(), "{value:?}");
    }
    for name in ["", "a=b", "a b", "a\tb"] {
        assert!(validate_cookie_pair(name, "a").is_err(), "{name:?}");
    }
    let spaced = build_cookie_attributes(&hash(&[("path", text("/a b"))]));
    assert_eq!(spaced.as_deref(), Ok("; Path=/a b"));
}

#[test]
fn a_response_cookie_is_read_back_then_taken_once() {
    clear_response_cookies();
    assert_eq!(peek_response_cookie("a"), None);
    set_response_cookie_with_attrs("a", "1", "; Path=/");
    set_response_cookie_with_attrs("b", "2", "");
    set_response_cookie_with_attrs("a", "3", "; Secure");
    assert!(crate::template::response_cache::is_response_dirty());
    assert_eq!(peek_response_cookie("a").as_deref(), Some("3"));
    assert_eq!(peek_response_cookie("b").as_deref(), Some("2"));
    let cookie = |n: &str, v: &str, a: &str| (n.to_string(), v.to_string(), a.to_string());
    assert_eq!(
        take_response_cookies(),
        [
            cookie("a", "1", "; Path=/"),
            cookie("b", "2", ""),
            cookie("a", "3", "; Secure")
        ]
    );
    assert!(take_response_cookies().is_empty());
    set_response_cookie_with_attrs("a", "1", "");
    clear_response_cookies();
    assert_eq!(peek_response_cookie("a"), None);
}

#[test]
fn a_cookie_header_is_read_by_name() {
    let header = Some("a=1; b = two=2 ;; =nameless; flag; a=later");
    let cookies = parse_cookies_from_header(header);
    let read = |name: &str| cookies.get(name).map(String::as_str);
    assert_eq!(read("a"), Some("1"));
    assert_eq!(read("b"), Some("two=2"));
    assert_eq!(cookies.len(), 2, "{cookies:?}");
    assert!(parse_cookies_from_header(None).is_empty());

    let pairs = parse_cookie_pairs(header);
    let read = |name: &str| match pairs.get(&HashKey::String(name.into())) {
        Some(Value::String(value)) => Some(value.to_string()),
        _ => None,
    };
    assert_eq!(read("a").as_deref(), Some("1"));
    assert_eq!(read("b").as_deref(), Some("two=2"));
    assert_eq!(pairs.len(), 2);
    assert!(parse_cookie_pairs(None).is_empty());
}

#[test]
fn the_session_cookie_is_found_among_the_parsed_ones() {
    let id = |header| session_id_from_cookie_pairs(&parse_cookie_pairs(Some(header)));
    assert_eq!(
        id("session_id=plain; __Host-session_id=host").as_deref(),
        Some("host")
    );
    assert_eq!(id("a=1; session_id=plain").as_deref(), Some("plain"));
    assert_eq!(id("a=1"), None);
    let not_text = hash(&[("session_id", Value::Int(1))]);
    assert_eq!(session_id_from_cookie_pairs(&not_text), None);
}

#[test]
fn an_id_is_a_hyphenated_uuid() {
    assert!(is_valid_session_id(KNOWN));
    // A UUID, but not in the form the stores give.
    assert!(!is_valid_session_id("11111111111141118111111111111111"));
    assert!(!is_valid_session_id(
        "urn:uuid:11111111-1111-4111-8111-111111111111"
    ));
    // 36 bytes, but no UUID.
    assert!(!is_valid_session_id("1111111111111111111111111111111111zz"));
}

#[test]
fn set_cookie_options_become_attributes() {
    let attrs = |pairs: &[(&str, Value)]| build_cookie_attributes(&hash(pairs));
    for (given, sent) in [("lax", "Lax"), ("STRICT", "Strict")] {
        assert_eq!(
            attrs(&[("same_site", text(given))]),
            Ok(format!("; Path=/; SameSite={sent}"))
        );
    }
    assert_eq!(
        attrs(&[("same_site", text("None"))]).as_deref(),
        Ok("; Path=/; SameSite=None; Secure")
    );
    assert_eq!(
        attrs(&[("max_age", Value::Int(0))]).as_deref(),
        Ok("; Path=/; Max-Age=0")
    );
    assert!(attrs(&[("max_age", Value::Int(-1))]).is_err());
    assert_eq!(
        attrs(&[("secure", Value::Bool(true))]).as_deref(),
        Ok("; Path=/; Secure")
    );
    assert_eq!(
        attrs(&[("signed", Value::Bool(true))]).as_deref(),
        Ok("; Path=/")
    );
}

#[test]
fn seal_options_say_how_and_for_how_long() {
    use cookie_jar::SealMode;
    let read = |pairs: &[(&str, Value)]| {
        seal_options(&hash(pairs)).map(|(mode, max_age)| {
            let mode = match mode {
                SealMode::Plain => "plain",
                SealMode::Encrypted => "encrypted",
                SealMode::Signed => "signed",
            };
            (mode, max_age)
        })
    };
    let yes = Value::Bool(true);
    assert_eq!(read(&[]), Ok(("plain", None)));
    assert_eq!(read(&[("encrypted", yes.clone())]), Ok(("encrypted", None)));
    assert_eq!(read(&[("signed", yes.clone())]), Ok(("signed", None)));
    assert_eq!(read(&[("signed", Value::Bool(false))]), Ok(("plain", None)));
    assert_eq!(read(&[("max_age", Value::Int(0))]), Ok(("plain", Some(0))));
    assert_eq!(read(&[("max_age", Value::Int(9))]), Ok(("plain", Some(9))));
    assert_eq!(read(&[("max_age", Value::Int(-9))]), Ok(("plain", None)));
    assert!(read(&[("signed", Value::Int(1))]).is_err());
    assert!(read(&[("signed", yes.clone()), ("encrypted", yes)]).is_err());
}

#[test]
fn set_cookie_seals_what_it_is_asked_to() -> Outcome {
    let _restored = restored();
    use_driver(SessionDriver::InMemory)?;
    let jar = cookie_jar::current_jar()?;
    let sealed = |how: &str| -> Result<String, String> {
        call(
            "set_cookie",
            &[
                text("cart"),
                options(&[("n", Value::Int(3))]),
                options(&[(how, Value::Bool(true))]),
            ],
        )?;
        Ok(peek_response_cookie("cart").unwrap_or_default())
    };
    let encrypted = sealed("encrypted")?;
    assert_eq!(jar.open_encrypted("cart", &encrypted), Ok(json!({"n": 3})));
    let signed = sealed("signed")?;
    assert_eq!(jar.open_signed("cart", &signed), Ok(json!({"n": 3})));

    call("set_cookie", &[text("plain"), text("value")])?;
    assert_eq!(peek_response_cookie("plain").as_deref(), Some("value"));
    assert!(call("set_cookie", &[text("plain"), options(&[])]).is_err());
    Ok(())
}

// ---- a request's session ---------------------------------------------------

#[test]
fn a_realtime_frame_runs_under_its_socket_s_session() -> Outcome {
    let _restored = restored();
    use_driver(SessionDriver::InMemory)?;
    assert_eq!(resolve_realtime_session(None), None);
    assert_eq!(resolve_realtime_session(Some("not an id")), None);
    assert_eq!(
        resolve_realtime_session(Some(UNKNOWN)).as_deref(),
        Some(UNKNOWN)
    );

    use_driver(SessionDriver::Cookie)?;
    let store = get_current_store();
    let id = store.create_session();
    store.set(&id, "user_id", json!(7));
    let sealed = store.outgoing_cookie_value().unwrap_or_default();
    // What the last request left is not this socket's.
    assert_eq!(resolve_realtime_session(None), None);
    assert_eq!(store.get(&id, "user_id"), None);
    assert_eq!(resolve_realtime_session(Some(&sealed)), Some(id.clone()));
    assert_eq!(store.get(&id, "user_id"), Some(json!(7)));
    Ok(())
}

#[test]
fn a_request_resolves_the_session_its_cookie_names() -> Outcome {
    let _restored = restored();
    use_driver(SessionDriver::InMemory)?;
    let id = get_current_store().create_session();
    assert_eq!(resolve_existing_session(Some(&id)), Some(id.clone()));
    assert_eq!(resolve_existing_session(Some(UNKNOWN)), None);
    assert_eq!(resolve_existing_session(Some("not an id")), None);
    assert_eq!(resolve_existing_session(None), None);
    let header = format!("a=1; session_id={id}");
    assert_eq!(
        existing_session_id_from_cookie(Some(&header)),
        Some(id.clone())
    );
    assert_eq!(existing_session_id_from_cookie(Some("a=1")), None);

    // Asked of the store with a malformed id, it would say it has it.
    use_store(Stub::default());
    assert_eq!(resolve_existing_session(Some("not an id")), None);

    use_driver(SessionDriver::Cookie)?;
    let store = get_current_store();
    let id = store.create_session();
    let sealed = store.outgoing_cookie_value().unwrap_or_default();
    assert_eq!(resolve_existing_session(Some(&sealed)), Some(id));
    assert_eq!(resolve_existing_session(Some("a;b")), None);
    Ok(())
}

#[test]
fn a_store_that_fails_raises() {
    let _restored = restored();
    use_store(Stub {
        fails: true,
        ..Stub::default()
    });
    let said = error_of(write_session_value("k", json!(1)));
    assert!(
        said.contains("Failed to create a session: no store"),
        "{said}"
    );
    assert_eq!(get_current_session_id(), None);
    // Outside a request the failure is not kept for the next call.
    assert_eq!(on_store(|store| store.driver_name().len()), Ok(0));

    // In one, the store that failed is not asked again.
    let _request = super::super::session_request_cache::RequestSessionCache::begin();
    assert!(on_store(|store| store.create_session()).is_err());
    let mut asked = false;
    assert!(on_store(|_| asked = true).is_err());
    assert!(!asked);
}

#[test]
fn a_first_write_creates_the_session_the_rest_uses() -> Outcome {
    let _restored = restored();
    use_driver(SessionDriver::InMemory)?;
    write_session_value("k", json!(1))?;
    let id = get_current_session_id().unwrap_or_default();
    assert!(is_valid_session_id(&id));
    write_session_value("k", json!(2))?;
    assert_eq!(get_current_session_id(), Some(id.clone()));
    assert_eq!(get_current_store().get(&id, "k"), Some(json!(2)));
    Ok(())
}

#[test]
fn a_csrf_token_is_made_once_per_session() -> Outcome {
    let _restored = restored();
    use_driver(SessionDriver::InMemory)?;
    assert_eq!(current_csrf_token()?, None);
    let token = ensure_csrf_token()?;
    assert_eq!(token.len(), 32);
    assert_eq!(ensure_csrf_token()?, token);
    assert_eq!(current_csrf_token()?, Some(token.clone()));
    set_current_session_id(None);
    assert_ne!(ensure_csrf_token()?, token, "another session");
    Ok(())
}

#[test]
fn a_destroyed_session_is_replaced() -> Outcome {
    let _restored = restored();
    use_driver(SessionDriver::InMemory)?;
    call("session_set", &[text("user_id"), Value::Int(7)])?;
    let id = get_current_session_id();
    call("session_destroy", &[])?;
    assert!(get_current_session_id().is_some() && get_current_session_id() != id);

    // The cookie driver empties its own state, and keeps the id it resolved.
    use_driver(SessionDriver::Cookie)?;
    set_current_session_id(None);
    call("session_set", &[text("user_id"), Value::Int(7)])?;
    let id = get_current_session_id();
    call("session_destroy", &[])?;
    assert_eq!(get_current_session_id(), id);
    assert_eq!(
        get_current_store().get(&id.unwrap_or_default(), "user_id"),
        None
    );
    Ok(())
}

#[test]
fn the_end_of_a_request_sends_the_cookie_its_driver_needs() -> Outcome {
    let _restored = restored();
    use_driver(SessionDriver::InMemory)?;
    assert_eq!(finalize_session_cookie(Some("a"), Some("a"), false), None);
    let sent = finalize_session_cookie(Some("a"), None, false).unwrap_or_default();
    assert!(sent.starts_with("session_id=a; "), "{sent}");

    use_driver(SessionDriver::Cookie)?;
    let store = get_current_store();
    assert_eq!(finalize_session_cookie(Some("a"), None, false), None);
    store.create_session();
    let sealed = store.outgoing_cookie_value().unwrap_or_default();
    let sent = finalize_session_cookie(Some("a"), Some("a"), false).unwrap_or_default();
    assert!(sent.starts_with("session_id=v1."), "{sent}");
    assert!(!sealed.is_empty());
    Ok(())
}

#[test]
fn a_host_prefix_needs_a_secure_cookie() {
    let _restored = restored();
    SESSION_CONFIG.write(|config| {
        config.host_prefix = true;
        config.same_site = SameSite::Lax;
    });
    assert!(create_session_cookie("a", true).starts_with("__Host-session_id=a; "));
    assert!(create_session_cookie("a", false).starts_with("session_id=a; "));
    SESSION_CONFIG.write(|config| config.host_prefix = false);
    assert!(create_session_cookie("a", true).starts_with("session_id=a; "));
}

// ---- session_configure ------------------------------------------------------

fn configured(pairs: &[(&str, Value)]) -> Result<SessionConfig, String> {
    call("session_configure", &[options(pairs)])?;
    Ok(get_session_config())
}

#[test]
fn session_configure_reads_every_option() -> Outcome {
    let _restored = restored();
    let directory = tempfile::tempdir().map_err(|e| e.to_string())?;
    let path = directory.path().join("sessions");
    let path = path.to_string_lossy();
    let disk = configured(&[("driver", text("disk")), ("path", text(&path))])?;
    assert_eq!(disk.driver, SessionDriver::Disk);
    assert_eq!(disk.path.as_deref(), Some(&*path));
    assert!(directory.path().join("sessions").is_dir());
    let cookie = configured(&[("driver", text("cookie")), ("secret", text(SECRET))])?;
    assert_eq!(cookie.secret.as_deref(), Some(SECRET));
    assert_eq!(get_current_store().driver_name(), "cookie");
    configured(&[("driver", text("memory"))])?;

    type Read = fn(&SessionConfig) -> Option<String>;
    let of: [(&[&str], Read); 7] = [
        (&["solidb_host", "solidb_addr"], |c| c.solidb_host.clone()),
        (&["solidb_database", "database"], |c| {
            c.solidb_database.clone()
        }),
        (&["solidb_collection", "collection"], |c| {
            c.solidb_collection.clone()
        }),
        (&["solidb_api_key", "api_key"], |c| c.solidb_api_key.clone()),
        (&["solidb_username", "username"], |c| {
            c.solidb_username.clone()
        }),
        (&["solidb_password", "password"], |c| {
            c.solidb_password.clone()
        }),
        (&["solikv_token", "token"], |c| c.solikv_token.clone()),
    ];
    for (names, read) in of {
        for name in names {
            let set = configured(&[(name, text(name))])?;
            assert_eq!(read(&set).as_deref(), Some(*name));
        }
    }
    let host = configured(&[("solikv_host", text("localhost"))])?;
    assert_eq!(host.solikv_host.as_deref(), Some("localhost"));
    Ok(())
}

#[test]
fn session_configure_refuses_a_port_and_a_ttl_out_of_range() -> Outcome {
    let _restored = restored();
    for port in [1, 6_380, 65_535] {
        let set = configured(&[("solikv_port", Value::Int(port))])?;
        assert_eq!(set.solikv_port.map(i64::from), Some(port));
    }
    assert_eq!(configured(&[("port", Value::Int(7))])?.solikv_port, Some(7));
    for port in [0, -1, 65_536] {
        let said = error_of(configured(&[("port", Value::Int(port))]).map(|_| ()));
        assert!(said.contains("out of range"), "{port}: {said}");
    }
    assert_eq!(configured(&[("ttl", Value::Int(1))])?.ttl, 1);
    for ttl in [0, -1] {
        let said = error_of(configured(&[("ttl", Value::Int(ttl))]).map(|_| ()));
        assert!(said.contains("positive"), "{ttl}: {said}");
    }
    Ok(())
}

//! One budget for every process of an application.
//!
//! [`rate_limit`](super::rate_limit) counts in the memory of its process. Two
//! of them behind a proxy gave a client twice the sign-in attempts, and a
//! deployment gave them all back (#1341). An application whose sessions are in
//! SoliDB or SoliKV already has a store that all its processes reach: the
//! limits are counted there. `SOLI_RATE_LIMIT_STORE` names another place:
//! `solidb`, `solikv` (with the settings of the session driver of that name),
//! or `memory` for a count per process. Specs count in memory unless it is set.
//!
//! What is counted is the same: the requests of the window that slides behind
//! now. The store holds them as `[time, how many]`, one entry for each sixtieth
//! of the window, so a counter stays small whatever its limit; a request can
//! count for that sixtieth longer than its window. Counters are written over
//! the one that was read, as sessions are.
//!
//! - A store that fails does not refuse anyone: this process counts alone for
//!   [`AWAY`], and says so in the log.
//! - A spent budget is remembered for [`REFUSED`], so a client that hammers a
//!   refused form does not make the store pay for it.

use std::collections::HashMap;
use std::sync::Arc;

use sha2::{Digest, Sha256};
use web_time::{Duration, Instant};

use super::rate_limit::SharedLimits;
use super::session::{get_current_store, SessionConfig, SessionDriver, SessionStore};
use super::session_lifetime::{id_lock, now_ms, MAX_TRIES};
use crate::serve::tenant::TenantValue;
use crate::solidb_http::ConditionalWrite;

/// How long this process counts alone after the store failed.
const AWAY: Duration = Duration::from_secs(10);
/// How long a spent budget is refused without asking the store.
const REFUSED: Duration = Duration::from_secs(1);
/// The refusals remembered at once: past it they are forgotten, and asked again.
const MAX_REFUSED: usize = 10_000;
/// The parts of a window whose requests are one entry.
const PARTS: i64 = 60;

/// A counter as it was read.
pub struct Held {
    pub text: String,
    /// What tells the store that nobody has written it since.
    pub revision: Option<String>,
}

/// A store that every process of the application reads and writes. A key is
/// `<application>:<hash>`.
pub trait Counters {
    fn load(&self, key: &str) -> Result<Option<Held>, String>;

    /// Write `text`, for `ttl` seconds, over the counter that was read (`None`:
    /// over nothing).
    fn save(
        &self,
        key: &str,
        text: &str,
        over: Option<&Held>,
        ttl: u64,
    ) -> Result<ConditionalWrite, String>;

    fn remove(&self, key: &str) -> Result<(), String>;

    /// Remove every counter of `app`.
    fn remove_all(&self, app: &str) -> Result<(), String>;
}

pub const HOOKS: SharedLimits = SharedLimits {
    spend: |key, limit, window| shared(|to| spend(to, key, limit, window)),
    usage: |key, limit, window| shared(|to| usage(to, key, limit, window)),
    reset: |key| {
        REMEMBERED.write(HashMap::clear);
        shared(|to| to.remove(&key_of(key)));
    },
    reset_all: || {
        REMEMBERED.write(HashMap::clear);
        shared(|to| to.remove_all(&APP.read(String::clone)));
    },
};

/// Where the limits of an application are counted.
#[derive(Clone)]
enum Place {
    Memory,
    /// With the sessions, when all the processes reach them.
    Sessions,
    Store(Arc<dyn SessionStore>),
}

static PLACE: TenantValue<Place> = TenantValue::read_mostly(|| {
    let of = |name: &str| crate::platform::env::var(name).unwrap_or_default();
    place(
        of("SOLI_RATE_LIMIT_STORE").trim(),
        of("APP_ENV") == "test",
        open,
    )
});

/// The store of `driver`, with the settings the sessions would have there.
fn open(driver: SessionDriver) -> Result<Arc<dyn SessionStore>, String> {
    let sessions = SessionConfig::default();
    SessionConfig { driver, ..sessions }.create_store()
}

fn place(
    setting: &str,
    in_specs: bool,
    open: impl Fn(SessionDriver) -> Result<Arc<dyn SessionStore>, String>,
) -> Place {
    if setting.is_empty() {
        return if in_specs {
            Place::Memory
        } else {
            Place::Sessions
        };
    }
    match setting.parse() {
        Ok(SessionDriver::InMemory) => Place::Memory,
        Ok(driver @ (SessionDriver::Solidb | SessionDriver::Solikv)) => open(driver).map_or_else(
            |e| {
                eprintln!("[soli] rate limits are counted by each process alone: {e}");
                Place::Memory
            },
            Place::Store,
        ),
        _ => {
            eprintln!(
                "[soli] SOLI_RATE_LIMIT_STORE={setting} is not memory, solidb or solikv: ignored"
            );
            Place::Sessions
        }
    }
}

/// This application, for the counters of several that share a store: its name
/// in `soli.toml`, which its processes have in common wherever they run.
static APP: TenantValue<String> = TenantValue::read_mostly(|| {
    let manifest = crate::serve::tenant::app_root().join("soli.toml");
    let name = crate::module::declared_name(&manifest);
    digest(&name.unwrap_or_default(), 8)
});

/// The budgets known to be spent, and until when.
static REMEMBERED: TenantValue<HashMap<String, Instant>> = TenantValue::new(HashMap::new);

/// Until when this process counts alone.
static ALONE: TenantValue<Option<Instant>> = TenantValue::read_mostly(|| None);

fn digest(text: &str, bytes: usize) -> String {
    let hash = Sha256::digest(text.as_bytes());
    hash.iter()
        .take(bytes)
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// A key holds an address or an e-mail: the store has its hash.
fn key_of(key: &str) -> String {
    format!("{}:{}", APP.read(String::clone), digest(key, 16))
}

/// Ask the shared store. `None`: there is none, or it does not answer.
fn shared<T>(ask: impl FnOnce(&dyn Counters) -> Result<T, String>) -> Option<T> {
    let store = match PLACE.read(Place::clone) {
        Place::Memory => return None,
        Place::Sessions => get_current_store(),
        Place::Store(store) => store,
    };
    let counters = store.counters()?;
    if ALONE.read(|until| until.is_some_and(|until| Instant::now() < until)) {
        return None;
    }
    ask(counters)
        .inspect_err(|e| {
            eprintln!(
                "[soli] rate limits are counted by this process alone for {} s, the {} store failed: {e}",
                AWAY.as_secs(),
                store.driver_name()
            );
            ALONE.write(|until| *until = Some(Instant::now() + AWAY));
        })
        .ok()
}

/// The requests of one key: when, in milliseconds, and how many.
struct Count(Vec<(i64, u64)>);

impl Count {
    /// Those of the window that ends `now`.
    fn read(text: Option<&str>, now: i64, window: i64) -> Self {
        let mut requests: Vec<(i64, u64)> = text
            .and_then(|text| serde_json::from_str(text).ok())
            .unwrap_or_default();
        requests.retain(|(at, _)| *at > now - window);
        Self(requests)
    }

    fn left(&self, limit: usize) -> usize {
        let spent: u64 = self.0.iter().map(|(_, count)| count).sum();
        limit.saturating_sub(spent as usize)
    }

    /// One more, now: with those of the same part of the window, or its own.
    fn add(&mut self, now: i64, window: i64) {
        let part = (window / PARTS).max(1);
        match self.0.last_mut() {
            Some((at, count)) if *at / part == now / part => {
                *at = now.max(*at);
                *count += 1;
            }
            _ => self.0.push((now, 1)),
        }
    }

    /// How long until the oldest one is out of the window.
    fn reset(&self, now: i64, window: i64) -> Duration {
        let oldest = self.0.iter().map(|(at, _)| at).min();
        let wait = oldest.map_or(0, |at| at + window - now);
        Duration::from_millis(wait.max(0) as u64)
    }
}

fn millis(window: Duration) -> i64 {
    i64::try_from(window.as_millis()).unwrap_or(i64::MAX / 2)
}

fn spend(to: &dyn Counters, key: &str, limit: usize, window: Duration) -> Result<bool, String> {
    let budget = format!("{limit}:{}:{key}", window.as_secs());
    let known = REMEMBERED.read(|spent| spent.get(&budget).copied());
    if known.is_some_and(|until| Instant::now() < until) {
        return Ok(false);
    }

    // The threads of this process take turns; its neighbours are seen below.
    let _turn = id_lock(key);
    let (key, length) = (key_of(key), millis(window));
    for _ in 0..MAX_TRIES {
        let held = to.load(&key)?;
        let now = now_ms();
        let mut count = Count::read(held.as_ref().map(|held| held.text.as_str()), now, length);
        if count.left(limit) == 0 {
            refuse(budget, count.reset(now, length));
            return Ok(false);
        }
        count.add(now, length);
        let text = serde_json::to_string(&count.0).map_err(|e| e.to_string())?;
        let ttl = window.as_secs().max(1);
        if to.save(&key, &text, held.as_ref(), ttl)? == ConditionalWrite::Written {
            return Ok(true);
        }
    }
    Err("other writes kept coming first".to_string())
}

fn refuse(budget: String, reset: Duration) {
    REMEMBERED.write(|spent| {
        if spent.len() >= MAX_REFUSED {
            spent.clear();
        }
        spent.insert(budget, Instant::now() + reset.min(REFUSED));
    });
}

fn usage(
    to: &dyn Counters,
    key: &str,
    limit: usize,
    window: Duration,
) -> Result<(usize, Duration), String> {
    let held = to.load(&key_of(key))?;
    let (now, length) = (now_ms(), millis(window));
    let count = Count::read(held.as_ref().map(|held| held.text.as_str()), now, length);
    Ok((count.left(limit), count.reset(now, length)))
}

#[cfg(test)]
mod tests {
    use super::super::session::store_tests::{Fake, Meanwhile};
    use super::*;
    use serde_json::json;

    type Outcome = Result<(), String>;

    const MINUTE: Duration = Duration::from_secs(60);
    const LENGTH: i64 = 60_000;

    #[test]
    fn the_window_slides_behind_now() {
        let mut count = Count::read(None, 0, LENGTH);
        assert_eq!((count.left(3), count.reset(0, LENGTH)), (3, Duration::ZERO));
        for now in [100, 200, 5_000] {
            count.add(now, LENGTH);
        }
        assert_eq!(count.0, [(200, 2), (5_000, 1)], "a second is one entry");
        assert_eq!((count.left(3), count.left(4), count.left(1)), (0, 1, 0));
        assert_eq!(count.reset(10_200, LENGTH), Duration::from_secs(50));

        let text = json!(count.0).to_string();
        let left = |now| Count::read(Some(&text), now, LENGTH).left(3);
        assert_eq!((left(60_199), left(60_200)), (0, 2));
        assert_eq!((left(64_999), left(65_000)), (2, 3));
        assert_eq!(Count::read(Some("not a count"), 0, LENGTH).left(3), 3);

        // Another machine's clock may be ahead of this one's.
        let mut ahead = Count(vec![(9_500, 1)]);
        ahead.add(9_100, LENGTH);
        assert_eq!(ahead.0, [(9_500, 2)]);
        ahead.add(8_100, LENGTH);
        assert_eq!(ahead.reset(8_100, LENGTH), MINUTE);
        assert_eq!(
            Count(vec![(0, 1)]).reset(LENGTH + 5, LENGTH),
            Duration::ZERO
        );
    }

    #[test]
    fn a_counter_stays_small() {
        let mut count = Count(Vec::new());
        for now in 0..LENGTH / 10 {
            count.add(now * 10, LENGTH);
        }
        assert_eq!(count.0.len(), PARTS as usize);
        assert_eq!(count.left(10_000), 4_000);
        assert!(millis(Duration::MAX) > LENGTH, "a window without end");
        // A window shorter than its parts.
        count.add(LENGTH, 1);
        assert_eq!(count.0.last(), Some(&(LENGTH, 1)));
    }

    #[test]
    fn limits_are_counted_with_the_sessions_unless_told() -> Outcome {
        let fake = Fake::solikv()?;
        let of = |setting: &str, in_specs| {
            let place = place(setting, in_specs, |driver| match driver {
                SessionDriver::Solikv => Ok(Arc::new(fake.solikv_store())),
                _ => Err("no credentials".to_string()),
            });
            match place {
                Place::Memory => "memory",
                Place::Sessions => "sessions",
                Place::Store(store) => store.driver_name(),
            }
        };
        assert_eq!((of("", false), of("", true)), ("sessions", "memory"));
        assert_eq!(
            (of("memory", false), of("solikv", true)),
            ("memory", "solikv")
        );
        assert_eq!(
            of("solidb", false),
            "memory",
            "a store that cannot be opened"
        );
        assert_eq!(
            (of("disk", false), of("nowhere", false)),
            ("sessions", "sessions")
        );
        assert_eq!(open(SessionDriver::Solikv)?.driver_name(), "solikv");
        Ok(())
    }

    /// Two stores on one server, as two processes have.
    fn is_one_budget(here: &dyn Counters, there: &dyn Counters, name: &str) -> Outcome {
        let left = |to| usage(to, name, 3, MINUTE).map(|(left, _)| left);
        assert_eq!(usage(here, name, 3, MINUTE)?, (3, Duration::ZERO));
        assert!(spend(here, name, 3, MINUTE)? && spend(there, name, 3, MINUTE)?);
        assert_eq!((left(here)?, left(there)?), (1, 1));
        assert!(spend(here, name, 3, MINUTE)?);
        assert!(!spend(there, name, 3, MINUTE)? && !spend(here, name, 3, MINUTE)?);
        let (none, reset) = usage(there, name, 3, MINUTE)?;
        assert!(
            none == 0 && reset > MINUTE / 2 && reset <= MINUTE,
            "{reset:?}"
        );
        assert!(spend(here, &format!("{name}-other"), 3, MINUTE)?);
        assert!(
            spend(there, name, 4, MINUTE)?,
            "a larger budget has one left"
        );

        here.remove(&key_of(name))?;
        here.remove(&key_of(name))?;
        assert_eq!(left(there)?, 3);
        Ok(())
    }

    #[test]
    fn a_budget_is_shared_beside_the_sessions_in_solikv() -> Outcome {
        let fake = Fake::solikv()?;
        let (here, there) = (fake.solikv_store(), fake.solikv_store());
        is_one_budget(&here, &there, "kv")?;
        let app = APP.read(String::clone);
        let key = format!("soli:limit:{}", key_of("kv-other"));
        assert_eq!(fake.asked(&format!("EVAL {key} EX 60")), 1);

        here.save("another:1", "[]", None, 60)?;
        here.remove_all(&app)?;
        assert_eq!(usage(&there, "kv-other", 3, MINUTE)?.0, 3);
        assert!(there.load("another:1")?.is_some(), "another application's");
        Ok(())
    }

    #[test]
    fn a_budget_is_shared_beside_the_sessions_in_solidb() -> Outcome {
        let fake = Fake::solidb()?;
        let (here, there) = (fake.solidb_store(), fake.solidb_store());
        is_one_budget(&here, &there, "db")?;
        assert!(fake.asked("POST /_api/database/app/document/_rate_limits") >= 2);

        here.remove_all("3f")?;
        let query = fake.swept().ok_or("no query")?;
        assert_eq!(query["bindVars"], json!({"app": "3f"}));
        Ok(())
    }

    /// Another process spends between this one's read and its write.
    #[test]
    fn a_spend_that_raced_is_counted_beside_the_sessions() -> Outcome {
        let both = json!([[now_ms(), 2]]);
        let fake = Fake::solikv()?;
        fake.meanwhile(&[Meanwhile::Writes(both.clone())]);
        assert!(!spend(&fake.solikv_store(), "kv-race", 2, MINUTE)?);

        let fake = Fake::solidb()?;
        fake.meanwhile(&[Meanwhile::Writes(json!({"count": both.to_string()}))]);
        assert!(!spend(&fake.solidb_store(), "db-race", 2, MINUTE)?);
        Ok(())
    }

    /// In an application of its own: what is remembered is the application's,
    /// and other tests forget theirs.
    #[test]
    fn a_spent_budget_does_not_ask_the_store_each_time() -> Outcome {
        let fake = Fake::solikv()?;
        let store = fake.solikv_store();
        let app = crate::serve::tenant::register("limits-tests".into());
        crate::serve::tenant::scoped(app, || {
            for key in ["hammer", "nail"] {
                assert!(spend(&store, key, 1, MINUTE)? && !spend(&store, key, 1, MINUTE)?);
            }
            let asked = fake.asked("");
            for key in ["hammer", "nail"].repeat(10) {
                assert!(!spend(&store, key, 1, MINUTE)?);
            }
            assert_eq!(fake.asked(""), asked);
            Ok(())
        })
    }

    /// Two applications on one SoliKV, whatever their manifests hold.
    #[test]
    fn an_application_is_known_by_the_name_in_its_manifest() -> Outcome {
        let key_in = |package: &str| -> Result<String, String> {
            let app = tempfile::tempdir().map_err(|e| e.to_string())?;
            let manifest = format!("[package]\nlicense = \"MIT\"\n{package}");
            std::fs::write(app.path().join("soli.toml"), manifest).map_err(|e| e.to_string())?;
            let id = crate::serve::tenant::register(app.path().to_path_buf());
            Ok(crate::serve::tenant::scoped(id, || key_of("ip")))
        };
        let shop = key_in("name = \"shop\"")?;
        assert_eq!(shop, key_in("name = \"shop\"\nversion = \"2.0.0\"")?);
        assert_ne!(shop, key_in("name = \"blog\"")?);
        Ok(())
    }

    /// As an application meets it, in one of its own.
    #[test]
    fn a_store_that_fails_leaves_the_count_to_the_process() -> Outcome {
        let app = tempfile::tempdir().map_err(|e| e.to_string())?;
        let manifest = "[package]\nname = \"shop\"\n";
        std::fs::write(app.path().join("soli.toml"), manifest).map_err(|e| e.to_string())?;
        let fake = Fake::solikv()?;
        let id = crate::serve::tenant::register(app.path().to_path_buf());
        crate::serve::tenant::scoped(id, || {
            PLACE.write(|place| *place = Place::Store(Arc::new(fake.solikv_store())));
            let try_it = || (HOOKS.spend)("sign-in", 1, MINUTE);
            assert_eq!((try_it(), try_it()), (Some(true), Some(false)));
            assert_eq!(
                (HOOKS.usage)("sign-in", 1, MINUTE).map(|(left, _)| left),
                Some(0)
            );
            assert_eq!(
                fake.asked(&format!("EVAL soli:limit:{}:", digest("shop", 8))),
                1
            );
            (HOOKS.reset)("sign-in");
            assert_eq!((try_it(), try_it()), (Some(true), Some(false)));
            (HOOKS.reset_all)();
            assert_eq!(try_it(), Some(true));

            (HOOKS.reset_all)();
            fake.refuses_writes(true);
            assert_eq!(try_it(), None);
            fake.refuses_writes(false);
            let asked = fake.asked("");
            assert_eq!(
                (try_it(), (HOOKS.usage)("sign-in", 1, MINUTE)),
                (None, None)
            );
            assert_eq!(fake.asked(""), asked, "not asked again at once");

            ALONE.write(|until| *until = Some(Instant::now()));
            assert_eq!(try_it(), Some(true));
            PLACE.write(|place| *place = Place::Memory);
            assert_eq!(try_it(), None);
        });
        Ok(())
    }
}

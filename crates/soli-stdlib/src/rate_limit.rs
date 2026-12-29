use soli_core::interpreter::environment::Environment;
use soli_core::interpreter::value::{
    Class, HashKey, HashPairs, Instance, NativeFunction, Value, NATIVE_CONSTRUCTOR,
};
use soli_ctx::tenant::TenantValue;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::OnceLock;
use web_time::{Duration, Instant};

/// Counts a limit where every process of the application sees it, installed by
/// the host ([`share`]). `None`: it is not shared, count it here.
#[derive(Clone, Copy)]
pub struct SharedLimits {
    /// Spend one request of the key's budget: was there one left?
    pub spend: fn(&str, usize, Duration) -> Option<bool>,
    /// The requests left, and when the oldest one stops counting.
    pub usage: fn(&str, usize, Duration) -> Option<(usize, Duration)>,
    pub reset: fn(&str),
    pub reset_all: fn(),
}

static SHARED: OnceLock<SharedLimits> = OnceLock::new();

/// Install the host's shared counters. First call wins.
pub fn share(limits: SharedLimits) {
    // ignored: a second install is the same functions again.
    let _ = SHARED.set(limits);
}

/// Spend one request of `key`'s budget: `limit` per `window`.
fn spend(key: &str, limit: usize, window: Duration) -> bool {
    let shared = SHARED.get().and_then(|s| (s.spend)(key, limit, window));
    shared.unwrap_or_else(|| {
        RATE_LIMIT_STORE.write(|store| store.get_or_create(key, limit, window).is_allowed().0)
    })
}

/// What is left of `key`'s budget: allowed, how many, and when the oldest
/// request stops counting.
fn usage(key: &str, limit: usize, window: Duration) -> (bool, usize, Duration) {
    let shared = SHARED.get().and_then(|s| (s.usage)(key, limit, window));
    match shared {
        Some((remaining, reset)) => (remaining > 0, remaining, reset),
        None => RATE_LIMIT_STORE.read(|store| store.status(key, limit, window)),
    }
}

/// Rate-limit buckets of an application, shared by the threads of this process.
/// Several processes count together through [`SharedLimits`]; these are for one
/// that is alone, or whose shared store does not answer.
///
/// Per application, not per process: buckets are keyed by whatever the app
/// throttles on (an IP, a user, a route name). Shared, one application's
/// traffic would spend another's budget, and a key that collides between two
/// apps — `"login"`, say — would throttle them jointly.
static RATE_LIMIT_STORE: TenantValue<RateLimitStore> = TenantValue::new(RateLimitStore::new);

/// Cap on distinct rate-limit keys. Without this, an attacker minting a
/// fresh key per request (rotating IP spoof, random token, …) grows the
/// process-global `HashMap` without bound. Once full, inserting a new key
/// evicts an existing bucket (after reclaiming expired ones) so the store
/// stays bounded while every live key keeps its own independent counter.
const MAX_BUCKETS: usize = 10_000;

/// Run expiry cleanup every N write ops so empty buckets are reclaimed
/// without requiring apps to call `RateLimiter.cleanup()` manually.
const CLEANUP_EVERY_OPS: u64 = 64;

struct RateLimitBucket {
    requests: Vec<Instant>,
    limit: usize,
    window: Duration,
}

impl RateLimitBucket {
    fn new(limit: usize, window: Duration) -> Self {
        Self {
            requests: Vec::new(),
            limit,
            window,
        }
    }

    /// When this bucket last saw a request, for least-recently-used eviction.
    /// An empty bucket is the best possible victim.
    fn last_activity(&self) -> Option<Instant> {
        self.requests.last().copied()
    }

    fn is_allowed(&mut self) -> (bool, usize, Duration) {
        let now = Instant::now();
        let window_start = now - self.window;

        self.requests.retain(|t| *t > window_start);

        let remaining = if self.requests.len() < self.limit {
            self.limit - self.requests.len()
        } else {
            0
        };

        if self.requests.len() < self.limit {
            self.requests.push(now);
            let wait_time = if self.requests.len() == 1 {
                Duration::ZERO
            } else {
                let oldest_in_window = &self.requests[0];
                if self.requests.len() == self.limit {
                    (*oldest_in_window + self.window).saturating_duration_since(now)
                } else {
                    Duration::ZERO
                }
            };
            (true, remaining.saturating_sub(1), wait_time)
        } else {
            let reset_time = self.requests[0] + self.window - now;
            (false, 0, reset_time)
        }
    }

    fn status(&self) -> (usize, usize, Duration) {
        let now = Instant::now();
        let window_start = now - self.window;
        let valid_requests: Vec<&Instant> = self
            .requests
            .iter()
            .filter(|t| **t > window_start)
            .collect();
        let remaining = self.limit.saturating_sub(valid_requests.len());
        let reset_time = if let Some(oldest) = valid_requests.first() {
            **oldest + self.window - now
        } else {
            Duration::ZERO
        };
        (self.limit, remaining, reset_time)
    }
}

struct RateLimitStore {
    buckets: HashMap<String, RateLimitBucket>,
    ops_since_cleanup: u64,
}

impl RateLimitStore {
    fn new() -> Self {
        Self {
            buckets: HashMap::new(),
            ops_since_cleanup: 0,
        }
    }

    fn maybe_auto_cleanup(&mut self) {
        self.ops_since_cleanup = self.ops_since_cleanup.saturating_add(1);
        if self.ops_since_cleanup >= CLEANUP_EVERY_OPS {
            self.ops_since_cleanup = 0;
            self.cleanup();
        }
    }

    fn get_or_create(&mut self, key: &str, limit: usize, window: Duration) -> &mut RateLimitBucket {
        self.maybe_auto_cleanup();

        if !self.buckets.contains_key(key) && self.buckets.len() >= MAX_BUCKETS {
            // Reclaim expired buckets first — cheap and usually enough.
            self.cleanup();
            // Still full ⇒ a genuine unique-key flood. Evict existing buckets
            // to make room instead of collapsing every over-cap key into one
            // shared bucket. Each surviving key keeps its own (limit, window),
            // so counts are never mixed across keys or rate-limit rules. The
            // evicted key just restarts its window (fail-open for that one key
            // — the safe direction), and memory stays bounded at MAX_BUCKETS.
            // Evict the least recently active bucket rather than whichever key
            // the map happens to hand back first. An arbitrary victim meant a
            // key-flood could reset a *live* limiter — the attacker's own, or
            // another client's — so filling the map was itself a way past the
            // throttle.
            while !self.buckets.contains_key(key) && self.buckets.len() >= MAX_BUCKETS {
                // Among the buckets that still have requests left: one that
                // is at its limit is a limiter doing its work, and evicting
                // it hands its key a fresh budget. Five guesses at a victim's
                // address, then ten thousand requests under random keys, used
                // to make the victim's (now the least recently active) the
                // one that went — a lockout became "five guesses per flood".
                // Only when every bucket is spent is the oldest taken anyway.
                let oldest = |spent_too: bool| {
                    self.buckets
                        .iter()
                        .filter(|(_, bucket)| spent_too || bucket.status().1 > 0)
                        .min_by_key(|(_, bucket)| bucket.last_activity())
                        .map(|(k, _)| k.clone())
                };
                let Some(victim) = oldest(false).or_else(|| oldest(true)) else {
                    break;
                };
                self.buckets.remove(&victim);
            }
        }

        self.buckets
            .entry(key.to_string())
            .or_insert_with(|| RateLimitBucket::new(limit, window))
    }

    fn status(&self, key: &str, limit: usize, _window: Duration) -> (bool, usize, Duration) {
        if let Some(bucket) = self.buckets.get(key) {
            let (_total, remaining, reset) = bucket.status();
            (remaining > 0, remaining, reset)
        } else {
            (true, limit, Duration::ZERO)
        }
    }

    fn cleanup(&mut self) {
        let now = Instant::now();
        self.buckets.retain(|_, bucket| {
            let window_start = now - bucket.window;
            bucket.requests.retain(|t| *t > window_start);
            !bucket.requests.is_empty() || bucket.limit == 0
        });
    }
}

pub fn register_rate_limit_builtins(env: &mut Environment) {
    let mut class_methods: HashMap<String, Rc<NativeFunction>> = HashMap::new();

    // `RateLimiter(key, limit, window_seconds)`. Without it the class had no
    // constructor, the arguments were dropped, and every method then failed
    // with "RateLimiter instance missing key".
    class_methods.insert(
        NATIVE_CONSTRUCTOR.to_string(),
        Rc::new(NativeFunction::new("RateLimiter", None, |args| {
            const USAGE: &str = "RateLimiter(key, limit, window_seconds)";
            let this = match args.first() {
                Some(Value::Instance(inst)) => inst,
                _ => return Err(format!("{USAGE} must be called on the class")),
            };
            if args.len() != 4 {
                return Err(format!(
                    "{USAGE} expects 3 arguments, got {}",
                    args.len() - 1
                ));
            }
            let key = match &args[1] {
                Value::String(s) => s.clone(),
                other => {
                    return Err(format!(
                        "{USAGE}: key must be a String, got {}",
                        other.type_name()
                    ))
                }
            };
            let limit = match &args[2] {
                Value::Int(i) if *i >= 0 => *i,
                other => {
                    return Err(format!(
                        "{USAGE}: limit must be an Int of 0 or more, got {}",
                        other.type_name()
                    ))
                }
            };
            let window = match &args[3] {
                Value::Int(i) if *i > 0 => *i,
                other => {
                    return Err(format!(
                        "{USAGE}: window_seconds must be an Int above 0, got {}",
                        other.type_name()
                    ))
                }
            };
            let mut inst = this.borrow_mut();
            inst.set("key", Value::String(key));
            inst.set("limit", Value::Int(limit));
            inst.set("window", Value::Int(window));
            Ok(Value::Null)
        })),
    );

    class_methods.insert(
        "allowed".to_string(),
        Rc::new(NativeFunction::new(
            "RateLimiter.allowed",
            Some(0),
            |args| {
                let this = match args.first() {
                    Some(Value::Instance(inst)) => inst,
                    _ => {
                        return Err(
                            "RateLimiter.allowed() must be called on an instance".to_string()
                        )
                    }
                };
                let key = match this.borrow().fields.get("key").cloned() {
                    Some(Value::String(s)) => s.clone(),
                    _ => return Err("RateLimiter instance missing key".to_string()),
                };
                let limit = match this.borrow().fields.get("limit").cloned() {
                    Some(Value::Int(i)) => i as usize,
                    _ => return Err("RateLimiter instance missing limit".to_string()),
                };
                let window = match this.borrow().fields.get("window").cloned() {
                    Some(Value::Int(i)) => i as u64,
                    _ => return Err("RateLimiter instance missing window".to_string()),
                };

                if limit == 0 {
                    return Ok(Value::Bool(true));
                }

                Ok(Value::Bool(spend(&key, limit, Duration::from_secs(window))))
            },
        )),
    );

    class_methods.insert(
        "throttle".to_string(),
        Rc::new(NativeFunction::new(
            "RateLimiter.throttle",
            Some(0),
            |args| {
                let this = match args.first() {
                    Some(Value::Instance(inst)) => inst,
                    _ => {
                        return Err(
                            "RateLimiter.throttle() must be called on an instance".to_string()
                        )
                    }
                };
                let key = match this.borrow().fields.get("key").cloned() {
                    Some(Value::String(s)) => s.clone(),
                    _ => return Err("RateLimiter instance missing key".to_string()),
                };
                let limit = match this.borrow().fields.get("limit").cloned() {
                    Some(Value::Int(i)) => i as usize,
                    _ => return Err("RateLimiter instance missing limit".to_string()),
                };
                let window = match this.borrow().fields.get("window").cloned() {
                    Some(Value::Int(i)) => i as u64,
                    _ => return Err("RateLimiter instance missing window".to_string()),
                };

                if limit == 0 {
                    return Ok(Value::Int(0)); // no limit, as allowed() reads it
                }

                // A read, like status(): asking how long to wait must not use
                // up one of the attempts it is asking about. It used to call
                // is_allowed(), which records a request whenever one fits.
                let (allowed, _remaining, reset) = usage(&key, limit, Duration::from_secs(window));
                if allowed {
                    return Ok(Value::Int(0));
                }
                // Rounded up: waiting the returned number of seconds is enough.
                Ok(Value::Int(reset.as_millis().div_ceil(1000) as i64))
            },
        )),
    );

    class_methods.insert(
        "status".to_string(),
        Rc::new(NativeFunction::new("RateLimiter.status", Some(0), |args| {
            let this = match args.first() {
                Some(Value::Instance(inst)) => inst,
                _ => return Err("RateLimiter.status() must be called on an instance".to_string()),
            };
            let key = match this.borrow().fields.get("key").cloned() {
                Some(Value::String(s)) => s.clone(),
                _ => return Err("RateLimiter instance missing key".to_string()),
            };
            let limit = match this.borrow().fields.get("limit").cloned() {
                Some(Value::Int(i)) => i as usize,
                _ => return Err("RateLimiter instance missing limit".to_string()),
            };
            let window = match this.borrow().fields.get("window").cloned() {
                Some(Value::Int(i)) => i as u64,
                _ => return Err("RateLimiter instance missing window".to_string()),
            };

            let (allowed, remaining, reset) = usage(&key, limit, Duration::from_secs(window));

            let mut result: HashPairs = HashPairs::default();
            result.insert(HashKey::String("allowed".into()), Value::Bool(allowed));
            result.insert(
                HashKey::String("remaining".into()),
                Value::Int(remaining as i64),
            );
            result.insert(
                HashKey::String("reset_in".into()),
                Value::Int(reset.as_secs() as i64),
            );
            result.insert(HashKey::String("limit".into()), Value::Int(limit as i64));
            result.insert(HashKey::String("window".into()), Value::Int(window as i64));

            Ok(Value::Hash(Rc::new(RefCell::new(result))))
        })),
    );

    class_methods.insert(
        "headers".to_string(),
        Rc::new(NativeFunction::new(
            "RateLimiter.headers",
            Some(0),
            |args| {
                let this = match args.first() {
                    Some(Value::Instance(inst)) => inst,
                    _ => {
                        return Err(
                            "RateLimiter.headers() must be called on an instance".to_string()
                        )
                    }
                };
                let limit = match this.borrow().fields.get("limit").cloned() {
                    Some(Value::Int(i)) => i as usize,
                    _ => return Err("RateLimiter instance missing limit".to_string()),
                };
                let key = match this.borrow().fields.get("key").cloned() {
                    Some(Value::String(s)) => s.clone(),
                    _ => return Err("RateLimiter instance missing key".to_string()),
                };
                let window = match this.borrow().fields.get("window").cloned() {
                    Some(Value::Int(i)) => i as u64,
                    _ => return Err("RateLimiter instance missing window".to_string()),
                };
                let (_, left, reset) = usage(&key, limit, Duration::from_secs(window));
                let remaining = match this.borrow().fields.get("remaining").cloned() {
                    Some(Value::Int(i)) => i as usize,
                    _ => left,
                };
                // Rounded up, as `retry_after`: 0 would say "now".
                let reset = reset.as_millis().div_ceil(1000) as i64;

                let mut headers: HashPairs = HashPairs::default();
                headers.insert(
                    HashKey::String("X-RateLimit-Limit".into()),
                    Value::String(limit.to_string().into()),
                );
                headers.insert(
                    HashKey::String("X-RateLimit-Remaining".into()),
                    Value::String(remaining.to_string().into()),
                );
                headers.insert(
                    HashKey::String("X-RateLimit-Reset".into()),
                    Value::String(reset.to_string().into()),
                );

                Ok(Value::Hash(Rc::new(RefCell::new(headers))))
            },
        )),
    );

    class_methods.insert(
        "reset".to_string(),
        Rc::new(NativeFunction::new("RateLimiter.reset", Some(0), |args| {
            let this = match args.first() {
                Some(Value::Instance(inst)) => inst,
                _ => return Err("RateLimiter.reset() must be called on an instance".to_string()),
            };
            let key = match this.borrow().fields.get("key").cloned() {
                Some(Value::String(s)) => s.clone(),
                _ => return Err("RateLimiter instance missing key".to_string()),
            };

            // Here too: this process counts alone while the store is away.
            if let Some(shared) = SHARED.get() {
                (shared.reset)(&key);
            }
            RATE_LIMIT_STORE.write(|store| store.buckets.remove(&*key));
            Ok(Value::Bool(true))
        })),
    );

    let mut static_methods: HashMap<String, Rc<NativeFunction>> = HashMap::new();

    static_methods.insert(
        "reset_all".to_string(),
        Rc::new(NativeFunction::new(
            "RateLimiter.reset_all",
            Some(0),
            |_args| {
                if let Some(shared) = SHARED.get() {
                    (shared.reset_all)();
                }
                RATE_LIMIT_STORE.write(|store| store.buckets.clear());
                Ok(Value::Bool(true))
            },
        )),
    );

    static_methods.insert(
        "cleanup".to_string(),
        Rc::new(NativeFunction::new(
            "RateLimiter.cleanup",
            Some(0),
            |_args| {
                RATE_LIMIT_STORE.write(|store| store.cleanup());
                Ok(Value::Bool(true))
            },
        )),
    );

    let class = Class {
        name: "RateLimiter".to_string(),
        superclass: None,
        native_static_methods: static_methods,
        native_methods: class_methods,
        static_fields: Rc::new(RefCell::new(HashMap::new())),
        nested_classes: Rc::new(RefCell::new(HashMap::new())),
        ..Default::default()
    };

    let rate_limiter_class = Rc::new(class);
    env.define(
        "RateLimiter".to_string(),
        Value::Class(Rc::clone(&rate_limiter_class)),
    );

    let class_for_from_ip = Rc::clone(&rate_limiter_class);
    env.define(
        "rate_limiter_from_ip".to_string(),
        // Variadic, not `Some(2)`: the window is optional and the body has
        // always read `args.get(2)`, but an exact arity of 2 made the
        // three-argument form the docs describe fail with "Wrong number of
        // arguments: expected 2, got 3" before the body ever ran. The
        // argument count is checked here instead.
        Value::NativeFunction(NativeFunction::new(
            "rate_limiter_from_ip",
            None,
            move |args| {
                if args.len() < 2 || args.len() > 3 {
                    return Err(format!(
                        "rate_limiter_from_ip(req, limit, window_seconds?) expects 2 or 3 arguments, got {}",
                        args.len()
                    ));
                }
                let req = match &args[0] {
                    Value::Hash(_) => &args[0],
                    other => {
                        return Err(format!(
                            "rate_limiter_from_ip() expects hash req, got {}",
                            other.type_name()
                        ))
                    }
                };
                let limit = match &args[1] {
                    Value::Int(i) => *i as usize,
                    other => {
                        return Err(format!(
                            "rate_limiter_from_ip() expects int limit, got {}",
                            other.type_name()
                        ))
                    }
                };
                // A non-integer window used to fall back to 60 silently, so a
                // typo produced a limiter with a window nobody asked for.
                let window = match args.get(2) {
                    None | Some(Value::Null) => 60,
                    Some(Value::Int(i)) => *i as u64,
                    Some(other) => {
                        return Err(format!(
                            "rate_limiter_from_ip() expects int window_seconds, got {}",
                            other.type_name()
                        ))
                    }
                };

                let ip = extract_client_ip(req).unwrap_or_default();
                // The limit and the window are part of the key. A bucket keeps
                // the limit it was created with, so two call sites with
                // different limits sharing `ip:<addr>` meant whichever ran
                // first set the budget of the other: an API limiter at 300
                // a minute, touched first, let sign-in guesses run at 300 a
                // minute too. Same limit and window still share one budget.
                let key = format!("ip:{}:{}:{}", rate_limit_ip_key(&ip), limit, window);

                let mut inst = Instance::new(Rc::clone(&class_for_from_ip));
                inst.set("key", Value::String(key.into()));
                inst.set("limit", Value::Int(limit as i64));
                inst.set("window", Value::Int(window as i64));
                Ok(Value::Instance(Rc::new(RefCell::new(inst))))
            },
        )),
    );

    let deprecated_function = |name: String| {
        Value::NativeFunction(NativeFunction::new(name.clone(), Some(0), move |_args| {
            Ok(Value::String(
                format!(
                    "{}() has been removed. Use RateLimiter class instead.",
                    name
                )
                .into(),
            ))
        }))
    };

    env.define(
        "rate_limit".to_string(),
        deprecated_function("rate_limit".to_string()),
    );
    env.define(
        "throttle".to_string(),
        deprecated_function("throttle".to_string()),
    );
    env.define(
        "rate_limit_status".to_string(),
        deprecated_function("rate_limit_status".to_string()),
    );
    env.define(
        "rate_limit_headers".to_string(),
        deprecated_function("rate_limit_headers".to_string()),
    );
    env.define(
        "rate_limit_reset".to_string(),
        deprecated_function("rate_limit_reset".to_string()),
    );
    env.define(
        "rate_limit_reset_all".to_string(),
        deprecated_function("rate_limit_reset_all".to_string()),
    );
    env.define(
        "rate_limit_cleanup".to_string(),
        deprecated_function("rate_limit_cleanup".to_string()),
    );
    env.define(
        "rate_limit_ip".to_string(),
        deprecated_function("rate_limit_ip".to_string()),
    );
}

/// Prefix length an IPv6 client is aggregated to for rate limiting.
///
/// A residential IPv6 allocation is normally a 64-bit prefix, giving one
/// household 2^64 addresses it can use freely. Keying on the full address
/// therefore meant a single host could take a fresh bucket for every request,
/// so the login and password-reset throttles in the auth scaffold simply never
/// tripped. IPv4 has no equivalent (an address is the unit), so it is keyed
/// whole. `SOLI_RATE_LIMIT_IPV6_PREFIX` widens or narrows this: 56 or 48
/// aggregates a whole site.
fn ipv6_prefix_len() -> u8 {
    soli_platform::env::var("SOLI_RATE_LIMIT_IPV6_PREFIX")
        .ok()
        .and_then(|v| v.trim().parse::<u8>().ok())
        .filter(|n| (1..=128).contains(n))
        .unwrap_or(64)
}

/// Bucket key for a client address: IPv4 verbatim, IPv6 aggregated to a prefix.
pub fn rate_limit_ip_key(ip: &str) -> String {
    let trimmed = ip.trim();
    let Ok(addr) = trimmed.parse::<std::net::IpAddr>() else {
        // Not an address (an empty string from a non-server context, or a
        // hostname): key it verbatim rather than silently collapsing callers.
        return trimmed.to_string();
    };
    let addr = match addr {
        // A dual-stack listener reports IPv4 peers as ::ffff:a.b.c.d; those are
        // IPv4 clients and must not be aggregated to a /64.
        std::net::IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => std::net::IpAddr::V4(v4),
            None => std::net::IpAddr::V6(v6),
        },
        other => other,
    };
    match addr {
        std::net::IpAddr::V4(v4) => v4.to_string(),
        std::net::IpAddr::V6(v6) => {
            let prefix_len = ipv6_prefix_len();
            let mut octets = v6.octets();
            let full_bytes = (prefix_len / 8) as usize;
            let remaining_bits = prefix_len % 8;
            if remaining_bits > 0 {
                octets[full_bytes] &= 0xffu8 << (8 - remaining_bits);
            }
            for byte in octets
                .iter_mut()
                .skip(full_bytes + usize::from(remaining_bits > 0))
            {
                *byte = 0;
            }
            format!("{}/{}", std::net::Ipv6Addr::from(octets), prefix_len)
        }
    }
}

/// SEC-030: derive a stable rate-limit key from the request.
///
/// Previously this function unconditionally trusted `X-Forwarded-For` from
/// the request headers — on a directly-exposed app, an attacker rotating
/// `X-Forwarded-For: <random>` per request would mint a fresh bucket each
/// time and bypass the limiter (including for login endpoints).
///
/// Behavior:
/// * `enable_trust_proxy()` ON: read `X-Forwarded-For` and take the
///   right-most entry. With a standard nginx-style
///   `proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for`,
///   the rightmost entry is the actual client as seen by the trusted
///   proxy; whatever the client tried to spoof in the header sits to
///   the left and is ignored.
/// * trust-proxy OFF (default): use the request hash's `remote_addr`
///   (the actual TCP peer IP populated by `serve/mod.rs`). Falls back
///   to `None` only when called from a non-server context.
///
/// `SOLI_CLIENT_IP_HEADER` (behind trust-proxy only) names a header that holds
/// the client address on its own, read before `X-Forwarded-For`: Cloudflare's
/// `CF-Connecting-IP`, or `X-Real-IP` from an nginx that sets it. Without trust
/// proxy it is ignored like `X-Forwarded-For`, since a client can send it.
/// Say once, in the log, that a forwarding header arrived while trust proxy
/// is off.
///
/// That is what a reverse proxy in front of the app looks like, and there
/// every visitor has the proxy's address: one rate-limit bucket for the
/// whole site, so fifteen requests from anyone close the sign-in form for
/// everyone. It is not turned on for the operator — on a directly exposed
/// app the header is the client's to write, and trusting it would let a
/// rotating value defeat every limiter — but a silent misconfiguration this
/// costly should not stay silent.
fn warn_once_if_forwarded(req: &HashPairs) {
    static WARNED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if WARNED.load(std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    let forwarded = req.iter().any(|(key, value)| {
        matches!(key, HashKey::String(name) if **name == *"headers")
            && matches!(value, Value::Hash(headers) if headers.borrow().iter().any(|(header, _)| {
                matches!(header, HashKey::String(name) if {
                    let name = name.to_ascii_lowercase();
                    name == "x-forwarded-for" || name == "forwarded" || name == "x-real-ip"
                })
            }))
    });
    if forwarded && !WARNED.swap(true, std::sync::atomic::Ordering::Relaxed) {
        eprintln!(
            "[soli] warning: a request carries a forwarding header (X-Forwarded-For / Forwarded) \
             but trust proxy is off, so client addresses are the proxy's: every visitor shares \
             one rate-limit budget. Behind a reverse proxy set SOLI_TRUST_PROXY=1 (and \
             SOLI_TRUSTED_PROXIES to its address); on a directly exposed server leave it off."
        );
    }
}

pub fn extract_client_ip(req: &Value) -> Option<String> {
    let hash = match req {
        Value::Hash(h) => h,
        _ => return None,
    };
    let borrowed = hash.borrow();

    if !super::trust_proxy::is_trust_proxy_enabled() {
        warn_once_if_forwarded(&borrowed);
    }
    if super::trust_proxy::is_trust_proxy_enabled() {
        if let Some(ip) = client_ip_header_value(&borrowed) {
            return Some(ip);
        }
        if let Some((_, Value::Hash(headers))) = borrowed
            .iter()
            .find(|(k, _)| matches!(k, HashKey::String(s) if **s == *"headers"))
        {
            let h_borrowed = headers.borrow();
            let xff = h_borrowed
                .iter()
                .find(|(k, _)| {
                    matches!(k, HashKey::String(s) if **s == *"x-forwarded-for" || **s == *"X-Forwarded-For")
                })
                .and_then(|(_, v)| {
                    if let Value::String(s) = v {
                        Some(s.as_ref())
                    } else {
                        None
                    }
                });
            if let Some(xff) = xff {
                // Take the rightmost non-empty entry — that's the address
                // the trusted proxy chose to record.
                if let Some(ip) = xff.rsplit(',').map(|s| s.trim()).find(|s| !s.is_empty()) {
                    return Some(ip.to_string());
                }
            }
        }
    }

    borrowed
        .iter()
        .find(|(k, _)| matches!(k, HashKey::String(s) if **s == *"remote_addr"))
        .and_then(|(_, v)| {
            if let Value::String(s) = v {
                Some(s.clone())
            } else {
                None
            }
        })
        .map(|s| s.to_string())
}

/// The address in the `SOLI_CLIENT_IP_HEADER` header, when that variable names
/// one and the request carries it.
fn client_ip_header_value(request: &HashPairs) -> Option<String> {
    let name = soli_platform::env::var("SOLI_CLIENT_IP_HEADER")
        .ok()
        .map(|n| n.trim().to_ascii_lowercase())
        .filter(|n| !n.is_empty())?;
    header_ip(request, &name)
}

/// The non-empty value of the request header `name` (lowercase), whatever
/// case the request used.
fn header_ip(request: &HashPairs, name: &str) -> Option<String> {
    let Some(Value::Hash(headers)) = request.get(&HashKey::String("headers".into())) else {
        return None;
    };
    let headers = headers.borrow();
    headers.iter().find_map(|(key, value)| match (key, value) {
        (HashKey::String(k), Value::String(v)) if k.to_ascii_lowercase() == name => {
            let ip = v.trim();
            (!ip.is_empty()).then(|| ip.to_string())
        }
        _ => None,
    })
}

/// Spend one request of `key`'s budget: `limit` per `window_secs`. `false` when
/// the budget is gone. The bucket is the one `RateLimiter(key, ...)` uses.
pub fn allow(key: &str, limit: usize, window_secs: u64) -> bool {
    if limit == 0 {
        return true;
    }
    spend(key, limit, Duration::from_secs(window_secs))
}

#[cfg(test)]
mod tests {
    use super::*;
    use soli_core::interpreter::value::HashPairs;
    use std::cell::RefCell;
    use std::rc::Rc;

    #[test]
    fn rate_limit_store_caps_bucket_count() {
        let mut store = RateLimitStore::new();
        let window = Duration::from_secs(60);
        // Fill to the cap with unique keys.
        for i in 0..MAX_BUCKETS {
            let key = format!("k{i}");
            let bucket = store.get_or_create(&key, 10, window);
            let _ = bucket.is_allowed();
        }
        assert!(
            store.buckets.len() <= MAX_BUCKETS,
            "bucket count {} exceeded cap",
            store.buckets.len()
        );
        // Flooding more unique keys evicts existing buckets rather than
        // growing the store or collapsing into a shared bucket. The store
        // stays capped, and the just-requested key always gets its own
        // bucket with the caller's own limit/window (no cross-key mixing).
        for i in 0..100 {
            let key = format!("flood{i}");
            let _ = store.get_or_create(&key, 10, window).is_allowed();
            assert!(
                store.buckets.len() <= MAX_BUCKETS,
                "flood should evict, not grow past cap: {}",
                store.buckets.len()
            );
            assert!(
                store.buckets.contains_key(&key),
                "the just-requested key must keep its own dedicated bucket"
            );
        }
    }

    #[test]
    fn rate_limit_auto_cleanup_drops_empty_buckets() {
        let mut store = RateLimitStore::new();
        // Zero window → timestamps immediately expire on next retain.
        let bucket = store.get_or_create("ephemeral", 5, Duration::from_secs(0));
        let _ = bucket.is_allowed();
        // Force enough ops to trip auto-cleanup.
        for i in 0..CLEANUP_EVERY_OPS {
            let _ = store.get_or_create(&format!("t{i}"), 1, Duration::from_secs(0));
        }
        // Expired / empty buckets should have been reclaimed.
        assert!(
            !store.buckets.contains_key("ephemeral")
                || store
                    .buckets
                    .get("ephemeral")
                    .map(|b| b.requests.is_empty())
                    .unwrap_or(true),
            "auto-cleanup should reclaim idle buckets"
        );
    }

    /// Bundled into one test because `TRUST_PROXY_ENABLED` is process-global —
    /// running cases as separate `#[test]` items would race them under
    /// cargo's parallel runner.
    #[test]
    fn a_named_client_ip_header_is_read_whatever_its_case() {
        let mut headers = HashPairs::default();
        headers.insert(
            HashKey::String("CF-Connecting-IP".into()),
            Value::String(" 198.51.100.7 ".into()),
        );
        let mut request = HashPairs::default();
        request.insert(
            HashKey::String("headers".into()),
            Value::Hash(Rc::new(RefCell::new(headers))),
        );
        assert_eq!(
            header_ip(&request, "cf-connecting-ip").as_deref(),
            Some("198.51.100.7")
        );
        assert_eq!(header_ip(&request, "x-real-ip"), None);
        assert_eq!(header_ip(&HashPairs::default(), "cf-connecting-ip"), None);
    }

    #[test]
    fn allow_spends_the_budget_of_one_key() {
        assert!(allow("spam-test:allow", 1, 60));
        assert!(!allow("spam-test:allow", 1, 60));
        assert!(allow("spam-test:other", 1, 60));
        assert!(allow("spam-test:unlimited", 0, 60));
    }

    #[test]
    fn extract_client_ip_honours_trust_proxy_gate() {
        // Helper to build a request hash with the given headers and remote.
        let make_req = |xff: Option<&str>, remote: Option<&str>| -> Value {
            let mut req: HashPairs = HashPairs::default();
            if let Some(xff) = xff {
                let mut headers: HashPairs = HashPairs::default();
                headers.insert(
                    HashKey::String("x-forwarded-for".into()),
                    Value::String(xff.to_string().into()),
                );
                req.insert(
                    HashKey::String("headers".into()),
                    Value::Hash(Rc::new(RefCell::new(headers))),
                );
            }
            if let Some(remote) = remote {
                req.insert(
                    HashKey::String("remote_addr".into()),
                    Value::String(remote.to_string().into()),
                );
            }
            Value::Hash(Rc::new(RefCell::new(req)))
        };

        // Save and restore the global flag.
        let prev = super::super::trust_proxy::is_trust_proxy_enabled();

        // Trust-proxy OFF: XFF is ignored, remote_addr wins.
        // SEC-030 attack scenario: client rotates `X-Forwarded-For: <random>` per
        // request; without the gate, the limiter is bypassed.
        super::super::trust_proxy::TRUST_PROXY_ENABLED.write(|on| *on = false);
        assert_eq!(
            extract_client_ip(&make_req(Some("1.1.1.1"), Some("203.0.113.5"))),
            Some("203.0.113.5".to_string()),
            "trust_proxy OFF must ignore X-Forwarded-For"
        );
        // Even if XFF rotates, the bucket key stays the peer IP.
        assert_eq!(
            extract_client_ip(&make_req(Some("99.99.99.99"), Some("203.0.113.5"))),
            Some("203.0.113.5".to_string()),
            "rotating XFF must not change the bucket when trust_proxy is off"
        );
        // No remote_addr → None (limiter falls back to a sane default).
        assert!(extract_client_ip(&make_req(Some("1.1.1.1"), None)).is_none());

        // Trust-proxy ON: take the rightmost XFF entry — the address the
        // trusted proxy chose to record.
        super::super::trust_proxy::TRUST_PROXY_ENABLED.write(|on| *on = true);
        assert_eq!(
            extract_client_ip(&make_req(Some("1.2.3.4"), Some("203.0.113.5"))),
            Some("1.2.3.4".to_string()),
            "single-hop XFF should resolve to the recorded client"
        );
        // `X-Forwarded-For: <spoofed>, <real>` — nginx-style append puts
        // the real client at the right.
        assert_eq!(
            extract_client_ip(&make_req(Some("99.99.99.99, 1.2.3.4"), Some("203.0.113.5"))),
            Some("1.2.3.4".to_string()),
            "rightmost XFF entry wins under trust_proxy"
        );
        // Trailing/leading whitespace tolerated.
        assert_eq!(
            extract_client_ip(&make_req(Some("a, b ,  1.2.3.4   "), None)),
            Some("1.2.3.4".to_string())
        );
        // Empty XFF falls back to remote_addr.
        assert_eq!(
            extract_client_ip(&make_req(Some(""), Some("203.0.113.5"))),
            Some("203.0.113.5".to_string())
        );

        // Restore.
        super::super::trust_proxy::TRUST_PROXY_ENABLED.write(|on| *on = prev);
    }
}

#[cfg(test)]
mod ip_key_tests {
    use super::*;

    /// An IPv4 address is the unit of identity and is keyed whole.
    #[test]
    fn ipv4_addresses_key_individually() {
        assert_eq!(rate_limit_ip_key("203.0.113.7"), "203.0.113.7");
        assert_ne!(
            rate_limit_ip_key("203.0.113.7"),
            rate_limit_ip_key("203.0.113.8")
        );
    }

    /// The bypass: a residential IPv6 allocation is a /64, so one host could
    /// take a fresh bucket per request and never trip the login throttle.
    /// Every address in a /64 must now share one bucket.
    #[test]
    fn ipv6_addresses_in_one_slash_64_share_a_bucket() {
        let a = rate_limit_ip_key("2001:db8:1:2::1");
        let b = rate_limit_ip_key("2001:db8:1:2:ffff:ffff:ffff:ffff");
        assert_eq!(a, b, "one /64 must be one bucket");
        // A different /64 is still a different client.
        assert_ne!(a, rate_limit_ip_key("2001:db8:1:3::1"));
    }

    /// A dual-stack listener reports IPv4 peers as ::ffff:a.b.c.d. Those are
    /// IPv4 clients and must not be collapsed into a /64 with their neighbours.
    #[test]
    fn ipv4_mapped_addresses_are_treated_as_ipv4() {
        assert_eq!(rate_limit_ip_key("::ffff:203.0.113.7"), "203.0.113.7");
        assert_ne!(
            rate_limit_ip_key("::ffff:203.0.113.7"),
            rate_limit_ip_key("::ffff:203.0.113.8")
        );
    }

    /// Anything that is not an address (no server context, a hostname) is keyed
    /// verbatim rather than collapsed into one shared bucket.
    #[test]
    fn non_addresses_are_kept_verbatim() {
        assert_eq!(rate_limit_ip_key(""), "");
        assert_eq!(rate_limit_ip_key("not-an-ip"), "not-an-ip");
    }

    /// Eviction under a key flood must take the least recently active bucket,
    /// not an arbitrary one — evicting a live limiter is itself a bypass.
    #[test]
    fn eviction_prefers_the_least_recently_active_bucket() {
        let mut store = RateLimitStore::new();
        let window = Duration::from_secs(60);

        // Fill the store, touching each key once as it is created.
        for i in 0..MAX_BUCKETS {
            let key = format!("k{i}");
            store.get_or_create(&key, 100, window).is_allowed();
        }
        // Re-touch one early key so it becomes the most recently active.
        store.get_or_create("k0", 100, window).is_allowed();

        // One more key forces an eviction.
        store.get_or_create("flood", 100, window).is_allowed();

        assert!(
            store.buckets.contains_key("k0"),
            "the freshly used bucket must survive an eviction"
        );
        assert!(store.buckets.len() <= MAX_BUCKETS);
    }
}

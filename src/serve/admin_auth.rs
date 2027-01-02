//! The gate in front of the built-in operator pages: `/__soli/jobs`,
//! `/__soli/errors`, `/__soli/slow_queries` and `/__soli/mobile`.
//!
//! Open in `--dev` to a loopback peer on a local host name. Everyone else —
//! a LAN peer in `--dev`, and every request in production — needs credentials:
//! HTTP Basic from `SOLI_<PAGE>_USER` + `SOLI_<PAGE>_PASSWORD`, or a `Bearer`
//! token from `SOLI_<PAGE>_TOKEN`. The shared `SOLI_ADMIN_USER` /
//! `SOLI_ADMIN_PASSWORD` / `SOLI_ADMIN_TOKEN` unlock every page, so an operator
//! configures one set instead of one per page. With nothing configured the page
//! answers 404, so production does not advertise that it exists.
//!
//! `/__soli/mobile` asks for more in production: it takes uploads and serves
//! install links nobody signs in for, so only its own `SOLI_MOBILE_*` turn it
//! on. The shared set opens it once it is on.

use base64::Engine;
use hyper::{header::HeaderMap, Response, StatusCode};

use crate::interpreter::builtins::crypto::do_secure_compare;

use super::{full, Bytes, ResponseBody};

#[derive(Debug, PartialEq, Eq)]
pub(super) enum DashAuth {
    Allow,
    NeedAuth,
    Hidden,
}

/// What one page accepts: every Basic pair and every token that is configured.
#[derive(Default)]
pub(super) struct Credentials {
    pub basic: Vec<(String, String)>,
    pub tokens: Vec<String>,
}

impl Credentials {
    fn is_empty(&self) -> bool {
        self.basic.is_empty() && self.tokens.is_empty()
    }
}

fn env_nonempty(name: &str) -> Option<String> {
    crate::platform::env::var(name)
        .ok()
        .filter(|s| !s.is_empty())
}

/// Pages the shared `SOLI_ADMIN_*` open but do not turn on in production.
fn needs_its_own_credentials(prefix: &str) -> bool {
    prefix == "MOBILE"
}

/// `SOLI_<prefix>_*` plus the shared `SOLI_ADMIN_*`.
fn configured(prefix: &str, dev_mode: bool) -> Credentials {
    configured_from(prefix, dev_mode, env_nonempty)
}

fn configured_from(
    prefix: &str,
    dev_mode: bool,
    env_nonempty: impl Fn(&str) -> Option<String>,
) -> Credentials {
    let mut creds = Credentials::default();
    for scope in [prefix, "ADMIN"] {
        if scope == "ADMIN" && !dev_mode && needs_its_own_credentials(prefix) && creds.is_empty() {
            break;
        }
        if let (Some(user), Some(password)) = (
            env_nonempty(&format!("SOLI_{scope}_USER")),
            env_nonempty(&format!("SOLI_{scope}_PASSWORD")),
        ) {
            creds.basic.push((user, password));
        }
        if let Some(token) = env_nonempty(&format!("SOLI_{scope}_TOKEN")) {
            creds.tokens.push(token);
        }
    }
    creds
}

fn parse_basic(headers: &HeaderMap) -> Option<(String, String)> {
    let raw = headers.get(hyper::header::AUTHORIZATION)?.to_str().ok()?;
    let b64 = raw.strip_prefix("Basic ")?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(b64.trim())
        .ok()?;
    let decoded = String::from_utf8(bytes).ok()?;
    let (user, password) = decoded.split_once(':')?;
    Some((user.to_string(), password.to_string()))
}

fn parse_bearer(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get(hyper::header::AUTHORIZATION)?.to_str().ok()?;
    raw.strip_prefix("Bearer ").map(|s| s.trim().to_string())
}

/// Does the page exist here: under `--dev`, or in production with the
/// credentials that turn it on?
pub(super) fn is_on(prefix: &str, dev_mode: bool) -> bool {
    dev_mode || !configured(prefix, dev_mode).is_empty()
}

/// Decide a request to the page whose variables are `SOLI_<prefix>_*`, and
/// count credentials it refuses against the caller's address.
pub(super) fn authorize(
    headers: &HeaderMap,
    dev_mode: bool,
    peer_ip: std::net::IpAddr,
    prefix: &str,
) -> DashAuth {
    let decision = decide(headers, dev_mode, peer_ip, prefix);
    if matches!(decision, DashAuth::NeedAuth) {
        record_refusal(headers, peer_ip);
    }
    decision
}

/// One refused request: a guess, when it presented credentials.
pub(super) fn record_refusal(headers: &HeaderMap, peer_ip: std::net::IpAddr) {
    if headers.contains_key(hyper::header::AUTHORIZATION) {
        failures::record(super::pipeline::forwarded_client_ip(peer_ip, headers));
    }
}

/// [`authorize`] without the count, for the overview: it asks the gate of
/// every page about one request, and credentials that open one of them were
/// counted as wrong guesses at the others.
pub(super) fn decide(
    headers: &HeaderMap,
    dev_mode: bool,
    peer_ip: std::net::IpAddr,
    prefix: &str,
) -> DashAuth {
    // `--dev` opens the page without credentials only to the machine it runs
    // on and to those `SOLI_DEV_TRUSTED_CLIENTS` lists, under a name that
    // cannot be DNS-rebound — the same rule as the rest of the dev bank.
    // `--dev` binds 0.0.0.0, so "open in dev" used to mean anyone on the LAN
    // could read job payloads and retry or cancel them. Anyone else falls
    // through to the credential check below, exactly as in production.
    let dev_local = dev_mode
        && super::dev_routes::may_open_dev_pages(peer_ip, headers)
        && super::dev_routes::is_local_dev_host_header(headers);
    let creds = configured(prefix, dev_mode);
    // Guessing is bounded per address: past the limit, that address is
    // answered as if nothing matched until the window passes.
    if !dev_local && failures::locked_out(super::pipeline::forwarded_client_ip(peer_ip, headers)) {
        return if creds.is_empty() {
            DashAuth::Hidden
        } else {
            DashAuth::NeedAuth
        };
    }
    authorize_with(headers, dev_local, &creds)
}

/// Wrong credentials presented to the operator pages, per address.
///
/// These pages (`/__soli/jobs`, `/errors`, `/slow_queries`…) took Basic or
/// Bearer guesses at the server's full throughput. Twenty wrong ones in five
/// minutes now close them to that address for the rest of the window. The
/// address is the client's own when the proxy in front is a trusted one
/// (`enable_trust_proxy()`), and the TCP peer otherwise: behind a proxy the
/// app does not trust, that is the proxy, and one visitor's guesses close the
/// pages to every operator. Right credentials are refused too while it lasts —
/// letting them through would tell a guesser which guess was right.
mod failures {
    use std::collections::HashMap;
    use std::net::IpAddr;
    use std::sync::{LazyLock, Mutex, MutexGuard};
    use web_time::{Duration, Instant};

    const LIMIT: u32 = 20;
    const WINDOW: Duration = Duration::from_secs(300);
    const MAX_TRACKED: usize = 10_000;

    static SEEN: LazyLock<Mutex<Seen>> = LazyLock::new(Mutex::default);

    pub(super) fn locked_out(peer: IpAddr) -> bool {
        seen().locked_out(peer, Instant::now())
    }

    pub(super) fn record(peer: IpAddr) {
        seen().record(peer, Instant::now());
    }

    fn seen() -> MutexGuard<'static, Seen> {
        SEEN.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Per address: how many, and when the first of them was.
    #[derive(Default)]
    struct Seen(HashMap<IpAddr, (u32, Instant)>);

    impl Seen {
        fn locked_out(&mut self, peer: IpAddr, now: Instant) -> bool {
            match self.0.get(&peer) {
                Some((count, since)) if is_open(*since, now) => *count >= LIMIT,
                Some(_) => {
                    self.0.remove(&peer);
                    false
                }
                None => false,
            }
        }

        fn record(&mut self, peer: IpAddr, now: Instant) {
            if self.0.len() >= MAX_TRACKED {
                self.0.retain(|_, (_, since)| is_open(*since, now));
                if self.0.len() >= MAX_TRACKED {
                    self.0.clear();
                }
            }
            let entry = self.0.entry(peer).or_insert((0, now));
            if !is_open(entry.1, now) {
                *entry = (0, now);
            }
            entry.0 += 1;
        }
    }

    /// Does the window that began at `since` still run?
    fn is_open(since: Instant, now: Instant) -> bool {
        now.duration_since(since) < WINDOW
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn address(n: usize) -> IpAddr {
            IpAddr::from(std::net::Ipv4Addr::from(0x0a00_0000 + n as u32))
        }

        #[test]
        fn an_address_is_closed_after_the_limit_and_others_are_not() {
            let guesser: IpAddr = "203.0.113.77".parse().unwrap();
            let operator: IpAddr = "203.0.113.78".parse().unwrap();
            for _ in 0..(LIMIT - 1) {
                record(guesser);
            }
            assert!(!locked_out(guesser));
            record(guesser);
            assert!(locked_out(guesser));
            assert!(!locked_out(operator));
        }

        #[test]
        fn an_address_is_closed_until_the_end_of_its_window() {
            let (start, mut seen) = (Instant::now(), Seen::default());
            for _ in 0..LIMIT {
                seen.record(address(1), start);
            }
            let last = start + WINDOW - Duration::from_nanos(1);
            assert!(seen.locked_out(address(1), last));
            assert!(!seen.locked_out(address(1), start + WINDOW));
            // Opened, it was forgotten.
            assert!(seen.0.is_empty());
        }

        #[test]
        fn guesses_of_a_past_window_do_not_count() {
            let (start, mut seen) = (Instant::now(), Seen::default());
            for _ in 0..(LIMIT - 1) {
                seen.record(address(1), start);
            }
            seen.record(address(1), start + WINDOW);
            assert!(!seen.locked_out(address(1), start + WINDOW));
            for _ in 0..(LIMIT - 1) {
                seen.record(address(1), start + WINDOW);
            }
            assert!(seen.locked_out(address(1), start + WINDOW));
        }

        #[test]
        fn a_full_table_forgets_the_past_windows_first() {
            let (start, mut seen) = (Instant::now(), Seen::default());
            for n in 0..MAX_TRACKED {
                let at = if n % 2 == 0 { start } else { start + WINDOW };
                seen.record(address(n), at);
                assert_eq!(seen.0.len(), n + 1);
            }
            seen.record(address(MAX_TRACKED), start + WINDOW);
            assert_eq!(seen.0.len(), MAX_TRACKED / 2 + 1);
        }

        #[test]
        fn a_table_full_of_open_windows_begins_again() {
            let (start, mut seen) = (Instant::now(), Seen::default());
            for n in 0..=MAX_TRACKED {
                seen.record(address(n), start);
            }
            assert_eq!(seen.0.len(), 1);
        }
    }
}

pub(super) fn authorize_with(
    headers: &HeaderMap,
    dev_local: bool,
    creds: &Credentials,
) -> DashAuth {
    if dev_local {
        return DashAuth::Allow;
    }
    if creds.is_empty() {
        return DashAuth::Hidden;
    }
    if let Some((got_user, got_pass)) = parse_basic(headers) {
        // Every pair is compared, so the time taken does not say which one
        // matched.
        let mut ok = false;
        for (want_user, want_pass) in &creds.basic {
            ok |= do_secure_compare(want_user, &got_user) & do_secure_compare(want_pass, &got_pass);
        }
        if ok {
            return DashAuth::Allow;
        }
    }
    if let Some(got) = parse_bearer(headers) {
        let mut ok = false;
        for want in &creds.tokens {
            ok |= do_secure_compare(want, &got);
        }
        if ok {
            return DashAuth::Allow;
        }
    }
    DashAuth::NeedAuth
}

pub(super) fn unauthorized(realm: &str) -> Response<ResponseBody> {
    Response::builder()
        .status(StatusCode::UNAUTHORIZED)
        .header("WWW-Authenticate", format!("Basic realm=\"{realm}\""))
        .header("Content-Type", "text/plain; charset=utf-8")
        .body(full(Bytes::from("Unauthorized")))
        .unwrap()
}

pub(super) fn hidden_not_found() -> Response<ResponseBody> {
    Response::builder()
        .status(StatusCode::NOT_FOUND)
        .header("Content-Type", "text/plain; charset=utf-8")
        .body(full(Bytes::from("Not Found")))
        .unwrap()
}

/// Turn a decision into the response for a refused request, or `None` to go on.
pub(super) fn refusal(decision: DashAuth, realm: &str) -> Option<Response<ResponseBody>> {
    match decision {
        DashAuth::Allow => None,
        DashAuth::NeedAuth => Some(unauthorized(realm)),
        DashAuth::Hidden => Some(hidden_not_found()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers_with(value: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(hyper::header::AUTHORIZATION, value.parse().expect("header"));
        h
    }

    fn basic(user: &str, password: &str) -> Credentials {
        Credentials {
            basic: vec![(user.into(), password.into())],
            tokens: vec![],
        }
    }

    fn token(value: &str) -> Credentials {
        Credentials {
            basic: vec![],
            tokens: vec![value.into()],
        }
    }

    #[test]
    fn prod_hidden_without_credentials() {
        let none = Credentials::default();
        assert_eq!(
            authorize_with(&HeaderMap::new(), false, &none),
            DashAuth::Hidden
        );
        assert_eq!(
            authorize_with(&HeaderMap::new(), true, &none),
            DashAuth::Allow
        );
    }

    /// `--dev` binds 0.0.0.0: a LAN peer (or a DNS-rebound page) must not get
    /// the credential-free page.
    #[test]
    fn dev_mode_opens_the_page_only_to_a_local_request() {
        let loopback: std::net::IpAddr = "127.0.0.1".parse().unwrap();
        let lan: std::net::IpAddr = "192.168.1.30".parse().unwrap();
        let mut local = HeaderMap::new();
        local.insert(hyper::header::HOST, "localhost:5011".parse().unwrap());
        let mut rebound = HeaderMap::new();
        rebound.insert(hyper::header::HOST, "rebind.attacker.test".parse().unwrap());

        let dev_local = |headers: &HeaderMap, ip| {
            super::super::dev_routes::may_open_dev_pages(ip, headers)
                && super::super::dev_routes::is_local_dev_host_header(headers)
        };
        assert!(dev_local(&local, loopback));
        assert!(!dev_local(&local, lan));
        assert!(!dev_local(&rebound, loopback));
        // A visitor relayed by a proxy on this machine, `Host` rewritten.
        let mut relayed = local.clone();
        relayed.insert("x-forwarded-for", "203.0.113.9".parse().unwrap());
        assert!(!dev_local(&relayed, loopback));

        // Not local and nothing configured: hidden, as in production.
        assert_eq!(
            authorize_with(&local, dev_local(&local, lan), &Credentials::default()),
            DashAuth::Hidden
        );
    }

    #[test]
    fn prod_basic_auth() {
        let creds = basic("ops", "s3cret");
        let ok = base64::engine::general_purpose::STANDARD.encode("ops:s3cret");
        let bad = base64::engine::general_purpose::STANDARD.encode("ops:wrong");
        assert_eq!(
            authorize_with(&headers_with(&format!("Basic {ok}")), false, &creds),
            DashAuth::Allow
        );
        assert_eq!(
            authorize_with(&headers_with(&format!("Basic {bad}")), false, &creds),
            DashAuth::NeedAuth
        );
        assert_eq!(
            authorize_with(&HeaderMap::new(), false, &creds),
            DashAuth::NeedAuth
        );
    }

    #[test]
    fn prod_bearer_token() {
        let creds = token("tok-xyz");
        assert_eq!(
            authorize_with(&headers_with("Bearer tok-xyz"), false, &creds),
            DashAuth::Allow
        );
        assert_eq!(
            authorize_with(&headers_with("Bearer nope"), false, &creds),
            DashAuth::NeedAuth
        );
    }

    /// A page-specific pair and the shared admin pair both open the page.
    #[test]
    fn any_configured_pair_opens_the_page() {
        let creds = Credentials {
            basic: vec![
                ("jobs".into(), "one".into()),
                ("admin".into(), "two".into()),
            ],
            tokens: vec![],
        };
        for pair in ["jobs:one", "admin:two"] {
            let encoded = base64::engine::general_purpose::STANDARD.encode(pair);
            assert_eq!(
                authorize_with(&headers_with(&format!("Basic {encoded}")), false, &creds),
                DashAuth::Allow,
                "{pair}"
            );
        }
        let crossed = base64::engine::general_purpose::STANDARD.encode("jobs:two");
        assert_eq!(
            authorize_with(&headers_with(&format!("Basic {crossed}")), false, &creds),
            DashAuth::NeedAuth
        );
    }

    /// The variables of a page are its own: tests share the environment.
    fn with_token<T>(page: &str, body: impl FnOnce() -> T) -> T {
        let name = format!("SOLI_{page}_TOKEN");
        unsafe { std::env::set_var(&name, "page-token") };
        let made = body();
        unsafe { std::env::remove_var(&name) };
        made
    }

    const LAN: [u8; 4] = [192, 168, 1, 30];
    const LOOPBACK: [u8; 4] = [127, 0, 0, 1];

    fn asked(dev_mode: bool, peer: [u8; 4], host: &str, token: &str, page: &str) -> DashAuth {
        let mut headers = HeaderMap::new();
        for (name, value) in [
            (hyper::header::HOST, host),
            (hyper::header::AUTHORIZATION, token),
        ] {
            if let (false, Ok(value)) = (value.is_empty(), value.parse()) {
                headers.insert(name, value);
            }
        }
        authorize(&headers, dev_mode, peer.into(), page)
    }

    #[test]
    fn only_dev_from_this_machine_under_a_local_name_needs_no_credentials() {
        let page = "AUTHTESTNONE";
        let asks = |dev, peer, host| asked(dev, peer, host, "", page);
        assert_eq!(asks(true, LOOPBACK, "localhost:5011"), DashAuth::Allow);
        assert_eq!(asks(true, LAN, "localhost:5011"), DashAuth::Hidden);
        assert_eq!(asks(true, LOOPBACK, "rebind.test"), DashAuth::Hidden);
        assert_eq!(asks(true, LAN, "rebind.test"), DashAuth::Hidden);
        assert_eq!(asks(false, LOOPBACK, "localhost:5011"), DashAuth::Hidden);
        assert_eq!(asks(false, LAN, "rebind.test"), DashAuth::Hidden);
    }

    #[test]
    fn a_page_is_configured_by_its_own_variables() {
        assert!(!is_on("AUTHTESTNONE", false));
        assert!(is_on("AUTHTESTNONE", true));
        assert!(with_token("AUTHTESTSET", || is_on("AUTHTESTSET", false)));
        assert!(Credentials::default().is_empty());
        assert!(!token("t").is_empty());
        assert!(!basic("u", "p").is_empty());
    }

    /// Credentials set to read the errors also opened an upload endpoint and
    /// the public install links.
    #[test]
    fn the_shared_credentials_open_the_mobile_page_but_do_not_turn_it_on() {
        let creds = |page: &str, dev_mode: bool, set: &[&str]| {
            configured_from(page, dev_mode, |name| {
                set.contains(&name).then(|| name.to_lowercase())
            })
        };
        let shared = ["SOLI_ADMIN_USER", "SOLI_ADMIN_PASSWORD", "SOLI_ADMIN_TOKEN"];
        assert!(creds("MOBILE", false, &shared).is_empty());
        // `--dev` and every other page: as before.
        assert_eq!(creds("MOBILE", true, &shared).tokens.len(), 1);
        assert_eq!(creds("ERRORS", false, &shared).tokens.len(), 1);
        // Half a Basic pair is no credential.
        let half = ["SOLI_MOBILE_USER", "SOLI_ADMIN_TOKEN"];
        assert!(creds("MOBILE", false, &half).is_empty());

        for own in [
            &["SOLI_MOBILE_TOKEN"][..],
            &["SOLI_MOBILE_USER", "SOLI_MOBILE_PASSWORD"],
        ] {
            let on = creds("MOBILE", false, &[own, &shared[..]].concat());
            assert!(on.tokens.contains(&"soli_admin_token".to_string()));
            assert_eq!(on.basic.len() + on.tokens.len(), 3);
        }
    }

    #[test]
    fn wrong_credentials_close_the_page_to_their_address() {
        let page = "AUTHTESTLOCK";
        // Nobody else in the tests has this address.
        let peer = [203, 0, 113, 90];
        let good = "Bearer page-token";
        with_token(page, || {
            for _ in 0..30 {
                // No credentials at all, or the right ones, is not a guess.
                assert_eq!(asked(false, peer, "", "", page), DashAuth::NeedAuth);
                assert_eq!(asked(false, peer, "", good, page), DashAuth::Allow);
            }
            for _ in 0..20 {
                assert_eq!(
                    asked(false, peer, "", "Bearer no", page),
                    DashAuth::NeedAuth
                );
            }
            assert_eq!(asked(false, peer, "", good, page), DashAuth::NeedAuth);
            // Another address still gets in.
            assert_eq!(asked(false, LAN, "", good, page), DashAuth::Allow);
        });
        // A page nothing opens does not say that it exists.
        assert_eq!(
            asked(false, peer, "", good, "AUTHTESTNONE"),
            DashAuth::Hidden
        );
    }

    /// Behind a trusted proxy the address is the visitor's: one of them
    /// guessing closed the pages to everyone the proxy serves.
    #[test]
    fn behind_a_trusted_proxy_only_the_guesser_is_closed_out() {
        use crate::interpreter::builtins::trust_proxy::TRUST_PROXY_ENABLED;
        let page = "AUTHTESTPROXY";
        let from = |client: &str, token: &str| {
            let mut headers = headers_with(token);
            if let Ok(client) = client.parse() {
                headers.insert("x-forwarded-for", client);
            }
            authorize(&headers, false, [10, 9, 8, 7].into(), page)
        };
        let tenant = crate::serve::tenant::register(std::env::temp_dir());
        crate::serve::tenant::scoped(tenant, || {
            TRUST_PROXY_ENABLED.write(|on| *on = true);
            with_token(page, || {
                for _ in 0..20 {
                    assert_eq!(from("203.0.113.95", "Bearer no"), DashAuth::NeedAuth);
                }
                let good = "Bearer page-token";
                assert_eq!(from("203.0.113.95", good), DashAuth::NeedAuth);
                assert_eq!(from("203.0.113.96", good), DashAuth::Allow);
            });
        });
    }

    #[test]
    fn this_machine_is_never_locked_out_in_dev() {
        let page = "AUTHTESTDEV";
        let peer = [127, 0, 0, 90];
        with_token(page, || {
            for _ in 0..30 {
                assert_eq!(
                    asked(false, peer, "", "Bearer no", page),
                    DashAuth::NeedAuth
                );
            }
        });
        assert_eq!(asked(true, peer, "localhost", "", page), DashAuth::Allow);
    }

    #[test]
    fn a_guess_at_a_page_nothing_opens_is_not_counted() {
        let page = "AUTHTESTUNSET";
        let peer = [203, 0, 113, 91];
        for _ in 0..30 {
            assert_eq!(asked(false, peer, "", "Bearer no", page), DashAuth::Hidden);
        }
        with_token(page, || {
            assert_eq!(
                asked(false, peer, "", "Bearer page-token", page),
                DashAuth::Allow
            );
        });
    }

    #[test]
    fn a_refusal_says_what_to_send_or_that_there_is_nothing() -> Result<(), &'static str> {
        assert!(refusal(DashAuth::Allow, "Jobs").is_none());

        let asks = refusal(DashAuth::NeedAuth, "Jobs").ok_or("the request went on")?;
        assert_eq!(asks.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(asks.headers()["WWW-Authenticate"], "Basic realm=\"Jobs\"");

        let hidden = refusal(DashAuth::Hidden, "Jobs").ok_or("the request went on")?;
        assert_eq!(hidden.status(), StatusCode::NOT_FOUND);
        assert!(hidden.headers().get("WWW-Authenticate").is_none());
        Ok(())
    }

    #[test]
    fn configured_reads_page_and_admin_variables() {
        // Unique names: tests run in parallel and share the environment.
        unsafe {
            std::env::set_var("SOLI_AUTHTESTPAGE_TOKEN", "page-token");
            std::env::set_var("SOLI_AUTHTESTPAGE_USER", "u");
        }
        let creds = configured("AUTHTESTPAGE", false);
        assert!(creds.tokens.contains(&"page-token".to_string()));
        // A user without a password is not a pair.
        assert!(!creds.basic.iter().any(|(u, _)| u == "u"));
        unsafe {
            std::env::remove_var("SOLI_AUTHTESTPAGE_TOKEN");
            std::env::remove_var("SOLI_AUTHTESTPAGE_USER");
        }
    }
}

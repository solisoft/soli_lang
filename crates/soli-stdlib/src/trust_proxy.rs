//! Trust-proxy gate for `X-Forwarded-*` headers.
//!
//! Without this gate, any client that can reach the server directly (i.e. when
//! the app is *not* behind a proxy that strips inbound `X-Forwarded-*`
//! headers) can spoof the values used for the session-cookie `Secure` flag
//! and the host portion of `*_url` helpers — opening attacks like cookie
//! downgrade and URL phishing. We default to **off**: apps must explicitly
//! call `enable_trust_proxy()` after confirming their deployment terminates
//! and rewrites these headers at a trusted proxy hop.

use soli_core::interpreter::environment::Environment;
use soli_core::interpreter::value::{NativeFunction, Value};
use soli_ctx::tenant::TenantValue;

/// Whether this application honours `X-Forwarded-*` at all.
///
/// Per application, like the `TRUSTED_PROXIES` list it gates — and it has to
/// be, because the gate is the *lenient* half: with the list empty,
/// `is_trust_proxy_enabled` answers whatever this flag says. A process-wide
/// flag flipped by one application's `trust_proxy(true)` would have made a
/// co-hosted application, reached directly by clients, trust attacker-supplied
/// `X-Forwarded-For` / `-Proto` / `-Host` on every request.
///
/// Seeded from `SOLI_TRUST_PROXY` on first use, so a deployment can flip the
/// startup default without editing app code; `enable_trust_proxy()` /
/// `disable_trust_proxy()` override it at runtime.
pub static TRUST_PROXY_ENABLED: TenantValue<bool> = TenantValue::read_mostly(trust_proxy_from_env);

fn trust_proxy_from_env() -> bool {
    parse_trust_proxy_env(soli_platform::env::var("SOLI_TRUST_PROXY").ok().as_deref())
}

soli_ctx::request_local! {
    /// Peer address of the request this worker thread is handling, set by the
    /// serve layer before dispatch. Only consulted when `SOLI_TRUSTED_PROXIES`
    /// is configured.
    #[allow(clippy::missing_const_for_thread_local)]
    static CURRENT_PEER_IP: std::cell::RefCell<Option<std::net::IpAddr>> =
        const { std::cell::RefCell::new(None) };
}

/// Record the TCP peer of the current request (called by the server; `None`
/// clears it between requests).
pub fn set_current_peer_ip(ip: Option<std::net::IpAddr>) {
    CURRENT_PEER_IP.with(|c| *c.borrow_mut() = ip);
}

/// Run `f` with `peer` as this thread's current peer, then put back whatever
/// was there. For the checks on the async side (the CSRF Origin gate, the
/// WebSocket and live-reload origin checks): no worker has recorded a peer on
/// a tokio thread, and a missing peer reads as "not an HTTP request", which
/// trusted `X-Forwarded-*` from any client despite `SOLI_TRUSTED_PROXIES`.
/// Scoped rather than set per connection because a task may resume on
/// another thread after every `.await`.
pub fn with_peer_ip<R>(peer: std::net::IpAddr, f: impl FnOnce() -> R) -> R {
    let previous = CURRENT_PEER_IP.with(|c| c.replace(Some(peer)));
    let out = f();
    CURRENT_PEER_IP.with(|c| *c.borrow_mut() = previous);
    out
}

/// Parsed `SOLI_TRUSTED_PROXIES` entries: an IP or a CIDR block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TrustedProxyEntry {
    network: std::net::IpAddr,
    prefix_len: u8,
}

impl TrustedProxyEntry {
    /// An entry no peer matches (the limited-broadcast address, which no
    /// connection comes from): what a list that failed to parse becomes.
    fn nobody() -> Self {
        TrustedProxyEntry {
            network: std::net::IpAddr::V4(std::net::Ipv4Addr::BROADCAST),
            prefix_len: 32,
        }
    }

    fn contains(&self, addr: std::net::IpAddr) -> bool {
        match (self.network, addr) {
            (std::net::IpAddr::V4(net), std::net::IpAddr::V4(ip)) => {
                prefix_matches(&net.octets(), &ip.octets(), self.prefix_len)
            }
            (std::net::IpAddr::V6(net), std::net::IpAddr::V6(ip)) => {
                prefix_matches(&net.octets(), &ip.octets(), self.prefix_len)
            }
            // An IPv4-mapped peer (::ffff:a.b.c.d) must still match an IPv4
            // rule, or a dual-stack listener silently trusts nobody.
            (std::net::IpAddr::V4(_), std::net::IpAddr::V6(ip)) => match ip.to_ipv4_mapped() {
                Some(v4) => self.contains(std::net::IpAddr::V4(v4)),
                None => false,
            },
            (std::net::IpAddr::V6(_), std::net::IpAddr::V4(_)) => false,
        }
    }
}

/// Compare the first `prefix_len` bits of two addresses.
fn prefix_matches(network: &[u8], addr: &[u8], prefix_len: u8) -> bool {
    let full_bytes = (prefix_len / 8) as usize;
    let remaining_bits = prefix_len % 8;
    if network[..full_bytes] != addr[..full_bytes] {
        return false;
    }
    if remaining_bits == 0 {
        return true;
    }
    let mask = 0xffu8 << (8 - remaining_bits);
    network[full_bytes] & mask == addr[full_bytes] & mask
}

/// Parse one `SOLI_TRUSTED_PROXIES` entry: `10.0.0.0/8`, `192.168.1.7`, `::1`.
fn parse_trusted_proxy_entry(raw: &str) -> Option<TrustedProxyEntry> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let (addr_part, prefix_part) = match raw.split_once('/') {
        Some((a, p)) => (a, Some(p)),
        None => (raw, None),
    };
    let network: std::net::IpAddr = addr_part.parse().ok()?;
    let max_prefix = if network.is_ipv4() { 32 } else { 128 };
    let prefix_len = match prefix_part {
        Some(p) => {
            let n: u8 = p.trim().parse().ok()?;
            if n > max_prefix {
                return None;
            }
            n
        }
        None => max_prefix,
    };
    Some(TrustedProxyEntry {
        network,
        prefix_len,
    })
}

/// The hops whose `X-Forwarded-*` headers this application trusts.
///
/// Per application, not per process: `SOLI_TRUSTED_PROXIES` is one app's
/// deployment topology. A co-hosted app sitting behind a different proxy — or
/// behind none — must not inherit the list, or it would honour forwarded
/// headers from a client that reached it directly.
static TRUSTED_PROXIES: TenantValue<Vec<TrustedProxyEntry>> =
    TenantValue::read_mostly(read_trusted_proxies);

fn read_trusted_proxies() -> Vec<TrustedProxyEntry> {
    soli_platform::env::var("SOLI_TRUSTED_PROXIES")
        .ok()
        .map(|raw| parse_trusted_proxies(&raw))
        .unwrap_or_default()
}

/// The addresses and CIDR blocks of a comma-separated list, and what in it is
/// neither.
fn parse_entries(raw: &str) -> (Vec<TrustedProxyEntry>, Vec<String>) {
    let mut entries = Vec::new();
    let mut invalid = Vec::new();
    for part in raw.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        match parse_trusted_proxy_entry(part) {
            Some(entry) => entries.push(entry),
            None => invalid.push(part.to_string()),
        }
    }
    (entries, invalid)
}

/// The entries of a `SOLI_TRUSTED_PROXIES` value.
fn parse_trusted_proxies(raw: &str) -> Vec<TrustedProxyEntry> {
    let (entries, invalid) = parse_entries(raw);
    // An empty list means "trust every peer". A list that was set
    // but did not parse must not end up there: an entry that is a
    // hostname or a typo would silently let any direct client write
    // `X-Forwarded-*`. It trusts nobody instead, and says so.
    if !invalid.is_empty() {
        eprintln!(
            "[soli] SOLI_TRUSTED_PROXIES: not an address or a CIDR block: {} — \
             no proxy is trusted until this is fixed",
            invalid.join(", ")
        );
        return vec![TrustedProxyEntry::nobody()];
    }
    entries
}

/// The machines, besides its own, that a `--dev` server opens its `/__soli/*`
/// pages to. Per application, like the proxies above.
static DEV_CLIENTS: TenantValue<Vec<TrustedProxyEntry>> =
    TenantValue::read_mostly(read_dev_clients);

fn read_dev_clients() -> Vec<TrustedProxyEntry> {
    let raw = soli_platform::env::var("SOLI_DEV_TRUSTED_CLIENTS").unwrap_or_default();
    parse_dev_clients(&raw).unwrap_or_else(|refused| {
        eprintln!(
            "[soli] SOLI_DEV_TRUSTED_CLIENTS: not the address or the CIDR block of a \
             machine you trust: {} — the dev pages stay closed to other machines until \
             this is fixed",
            refused.join(", ")
        );
        Vec::new()
    })
}

/// The entries of a `SOLI_DEV_TRUSTED_CLIENTS` value, or those that refuse the
/// whole list: a typo must not widen it, and a `/0` block is everyone.
fn parse_dev_clients(raw: &str) -> Result<Vec<TrustedProxyEntry>, Vec<String>> {
    let (entries, mut refused) = parse_entries(raw);
    refused.extend(
        entries
            .iter()
            .filter(|entry| entry.prefix_len == 0)
            .map(|entry| format!("{}/0", entry.network)),
    );
    if refused.is_empty() {
        Ok(entries)
    } else {
        Err(refused)
    }
}

/// Is this address in `SOLI_DEV_TRUSTED_CLIENTS`? Nobody is while it is unset.
/// The caller checks that the server runs under `--dev`.
pub fn is_dev_client(addr: std::net::IpAddr) -> bool {
    DEV_CLIENTS.read(|clients| clients.iter().any(|entry| entry.contains(addr)))
}

/// Whether `SOLI_DEV_TRUSTED_CLIENTS` opens the dev pages to anyone. Asked at
/// boot, so that a list with a mistake is reported there.
pub fn has_dev_clients() -> bool {
    DEV_CLIENTS.read(|clients| !clients.is_empty())
}

/// Whether the server should honor `X-Forwarded-Proto` / `X-Forwarded-Host`
/// from incoming requests.
pub fn is_trust_proxy_enabled() -> bool {
    // Seeded here, not only from `register_trust_proxy_builtins`.
    //
    // The CSRF and WebSocket origin checks run in the HTTP server path, which
    // may ask this question before any interpreter `Environment` has been
    // constructed in that thread — so seeding only at builtin-registration
    // time made `SOLI_TRUST_PROXY=1` silently ineffective for exactly the two
    // checks it exists to configure. Behind a reverse proxy that meant every
    // form post was rejected with "Origin <public host> does not match request
    // authority <backend>", with no way to fix it from the environment.
    //
    // The flag seeds itself from the environment on first use, and
    // `enable_trust_proxy()` / `disable_trust_proxy()` override at runtime.
    if !TRUST_PROXY_ENABLED.read(|on| *on) {
        return false;
    }

    // `SOLI_TRUSTED_PROXIES` narrows the gate to named hops. Trusting
    // `X-Forwarded-*` is only sound when the request actually arrived from the
    // proxy that rewrites them; with the list set, a client that reaches the
    // app directly is not trusted even though the flag is on. Unset (the
    // default) keeps the previous all-or-nothing behaviour.
    TRUSTED_PROXIES.read(|trusted| {
        if trusted.is_empty() {
            return true;
        }
        soli_ctx::render_reads::note_request();
        soli_ctx::render_reads::note_outside();
        CURRENT_PEER_IP.with(|c| match *c.borrow() {
            // No peer recorded: not an HTTP request path (a job, a script, a
            // test), where there are no inbound forwarded headers to distrust.
            None => true,
            Some(peer) => trusted.iter().any(|entry| entry.contains(peer)),
        })
    })
}

/// Parse a `SOLI_TRUST_PROXY` value. Truthy values (`1`, `true`, `yes`,
/// case-insensitive) flip the gate on. Anything else (including missing or
/// empty) leaves it off. Factored out so tests can exercise the parser
/// without racing on `std::env::var`.
fn parse_trust_proxy_env(raw: Option<&str>) -> bool {
    match raw {
        Some(s) => matches!(s.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"),
        None => false,
    }
}

pub fn register_trust_proxy_builtins(env: &mut Environment) {
    env.define(
        "enable_trust_proxy".to_string(),
        Value::NativeFunction(NativeFunction::new(
            "enable_trust_proxy",
            Some(0),
            |_args| {
                TRUST_PROXY_ENABLED.write(|on| *on = true);
                Ok(Value::Bool(true))
            },
        )),
    );

    env.define(
        "disable_trust_proxy".to_string(),
        Value::NativeFunction(NativeFunction::new(
            "disable_trust_proxy",
            Some(0),
            |_args| {
                TRUST_PROXY_ENABLED.write(|on| *on = false);
                Ok(Value::Bool(true))
            },
        )),
    );

    env.define(
        "trust_proxy_enabled".to_string(),
        Value::NativeFunction(NativeFunction::new(
            "trust_proxy_enabled",
            Some(0),
            |_args| Ok(Value::Bool(is_trust_proxy_enabled())),
        )),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Bundled into one `#[test]` because the flag is process-global —
    /// running the cases as separate tests would race them under cargo's
    /// default parallel runner and produce nondeterministic results.
    #[test]
    fn trust_proxy_toggle_round_trip() {
        // Default state is off, regardless of test ordering: explicitly
        // disable first so we don't depend on which test ran before us.
        TRUST_PROXY_ENABLED.write(|on| *on = false);
        assert!(!is_trust_proxy_enabled());

        TRUST_PROXY_ENABLED.write(|on| *on = true);
        assert!(is_trust_proxy_enabled());

        TRUST_PROXY_ENABLED.write(|on| *on = false);
        assert!(!is_trust_proxy_enabled());
    }

    #[test]
    fn env_parser_recognizes_truthy_and_rejects_other() {
        for truthy in ["1", "true", "True", "TRUE", "yes", "YES", " yes ", "True\n"] {
            assert!(
                parse_trust_proxy_env(Some(truthy)),
                "expected truthy for {:?}",
                truthy
            );
        }
        for falsy in ["", " ", "0", "false", "no", "off", "maybe", "1; rm -rf /"] {
            assert!(
                !parse_trust_proxy_env(Some(falsy)),
                "expected falsy for {:?}",
                falsy
            );
        }
        assert!(!parse_trust_proxy_env(None));
    }
}

#[cfg(test)]
mod trusted_proxy_tests {
    use super::*;
    use std::net::IpAddr;

    fn entry(raw: &str) -> TrustedProxyEntry {
        parse_trusted_proxy_entry(raw).unwrap_or_else(|| panic!("{raw} should parse"))
    }

    #[test]
    fn cidr_membership_is_bitwise_not_textual() {
        let net = entry("10.0.0.0/8");
        assert!(net.contains("10.1.2.3".parse::<IpAddr>().unwrap()));
        assert!(net.contains("10.255.255.255".parse::<IpAddr>().unwrap()));
        assert!(!net.contains("11.0.0.1".parse::<IpAddr>().unwrap()));
        // A prefix that does not land on a byte boundary must still be exact.
        let net = entry("192.168.4.0/22");
        assert!(net.contains("192.168.7.9".parse::<IpAddr>().unwrap()));
        assert!(!net.contains("192.168.8.1".parse::<IpAddr>().unwrap()));
    }

    #[test]
    fn a_bare_address_matches_only_itself() {
        let net = entry("203.0.113.7");
        assert!(net.contains("203.0.113.7".parse::<IpAddr>().unwrap()));
        assert!(!net.contains("203.0.113.8".parse::<IpAddr>().unwrap()));
    }

    #[test]
    fn ipv4_mapped_peers_match_ipv4_rules() {
        // A dual-stack listener reports 127.0.0.1 as ::ffff:127.0.0.1; without
        // this, a loopback proxy rule would silently match nothing.
        let net = entry("127.0.0.0/8");
        assert!(net.contains("::ffff:127.0.0.1".parse::<IpAddr>().unwrap()));
    }

    #[test]
    fn ipv6_rules_do_not_match_ipv4_peers() {
        let net = entry("fd00::/8");
        assert!(net.contains("fd12::1".parse::<IpAddr>().unwrap()));
        assert!(!net.contains("10.0.0.1".parse::<IpAddr>().unwrap()));
    }

    #[test]
    fn malformed_entries_are_dropped_not_treated_as_wildcards() {
        assert!(parse_trusted_proxy_entry("").is_none());
        assert!(parse_trusted_proxy_entry("not-an-ip").is_none());
        assert!(parse_trusted_proxy_entry("10.0.0.0/33").is_none());
        assert!(parse_trusted_proxy_entry("::1/129").is_none());
    }

    #[test]
    fn a_list_that_does_not_parse_trusts_nobody() {
        let peers: [std::net::IpAddr; 3] = [
            "127.0.0.1".parse().unwrap(),
            "10.0.0.7".parse().unwrap(),
            "::1".parse().unwrap(),
        ];
        // One bad entry among good ones: the whole list is distrusted, so a
        // typo cannot widen it — and it is never empty, which would mean
        // "trust every peer".
        for raw in ["proxy.internal", "10.0.0.0/8, lb.example", "10.0.0.0/33"] {
            let entries = parse_trusted_proxies(raw);
            assert!(!entries.is_empty(), "{raw}");
            for peer in peers {
                assert!(!entries.iter().any(|e| e.contains(peer)), "{raw}: {peer}");
            }
        }
        let entries = parse_trusted_proxies("10.0.0.0/8, ::1");
        assert!(entries.iter().any(|e| e.contains(peers[1])));
        assert!(entries.iter().any(|e| e.contains(peers[2])));
        assert!(!entries.iter().any(|e| e.contains(peers[0])));
    }

    #[test]
    fn a_dev_client_list_never_opens_wider_than_it_reads() {
        let listed = |raw: &str, ip: &str| {
            parse_dev_clients(raw)
                .unwrap_or_default()
                .iter()
                .any(|entry| entry.contains(ip.parse().unwrap()))
        };
        let raw = "192.168.1.50, 100.64.0.0/10, fd00::/8";
        for ip in [
            "192.168.1.50",
            "100.101.102.103",
            "fd12::1",
            "::ffff:192.168.1.50",
        ] {
            assert!(listed(raw, ip), "{ip}");
        }
        for ip in ["192.168.1.51", "100.128.0.1", "203.0.113.9", "2001:db8::1"] {
            assert!(!listed(raw, ip), "{ip}");
        }
        // Unlike an empty list of proxies, an empty one trusts nobody.
        for raw in ["", " , "] {
            assert_eq!(parse_dev_clients(raw), Ok(Vec::new()), "{raw:?}");
        }
        for (raw, refused) in [
            ("192.168.1.50, my-laptop", "my-laptop"),
            ("192.168.1.50, 10.0.0.0/33", "10.0.0.0/33"),
            ("192.168.1.50, 0.0.0.0/0", "0.0.0.0/0"),
            ("::/0", "::/0"),
        ] {
            assert_eq!(
                parse_dev_clients(raw),
                Err(vec![refused.to_string()]),
                "{raw}"
            );
        }
    }

    #[test]
    fn with_peer_ip_scopes_the_peer_and_restores_the_previous_one() {
        let current = || CURRENT_PEER_IP.with(|c| *c.borrow());
        let outer: std::net::IpAddr = "10.0.0.1".parse().unwrap();
        let inner: std::net::IpAddr = "203.0.113.9".parse().unwrap();
        set_current_peer_ip(Some(outer));
        let seen = with_peer_ip(inner, current);
        assert_eq!(seen, Some(inner));
        assert_eq!(current(), Some(outer));
        set_current_peer_ip(None);
        with_peer_ip(inner, || ());
        assert_eq!(current(), None);
    }
}

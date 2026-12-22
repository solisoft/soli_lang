//! POP3 email-reading builtin: the `Pop3` client class.
//!
//! Provides a small synchronous POP3(S) client so Soli code can read mail:
//!
//! ```soli
//! mail = Pop3.new("pop.gmail.com", "me@gmail.com", "app-password")
//! for msg in mail.fetch_all()
//!   print(msg["subject"])
//! end
//! mail.quit()
//! ```
//!
//! TLS is done synchronously with `rustls` over a `std::net::TcpStream` (ring
//! provider, matching the rest of the build). Fetched messages are parsed into
//! structured hashes with the `mail-parser` crate.
//!
//! The live connection is kept in a process-global registry keyed by an
//! integer id stored in the instance's `_id` field — the same pattern used by
//! the `Solidb` builtin class (see `solidb.rs`).

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::LazyLock;
use std::sync::{Arc, Mutex, OnceLock};

use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};

use crate::interpreter::builtins::mail_parse;
use crate::interpreter::builtins::mail_wire::{env_limit, Allowance, Wire};
use crate::interpreter::environment::Environment;
use crate::interpreter::value::{hash_from_pairs, Class, HashKey, Instance, NativeFunction, Value};

/// Default cap on messages downloaded by `.fetch_all()`; override with
/// `SOLI_POP3_MAX_MESSAGES`.
const DEFAULT_MAX_MESSAGES: i64 = 200;

/// What one reply may add up to: `SOLI_POP3_MAX_RESPONSE_BYTES`, default
/// 32 MiB. A dot-terminated response has no declared length: the server stops
/// when it feels like it.
fn reply() -> Allowance {
    Allowance {
        protocol: "POP3",
        env: "SOLI_POP3_MAX_RESPONSE_BYTES",
        limit: env_limit("SOLI_POP3_MAX_RESPONSE_BYTES", 32 * 1024 * 1024),
        byte_cost: 1,
        line_cost: 0,
    }
}

/// [`reply`] for `LIST`, where each line becomes a hash.
fn listing() -> Allowance {
    Allowance {
        line_cost: 64,
        ..reply()
    }
}

/// A live, authenticated POP3 connection.
struct Pop3Conn {
    wire: Wire,
}

/// Process-global registry of open connections, keyed by instance id.
///
/// Each connection has a lock of its own. They used to share the registry's:
/// every call held it across blocking socket reads, so one slow or hostile
/// server stalled every other worker's mail call for as long as it liked.
static POP3_CONNS: LazyLock<Mutex<HashMap<usize, Slot>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

struct Slot {
    conn: std::sync::Arc<Mutex<Pop3Conn>>,
    used: std::time::Instant,
}

/// A connection nobody used for this long is closed: a request that raised
/// between opening one and closing it left the socket and its entry behind
/// for the life of the process.
const IDLE_LIMIT: std::time::Duration = std::time::Duration::from_secs(900);
/// Open connections at once, past the idle sweep.
const MAX_OPEN: usize = 256;

/// Put a new connection in the registry, after dropping the idle ones.
fn register_conn(conn: Pop3Conn) -> Result<usize, String> {
    let mut conns = POP3_CONNS.lock().map_err(|e| e.to_string())?;
    conns.retain(|_, slot| slot.used.elapsed() < IDLE_LIMIT);
    if conns.len() >= MAX_OPEN {
        return Err(format!(
            "too many open POP3 connections ({MAX_OPEN}): close them when done"
        ));
    }
    let id = POP3_NEXT_ID.fetch_add(1, Ordering::SeqCst);
    conns.insert(
        id,
        Slot {
            conn: std::sync::Arc::new(Mutex::new(conn)),
            used: std::time::Instant::now(),
        },
    );
    Ok(id)
}
static POP3_NEXT_ID: AtomicUsize = AtomicUsize::new(1);

// ---------------------------------------------------------------------------
// TLS
// ---------------------------------------------------------------------------

/// Build (once) a rustls client config trusting the Mozilla root set.
fn tls_config() -> Result<Arc<ClientConfig>, String> {
    static CONFIG: OnceLock<Arc<ClientConfig>> = OnceLock::new();
    if let Some(cfg) = CONFIG.get() {
        return Ok(cfg.clone());
    }
    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let config =
        ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .map_err(|e| format!("Mail TLS init failed: {e}"))?
            .with_root_certificates(roots)
            .with_no_client_auth();
    let arc = Arc::new(config);
    let _ = CONFIG.set(arc.clone());
    Ok(arc)
}

/// Open a TCP (optionally TLS-wrapped) connection to a mail server, `greeting`
/// being what its first words may add up to. Shared by the `Pop3` and `Imap`
/// clients.
pub(crate) fn connect(
    host: &str,
    port: u16,
    use_tls: bool,
    greeting: Allowance,
) -> Result<Wire, String> {
    // Held to the rules of `HTTP.*`: a host taken from a form ("connect your
    // mailbox") must not make this server dial its own network — the error
    // text alone told an open port from a closed one, and a banner came back.
    let addrs =
        crate::interpreter::builtins::http_class::guarded_socket_addrs(host, port, "mail server")?;
    Wire::dial(&addrs, greeting, |tcp| {
        if !use_tls {
            return Ok(Box::new(tcp));
        }
        let config = tls_config()?;
        let server_name = ServerName::try_from(host.to_string())
            .map_err(|_| format!("invalid TLS server name: {host}"))?;
        let conn = ClientConnection::new(config, server_name)
            .map_err(|e| format!("TLS handshake setup failed: {e}"))?;
        Ok(Box::new(StreamOwned::new(conn, tcp)))
    })
    .map_err(|e| format!("Connect to {host}:{port} failed: {e}"))
}

// ---------------------------------------------------------------------------
// POP3 protocol primitives
// ---------------------------------------------------------------------------

impl Pop3Conn {
    /// Read a single status line, returning the text after `+OK`, or an error
    /// for `-ERR` / unexpected responses.
    fn read_status_line(&mut self) -> Result<String, String> {
        let line = self.wire.read_line()?;
        let line = String::from_utf8_lossy(&line);
        if let Some(rest) = line.strip_prefix("+OK") {
            Ok(rest.trim_start().to_string())
        } else if let Some(rest) = line.strip_prefix("-ERR") {
            Err(format!("POP3 server error:{}", rest))
        } else {
            Err(self
                .wire
                .fail(format!("Unexpected POP3 response: {}", excerpt(&line))))
        }
    }

    /// Read a dot-terminated multiline response (the body following a `+OK`),
    /// performing dot-unstuffing and preserving CRLF line endings for the
    /// parser. The bytes as sent: an `8bit` mail is in the charset of its
    /// sender, which only its own headers name.
    fn read_multiline(&mut self) -> Result<Vec<u8>, String> {
        let mut out = Vec::new();
        loop {
            let line = self.wire.read_line()?;
            if line == b"." {
                return Ok(out);
            }
            // Dot-unstuffing: a line that began with '.' was doubled by the server.
            out.extend_from_slice(line.strip_prefix(b".").unwrap_or(&line));
            out.extend_from_slice(b"\r\n");
        }
    }

    /// Send a command and read its single-line `+OK` status (text after `+OK`).
    fn command(&mut self, cmd: &str) -> Result<String, String> {
        self.wire.send(cmd, reply())?;
        self.read_status_line()
    }

    /// Send a command, consume the `+OK` line, then read the dot-terminated
    /// body, both within `allowance`.
    fn command_multiline(&mut self, cmd: &str, allowance: Allowance) -> Result<Vec<u8>, String> {
        self.wire.send(cmd, allowance)?;
        self.read_status_line()?;
        self.read_multiline()
    }
}

/// The start of a server's line, for an error message.
fn excerpt(line: &str) -> String {
    line.chars().take(200).collect()
}

// ---------------------------------------------------------------------------
// Registry helpers
// ---------------------------------------------------------------------------

/// Extract the connection id from the instance passed as `args[0]`.
fn instance_id(args: &[Value], method: &str) -> Result<usize, String> {
    let inst = match args.first() {
        Some(Value::Instance(inst)) => inst,
        _ => return Err(format!("Pop3.{method}() must be called on a Pop3 instance")),
    };
    match inst.borrow().get("_id") {
        Some(Value::Int(id)) => Ok(id as usize),
        _ => Err("Pop3 instance has no open connection (already closed?)".to_string()),
    }
}

/// Run `f` against the live connection for `id`.
const CLOSED: &str = "Pop3 connection is closed (by .quit(), or by the error that broke it)";

fn with_conn<R>(
    id: usize,
    f: impl FnOnce(&mut Pop3Conn) -> Result<R, String>,
) -> Result<R, String> {
    // The registry's lock is held to find the connection, not to use it.
    let conn = {
        let mut conns = POP3_CONNS.lock().map_err(|e| e.to_string())?;
        let slot = conns.get_mut(&id).ok_or(CLOSED)?;
        slot.used = std::time::Instant::now();
        std::sync::Arc::clone(&slot.conn)
    };
    let mut conn = conn.lock().map_err(|e| e.to_string())?;
    // Another thread's command may have broken it while this one waited.
    if conn.wire.is_broken() {
        return Err(CLOSED.to_string());
    }
    let outcome = f(&mut conn);
    // A reply not read to its end: the next command would take the rest of it
    // for its own answer.
    if conn.wire.is_broken() {
        POP3_CONNS.lock().map_err(|e| e.to_string())?.remove(&id);
    }
    outcome
}

// ---------------------------------------------------------------------------
// Message parsing
// ---------------------------------------------------------------------------

/// Parse a raw RFC822 message into a structured Soli hash. The POP3 message
/// number is prepended as `id`; the remaining fields come from the shared
/// [`mail_parse::common_fields`] parser.
fn parse_message(raw: &[u8], msg_id: i64) -> Value {
    let mut pairs = vec![("id".to_string(), Value::Int(msg_id))];
    pairs.extend(mail_parse::common_fields(raw));
    hash_from_pairs(pairs)
}

// ---------------------------------------------------------------------------
// Constructor + instance methods
// ---------------------------------------------------------------------------

/// Validate a credential/host string and reject CR/LF (POP3 command injection).
fn as_string(v: &Value, field: &str) -> Result<String, String> {
    match v {
        Value::String(s) => {
            if s.contains('\r') || s.contains('\n') {
                Err(format!(
                    "Pop3.new() {field} must not contain CR/LF characters"
                ))
            } else {
                Ok(s.clone().to_string())
            }
        }
        other => Err(format!(
            "Pop3.new() expects a string {field}, got {}",
            other.type_name()
        )),
    }
}

fn pop3_new(class: Rc<Class>, args: &[Value]) -> Result<Value, String> {
    if args.len() < 3 || args.len() > 4 {
        return Err(format!(
            "Pop3.new(host, user, password, opts?) expects 3 or 4 arguments, got {}",
            args.len()
        ));
    }
    let host = as_string(&args[0], "host")?;
    let user = as_string(&args[1], "user")?;
    let pass = as_string(&args[2], "password")?;

    let mut port: u16 = 995;
    let mut use_tls = true;
    match args.get(3) {
        None | Some(Value::Null) => {}
        Some(Value::Hash(opts)) => {
            let opts = opts.borrow();
            if let Some(Value::Int(p)) = opts.get(&HashKey::String("port".into())) {
                if *p < 1 || *p > 65535 {
                    return Err(format!("Pop3.new() opts.port {p} out of range 1..65535"));
                }
                port = *p as u16;
            }
            if let Some(Value::Bool(b)) = opts.get(&HashKey::String("tls".into())) {
                use_tls = *b;
            }
        }
        Some(other) => {
            return Err(format!(
                "Pop3.new() opts must be a Hash, got {}",
                other.type_name()
            ))
        }
    }

    let mut conn = Pop3Conn {
        wire: connect(&host, port, use_tls, reply())?,
    };

    // Server greeting.
    conn.read_status_line()
        .map_err(|e| format!("POP3 greeting failed: {e}"))?;
    // Authenticate.
    conn.command(&format!("USER {user}"))
        .map_err(|e| format!("POP3 USER failed: {e}"))?;
    conn.command(&format!("PASS {pass}"))
        .map_err(|e| format!("POP3 authentication failed: {e}"))?;

    let id = register_conn(conn)?;

    let mut inst = Instance::new(class);
    inst.set("_id", Value::Int(id as i64));
    Ok(Value::Instance(Rc::new(RefCell::new(inst))))
}

fn pop3_stat(args: &[Value]) -> Result<Value, String> {
    let id = instance_id(args, "stat")?;
    let resp = with_conn(id, |c| c.command("STAT"))?;
    let mut it = resp.split_whitespace();
    let count = it.next().and_then(|s| s.parse::<i64>().ok()).unwrap_or(0);
    let size = it.next().and_then(|s| s.parse::<i64>().ok()).unwrap_or(0);
    Ok(hash_from_pairs([
        ("count".to_string(), Value::Int(count)),
        ("size".to_string(), Value::Int(size)),
    ]))
}

fn pop3_list(args: &[Value]) -> Result<Value, String> {
    let id = instance_id(args, "list")?;
    let body = with_conn(id, |c| c.command_multiline("LIST", listing()))?;
    let body = String::from_utf8_lossy(&body);
    let mut out = Vec::new();
    for line in body.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let mut it = line.split_whitespace();
        let msg_id = it.next().and_then(|s| s.parse::<i64>().ok());
        let size = it.next().and_then(|s| s.parse::<i64>().ok()).unwrap_or(0);
        if let Some(mid) = msg_id {
            out.push(hash_from_pairs([
                ("id".to_string(), Value::Int(mid)),
                ("size".to_string(), Value::Int(size)),
            ]));
        }
    }
    Ok(Value::Array(Rc::new(RefCell::new(out))))
}

fn message_id_arg(args: &[Value], method: &str) -> Result<i64, String> {
    match args.get(1) {
        Some(Value::Int(n)) => Ok(*n),
        _ => Err(format!("Pop3.{method}(id) expects an integer message id")),
    }
}

fn pop3_fetch(args: &[Value]) -> Result<Value, String> {
    let id = instance_id(args, "fetch")?;
    let n = message_id_arg(args, "fetch")?;
    let raw = with_conn(id, |c| c.command_multiline(&format!("RETR {n}"), reply()))?;
    Ok(parse_message(&raw, n))
}

fn pop3_fetch_all(args: &[Value]) -> Result<Value, String> {
    let id = instance_id(args, "fetch_all")?;
    let stat = with_conn(id, |c| c.command("STAT"))?;
    let count = stat
        .split_whitespace()
        .next()
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(0);

    let cap = crate::platform::env::var("SOLI_POP3_MAX_MESSAGES")
        .ok()
        .and_then(|v| v.parse::<i64>().ok())
        .filter(|n| *n > 0)
        .unwrap_or(DEFAULT_MAX_MESSAGES);
    let fetch_count = count.min(cap);
    if count > cap {
        eprintln!(
            "[pop3] fetch_all: mailbox has {count} messages; fetching first {cap} \
             (raise SOLI_POP3_MAX_MESSAGES to fetch more)"
        );
    }

    let mut out = Vec::new();
    for n in 1..=fetch_count {
        let raw = with_conn(id, |c| c.command_multiline(&format!("RETR {n}"), reply()))?;
        out.push(parse_message(&raw, n));
    }
    Ok(Value::Array(Rc::new(RefCell::new(out))))
}

fn pop3_delete(args: &[Value]) -> Result<Value, String> {
    let id = instance_id(args, "delete")?;
    let n = message_id_arg(args, "delete")?;
    with_conn(id, |c| c.command(&format!("DELE {n}")))?;
    Ok(Value::Bool(true))
}

fn pop3_quit(args: &[Value]) -> Result<Value, String> {
    let id = instance_id(args, "quit")?;
    let removed = POP3_CONNS.lock().map_err(|e| e.to_string())?.remove(&id);
    if let Some(slot) = removed {
        if let Ok(mut conn) = slot.conn.lock() {
            let _ = conn.command("QUIT");
        }
    }
    Ok(Value::Bool(true))
}

// ---------------------------------------------------------------------------
// Registration
// ---------------------------------------------------------------------------

/// Register the `Pop3` builtin class into `env`.
pub fn register_pop3_class(env: &mut Environment) {
    let mut native_methods: HashMap<String, Rc<NativeFunction>> = HashMap::new();
    native_methods.insert(
        "stat".to_string(),
        Rc::new(NativeFunction::new("Pop3.stat", Some(0), pop3_stat)),
    );
    native_methods.insert(
        "list".to_string(),
        Rc::new(NativeFunction::new("Pop3.list", Some(0), pop3_list)),
    );
    native_methods.insert(
        "fetch".to_string(),
        Rc::new(NativeFunction::new("Pop3.fetch", Some(1), pop3_fetch)),
    );
    native_methods.insert(
        "fetch_all".to_string(),
        Rc::new(NativeFunction::new(
            "Pop3.fetch_all",
            Some(0),
            pop3_fetch_all,
        )),
    );
    native_methods.insert(
        "delete".to_string(),
        Rc::new(NativeFunction::new("Pop3.delete", Some(1), pop3_delete)),
    );
    native_methods.insert(
        "quit".to_string(),
        Rc::new(NativeFunction::new("Pop3.quit", Some(0), pop3_quit)),
    );

    // The `new` static method needs the class Rc to build instances, but the
    // class embeds the method — break the cycle with a Weak upgraded at call time.
    let pop3_class = Rc::new_cyclic(|weak: &Weak<Class>| {
        let weak = weak.clone();
        let mut native_static: HashMap<String, Rc<NativeFunction>> = HashMap::new();
        native_static.insert(
            "new".to_string(),
            Rc::new(NativeFunction::new("Pop3.new", None, move |args| {
                let class = weak
                    .upgrade()
                    .ok_or_else(|| "Pop3 class was dropped".to_string())?;
                pop3_new(class, args)
            })),
        );
        Class {
            name: "Pop3".to_string(),
            native_static_methods: native_static,
            native_methods,
            ..Default::default()
        }
    });

    env.define("Pop3".to_string(), Value::Class(pop3_class));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn conn_from(bytes: &[u8]) -> Pop3Conn {
        Pop3Conn {
            wire: Wire::over(Box::new(Cursor::new(bytes.to_vec())), reply()),
        }
    }

    #[test]
    fn status_line_ok() {
        let mut conn = conn_from(b"+OK 3 1024\r\n");
        assert_eq!(conn.read_status_line().as_deref(), Ok("3 1024"));
    }

    /// The server said no, and said all of it: the connection goes on.
    #[test]
    fn status_line_err() {
        let mut conn = conn_from(b"-ERR bad password\r\n");
        assert!(conn.read_status_line().is_err());
        assert!(!conn.wire.is_broken());
    }

    #[test]
    fn status_line_closed() {
        let mut conn = conn_from(b"");
        assert!(conn.read_status_line().is_err());
        assert!(conn.wire.is_broken());
    }

    #[test]
    fn multiline_terminator_and_dot_unstuffing() {
        // Body lines, a dot-stuffed line, then the lone-dot terminator.
        let mut conn = conn_from(b"line one\r\n..dotted\r\n.\r\nignored\r\n");
        assert_eq!(
            conn.read_multiline().as_deref(),
            Ok(b"line one\r\n.dotted\r\n".as_slice())
        );
    }

    /// A Latin-1 `8bit` mail used to fail the read and leave the rest of its
    /// body to be taken for the next answers.
    #[test]
    fn a_mail_that_is_not_utf8_is_read_whole() {
        let mut conn = conn_from(
            b"Subject: menu\r\nContent-Type: text/plain; charset=iso-8859-1\r\n\
              Content-Transfer-Encoding: 8bit\r\n\r\ncaf\xe9\r\n.\r\n+OK 2 640\r\n",
        );
        let raw = conn.read_multiline().unwrap_or_default();
        let Value::Hash(message) = parse_message(&raw, 1) else {
            panic!("expected a hash")
        };
        let text = message
            .borrow()
            .get(&HashKey::String("text_body".into()))
            .map(|body| body.to_string());
        assert!(text.is_some_and(|text| text.starts_with("caf\u{e9}")));
        assert_eq!(conn.read_status_line().as_deref(), Ok("2 640"));
    }

    #[test]
    fn parse_message_extracts_fields() {
        let raw = "From: Alice <alice@example.com>\r\n\
                   To: Bob <bob@example.com>\r\n\
                   Subject: Hello\r\n\
                   Date: Mon, 1 Jun 2026 10:00:00 +0000\r\n\
                   Content-Type: text/plain\r\n\
                   \r\n\
                   Hi there!\r\n";
        let v = parse_message(raw.as_bytes(), 1);
        let Value::Hash(h) = v else {
            panic!("expected hash")
        };
        let h = h.borrow();
        assert!(matches!(
            h.get(&HashKey::String("subject".into())),
            Some(Value::String(s)) if **s == *"Hello"
        ));
        assert!(matches!(
            h.get(&HashKey::String("id".into())),
            Some(Value::Int(1))
        ));
        // from is a {name, address} hash
        match h.get(&HashKey::String("from".into())) {
            Some(Value::Hash(from)) => {
                let from = from.borrow();
                assert!(matches!(
                    from.get(&HashKey::String("address".into())),
                    Some(Value::String(a)) if **a == *"alice@example.com"
                ));
            }
            other => panic!("expected from hash, got {other:?}"),
        }
        // text body present
        assert!(matches!(
            h.get(&HashKey::String("text_body".into())),
            Some(Value::String(s)) if s.contains("Hi there!")
        ));
    }

    #[test]
    fn parse_message_with_attachment() {
        let raw = "Subject: With attachment\r\n\
                   Content-Type: multipart/mixed; boundary=\"BOUND\"\r\n\
                   \r\n\
                   --BOUND\r\n\
                   Content-Type: text/plain\r\n\
                   \r\n\
                   Body text\r\n\
                   --BOUND\r\n\
                   Content-Type: text/csv; name=\"data.csv\"\r\n\
                   Content-Disposition: attachment; filename=\"data.csv\"\r\n\
                   \r\n\
                   a,b,c\r\n\
                   --BOUND--\r\n";
        let v = parse_message(raw.as_bytes(), 7);
        let Value::Hash(h) = v else {
            panic!("expected hash")
        };
        let h = h.borrow();
        match h.get(&HashKey::String("attachments".into())) {
            Some(Value::Array(arr)) => {
                let arr = arr.borrow();
                assert_eq!(arr.len(), 1);
                let Value::Hash(att) = &arr[0] else {
                    panic!("attachment not a hash")
                };
                let att = att.borrow();
                assert!(matches!(
                    att.get(&HashKey::String("name".into())),
                    Some(Value::String(n)) if **n == *"data.csv"
                ));
            }
            other => panic!("expected attachments array, got {other:?}"),
        }
    }
}

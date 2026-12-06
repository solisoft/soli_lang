//! Outbound email: the `Mailer` base class and `Message` object.
//!
//! Apps define a mailer the way Rails does — a subclass with one method per
//! email, setting instance variables and calling `this.mail(...)`:
//!
//! ```soli
//! class UserMailer < Mailer
//!   def welcome(user)
//!     @user = user
//!     this.mail(to: user.email, subject: "Welcome!")  # renders
//!   end                                                # views/user_mailer/welcome
//! end
//!
//! UserMailer.welcome(user).deliver_now    # send synchronously
//! UserMailer.welcome(user).deliver_later  # enqueue via the Job queue
//! ```
//!
//! The ergonomic surface (the `Mailer`/`Message` classes) ships as a Soli
//! prelude (see [`MAILER_PRELUDE`]); the heavy lifting lives in the native
//! builtins below (`__mail_render`, `__mailer_deliver`, …). `UserMailer.welcome`
//! dispatches through `Mailer.method_missing` — the class-level method_missing
//! fallback in `executor/access/member.rs` instantiates the subclass, stamps
//! the action name, and runs the matching instance method.
//!
//! Under `--dev` every delivery is also copied into the dev inbox
//! (`/__soli/inbox`, see [`mail_outbox`]) — including mail that never leaves the
//! box because no SMTP host is configured, which is the normal local setup.
//!
//! SMTP is hand-rolled over the same synchronous `rustls`/`TcpStream` stack as
//! the POP3 client (see `pop3.rs`), adding STARTTLS (port 587) on top of
//! implicit TLS (port 465). MIME construction uses the `mail-builder` crate.

use crate::interpreter::call_shape::Options;
use std::cell::RefCell;
use std::rc::Rc;

use crate::serve::tenant::TenantValue;

use base64::Engine;
use mail_builder::headers::address::Address;
use mail_builder::headers::date::Date;
use mail_builder::headers::raw::Raw;
use mail_builder::mime::MimePart;
use mail_builder::MessageBuilder;

use crate::interpreter::builtins::mail_outbox;

mod cloudflare;
use crate::interpreter::environment::Environment;
use crate::interpreter::value::{HashKey, HashPairs, NativeFunction, Value};

// ---------------------------------------------------------------------------
// Configuration
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum DeliveryMethod {
    Smtp,
    /// A `POST` to a mail provider's API (`deliver_http`): what works where
    /// SMTP cannot, a Cloudflare Worker first.
    Http,
    /// Cloudflare Email Sending: the Worker's `send_email` binding on the
    /// edge, the REST API elsewhere (`mailer/cloudflare.rs`).
    Cloudflare,
    Test,
    Logger,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TlsMode {
    /// Implicit TLS from the first byte (SMTPS, typically port 465).
    Tls,
    /// Upgrade a plaintext connection with STARTTLS (submission, port 587).
    Starttls,
    /// No transport security (local catchers / tests).
    None,
    /// Implicit TLS on 465, STARTTLS otherwise.
    Auto,
}

#[derive(Clone)]
struct MailerConfig {
    delivery_method: DeliveryMethod,
    host: String,
    port: u16,
    user: Option<String>,
    pass: Option<String>,
    tls: TlsMode,
    /// Default `From` when a mailer doesn't set one.
    from: Option<String>,
    /// EHLO name and the host part of generated `Message-ID`s.
    domain: String,
    /// `http`: the endpoint the standard envelope is POSTed to.
    url: Option<String>,
    /// `http`: the provider's API key, sent in `api_key_header`.
    api_key: Option<String>,
    /// `http`: the header carrying `api_key` — `Authorization` (as
    /// `Bearer <key>`) unless the provider wants another (`api-key`,
    /// `X-Postmark-Server-Token`…), which gets the bare key.
    api_key_header: Option<String>,
    /// `http`: an app class whose `static def request(mail, request)` turns the
    /// standard request into the provider's (`request` in `Mailer.configure`).
    /// A class name, not a lambda: the configuration is made once per app and
    /// read by every worker, and a closure cannot leave its interpreter.
    request_hook: Option<String>,
    /// `cloudflare`: the Worker's `send_email` binding (`EMAIL` by default).
    binding: String,
    /// `cloudflare` off the edge: the account the REST API sends from
    /// (`api_key` is then its API token).
    account_id: Option<String>,
}

impl MailerConfig {
    fn from_env() -> Self {
        let env = |k: &str| crate::platform::env::var(k).ok().filter(|v| !v.is_empty());
        let delivery_method = match env("SOLI_MAIL_DELIVERY_METHOD").as_deref() {
            Some("test") => DeliveryMethod::Test,
            Some("logger") => DeliveryMethod::Logger,
            Some("http") => DeliveryMethod::Http,
            Some("cloudflare") => DeliveryMethod::Cloudflare,
            _ => DeliveryMethod::Smtp,
        };
        let tls = match env("SOLI_SMTP_TLS").as_deref() {
            Some("tls") => TlsMode::Tls,
            Some("starttls") => TlsMode::Starttls,
            Some("none") => TlsMode::None,
            _ => TlsMode::Auto,
        };
        MailerConfig {
            delivery_method,
            host: env("SOLI_SMTP_HOST").unwrap_or_default(),
            port: env("SOLI_SMTP_PORT")
                .and_then(|p| p.parse().ok())
                .unwrap_or(587),
            user: env("SOLI_SMTP_USER"),
            pass: env("SOLI_SMTP_PASS"),
            tls,
            from: env("SOLI_SMTP_FROM"),
            domain: env("SOLI_SMTP_DOMAIN").unwrap_or_else(|| "localhost".to_string()),
            url: env("SOLI_MAIL_URL"),
            api_key: env("SOLI_MAIL_API_KEY"),
            api_key_header: env("SOLI_MAIL_API_KEY_HEADER"),
            request_hook: env("SOLI_MAIL_REQUEST"),
            binding: env("SOLI_MAIL_BINDING").unwrap_or_else(|| "EMAIL".to_string()),
            account_id: env("SOLI_MAIL_ACCOUNT_ID"),
        }
    }

    fn implicit_tls(&self) -> bool {
        matches!(self.tls, TlsMode::Tls) || (matches!(self.tls, TlsMode::Auto) && self.port == 465)
    }

    fn use_starttls(&self) -> bool {
        matches!(self.tls, TlsMode::Starttls)
            || (matches!(self.tls, TlsMode::Auto) && self.port != 465)
    }
}

/// SMTP settings for the application on this thread.
///
/// Per application, not per process: these are one app's credentials and its
/// `from` address. A co-hosted app must not send through them, and
/// `Mailer.configure` in one must not reconfigure the other.
static MAILER_CONFIG: TenantValue<MailerConfig> = TenantValue::new(MailerConfig::from_env);

thread_local! {
    // Captured mail in `test` delivery mode, for `Mailer.deliveries()`. Thread-
    // local because `Value` is `!Send`; tests send and assert on one thread.
    static DELIVERIES: RefCell<Vec<Value>> = const { RefCell::new(Vec::new()) };
}

// ---------------------------------------------------------------------------
// Hash / Value helpers
// ---------------------------------------------------------------------------

fn hash_get(h: &HashPairs, key: &str) -> Option<Value> {
    h.get(&HashKey::String(key.into()))
        .cloned()
        .filter(|v| !matches!(v, Value::Null))
}

fn as_string(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.to_string()),
        _ => None,
    }
}

/// Reject any header/address/subject value carrying CR, LF, or NUL. Without
/// this, a `\r\n` inside a user-controlled field (recipient, subject, from)
/// injects extra MIME headers (e.g. a hidden `Bcc:`) or raw SMTP commands into
/// the envelope dialogue — classic email header / SMTP command injection. The
/// POP3 client applies the same guard (see `pop3.rs`).
/// Accept only a `type/subtype` with optional `; parameters`.
///
/// CR/LF is the injection vector, but a value that is not a media type at all
/// has no business in a `Content-Type` header either, and rejecting the shape
/// is a clearer error than letting the receiving client puzzle over it.
fn validate_mime_type(value: &str) -> Result<(), String> {
    let media = value.split(';').next().unwrap_or("").trim();
    let Some((kind, subtype)) = media.split_once('/') else {
        return Err(format!(
            "attachment content_type {value:?} must look like `type/subtype`"
        ));
    };
    let valid_token = |s: &str| {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || "!#$&-^_.+".contains(c))
    };
    if !valid_token(kind) || !valid_token(subtype) {
        return Err(format!(
            "attachment content_type {value:?} must look like `type/subtype`"
        ));
    }
    Ok(())
}

fn ensure_no_crlf(field: &str, value: &str) -> Result<(), String> {
    if value
        .bytes()
        .any(|b| b == b'\r' || b == b'\n' || b == b'\0')
    {
        return Err(format!(
            "mail `{field}` contains a forbidden control character (CR, LF, or NUL)"
        ));
    }
    Ok(())
}

/// Normalize a recipient field — a single string, an array of strings, or
/// absent — into a list of address strings.
fn as_address_list(v: Option<&Value>) -> Vec<String> {
    match v {
        Some(Value::String(s)) => vec![s.to_string()],
        Some(Value::Array(arr)) => arr
            .borrow()
            .iter()
            .filter_map(as_string)
            .filter(|s| !s.trim().is_empty())
            .collect(),
        _ => Vec::new(),
    }
}

/// Split `"Display Name <addr@host>"` into `(Some(name), addr)`, or `(None, s)`
/// when there's no angle-bracket form. Used for every address that is
/// written into a header, and for the envelope by way of
/// [`envelope_address`].
fn parse_address(s: &str) -> (Option<String>, String) {
    let s = s.trim();
    if let (Some(lt), Some(gt)) = (s.rfind('<'), s.rfind('>')) {
        if lt < gt {
            let email = s[lt + 1..gt].trim().to_string();
            let name = s[..lt].trim().trim_matches('"').trim().to_string();
            return (if name.is_empty() { None } else { Some(name) }, email);
        }
    }
    (None, s.to_string())
}

fn make_address(s: &str) -> Address<'static> {
    match parse_address(s) {
        (Some(name), email) => Address::from((name, email)),
        (None, email) => Address::from(email),
    }
}

/// The bare `addr@host` part, for the SMTP envelope (`MAIL FROM` / `RCPT TO`).
fn envelope_address(s: &str) -> String {
    parse_address(s).1
}

// ---------------------------------------------------------------------------
// MIME construction (mail-builder)
// ---------------------------------------------------------------------------

/// Build an RFC 5322 message from a rendered mail hash.
fn build_mime(mail: &HashPairs) -> Result<String, String> {
    let from = hash_get(mail, "from")
        .and_then(|v| as_string(&v))
        .ok_or_else(|| "mail is missing a `from` address".to_string())?;
    let to = as_address_list(mail.get(&HashKey::String("to".into())));
    if to.is_empty() {
        return Err("mail is missing a `to` recipient".to_string());
    }
    let cc = as_address_list(mail.get(&HashKey::String("cc".into())));
    let subject = hash_get(mail, "subject")
        .and_then(|v| as_string(&v))
        .unwrap_or_default();

    // Reject header injection before any field reaches the MIME writer.
    ensure_no_crlf("from", &from)?;
    ensure_no_crlf("subject", &subject)?;
    for addr in to.iter().chain(cc.iter()) {
        ensure_no_crlf("recipient", addr)?;
    }

    // Recipients carry a display name like every other address does.
    // Handing `"Ana <ana@x.io>"` over as a bare string wrote
    // `To: <Ana <ana@x.io>>` -- one address inside another, which is not
    // an address at all. `from` has always been parsed; this is the same
    // parse, applied where it was missing.
    let named: Vec<Address<'static>> = to.iter().map(|a| make_address(a)).collect();
    let mut builder = MessageBuilder::new()
        .from(make_address(&from))
        .to(named)
        .subject(subject)
        .date(Date::now());

    if !cc.is_empty() {
        let named: Vec<Address<'static>> = cc.iter().map(|a| make_address(a)).collect();
        builder = builder.cc(named);
    }
    // Bcc is intentionally NOT added as a header; bcc recipients are only in
    // the SMTP envelope (see deliver_smtp).
    if let Some(reply_to) = hash_get(mail, "reply_to").and_then(|v| as_string(&v)) {
        ensure_no_crlf("reply_to", &reply_to)?;
        builder = builder.reply_to(make_address(&reply_to));
    }
    // Headers this crate has no name for: `In-Reply-To` and `References`,
    // which are what makes an answer an answer rather than a new message in
    // the reader it lands in. Written raw and guarded like every other
    // field -- a name or a value carrying CR or LF is header injection, and
    // this is the one place an application hands over both halves of a line.
    if let Some(Value::Hash(extra)) = mail.get(&HashKey::String("headers".into())) {
        for (name, value) in extra.borrow().iter() {
            let HashKey::String(name) = name else {
                return Err("mail `headers` keys must be strings".to_string());
            };
            let Some(value) = as_string(value) else {
                continue;
            };
            ensure_no_crlf("header name", name)?;
            ensure_no_crlf(name, &value)?;
            if name.trim().is_empty() || name.bytes().any(|b| b == b':' || b.is_ascii_whitespace())
            {
                return Err(format!("mail `headers` name {name:?} is not a header name"));
            }
            builder = builder.header(name.to_string(), Raw::new(value));
        }
    }
    if let Some(text) = hash_get(mail, "text").and_then(|v| as_string(&v)) {
        builder = builder.text_body(text);
    }
    if let Some(html) = hash_get(mail, "html").and_then(|v| as_string(&v)) {
        builder = builder.html_body(html);
    }

    // `alternatives`: extra faces of the same message, each a hash of
    // `content_type` and `body`. `text/markdown` is what this exists for.
    let mut extra: Vec<MimePart<'static>> = Vec::new();
    if let Some(Value::Array(list)) = mail.get(&HashKey::String("alternatives".into())) {
        for one in list.borrow().iter() {
            if let Value::Hash(one) = one {
                let one = one.borrow();
                let content_type = hash_get(&one, "content_type")
                    .and_then(|v| as_string(&v))
                    .unwrap_or_else(|| "text/plain".to_string());
                // Written verbatim into the part's header block.
                ensure_no_crlf("alternative content_type", &content_type)?;
                validate_mime_type(&content_type)?;
                let body = hash_get(&one, "body")
                    .and_then(|v| as_string(&v))
                    .unwrap_or_default();
                extra.push(MimePart::new(content_type, body));
            }
        }
    }

    let mut atts: Vec<MimePart<'static>> = Vec::new();
    if let Some(Value::Array(atts_in)) = mail.get(&HashKey::String("attachments".into())) {
        for att in atts_in.borrow().iter() {
            if let Value::Hash(att) = att {
                let att = att.borrow();
                let filename = hash_get(&att, "filename")
                    .and_then(|v| as_string(&v))
                    .unwrap_or_else(|| "attachment".to_string());
                let content_type = hash_get(&att, "content_type")
                    .and_then(|v| as_string(&v))
                    .unwrap_or_else(|| "application/octet-stream".to_string());
                // Written verbatim into the part's header block, so a CR/LF here
                // injects extra MIME headers. `ensure_no_crlf` already guarded
                // from/subject/recipients/envelope; the attachment type was the
                // one string that skipped it.
                ensure_no_crlf("attachment content_type", &content_type)?;
                validate_mime_type(&content_type)?;
                ensure_no_crlf("attachment filename", &filename)?;
                // A `base64` field carries binary content (decoded to bytes);
                // otherwise `content` is treated as a UTF-8 text body.
                let bytes: Vec<u8> = if let Some(b64) =
                    hash_get(&att, "base64").and_then(|v| as_string(&v))
                {
                    base64::engine::general_purpose::STANDARD
                        .decode(b64.trim().as_bytes())
                        .map_err(|e| format!("attachment '{filename}' has invalid base64: {e}"))?
                } else {
                    hash_get(&att, "content")
                        .and_then(|v| as_string(&v))
                        .unwrap_or_default()
                        .into_bytes()
                };
                atts.push(MimePart::new(content_type, bytes).attachment(filename));
            }
        }
    }

    // A third face of the same message.
    //
    // `text_body`/`html_body` are the two mail-builder knows, and they cover
    // almost every message there is. A source that is neither -- markdown,
    // which is what a person actually typed -- is a third alternative, and
    // the crate has no name for it: `body` takes a structure instead, and
    // setting it means assembling the whole thing here, attachments
    // included, because a custom body makes the others inert.
    //
    // Ordered least rich to most (RFC 2046 §5.1.4: the last part a reader
    // can show is the one it shows), so plain, then the extras in the order
    // given, then HTML.
    if !extra.is_empty() {
        let mut parts: Vec<MimePart<'static>> = Vec::with_capacity(extra.len() + 2);
        if let Some(text) = builder.text_body.take() {
            parts.push(text);
        }
        parts.extend(extra);
        if let Some(html) = builder.html_body.take() {
            parts.push(html);
        }
        let alternative = MimePart::new("multipart/alternative", parts);
        builder = builder.body(if atts.is_empty() {
            alternative
        } else {
            let mut mixed = Vec::with_capacity(atts.len() + 1);
            mixed.push(alternative);
            mixed.extend(atts);
            MimePart::new("multipart/mixed", mixed)
        });
    } else if !atts.is_empty() {
        builder.attachments = Some(atts);
    }

    builder
        .write_to_string()
        .map_err(|e| format!("failed to build MIME message: {e}"))
}

// ---------------------------------------------------------------------------
// Dev inbox capture
// ---------------------------------------------------------------------------

/// Attachment metadata for the dev inbox (sizes are of the decoded payload).
fn captured_attachments(mail: &HashPairs) -> Vec<mail_outbox::Attachment> {
    let Some(Value::Array(atts)) = mail.get(&HashKey::String("attachments".into())) else {
        return Vec::new();
    };
    atts.borrow()
        .iter()
        .filter_map(|att| {
            let Value::Hash(att) = att else { return None };
            let att = att.borrow();
            let size = match hash_get(&att, "base64").and_then(|v| as_string(&v)) {
                Some(b64) => base64::engine::general_purpose::STANDARD
                    .decode(b64.trim().as_bytes())
                    .map(|bytes| bytes.len())
                    .unwrap_or(0),
                None => hash_get(&att, "content")
                    .and_then(|v| as_string(&v))
                    .map(|c| c.len())
                    .unwrap_or(0),
            };
            Some(mail_outbox::Attachment {
                filename: hash_get(&att, "filename")
                    .and_then(|v| as_string(&v))
                    .unwrap_or_else(|| "attachment".to_string()),
                content_type: hash_get(&att, "content_type")
                    .and_then(|v| as_string(&v))
                    .unwrap_or_else(|| "application/octet-stream".to_string()),
                size,
            })
        })
        .collect()
}

/// Record a delivery in the dev inbox (`/__soli/inbox`). A no-op unless the
/// server runs with `--dev`, so production and `soli test` pay nothing.
fn capture_for_inbox(mail: &HashPairs, status: mail_outbox::Status) {
    if !crate::interpreter::builtins::template::is_dev_mode() {
        return;
    }
    // Best-effort: a message that fails validation (no recipient, say) still
    // belongs in the inbox — that failure is exactly what you came to look at.
    let mime = mail_outbox::retainable_mime(build_mime(mail).ok());
    mail_outbox::record(mail_outbox::CapturedMail {
        id: mail_outbox::next_id(),
        at: chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
        from: hash_get(mail, "from")
            .and_then(|v| as_string(&v))
            .unwrap_or_default(),
        to: as_address_list(mail.get(&HashKey::String("to".into()))),
        cc: as_address_list(mail.get(&HashKey::String("cc".into()))),
        bcc: as_address_list(mail.get(&HashKey::String("bcc".into()))),
        reply_to: hash_get(mail, "reply_to").and_then(|v| as_string(&v)),
        subject: hash_get(mail, "subject")
            .and_then(|v| as_string(&v))
            .unwrap_or_default(),
        html: hash_get(mail, "html").and_then(|v| as_string(&v)),
        text: hash_get(mail, "text").and_then(|v| as_string(&v)),
        attachments: captured_attachments(mail),
        status,
        mime,
    });
}

/// The SMTP transport: TCP sockets and rustls, which a Worker (wasm32) has
/// neither of — there the `smtp` method says to use `http`.
#[cfg(not(target_arch = "wasm32"))]
mod smtp {
    use super::*;
    use rustls::pki_types::ServerName;
    use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};
    use std::io::{BufRead, BufReader, Write};
    use std::net::{TcpStream, ToSocketAddrs};
    use std::sync::{Arc, OnceLock};
    use std::time::Duration;

    const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

    // ---------------------------------------------------------------------------
    // SMTP transport (sync rustls; STARTTLS + implicit TLS + AUTH LOGIN)
    // ---------------------------------------------------------------------------

    /// Shared rustls client config (Mozilla roots), built once. Mirrors `pop3.rs`.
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
                .map_err(|e| format!("SMTP TLS init failed: {e}"))?
                .with_root_certificates(roots)
                .with_no_client_auth();
        let arc = Arc::new(config);
        let _ = CONFIG.set(arc.clone());
        Ok(arc)
    }

    /// A plaintext or TLS SMTP connection. Plain can be upgraded in place for
    /// STARTTLS; both variants buffer reads for line-oriented reply parsing.
    enum SmtpStream {
        Plain(BufReader<TcpStream>),
        Tls(Box<BufReader<StreamOwned<ClientConnection, TcpStream>>>),
    }

    impl SmtpStream {
        fn read_line(&mut self, buf: &mut String) -> std::io::Result<usize> {
            match self {
                SmtpStream::Plain(r) => r.read_line(buf),
                SmtpStream::Tls(r) => r.read_line(buf),
            }
        }

        fn write_all(&mut self, bytes: &[u8]) -> std::io::Result<()> {
            match self {
                SmtpStream::Plain(r) => r.get_mut().write_all(bytes),
                SmtpStream::Tls(r) => r.get_mut().write_all(bytes),
            }
        }

        fn flush(&mut self) -> std::io::Result<()> {
            match self {
                SmtpStream::Plain(r) => r.get_mut().flush(),
                SmtpStream::Tls(r) => r.get_mut().flush(),
            }
        }

        /// Upgrade a plaintext connection to TLS (after the server's 220 to
        /// STARTTLS). A TLS stream is returned unchanged.
        fn upgrade(self, host: &str) -> Result<SmtpStream, String> {
            match self {
                SmtpStream::Plain(reader) => {
                    let tcp = reader.into_inner();
                    let config = tls_config()?;
                    let server_name = ServerName::try_from(host.to_string())
                        .map_err(|_| format!("invalid TLS server name: {host}"))?;
                    let conn = ClientConnection::new(config, server_name)
                        .map_err(|e| format!("TLS handshake setup failed: {e}"))?;
                    Ok(SmtpStream::Tls(Box::new(BufReader::new(StreamOwned::new(
                        conn, tcp,
                    )))))
                }
                tls => Ok(tls),
            }
        }
    }

    /// Read one SMTP reply (handling `250-` multiline continuations) and return its
    /// status code.
    fn read_reply(stream: &mut SmtpStream) -> Result<u16, String> {
        loop {
            let mut line = String::new();
            let n = stream
                .read_line(&mut line)
                .map_err(|e| format!("SMTP read error: {e}"))?;
            if n == 0 {
                return Err("SMTP connection closed by server".to_string());
            }
            let trimmed = line.trim_end_matches(['\r', '\n']);
            if trimmed.len() < 3 {
                return Err(format!("malformed SMTP reply: {trimmed}"));
            }
            let code: u16 = trimmed[..3]
                .parse()
                .map_err(|_| format!("malformed SMTP reply: {trimmed}"))?;
            // A space after the code marks the final line; '-' means more follow.
            if trimmed.as_bytes().get(3) != Some(&b'-') {
                return Ok(code);
            }
        }
    }

    fn send_command(stream: &mut SmtpStream, command: &str) -> Result<u16, String> {
        stream
            .write_all(command.as_bytes())
            .and_then(|_| stream.write_all(b"\r\n"))
            .and_then(|_| stream.flush())
            .map_err(|e| format!("SMTP write error: {e}"))?;
        read_reply(stream)
    }

    /// Send a command and require the reply code to be in `expected`.
    fn expect_command(
        stream: &mut SmtpStream,
        command: &str,
        expected: &[u16],
    ) -> Result<(), String> {
        let code = send_command(stream, command)?;
        if expected.contains(&code) {
            Ok(())
        } else {
            Err(format!(
                "SMTP command `{}` rejected with code {}",
                command.split(' ').next().unwrap_or(command),
                code
            ))
        }
    }

    fn b64(s: &str) -> String {
        base64::engine::general_purpose::STANDARD.encode(s.as_bytes())
    }

    /// Connect, authenticate, and transmit one message. `rcpts` is the full
    /// envelope recipient set (to + cc + bcc).
    pub(super) fn deliver_smtp(
        cfg: &MailerConfig,
        rcpts: &[String],
        data: &str,
    ) -> Result<(), String> {
        if cfg.host.is_empty() {
            return Err(
            "Mailer is not configured: set a host via Mailer.configure({...}) or SOLI_SMTP_HOST"
                .to_string(),
        );
        }
        let addr = (cfg.host.as_str(), cfg.port)
            .to_socket_addrs()
            .map_err(|e| format!("DNS resolution failed for {}:{}: {e}", cfg.host, cfg.port))?
            .next()
            .ok_or_else(|| format!("no address found for {}:{}", cfg.host, cfg.port))?;
        let tcp = TcpStream::connect_timeout(&addr, DEFAULT_TIMEOUT)
            .map_err(|e| format!("connect to {}:{} failed: {e}", cfg.host, cfg.port))?;
        let _ = tcp.set_read_timeout(Some(DEFAULT_TIMEOUT));
        let _ = tcp.set_write_timeout(Some(DEFAULT_TIMEOUT));

        let mut stream = if cfg.implicit_tls() {
            SmtpStream::Plain(BufReader::new(tcp)).upgrade(&cfg.host)?
        } else {
            SmtpStream::Plain(BufReader::new(tcp))
        };

        // Greeting.
        let code = read_reply(&mut stream)?;
        if code != 220 {
            return Err(format!("unexpected SMTP greeting code {code}"));
        }

        let ehlo = format!("EHLO {}", cfg.domain);
        expect_command(&mut stream, &ehlo, &[250])?;

        if !cfg.implicit_tls() && cfg.use_starttls() {
            expect_command(&mut stream, "STARTTLS", &[220])?;
            stream = stream.upgrade(&cfg.host)?;
            expect_command(&mut stream, &ehlo, &[250])?;
        }

        if let (Some(user), Some(pass)) = (cfg.user.as_ref(), cfg.pass.as_ref()) {
            expect_command(&mut stream, "AUTH LOGIN", &[334])?;
            expect_command(&mut stream, &b64(user), &[334])?;
            expect_command(&mut stream, &b64(pass), &[235])?;
        }

        let envelope_from = envelope_from_address(cfg, data);
        // Defense in depth: the envelope (incl. bcc, which never appears in the MIME
        // headers) must not carry CR/LF that would inject SMTP commands.
        ensure_no_crlf("envelope from", &envelope_from)?;
        expect_command(
            &mut stream,
            &format!("MAIL FROM:<{}>", envelope_from),
            &[250],
        )?;
        for rcpt in rcpts {
            ensure_no_crlf("recipient", rcpt)?;
            expect_command(&mut stream, &format!("RCPT TO:<{}>", rcpt), &[250, 251])?;
        }
        expect_command(&mut stream, "DATA", &[354])?;

        // Dot-stuff (RFC 5321 §4.5.2) and terminate with <CRLF>.<CRLF>.
        let stuffed = data.replace("\r\n.", "\r\n..");
        stream
            .write_all(stuffed.as_bytes())
            .and_then(|_| stream.write_all(b"\r\n.\r\n"))
            .and_then(|_| stream.flush())
            .map_err(|e| format!("SMTP DATA write error: {e}"))?;
        let code = read_reply(&mut stream)?;
        if code != 250 {
            return Err(format!("SMTP server rejected message with code {code}"));
        }

        let _ = send_command(&mut stream, "QUIT");
        Ok(())
    }

    /// The envelope sender: the configured default `from` if set, else parse it
    /// from the message's `From:` header.
    fn envelope_from_address(cfg: &MailerConfig, data: &str) -> String {
        if let Some(from) = &cfg.from {
            return envelope_address(from);
        }
        for line in data.lines() {
            if let Some(rest) = line.strip_prefix("From:") {
                return envelope_address(rest);
            }
            if line.is_empty() {
                break; // end of headers
            }
        }
        String::new()
    }
}

#[cfg(target_arch = "wasm32")]
mod smtp {
    pub(super) fn deliver_smtp(
        _cfg: &super::MailerConfig,
        _rcpts: &[String],
        _data: &str,
    ) -> Result<(), String> {
        Err(
            "SMTP is not available on the edge (Cloudflare Workers) build: use \
             delivery_method \"http\""
                .to_string(),
        )
    }
}

// ---------------------------------------------------------------------------
// Native builtins (wired to the Soli prelude below)
// ---------------------------------------------------------------------------

/// What `Mailer.configure` reads.
const CONFIGURE_OPTIONS: &str = "delivery_method host port user pass tls from domain url \
    api_key api_key_header binding account_id request";

/// What a mail hash holds. `bodyy` delivered an empty message. A `request`
/// hook reads the mail itself, so it may carry more and does not come here.
const MAIL_KEYS: &str = "from to cc bcc reply_to subject text html headers alternatives \
    attachments";

/// `__mailer_configure(opts_hash)` — merge options into the global config.
fn mailer_configure(args: &[Value]) -> Result<Value, String> {
    let Some(Value::Hash(opts)) = args.first() else {
        return Err("Mailer.configure expects a Hash of options".to_string());
    };
    let opts = opts.borrow();
    Options::parse(CONFIGURE_OPTIONS).check("Mailer.configure", &opts)?;
    MAILER_CONFIG.write(|cfg| {
        if let Some(dm) = hash_get(&opts, "delivery_method").and_then(|v| as_string(&v)) {
            cfg.delivery_method = match dm.as_str() {
                "test" => DeliveryMethod::Test,
                "logger" => DeliveryMethod::Logger,
                "smtp" => DeliveryMethod::Smtp,
                "http" => DeliveryMethod::Http,
                "cloudflare" => DeliveryMethod::Cloudflare,
                other => {
                    return Err(format!(
                        "unknown delivery_method: {other} (use smtp, http, cloudflare, test or logger)"
                    ))
                }
            };
        }
        if let Some(host) = hash_get(&opts, "host").and_then(|v| as_string(&v)) {
            cfg.host = host;
        }
        if let Some(Value::Int(port)) = opts.get(&HashKey::String("port".into())) {
            if *port < 1 || *port > 65535 {
                return Err(format!("port {port} out of range 1..65535"));
            }
            cfg.port = *port as u16;
        }
        if let Some(user) = hash_get(&opts, "user").and_then(|v| as_string(&v)) {
            cfg.user = Some(user);
        }
        if let Some(pass) = hash_get(&opts, "pass").and_then(|v| as_string(&v)) {
            cfg.pass = Some(pass);
        }
        if let Some(tls) = hash_get(&opts, "tls").and_then(|v| as_string(&v)) {
            cfg.tls = match tls.as_str() {
                "tls" => TlsMode::Tls,
                "starttls" => TlsMode::Starttls,
                "none" => TlsMode::None,
                "auto" => TlsMode::Auto,
                other => return Err(format!("unknown tls mode: {other}")),
            };
        }
        if let Some(from) = hash_get(&opts, "from").and_then(|v| as_string(&v)) {
            cfg.from = Some(from);
        }
        if let Some(domain) = hash_get(&opts, "domain").and_then(|v| as_string(&v)) {
            cfg.domain = domain;
        }
        if let Some(url) = hash_get(&opts, "url").and_then(|v| as_string(&v)) {
            cfg.url = Some(url);
        }
        if let Some(key) = hash_get(&opts, "api_key").and_then(|v| as_string(&v)) {
            cfg.api_key = Some(key);
        }
        if let Some(binding) = hash_get(&opts, "binding").and_then(|v| as_string(&v)) {
            if binding.is_empty()
                || !binding
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_')
            {
                return Err(format!(
                    "Mailer.configure: binding must name a Worker binding (\"EMAIL\"), got {binding:?}"
                ));
            }
            cfg.binding = binding;
        }
        if let Some(account_id) = hash_get(&opts, "account_id").and_then(|v| as_string(&v)) {
            cfg.account_id = Some(account_id);
        }
        if let Some(header) = hash_get(&opts, "api_key_header").and_then(|v| as_string(&v)) {
            ensure_no_crlf("api_key_header", &header)?;
            cfg.api_key_header = Some(header);
        }
        // `nil` takes an http setting away again (`"request": nil` drops the
        // hook, `"api_key_header": nil` goes back to Authorization: Bearer).
        let cleared =
            |key: &str| matches!(opts.get(&HashKey::String(key.into())), Some(Value::Null));
        if cleared("url") {
            cfg.url = None;
        }
        if cleared("api_key") {
            cfg.api_key = None;
        }
        if cleared("api_key_header") {
            cfg.api_key_header = None;
        }
        if cleared("request") {
            cfg.request_hook = None;
        }
        if cleared("account_id") {
            cfg.account_id = None;
        }
        if let Some(hook) = hash_get(&opts, "request").and_then(|v| as_string(&v)) {
            if !hook
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == ':')
                || hook.is_empty()
            {
                return Err(format!(
                    "Mailer.configure: request must name a class (\"MailRequest\"), got {hook:?}"
                ));
            }
            cfg.request_hook = Some(hook);
        }
        Ok(Value::Null)
    })
}

/// `__mailer_deliver(mail_hash)` — send (or capture) a fully-rendered mail.
///
/// A delivered mail cannot be taken back: it arms the durable-write tripwire
/// (`crud::mark_durable_effect`), so a handler that sent it and then failed on
/// the VM is not re-run on the tree-walker, which would send it again.
fn mailer_deliver(args: &[Value]) -> Result<Value, String> {
    let delivered = deliver_mail(args);
    if delivered.is_ok() {
        crate::interpreter::builtins::model::crud::mark_durable_effect();
    }
    delivered
}

fn deliver_mail(args: &[Value]) -> Result<Value, String> {
    let Some(Value::Hash(mail)) = args.first() else {
        return Err("Mailer.deliver expects a Hash".to_string());
    };
    Options::parse(MAIL_KEYS).check("Mailer.deliver", &mail.borrow())?;
    let cfg = MAILER_CONFIG.read(|c| c.clone());

    match cfg.delivery_method {
        DeliveryMethod::Test => {
            // Capture the rendered mail hash for assertions.
            let captured = args[0].clone();
            capture_for_inbox(&mail.borrow(), mail_outbox::Status::Captured);
            DELIVERIES.with(|d| d.borrow_mut().push(captured));
            Ok(Value::Bool(true))
        }
        DeliveryMethod::Logger => {
            let mail = mail.borrow();
            let to = as_address_list(mail.get(&HashKey::String("to".into()))).join(", ");
            let subject = hash_get(&mail, "subject")
                .and_then(|v| as_string(&v))
                .unwrap_or_default();
            capture_for_inbox(&mail, mail_outbox::Status::Captured);
            eprintln!("[mailer] (logger) to={to} subject={subject:?}");
            Ok(Value::Bool(true))
        }
        DeliveryMethod::Http => {
            let mail = mail.borrow();
            // As for SMTP: no endpoint on the dev box parks the mail in the dev
            // inbox.
            if cfg.url.is_none() && crate::interpreter::builtins::template::is_dev_mode() {
                capture_for_inbox(&mail, mail_outbox::Status::Captured);
                eprintln!(
                    "[mailer] no mail URL configured; captured in the dev inbox at /__soli/inbox"
                );
                return Ok(Value::Bool(true));
            }
            let request = standard_request(&cfg, &mail)
                .and_then(|(url, headers, body)| send_http(&url, &headers, body.to_string()));
            finish_delivery(&mail, request)
        }
        DeliveryMethod::Cloudflare => {
            let mail = mail.borrow();
            // As for SMTP: a dev box with no Cloudflare account parks the mail
            // in the dev inbox. A Worker always has its binding to try.
            if !cfg!(target_arch = "wasm32")
                && cfg.account_id.is_none()
                && crate::interpreter::builtins::template::is_dev_mode()
            {
                capture_for_inbox(&mail, mail_outbox::Status::Captured);
                eprintln!(
                    "[mailer] no Cloudflare account_id configured; captured in the dev inbox at /__soli/inbox"
                );
                return Ok(Value::Bool(true));
            }
            let sent = envelope(&cfg, &mail).and_then(|env| cloudflare::deliver(&cfg, &env));
            finish_delivery(&mail, sent)
        }
        DeliveryMethod::Smtp => {
            let mail = mail.borrow();
            // No SMTP server on the dev box is the normal case, not a bug: park
            // the mail in the dev inbox (`/__soli/inbox`) and let the request
            // carry on, the way letter_opener does. Outside `--dev` an
            // unconfigured host is still a hard error.
            if cfg.host.is_empty() && crate::interpreter::builtins::template::is_dev_mode() {
                capture_for_inbox(&mail, mail_outbox::Status::Captured);
                eprintln!(
                    "[mailer] no SMTP host configured; captured in the dev inbox at /__soli/inbox"
                );
                return Ok(Value::Bool(true));
            }
            // A Worker has no TCP sockets: say what does work there.
            if cfg!(target_arch = "wasm32") {
                let e = "SMTP is not available on the edge (Cloudflare Workers) build: a Worker \
                         cannot connect to a mail server. Use delivery_method \"cloudflare\" \
                         (the Worker's send_email binding) or \"http\" (Mailer → Over HTTP)"
                    .to_string();
                capture_for_inbox(&mail, mail_outbox::Status::Failed(e.clone()));
                return Err(e);
            }
            let mut rcpts = as_address_list(mail.get(&HashKey::String("to".into())));
            rcpts.extend(as_address_list(mail.get(&HashKey::String("cc".into()))));
            rcpts.extend(as_address_list(mail.get(&HashKey::String("bcc".into()))));
            let rcpts: Vec<String> = rcpts.iter().map(|a| envelope_address(a)).collect();
            let data = match build_mime(&mail) {
                Ok(data) => data,
                Err(e) => {
                    capture_for_inbox(&mail, mail_outbox::Status::Failed(e.clone()));
                    return Err(e);
                }
            };
            match smtp::deliver_smtp(&cfg, &rcpts, &data) {
                Ok(()) => {
                    capture_for_inbox(&mail, mail_outbox::Status::Sent);
                    Ok(Value::Bool(true))
                }
                Err(e) => {
                    capture_for_inbox(&mail, mail_outbox::Status::Failed(e.clone()));
                    Err(e)
                }
            }
        }
    }
}

/// Record a delivery's outcome in the dev inbox and hand it back.
fn finish_delivery(mail: &HashPairs, outcome: Result<(), String>) -> Result<Value, String> {
    match outcome {
        Ok(()) => {
            capture_for_inbox(mail, mail_outbox::Status::Sent);
            Ok(Value::Bool(true))
        }
        Err(e) => {
            capture_for_inbox(mail, mail_outbox::Status::Failed(e.clone()));
            Err(e)
        }
    }
}

// ---------------------------------------------------------------------------
// HTTP delivery: the standard envelope, POSTed to a provider's API
// ---------------------------------------------------------------------------

/// The mail as the `http` method sends it: one JSON shape for every provider,
/// documented in `www/docs/mailer.md` ("Over HTTP"). `mime` is the message the
/// SMTP path would send, for providers that take it as is.
fn envelope(cfg: &MailerConfig, mail: &HashPairs) -> Result<serde_json::Value, String> {
    let mut mail = mail.clone();
    if hash_get(&mail, "from").is_none() {
        if let Some(from) = &cfg.from {
            mail.insert(
                HashKey::String("from".into()),
                Value::String(from.clone().into()),
            );
        }
    }
    let mime = build_mime(&mail)?;
    let text = |key: &str| hash_get(&mail, key).and_then(|v| as_string(&v));
    let list = |key: &str| as_address_list(mail.get(&HashKey::String(key.into())));
    let headers: serde_json::Map<String, serde_json::Value> =
        match mail.get(&HashKey::String("headers".into())) {
            Some(Value::Hash(h)) => h
                .borrow()
                .iter()
                .filter_map(|(k, v)| match k {
                    HashKey::String(name) => {
                        as_string(v).map(|v| (name.to_string(), serde_json::Value::String(v)))
                    }
                    _ => None,
                })
                .collect(),
            _ => serde_json::Map::new(),
        };
    let attachments: Vec<serde_json::Value> = match mail.get(&HashKey::String("attachments".into())) {
        Some(Value::Array(atts)) => atts
            .borrow()
            .iter()
            .filter_map(|att| {
                let Value::Hash(att) = att else { return None };
                let att = att.borrow();
                let content = match hash_get(&att, "base64").and_then(|v| as_string(&v)) {
                    Some(b64) => b64.trim().to_string(),
                    None => base64::engine::general_purpose::STANDARD.encode(
                        hash_get(&att, "content")
                            .and_then(|v| as_string(&v))
                            .unwrap_or_default(),
                    ),
                };
                Some(serde_json::json!({
                    "filename": hash_get(&att, "filename").and_then(|v| as_string(&v)).unwrap_or_else(|| "attachment".to_string()),
                    "content_type": hash_get(&att, "content_type").and_then(|v| as_string(&v)).unwrap_or_else(|| "application/octet-stream".to_string()),
                    "content_base64": content,
                }))
            })
            .collect(),
        _ => Vec::new(),
    };
    let message_id = mime.lines().take_while(|l| !l.is_empty()).find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.eq_ignore_ascii_case("message-id").then(|| {
            value
                .trim()
                .trim_matches(|c| c == '<' || c == '>')
                .to_string()
        })
    });
    Ok(serde_json::json!({
        "from": text("from"),
        "to": list("to"),
        "cc": list("cc"),
        "bcc": list("bcc"),
        "reply_to": text("reply_to"),
        "subject": text("subject").unwrap_or_default(),
        "text": text("text"),
        "html": text("html"),
        "headers": headers,
        "attachments": attachments,
        "message_id": message_id,
        "mime": mime,
    }))
}

/// A request to a mail provider: URL, headers, JSON body.
type MailRequest = (String, Vec<(String, String)>, serde_json::Value);

/// The request the `http` method makes without a hook: the envelope as JSON,
/// POSTed to `url`, the key in `Authorization: Bearer` or `api_key_header`.
fn standard_request(cfg: &MailerConfig, mail: &HashPairs) -> Result<MailRequest, String> {
    // A hook may bring its own URL (a provider class knows its endpoint): the
    // configured one, if any, is then only the base it is handed.
    let url = match (&cfg.url, &cfg.request_hook) {
        (Some(url), _) => url.clone(),
        (None, Some(_)) => String::new(),
        (None, None) => {
            return Err(
                "Mailer is not configured: the http delivery method needs a url \
                 (Mailer.configure({\"url\": …}) or SOLI_MAIL_URL)"
                    .to_string(),
            )
        }
    };
    let mut headers = vec![
        ("Content-Type".to_string(), "application/json".to_string()),
        ("Accept".to_string(), "application/json".to_string()),
    ];
    if let Some(key) = &cfg.api_key {
        match cfg.api_key_header.as_deref() {
            None => headers.push(("Authorization".to_string(), format!("Bearer {key}"))),
            Some(name) if name.eq_ignore_ascii_case("authorization") => {
                headers.push((name.to_string(), format!("Bearer {key}")))
            }
            Some(name) => headers.push((name.to_string(), key.clone())),
        }
    }
    Ok((url, headers, envelope(cfg, mail)?))
}

/// The provider's URL as an error may show it: scheme, host and path, never
/// the query string, which some providers put a key in.
fn shown_url(url: &str) -> String {
    match reqwest::Url::parse(url) {
        Ok(u) => format!(
            "{}://{}{}",
            u.scheme(),
            u.host_str().unwrap_or(""),
            u.path()
        ),
        Err(_) => "the mail URL".to_string(),
    }
}

/// POST `body` to `url` on the user-facing HTTP client — the one `HTTP.*` uses:
/// SSRF-screened (`SOLI_HTTP_ALLOW_HOSTS` opens a host), `fetch` on the edge.
/// A non-2xx answer is an error naming the status and the start of the body;
/// the request's headers, the key among them, are never in it.
fn send_http(url: &str, headers: &[(String, String)], body: String) -> Result<(), String> {
    use crate::interpreter::builtins::http_class;
    let shown = shown_url(url);
    http_class::validate_url_for_ssrf(url).map_err(|e| format!("mail POST {shown}: {e}"))?;
    for (name, value) in headers {
        ensure_no_crlf("header", name)?;
        ensure_no_crlf("header", value)?;
    }
    let mut request = http_class::get_user_http_client().post(url);
    for (name, value) in headers {
        request = request.header(name.as_str(), value.as_str());
    }
    let request = request.body(body);
    let (status, text) = http_class::block_on_user_http_local(async move {
        let response = request.send().await.map_err(|e| e.to_string())?;
        let status = response.status().as_u16();
        let text = response.text().await.unwrap_or_default();
        Ok::<_, String>((status, text))
    })
    .map_err(|e| format!("mail POST {shown}: {e}"))?;
    if (200..300).contains(&status) {
        return Ok(());
    }
    let excerpt: String = text.chars().take(300).collect();
    Err(format!(
        "mail POST {shown} returned HTTP {status}: {excerpt}"
    ))
}

/// `__mailer_request_hook()` — the class `request` names, when the `http`
/// method is on; `nil` otherwise. The prelude's `__mail_send` asks first.
fn mailer_request_hook(_args: &[Value]) -> Result<Value, String> {
    Ok(MAILER_CONFIG
        .read(|c| (c.delivery_method == DeliveryMethod::Http).then(|| c.request_hook.clone()))
        .flatten()
        .map(|hook| Value::String(hook.into()))
        .unwrap_or(Value::Null))
}

/// `__mailer_http_request(mail)` — the standard request as a hash the hook can
/// rewrite: `{"url", "headers": {…}, "body": <the envelope hash>}`.
fn mailer_http_request(args: &[Value]) -> Result<Value, String> {
    let Some(Value::Hash(mail)) = args.first() else {
        return Err("__mailer_http_request expects the mail hash".to_string());
    };
    let cfg = MAILER_CONFIG.read(|c| c.clone());
    let (url, headers, body) = standard_request(&cfg, &mail.borrow())?;
    let mut header_pairs = HashPairs::default();
    for (name, value) in headers {
        header_pairs.insert(HashKey::String(name.into()), Value::String(value.into()));
    }
    let mut request = HashPairs::default();
    request.insert(HashKey::String("url".into()), Value::String(url.into()));
    request.insert(
        HashKey::String("headers".into()),
        Value::Hash(Rc::new(RefCell::new(header_pairs))),
    );
    request.insert(
        HashKey::String("body".into()),
        crate::interpreter::builtins::model::crud::json_to_value(&body),
    );
    Ok(Value::Hash(Rc::new(RefCell::new(request))))
}

/// `__mailer_http_send(mail, request)` — send what the hook returned:
/// `{"url", "headers"?, "body"}`, a hash or array body sent as JSON, a string
/// as is. Recorded in the dev inbox like any delivery.
fn mailer_http_send(args: &[Value]) -> Result<Value, String> {
    let (Some(Value::Hash(mail)), Some(request)) = (args.first(), args.get(1)) else {
        return Err("__mailer_http_send expects the mail and the request".to_string());
    };
    let Value::Hash(request) = request else {
        return Err(format!(
            "the mail request hook must return a hash {{\"url\", \"headers\", \"body\"}}, got {}",
            request.type_name()
        ));
    };
    let request = request.borrow();
    let url = hash_get(&request, "url")
        .and_then(|v| as_string(&v))
        .filter(|url| !url.trim().is_empty())
        .ok_or("the mail request hook returned no url")?;
    let mut headers = Vec::new();
    if let Some(Value::Hash(h)) = request.get(&HashKey::String("headers".into())) {
        for (k, v) in h.borrow().iter() {
            if let (HashKey::String(name), Some(value)) = (k, as_string(v)) {
                headers.push((name.to_string(), value));
            }
        }
    }
    let body = match request.get(&HashKey::String("body".into())) {
        Some(Value::String(s)) => s.to_string(),
        Some(other @ (Value::Hash(_) | Value::Array(_))) => {
            crate::interpreter::value::value_to_json(other).map(|json| json.to_string())?
        }
        Some(Value::Null) | None => String::new(),
        Some(other) => {
            return Err(format!(
                "the mail request body must be a hash or a string, got {}",
                other.type_name()
            ))
        }
    };
    let delivered = finish_delivery(&mail.borrow(), send_http(&url, &headers, body));
    if delivered.is_ok() {
        crate::interpreter::builtins::model::crud::mark_durable_effect();
    }
    delivered
}

/// Send a plain operator mail from Rust (the notifier), through the same
/// transport, delivery method and dev inbox as `Mailer.deliver`. `from` falls
/// back to `SOLI_SMTP_FROM`.
pub(crate) fn send_operator_mail(
    to: &[String],
    from: Option<&str>,
    subject: &str,
    text_body: &str,
    html_body: &str,
) -> Result<(), String> {
    let from = from
        .map(str::to_string)
        .or_else(|| MAILER_CONFIG.read(|c| c.from.clone()))
        .ok_or_else(|| "no sender: set SOLI_NOTIFY_FROM or SOLI_SMTP_FROM".to_string())?;
    let mut mail = HashPairs::default();
    let mut put = |key: &str, value: Value| {
        mail.insert(HashKey::String(key.into()), value);
    };
    put("from", Value::String(from.into()));
    put(
        "to",
        Value::Array(Rc::new(RefCell::new(
            to.iter().map(|a| Value::String(a.clone().into())).collect(),
        ))),
    );
    put("subject", Value::String(subject.into()));
    // `text` / `html`, the keys `build_mime` reads: `text_body` / `html_body`
    // were sent as nothing, and every operator mail went out with no body.
    put("text", Value::String(text_body.into()));
    put("html", Value::String(html_body.into()));
    // The framework's own mail (an error notification), not the handler's:
    // it does not arm the durable-write tripwire.
    deliver_mail(&[Value::Hash(Rc::new(RefCell::new(mail)))]).map(|_| ())
}

/// `__mailer_deliveries()` — captured mail in test mode (newest last).
fn mailer_deliveries(_args: &[Value]) -> Result<Value, String> {
    let list = DELIVERIES.with(|d| d.borrow().clone());
    Ok(Value::Array(Rc::new(RefCell::new(list))))
}

/// `__mailer_clear_deliveries()` — reset the test capture buffer.
fn mailer_clear_deliveries(_args: &[Value]) -> Result<Value, String> {
    DELIVERIES.with(|d| d.borrow_mut().clear());
    Ok(Value::Null)
}

/// `__mail_render(mailer_instance, opts_hash)` — resolve the convention view,
/// render it with the mailer's instance variables, and return the rendered
/// mail hash ready for delivery.
fn mail_render(args: &[Value]) -> Result<Value, String> {
    let inst = match args.first() {
        Some(Value::Instance(inst)) => inst.clone(),
        _ => return Err("__mail_render must be called with a mailer instance".to_string()),
    };
    let opts = match args.get(1) {
        Some(Value::Hash(h)) => h.borrow().clone(),
        _ => HashPairs::default(),
    };

    // Build the locals hash from the mailer's instance variables (skip the
    // framework-internal `_`-prefixed fields, e.g. `__action`).
    let (class_name, action, data) = {
        let inst_ref = inst.borrow();
        let class_name = inst_ref.class.name.clone();
        let action = inst_ref
            .get("__action")
            .and_then(|v| as_string(&v))
            .unwrap_or_default();
        let mut data: HashPairs = HashPairs::default();
        for (name, value) in inst_ref.fields.iter() {
            if !name.starts_with('_') {
                data.insert(HashKey::String(name.clone()), value.clone());
            }
        }
        (class_name, action, data)
    };

    let mailer_snake = class_name_to_snake(&class_name);
    let template = hash_get(&opts, "template")
        .and_then(|v| as_string(&v))
        .unwrap_or_else(|| format!("{mailer_snake}/{action}"));

    let data_value = Value::Hash(Rc::new(RefCell::new(data.clone())));

    // HTML body: explicit `html:` wins, else render the convention view. Mail
    // leaves the process, so the dev bar's marker comments are suppressed —
    // otherwise a `--dev` server ships `<!--solidev:view:…-->` to recipients.
    let html = match hash_get(&opts, "html").and_then(|v| as_string(&v)) {
        Some(html) => Some(html),
        None => {
            let cache = crate::interpreter::builtins::template::get_template_cache()?;
            Some(
                crate::template::without_dev_markers(|| {
                    cache.render(&template, &data_value, Some(None))
                })
                .map_err(|e| format!("failed to render mailer view `{template}`: {e}"))?,
            )
        }
    };

    // Text body: explicit `text:` wins, else auto-render a `<template>.text.slv`
    // companion view when present. Best-effort: if the template cache isn't
    // initialized (e.g. a plain script), skip the text part instead of erroring.
    let text = match hash_get(&opts, "text").and_then(|v| as_string(&v)) {
        Some(text) => Some(text),
        None => match crate::interpreter::builtins::template::get_template_cache() {
            Ok(cache) => {
                let text_view = cache.views_dir().join(format!("{template}.text.slv"));
                if text_view.exists() {
                    let text_template = format!("{template}.text");
                    Some(
                        crate::template::without_dev_markers(|| {
                            cache.render(&text_template, &data_value, Some(None))
                        })
                        .map_err(|e| {
                            format!("failed to render mailer text view `{text_template}`: {e}")
                        })?,
                    )
                } else {
                    None
                }
            }
            Err(_) => None,
        },
    };

    // Assemble the rendered mail hash.
    let cfg_from = MAILER_CONFIG.read(|c| c.from.clone());
    let from = hash_get(&opts, "from")
        .and_then(|v| as_string(&v))
        .or(cfg_from);

    let mut out: HashPairs = HashPairs::default();
    // Carry recipient/header fields straight through; `to`/`cc`/`bcc` keep
    // their string-or-array shape for as_address_list to normalize at send.
    for key in ["to", "cc", "bcc", "reply_to", "subject", "attachments"] {
        if let Some(v) = opts.get(&HashKey::String(key.into())) {
            if !matches!(v, Value::Null) {
                out.insert(HashKey::String(key.into()), v.clone());
            }
        }
    }
    if let Some(html) = html {
        out.insert(HashKey::String("html".into()), Value::String(html.into()));
    }
    if let Some(text) = text {
        out.insert(HashKey::String("text".into()), Value::String(text.into()));
    }
    out.insert(
        HashKey::String("from".into()),
        from.map(|f| Value::String(f.into())).unwrap_or(Value::Null),
    );

    Ok(Value::Hash(Rc::new(RefCell::new(out))))
}

/// `UserMailer` → `user_mailer`. Shared with the view-path convention.
fn class_name_to_snake(name: &str) -> String {
    let mut out = String::with_capacity(name.len() + 4);
    for (i, ch) in name.chars().enumerate() {
        if ch.is_uppercase() && i > 0 {
            out.push('_');
        }
        out.extend(ch.to_lowercase());
    }
    out
}

// ---------------------------------------------------------------------------
// Registration + prelude
// ---------------------------------------------------------------------------

/// Signature of a native mailer builtin.
type MailerBuiltin = fn(&[Value]) -> Result<Value, String>;

/// Register the native mailer builtins. The user-facing `Mailer`/`Message`
/// classes are defined by [`MAILER_PRELUDE`], loaded into top-level
/// interpreters via [`ensure_prelude`].
pub fn register_mailer_builtins(env: &mut Environment) {
    let defs: [(&str, Option<usize>, MailerBuiltin); 10] = [
        ("__mailer_configure", Some(1), mailer_configure),
        ("__mailer_deliver", Some(1), mailer_deliver),
        ("__mailer_request_hook", Some(0), mailer_request_hook),
        ("__mailer_http_request", Some(1), mailer_http_request),
        ("__mailer_http_send", Some(2), mailer_http_send),
        ("__mailer_deliveries", Some(0), mailer_deliveries),
        (
            "__mailer_clear_deliveries",
            Some(0),
            mailer_clear_deliveries,
        ),
        ("__mail_render", Some(2), mail_render),
        ("__mail_enqueue", Some(2), mail_enqueue),
        ("__mailer_invoke", Some(3), mail_invoke),
    ];
    for (name, arity, func) in defs {
        env.define(
            name.to_string(),
            Value::NativeFunction(NativeFunction::new(name, arity, func)),
        );
    }
}

/// `__mail_enqueue(mail_hash, queue)` — schedule background delivery.
///
/// In `test`/`logger` mode this delivers synchronously (so tests see it in
/// `Mailer.deliveries()` without standing up a queue). In `smtp` mode it
/// enqueues a `__MailDelivery` job for the job engine to run; if the queue is
/// unavailable it logs and falls back to sending synchronously so mail is never
/// silently dropped.
pub(crate) fn mail_enqueue(args: &[Value]) -> Result<Value, String> {
    let mail = args.first().cloned().unwrap_or(Value::Null);
    let method = MAILER_CONFIG.read(|c| c.delivery_method);

    // `nil` tells the prelude's `deliver_later` to send now, through
    // `__mail_send` — so a `request` hook applies to that path too.
    if matches!(method, DeliveryMethod::Test | DeliveryMethod::Logger) {
        return Ok(Value::Null);
    }

    let mut enqueue_args = vec![Value::String("__MailDelivery".into()), mail.clone()];
    if let Some(queue) = args.get(1) {
        if !matches!(queue, Value::Null) {
            enqueue_args.push(queue.clone());
        }
    }
    match crate::interpreter::builtins::jobs::enqueue(&enqueue_args) {
        Ok(id) => Ok(id),
        Err(e) => {
            eprintln!("[mailer] deliver_later: queue unavailable ({e}); sending synchronously");
            Ok(Value::Null)
        }
    }
}

/// `__mailer_invoke(mailer, action_name, args_array)` — call the mailer's
/// instance method `action_name` with the array's elements as positional
/// arguments, returning the `Message` it builds. This is how
/// `Mailer.method_missing` forwards an arbitrary arity to the action (Soli has
/// no call-site spread). Missing parameters bind to null, so mailer actions
/// should not rely on default parameter values.
pub(crate) fn mail_invoke(args: &[Value]) -> Result<Value, String> {
    let inst = match args.first() {
        Some(Value::Instance(i)) => i.clone(),
        _ => return Err("__mailer_invoke expects a mailer instance".to_string()),
    };
    let action = args
        .get(1)
        .and_then(as_string)
        .ok_or_else(|| "__mailer_invoke expects an action name".to_string())?;
    let mut call_args: Vec<Value> = match args.get(2) {
        Some(Value::Array(a)) => a.borrow().clone(),
        _ => Vec::new(),
    };

    // A mailer the VM loaded: its action is bytecode.
    let class = inst.borrow().class.clone();
    if let Some((closure, defining)) = class.find_vm_method_first(&action) {
        while call_args.len() < closure.proto.param_names.len() {
            call_args.push(Value::Null);
        }
        return crate::vm::ambient::call_method(closure, defining, inst, call_args)
            .map_err(|e| e.to_string());
    }
    let method = class.find_method(&action);
    let method = method.ok_or_else(|| format!("mailer action '{action}' is not defined"))?;

    while call_args.len() < method.params.len() {
        call_args.push(Value::Null);
    }

    // In a worker, on a pooled VM, as the class that declares it.
    if let Some(closure) = crate::vm::ambient::method_closure(&method) {
        let class = inst.borrow().class.clone();
        let defining = match class.find_instance_method_level(&action) {
            Some((_, defining)) => defining,
            None => class,
        };
        return crate::vm::ambient::call_method(closure, defining, inst, call_args)
            .map_err(|e| e.to_string());
    }
    // The action runs in its own closure's environment; the interpreter only
    // carries the call (no builtins registry rebuilt per email).
    let mut interpreter = crate::interpreter::Interpreter::for_bound_body();
    interpreter
        .call_function_with_this(&method, Some(Value::Instance(inst.clone())), call_args)
        .map_err(|e| e.to_string())
}

/// The Soli-level `Mailer` and `Message` classes. Loaded once into each
/// top-level interpreter (before any `app/mailers/*.sl`). `mail` is a Soli
/// method so it can accept named arguments (native functions can't).
pub const MAILER_PRELUDE: &str = r#"
class Mailer {
  static def configure(opts) { return __mailer_configure(opts); }
  static def deliver(mail) { return __mail_send(mail); }
  static def deliveries() { return __mailer_deliveries(); }
  static def clear_deliveries() { return __mailer_clear_deliveries(); }

  static def method_missing(action, args) {
    # `args` is the Array of call arguments (Ruby-style class method_missing).
    let mailer = this.new();
    mailer.__action = action;
    return __mailer_invoke(mailer, action, args);
  }

  def mail(to, subject, html = null, text = null, cc = null, bcc = null, reply_to = null, sender = null, attachments = null, template = null) {
    let rendered = __mail_render(this, {
      "to": to, "subject": subject, "html": html, "text": text,
      "cc": cc, "bcc": bcc, "reply_to": reply_to, "from": sender,
      "attachments": attachments, "template": template
    });
    # `Message.new({...})` mass-assigns the hash's keys as fields, so wrap the
    # rendered mail under `data` to land it in a single `@data` field.
    return Message.new({ "data": rendered });
  }
}

class Message {
  def deliver_now() { return __mail_send(@data); }
  def deliver_later(queue = null) {
    let id = __mail_enqueue(@data, queue);
    if (id == null) { return __mail_send(@data); }
    return id;
  }
  def to_h() { return @data; }

  # Attach a text payload. Chainable: returns this.
  def attach(filename, content, content_type = null) {
    return this.__add_attachment({
      "filename": filename, "content": content,
      "content_type": content_type ?? "text/plain"
    });
  }

  # Attach binary content provided as a base64 string. Chainable.
  def attach_base64(filename, base64, content_type = null) {
    return this.__add_attachment({
      "filename": filename, "base64": base64,
      "content_type": content_type ?? "application/octet-stream"
    });
  }

  def __add_attachment(att) {
    if @data["attachments"].nil? { @data["attachments"] = []; }
    @data["attachments"].push(att);
    return this;
  }
}

# Background-delivery job target. `deliver_later` enqueues this class; the Job
# queue worker POSTs back to /_jobs/run/__MailDelivery, which calls perform.
class __MailDelivery {
  static def perform(args) { return __mail_send(args); }
}

# Every delivery goes through here. With the http method and a `request` hook
# (`Mailer.configure({"request": "MailRequest"})`), the app's class rewrites
# the standard request for its provider before it is sent.
def __mail_send(mail) {
  let hook = __mailer_request_hook();
  if (hook == null) { return __mailer_deliver(mail); }
  let klass = const_get(hook);
  if (klass == null) {
    throw "Mailer: the request hook class " + hook + " is not defined (Mailer.configure request)";
  }
  let request = klass.request(mail, __mailer_http_request(mail));
  return __mailer_http_send(mail, request);
}
"#;

static MAILER_PROGRAM: std::sync::OnceLock<Result<crate::ast::Program, String>> =
    std::sync::OnceLock::new();

pub(crate) fn mailer_program() -> Result<&'static crate::ast::Program, String> {
    MAILER_PROGRAM
        .get_or_init(|| {
            let tokens = crate::lexer::Scanner::new(MAILER_PRELUDE)
                .scan_tokens()
                .map_err(|e| format!("mailer prelude lex error: {e}"))?;
            crate::parser::Parser::new(tokens)
                .parse()
                .map_err(|e| format!("mailer prelude parse error: {e}"))
        })
        .as_ref()
        .map_err(|e| e.clone())
}

/// Define the `Mailer`/`Message` prelude classes in `interpreter` if not
/// already present. Idempotent and cheap to re-call (one env lookup).
pub fn ensure_prelude(interpreter: &mut crate::interpreter::Interpreter) {
    if interpreter.global_env().borrow().get("Mailer").is_some() {
        return;
    }
    let program = match mailer_program() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{e}");
            return;
        }
    };
    if let Err(e) = crate::serve::app_loader::load_on_vm(
        interpreter,
        program,
        std::path::Path::new("<mailer prelude>"),
    ) {
        eprintln!("mailer prelude execute error: {e}");
        return;
    }

    // Register __MailDelivery in the mode-independent job registry so the
    // /_jobs/run/:name callback can dispatch background mail delivery.
    if let Some(class) = interpreter.global_env().borrow().get("__MailDelivery") {
        crate::interpreter::builtins::jobs::register_job_class_in_registry("__MailDelivery", class);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_operator_mail_carries_its_body() {
        MAILER_CONFIG.write(|c| c.delivery_method = DeliveryMethod::Test);
        DELIVERIES.with(|d| d.borrow_mut().clear());
        send_operator_mail(
            &["ops@example.com".to_string()],
            Some("app@example.com"),
            "Error in /checkout",
            "the text",
            "<p>the html</p>",
        )
        .unwrap();
        let sent = DELIVERIES.with(|d| d.borrow().last().cloned()).unwrap();
        let Value::Hash(mail) = sent else {
            panic!("a hash")
        };
        let mail = mail.borrow();
        assert_eq!(
            hash_get(&mail, "text")
                .and_then(|v| as_string(&v))
                .as_deref(),
            Some("the text")
        );
        assert_eq!(
            hash_get(&mail, "html")
                .and_then(|v| as_string(&v))
                .as_deref(),
            Some("<p>the html</p>")
        );
        let mime = build_mime(&mail).unwrap();
        assert!(mime.contains("the text"), "{mime}");
        MAILER_CONFIG.write(|c| c.delivery_method = DeliveryMethod::Smtp);
    }

    #[test]
    fn parses_plain_and_display_addresses() {
        assert_eq!(parse_address("a@b.com"), (None, "a@b.com".to_string()));
        assert_eq!(
            parse_address("Alice <alice@example.com>"),
            (Some("Alice".to_string()), "alice@example.com".to_string())
        );
        assert_eq!(envelope_address("Bob <bob@x.io>"), "bob@x.io");
    }

    fn pairs(items: &[(&str, Value)]) -> HashPairs {
        let mut h = HashPairs::default();
        for (k, v) in items {
            h.insert(HashKey::String((*k).into()), v.clone());
        }
        h
    }

    #[test]
    fn three_faces_of_one_message() {
        let alts = Value::Array(Rc::new(RefCell::new(vec![Value::Hash(Rc::new(
            RefCell::new(pairs(&[
                ("content_type", Value::String("text/markdown".into())),
                ("body", Value::String("# Hi\n\n- one".into())),
            ])),
        ))])));
        let mail = pairs(&[
            ("from", Value::String("me@b.com".into())),
            ("to", Value::String("you@d.com".into())),
            ("subject", Value::String("three".into())),
            ("text", Value::String("Hi\n\n- one".into())),
            ("html", Value::String("<h1>Hi</h1>".into())),
            ("alternatives", alts),
        ]);
        let mime = build_mime(&mail).expect("built");
        assert!(mime.contains("multipart/alternative"), "{mime}");
        // Least rich first: a reader shows the last part it understands.
        let plain = mime.find("text/plain").expect("a plain part");
        let md = mime.find("text/markdown").expect("a markdown part");
        let html = mime.find("text/html").expect("an html part");
        assert!(plain < md && md < html, "wrong order: {mime}");
    }

    #[test]
    fn an_attachment_still_rides_beside_three_faces() {
        let alts = Value::Array(Rc::new(RefCell::new(vec![Value::Hash(Rc::new(
            RefCell::new(pairs(&[
                ("content_type", Value::String("text/markdown".into())),
                ("body", Value::String("hi".into())),
            ])),
        ))])));
        let att = Value::Array(Rc::new(RefCell::new(vec![Value::Hash(Rc::new(
            RefCell::new(pairs(&[
                ("filename", Value::String("note.txt".into())),
                ("content_type", Value::String("text/plain".into())),
                ("content", Value::String("a note".into())),
            ])),
        ))])));
        let mail = pairs(&[
            ("from", Value::String("me@b.com".into())),
            ("to", Value::String("you@d.com".into())),
            ("text", Value::String("hi".into())),
            ("alternatives", alts),
            ("attachments", att),
        ]);
        let mime = build_mime(&mail).expect("built");
        assert!(mime.contains("multipart/mixed"), "{mime}");
        assert!(mime.contains("multipart/alternative"), "{mime}");
        assert!(mime.contains("note.txt"), "{mime}");
    }

    #[test]
    fn a_named_recipient_is_one_address_not_two() {
        let mail = pairs(&[
            ("from", Value::String("Me <me@b.com>".into())),
            ("to", Value::String("Ana Vieira <ana@fieldnotes.co>".into())),
            ("subject", Value::String("hi".into())),
            ("text", Value::String("hi".into())),
        ]);
        let mime = build_mime(&mail).expect("built");
        // The crate quotes a display name, which is its business; what this
        // is about is that the address is not inside another one.
        assert!(mime.contains("<ana@fieldnotes.co>"), "{mime}");
        assert!(mime.contains("Ana Vieira"), "{mime}");
        assert!(!mime.contains("<Ana Vieira <"), "{mime}");
    }

    #[test]
    fn extra_headers_are_written_and_injection_is_refused() {
        let threading = Value::Hash(Rc::new(RefCell::new(pairs(&[(
            "In-Reply-To",
            Value::String("<one@mail>".into()),
        )]))));
        let mail = pairs(&[
            ("from", Value::String("a@b.com".into())),
            ("to", Value::String("c@d.com".into())),
            ("subject", Value::String("Re: hello".into())),
            ("text", Value::String("hi".into())),
            ("headers", threading),
        ]);
        let mime = build_mime(&mail).expect("built");
        assert!(mime.contains("In-Reply-To: <one@mail>"), "{mime}");

        // Both halves of a header line come from the application here, so
        // both are guarded: a value carrying CRLF is a second header.
        let smuggled = Value::Hash(Rc::new(RefCell::new(pairs(&[(
            "X-Note",
            Value::String("one\r\nBcc: sneak@x.io".into()),
        )]))));
        let bad = pairs(&[
            ("from", Value::String("a@b.com".into())),
            ("to", Value::String("c@d.com".into())),
            ("headers", smuggled),
        ]);
        assert!(build_mime(&bad).is_err());
    }

    #[test]
    fn snake_cases_mailer_class_names() {
        assert_eq!(class_name_to_snake("UserMailer"), "user_mailer");
        assert_eq!(
            class_name_to_snake("OrderReceiptMailer"),
            "order_receipt_mailer"
        );
    }

    #[test]
    fn builds_mime_with_html_and_subject() {
        let mut mail: HashPairs = HashPairs::default();
        mail.insert(
            HashKey::String("from".into()),
            Value::String("from@x.io".into()),
        );
        mail.insert(
            HashKey::String("to".into()),
            Value::String("to@x.io".into()),
        );
        mail.insert(
            HashKey::String("subject".into()),
            Value::String("Hi".into()),
        );
        mail.insert(
            HashKey::String("html".into()),
            Value::String("<b>Hi</b>".into()),
        );
        let mime = build_mime(&mail).unwrap();
        assert!(mime.contains("Subject: Hi"));
        assert!(mime.contains("to@x.io"));
    }
}

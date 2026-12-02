//! Servers that fail, for the tests that check what a program hears of it.
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// What the server does with a connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    /// Close before reading anything.
    Reset,
    /// Read the request, close without an answer.
    Close,
    /// Bytes of no protocol.
    Garbage,
    /// HTTP 500 with a JSON error.
    Status500,
    /// HTTP 503 with a proxy's page.
    Html503,
    /// HTTP 200 announcing more than it sends.
    Cut,
    /// HTTP 200 whose JSON stops in the middle.
    HalfJson,
    /// HTTP 200 with a page: a proxy, a captive portal.
    Html200,
    /// HTTP 200 without a body.
    Empty,
    /// Read the request, never answer.
    Hang,
}

/// A page of another program, answered in place of the service's JSON.
const PAGE: &str = "<html><body>It works!</body></html>";
/// The start of what SoliDB answers a query with.
const HALF: &str = r#"{"result":[{"_key":"k","_id":"c/k","name":"a"},{"_key":"#;

fn response(status: &str, kind: &str, body: &str, announced: usize) -> Vec<u8> {
    format!(
        "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {announced}\r\n\
         Connection: close\r\n\r\n{body}"
    )
    .into_bytes()
}

impl Fault {
    fn answer(self) -> Option<Vec<u8>> {
        let json = "application/json";
        Some(match self {
            Fault::Reset | Fault::Close | Fault::Hang => return None,
            Fault::Garbage => b"\x00\x01\x02 nothing that parses\r\n\r\n".to_vec(),
            Fault::Status500 => {
                let body = r#"{"error":"internal","message":"disk failure"}"#;
                response("500 Internal Server Error", json, body, body.len())
            }
            Fault::Html503 => response("503 Service Unavailable", "text/html", PAGE, PAGE.len()),
            Fault::Cut => response("200 OK", json, HALF, HALF.len() + 500),
            Fault::HalfJson => response("200 OK", json, HALF, HALF.len()),
            Fault::Html200 => response("200 OK", "text/html", PAGE, PAGE.len()),
            Fault::Empty => response("200 OK", json, "", 0),
        })
    }
}

/// Read one request: the head, and the body its length announces. A protocol
/// that is not HTTP stops at a pause.
fn read_request(stream: &mut TcpStream) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_millis(300)))?;
    let mut seen = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => return Ok(()),
            Ok(n) => seen.extend_from_slice(&chunk[..n]),
            // A pause: the request is all there.
            Err(_) => return Ok(()),
        }
        let text = String::from_utf8_lossy(&seen).to_ascii_lowercase();
        if let Some(head) = text.find("\r\n\r\n") {
            let length = text
                .split("content-length:")
                .nth(1)
                .and_then(|rest| rest.split("\r\n").next())
                .and_then(|n| n.trim().parse::<usize>().ok())
                .unwrap_or(0);
            if seen.len() >= head + 4 + length {
                return Ok(());
            }
        }
    }
}

pub struct FaultServer {
    pub port: u16,
    connections: Arc<AtomicUsize>,
}

impl FaultServer {
    /// A server that fails the same way for every connection. It lives as long
    /// as the test process.
    pub fn start(fault: Fault) -> std::io::Result<Self> {
        Self::answering(move |stream| {
            if fault == Fault::Reset {
                return;
            }
            if read_request(stream).is_err() {
                return;
            }
            if let Some(answer) = fault.answer() {
                // ignored: a client that left early is what some calls do
                let _ = stream.write_all(&answer);
            }
            if fault == Fault::Hang {
                std::thread::sleep(Duration::from_secs(120));
            }
        })
    }

    /// A server that does `serve` with each connection, then closes it.
    pub fn answering(
        serve: impl Fn(&mut TcpStream) + Send + Sync + 'static,
    ) -> std::io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let port = listener.local_addr()?.port();
        let connections = Arc::new(AtomicUsize::new(0));
        let counted = connections.clone();
        let serve = Arc::new(serve);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                counted.fetch_add(1, Ordering::SeqCst);
                let serve = serve.clone();
                std::thread::spawn(move || {
                    let mut stream = stream;
                    serve(&mut stream);
                    // ignored: the peer may have closed first
                    let _ = stream.shutdown(Shutdown::Both);
                });
            }
        });
        Ok(Self { port, connections })
    }

    /// How many connections arrived: a call that never reached the server
    /// tests nothing.
    pub fn connections(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }
}

/// The commands of a SoliKV the cache uses, on a map.
#[allow(dead_code)] // each test binary uses its part of this module
pub fn small_solikv() -> std::io::Result<FaultServer> {
    use std::collections::HashMap;
    use std::io::{BufRead, BufReader};
    use std::sync::Mutex;
    let store: Arc<Mutex<HashMap<String, String>>> = Arc::default();
    FaultServer::answering(move |stream| {
        let serve = |stream: &mut TcpStream| -> std::io::Result<()> {
            let mut reader = BufReader::new(stream.try_clone()?);
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line)? == 0 {
                    return Ok(());
                }
                let count: usize = line.trim().trim_start_matches('*').parse().unwrap_or(0);
                let mut words = Vec::new();
                for _ in 0..count {
                    let mut size = String::new();
                    reader.read_line(&mut size)?;
                    let size: usize = size.trim().trim_start_matches('$').parse().unwrap_or(0);
                    let mut word = vec![0u8; size + 2];
                    reader.read_exact(&mut word)?;
                    word.truncate(size);
                    words.push(String::from_utf8_lossy(&word).into_owned());
                }
                let mut store = store.lock().unwrap_or_else(|e| e.into_inner());
                let words: Vec<&str> = words.iter().map(String::as_str).collect();
                let answer = match words.as_slice() {
                    ["GET", key] => match store.get(*key) {
                        Some(value) => format!("${}\r\n{value}\r\n", value.len()),
                        None => "$-1\r\n".to_string(),
                    },
                    ["SET", key, value, ..] => {
                        store.insert(key.to_string(), value.to_string());
                        "+OK\r\n".to_string()
                    }
                    ["EXISTS", key] => format!(":{}\r\n", usize::from(store.contains_key(*key))),
                    other => format!("-ERR not here: {other:?}\r\n"),
                };
                stream.write_all(answer.as_bytes())?;
            }
        };
        // ignored: the client went away
        let _ = serve(stream);
    })
}

//! `soli serve --dev --inspect`: the debug adapter on a loopback TCP port, so
//! an editor can attach to a running server, set breakpoints in its
//! controllers, models and views' code, and stop a request there.
//!
//! One editor at a time. It must `attach` with the dev token (the secret the
//! dev error page's REPL already requires), compared in constant time; until
//! then nothing stops. When it disconnects, its breakpoints go, a stopped
//! request resumes, and the server carries on.

use std::io::BufReader;
use std::net::{SocketAddr, TcpListener};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::{read_message, send_stopped, Adapter, Wire};
use crate::debug::session::{self, Command, Event};

static ADDRESS: std::sync::OnceLock<SocketAddr> = std::sync::OnceLock::new();

/// Only the inspector started by this process can be used by the web console.
pub(crate) fn inspector_address() -> Option<SocketAddr> {
    ADDRESS.get().copied()
}

/// How long a connection may take to say something before it has attached.
const ATTACH_TIMEOUT: Duration = Duration::from_secs(10);

/// Compare two secrets without leaking where they differ.
pub(super) fn constant_time_eq(left: &str, right: &str) -> bool {
    if left.len() != right.len() || right.is_empty() {
        return false;
    }
    left.bytes()
        .zip(right.bytes())
        .fold(0u8, |diff, (a, b)| diff | (a ^ b))
        == 0
}

/// Open the debugging session and listen for an editor on `addr` (a
/// loopback address). Returns the address bound. Call before the workers
/// start, so they compile their code with the debugger's stop markers.
pub fn start_inspector(addr: &str, token: String) -> Result<SocketAddr, String> {
    let wanted: SocketAddr = addr
        .parse()
        .map_err(|_| format!("--inspect: {addr} is not an address (127.0.0.1:9229)"))?;
    if !wanted.ip().is_loopback() {
        return Err(format!(
            "--inspect binds a loopback address only, not {}: attaching is running code in the server",
            wanted.ip()
        ));
    }
    let listener = TcpListener::bind(wanted)
        .map_err(|e| format!("--inspect: cannot listen on {addr}: {e}"))?;
    let bound = listener.local_addr().map_err(|e| e.to_string())?;
    let (commands, events) = session::open()?;

    let current: Arc<Mutex<Option<Wire>>> = Arc::new(Mutex::new(None));
    let stopped = Arc::new(AtomicBool::new(false));
    {
        let current = current.clone();
        let stopped = stopped.clone();
        let resume = commands.clone();
        std::thread::Builder::new()
            .name("soli-inspect-events".into())
            .spawn(move || {
                for event in events {
                    let active = current.lock().unwrap_or_else(|e| e.into_inner());
                    let wire = active.clone();
                    match event {
                        Event::Stopped {
                            reason,
                            description,
                        } => {
                            // Serialize stop publication with disconnect. An event
                            // queued as the socket closes must not strand a worker.
                            if let Some(wire) = wire.filter(|_| session::client_connected()) {
                                stopped.store(true, Ordering::Release);
                                drop(active);
                                send_stopped(&wire, reason, &description);
                            } else {
                                // ignored: the paused thread is gone, nothing to resume
                                let _ = resume.send(Command::Continue);
                            }
                        }
                        Event::Output { text } => {
                            drop(active);
                            if let Some(wire) = wire {
                                wire.event(
                                    "output",
                                    serde_json::json!({"category": "console", "output": text}),
                                );
                            }
                        }
                        Event::Finished { .. } => {}
                    }
                }
            })
            .map_err(|e| e.to_string())?;
    }

    std::thread::Builder::new()
        .name("soli-inspect".into())
        .spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                let Ok(writer) = stream.try_clone() else {
                    continue;
                };
                // One editor at a time: a connection that says nothing must
                // not keep the next one out. Lifted once it has attached.
                let waits = |limit| match stream.set_read_timeout(limit) {
                    Ok(()) => true,
                    Err(e) => {
                        eprintln!("[inspect] cannot set a read timeout: {e}");
                        false
                    }
                };
                if !waits(Some(ATTACH_TIMEOUT)) {
                    continue;
                }
                let wire = Wire {
                    out: Arc::new(Mutex::new(Box::new(writer))),
                    seq: Arc::new(AtomicI64::new(1)),
                };
                *current.lock().unwrap_or_else(|e| e.into_inner()) = Some(wire.clone());
                let mut attached = false;
                let mut adapter = Adapter::new(wire.clone(), commands.clone(), stopped.clone());
                adapter.inspector_token = Some(token.clone());
                let mut input = BufReader::new(&stream);
                while let Some(request) = read_message(&mut input) {
                    if request["type"] != "request" {
                        continue;
                    }
                    if let Some(result) = adapter.handle(&request) {
                        wire.respond(&request, result);
                    }
                    if adapter.closing {
                        break;
                    }
                    if adapter.authorized && !attached {
                        attached = true;
                        if !waits(None) {
                            break;
                        }
                    }
                }
                // The editor is gone: nothing stops any more, and a request
                // it left stopped goes on.
                *current.lock().unwrap_or_else(|e| e.into_inner()) = None;
                session::set_client_connected(false);
                session::clear_breakpoints();
                if stopped.swap(false, Ordering::AcqRel) {
                    let _ = commands.send(Command::Continue);
                }
            }
        })
        .map_err(|e| e.to_string())?;
    let _ = ADDRESS.set(bound);
    Ok(bound)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The length is read before the token, and used to be allocated as sent.
    #[test]
    fn a_length_or_a_header_no_editor_sends_ends_the_connection() {
        let read = |sent: &str| read_message(&mut sent.as_bytes());
        assert_eq!(
            read("Content-Length: 7\r\n\r\n{\"a\":1}"),
            Some(serde_json::json!({"a": 1}))
        );
        for length in ["18446744073709551615", "9223372036854775807", "16777217"] {
            assert_eq!(read(&format!("Content-Length: {length}\r\n\r\n{{}}")), None);
        }
        // A header line that never ends is not collected without limit.
        let mut endless = std::io::BufReader::new(std::io::repeat(b'a'));
        assert_eq!(read_message(&mut endless), None);
    }

    #[test]
    fn tokens_compare_whole_and_never_empty() {
        assert!(constant_time_eq("abc", "abc"));
        assert!(!constant_time_eq("abd", "abc"));
        assert!(!constant_time_eq("ab", "abc"));
        assert!(!constant_time_eq("", ""));
    }
}

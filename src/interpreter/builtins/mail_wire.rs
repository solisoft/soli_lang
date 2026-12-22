//! The connection under the `Pop3` and `Imap` clients, and what it accepts
//! from the other end.
//!
//! The host is often one a user typed into a "connect your mailbox" form, so
//! the server is not to be trusted with this process: a reply is bounded in
//! size and in time, and a connection whose last reply was not read to its end
//! is never used again: the next command would take what is left of it for its
//! own answer.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// Longest wait for a connection, for the next bytes, or for a write.
const IO_TIMEOUT: Duration = Duration::from_secs(30);

/// Default for [`command_timeout`]: ten minutes, for a mailbox full of
/// photographs on a slow line.
const DEFAULT_COMMAND_SECS: u64 = 600;

const COMMAND_TIMEOUT_ENV: &str = "SOLI_MAIL_COMMAND_TIMEOUT";

/// The time one command and its whole reply may take, in seconds:
/// `SOLI_MAIL_COMMAND_TIMEOUT`. [`IO_TIMEOUT`] starts over with every byte, so
/// on its own a server sending one every 29 seconds held the caller for good.
fn command_timeout() -> Duration {
    Duration::from_secs(env_limit(COMMAND_TIMEOUT_ENV, DEFAULT_COMMAND_SECS))
}

/// A positive number from the environment, else `default`.
pub(crate) fn env_limit(name: &str, default: u64) -> u64 {
    crate::platform::env::var(name)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|n| *n > 0)
        .unwrap_or(default)
}

/// A boxed, owning mail stream: a rustls TLS stream, a plain TCP stream (for
/// local or testing servers), or a test's script.
pub(crate) trait Stream: Read + Write + Send {}
impl<T: Read + Write + Send> Stream for T {}

/// When the command under way must be done, shared between a [`Wire`], which
/// sets it, and the [`TimedTcp`] at the bottom of the same connection.
#[derive(Clone, Default)]
struct Deadline(Arc<Mutex<Option<Instant>>>);

impl Deadline {
    fn set(&self, at: Instant) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(at);
    }

    /// How long the next read or write may block.
    fn next_wait(&self) -> std::io::Result<Duration> {
        let at = *self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(at) = at else {
            return Ok(IO_TIMEOUT);
        };
        let left = at.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                format!("the server took too long to answer ({COMMAND_TIMEOUT_ENV})"),
            ));
        }
        Ok(left.min(IO_TIMEOUT))
    }

    /// A read or write that ran out of time says `Resource temporarily
    /// unavailable`: say which limit it was instead.
    fn explain(&self, error: std::io::Error) -> std::io::Error {
        use std::io::ErrorKind::{TimedOut, WouldBlock};
        if !matches!(error.kind(), TimedOut | WouldBlock) {
            return error;
        }
        match self.next_wait() {
            Err(deadline) => deadline,
            Ok(_) => std::io::Error::new(
                TimedOut,
                format!(
                    "nothing from the server for {} seconds",
                    IO_TIMEOUT.as_secs()
                ),
            ),
        }
    }
}

/// The socket, holding every read and write to the deadline. It sits below
/// TLS: rustls reads as often as it needs for one record, and a check above it
/// would only run between records.
pub(crate) struct TimedTcp {
    tcp: TcpStream,
    deadline: Deadline,
}

impl Read for TimedTcp {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.tcp
            .set_read_timeout(Some(self.deadline.next_wait()?))?;
        self.tcp.read(buf).map_err(|e| self.deadline.explain(e))
    }
}

impl Write for TimedTcp {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.tcp
            .set_write_timeout(Some(self.deadline.next_wait()?))?;
        self.tcp.write(buf).map_err(|e| self.deadline.explain(e))
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.tcp.flush()
    }
}

/// How large a reply may be, and how its size is counted.
#[derive(Clone, Copy)]
pub(crate) struct Allowance {
    /// `POP3` or `IMAP`, for the errors.
    pub protocol: &'static str,
    /// The variable that raises the limit.
    pub env: &'static str,
    /// The most one reply may add up to.
    pub limit: u64,
    /// What a byte of a line counts for, and what a line counts for on top.
    /// Lines become Soli values, larger than the text they came from: at one
    /// for one, a reply of nothing but short lines fits any limit and fills
    /// memory many times over.
    pub byte_cost: u64,
    pub line_cost: u64,
}

/// A connection to a mail server, read reply by reply.
pub(crate) struct Wire {
    reader: BufReader<Box<dyn Stream>>,
    deadline: Deadline,
    allowance: Allowance,
    /// What is left of `allowance.limit` for the reply being read.
    left: u64,
    broken: bool,
}

impl Wire {
    /// Speak over `stream`. `allowance` holds until the first [`send`](Self::send).
    pub(crate) fn over(stream: Box<dyn Stream>, allowance: Allowance) -> Wire {
        Wire {
            reader: BufReader::new(stream),
            deadline: Deadline::default(),
            left: allowance.limit,
            allowance,
            broken: false,
        }
    }

    /// Dial the first of `addrs` that answers and wrap the socket, in TLS for
    /// instance, with `wrap`.
    pub(crate) fn dial(
        addrs: &[std::net::SocketAddr],
        allowance: Allowance,
        wrap: impl FnOnce(TimedTcp) -> Result<Box<dyn Stream>, String>,
    ) -> Result<Wire, String> {
        let mut last_error = "no address".to_string();
        for addr in addrs {
            match TcpStream::connect_timeout(addr, IO_TIMEOUT) {
                Ok(tcp) => {
                    let deadline = Deadline::default();
                    deadline.set(Instant::now() + command_timeout());
                    let timed = TimedTcp {
                        tcp,
                        deadline: deadline.clone(),
                    };
                    let mut wire = Wire::over(wrap(timed)?, allowance);
                    wire.deadline = deadline;
                    return Ok(wire);
                }
                Err(e) => last_error = e.to_string(),
            }
        }
        Err(last_error)
    }

    /// Write a command line (CRLF-terminated) and flush. Its reply has
    /// `allowance` and the command timeout from here.
    pub(crate) fn send(&mut self, line: &str, allowance: Allowance) -> Result<(), String> {
        self.allowance = allowance;
        self.left = allowance.limit;
        self.deadline.set(Instant::now() + command_timeout());
        self.continue_with(line)
    }

    /// Write a line that belongs to the command under way: its allowance and
    /// deadline go on.
    pub(crate) fn continue_with(&mut self, line: &str) -> Result<(), String> {
        let writer = self.reader.get_mut();
        writer
            .write_all(line.as_bytes())
            .and_then(|()| writer.write_all(b"\r\n"))
            .and_then(|()| writer.flush())
            .map_err(|e| self.fail(format!("{} write error: {e}", self.allowance.protocol)))
    }

    /// The next line, its `\r\n` taken off. Bytes, not text: mail travels in
    /// whatever charset its sender chose.
    pub(crate) fn read_line(&mut self) -> Result<Vec<u8>, String> {
        let protocol = self.allowance.protocol;
        self.spend(self.allowance.line_cost)?;
        let mut line = Vec::new();
        loop {
            let buffered = match self.reader.fill_buf() {
                Ok(buffered) => buffered,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(self.fail(format!("{protocol} read error: {e}"))),
            };
            if buffered.is_empty() {
                return Err(self.fail(format!("{protocol} connection closed by server")));
            }
            let end = buffered.iter().position(|b| *b == b'\n');
            let taken = end.map_or(buffered.len(), |at| at + 1);
            line.extend_from_slice(&buffered[..taken]);
            self.reader.consume(taken);
            self.spend((taken as u64).saturating_mul(self.allowance.byte_cost))?;
            if end.is_some() {
                break;
            }
        }
        while matches!(line.last(), Some(b'\r' | b'\n')) {
            line.pop();
        }
        Ok(line)
    }

    /// Exactly `size` bytes. They count one for one.
    pub(crate) fn read_exact(&mut self, size: usize) -> Result<Vec<u8>, String> {
        self.spend(size as u64)?;
        let mut data = vec![0u8; size];
        match self.reader.read_exact(&mut data) {
            Ok(()) => Ok(data),
            Err(e) => {
                let protocol = self.allowance.protocol;
                Err(self.fail(format!("{protocol} read error: {e}")))
            }
        }
    }

    /// Give the connection up: `message` ended a reply before its end. The
    /// message is handed back, to return as the error.
    pub(crate) fn fail(&mut self, message: String) -> String {
        self.broken = true;
        message
    }

    /// Whether what the server sends next may still belong to an old reply.
    pub(crate) fn is_broken(&self) -> bool {
        self.broken
    }

    fn spend(&mut self, cost: u64) -> Result<(), String> {
        match self.left.checked_sub(cost) {
            Some(left) => {
                self.left = left;
                Ok(())
            }
            None => {
                let Allowance {
                    protocol,
                    env,
                    limit,
                    ..
                } = self.allowance;
                Err(self.fail(format!(
                    "{protocol} response exceeds the {limit} byte limit \
                     (raise {env} if this is expected)"
                )))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::net::TcpListener;

    fn allow(limit: u64) -> Allowance {
        Allowance {
            protocol: "TEST",
            env: "SOLI_TEST_LIMIT",
            limit,
            byte_cost: 1,
            line_cost: 0,
        }
    }

    #[test]
    fn a_line_without_an_end_stops_at_the_limit() {
        let endless = std::io::repeat(b'a').take(1 << 30);
        struct ReadOnly<R>(R);
        impl<R: Read> Read for ReadOnly<R> {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                self.0.read(buf)
            }
        }
        impl<R> Write for ReadOnly<R> {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let mut wire = Wire::over(Box::new(ReadOnly(endless)), allow(100_000));
        let error = wire.read_line().expect_err("over the limit");
        assert!(error.contains("SOLI_TEST_LIMIT"), "{error}");
        assert!(wire.is_broken());
    }

    #[test]
    fn short_lines_count_for_what_they_cost() {
        let allowance = Allowance {
            line_cost: 100,
            byte_cost: 8,
            ..allow(500)
        };
        let mut wire = Wire::over(Box::new(Cursor::new(b"a\r\n".repeat(10))), allowance);
        let read = std::iter::from_fn(|| wire.read_line().ok()).count();
        assert_eq!(read, 4, "124 each");
    }

    #[test]
    fn a_reply_that_drips_ends_at_the_deadline() -> std::io::Result<()> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        let server = std::thread::spawn(move || {
            let Ok((mut socket, _)) = listener.accept() else {
                return;
            };
            // Every byte is on time, the line never ends.
            while socket.write_all(b"a").is_ok() {
                std::thread::sleep(Duration::from_millis(20));
            }
        });
        let mut wire = Wire::dial(&[addr], allow(1 << 20), |tcp| Ok(Box::new(tcp)))
            .map_err(std::io::Error::other)?;
        wire.deadline
            .set(Instant::now() + Duration::from_millis(300));
        let started = Instant::now();
        let error = wire.read_line().expect_err("too long");
        assert!(error.contains(COMMAND_TIMEOUT_ENV), "{error}");
        assert!(started.elapsed() < Duration::from_secs(10));
        drop(wire);
        assert!(server.join().is_ok());
        Ok(())
    }
}

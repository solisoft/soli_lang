//! The REPL (`soli` with no argument) driven through a real terminal: what a
//! command prints must be on the screen before anything else is typed, and a
//! block being typed must leave the lines above it alone. Only a terminal shows
//! either, so the test opens a pty and keeps the screen a user would see.
#![cfg(unix)]

use std::error::Error;
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

type TestResult = Result<(), Box<dyn Error>>;

const ROWS: usize = 40;
const COLS: usize = 100;
const DEADLINE: Duration = Duration::from_secs(30);

/// The part of a terminal the REPL uses: printing, moving, clearing, scrolling.
struct Screen {
    rows: Vec<Vec<char>>,
    row: usize,
    col: usize,
    /// An escape sequence that is not complete yet.
    pending: String,
}

impl Screen {
    fn new() -> Self {
        Self {
            rows: vec![vec![' '; COLS]; ROWS],
            row: 0,
            col: 0,
            pending: String::new(),
        }
    }

    fn scroll_up(&mut self) {
        self.rows.remove(0);
        self.rows.push(vec![' '; COLS]);
    }

    /// Take what the REPL wrote; answer what a terminal replies to it.
    fn feed(&mut self, text: &str) -> String {
        let mut reply = String::new();
        for c in text.chars() {
            if !self.pending.is_empty() {
                self.pending.push(c);
                let body = self.pending.trim_start_matches("\x1b[").to_string();
                if self.pending.len() > 2 && c.is_ascii_alphabetic() {
                    self.pending.clear();
                    self.control(&body, c, &mut reply);
                }
                continue;
            }

            match c {
                '\x1b' => self.pending.push(c),
                '\r' => self.col = 0,
                '\n' if self.row + 1 < ROWS => self.row += 1,
                '\n' => self.scroll_up(),
                c => {
                    self.rows[self.row][self.col.min(COLS - 1)] = c;
                    self.col += 1;
                }
            }
        }
        reply
    }

    fn control(&mut self, body: &str, last: char, reply: &mut String) {
        let numbers: Vec<usize> = body
            .trim_end_matches(last)
            .split(';')
            .map(|n| n.parse().unwrap_or(1))
            .collect();
        let first = numbers.first().copied().unwrap_or(1);
        match last {
            'H' => {
                self.row = first.clamp(1, ROWS) - 1;
                self.col = numbers.get(1).copied().unwrap_or(1).clamp(1, COLS) - 1;
            }
            'A' => self.row = self.row.saturating_sub(first),
            'S' => (0..first).for_each(|_| self.scroll_up()),
            'J' => {
                self.rows[self.row][self.col.min(COLS - 1)..].fill(' ');
                self.rows[self.row + 1..]
                    .iter_mut()
                    .for_each(|row| row.fill(' '));
            }
            'K' => self.rows[self.row].fill(' '),
            // "Where is the cursor?" and "What terminal is this?"
            'n' => reply.push_str(&format!("\x1b[{};{}R", self.row + 1, self.col + 1)),
            'c' => reply.push_str("\x1b[?1;2c"),
            // Colors, modes.
            _ => {}
        }
    }

    fn lines(&self) -> Vec<String> {
        let mut lines: Vec<String> = self
            .rows
            .iter()
            .map(|row| row.iter().collect::<String>().trim_end().to_string())
            .collect();
        while lines.last().is_some_and(String::is_empty) {
            lines.pop();
        }
        lines
    }
}

struct Repl {
    child: Child,
    terminal: File,
    output: Receiver<Vec<u8>>,
    screen: Screen,
}

impl Repl {
    fn start(dir: &Path) -> Result<Self, Box<dyn Error>> {
        let (mut ours, mut theirs) = (0, 0);
        let mut size = libc::winsize {
            ws_row: ROWS as u16,
            ws_col: COLS as u16,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: `openpty` fills the two descriptors, and reads the size.
        let opened = unsafe {
            libc::openpty(
                &mut ours,
                &mut theirs,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::addr_of_mut!(size),
            )
        };
        if opened != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        // SAFETY: both are open, and owned by nobody else.
        let (terminal, theirs) = unsafe { (File::from_raw_fd(ours), OwnedFd::from_raw_fd(theirs)) };

        let mut command = Command::new(env!("CARGO_BIN_EXE_soli"));
        command
            .current_dir(dir)
            .env("HOME", dir)
            .env("TERM", "xterm")
            .env("SOLIDB_HOST", "http://127.0.0.1:9")
            .stdin(Stdio::from(theirs.try_clone()?))
            .stdout(Stdio::from(theirs.try_clone()?))
            .stderr(Stdio::from(theirs));
        // SAFETY: two system calls, both allowed between fork and exec. They
        // make the pty the terminal of the child, instead of the one the test
        // was started from.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = command.spawn()?;
        drop(command);

        let (sender, output) = channel();
        let mut reader = terminal.try_clone()?;
        std::thread::spawn(move || {
            let mut buffer = [0u8; 4096];
            while let Ok(read) = reader.read(&mut buffer) {
                if read == 0 || sender.send(buffer[..read].to_vec()).is_err() {
                    break;
                }
            }
        });

        let mut repl = Self {
            child,
            terminal,
            output,
            screen: Screen::new(),
        };
        repl.wait("the first prompt", |lines| {
            lines.last().is_some_and(|line| line == ">>>")
        })?;
        Ok(repl)
    }

    /// Read what the REPL writes for `time`; false once it has gone.
    fn listen(&mut self, time: Duration) -> Result<bool, Box<dyn Error>> {
        match self.output.recv_timeout(time) {
            Ok(bytes) => {
                let reply = self.screen.feed(&String::from_utf8_lossy(&bytes));
                self.terminal.write_all(reply.as_bytes())?;
                Ok(true)
            }
            Err(RecvTimeoutError::Timeout) => Ok(true),
            Err(RecvTimeoutError::Disconnected) => Ok(false),
        }
    }

    fn wait(&mut self, what: &str, done: impl Fn(&[String]) -> bool) -> TestResult {
        let start = Instant::now();
        while !done(&self.screen.lines()) {
            if start.elapsed() > DEADLINE || !self.listen(Duration::from_millis(50))? {
                return Err(format!("no {what}:\n{}", self.screen.lines().join("\n")).into());
            }
        }
        // What comes with it: a line can be on screen before the prompt is.
        let quiet = Instant::now();
        while quiet.elapsed() < Duration::from_millis(150) {
            self.listen(Duration::from_millis(50))?;
        }
        Ok(())
    }

    /// Type a line and Enter, then wait for `expected` to be a line of the screen.
    fn enter(&mut self, line: &str, expected: &str) -> TestResult {
        self.terminal.write_all(format!("{line}\r").as_bytes())?;
        self.wait(&format!("{expected:?} after {line:?}"), |lines| {
            lines.iter().any(|on_screen| on_screen == expected)
        })
    }

    /// The lines on screen from the last one that is `first`.
    fn since(&self, first: &str) -> Vec<String> {
        let lines = self.screen.lines();
        let start = lines.iter().rposition(|line| line == first).unwrap_or(0);
        lines[start..].to_vec()
    }

    fn wait_for_exit(&mut self) -> TestResult {
        let start = Instant::now();
        loop {
            if let Some(status) = self.child.try_wait()? {
                return match status.success() {
                    true => Ok(()),
                    false => Err(format!("the REPL ended with {status}").into()),
                };
            }

            if start.elapsed() > DEADLINE {
                let screen = self.screen.lines().join("\n");
                return Err(format!("the REPL is still there:\n{screen}").into());
            }
            self.listen(Duration::from_millis(20))?;
        }
    }
}

impl Drop for Repl {
    fn drop(&mut self) {
        // ignored: it has usually left by itself
        let _ = self.child.kill();
        // ignored: nothing to do with the status of a killed child
        let _ = self.child.wait();
    }
}

#[test]
fn help_is_shown_as_soon_as_it_is_asked_for() -> TestResult {
    let dir = tempfile::tempdir()?;
    let mut repl = Repl::start(dir.path())?;

    repl.enter(".help", "Soli REPL Commands")?;
    let shown = repl.since(">>> .help");
    assert!(
        shown.iter().any(|line| line.starts_with(".vars ")),
        "{shown:?}"
    );
    assert_eq!(shown.last().map(String::as_str), Some(">>>"), "{shown:?}");

    repl.enter("?", ">>> ?")?;
    let shown = repl.since(">>> ?");
    assert!(
        shown.iter().any(|line| line == "Soli REPL Commands"),
        "{shown:?}"
    );
    Ok(())
}

#[test]
fn the_lists_hold_what_the_session_defined() -> TestResult {
    let dir = tempfile::tempdir()?;
    let mut repl = Repl::start(dir.path())?;

    repl.enter(".vars", "No variables defined.")?;
    repl.enter(".funcs", "No functions defined.")?;
    repl.enter(".classes", "No classes defined.")?;

    repl.enter("total = 5", "=> 5")?;
    repl.enter(
        "const LIMIT = 9; LIMIT + 1",
        ">>> const LIMIT = 9; LIMIT + 1",
    )?;
    for line in ["def greet(n)", "n", "end", "class Shop", "end"] {
        let prompt = if line.contains(' ') { ">>>" } else { "..." };
        repl.enter(line, &format!("{prompt} {line}"))?;
    }

    repl.enter(".vars", "Variables:")?;
    assert_eq!(
        repl.since(">>> .vars"),
        [">>> .vars", "Variables:", "  LIMIT", "  total", ">>>"]
    );
    repl.enter(".funcs", "Functions:")?;
    assert_eq!(
        repl.since(">>> .funcs"),
        [">>> .funcs", "Functions:", "  greet", ">>>"]
    );
    repl.enter(".classes", "Classes:")?;
    assert_eq!(
        repl.since(">>> .classes"),
        [">>> .classes", "Classes:", "  Shop", ">>>"]
    );
    repl.enter(".history", "History:")?;
    let shown = repl.since(">>> .history");
    assert!(
        shown.iter().any(|line| line.ends_with("  total = 5")),
        "{shown:?}"
    );
    repl.enter(".clear", "Environment reset.")?;
    repl.enter(".vars", ">>> .vars")?;
    assert_eq!(
        repl.since(">>> .vars"),
        [">>> .vars", "No variables defined.", ">>>"]
    );
    Ok(())
}

#[test]
fn the_models_of_the_application_are_listed() -> TestResult {
    let dir = tempfile::tempdir()?;
    let models = dir.path().join("app/models");
    std::fs::create_dir_all(&models)?;
    std::fs::write(models.join("post.sl"), "class Post < Model\nend\n")?;
    let mut repl = Repl::start(dir.path())?;

    repl.enter(".classes", "  Post")?;
    Ok(())
}

#[test]
fn an_unknown_command_is_named() -> TestResult {
    let dir = tempfile::tempdir()?;
    let mut repl = Repl::start(dir.path())?;

    repl.enter(
        ".nope 1",
        "Unknown command .nope. Type .help for the list of commands.",
    )?;
    repl.enter("1 + 1", "=> 2")?;
    Ok(())
}

#[test]
fn a_block_leaves_the_lines_above_it_alone() -> TestResult {
    let dir = tempfile::tempdir()?;
    let mut repl = Repl::start(dir.path())?;

    repl.enter("40 + 2", "=> 42")?;
    let above = repl.screen.lines();
    let above = &above[..above.len() - 1];

    repl.enter("if true", "...")?;
    repl.enter("a = 1", "... a = 1")?;
    repl.enter("b = 2", "... b = 2")?;
    let lines = repl.screen.lines();
    assert_eq!(&lines[..above.len()], above);
    assert_eq!(
        lines[above.len()..],
        [
            "      (enter .break to cancel)",
            ">>> if true",
            "... a = 1",
            "... b = 2",
            "..."
        ]
    );

    repl.enter("end", "... end")?;
    let lines = repl.screen.lines();
    assert_eq!(&lines[..above.len()], above);
    assert_eq!(
        lines.iter().filter(|line| *line == ">>> if true").count(),
        1,
        "{lines:?}"
    );
    Ok(())
}

#[test]
fn a_block_can_be_cancelled() -> TestResult {
    let dir = tempfile::tempdir()?;
    let mut repl = Repl::start(dir.path())?;

    repl.enter("if true", "...")?;
    repl.enter(".break", "Block cancelled.")?;
    repl.enter("6 * 7", "=> 42")?;

    repl.enter("while true", "...")?;
    repl.terminal.write_all(b"\x03")?;
    repl.wait("message for Ctrl+C", |lines| {
        lines.iter().any(|line| line.starts_with("^C"))
    })?;
    repl.enter("6 * 8", "=> 48")?;
    Ok(())
}

#[test]
fn exit_and_quit_leave() -> TestResult {
    for command in ["exit", ".exit", "quit", ".quit"] {
        let dir = tempfile::tempdir()?;
        let mut repl = Repl::start(dir.path())?;
        repl.enter("20 + 1", "=> 21")?;
        repl.terminal.write_all(format!("{command}\r").as_bytes())?;
        repl.wait_for_exit()
            .map_err(|e| format!("{command}: {e}"))?;

        let history = std::fs::read_to_string(dir.path().join(".soli_history"))?;
        assert_eq!(history, format!("20 + 1\n{command}"));
    }
    Ok(())
}

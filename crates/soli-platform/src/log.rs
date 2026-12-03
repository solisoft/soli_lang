//! The Worker's console. On wasm32 std's stdout and stderr are sinks: what Soli
//! printed there — the error block of a failed request, a boot warning, the
//! app's `print` — was lost, and `wrangler tail` showed a bare 500.
//!
//! The `println!` / `eprintln!` below take the place of std's in a crate that
//! says so at its root, for wasm32 only:
//!
//! ```ignore
//! #[cfg(target_arch = "wasm32")]
//! #[macro_use(println, eprintln)]
//! extern crate soli_platform;
//! ```

use std::cell::RefCell;

#[link(wasm_import_module = "./jspi.js")]
extern "C" {
    fn soli_log(level: u32, ptr: *const u8, len: usize);
}

/// `console.error`, `console.warn` and `console.log`.
#[derive(Clone, Copy)]
pub enum Level {
    Error = 0,
    Warn = 1,
    Info = 2,
}

pub fn line(level: Level, text: &str) {
    // SAFETY: the host reads `len` bytes at `ptr` before it returns.
    unsafe { soli_log(level as u32, text.as_ptr(), text.len()) }
}

/// What std's `eprintln!` would have put on stderr.
pub fn stderr(text: &str) {
    let warning = text.trim_start().starts_with("[WARN]") || text.contains("Warning:");
    line(if warning { Level::Warn } else { Level::Error }, text);
}

/// What `print` writes: the console takes whole lines, so the text waits for
/// the end of its line.
pub fn stdout(text: &str) {
    thread_local! {
        static PENDING: RefCell<String> = const { RefCell::new(String::new()) };
    }
    let lines = PENDING.with(|pending| {
        let mut pending = pending.borrow_mut();
        pending.push_str(text);
        let end = pending.rfind('\n')?;
        let rest = pending.split_off(end + 1);
        Some(std::mem::replace(&mut *pending, rest))
    });
    if let Some(lines) = lines {
        line(Level::Info, lines.trim_end_matches('\n'));
    }
}

#[macro_export]
macro_rules! println {
    () => { $crate::log::stdout("\n") };
    ($($arg:tt)*) => {
        $crate::log::stdout(&::std::format!("{}\n", ::std::format_args!($($arg)*)))
    };
}

#[macro_export]
macro_rules! eprintln {
    () => {};
    ($($arg:tt)*) => {
        $crate::log::stderr(&::std::format!($($arg)*))
    };
}

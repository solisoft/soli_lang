//! Optional timing hooks so the host runtime can record lexing and parsing
//! durations without coupling `soli-syntax` to the metrics subsystem.

use std::sync::OnceLock;
use web_time::Duration;

#[derive(Clone, Copy)]
struct Hooks {
    enabled: fn() -> bool,
    record_lexing: fn(Duration),
    record_parsing: fn(Duration),
}

static HOOKS: OnceLock<Hooks> = OnceLock::new();

/// Install timing hooks for lexing and parsing. First call wins.
pub fn set(enabled: fn() -> bool, record_lexing: fn(Duration), record_parsing: fn(Duration)) {
    let _ = HOOKS.set(Hooks {
        enabled,
        record_lexing,
        record_parsing,
    });
}

#[inline]
pub(crate) fn enabled() -> bool {
    HOOKS.get().is_some_and(|h| (h.enabled)())
}

#[inline]
pub(crate) fn record_lexing(duration: Duration) {
    if let Some(h) = HOOKS.get() {
        (h.record_lexing)(duration);
    }
}

#[inline]
pub(crate) fn record_parsing(duration: Duration) {
    if let Some(h) = HOOKS.get() {
        (h.record_parsing)(duration);
    }
}

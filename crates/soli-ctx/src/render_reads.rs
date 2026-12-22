//! What the code of a render has read besides the data it was given.
//!
//! Two caches keep rendered HTML: the page cache (`template::response_cache`)
//! under the page's data, and a component's `"cache": true` under the
//! component's data. Whatever else the template reads must either be in the
//! key or stop the render from being kept. A builtin that reads such a thing
//! notes it here, at the one function its family goes through; the caches
//! open a [`Watch`] around the render and ask it afterwards.

use std::cell::Cell;

crate::request_local! {
    static OUTSIDE: Cell<bool> = const { Cell::new(false) };
    static REQUEST: Cell<bool> = const { Cell::new(false) };
}

/// The code running read something that changes on its own: the database, a
/// file, the KV store, another server, the clock, a random number.
#[inline]
pub fn note_outside() {
    OUTSIDE.with(|c| c.set(true));
}

/// The code running read something of the request being answered that its
/// caller did not pass: the session, a cookie, `params`, a controller's
/// `@ivar`, a `content_for` slot.
#[inline]
pub fn note_request() {
    REQUEST.with(|c| c.set(true));
}

/// Watches the reads of the code run while it lives. Dropped, it adds what it
/// saw to what the watch around it sees.
pub struct Watch {
    outside: bool,
    request: bool,
}

impl Watch {
    pub fn start() -> Self {
        Watch {
            outside: OUTSIDE.with(|c| c.replace(false)),
            request: REQUEST.with(|c| c.replace(false)),
        }
    }

    /// Whether [`note_outside`] was called since the start.
    pub fn outside(&self) -> bool {
        OUTSIDE.with(Cell::get)
    }

    /// Whether [`note_request`] was called since the start.
    pub fn request(&self) -> bool {
        REQUEST.with(Cell::get)
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        if self.outside {
            note_outside();
        }
        if self.request {
            note_request();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_watch_sees_its_own_reads_and_hands_them_on() {
        let outer = Watch::start();
        note_request();
        {
            let inner = Watch::start();
            assert!(!inner.request() && !inner.outside());
            note_outside();
            assert!(inner.outside() && !inner.request());
        }
        assert!(outer.outside() && outer.request());
        {
            let inner = Watch::start();
            assert!(!inner.request() && !inner.outside());
        }
        assert!(outer.outside() && outer.request());
    }
}

//! The headers every reply of an application carries, ready to be copied.
//!
//! A reply's own headers are text its action wrote, turned into what goes on
//! the wire once it leaves the worker. The security headers are the same from
//! one reply to the next: each thread turns them once, and replies share that.
//!
//! - [`security`] — the security headers as they are at the time of the call.

use std::cell::RefCell;
use std::sync::Arc;

use hyper::header::{HeaderName, HeaderValue};

use crate::interpreter::builtins::security_headers;

/// Headers a reply has in common with others: they go after its own.
pub(crate) type SharedHeaders = Arc<[(HeaderName, HeaderValue)]>;

thread_local! {
    /// The security headers, and the configuration they were made from.
    ///
    /// Kept without their application: a worker thread serves one for life.
    static SECURITY: RefCell<Option<(u64, Option<SharedHeaders>)>> =
        const { RefCell::new(None) };
}

/// The security headers as they are now, or `None` when there are none.
///
/// Asked on the worker, right after the action: one may call `set_csp(...)`,
/// and the reply to it has that policy, whatever the next action sets.
pub(super) fn security() -> Option<SharedHeaders> {
    // Before the headers are read: those of a change made meanwhile would be
    // made again, never kept for longer than they hold.
    let version = security_headers::security_headers_version();
    SECURITY.with(|kept| {
        let mut kept = kept.borrow_mut();
        match &*kept {
            Some((made_from, headers)) if *made_from == version => headers.clone(),
            _ => {
                let headers = ready(security_headers::get_security_headers());
                *kept = Some((version, headers.clone()));
                headers
            }
        }
    })
}

/// Headers as they go on the wire, without the ones that are not valid.
fn ready(headers: Vec<(String, String)>) -> Option<SharedHeaders> {
    let headers: SharedHeaders = headers
        .into_iter()
        .filter_map(|(name, value)| {
            let name = super::header_name(&name)?;
            // ignored: a policy with a line break in it is not sent
            Some((name, HeaderValue::try_from(value).ok()?))
        })
        .collect();
    (!headers.is_empty()).then_some(headers)
}

/// `headers` as the text pairs of a reply's own.
pub(super) fn as_text(headers: &SharedHeaders) -> impl Iterator<Item = (String, String)> + '_ {
    headers.iter().map(|(name, value)| {
        let value = String::from_utf8_lossy(value.as_bytes()).into_owned();
        (name.as_str().to_string(), value)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pairs(headers: &[(&str, &str)]) -> Vec<(String, String)> {
        let owned = |(name, value): &(&str, &str)| (name.to_string(), value.to_string());
        headers.iter().map(owned).collect()
    }

    #[test]
    fn headers_that_are_not_valid_are_left_out() {
        let sent = ready(pairs(&[
            ("X-Frame-Options", "DENY"),
            ("Permissions-Policy", "camera=()\r\nSet-Cookie: a=1"),
            ("not a name", "x"),
            ("Referrer-Policy", "no-referrer"),
        ]));
        let sent: Vec<_> = sent.iter().flat_map(as_text).collect();
        let expected = [
            ("x-frame-options", "DENY"),
            ("referrer-policy", "no-referrer"),
        ];
        assert_eq!(sent, pairs(&expected));
        assert!(ready(Vec::new()).is_none());
        assert!(ready(pairs(&[("not a name", "x")])).is_none());
    }
}

//! The edge cases a test is seen to cover, deduced from what it observed
//! while it ran, never from its name: a 422 the application answered, a
//! 403, a 404, an error `assert_raises` caught, a count read unchanged after
//! a refused request. Kept only when a report was asked for (`--reporter`),
//! so a plain `soli test` pays one atomic load per response.
//!
//! The report then lists, per feature, which of the cases of "What a spec
//! must prove" its passing scenarios covered, and which none did.

use std::cell::RefCell;

use crate::interpreter::value::Value;

use super::test_report;

/// A kind of case a feature's specs should prove, beyond the one that works.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Edge {
    /// The application refused input it could not take: 422 or 400.
    InvalidInput,
    /// Someone who may not do it was refused: 401, 403, or sent to sign in.
    Forbidden,
    /// Something that does not exist: 404.
    NotFound,
    /// An error was raised on purpose, and `assert_raises` caught it.
    Raises,
    /// A refused request left nothing behind: a count read unchanged after it.
    Leftovers,
    /// The values at the limits. Nothing a run observes tells them apart from
    /// any other value, so they are never deduced: the report asks for them.
    Boundary,
}

impl Edge {
    pub const ALL: [Edge; 6] = [
        Edge::InvalidInput,
        Edge::Forbidden,
        Edge::NotFound,
        Edge::Raises,
        Edge::Leftovers,
        Edge::Boundary,
    ];

    /// The name the JSON report uses.
    pub fn key(self) -> &'static str {
        match self {
            Edge::InvalidInput => "invalid_input",
            Edge::Forbidden => "forbidden",
            Edge::NotFound => "not_found",
            Edge::Raises => "raises",
            Edge::Leftovers => "leftovers",
            Edge::Boundary => "boundary",
        }
    }

    /// The name a reader of the report sees.
    pub fn title(self) -> &'static str {
        match self {
            Edge::InvalidInput => "Invalid input",
            Edge::Forbidden => "Not allowed",
            Edge::NotFound => "Not found",
            Edge::Raises => "Raises an error",
            Edge::Leftovers => "What a refusal leaves",
            Edge::Boundary => "Boundaries",
        }
    }

    /// The case of a JSON report's `key`.
    pub fn from_key(key: &str) -> Option<Edge> {
        Edge::ALL.into_iter().find(|edge| edge.key() == key)
    }

    /// What a run would show of it, said when no scenario did.
    pub fn hint(self) -> &'static str {
        match self {
            Edge::InvalidInput => "no 422 or 400 answered",
            Edge::Forbidden => "no 401 or 403 answered, no redirect to sign in",
            Edge::NotFound => "no 404 answered",
            Edge::Raises => "no assert_raises",
            Edge::Leftovers => "no count read again after a refused request",
            Edge::Boundary => "cannot be deduced: check by hand",
        }
    }

    /// Whether a run can show it at all.
    pub fn deducible(self) -> bool {
        self != Edge::Boundary
    }
}

/// One thing a test observed, and the case it shows.
#[derive(Clone, Debug, PartialEq)]
pub struct Observation {
    pub edge: Edge,
    /// What was seen, for the reader: `POST /payments → 422`.
    pub clue: String,
}

thread_local! {
    static OBSERVED: RefCell<Vec<Observation>> = const { RefCell::new(Vec::new()) };
    /// The last refusal the running test received (`POST /payments → 422`):
    /// a count read after it that equals another shows it left nothing behind.
    static REFUSED: RefCell<Option<String>> = const { RefCell::new(None) };
    /// Every status the running test received: an equality of one of them is
    /// a status checked, `assert_eq(res_status(response), 422)`, not a count.
    static STATUSES: RefCell<Vec<u16>> = const { RefCell::new(Vec::new()) };
}

/// A test begins: nothing observed yet.
pub fn begin_test() {
    OBSERVED.with(|observed| observed.borrow_mut().clear());
    REFUSED.with(|refused| *refused.borrow_mut() = None);
    STATUSES.with(|statuses| statuses.borrow_mut().clear());
}

/// What the running test observed, in order, each once.
pub fn take() -> Vec<Observation> {
    OBSERVED.with(|observed| std::mem::take(&mut *observed.borrow_mut()))
}

fn note(edge: Edge, clue: String) {
    OBSERVED.with(|observed| {
        let mut observed = observed.borrow_mut();
        if !observed.iter().any(|o| o.edge == edge && o.clue == clue) {
            observed.push(Observation { edge, clue });
        }
    });
}

/// A sign-in page, by the words apps name it with.
fn is_sign_in(location: &str) -> bool {
    let path = location.to_ascii_lowercase();
    [
        "login", "log_in", "log-in", "signin", "sign_in", "sign-in", "/session",
    ]
    .iter()
    .any(|word| path.contains(word))
}

/// The test client received a response.
pub fn observe_response(method: &str, path: &str, status: u16, location: Option<&str>) {
    if !test_report::enabled() {
        return;
    }
    let path = path.split('?').next().unwrap_or(path);
    let clue = format!("{method} {path} → {status}");
    STATUSES.with(|statuses| {
        let mut statuses = statuses.borrow_mut();
        if !statuses.contains(&status) {
            statuses.push(status);
        }
    });
    let edge = match status {
        400 | 422 => Some(Edge::InvalidInput),
        401 | 403 => Some(Edge::Forbidden),
        404 => Some(Edge::NotFound),
        300..=399 => match location {
            Some(location) if is_sign_in(location) && !is_sign_in(path) => {
                let clue = format!("{method} {path} → {status} to {location}");
                note(Edge::Forbidden, clue.clone());
                REFUSED.with(|refused| *refused.borrow_mut() = Some(clue));
                return;
            }
            _ => None,
        },
        _ => None,
    };
    if let Some(edge) = edge {
        note(edge, clue.clone());
    }
    if (400..500).contains(&status) {
        REFUSED.with(|refused| *refused.borrow_mut() = Some(clue));
    }
}

/// `assert_raises` caught the error its block was expected to raise.
pub fn observe_raised(message: &str) {
    if !test_report::enabled() {
        return;
    }
    let line = message.lines().next().unwrap_or("");
    let line: String = if line.chars().count() > 80 {
        line.chars().take(79).chain(['…']).collect()
    } else {
        line.to_string()
    };
    note(Edge::Raises, format!("raised \"{line}\""));
}

/// An equality assertion passed. Two equal integers after a refusal are a
/// count read again, `assert_eq(Payment.count, before)`, unless the number is
/// a status the test received: then it is the status being checked.
pub fn observe_equal(actual: &Value, expected: &Value) {
    if !test_report::enabled() {
        return;
    }
    let (Value::Int(a), Value::Int(b)) = (actual, expected) else {
        return;
    };
    if a != b {
        return;
    }
    let Some(refusal) = REFUSED.with(|refused| refused.borrow().clone()) else {
        return;
    };
    let is_status =
        u16::try_from(*a).is_ok_and(|n| STATUSES.with(|statuses| statuses.borrow().contains(&n)));
    if !is_status {
        note(Edge::Leftovers, format!("{a} unchanged after {refusal}"));
    }
}

/// How a feature stands on one case.
#[derive(Clone, Debug, PartialEq)]
pub struct Coverage {
    pub edge: Edge,
    /// The passing scenarios that showed it, by title.
    pub by: Vec<String>,
    /// What they observed, each once.
    pub clues: Vec<String>,
}

impl Coverage {
    pub fn state(&self) -> &'static str {
        if !self.edge.deducible() {
            "to_check"
        } else if self.by.is_empty() {
            "missing"
        } else {
            "covered"
        }
    }
}

/// The matrix of a feature: every case, and which passing scenarios cover it.
/// Only passing ones count: a failing test proves nothing of what it reached.
pub fn matrix<'a>(
    scenarios: impl IntoIterator<Item = (&'a str, bool, &'a [Observation])>,
) -> Vec<Coverage> {
    let mut rows: Vec<Coverage> = Edge::ALL
        .iter()
        .map(|&edge| Coverage {
            edge,
            by: Vec::new(),
            clues: Vec::new(),
        })
        .collect();
    for (title, passed, observed) in scenarios {
        if !passed {
            continue;
        }
        for observation in observed {
            if let Some(row) = rows.iter_mut().find(|row| row.edge == observation.edge) {
                if !row.by.iter().any(|t| t == title) {
                    row.by.push(title.to_string());
                }
                if !row.clues.contains(&observation.clue) {
                    row.clues.push(observation.clue.clone());
                }
            }
        }
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seen(edge: Edge, clue: &str) -> Observation {
        Observation {
            edge,
            clue: clue.to_string(),
        }
    }

    #[test]
    fn a_sign_in_page_is_known_by_its_words_and_not_by_any_redirect() {
        assert!(is_sign_in("/login"));
        assert!(is_sign_in("/users/sign_in?return=/x"));
        assert!(is_sign_in("https://app.example/session/new"));
        assert!(!is_sign_in("/dashboard"));
        assert!(!is_sign_in("/calls/12"));
    }

    #[test]
    fn only_passing_scenarios_cover_a_case_and_boundaries_are_never_deduced() {
        let refused = [seen(Edge::InvalidInput, "POST /payments → 422")];
        let found = [seen(Edge::NotFound, "GET /calls/0 → 404")];
        let rows = matrix([
            ("A negative amount is refused", true, &refused[..]),
            ("An unknown call does not exist", false, &found[..]),
        ]);
        let state = |edge: Edge| {
            rows.iter()
                .find(|row| row.edge == edge)
                .map(Coverage::state)
                .unwrap_or_default()
        };
        assert_eq!(state(Edge::InvalidInput), "covered");
        assert_eq!(state(Edge::NotFound), "missing", "its scenario failed");
        assert_eq!(state(Edge::Forbidden), "missing");
        assert_eq!(state(Edge::Boundary), "to_check");
        let invalid = rows.iter().find(|row| row.edge == Edge::InvalidInput);
        assert_eq!(
            invalid.map(|row| row.by.clone()),
            Some(vec!["A negative amount is refused".to_string()])
        );
    }
}

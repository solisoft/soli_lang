//! The ORM conformance cases and what every adapter must answer to them; see
//! `cases.soli` (not `.sl`, which `soli test` would take for a spec) and `expected.tsv`. Shared by `orm_matrix_test.rs` (SQLite,
//! Postgres, MySQL, SoliDB) and `d1_test.rs`.
use std::collections::{BTreeMap, HashMap, HashSet};

pub const CASES: &str = include_str!("cases.soli");
const EXPECTED: &str = include_str!("expected.tsv");
pub const ADAPTERS: [&str; 5] = ["sqlite", "postgres", "mysql", "d1", "solidb"];

/// The case names of `cases.soli`, in order.
pub fn case_names() -> Vec<&'static str> {
    CASES
        .lines()
        .filter_map(|line| line.strip_prefix("check(\"")?.split('"').next())
        .collect()
}

fn named(group: &str, adapter: &str) -> bool {
    group.split(',').any(|name| match name {
        "*" => true,
        "sql" => adapter != "solidb",
        name => name == adapter,
    })
}

/// What `adapter` must answer: `name → result`. A row is
/// `name <TAB> adapters <TAB> result [<TAB> why they differ]`; a row that does
/// not name every adapter must say why.
fn expected(adapter: &str) -> Result<BTreeMap<&'static str, &'static str>, String> {
    let mut rows = BTreeMap::new();
    // (A record's methods are cases named `#save`: only `# ` is a comment.)
    for line in EXPECTED
        .lines()
        .filter(|l| !l.starts_with("# ") && !l.is_empty())
    {
        let cells: Vec<&str> = line.split('\t').collect();
        let (name, group, result) = match cells.as_slice() {
            [name, "*", result] => (*name, "*", *result),
            [name, group, result, why] if !why.is_empty() => (*name, *group, *result),
            _ => {
                return Err(format!(
                    "expected.tsv: {line:?} needs a reason to name adapters"
                ))
            }
        };
        for known in group.split(',') {
            if known != "*" && known != "sql" && !ADAPTERS.contains(&known) {
                return Err(format!("expected.tsv: unknown adapter in {line:?}"));
            }
        }
        if named(group, adapter) && rows.insert(name, result).is_some() {
            return Err(format!("expected.tsv: {name:?} has two rows for {adapter}"));
        }
    }
    Ok(rows)
}

/// JSON equal whatever the order of its keys; a failure (`!…`) by the text the
/// message must contain.
fn same(want: &str, got: &str) -> bool {
    match (want.strip_prefix('!'), got.strip_prefix('!')) {
        (Some(want), Some(got)) => !want.is_empty() && got.contains(want),
        (None, None) => {
            let parse = serde_json::from_str::<serde_json::Value>;
            matches!((parse(want), parse(got)), (Ok(w), Ok(g)) if w == g)
        }
        _ => false,
    }
}

/// Every difference between what `adapter` reported and what it must answer,
/// a case that did not report at all included.
pub fn differences(adapter: &str, reported: &str) -> Result<Vec<String>, String> {
    let want = expected(adapter)?;
    let mut got: HashMap<&str, &str> = HashMap::new();
    let mut out = Vec::new();
    for line in reported.lines() {
        let Some((name, result)) = line.split_once('\t') else {
            out.push(format!("stray output: {line}"));
            continue;
        };
        if got.insert(name, result).is_some() {
            out.push(format!("{name}: reported twice"));
        }
    }
    let mut seen = HashSet::new();
    for name in case_names() {
        if !seen.insert(name) {
            out.push(format!("{name}: two cases with this name"));
        }
        match (want.get(name), got.get(name)) {
            (Some(want), Some(got)) if same(want, got) => {}
            (want, got) => out.push(format!(
                "{name}\n    want {}\n    got  {}",
                want.unwrap_or(&"(no row in expected.tsv)"),
                got.unwrap_or(&"(not reported)")
            )),
        }
    }
    for name in want.keys().chain(got.keys()) {
        if !seen.contains(name) {
            out.push(format!("{name}: no such case"));
        }
    }
    Ok(out)
}

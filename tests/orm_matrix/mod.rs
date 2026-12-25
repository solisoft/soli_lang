//! The ORM conformance cases and what every adapter must answer to them; see
//! `cases.soli` (not `.sl`, which `soli test` would take for a spec) and `expected.tsv`. Shared by `orm_matrix_test.rs` (SQLite,
//! Postgres, MySQL, SoliDB) and `d1_test.rs`. `tables.rs` puts the same cases on real tables, and
//! `oracle.soli` checks the rows a query answers.
use std::collections::{BTreeMap, HashMap, HashSet};

pub const CASES: &str = include_str!("cases.soli");
const EXPECTED: &str = include_str!("expected.tsv");
/// The last three are the SQL servers again, with `table "…"` models.
pub const ADAPTERS: [&str; 8] = [
    "sqlite",
    "postgres",
    "mysql",
    "d1",
    "solidb",
    "sqlite_columns",
    "postgres_columns",
    "mysql_columns",
];

/// The case names of `cases.soli`, in order.
pub fn case_names() -> Vec<&'static str> {
    CASES
        .lines()
        .filter_map(|line| line.strip_prefix("check(\"")?.split('"').next())
        .collect()
}

/// The words that name groups of adapters.
const GROUPS: [&str; 3] = ["*", "sql", "columns"];

fn named(group: &str, adapter: &str) -> bool {
    group.split(',').any(|name| match name {
        "*" => true,
        "sql" => adapter != "solidb",
        "columns" => adapter.ends_with("_columns"),
        name => name == adapter,
    })
}

/// Whether the row of `group` speaks of `adapter`, and whether it is about its
/// tables only: such a row replaces what the same server answers for documents.
fn speaks_of(group: &str, adapter: &str) -> Option<bool> {
    let Some(server) = adapter.strip_suffix("_columns") else {
        return named(group, adapter).then_some(false);
    };
    if group.contains("columns") {
        return named(group, adapter).then_some(true);
    }
    named(group, server).then_some(false)
}

/// What `adapter` must answer: `name → result`. A row is
/// `name <TAB> adapters <TAB> result [<TAB> why they differ]`; a row that does
/// not name every adapter must say why.
fn expected(adapter: &str) -> Result<BTreeMap<&'static str, &'static str>, String> {
    let mut rows = BTreeMap::new();
    let mut of_tables = BTreeMap::new();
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
            if !GROUPS.contains(&known) && !ADAPTERS.contains(&known) {
                return Err(format!("expected.tsv: unknown adapter in {line:?}"));
            }
        }
        let taken = match speaks_of(group, adapter) {
            Some(true) => of_tables.insert(name, result),
            Some(false) => rows.insert(name, result),
            None => None,
        };
        if taken.is_some() {
            return Err(format!("expected.tsv: {name:?} has two rows for {adapter}"));
        }
    }
    rows.extend(of_tables);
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

/// Every check of `oracle.soli` that went wrong without a line in `known`
/// (`name <TAB> adapters <TAB> what the failure says <TAB> why`), and every
/// line of `known` whose check now passes.
#[allow(dead_code)] // `d1_test.rs` has no oracle run
pub fn oracle_differences(
    adapter: &str,
    known: &str,
    reported: &str,
) -> Result<Vec<String>, String> {
    let mut excused: HashMap<&str, &str> = HashMap::new();
    for line in known
        .lines()
        .filter(|l| !l.starts_with('#') && !l.is_empty())
    {
        let cells: Vec<&str> = line.split('\t').collect();
        let [name, group, says, why] = cells.as_slice() else {
            return Err(format!("oracle_known.tsv: {line:?} needs four cells"));
        };
        if says.is_empty() || why.is_empty() {
            return Err(format!("oracle_known.tsv: {line:?} has an empty cell"));
        }
        if named(group, adapter) {
            excused.insert(name, says);
        }
    }
    let mut out = Vec::new();
    let mut checks = 0;
    for line in reported.lines() {
        let Some((name, result)) = line.split_once('\t') else {
            out.push(format!("stray output: {line}"));
            continue;
        };
        checks += 1;
        match (excused.remove(name), result) {
            (None, "ok") => {}
            (Some(_), "ok") => out.push(format!("{name}: passes, remove its line")),
            (Some(says), _) if result.contains(says) => {}
            _ => out.push(format!("{name}\n    {result}")),
        }
    }
    // A script that stopped early, or lost its checks, says nothing wrong.
    if checks < 50 {
        out.push(format!("only {checks} checks reported"));
    }
    out.extend(excused.keys().map(|name| format!("{name}: no such check")));
    Ok(out)
}

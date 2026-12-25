//! Structured hash `.where` — equality plus comparisons, `IN`, `LIKE`, and `OR`.
//!
//! The Soli hash form used to be `{ "status": "open" }` only. Anything richer
//! had to be raw SDBQL, which SQL adapters refuse. This IR is what both
//! compilers consume so a comparison cannot silently become equality.
//!
//! ```soli
//! Order.where({
//!   "status": "open",
//!   "total": { "gt": 100 },
//!   "id": [1, 2, 3],
//!   "email": { "like": "%@x.com" },
//!   "or": [{ "state": "draft" }, { "state": "open" }]
//! })
//! ```

use std::collections::HashMap;

/// A comparison operator in the portable vocabulary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CmpOp {
    Eq,
    Ne,
    Gt,
    Gte,
    Lt,
    Lte,
    Like,
    Ilike,
}

impl CmpOp {
    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "eq" | "==" | "=" => Some(CmpOp::Eq),
            "ne" | "!=" | "<>" => Some(CmpOp::Ne),
            "gt" | ">" => Some(CmpOp::Gt),
            "gte" | ">=" => Some(CmpOp::Gte),
            "lt" | "<" => Some(CmpOp::Lt),
            "lte" | "<=" => Some(CmpOp::Lte),
            "like" => Some(CmpOp::Like),
            "ilike" => Some(CmpOp::Ilike),
            _ => None,
        }
    }

    fn sdbql(self) -> &'static str {
        match self {
            CmpOp::Eq => "==",
            CmpOp::Ne => "!=",
            CmpOp::Gt => ">",
            CmpOp::Gte => ">=",
            CmpOp::Lt => "<",
            CmpOp::Lte => "<=",
            CmpOp::Like | CmpOp::Ilike => "LIKE",
        }
    }

    fn sql(self) -> &'static str {
        match self {
            CmpOp::Eq => "=",
            CmpOp::Ne => "<>",
            CmpOp::Gt => ">",
            CmpOp::Gte => ">=",
            CmpOp::Lt => "<",
            CmpOp::Lte => "<=",
            CmpOp::Like | CmpOp::Ilike => "LIKE",
        }
    }

    fn bind_suffix(self) -> &'static str {
        match self {
            CmpOp::Eq => "eq",
            CmpOp::Ne => "ne",
            CmpOp::Gt => "gt",
            CmpOp::Gte => "gte",
            CmpOp::Lt => "lt",
            CmpOp::Lte => "lte",
            CmpOp::Like => "like",
            CmpOp::Ilike => "ilike",
        }
    }
}

/// A portable predicate tree built from a Soli hash `.where`.
#[derive(Clone, Debug, PartialEq)]
pub enum HashFilter {
    And(Vec<HashFilter>),
    Or(Vec<HashFilter>),
    Cmp {
        field: String,
        op: CmpOp,
        value: serde_json::Value,
    },
    In {
        field: String,
        values: Vec<serde_json::Value>,
    },
}

impl HashFilter {
    /// Parse a JSON object the way `build_safe_filter_from_hash` delivers it.
    pub fn from_json_map(
        map: &serde_json::Map<String, serde_json::Value>,
        method: &str,
    ) -> Result<Self, String> {
        if map.is_empty() {
            return Ok(HashFilter::And(Vec::new()));
        }
        let mut parts = Vec::with_capacity(map.len());
        for (key, value) in map {
            if key.eq_ignore_ascii_case("or") {
                parts.push(Self::parse_group(value, true, method)?);
                continue;
            }
            if key.eq_ignore_ascii_case("and") {
                parts.push(Self::parse_group(value, false, method)?);
                continue;
            }
            crate::sql_compile::validate_field(key).map_err(|e| format!("{method}(): {e}"))?;
            parts.push(Self::parse_field(key, value, method)?);
        }
        Ok(if parts.len() == 1 {
            parts.pop().unwrap()
        } else {
            HashFilter::And(parts)
        })
    }

    fn parse_group(value: &serde_json::Value, or: bool, method: &str) -> Result<Self, String> {
        let serde_json::Value::Array(items) = value else {
            return Err(format!(
                "{method}() \"{}\" expects an array of hashes",
                if or { "or" } else { "and" }
            ));
        };
        if items.is_empty() {
            return Err(format!(
                "{method}() \"{}\" needs at least one clause",
                if or { "or" } else { "and" }
            ));
        }
        let mut kids = Vec::with_capacity(items.len());
        for item in items {
            let serde_json::Value::Object(map) = item else {
                return Err(format!(
                    "{method}() \"{}\" entries must be hashes",
                    if or { "or" } else { "and" }
                ));
            };
            kids.push(Self::from_json_map(map, method)?);
        }
        Ok(if or {
            HashFilter::Or(kids)
        } else {
            HashFilter::And(kids)
        })
    }

    fn parse_field(field: &str, value: &serde_json::Value, method: &str) -> Result<Self, String> {
        match value {
            serde_json::Value::Array(items) => {
                for (i, item) in items.iter().enumerate() {
                    if item.is_object() || item.is_array() {
                        return Err(format!(
                            "{method}() IN-list for {field:?} element {i} must be a scalar"
                        ));
                    }
                }
                Ok(HashFilter::In {
                    field: field.to_string(),
                    values: items.clone(),
                })
            }
            serde_json::Value::Object(ops) => {
                if ops.is_empty() {
                    return Err(format!(
                        "{method}() operator hash for {field:?} is empty. Use gt/gte/lt/lte/ne/like/ilike/in."
                    ));
                }
                let mut parts = Vec::with_capacity(ops.len());
                for (raw_op, val) in ops {
                    if raw_op == "in" {
                        let serde_json::Value::Array(items) = val else {
                            return Err(format!(
                                "{method}() \"in\" for {field:?} expects an array"
                            ));
                        };
                        parts.push(HashFilter::In {
                            field: field.to_string(),
                            values: items.clone(),
                        });
                        continue;
                    }
                    let Some(op) = CmpOp::parse(raw_op) else {
                        return Err(format!(
                            "{method}() unknown operator {raw_op:?} on {field:?}. \
                             Use gt, gte, lt, lte, eq, ne, like, ilike, in \
                             (or the symbols >, >=, <, <=, ==, =, !=, <>)."
                        ));
                    };
                    if val.is_object() || val.is_array() {
                        return Err(format!("{method}() {raw_op} on {field:?} expects a scalar"));
                    }
                    if matches!(op, CmpOp::Like | CmpOp::Ilike) && !val.is_string() {
                        return Err(format!(
                            "{method}() {raw_op} on {field:?} expects a string pattern"
                        ));
                    }
                    parts.push(HashFilter::Cmp {
                        field: field.to_string(),
                        op,
                        value: val.clone(),
                    });
                }
                Ok(if parts.len() == 1 {
                    parts.pop().unwrap()
                } else {
                    HashFilter::And(parts)
                })
            }
            other => Ok(HashFilter::Cmp {
                field: field.to_string(),
                op: CmpOp::Eq,
                value: other.clone(),
            }),
        }
    }

    /// SDBQL text plus bind map for the SoliDB path.
    pub fn to_sdbql(&self) -> (String, HashMap<String, serde_json::Value>) {
        self.to_sdbql_in_generation(0)
    }

    /// Same, in a distinct bind-name namespace.
    ///
    /// Bind names are derived from the field and operator (`total__eq_1`), and
    /// the counter restarts at zero on every call — so two `.where` hashes
    /// chained on the same field produced the *same* name twice, and merging
    /// the second bind map over the first silently replaced the first
    /// predicate's value:
    ///
    /// ```soli
    /// Post.where({ "author_id": current_user.id })
    ///     .where(permit(params, { "author_id": true }))
    /// ```
    ///
    /// compiled to `author_id == @author_id__eq_1 AND author_id == @author_id__eq_1`
    /// bound to the *client's* id, so the ownership scope evaluated the
    /// attacker's value. Generation `0` keeps the original names, so a single
    /// `.where` — the overwhelmingly common case — is byte-identical; a chained
    /// one that would collide is re-rendered in a higher generation.
    pub fn to_sdbql_in_generation(
        &self,
        generation: u32,
    ) -> (String, HashMap<String, serde_json::Value>) {
        let mut binds = HashMap::new();
        let mut n = 0u32;
        let sql = self.render_sdbql_in(&mut binds, &mut n, generation);
        (sql, binds)
    }

    fn render_sdbql_in(
        &self,
        binds: &mut HashMap<String, serde_json::Value>,
        n: &mut u32,
        generation: u32,
    ) -> String {
        // Threading the generation through every recursive arm would touch a
        // lot of lines for no behavioural gain; a thread-local read by
        // `unique_bind` gives the same result. Restored on the way out so
        // nested renders cannot leak a namespace to their caller.
        let previous = BIND_GENERATION.with(|g| g.replace(generation));
        let out = self.render_sdbql_inner(binds, n);
        BIND_GENERATION.with(|g| g.set(previous));
        out
    }

    fn render_sdbql_inner(
        &self,
        binds: &mut HashMap<String, serde_json::Value>,
        n: &mut u32,
    ) -> String {
        match self {
            HashFilter::And(parts) if parts.is_empty() => String::new(),
            HashFilter::And(parts) => parts
                .iter()
                .map(|p| p.render_sdbql_inner(binds, n))
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" AND "),
            HashFilter::Or(parts) => {
                let inner = parts
                    .iter()
                    .map(|p| p.render_sdbql_inner(binds, n))
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join(" OR ");
                format!("({inner})")
            }
            HashFilter::In { field, values } => {
                let bind = unique_bind(field, "in", n);
                binds.insert(bind.clone(), serde_json::Value::Array(values.clone()));
                format!("doc.{field} IN @{bind}")
            }
            HashFilter::Cmp { field, op, value } => {
                let bind = unique_bind(field, op.bind_suffix(), n);
                binds.insert(bind.clone(), value.clone());
                match op {
                    CmpOp::Like => format!("LIKE(doc.{field}, @{bind}, false)"),
                    CmpOp::Ilike => format!("LIKE(doc.{field}, @{bind}, true)"),
                    other => format!("doc.{field} {} @{bind}", other.sdbql()),
                }
            }
        }
    }

    /// Evaluate this predicate against a JSON document (include-time filter).
    pub fn matches_json(&self, row: &serde_json::Value) -> bool {
        match self {
            HashFilter::And(parts) => parts.iter().all(|p| p.matches_json(row)),
            HashFilter::Or(parts) => parts.iter().any(|p| p.matches_json(row)),
            HashFilter::In { field, values } => {
                let got = json_field(row, field);
                match got {
                    None => values.iter().any(|v| v.is_null()),
                    Some(g) => values.iter().any(|v| json_eq(g, v)),
                }
            }
            HashFilter::Cmp { field, op, value } => {
                let got = json_field(row, field);
                match op {
                    CmpOp::Eq => match got {
                        None => value.is_null(),
                        Some(g) => json_eq(g, value),
                    },
                    CmpOp::Ne => match got {
                        None => !value.is_null(),
                        Some(g) => !json_eq(g, value),
                    },
                    CmpOp::Like | CmpOp::Ilike => {
                        let Some(serde_json::Value::String(text)) = got else {
                            return false;
                        };
                        let Some(pat) = value.as_str() else {
                            return false;
                        };
                        like_match(text, pat, *op == CmpOp::Ilike)
                    }
                    CmpOp::Gt | CmpOp::Gte | CmpOp::Lt | CmpOp::Lte => {
                        let Some(got) = got else {
                            return false;
                        };
                        cmp_ord(got, value, *op)
                    }
                }
            }
        }
    }

    /// The filter as `field → value` when it is nothing but equalities, each
    /// field named once; `None` for anything richer.
    pub fn flat_equalities(&self) -> Option<std::collections::HashMap<String, serde_json::Value>> {
        let parts = match self {
            HashFilter::And(parts) => parts.as_slice(),
            one => std::slice::from_ref(one),
        };
        let mut out = std::collections::HashMap::new();
        for part in parts {
            let HashFilter::Cmp {
                field,
                op: CmpOp::Eq,
                value,
            } = part
            else {
                return None;
            };
            if out.insert(field.clone(), value.clone()).is_some() {
                return None;
            }
        }
        Some(out)
    }

    /// True when this tree has no predicate (an empty `where({})`).
    pub fn is_empty(&self) -> bool {
        match self {
            HashFilter::And(parts) => parts.iter().all(HashFilter::is_empty),
            HashFilter::Or(parts) => parts.is_empty(),
            _ => false,
        }
    }
}

fn json_field<'a>(row: &'a serde_json::Value, field: &str) -> Option<&'a serde_json::Value> {
    row.get(field)
        .or_else(|| row.get("doc").and_then(|d| d.get(field)))
}

fn json_eq(a: &serde_json::Value, b: &serde_json::Value) -> bool {
    a == b
}

fn cmp_ord(got: &serde_json::Value, want: &serde_json::Value, op: CmpOp) -> bool {
    let pair = match (got, want) {
        (serde_json::Value::Number(a), serde_json::Value::Number(b)) => {
            (a.as_f64().unwrap_or(0.0), b.as_f64().unwrap_or(0.0))
        }
        (serde_json::Value::String(a), serde_json::Value::String(b)) => {
            return match op {
                CmpOp::Gt => a > b,
                CmpOp::Gte => a >= b,
                CmpOp::Lt => a < b,
                CmpOp::Lte => a <= b,
                _ => false,
            };
        }
        (serde_json::Value::String(a), serde_json::Value::Number(b)) => {
            let Some(af) = a.parse::<f64>().ok() else {
                return false;
            };
            (af, b.as_f64().unwrap_or(0.0))
        }
        (serde_json::Value::Number(a), serde_json::Value::String(b)) => {
            let Some(bf) = b.parse::<f64>().ok() else {
                return false;
            };
            (a.as_f64().unwrap_or(0.0), bf)
        }
        _ => return false,
    };
    match op {
        CmpOp::Gt => pair.0 > pair.1,
        CmpOp::Gte => pair.0 >= pair.1,
        CmpOp::Lt => pair.0 < pair.1,
        CmpOp::Lte => pair.0 <= pair.1,
        _ => false,
    }
}

fn like_match(text: &str, pattern: &str, case_insensitive: bool) -> bool {
    let (text, pattern) = if case_insensitive {
        (text.to_lowercase(), pattern.to_lowercase())
    } else {
        (text.to_string(), pattern.to_string())
    };
    like_glob(&text, &pattern)
}

fn like_glob(text: &str, pattern: &str) -> bool {
    // `%` → any run, `_` → one character (a `char`, so `_` matches one
    // accented letter rather than one byte of it). Iterative two-pointer
    // match with backtrack to the most recent `%`: O(len(text) · len(pattern))
    // worst case. The previous recursive version tried every split at every
    // `%`, which is exponential on patterns like `%a%a%a%a%a%b` against a long
    // run of `a`s — and the pattern can come from a request param.
    let t: Vec<char> = text.chars().collect();
    let p: Vec<char> = pattern.chars().collect();
    let (mut ti, mut pi) = (0usize, 0usize);
    // Position of the last `%` seen, and the text index it is currently
    // assumed to have consumed up to.
    let mut star: Option<usize> = None;
    let mut star_ti = 0usize;
    while ti < t.len() {
        if pi < p.len() && p[pi] == '%' {
            star = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if pi < p.len() && (p[pi] == '_' || p[pi] == t[ti]) {
            ti += 1;
            pi += 1;
        } else if let Some(sp) = star {
            // Let the last `%` swallow one more character and retry.
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    // Text exhausted: whatever pattern remains must be all `%`.
    p[pi..].iter().all(|&c| c == '%')
}

thread_local! {
    /// Bind-name namespace for the render in progress. `0` is the historical
    /// naming; a chained `.where` that would reuse a name renders in a higher
    /// generation so the two bind maps can be merged without one clobbering
    /// the other. See [`HashFilter::to_sdbql_in_generation`].
    static BIND_GENERATION: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

fn unique_bind(field: &str, suffix: &str, n: &mut u32) -> String {
    *n += 1;
    match BIND_GENERATION.with(|g| g.get()) {
        0 => format!("{field}__{suffix}_{n}"),
        generation => format!("{field}__{suffix}_g{generation}_{n}"),
    }
}

/// Compile a hash filter against a JSON document column (`doc`). With a
/// `table`, extracts are qualified `table.doc` so a correlated `EXISTS`
/// cannot resolve `doc` to the parent row.
///
/// `param_offset` is the number of binds already claimed by the outer
/// statement (e.g. the patch in `UPDATE … SET`), so `$n` stays sequential.
pub fn compile_doc_pred_on(
    d: super::sql_compile::Dialect,
    table: Option<&str>,
    pred: &HashFilter,
    params: &mut Vec<super::sql_compile::SqlBind>,
    param_offset: usize,
) -> Result<String, String> {
    use super::sql_compile::SqlBind;
    match pred {
        HashFilter::And(parts) if parts.is_empty() => Ok(String::new()),
        HashFilter::And(parts) => {
            let mut out = Vec::new();
            for p in parts {
                let sql = compile_doc_pred_on(d, table, p, params, param_offset)?;
                if !sql.is_empty() {
                    out.push(sql);
                }
            }
            Ok(out.join(" AND "))
        }
        HashFilter::Or(parts) => {
            let mut out = Vec::new();
            for p in parts {
                let sql = compile_doc_pred_on(d, table, p, params, param_offset)?;
                if !sql.is_empty() {
                    out.push(sql);
                }
            }
            Ok(format!("({})", out.join(" OR ")))
        }
        HashFilter::In { field, values } => {
            super::sql_compile::validate_field(field)?;
            if values.is_empty() {
                return Ok("1 = 0".into());
            }
            let extract = match (table, field.as_str()) {
                (None, "_key") => "_key".to_string(),
                (Some(t), "_key") => format!("{t}._key"),
                (Some(t), _) => d.json_text_on(t, field),
                (None, _) => d.json_text(field),
            };
            // An IN list must agree with `eq` value by value, and the two extracts
            // are not interchangeable: a string compares on the TEXT extract
            // (which is what an expression index holds), while a number or bool
            // compares as JSON so `10` still matches a stored `10.0`. Binding a
            // number against the text extract is why `{ "n": [5, 500] }` used to
            // match nothing.
            let mut phs = Vec::new();
            let mut json_clauses = Vec::new();
            let mut has_null = false;
            for value in values {
                if value.is_null() {
                    has_null = true;
                    continue;
                }
                if let serde_json::Value::String(text) = value {
                    let n = param_offset + params.len() + 1;
                    params.push(SqlBind::Text(text.clone()));
                    phs.push(d.ph(n));
                    continue;
                }
                let n = param_offset + params.len() + 1;
                let ph = d.ph(n);
                json_clauses.push(d.json_scalar_eq(table, field, value, &ph, params));
            }
            let mut clause = if phs.is_empty() {
                String::new()
            } else {
                let texts: Vec<&str> = values.iter().filter_map(|v| v.as_str()).collect();
                let doc = table.map_or_else(|| "doc".to_owned(), |t| format!("{t}.doc"));
                let clause = format!("{extract} IN ({})", phs.join(", "));
                d.text_eq_unless_null(&doc, field, &texts, clause)
            };
            let mut disjuncts = if clause.is_empty() { 0 } else { 1 };
            for json_clause in json_clauses {
                clause = if clause.is_empty() {
                    json_clause
                } else {
                    format!("{clause} OR {json_clause}")
                };
                disjuncts += 1;
            }
            // Parenthesise as soon as there is more than one disjunct. The
            // caller joins siblings with " AND ", and AND binds tighter than
            // OR, so a bare `a OR b` returned from here silently swallowed
            // every sibling predicate — including the implicit soft-delete and
            // STI scopes, which is how soft-deleted rows started leaking.
            if disjuncts > 1 {
                clause = format!("({clause})");
            }
            if has_null {
                let null_sql = null_sql(d, table, field);
                clause = if clause.is_empty() {
                    null_sql
                } else {
                    format!("({clause} OR {null_sql})")
                };
            }
            Ok(clause)
        }
        HashFilter::Cmp { field, op, value } => {
            super::sql_compile::validate_field(field)?;
            let text = match table {
                Some(t) => d.json_text_on(t, field),
                None => d.json_text(field),
            };
            let doc = table.map_or_else(|| "doc".to_owned(), |t| format!("{t}.doc"));
            if value.is_null() {
                return Ok(match op {
                    CmpOp::Eq => null_sql(d, table, field),
                    CmpOp::Ne => match table {
                        Some(t) => d.json_is_set(&format!("{t}.doc"), field),
                        None => d.json_is_set("doc", field),
                    },
                    _ => {
                        return Err(format!(
                            "NULL only compares with equality, not {op:?} on {field:?}"
                        ))
                    }
                });
            }
            let n = param_offset + params.len() + 1;
            let ph = d.ph(n);
            match op {
                CmpOp::Like | CmpOp::Ilike => {
                    let serde_json::Value::String(pat) = value else {
                        return Err(format!("LIKE on {field:?} expects a string"));
                    };
                    params.push(SqlBind::Text(pat.clone()));
                    let clause = like_sql(d, &text, &ph, *op == CmpOp::Ilike);
                    Ok(d.unless_json_null(&doc, field, clause))
                }
                CmpOp::Gt | CmpOp::Gte | CmpOp::Lt | CmpOp::Lte => {
                    push_cmp_bind(value, params);
                    // A string bound compares as TEXT, not as a number: casting
                    // the extract to numeric yields NULL for a text field, so
                    // `{ "created_at": { "gte": "2026-01-01" } }` matched nothing.
                    // ISO-8601 timestamps and dates order correctly as text,
                    // which is what makes that the useful default.
                    if value.is_string() {
                        let clause = format!("{text} {} {ph}", op.sql());
                        return Ok(d.unless_json_null(&doc, field, clause));
                    }
                    if matches!(d, super::sql_compile::Dialect::Sqlite) {
                        // ->> retains i64 precision. CAST AS REAL both rounds
                        // integers and coerces arbitrary strings to zero.
                        return Ok(format!("(json_type({doc}, '$.{field}') IN ('integer','real') AND {text} {} {ph})", op.sql()));
                    }
                    let num = if matches!(d, super::sql_compile::Dialect::Postgres) {
                        pg_range_number(&doc, field)
                    } else {
                        d.json_num_on(&doc, field)
                    };
                    Ok(format!("{num} {} {ph}", op.sql()))
                }
                CmpOp::Eq | CmpOp::Ne => {
                    if let serde_json::Value::String(bound) = value {
                        params.push(SqlBind::Text(bound.clone()));
                        let clause = format!("{text} {} {ph}", op.sql());
                        Ok(if *op == CmpOp::Ne {
                            d.unless_json_null(&doc, field, clause)
                        } else {
                            d.text_eq_unless_null(&doc, field, &[bound], clause)
                        })
                    } else {
                        let eq = d.json_scalar_eq(table, field, value, &ph, params);
                        if *op == CmpOp::Ne {
                            Ok(format!("NOT ({eq})"))
                        } else {
                            Ok(eq)
                        }
                    }
                }
            }
        }
    }
}

/// A JSON field as the number a range compares: `numeric`, which keeps every
/// digit of an integer above 2^53, of a stored number or of a text that reads
/// as one, as the MySQL cast takes it. NULL, so no match, for anything else: a
/// single `"unknown"` cast to `float8` failed the query for every row.
fn pg_range_number(doc: &str, field: &str) -> String {
    format!(
        "(CASE WHEN jsonb_typeof({doc}->'{field}') = 'number' \
          OR ({doc}->>'{field}') ~ '^[[:space:]]*[+-]?([0-9]+[.]?[0-9]*|[.][0-9]+)([eE][+-]?[0-9]{{1,3}})?[[:space:]]*$' \
          THEN ({doc}->>'{field}')::numeric END)"
    )
}

/// The document field is absent or null (on `table`, for a correlated EXISTS).
fn null_sql(d: super::sql_compile::Dialect, table: Option<&str>, field: &str) -> String {
    match table {
        Some(t) => d.json_is_null(&format!("{t}.doc"), field),
        None => d.json_is_null("doc", field),
    }
}

fn push_cmp_bind(value: &serde_json::Value, params: &mut Vec<super::sql_compile::SqlBind>) {
    use super::sql_compile::SqlBind;
    match value {
        serde_json::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                params.push(SqlBind::I64(i));
            } else if let Some(f) = n.as_f64() {
                params.push(SqlBind::F64(f));
            } else {
                params.push(SqlBind::Text(n.to_string()));
            }
        }
        serde_json::Value::String(s) => params.push(SqlBind::Text(s.clone())),
        other => params.push(SqlBind::Json(other.clone())),
    }
}

/// `LIKE` / case-insensitive `LIKE` for one extract or column expression.
pub fn like_sql(
    d: super::sql_compile::Dialect,
    expr: &str,
    ph: &str,
    case_insensitive: bool,
) -> String {
    use super::sql_compile::Dialect;
    if !case_insensitive {
        return format!("{expr} LIKE {ph}");
    }
    match d {
        Dialect::Postgres => format!("{expr} ILIKE {ph}"),
        Dialect::Mysql | Dialect::Sqlite => format!("LOWER({expr}) LIKE LOWER({ph})"),
    }
}

/// Compile a hash filter against real columns.
pub fn compile_col_pred(
    d: super::sql_compile::Dialect,
    schema: &super::introspect::TableSchema,
    pred: &HashFilter,
    params: &mut Vec<super::sql_compile::SqlBind>,
) -> Result<String, String> {
    use super::sql_columns_compile::{bind_for_column, placeholder, resolve_col};
    match pred {
        HashFilter::And(parts) if parts.is_empty() => Ok(String::new()),
        HashFilter::And(parts) => {
            let mut out = Vec::new();
            for p in parts {
                let sql = compile_col_pred(d, schema, p, params)?;
                if !sql.is_empty() {
                    out.push(sql);
                }
            }
            Ok(out.join(" AND "))
        }
        HashFilter::Or(parts) => {
            let mut out = Vec::new();
            for p in parts {
                let sql = compile_col_pred(d, schema, p, params)?;
                if !sql.is_empty() {
                    out.push(sql);
                }
            }
            Ok(format!("({})", out.join(" OR ")))
        }
        HashFilter::In { field, values } => {
            let col = resolve_col(schema, field)?;
            let quoted = d.quote_ident(&col.name)?;
            if values.is_empty() {
                return Ok("1 = 0".into());
            }
            let mut phs = Vec::new();
            let mut has_null = false;
            for value in values {
                match bind_for_column(d, col, value)? {
                    None => has_null = true,
                    Some(bind) => {
                        params.push(bind);
                        phs.push(placeholder(d, params.len(), col.ty));
                    }
                }
            }
            let mut clause = if phs.is_empty() {
                String::new()
            } else {
                format!("{quoted} IN ({})", phs.join(", "))
            };
            if has_null {
                let null_sql = format!("{quoted} IS NULL");
                clause = if clause.is_empty() {
                    null_sql
                } else {
                    format!("({clause} OR {null_sql})")
                };
            }
            Ok(clause)
        }
        HashFilter::Cmp { field, op, value } => {
            let col = resolve_col(schema, field)?;
            let quoted = d.quote_ident(&col.name)?;
            if value.is_null() {
                return Ok(match op {
                    CmpOp::Eq => format!("{quoted} IS NULL"),
                    CmpOp::Ne => format!("{quoted} IS NOT NULL"),
                    _ => {
                        return Err(format!(
                            "NULL only compares with equality, not {op:?} on {field:?}"
                        ))
                    }
                });
            }
            match op {
                CmpOp::Like | CmpOp::Ilike => {
                    let serde_json::Value::String(pat) = value else {
                        return Err(format!("LIKE on {field:?} expects a string"));
                    };
                    // A LIKE pattern is text on both sides, whatever the column
                    // is. Passing `col.ty` produced `$1::text::uuid` against a
                    // uuid column, and `uuid LIKE uuid` is not an operator any
                    // backend has — the query was rejected outright. Bind as
                    // text, and cast the column side to text too so a
                    // non-textual column can still be pattern-matched.
                    params.push(super::sql_compile::SqlBind::Text(pat.clone()));
                    let ph = placeholder(d, params.len(), super::introspect::ColType::Text);
                    let subject = match col.ty {
                        super::introspect::ColType::Text => quoted.clone(),
                        _ => match d {
                            super::sql_compile::Dialect::Mysql => {
                                format!("CAST({quoted} AS CHAR)")
                            }
                            _ => format!("CAST({quoted} AS TEXT)"),
                        },
                    };
                    Ok(like_sql(d, &subject, &ph, *op == CmpOp::Ilike))
                }
                _ => {
                    let Some(bind) = bind_for_column(d, col, value)? else {
                        return Ok(format!("{quoted} IS NULL"));
                    };
                    params.push(bind);
                    let ph = placeholder(d, params.len(), col.ty);
                    Ok(format!("{quoted} {} {ph}", op.sql()))
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(raw: serde_json::Value) -> HashFilter {
        let serde_json::Value::Object(map) = raw else {
            panic!("object");
        };
        HashFilter::from_json_map(&map, "where").expect("parse")
    }

    #[test]
    fn only_plain_equalities_are_flat() {
        let flat = |raw| parse(raw).flat_equalities();
        let both = flat(serde_json::json!({ "a": 1, "b": "x" })).unwrap_or_default();
        assert_eq!(both.get("a"), Some(&serde_json::json!(1)));
        assert_eq!(both.len(), 2);
        assert_eq!(flat(serde_json::json!({ "a": { "gt": 1 } })), None);
        assert_eq!(flat(serde_json::json!({ "a": [1, 2] })), None);
        assert_eq!(flat(serde_json::json!({ "a": 1, "b": { "ne": 2 } })), None);
    }

    /// SQLite compares JSON text, where `9` and `9.0` differ; MySQL reads a
    /// stored null as the text `null`.
    #[test]
    fn numbers_and_nulls_compile_per_dialect() {
        use super::super::sql_compile::{Dialect, SqlBind};
        let sql = |d: Dialect, raw| {
            let mut params: Vec<SqlBind> = Vec::new();
            compile_doc_pred_on(d, None, &parse(raw), &mut params, 0).unwrap_or_default()
        };
        let number = sql(Dialect::Sqlite, serde_json::json!({ "n": 9.0 }));
        assert!(number.contains("->>"), "{number}");
        let null = sql(Dialect::Mysql, serde_json::json!({ "n": null }));
        assert!(null.contains("JSON_TYPE"), "{null}");
    }

    #[test]
    fn equality_and_in_and_comparison() {
        let f = parse(serde_json::json!({
            "status": "open",
            "id": [1, 2, 3],
            "total": { "gt": 10, "lte": 99 }
        }));
        let (sdbql, binds) = f.to_sdbql();
        assert!(sdbql.contains("doc.status == @"), "{sdbql}");
        assert!(sdbql.contains("doc.id IN @"), "{sdbql}");
        assert!(sdbql.contains("doc.total > @"), "{sdbql}");
        assert!(sdbql.contains("doc.total <= @"), "{sdbql}");
        assert!(binds.values().any(|v| v == "open"));
    }

    #[test]
    fn or_group() {
        let f = parse(serde_json::json!({
            "paid": true,
            "or": [{ "status": "open" }, { "status": "draft" }]
        }));
        let (sdbql, _) = f.to_sdbql();
        assert!(sdbql.contains(" OR "), "{sdbql}");
        assert!(sdbql.contains("doc.paid"), "{sdbql}");
    }

    #[test]
    fn like_and_unknown_operator() {
        let f = parse(serde_json::json!({ "email": { "ilike": "%@x.com" } }));
        let (sdbql, _) = f.to_sdbql();
        assert!(sdbql.contains("LIKE(doc.email"), "{sdbql}");
        let err = HashFilter::from_json_map(
            serde_json::json!({ "n": { "between": 1 } })
                .as_object()
                .unwrap(),
            "where",
        )
        .unwrap_err();
        assert!(err.contains("unknown operator"), "{err}");
    }

    /// The symbolic spellings are part of the accepted vocabulary (documented in
    /// models.md), so they must compile to the same predicate as their names.
    #[test]
    fn symbolic_operators_match_their_named_forms() {
        use super::super::sql_compile::Dialect;
        for (symbol, name) in [
            (">", "gt"),
            (">=", "gte"),
            ("<", "lt"),
            ("<=", "lte"),
            ("==", "eq"),
            ("=", "eq"),
            ("!=", "ne"),
            ("<>", "ne"),
        ] {
            let compile = |op: &str| {
                let filter = HashFilter::from_json_map(
                    serde_json::json!({ "total": { op: 100 } })
                        .as_object()
                        .unwrap(),
                    "where",
                )
                .unwrap_or_else(|e| panic!("{op:?} should parse: {e}"));
                let mut params = Vec::new();
                compile_doc_pred_on(Dialect::Sqlite, None, &filter, &mut params, 0).unwrap()
            };
            assert_eq!(compile(symbol), compile(name), "{symbol} vs {name}");
        }
    }

    /// A numeric `IN` list compiles to a chain of JSON-equality disjuncts. It
    /// must come back parenthesised, because the caller joins siblings with
    /// " AND " and AND binds tighter than OR — unparenthesised, the sibling
    /// predicate (and the implicit soft-delete / STI scopes) was swallowed.
    #[test]
    fn multi_disjunct_in_list_is_parenthesised() {
        use super::super::sql_compile::Dialect;
        for dialect in [Dialect::Postgres, Dialect::Mysql, Dialect::Sqlite] {
            let f = HashFilter::In {
                field: "id".into(),
                values: vec![
                    serde_json::json!(1),
                    serde_json::json!(2),
                    serde_json::json!(3),
                ],
            };
            let mut params = Vec::new();
            let sql = compile_doc_pred_on(dialect, None, &f, &mut params, 0).unwrap();
            assert!(
                sql.contains(" OR "),
                "{dialect:?}: expected disjuncts: {sql}"
            );
            assert!(
                sql.starts_with('(') && sql.ends_with(')'),
                "{dialect:?}: unparenthesised disjunction leaks into the AND chain: {sql}"
            );

            // The whole point: ANDed with a sibling, the sibling must still bind.
            let combined = HashFilter::And(vec![
                HashFilter::In {
                    field: "id".into(),
                    values: vec![serde_json::json!(1), serde_json::json!(2)],
                },
                HashFilter::Cmp {
                    field: "status".into(),
                    op: CmpOp::Eq,
                    value: serde_json::json!("open"),
                },
            ]);
            let mut params = Vec::new();
            let sql = compile_doc_pred_on(dialect, None, &combined, &mut params, 0).unwrap();
            // (The last one: SQLite's number disjuncts hold an AND of their own.)
            let (before_and, _) = sql.rsplit_once(" AND ").expect("an AND join: {sql}");
            assert!(
                before_and.starts_with('(') && before_and.ends_with(')'),
                "{dialect:?}: the OR chain must be grouped before the AND: {sql}"
            );
        }
    }

    /// A single-value `IN` list needs no parentheses, and must not grow any.
    #[test]
    fn single_disjunct_in_list_is_bare() {
        use super::super::sql_compile::Dialect;
        let f = HashFilter::In {
            field: "id".into(),
            values: vec![serde_json::json!(7)],
        };
        let mut params = Vec::new();
        let sql = compile_doc_pred_on(Dialect::Sqlite, None, &f, &mut params, 0).unwrap();
        assert!(!sql.contains(" OR "), "{sql}");
    }

    #[test]
    fn empty_in_is_never_match() {
        use super::super::sql_compile::Dialect;
        let f = HashFilter::In {
            field: "id".into(),
            values: vec![],
        };
        let mut params = Vec::new();
        let sql = compile_doc_pred_on(Dialect::Sqlite, None, &f, &mut params, 0).unwrap();
        assert_eq!(sql, "1 = 0");
    }

    #[test]
    fn matches_json_covers_comparisons_like_and_or() {
        let row = serde_json::json!({"status": "open", "total": 50, "email": "a@x.com"});
        let gt = parse(serde_json::json!({"total": {"gt": 10}}));
        assert!(gt.matches_json(&row));
        let too_high = parse(serde_json::json!({"total": {"gt": 100}}));
        assert!(!too_high.matches_json(&row));
        let like = parse(serde_json::json!({"email": {"like": "%@x.com"}}));
        assert!(like.matches_json(&row));
        let or = parse(serde_json::json!({
            "or": [{"status": "draft"}, {"status": "open"}]
        }));
        assert!(or.matches_json(&row));
        let inn = parse(serde_json::json!({"status": ["open", "paid"]}));
        assert!(inn.matches_json(&row));
    }

    #[test]
    fn like_glob_percent_and_underscore() {
        assert!(like_match("INV-1", "INV%", false));
        assert!(like_match("INV-1", "inv%", true));
        assert!(!like_match("INV-1", "inv%", false));
        assert!(like_match("abc", "a_c", false));
        assert!(!like_match("ac", "a_c", false));
    }

    #[test]
    fn like_glob_semantics() {
        assert!(like_glob("", ""));
        assert!(like_glob("", "%"));
        assert!(like_glob("", "%%"));
        assert!(!like_glob("", "_"));
        assert!(!like_glob("a", ""));
        assert!(like_glob("abc", "%"));
        assert!(like_glob("abc", "a%"));
        assert!(like_glob("abc", "%c"));
        assert!(like_glob("abc", "%b%"));
        assert!(like_glob("abcbd", "%b_"));
        assert!(!like_glob("abc", "%d%"));
        assert!(like_glob("aXbXc", "a%b%c"));
        assert!(!like_glob("aXbX", "a%b%c"));
        assert!(like_glob("mississippi", "m%iss%pi"));
        assert!(!like_glob("mississippi", "m%iss%pix"));
        // `_` is one character, not one byte.
        assert!(like_glob("café", "caf_"));
        assert!(!like_glob("café", "caf__"));
    }

    /// A pattern that made the old recursive matcher exponential must return
    /// promptly (this would take far longer than the test timeout before).
    #[test]
    fn like_glob_pathological_pattern_is_linear_ish() {
        let text = "a".repeat(5_000);
        let pattern = format!("{}b", "%a".repeat(30));
        let started = web_time::Instant::now();
        assert!(!like_glob(&text, &pattern));
        let pattern_match = "%a".repeat(30);
        assert!(like_glob(&text, &pattern_match));
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
    }
}

#[cfg(test)]
mod bind_generation_tests {
    use super::*;

    fn filter(field: &str, value: serde_json::Value) -> HashFilter {
        let mut map = serde_json::Map::new();
        map.insert(field.to_string(), value);
        HashFilter::from_json_map(&map, "where").expect("parse")
    }

    /// Generation 0 must stay byte-identical: a single `.where` is the common
    /// case and its generated SDBQL is asserted on in the test suite.
    #[test]
    fn generation_zero_keeps_the_historical_names() {
        let (sql, binds) = filter("status", serde_json::json!("live")).to_sdbql();
        assert!(sql.contains("@status__eq_1"), "{sql}");
        assert!(binds.contains_key("status__eq_1"), "{binds:?}");
    }

    /// The collision: two `.where` hashes on the same field used to mint the
    /// same bind name, so merging the maps left one value for both predicates.
    #[test]
    fn a_higher_generation_avoids_the_first_generations_names() {
        let scope = filter("author_id", serde_json::json!(7));
        let user_filter = filter("author_id", serde_json::json!(99));

        let (_, scope_binds) = scope.to_sdbql();
        let (sql, user_binds) = user_filter.to_sdbql_in_generation(1);

        assert!(
            scope_binds.keys().all(|k| !user_binds.contains_key(k)),
            "generations must not share bind names: {scope_binds:?} vs {user_binds:?}"
        );
        // And the rendered predicate references its own namespace.
        for name in user_binds.keys() {
            assert!(sql.contains(&format!("@{name}")), "{sql} missing @{name}");
        }
    }

    /// Nested groups must all render inside the generation the outer call set,
    /// not fall back to generation 0 partway down.
    #[test]
    fn nested_groups_stay_in_one_generation() {
        let mut map = serde_json::Map::new();
        map.insert(
            "total".to_string(),
            serde_json::json!({"gte": 10, "lt": 50}),
        );
        map.insert("status".to_string(), serde_json::json!("live"));
        let pred = HashFilter::from_json_map(&map, "where").expect("parse");

        let (_, binds) = pred.to_sdbql_in_generation(2);
        assert!(binds.len() >= 3, "{binds:?}");
        assert!(
            binds.keys().all(|k| k.contains("_g2_")),
            "every bind must carry the generation: {binds:?}"
        );
    }

    /// The generation must not leak out of a render into the next one.
    #[test]
    fn generation_is_restored_after_a_render() {
        let pred = filter("status", serde_json::json!("live"));
        let (_, _) = pred.to_sdbql_in_generation(3);
        let (sql, binds) = pred.to_sdbql();
        assert!(sql.contains("@status__eq_1"), "{sql}");
        assert!(binds.contains_key("status__eq_1"), "{binds:?}");
    }
}

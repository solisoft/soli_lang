//! Opt-in project edits for CI. Only rewrite code the parser and linter agree on.
use super::*;
use solilang::ast::{BinaryOp, Expr, ExprKind, Parameter, Stmt, StmtKind, TypeKind};
use solilang::fmt::format_source;
use solilang::lexer::{Scanner, TokenKind};
use std::fs;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Rule {
    Format,
    Membership,
}

impl Rule {
    pub(super) fn parse(name: &str) -> Result<Self> {
        match name {
            "format" => Ok(Self::Format),
            MEMBERSHIP => Ok(Self::Membership),
            _ => Err("unknown_fix_rule"),
        }
    }
}

const MEMBERSHIP: &str = "idiom/prefer-includes";

// Only a predicate whose entire body compares a String parameter with
// string literals. Never collapse calls, getters or repeated property reads.
fn membership(source: &str, params: &[Parameter], mut expr: &Expr) -> Option<String> {
    let mut literals = Vec::new();
    let mut subject = None;
    loop {
        let (next, comparison) = match &expr.kind {
            ExprKind::LogicalOr { left, right } => (Some(left.as_ref()), right.as_ref()),
            _ => (None, expr),
        };
        let ExprKind::Binary {
            left,
            operator: BinaryOp::Equal,
            right,
        } = &comparison.kind
        else {
            return None;
        };
        let (ExprKind::Variable(name), ExprKind::StringLiteral(value)) = (&left.kind, &right.kind)
        else {
            return None;
        };
        if subject
            .replace(name)
            .is_some_and(|previous| previous != name)
        {
            return None;
        }
        // The scanner starts a string span after its opening quote. Take
        // the complete spelling from the comparison instead and
        // require it to lex back to the same literal, including escapes.
        let literal = source
            .get(comparison.span.start_usize()..comparison.span.end_usize())?
            .strip_prefix(name.as_str())?
            .trim_start_matches([' ', '\t'])
            .strip_prefix("==")?
            .trim_start_matches([' ', '\t']);
        let tokens = Scanner::new(literal).scan_tokens().ok()?;
        let [token, eof] = tokens.as_slice() else {
            return None;
        };
        if !matches!(&token.kind,TokenKind::StringLiteral(s) if s==value)
            || !matches!(eof.kind, TokenKind::Eof)
        {
            return None;
        }
        literals.push(literal);
        let Some(left) = next else {
            break;
        };
        expr = left;
    }
    let name = subject?;
    if literals.len() < 3
        || !params.iter().any(|p| {
            p.name == *name && matches!(&p.type_annotation.kind,TypeKind::Named(t) if t=="String")
        })
    {
        return None;
    }
    literals.reverse();
    Some(format!("[{}].includes?({name})", literals.join(", ")))
}

fn lint_edits(source: &str, file: &str) -> Vec<(std::ops::Range<usize>, String)> {
    let mut edits = Vec::new();
    if !source.contains("||") || solilang::lint::ignore::is_locale_file(Path::new(file)) {
        return edits;
    }
    let Ok(program) = solilang::parse(source) else {
        return edits;
    };
    let findings = solilang::lint::Linter::new(source)
        .with_file_path(file)
        .with_known_names(Default::default())
        .lint(&program);
    let mut predicate = |params: &[Parameter], body: &[Stmt]| {
        let [stmt] = body else {
            return;
        };
        let (StmtKind::Expression(expr) | StmtKind::Return(Some(expr))) = &stmt.kind else {
            return;
        };
        if !findings
            .iter()
            .any(|f| f.rule == MEMBERSHIP && f.span == expr.span)
        {
            return;
        }
        let range = expr.span.start_usize()..expr.span.end_usize();
        if source
            .get(range.clone())
            .is_none_or(|s| s.contains(['\n', '\r', '#']))
        {
            return;
        }
        if let Some(replacement) = membership(source, params, expr) {
            edits.push((range, replacement));
        }
    };
    for stmt in &program.statements {
        match &stmt.kind {
            StmtKind::Function(f) => predicate(&f.params, &f.body),
            StmtKind::Class(c) => {
                for m in &c.methods {
                    predicate(&m.params, &m.body);
                }
            }
            _ => {}
        }
    }
    edits.sort_by_key(|(range, _)| range.start);
    if edits.windows(2).any(|pair| pair[0].0.end > pair[1].0.start) {
        return Vec::new();
    }
    edits
}

fn corrected(file: &str, original: &str, only: Option<Rule>) -> Option<(String, usize, bool)> {
    // When formatting is disabled, use the original byte offsets so unrelated
    // whitespace, comments and line endings survive the lint correction.
    let lint_only = only == Some(Rule::Membership);
    let canonical = if lint_only {
        original.to_owned()
    } else {
        format_source(original).ok()?
    };
    let formatted = canonical != original;
    if only != Some(Rule::Format) {
        let edits = lint_edits(&canonical, file);
        if !edits.is_empty() {
            let mut text = canonical.clone();
            for (range, replacement) in edits.iter().rev() {
                text.replace_range(range.clone(), replacement);
            }
            if lint_only {
                solilang::parse(&text).ok()?;
                return Some((text, edits.len(), false));
            }
            if let Ok(candidate) = format_source(&text) {
                if candidate != original && format_source(&candidate).is_ok_and(|s| s == candidate)
                {
                    return Some((candidate, edits.len(), formatted));
                }
            }
        }
    }
    // A rejected lint edit must not block a stable formatting fix.
    if formatted && format_source(&canonical).is_ok_and(|s| s == canonical) {
        return Some((canonical, 0, true));
    }
    None
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Mode {
    Apply,
    Preview,
    Diff,
}

// Compare only changed files, outside the checkout. The directory names
// supply Git's a/ and b/ prefixes even for untracked files.
fn patch(dir: &Path) -> Result<String> {
    let output = git::diff_files(dir, Path::new("a"), Path::new("b"), "--unified=3")?;
    if output.status.code() != Some(1) || output.stdout.is_empty() {
        return Err("diff_failed");
    }
    String::from_utf8(output.stdout).map_err(redact("invalid_diff"))
}

pub(super) enum Scope<'a> {
    All,
    Changed(&'a [Value]),
    Staged,
}

pub(super) fn run(
    mode: Mode,
    only: Option<Rule>,
    scope: Scope<'_>,
    interrupted: &std::sync::atomic::AtomicBool,
) -> Result<(Vec<Value>, Option<String>)> {
    let tmp = tempfile::tempdir().map_err(redact("no_tempdir"))?;
    let copy = tmp.path().join("before");
    let root = std::env::current_dir().map_err(redact("missing_project"))?;
    let files = match scope {
        Scope::All => snapshot(&copy, true)?,
        Scope::Changed(entries) => {
            let selected = entries
                .iter()
                .filter(|entry| entry["kind"] != "D")
                .filter_map(|entry| entry["file"].as_str())
                .map(Path::new)
                .collect();
            snapshot_selected(&copy, true, Some(&selected))?
        }
        Scope::Staged => git::snapshot_staged(&copy)?,
    };
    // Preflight the complete selection before any write. The atomic writer
    // also checks the original bytes again when replacing each file.
    if matches!(scope, Scope::Staged) && mode == Mode::Apply {
        let work = tmp.path().join("working");
        let selected = files.iter().map(Path::new).collect();
        snapshot_selected(&work, true, Some(&selected))?;
        for file in &files {
            let indexed = fs::read(copy.join(file)).map_err(redact("invalid_source"))?;
            if !fs::read(work.join(file)).is_ok_and(|bytes| bytes == indexed) {
                return Err("unstaged_changes");
            }
        }
    }
    let mut fixes = Vec::new();
    for file in files {
        if !file.ends_with(".sl") || file.rsplit('/').skip(1).any(|part| part.starts_with('_')) {
            continue;
        }
        if file.split('/').any(|part| matches!(part, "" | "." | "..")) {
            return Err("invalid_path");
        }
        let original = fs::read_to_string(copy.join(&file)).map_err(redact("invalid_source"))?;
        let Some((replacement, count, formatted)) = corrected(&file, &original, only) else {
            continue;
        };
        if interrupted.load(std::sync::atomic::Ordering::Relaxed) {
            break;
        }
        let path = root.join(&file);
        let mut rules = Vec::new();
        if formatted {
            rules.push("format");
        }
        if count > 0 {
            rules.push(MEMBERSHIP);
        }
        let mut entry = json!({"file":file,"rules":rules,"lint_edits":count});
        if mode != Mode::Apply {
            if mode == Mode::Diff {
                for (side, content) in [("a", &original), ("b", &replacement)] {
                    let path = tmp.path().join(side).join(&file);
                    fs::create_dir_all(path.parent().ok_or("invalid_path")?)
                        .and_then(|_| fs::write(path, content))
                        .map_err(redact("diff_failed"))?;
                }
            }
            // Report locations without leaking source text into CI logs.
            let common = original
                .split_inclusive('\n')
                .zip(replacement.split_inclusive('\n'))
                .take_while(|(a, b)| a == b)
                .count();
            entry["first_changed_line"] = json!(common + 1);
            entry["status"] = json!("proposed");
        } else {
            // replace_project_file checks original bytes, ownership and hard links,
            // preserves permissions and atomically renames a staged file.
            let saved = fs::canonicalize(&path).is_ok_and(|p| p == path)
                && solilang::module::replace_project_file(&path, &original, &replacement).is_ok();
            entry["status"] = json!(if saved { "applied" } else { "write_failed" });
        }
        fixes.push(entry);
    }
    let diff = match mode {
        Mode::Diff if fixes.is_empty() => Some(String::new()),
        Mode::Diff => Some(patch(tmp.path())?),
        _ => None,
    };
    Ok((fixes, diff))
}

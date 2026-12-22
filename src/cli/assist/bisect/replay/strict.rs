//! Compare test guards against first_bad before accepting a local repair.
//! Source expressions and test identities stay in memory.
use super::*;
use solilang::{
    ast::{expr::Argument, walk, Expr, ExprKind, StmtKind},
    lexer::Scanner,
    parser::Parser,
};

#[derive(Default)]
struct Guards {
    assertions: BTreeMap<String, Vec<u32>>,
    exits: BTreeMap<String, Vec<u32>>,
}

fn normalized(mut value: Value) -> String {
    fn clean(value: &mut Value) {
        match value {
            Value::Array(items) => items.iter_mut().for_each(clean),
            Value::Object(fields) => {
                fields.remove("span");
                fields.remove("source_path");
                fields.values_mut().for_each(clean);
            }
            _ => {}
        }
    }
    clean(&mut value);
    value.to_string()
}

fn assertion(expr: &Expr) -> bool {
    security::bare_call(expr).is_some_and(|(name, _)| {
        name == "assert" || name.starts_with("assert_") || name == "expect"
    })
}

fn guards(source: &str) -> Result<Guards> {
    let tokens = Scanner::new(source)
        .scan_tokens()
        .map_err(redact("strict_parse_failed"))?;
    let program = Parser::new(tokens)
        .parse()
        .map_err(redact("strict_parse_failed"))?;
    let mut guards = Guards::default();
    // Preserve the enclosing statement so guarding an assertion with a
    // false condition or swallowing an exception is also a change.
    walk::walk_program(&program, &mut |_| {}, &mut |expr| {
        let Some((kind, args)) = security::bare_call(expr) else {
            return;
        };
        if !matches!(
            kind,
            "test" | "it" | "scenario" | "before_each" | "after_each" | "before_all" | "after_all"
        ) {
            return;
        }
        let Some(body) = args.iter().find_map(|arg| {
            let (Argument::Block(block) | Argument::Positional(block)) = arg else {
                return None;
            };
            if let ExprKind::Lambda { body, .. } = &block.kind {
                Some(body)
            } else {
                None
            }
        }) else {
            return;
        };
        let name = args.first().and_then(|arg| {
            if let Argument::Positional(e) = arg {
                Some(&e.kind)
            } else {
                None
            }
        });
        let scope = normalized(json!([kind, name]));
        for stmt in body.iter() {
            let mut check = false;
            walk::walk_stmt(
                stmt,
                &mut |s| {
                    if matches!(s.kind, StmtKind::Return(_)) {
                        guards
                            .exits
                            .entry(scope.clone())
                            .or_default()
                            .push(s.span.line);
                    }
                },
                &mut |e| {
                    check |= assertion(e);
                },
            );
            if check {
                let key = normalized(json!([scope, stmt]));
                guards
                    .assertions
                    .entry(key)
                    .or_default()
                    .push(stmt.span.line);
            }
        }
    });
    Ok(guards)
}

fn files(root: &Path) -> Result<BTreeSet<String>> {
    let mut files = BTreeSet::new();
    for entry in walkdir::WalkDir::new(root) {
        let entry = entry.map_err(redact("unreadable_file"))?;
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry
            .path()
            .strip_prefix(root)
            .map_err(redact("invalid_path"))?;
        if matches!(
            path.extension().and_then(|s| s.to_str()),
            Some("sl" | "slv" | "sli")
        ) {
            files.insert(
                path.to_str()
                    .ok_or("invalid_path")?
                    .replace(std::path::MAIN_SEPARATOR, "/"),
            );
        }
    }
    Ok(files)
}

pub(super) fn review(commit: &str, local: &Path) -> Result<Vec<Value>> {
    let original = tempfile::tempdir().map_err(redact("no_tempdir"))?;
    git::snapshot_project(original.path(), commit)?;
    let mut issues = Vec::new();
    let before = files(original.path())?;
    let after = files(local)?;
    for file in before.union(&after) {
        let test = (file.starts_with("tests/") && file.ends_with(".sl"))
            || (file.starts_with("app/features/") && file.ends_with("_spec.sl"));
        if !test
            && !["app/", "config/", "lib/"]
                .iter()
                .any(|prefix| file.starts_with(prefix))
        {
            continue;
        }
        let read = |root: &Path, exists: bool| {
            if exists {
                fs::read_to_string(root.join(file)).map_err(redact("invalid_source"))
            } else {
                Ok(String::new())
            }
        };
        let old = read(original.path(), before.contains(file))?;
        let new = read(local, after.contains(file))?;
        if old == new {
            continue;
        }
        if !test {
            if solilang::coverage::opts_out_of_coverage(&new)
                && !solilang::coverage::opts_out_of_coverage(&old)
            {
                issues.push(json!({"code":"coverage_disabled","file":file}));
            }
            continue;
        }
        let a = guards(&old)?;
        let b = guards(&new)?;
        for (key, lines) in &a.assertions {
            let retained = b.assertions.get(key).map_or(0, Vec::len);
            for line in lines.iter().skip(retained) {
                issues.push(
                    json!({"code":"assertion_removed_or_changed","file":file,"old_line":line}),
                );
            }
        }
        for (key, lines) in &b.exits {
            let existing = a.exits.get(key).map_or(0, Vec::len);
            for line in lines.iter().skip(existing) {
                issues.push(json!({"code":"new_test_return","file":file,"line":line}));
            }
        }
    }
    Ok(issues)
}

pub(super) fn weaker(required: &Cases, local: &Cases) -> Vec<Value> {
    let mut issues = Vec::new();
    for (key, previous) in required {
        // Match largest counts first for duplicate case names. A newly added
        // case must not lower the minimum for the original cases.
        for (old, new) in previous.iter().rev().zip(local[key].iter().rev()) {
            if new < old {
                let identity: Value = serde_json::from_str(key).unwrap_or_default();
                issues.push(
                    json!({"code":"fewer_assertions","file":identity[0],"before":old,"after":new}),
                );
            }
        }
    }
    issues
}

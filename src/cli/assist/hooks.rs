//! Repository-local Git hooks. Ownership requires an exact script match.
use super::*;
use std::{
    fs,
    io::{ErrorKind, Write},
    path::PathBuf,
};

const HOOKS: [(&str, &str); 2] = [
    (
        "pre-commit",
        r#"#!/bin/sh
# Managed by soli hooks
patch=$(soli ci --fix --staged --diff) || exit $?
if [ -n "$patch" ]; then
  echo "Review staged corrections with soli ci --fix --staged --diff" >&2
  exit 1
fi
"#,
    ),
    (
        "pre-push",
        r#"#!/bin/sh
# Managed by soli hooks
cat >/dev/null || exit 1
exec soli verify </dev/null >&2
"#,
    ),
];

fn directory() -> Result<PathBuf> {
    let output = git::git(&[
        "rev-parse",
        "--path-format=absolute",
        "--show-toplevel",
        "--git-common-dir",
        "--git-path",
        "hooks",
    ])?;
    let mut parts = output.lines().map(PathBuf::from);
    let root = parts.next().ok_or("invalid_hooks_path")?;
    let common = parts.next().ok_or("invalid_hooks_path")?;
    let dir = parts.next().ok_or("invalid_hooks_path")?;
    if parts.next().is_some() || !dir.is_absolute() {
        return Err("invalid_hooks_path");
    }
    if std::env::current_dir().map_err(redact("missing_project"))? != root {
        return Err("run_from_repository_root");
    }
    // A global core.hooksPath can serve many unrelated repositories.
    if dir != common.join("hooks")
        && (!dir.starts_with(&root) || dir == root || dir.starts_with(&common))
    {
        return Err("external_hooks_path");
    }
    for ancestor in dir.ancestors() {
        if ancestor.is_symlink()
            || ancestor
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err("invalid_hooks_path");
        }
        if ancestor == root || ancestor == common {
            break;
        }
    }
    Ok(dir)
}

fn state(path: &Path, script: &str) -> Result<&'static str> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok("missing"),
        Err(_) => return Err("hook_unreadable"),
    };
    if !meta.is_file()
        || meta.len() != script.len() as u64
        || fs::read(path).map_err(redact("hook_unreadable"))? != script.as_bytes()
    {
        return Ok("conflict");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o111 == 0 {
            return Ok("disabled");
        }
    }
    Ok("installed")
}

fn install(dir: &Path, path: &Path, script: &str) -> Result<()> {
    fs::create_dir_all(dir).map_err(redact("hook_write_failed"))?;
    let mut temp = tempfile::NamedTempFile::new_in(dir).map_err(redact("hook_write_failed"))?;
    temp.write_all(script.as_bytes())
        .map_err(redact("hook_write_failed"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temp.as_file()
            .set_permissions(fs::Permissions::from_mode(0o755))
            .map_err(redact("hook_write_failed"))?;
    }
    temp.persist_noclobber(path)
        .map_err(redact("hook_write_failed"))?;
    Ok(())
}

pub(super) fn run(args: &[&str]) -> Result<Value> {
    let [action @ ("install" | "status" | "uninstall"), flags @ ..] = args else {
        return Err("invalid_arguments");
    };
    let selected = match flags {
        [] => &HOOKS[..],
        ["--pre-commit"] => &HOOKS[..1],
        ["--pre-push"] => &HOOKS[1..],
        _ => return Err("invalid_arguments"),
    };
    let dir = directory()?;
    let mut hooks = json!({});
    let mut blocked = false;
    for &(name, script) in selected {
        let status = state(&dir.join(name), script)?;
        blocked |= status == "conflict" || (status == "disabled" && *action == "install");
        hooks[name] = json!(status);
    }
    let mut report = json!({"schema":1,"exit":0,"status":"ok","action":action,"hooks":hooks});
    if *action == "status" {
        return Ok(report);
    }
    if blocked {
        report["exit"] = json!(2);
        report["status"] = json!("incomplete");
        report["reason"] = json!("hook_conflict");
        return Ok(report);
    }
    for &(name, script) in selected {
        let path = dir.join(name);
        let missing = report["hooks"][name] == "missing";
        if *action == "install" && missing {
            install(&dir, &path, script)?;
            report["hooks"][name] = json!("installed");
        } else if *action == "uninstall" && !missing {
            if state(&path, script)? == "conflict" {
                return Err("hook_conflict");
            }
            fs::remove_file(path).map_err(redact("hook_remove_failed"))?;
            report["hooks"][name] = json!("removed");
        }
    }
    Ok(report)
}

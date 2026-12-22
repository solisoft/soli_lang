use super::*;
use std::{
    fs,
    io::{BufRead, BufReader, Read, Seek, Write},
    process::Command,
};

pub(super) fn git(args: &[&str]) -> Result<String> {
    let out = Command::new("git")
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .output()
        .map_err(redact("git_unavailable"))?;
    if !out.status.success() {
        return Err("git_unavailable");
    }
    String::from_utf8(out.stdout).map_err(redact("invalid_path"))
}

pub(super) fn resolve(reference: &str) -> Result<String> {
    git(&[
        "rev-parse",
        "--verify",
        "--end-of-options",
        &format!("{reference}^{{commit}}"),
    ])
    .map(|s| s.trim().to_owned())
    .map_err(redact("missing_revision"))
}

pub(super) fn changes(base: Option<&str>) -> Result<(Option<String>, Vec<Value>)> {
    let mut result = vec![];
    let head = git(&["rev-parse", "--verify", "HEAD"]).ok();
    let mut revision = head.as_deref().map(|s| s.trim().to_owned());
    let mut ranges = vec![];
    if let Some(rev) = base {
        let hash = git(&[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{rev}^{{commit}}"),
        ])
        .map_err(redact("missing_base"))?;
        let merge = git(&["merge-base", "HEAD", hash.trim()]).map_err(redact("missing_base"))?;
        revision = Some(merge.trim().to_owned());
        ranges.push(("base", vec![merge.trim().to_owned(), "HEAD".into()]));
    }
    let mut index = vec!["--cached".to_owned()];
    if head.is_some() {
        index.push("HEAD".into())
    }
    ranges.push(("index", index));
    ranges.push(("worktree", vec![]));
    for (area, range) in ranges {
        let mut args = vec![
            "diff",
            "--relative",
            "--name-status",
            "--no-ext-diff",
            "--find-renames",
            "-z",
        ];
        args.extend(range.iter().map(String::as_str));
        args.extend(["--", "."]);
        let diff = git(&args)?;
        let mut entries = diff.split_terminator('\0');
        while let Some(kind) = entries.next() {
            let first = entries.next().ok_or("invalid_diff")?;
            let (old, file) = if kind.starts_with(['R', 'C']) {
                (Some(first), entries.next().ok_or("invalid_diff")?)
            } else {
                (None, first)
            };
            if allowed(Path::new(file)) || old.is_some_and(|p| allowed(Path::new(p))) {
                result.push(json!({"area":area,"kind":kind,"file":file,"from":old}));
            }
        }
    }
    let untracked = git(&[
        "ls-files",
        "--others",
        "--exclude-standard",
        "-z",
        "--",
        ".",
    ])?;
    for file in untracked
        .split_terminator('\0')
        .filter(|f| allowed(Path::new(f)))
    {
        result.push(json!({"area":"untracked","kind":"?","file":file}));
    }
    Ok((revision, result))
}

/// Read only regular source blobs from the committed tree. Do not run checkout
/// filters, follow symlinks, or disturb the index or working directory.
pub(super) fn snapshot_revision(root: &Path, revision: &str) -> Result<Vec<String>> {
    snapshot_sources(root, revision, |_| true)
}

pub(super) fn snapshot_sources(
    root: &Path,
    revision: &str,
    include: impl Fn(&str) -> bool,
) -> Result<Vec<String>> {
    let tree = git(&["ls-tree", "-rz", revision, "--", "app", "config", "lib"])?;
    let mut paths = Vec::new();
    let mut links = Vec::new();
    let mut ids = tempfile::tempfile().map_err(redact("snapshot_failed"))?;
    for entry in tree.split_terminator('\0') {
        let (header, path) = entry.split_once('\t').ok_or("invalid_tree")?;
        if !allowed(Path::new(path)) || !include(path) {
            continue;
        }
        if header.starts_with("120000 ") {
            links.push(path.to_owned());
        } else if header.starts_with("100") && impact::source(path) {
            let id = header.split_whitespace().nth(2).ok_or("invalid_tree")?;
            writeln!(ids, "{id}").map_err(redact("snapshot_failed"))?;
            paths.push(path);
        }
    }
    copy_blobs(root, ids, paths)?;
    Ok(links)
}

// Use the blob IDs from one index diff. Disabling rename detection gives
// exactly one path per record and represents renames as delete + add.
pub(super) fn snapshot_staged(root: &Path) -> Result<Vec<String>> {
    let raw = git(&[
        "diff",
        "--cached",
        "--raw",
        "--relative",
        "--no-abbrev",
        "--no-renames",
        "--no-ext-diff",
        "-z",
        "--",
        ".",
    ])?;
    let mut entries = raw.split_terminator('\0');
    let mut paths = Vec::new();
    let mut ids = tempfile::tempfile().map_err(redact("snapshot_failed"))?;
    while let Some(header) = entries.next() {
        let path = entries.next().ok_or("invalid_diff")?;
        let mut fields = header.split_whitespace();
        let mode = fields.nth(1).ok_or("invalid_diff")?;
        let id = fields.nth(1).ok_or("invalid_diff")?;
        let status = fields.next().ok_or("invalid_diff")?;
        if status == "U" {
            return Err("unmerged_index");
        }
        if status == "D"
            || !path.ends_with(".sl")
            || !allowed(Path::new(path))
            || path.rsplit('/').skip(1).any(|part| part.starts_with('_'))
        {
            continue;
        }
        if !mode.starts_with("100") {
            return Err("linked_source");
        }
        writeln!(ids, "{id}").map_err(redact("snapshot_failed"))?;
        paths.push(path.to_owned());
    }
    copy_blobs(root, ids, paths.iter().map(String::as_str))?;
    paths.sort();
    Ok(paths)
}

fn copy_blobs<'a>(
    root: &Path,
    mut ids: fs::File,
    paths: impl IntoIterator<Item = &'a str>,
) -> Result<()> {
    fs::create_dir_all(root).map_err(redact("snapshot_failed"))?;
    ids.rewind().map_err(redact("snapshot_failed"))?;
    // A project may include large binary fixtures. Keep the batch off the heap.
    let mut batch = tempfile::tempfile().map_err(redact("snapshot_failed"))?;
    let output = Command::new("git")
        .args(["cat-file", "--batch"])
        .stdout(batch.try_clone().map_err(redact("snapshot_failed"))?)
        .stdin(ids)
        .output()
        .map_err(redact("git_unavailable"))?;
    if !output.status.success() {
        return Err("missing_blob");
    }
    batch.rewind().map_err(redact("snapshot_failed"))?;
    let mut data = BufReader::new(batch);
    for path in paths {
        let mut header = String::new();
        data.read_line(&mut header)
            .map_err(redact("invalid_blob"))?;
        let size = header
            .split_whitespace()
            .nth(2)
            .and_then(|n| n.parse::<usize>().ok())
            .ok_or("invalid_blob")?;
        let dest = root.join(path);
        fs::create_dir_all(dest.parent().ok_or("invalid_path")?)
            .map_err(redact("snapshot_failed"))?;
        let mut file = fs::File::create(dest).map_err(redact("snapshot_failed"))?;
        let copied = std::io::copy(&mut data.by_ref().take(size as u64), &mut file)
            .map_err(redact("snapshot_failed"))?;
        let mut delimiter = [0];
        data.read_exact(&mut delimiter)
            .map_err(redact("invalid_blob"))?;
        if copied != size as u64 || delimiter[0] != b'\n' {
            return Err("invalid_blob");
        }
    }
    Ok(())
}

/// Export the current project subtree without materializing a Git checkout.
pub(super) fn snapshot_project(root: &Path, revision: &str) -> Result<()> {
    snapshot_project_where(root, revision, |_| true)
}

pub(super) fn snapshot_project_where(
    root: &Path,
    revision: &str,
    include: impl Fn(&Path) -> bool,
) -> Result<()> {
    let tree = git(&["ls-tree", "-rz", revision, "--", "."])?;
    let mut ids = tempfile::tempfile().map_err(redact("snapshot_failed"))?;
    let mut paths = Vec::new();
    #[cfg(unix)]
    let mut executables = Vec::new();
    for entry in tree.split_terminator('\0') {
        let (header, path) = entry.split_once('\t').ok_or("invalid_tree")?;
        let rel = Path::new(path);
        if !rel
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)))
        {
            return Err("invalid_path");
        }
        if !allowed(rel) || !include(rel) {
            continue;
        }
        let mut fields = header.split_whitespace();
        let mode = fields.next().ok_or("invalid_tree")?;
        if !matches!(mode, "100644" | "100755") {
            return Err("unsupported_tree_entry");
        }
        #[cfg(unix)]
        if mode == "100755" {
            executables.push(path);
        }
        let id = fields.nth(1).ok_or("invalid_tree")?;
        writeln!(ids, "{id}").map_err(redact("snapshot_failed"))?;
        paths.push(path);
    }
    if !paths.iter().any(|p| {
        (p.starts_with("tests/") && p.ends_with(".sl"))
            || (p.starts_with("app/features/") && p.ends_with("_spec.sl"))
    }) {
        return Err("no_tests");
    }
    copy_blobs(root, ids, paths)?;
    #[cfg(unix)]
    for path in executables {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(root.join(path), fs::Permissions::from_mode(0o700))
            .map_err(redact("snapshot_failed"))?;
    }
    Ok(())
}

// Compare snapshots outside the checkout, without user diff drivers or filters.
pub(super) fn diff_files(
    dir: &Path,
    old: &Path,
    new: &Path,
    context: &str,
) -> Result<std::process::Output> {
    let output = std::process::Command::new("git")
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("empty.gitconfig"))
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env("GIT_CEILING_DIRECTORIES", dir)
        .env("LC_ALL", "C")
        .args([
            "diff",
            "--no-index",
            "--no-prefix",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            "--text",
            context,
            "--",
        ])
        .arg(old)
        .arg(new)
        .output()
        .map_err(redact("git_unavailable"))?;
    Ok(output)
}

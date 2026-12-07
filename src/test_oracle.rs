//! What the tree-walker answered, for the tests that compared the VM with it.
//!
//! Each answer is a file in `tests/fixtures/tree_oracle/unit/`, named after a
//! hash of what was asked (`key`: the source and its inputs). Run the tests
//! with `SOLI_RECORD_TREE_ORACLE=1` on a build that still has the tree-walker
//! to (re)write them; without it, a missing answer fails the test.

use std::path::PathBuf;

fn answer_path(key: &str) -> PathBuf {
    // FNV-1a: stable across builds and platforms, unlike `DefaultHasher`.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in key.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/tree_oracle/unit")
        .join(format!("{hash:016x}.txt"))
}

fn recording() -> bool {
    std::env::var("SOLI_RECORD_TREE_ORACLE").is_ok_and(|v| v == "1")
}

/// The tree-walker's answer to `key`: `record` runs it when recording, the
/// frozen file answers otherwise. `Ok` is what it rendered or returned,
/// `Err` the error it raised, as text.
pub(crate) fn tree(
    key: &str,
    record: impl FnOnce() -> Result<String, String>,
) -> Result<String, String> {
    let path = answer_path(key);
    if recording() {
        let text = match record() {
            Ok(out) => format!("ok\n{out}"),
            Err(err) => format!("err\n{err}"),
        };
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)
                .unwrap_or_else(|e| panic!("oracle dir {}: {e}", dir.display()));
        }
        std::fs::write(&path, text)
            .unwrap_or_else(|e| panic!("write the oracle {}: {e}", path.display()));
    }
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "no frozen tree-walker answer at {} ({e}); record it with \
             SOLI_RECORD_TREE_ORACLE=1 on a build that has the tree-walker\n{key}",
            path.display()
        )
    });
    match text.split_once('\n') {
        Some(("ok", out)) => Ok(out.to_string()),
        Some(("err", err)) => Err(err.to_string()),
        _ => panic!("malformed oracle {}", path.display()),
    }
}

/// [`tree`] once the code that answered is gone: the frozen answer only.
pub(crate) fn frozen(key: &str) -> Result<String, String> {
    tree(key, || {
        panic!("{key}: the tree-walker is gone, nothing can record this answer")
    })
}

//! What the tree-walker answered, for the tests that compared the VM with it.
//!
//! Each answer is a file in `tests/fixtures/tree_oracle/unit/`, named after a
//! hash of what was asked (`key`: the source and its inputs), recorded
//! before the tree-walker was removed.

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

/// The tree-walker's answer to `key`, frozen before it was removed: `Ok` is
/// what it rendered or returned, `Err` the error it raised, as text. A key
/// with no answer fails the test: nothing can record one any more.
pub(crate) fn frozen(key: &str) -> Result<String, String> {
    let path = answer_path(key);
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "no frozen tree-walker answer at {} ({e}): the tree-walker is gone, \
             nothing can record one\n{key}",
            path.display()
        )
    });
    // A Windows checkout may turn the file's line ends into CRLF.
    let text = text.replace("\r\n", "\n");
    match text.split_once('\n') {
        Some(("ok", out)) => Ok(out.to_string()),
        Some(("err", err)) => Err(err.to_string()),
        _ => panic!("malformed oracle {}", path.display()),
    }
}

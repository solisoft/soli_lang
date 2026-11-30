pub(crate) use soli_syntax::{ast, lexer, parser};

pub mod data;
pub mod reporter;
pub mod tracker;

pub use data::*;
pub use reporter::CoverageReporter;
pub use tracker::{
    clear_global_coverage_tracker, get_global_coverage_tracker, global_coverage_tracker_installed,
    set_global_coverage_tracker, CoverageTracker,
};

/// The directive that keeps a file out of the coverage report: `# coverage: off`
/// on a line of its leading comment block, the place `# order: N` and
/// `# scope_only: true` sit in a middleware. For code an app carries but does
/// not own — `soli new --eui` writes it above the 17 000-line widget
/// catalogue, which the framework tests — so the report measures the app.
pub const COVERAGE_OFF_DIRECTIVE: &str = "# coverage: off";

/// Whether `source` opts out of coverage with [`COVERAGE_OFF_DIRECTIVE`] in
/// its leading comment block (blank lines allowed; the first code line ends
/// the block).
pub fn opts_out_of_coverage(source: &str) -> bool {
    for line in source.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if !line.starts_with('#') {
            return false;
        }
        if line == COVERAGE_OFF_DIRECTIVE
            || line
                .strip_prefix(COVERAGE_OFF_DIRECTIVE)
                .is_some_and(|rest| rest.starts_with([' ', '\t', '—', '-']))
        {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod directive_tests {
    use super::opts_out_of_coverage;

    #[test]
    fn the_directive_counts_only_in_the_leading_comment_block() {
        assert!(opts_out_of_coverage("# coverage: off\ndef f\nend\n"));
        assert!(opts_out_of_coverage(
            "# Vendored.\n\n# coverage: off — tested upstream\ndef f\nend\n"
        ));
        assert!(!opts_out_of_coverage("def f\nend\n# coverage: off\n"));
        assert!(!opts_out_of_coverage(
            "# coverage: offline docs\ndef f\nend\n"
        ));
        assert!(!opts_out_of_coverage("# coverage is fine\n"));
    }
}

/// The key a file is recorded under in coverage, for both the registration
/// walk (which supplies the denominator) and the line hits (the numerator).
///
/// Absolute, so a walk that hands out relative paths and a loader that hands
/// out absolute ones agree — and deliberately NOT `canonicalize`, which
/// resolves symlinks. An app that shares code by symlinking it in (cosywee's
/// `bin/link_configurateur.sh` links one configurateur tree into b2b and b2c)
/// otherwise gets two entries per shared file: the walk finds
/// `<app>/app/models/product.sl` and registers every executable line there,
/// while a canonicalized loader path sends the hits to
/// `<shared>/app/models/product.sl`. The report then shows the same file
/// twice — once at its real coverage, once at 100% — and counts its lines
/// twice in the total.
///
/// `..` segments are left alone, since resolving them means resolving
/// symlinks, which is the thing this avoids.
pub fn coverage_path_key(path: &std::path::Path) -> std::path::PathBuf {
    if is_normalized_absolute(path) {
        return path.to_path_buf();
    }
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

/// [`coverage_path_key`] for a path the caller owns: an already-normalized
/// absolute path is kept as it is, without a copy.
///
/// The server re-sets the interpreter's source path on every middleware and
/// controller call, and `std::path::absolute` walks the path component by
/// component into a fresh buffer even when there is nothing to change — 1.7%
/// of the CPU of a plaintext route, coverage on or off.
pub fn coverage_path_key_owned(path: std::path::PathBuf) -> std::path::PathBuf {
    if is_normalized_absolute(&path) {
        return path;
    }
    coverage_path_key(&path)
}

/// Whether `std::path::absolute` would hand `path` back unchanged: absolute,
/// with no empty segment (`//`) and no `.` segment, which are the two things
/// it rewrites in an absolute path. `..` is kept by `absolute` too.
fn is_normalized_absolute(path: &std::path::Path) -> bool {
    if !path.is_absolute() {
        return false;
    }
    let bytes = path.as_os_str().as_encoded_bytes();
    !bytes.windows(2).any(|w| w == b"//")
        && !bytes.windows(3).any(|w| w == b"/./")
        && !bytes.ends_with(b"/.")
}

#[cfg(test)]
mod key_tests {
    use super::coverage_path_key;

    /// The regression, in one line: `canonicalize` here resolved the link and
    /// gave the shared tree's path, while the source walk kept the app's own.
    /// One file, two keys, two rows in the report.
    #[test]
    #[cfg(unix)]
    fn a_symlinked_source_is_keyed_by_the_app_s_own_path() {
        let dir = tempfile::TempDir::new().unwrap();
        let shared = dir.path().join("shared.sl");
        std::fs::write(&shared, "def f()\n  1\nend\n").unwrap();
        let linked = dir.path().join("linked.sl");
        std::os::unix::fs::symlink(&shared, &linked).unwrap();

        assert_eq!(coverage_path_key(&linked), linked);
        assert_ne!(coverage_path_key(&linked), coverage_path_key(&shared));
    }

    /// The fast path must give exactly what `std::path::absolute` gives, or a
    /// file would be keyed twice.
    #[test]
    #[cfg(unix)]
    fn the_fast_path_agrees_with_std_absolute() {
        for raw in [
            "/srv/app/models/post.sl",
            "/srv/app/../shared/post.sl",
            "/srv/app/",
            "/srv//app/post.sl",
            "//srv/app/post.sl",
            "///srv/app/post.sl",
            "/srv/./app/post.sl",
            "/srv/app/.",
            "/.",
            "/",
            "/srv/.hidden/post.sl",
            "/srv/app/post.sl.",
            "app/models/post.sl",
            "./app/post.sl",
        ] {
            let path = std::path::Path::new(raw);
            let expected = std::path::absolute(path).unwrap();
            assert_eq!(coverage_path_key(path), expected, "{raw}");
            assert_eq!(
                super::coverage_path_key_owned(path.to_path_buf()),
                expected,
                "{raw} (owned)"
            );
        }
    }

    /// Relative and absolute spellings of one file still have to meet: the
    /// walk and the loader do not always agree on which they hand over.
    #[test]
    fn a_relative_path_is_keyed_absolutely() {
        let key = coverage_path_key(std::path::Path::new("app/models/product.sl"));
        assert!(key.is_absolute());
        assert_eq!(
            key,
            std::env::current_dir()
                .unwrap()
                .join("app/models/product.sl")
        );
    }
}

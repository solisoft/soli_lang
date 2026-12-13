//! Link the `soli` executable as a fixed-address (non-PIE) binary on Linux.
//!
//! As a position-independent executable it carried 160,000 relative
//! relocations, and the loader wrote every one of them at each start: 3.3 MB of
//! `.data.rel.ro`, about 800 copy-on-write page faults, 2.5 ms before `main`.
//! That was most of the start of a script (`soli -e 1`: 6.8 ms → 2.8 ms with
//! the type checker's own fix) and of every `soli build tool.sl` executable.
//! Linked at a fixed address there is nothing to relocate, and pages load
//! when first touched.
//!
//! The trade-off, chosen deliberately: the executable's own image is no
//! longer randomised (ASLR). Shared libraries, the stack, the heap and JIT
//! memory still are. The code is still compiled position-independent; only
//! the final link changes, and only for the binaries — the library and its
//! tests are untouched. macOS (which requires PIE on arm64) and Windows are
//! not affected.

fn main() -> std::io::Result<()> {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux") {
        println!("cargo:rustc-link-arg-bins=-no-pie");
    }
    build_info()
}

fn git(args: &[&str]) -> Option<String> {
    let out = std::process::Command::new("git").args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

// Hash the compiler/runtime sources even in an exported tree without Git.
// Length framing keeps path and content boundaries unambiguous.
fn hash_sources(path: &std::path::Path, hash: &mut sha2::Sha256) -> std::io::Result<()> {
    use sha2::Digest;
    if path.is_symlink() {
        return Ok(());
    }
    if path.is_dir() {
        let mut files = std::fs::read_dir(path)?
            .map(|e| e.map(|entry| entry.path()))
            .collect::<Result<Vec<_>, _>>()?;
        files.sort();
        for file in files {
            if !file.ends_with("target") && !file.ends_with(".git") {
                hash_sources(&file, hash)?;
            }
        }
    } else if path.extension().is_some_and(|ext| ext == "rs")
        || path.ends_with("Cargo.toml")
        || path.ends_with("Cargo.lock")
    {
        let name = path.to_string_lossy().replace('\\', "/");
        let bytes = std::fs::read(path)?;
        hash.update((name.len() as u64).to_le_bytes());
        hash.update(name);
        hash.update((bytes.len() as u64).to_le_bytes());
        hash.update(bytes);
    }
    Ok(())
}

fn build_info() -> std::io::Result<()> {
    use sha2::Digest;
    use std::{env, path::Path};
    let mut hash = sha2::Sha256::new();
    for path in [
        "build.rs",
        "Cargo.toml",
        "Cargo.lock",
        "src",
        "crates",
        "pdf",
        "yaml",
    ] {
        println!("cargo:rerun-if-changed={path}");
        if Path::new(path).exists() {
            hash_sources(Path::new(path), &mut hash)?;
        }
    }
    println!("cargo:rustc-env=SOLI_SOURCE_SHA256={:x}", hash.finalize());
    for name in ["SOLI_BUILD_COMMIT", "SOLI_BUILD_DIRTY"] {
        println!("cargo:rerun-if-env-changed={name}");
    }
    let mut commit = env::var("SOLI_BUILD_COMMIT").ok();
    let mut dirty = env::var("SOLI_BUILD_DIRTY").ok();
    if commit.is_none() && Path::new(".soli-build-info").is_file() {
        println!("cargo:rerun-if-changed=.soli-build-info");
        let stamp = std::fs::read_to_string(".soli-build-info")?;
        if let Some((rev, state)) = stamp.trim().split_once(' ') {
            commit = Some(rev.to_owned());
            dirty = dirty.or_else(|| Some(state.to_owned()));
        }
    }
    if commit.is_none() && Path::new(".git").exists() {
        let mut files = vec![
            "HEAD".to_string(),
            "index".to_string(),
            "packed-refs".to_string(),
        ];
        files.extend(git(&["symbolic-ref", "-q", "HEAD"]));
        for file in files {
            if let Some(path) =
                git(&["rev-parse", "--git-path", &file]).filter(|p| Path::new(p).exists())
            {
                println!("cargo:rerun-if-changed={path}");
            }
        }
        commit = git(&["rev-parse", "HEAD"]);
        dirty = dirty.or_else(|| {
            git(&[
                "--no-optional-locks",
                "status",
                "--porcelain",
                "--untracked-files=no",
            ])
            .map(|s| (!s.is_empty()).to_string())
        });
    }
    let commit = commit
        .filter(|s| (7..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .unwrap_or_else(|| "unknown".into());
    let state = match dirty.as_deref() {
        Some("1" | "true") => "dirty",
        Some("0" | "false") => "clean",
        _ => "unknown",
    };
    println!("cargo:rustc-env=SOLI_REVISION={commit}");
    println!("cargo:rustc-env=SOLI_TREE={state}");
    for key in ["PROFILE", "TARGET", "OPT_LEVEL", "DEBUG"] {
        println!(
            "cargo:rustc-env=SOLI_{key}={}",
            env::var(key).unwrap_or_default()
        );
    }
    let mut features = env::vars_os()
        .filter_map(|(k, _)| {
            k.to_str()?
                .strip_prefix("CARGO_FEATURE_")
                .map(str::to_lowercase)
        })
        .collect::<Vec<_>>();
    features.sort();
    println!("cargo:rustc-env=SOLI_FEATURES={}", features.join(","));
    Ok(())
}

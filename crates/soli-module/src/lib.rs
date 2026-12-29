//! Module system for Solilang.
//!
//! This module provides:
//! - Import/export resolution
//! - Package file (soli.toml) parsing
//! - Module dependency graph building
//! - Circular dependency detection

pub mod builder;
pub mod credentials;
pub mod hooks;
// `soli deploy` drives the system `ssh` and `rsync`, so it is Unix-only.
// Deploying to a remote server is a server-ops feature a Windows desktop
// build has no use for, and a build can drop it with the `ssh` feature.
#[cfg(all(unix, feature = "ssh"))]
pub mod deploy;
#[cfg(all(unix, feature = "ssh"))]
mod deploy_protect;
// Reading deploy.toml is not: `soli cloud` and `soli env` take their target
// server from it and build everywhere.
pub mod deploy_config;
pub mod installer;
pub mod lockfile;
mod package;
pub mod preview;
pub mod registry;
mod resolver;
#[cfg(not(target_arch = "wasm32"))]
mod tar_extract;
mod tree_hash;

pub use package::{
    compare_versions, declared_name, enforce_min_soli_version, is_safe_package_segment,
    is_valid_version, pinned_soli_version, Dependency, Package,
};
pub use resolver::{set_stmt_source_path, ModuleResolver, ResolveError, ResolvedModule};

/// Stage in the target directory so a short write cannot truncate the source.
/// Resolve a symlink before replacing its target and keep executable bits.
pub fn replace_project_file(
    path: &std::path::Path,
    original: &str,
    replacement: &str,
) -> std::io::Result<()> {
    use std::fs::{self, File};
    use std::io::{Error, Write};

    let target = fs::canonicalize(path)?;
    let parent = target
        .parent()
        .ok_or_else(|| Error::other("missing parent directory"))?;
    // Directory permissions alone must not make a read-only file writable.
    let metadata = File::options().write(true).open(&target)?.metadata()?;
    if !metadata.is_file() || metadata.permissions().readonly() {
        return Err(Error::other("expected a writable regular file"));
    }
    let mut staged = tempfile::NamedTempFile::new_in(parent)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.nlink() != 1 {
            return Err(Error::other(
                "cannot replace a file with multiple hard links",
            ));
        }
        let created = staged.as_file().metadata()?;
        if metadata.uid() != created.uid() || metadata.gid() != created.gid() {
            return Err(Error::other("cannot preserve file ownership"));
        }
    }
    staged.write_all(replacement.as_bytes())?;
    staged.as_file().set_permissions(metadata.permissions())?;
    staged.as_file().sync_all()?;
    if fs::read(&target)? != original.as_bytes() {
        return Err(Error::other("file changed before saving, retry"));
    }
    staged.persist(&target).map_err(|e| e.error)?;
    Ok(())
}

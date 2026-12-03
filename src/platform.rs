//! Cross-platform primitives re-exported from `soli-platform`, with the
//! `solilang` VFS bridge wired into [`fs::mount`].

pub use soli_platform::{
    browser, credential_may_travel_to, dirs, env, job, lock, process, release_freed_memory,
    unix_now_secs, unsupported_on_edge,
};

#[cfg(target_arch = "wasm32")]
pub use soli_platform::{jspi, log};

#[cfg(not(target_arch = "wasm32"))]
pub use soli_platform::test_skip;

pub mod fs {
    use std::path::Path;
    use std::sync::Arc;

    pub use soli_platform::fs::{
        exists, is_dir, is_file, read, read_dir, read_to_string, DirEntry, FileType, MemFs,
    };

    /// Mount `files` (absolute paths) as the filesystem and register them as
    /// the global VFS (`vfs_read`, `vfs_exists`…). First call wins.
    pub fn mount(files: Vec<(String, Vec<u8>)>) {
        if let Some(fs) = soli_platform::fs::mount(files) {
            crate::serve::init_global_vfs(Shared(fs));
        }
    }

    struct Shared(Arc<MemFs>);

    impl crate::virtual_fs::VirtualFileSystem for Shared {
        fn read(&self, path: &str) -> Result<Vec<u8>, String> {
            self.0.read(Path::new(path)).map_err(|e| e.to_string())
        }
        fn exists(&self, path: &str) -> bool {
            let path = Path::new(path);
            self.0.is_file(path) || self.0.is_dir(path)
        }
        fn walk_dir(&self, dir: &str) -> Result<Vec<String>, String> {
            Ok(self.0.walk_dir(Path::new(dir)))
        }
        fn is_dir(&self, path: &str) -> bool {
            self.0.is_dir(Path::new(path))
        }
    }
}

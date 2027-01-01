//! The Zeus compiler, which makes the libraries of `@zeus` blocks and of
//! `Zeus.load` in development.
//!
//! It is the `zeus` of the `PATH`, or else the one that Soli downloads to
//! `~/.soli/bin`, with Soli itself or the first time that an application needs
//! it. That one has a version and a digest written here, as Tailwind has: what
//! runs is what was verified when this Soli was built, whatever the release
//! page says since.
//!
//! Nothing of this runs in production, where a server never compiles.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

/// To move to another release: this, and the three digests, from
/// `gh release view vX.Y.Z -R solisoft/zeus --json assets`. Then run
/// `CI=1 cargo test --test zeus_block_test`, which downloads it and uses it.
pub const VERSION: &str = "1.4.0";

const DIGESTS: [(&str, &str); 3] = [
    (
        "linux-amd64",
        "d6f5840584bb7c8201b861ce766f5858e69f01747f6f880e9bdf70377bef7592",
    ),
    (
        "linux-arm64",
        "47c65b0d7a523162c438af3a024138b1337d8fb185656124128dad4c48051fa6",
    ),
    (
        "darwin-arm64",
        "828c86c7254ca9eeeba3b9bccc18d7c9d2a4a601f0aa9e6854cd8bfbe19bd902",
    ),
];

const SITE: &str = "https://github.com/solisoft/zeus";

pub const NEEDS_CLANG: &str = "Zeus needs `clang` 16 or later, which is not on the PATH: install \
     the package `clang` of your system, or the command line tools of Xcode on macOS";

/// A release is 2 MB.
const LARGEST: u64 = 64 * 1024 * 1024;

/// Where no network answers, every block would wait for it again.
const RETRY_AFTER: Duration = Duration::from_secs(30);

/// A compiler that can work now, without a download.
pub fn ready() -> Option<PathBuf> {
    on_path("zeus").or_else(|| downloaded().filter(|_| has_clang()))
}

/// For `zeus check`, which needs no `clang`. Without a download.
pub fn checker() -> Option<PathBuf> {
    on_path("zeus").or_else(downloaded)
}

/// A compiler that can work, downloaded if there is none. Not where it could
/// do nothing, without `clang`.
pub fn get() -> Result<PathBuf, String> {
    if let Some(zeus) = on_path("zeus") {
        return Ok(zeus);
    }
    if !has_clang() {
        return Err(NEEDS_CLANG.to_string());
    }
    install()
}

/// The `zeus` of the `PATH`, or the downloaded one.
pub fn install() -> Result<PathBuf, String> {
    /// The last download that failed. Also one at a time: the workers of a
    /// server load the same files together.
    static FAILED: Mutex<Option<(Instant, String)>> = Mutex::new(None);

    if let Some(zeus) = on_path("zeus") {
        return Ok(zeus);
    }
    let mut failed = FAILED.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(zeus) = downloaded() {
        return Ok(zeus);
    }
    match &*failed {
        Some((at, why)) if at.elapsed() < RETRY_AFTER => return Err(why.clone()),
        _ => {}
    }
    let done = first_download();
    *failed = done.as_ref().err().map(|why| (Instant::now(), why.clone()));
    done
}

/// Whether `SOLI_ZEUS_DOWNLOAD=0` says to use the `PATH` only.
pub fn is_refused() -> bool {
    std::env::var("SOLI_ZEUS_DOWNLOAD").is_ok_and(|v| matches!(v.trim(), "0" | "false" | "no"))
}

pub fn has_clang() -> bool {
    on_path("clang").is_some()
}

/// Whether Zeus publishes a compiler for this system.
pub fn has_a_release() -> bool {
    digest().is_ok_and(|found| found.is_some())
}

/// The name of this system, and its digest.
fn digest() -> Result<Option<(String, &'static str)>, String> {
    let system = crate::update::host_target()?;
    let found = DIGESTS.iter().find(|(name, _)| *name == system);
    Ok(found.map(|(_, digest)| (system, *digest)))
}

fn first_download() -> Result<PathBuf, String> {
    let without = "there is no `zeus` on the PATH";
    if is_refused() {
        return Err(format!(
            "{without}, and SOLI_ZEUS_DOWNLOAD forbids to download it — see {SITE}"
        ));
    }
    // An application that was given to somebody, on their machine.
    if crate::bundle::bundle_meta().is_some() {
        return Err(format!("{without} — see {SITE}"));
    }
    let Some((system, digest)) = digest()? else {
        return Err(format!(
            "{without}, and Zeus {VERSION} has no download for this system: build it from {SITE}"
        ));
    };
    let file = home().ok_or("there is no HOME to keep the Zeus compiler in")?;
    let base = std::env::var("SOLI_ZEUS_RELEASE_BASE_URL").ok();
    let base = base
        .filter(|url| !url.trim().is_empty())
        .unwrap_or_else(|| format!("{SITE}/releases/download"));
    let url = format!(
        "{}/v{VERSION}/zeus-{system}.tar.gz",
        base.trim().trim_end_matches('/')
    );
    eprintln!(
        "Downloading Zeus {VERSION}, which compiles @zeus blocks, to {}",
        file.display()
    );
    // On its own thread: the client does not work inside of an async runtime.
    let (from, to) = (url.clone(), file.clone());
    std::thread::spawn(move || fetch(&from, digest).and_then(|archive| keep(&archive, &to)))
        .join()
        .unwrap_or_else(|_| Err("the download stopped".to_string()))
        .map_err(|why| format!("{without}, and {url} cannot be used: {why}"))?;
    Ok(file)
}

/// As the shell would find it.
fn on_path(program: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(program))
        .find(|file| file.is_file())
        .and_then(|file| std::path::absolute(file).ok())
}

fn home() -> Option<PathBuf> {
    Some(dirs::home_dir()?.join(format!(".soli/bin/zeus-{VERSION}")))
}

fn downloaded() -> Option<PathBuf> {
    home().filter(|file| file.is_file())
}

/// The bytes at `url`, when they are those of `digest`.
fn fetch(url: &str, digest: &str) -> Result<Vec<u8>, String> {
    use sha2::{Digest, Sha256};
    let client = reqwest::blocking::Client::builder()
        .user_agent("soli-lang-cli")
        .min_tls_version(reqwest::tls::Version::TLS_1_2)
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(120))
        .build()
        .map_err(|e| e.to_string())?;
    let answer = client.get(url).send().and_then(|a| a.error_for_status());
    // The address is already in the message.
    let answer = answer.map_err(|e| e.without_url().to_string())?;
    let mut bytes = Vec::new();
    answer
        .take(LARGEST)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    let got = Sha256::digest(&bytes);
    let got: String = got.iter().map(|byte| format!("{byte:02x}")).collect();
    if got != digest {
        return Err(format!(
            "its SHA-256 is {got}, and not {digest}: it was not installed"
        ));
    }
    Ok(bytes)
}

/// Puts the `zeus` of an archive at `file`, whole or not at all.
fn keep(archive: &[u8], file: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(archive));
    let mut program = Vec::new();
    for entry in archive.entries().map_err(|e| e.to_string())? {
        let mut entry = entry.map_err(|e| e.to_string())?;
        let named = entry.path().is_ok_and(|path| path == Path::new("zeus"));
        if named && entry.header().entry_type().is_file() {
            entry.read_to_end(&mut program).map_err(|e| e.to_string())?;
        }
    }
    if program.is_empty() {
        return Err("it holds no `zeus`".to_string());
    }
    let folder = file.parent().unwrap_or(Path::new("."));
    let write = || {
        std::fs::create_dir_all(folder)?;
        let mut part = tempfile::NamedTempFile::new_in(folder)?;
        std::io::Write::write_all(&mut part, &program)?;
        let mode = std::fs::Permissions::from_mode(0o755);
        part.as_file().set_permissions(mode)?;
        part.persist(file).map_err(|e| e.error)?;
        Ok(())
    };
    write().map_err(|e: std::io::Error| format!("cannot write {}: {e}", file.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    type Res = Result<(), Box<dyn std::error::Error>>;

    fn archive(name: &str, body: &[u8]) -> std::io::Result<Vec<u8>> {
        let zip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        let mut builder = tar::Builder::new(zip);
        let mut header = tar::Header::new_gnu();
        header.set_size(body.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder.append_data(&mut header, name, body)?;
        builder.into_inner()?.finish()
    }

    #[test]
    fn every_digest_is_one() {
        for (system, digest) in DIGESTS {
            let is_hex = |c: char| c.is_ascii_digit() || ('a'..='f').contains(&c);
            assert!(digest.len() == 64 && digest.chars().all(is_hex), "{system}");
        }
    }

    #[test]
    fn the_program_of_an_archive_can_run() -> Res {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("bin/zeus-1");
        keep(&archive("zeus", b"#!/bin/sh\necho it runs\n")?, &file)?;
        let said = std::process::Command::new(&file).output()?;
        assert_eq!(said.stdout, b"it runs\n");

        let other = dir.path().join("bin/zeus-2");
        let why = keep(&archive("README.md", b"Zeus")?, &other);
        assert_eq!(why, Err("it holds no `zeus`".to_string()));
        assert!(keep(b"not an archive", &other).is_err());
        let left = std::fs::read_dir(dir.path().join("bin"))?.count();
        assert_eq!(left, 1, "only the first one is there");
        Ok(())
    }

    #[test]
    fn only_the_bytes_of_the_digest_are_taken() -> Res {
        let server = std::net::TcpListener::bind("127.0.0.1:0")?;
        let url = format!("http://{}/zeus.tar.gz", server.local_addr()?);
        std::thread::spawn(move || {
            for stream in server.incoming().take(3).flatten() {
                let mut stream = stream;
                // ignored: what is asked changes nothing to the answer
                let _ = stream.read(&mut [0; 1024]);
                // ignored: the client says what it did not get
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\nzeus",
                );
            }
        });
        // `printf zeus | sha256sum`
        let digest = "5667ef73dac709effcfdc518a98ea9238365ec62b0eb5f478392e28818a2efd5";
        assert_eq!(fetch(&url, digest)?, b"zeus");
        let other = digest.replace('a', "b");
        let why = fetch(&url, &other);
        assert!(why.is_err_and(|why| why.contains(digest) && why.contains(&other)));
        Ok(())
    }
}

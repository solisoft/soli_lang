//! Credentials management for the Soli package registry.
//!
//! Stores API tokens in `~/.soli/credentials` for authenticating
//! with the package registry (publish, etc.).

use std::fs;
use std::path::PathBuf;

/// Registry credentials.
#[derive(Debug, Clone)]
pub struct Credentials {
    /// Registry URL
    pub url: String,
    /// API token
    pub token: String,
}

impl Credentials {
    /// The token, when `registry_url` is the registry that issued it and is
    /// reached over https (or on this machine). Any other server would learn a
    /// token it can publish with.
    pub fn token_for(&self, registry_url: &str) -> Result<&str, String> {
        if registry_key(registry_url)? != registry_key(&self.url)? {
            return Err(format!(
                "You are logged in to {}, not to {registry_url}: your token was not sent. Run \
                 `soli login --registry {registry_url}` first.",
                self.url
            ));
        }
        soli_platform::credential_may_travel_to(registry_url, "soli publish")?;
        Ok(&self.token)
    }
}

/// What identifies a registry in its URL: scheme, host, port and path.
fn registry_key(registry_url: &str) -> Result<String, String> {
    let url = url::Url::parse(registry_url.trim())
        .map_err(|e| format!("invalid registry URL '{registry_url}': {e}"))?;
    Ok(format!(
        "{}{}",
        url.origin().ascii_serialization(),
        url.path().trim_end_matches('/')
    ))
}

/// Path to the credentials file (~/.soli/credentials).
pub fn credentials_path() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".soli")
        .join("credentials")
}

/// Load credentials from disk.
pub fn load_credentials() -> Option<Credentials> {
    let path = credentials_path();
    let content = fs::read_to_string(&path).ok()?;

    let mut url = None;
    let mut token = None;

    for line in content.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with('[') {
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            let key = key.trim();
            let value = value.trim().trim_matches('"');
            match key {
                "url" => url = Some(value.to_string()),
                "token" => token = Some(value.to_string()),
                _ => {}
            }
        }
    }

    Some(Credentials {
        url: url?,
        token: token?,
    })
}

/// Save credentials to disk.
pub fn save_credentials(creds: &Credentials) -> Result<(), String> {
    let path = credentials_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create ~/.soli directory: {}", e))?;
    }

    let content = format!(
        "[registry]\nurl = \"{}\"\ntoken = \"{}\"\n",
        creds.url, creds.token
    );

    write_private(&path, &content)
}

/// Write a file only the owner can read.
///
/// `fs::write` creates with the process umask, which on most systems means
/// `0644` — so the registry token, a bearer credential for publishing packages,
/// was readable by every account on the machine. The desktop database writer
/// already did this correctly; the credentials writer did not.
fn write_private(path: &std::path::Path, content: &str) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

        // Tighten the parent directory too: a token is no more private than the
        // directory it sits in.
        if let Some(parent) = path.parent() {
            let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
        }
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)
            .map_err(|e| format!("Failed to write credentials: {}", e))?;
        file.write_all(content.as_bytes())
            .map_err(|e| format!("Failed to write credentials: {}", e))?;
        // `mode` only applies at creation, so an existing world-readable file
        // keeps its old bits — set them explicitly as well.
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("Failed to secure credentials file: {}", e))
    }
    #[cfg(not(unix))]
    {
        fs::write(path, content).map_err(|e| format!("Failed to write credentials: {}", e))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn a_token_goes_only_to_the_registry_that_issued_it() {
        let login = |url: &str| Credentials {
            url: url.to_string(),
            token: "secret".to_string(),
        };
        let public = login("https://ilos.solisoft.net");
        for same in [
            "https://ilos.solisoft.net",
            "https://ilos.solisoft.net/",
            "https://ILOS.solisoft.net:443",
        ] {
            assert_eq!(public.token_for(same), Ok("secret"), "{same}");
        }
        for other in [
            "http://ilos.solisoft.net",
            "http://127.0.0.1:8080",
            "https://ilos.solisoft.net.example.invalid",
            "https://ilos.solisoft.net@example.invalid",
            "https://ilos.solisoft.net:8443",
            "https://ilos.solisoft.net/other",
            "not a url",
        ] {
            assert!(public.token_for(other).is_err(), "{other}");
        }
        assert!(login("http://127.0.0.1:8080")
            .token_for("http://127.0.0.1:8080/")
            .is_ok());
        let clear = login("http://registry.example.invalid");
        assert!(clear.token_for("http://registry.example.invalid").is_err());
    }

    #[test]
    fn test_credentials_path() {
        let path = credentials_path();
        // Compare components, not a `/`-joined string: the separator is `\` on Windows.
        assert!(path.ends_with(Path::new(".soli").join("credentials")));
    }
}

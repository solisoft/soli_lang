//! `soli desktop build --window`: which window a desktop app opens in.
//!
//! Native is the default where a shell can host the embedded server: macOS
//! (AppKit) and Linux (WebKitGTK). The shell is the one `soli generate client`
//! writes, compiled by its own `build.sh`, so it needs a machine of that system
//! with the tools installed. Without them the artifact stands alone and opens a
//! browser, unless the native window was asked for by name.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::mobile::build::on_path;
use crate::mobile::config;
use crate::scaffold::{create_client, ClientFlags, ClientOptions};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Window {
    Native,
    Browser,
}

impl Window {
    pub fn parse(raw: &str) -> Option<Window> {
        match raw {
            "native" => Some(Window::Native),
            "browser" => Some(Window::Browser),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plan {
    /// The artifact alone.
    Browser,
    /// The artifact inside the shell of `clients/<platform>`.
    Native(&'static str),
    /// Native by default, but not from here: the artifact alone, and why.
    Fallback(String),
}

/// Decide before anything is built. `target` and `host` are release names such
/// as `darwin-arm64`; `missing` names the tool a platform's shell lacks here.
pub fn plan(
    asked: Option<Window>,
    dmg: bool,
    target: &str,
    host: &str,
    missing: impl Fn(&str) -> Option<String>,
) -> Result<Plan, String> {
    let os = target.split('-').next().unwrap_or(target);
    if dmg && os != "darwin" {
        return Err(format!(
            "--dmg is for macOS, and this build is for {target}"
        ));
    }
    if asked == Some(Window::Browser) {
        return if dmg {
            Err("--dmg packages the native app: it cannot go with --window browser".into())
        } else {
            Ok(Plan::Browser)
        };
    }

    let (platform, same_machine) = match os {
        // swiftc compiles for both architectures of a Mac.
        "darwin" => ("macos", host.starts_with("darwin-")),
        "linux" => ("linux", host == target),
        _ if asked.is_some() => {
            return Err(format!("there is no native window for {target} yet"));
        }
        _ => return Ok(Plan::Browser),
    };
    let obstacle = if same_machine {
        missing(platform)
    } else {
        Some(format!(
            "the window for {target} is compiled on that system, not on {host}"
        ))
    };
    match obstacle {
        None => Ok(Plan::Native(platform)),
        Some(why) if asked.is_some() || dmg => Err(why),
        Some(why) => Ok(Plan::Fallback(why)),
    }
}

/// What this machine lacks to compile the shell of `platform`.
pub fn missing_tool(platform: &str) -> Option<String> {
    if platform == "macos" {
        return (!on_path("swiftc"))
            .then(|| "swiftc is missing: run xcode-select --install".to_string());
    }
    if !on_path("cargo") {
        return Some("cargo is missing: see https://rustup.rs".to_string());
    }
    let webkit = Command::new("pkg-config")
        .args(["--exists", "webkit2gtk-4.1"])
        .status()
        .is_ok_and(|status| status.success());
    (!webkit).then(|| {
        "the WebKitGTK 4.1 development files are missing \
         (Debian, Ubuntu: libwebkit2gtk-4.1-dev)"
            .to_string()
    })
}

pub struct ShellBuild<'a> {
    pub app_dir: &'a Path,
    pub platform: &'static str,
    /// Release name of the target, for the architecture.
    pub target: &'a str,
    /// The artifact to embed.
    pub server: &'a Path,
    pub app_id: &'a str,
    pub app_name: Option<&'a str>,
    /// Used when `config/mobile.toml` names no scheme.
    pub scheme: &'a str,
    pub version: &'a str,
    pub dmg: bool,
    /// No title bar: the page fills the window.
    pub frameless: bool,
}

/// Compile the shell around the artifact, next to it. A missing shell is
/// generated first, the way `soli mobile build` does.
pub fn build(opts: &ShellBuild<'_>) -> Result<(), String> {
    let dir = opts.app_dir.join("clients").join(opts.platform);
    if !dir.exists() {
        let folder = opts.app_dir.to_string_lossy();
        let config = config::load_or_default(opts.app_dir)?;
        let scheme = config.scheme.is_none().then(|| opts.scheme.to_string());
        let flags = ClientFlags {
            package_id: Some(opts.app_id.to_string()),
            app_name: opts.app_name.map(str::to_string),
            scheme,
            ..ClientFlags::default()
        };
        create_client(&ClientOptions::resolve(
            opts.platform,
            &folder,
            &flags,
            &config,
        ))?;
    }
    let script = dir.join("build.sh");
    if !script.is_file() {
        return Err(format!(
            "{} does not exist: this shell comes from an older soli. Move {} away and run \
             the build again to get the current one",
            script.display(),
            dir.display()
        ));
    }

    let server = absolute(opts.server)?;
    let out = server.parent().unwrap_or(Path::new("/")).to_path_buf();
    let mut command = Command::new("bash");
    command.arg(absolute(&script)?);
    command.arg("--server").arg(&server).arg("--out").arg(out);
    if opts.frameless {
        command.arg("--frameless");
    }
    if opts.platform == "macos" {
        let arch = if opts.target.ends_with("amd64") {
            "x86_64"
        } else {
            "arm64"
        };
        command.args(["--arch", arch, "--version", opts.version]);
        if opts.dmg {
            command.arg("--dmg");
        }
    }
    let status = command
        .status()
        .map_err(|e| format!("cannot run {}: {e}", script.display()))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{} failed ({status})", script.display()))
    }
}

fn absolute(path: &Path) -> Result<PathBuf, String> {
    path.canonicalize()
        .map_err(|e| format!("{}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ready(_: &str) -> Option<String> {
        None
    }

    #[test]
    fn native_is_the_default_where_a_shell_can_be_compiled() {
        let mac = plan(None, false, "darwin-amd64", "darwin-arm64", ready);
        assert_eq!(mac, Ok(Plan::Native("macos")));
        let linux = plan(None, true, "linux-amd64", "linux-amd64", ready);
        assert!(linux.is_err_and(|e| e.contains("--dmg is for macOS")));
        let linux = plan(None, false, "linux-amd64", "linux-amd64", ready);
        assert_eq!(linux, Ok(Plan::Native("linux")));
    }

    #[test]
    fn the_default_falls_back_and_an_explicit_native_does_not() {
        let elsewhere = plan(None, false, "darwin-arm64", "linux-amd64", ready);
        assert!(matches!(elsewhere, Ok(Plan::Fallback(_))));
        assert!(plan(
            Some(Window::Native),
            false,
            "darwin-arm64",
            "linux-amd64",
            ready
        )
        .is_err());
        assert!(plan(None, true, "darwin-arm64", "linux-amd64", ready).is_err());

        let lacking = |_: &str| Some("no compiler".to_string());
        assert_eq!(
            plan(None, false, "linux-amd64", "linux-amd64", lacking),
            Ok(Plan::Fallback("no compiler".into()))
        );
        assert!(plan(None, false, "linux-arm64", "linux-amd64", ready)
            .is_ok_and(|p| matches!(p, Plan::Fallback(_))));
    }

    #[test]
    fn windows_opens_a_browser_and_says_so_when_asked_for_more() {
        let host = "windows-amd64";
        assert_eq!(plan(None, false, host, host, ready), Ok(Plan::Browser));
        assert!(plan(Some(Window::Native), false, host, host, ready).is_err());
    }

    #[test]
    fn browser_is_always_available_but_makes_no_dmg() {
        let host = "darwin-arm64";
        let browser = Some(Window::Browser);
        assert_eq!(plan(browser, false, host, host, ready), Ok(Plan::Browser));
        assert!(plan(browser, true, host, host, ready).is_err());
    }
}

//! `soli generate client <platform>` — native shell projects.

use std::fs;
use std::path::{Path, PathBuf};

use crate::scaffold::app_generator::write_file;
use crate::scaffold::templates::clients::ClientCtx;
use crate::scaffold::templates::clients::{android, android_fcm, ios, linux, macos, windows};

#[derive(Debug, Clone)]
pub struct ClientOptions {
    pub platform: String,
    pub url: String,
    pub package_id: String,
    pub scheme: String,
    pub app_name: String,
    pub team_id: String,
    pub fcm: bool,
    pub folder: String,
}

impl ClientOptions {
    pub fn host(&self) -> String {
        url_host(&self.url).unwrap_or_else(|| "localhost".to_string())
    }

    /// The options for `platform` in `folder`: each flag given, else the value
    /// in `config/mobile.toml`, else the default derived from the folder name.
    pub fn resolve(
        platform: &str,
        folder: &str,
        flags: &ClientFlags,
        config: &crate::mobile::config::MobileConfig,
    ) -> ClientOptions {
        let pick = |flag: &Option<String>, configured: &Option<String>| {
            flag.clone()
                .or_else(|| configured.clone())
                .filter(|v| !v.is_empty())
        };
        let (default_name, default_package) = defaults_from_folder(folder);
        let app_name = pick(&flags.app_name, &config.name).unwrap_or(default_name);
        let scheme = pick(&flags.scheme, &config.scheme).unwrap_or_else(|| {
            let scheme: String = app_name
                .chars()
                .filter(|c| c.is_ascii_alphanumeric())
                .collect::<String>()
                .to_lowercase();
            if scheme.is_empty() {
                "myapp".to_string()
            } else {
                scheme
            }
        });
        ClientOptions {
            platform: platform.to_string(),
            url: pick(&flags.url, &config.url).unwrap_or_else(|| "https://example.com/".into()),
            package_id: pick(&flags.package_id, &config.package).unwrap_or(default_package),
            scheme,
            app_name,
            team_id: pick(&flags.team_id, &config.team_id).unwrap_or_else(|| "TEAMID".into()),
            fcm: flags.fcm.or(config.fcm).unwrap_or(false),
            folder: folder.to_string(),
        }
    }
}

/// What was given on the command line; `None` falls back to
/// `config/mobile.toml`, then to a default.
#[derive(Debug, Clone, Default)]
pub struct ClientFlags {
    pub url: Option<String>,
    pub package_id: Option<String>,
    pub scheme: Option<String>,
    pub app_name: Option<String>,
    pub team_id: Option<String>,
    pub fcm: Option<bool>,
}

fn url_host(url: &str) -> Option<String> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    let host = rest.split('/').next()?.split('@').next_back()?;
    let host = host.split(':').next()?;
    if host.is_empty() {
        None
    } else {
        Some(host.to_string())
    }
}

/// Generate a native shell under `clients/<platform>/` (or `clients/android-fcm/`).
pub fn create_client(opts: &ClientOptions) -> Result<(), String> {
    let app_path = Path::new(&opts.folder);
    if !app_path.exists() {
        return Err(format!("Directory '{}' does not exist", opts.folder));
    }

    let platform = opts.platform.to_lowercase();
    let ctx = ClientCtx {
        app_name: opts.app_name.clone(),
        start_url: normalize_url(&opts.url),
        host: opts.host(),
        package_id: opts.package_id.clone(),
        scheme: opts.scheme.clone(),
        team_id: opts.team_id.clone(),
    };

    match platform.as_str() {
        "android" if opts.fcm => write_android_fcm(app_path, &ctx)?,
        "android" => write_android(app_path, &ctx)?,
        "ios" => write_ios(app_path, &ctx)?,
        "linux" => write_linux(app_path, &ctx)?,
        "windows" | "win" => write_windows(app_path, &ctx)?,
        "macos" | "mac" => write_macos(app_path, &ctx)?,
        other => {
            return Err(format!(
                "Unknown client platform '{other}'. Try: android, ios, linux, macos, windows (android --fcm for FCM)."
            ));
        }
    }

    Ok(())
}

fn normalize_url(url: &str) -> String {
    let mut u = url.trim().to_string();
    if !u.ends_with('/') {
        u.push('/');
    }
    u
}

fn write_file_ctx(path: &Path, template: &str, ctx: &ClientCtx) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create '{}': {}", parent.display(), e))?;
    }
    if path.exists() {
        println!(
            "  \x1b[33mskip\x1b[0m   {} (already exists)",
            path.display()
        );
        return Ok(());
    }
    write_file(path, &ctx.apply(template))?;
    println!("  \x1b[32mcreate\x1b[0m {}", path.display());
    Ok(())
}

/// For a template that is XML or source code: see [`ClientCtx::apply_escaped`].
fn write_file_escaped(
    path: &Path,
    template: &str,
    ctx: &ClientCtx,
    escape: fn(&str) -> String,
) -> Result<(), String> {
    write_file_ctx(path, &ctx.apply_escaped(template, escape), ctx)
}

fn xml(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Inside the double quotes of a Rust or TOML string.
fn quoted(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

/// Best effort: a script without the bit still runs through `bash`.
fn make_executable(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // ignored: `bash build.sh` works without the bit
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o755));
    }
    #[cfg(not(unix))]
    let _ = path;
}

fn write_android(app_path: &Path, ctx: &ClientCtx) -> Result<(), String> {
    let root = app_path.join("clients/android");
    write_file_ctx(&root.join("README.txt"), android::README, ctx)?;
    write_file_ctx(&root.join("AndroidManifest.xml"), android::MANIFEST, ctx)?;
    write_file_ctx(&root.join("build.sh"), android::BUILD_SH, ctx)?;
    // mark executable bit best-effort
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(root.join("build.sh"), fs::Permissions::from_mode(0o755));
    }
    write_file_ctx(&root.join("res/values/strings.xml"), android::STRINGS, ctx)?;
    write_file_ctx(&root.join("res/values/styles.xml"), android::STYLES, ctx)?;
    write_file_ctx(&root.join("res/values/colors.xml"), android::COLORS, ctx)?;
    let java = root.join(format!(
        "src/{}/MainActivity.java",
        ctx.package_id.replace('.', "/")
    ));
    write_file_ctx(&java, android::MAIN_ACTIVITY, ctx)?;
    // Placeholder launcher: 1x1 PNG is invalid for aapt; document that user must add icons.
    write_placeholder_icon_note(&root)?;
    Ok(())
}

fn write_placeholder_icon_note(root: &Path) -> Result<(), String> {
    let note = root.join("res/mipmap-mdpi/README.txt");
    if note.exists() {
        return Ok(());
    }
    if let Some(parent) = note.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create '{}': {}", parent.display(), e))?;
    }
    write_file(
        &note,
        "Add ic_launcher.png here (and hdpi/xhdpi/xxhdpi/xxxhdpi). \
         The generated manifest omits android:icon so aapt2 works without assets.\n",
    )?;
    println!("  \x1b[32mcreate\x1b[0m {}", note.display());
    Ok(())
}

fn write_android_fcm(app_path: &Path, ctx: &ClientCtx) -> Result<(), String> {
    let root = app_path.join("clients/android-fcm");
    write_file_ctx(&root.join("README.txt"), android_fcm::README, ctx)?;
    write_file_ctx(
        &root.join("settings.gradle"),
        android_fcm::SETTINGS_GRADLE,
        ctx,
    )?;
    write_file_ctx(
        &root.join("build.gradle"),
        android_fcm::ROOT_BUILD_GRADLE,
        ctx,
    )?;
    write_file_ctx(
        &root.join("gradle.properties"),
        android_fcm::GRADLE_PROPERTIES,
        ctx,
    )?;
    write_file_ctx(
        &root.join("app/build.gradle"),
        android_fcm::APP_BUILD_GRADLE,
        ctx,
    )?;
    write_file_ctx(
        &root.join("app/src/main/AndroidManifest.xml"),
        android_fcm::MANIFEST,
        ctx,
    )?;
    let java_dir = format!("app/src/main/java/{}", ctx.package_id.replace('.', "/"));
    write_file_ctx(
        &root.join(format!("{java_dir}/MainActivity.java")),
        android_fcm::MAIN_ACTIVITY,
        ctx,
    )?;
    write_file_ctx(
        &root.join(format!("{java_dir}/SoliFirebaseMessagingService.java")),
        android_fcm::FCM_SERVICE,
        ctx,
    )?;
    write_file_ctx(
        &root.join("app/google-services.json.example"),
        android_fcm::GOOGLE_SERVICES_PLACEHOLDER,
        ctx,
    )?;
    Ok(())
}

fn write_ios(app_path: &Path, ctx: &ClientCtx) -> Result<(), String> {
    let root = app_path.join("clients/ios");
    let app_dir = root.join(&ctx.app_name);
    write_file_ctx(&root.join("README.txt"), ios::README, ctx)?;
    write_file_ctx(&root.join("project.yml"), ios::PROJECT_YML, ctx)?;
    write_file_ctx(&app_dir.join("Info.plist"), ios::INFO_PLIST, ctx)?;
    write_file_ctx(&app_dir.join("App.entitlements"), ios::ENTITLEMENTS, ctx)?;
    write_file_ctx(&app_dir.join("AppDelegate.swift"), ios::APP_DELEGATE, ctx)?;
    write_file_ctx(
        &app_dir.join("WebViewController.swift"),
        ios::WEB_VIEW_CONTROLLER,
        ctx,
    )?;
    Ok(())
}

fn write_macos(app_path: &Path, ctx: &ClientCtx) -> Result<(), String> {
    let root = app_path.join("clients/macos");
    write_file_ctx(&root.join("README.txt"), macos::README, ctx)?;
    write_file_escaped(&root.join("Info.plist"), macos::INFO_PLIST, ctx, xml)?;
    write_file_ctx(&root.join("main.swift"), macos::MAIN_SWIFT, ctx)?;
    write_file_ctx(
        &root.join("dmg-background.swift"),
        macos::DMG_BACKGROUND,
        ctx,
    )?;
    write_file_ctx(&root.join(".gitignore"), macos::GITIGNORE, ctx)?;
    write_file_ctx(&root.join("build.sh"), macos::BUILD_SH, ctx)?;
    make_executable(&root.join("build.sh"));
    Ok(())
}

fn write_linux(app_path: &Path, ctx: &ClientCtx) -> Result<(), String> {
    let root = app_path.join("clients/linux");
    write_file_ctx(&root.join("README.txt"), linux::README, ctx)?;
    write_file_escaped(&root.join("Cargo.toml"), linux::CARGO_TOML, ctx, quoted)?;
    write_file_escaped(&root.join("src/main.rs"), linux::MAIN_RS, ctx, quoted)?;
    write_file_ctx(
        &root.join(format!("{}.desktop", ctx.package_id)),
        linux::DESKTOP_FILE,
        ctx,
    )?;
    write_file_ctx(&root.join(".gitignore"), linux::GITIGNORE, ctx)?;
    for (name, template) in [
        ("build.sh", linux::BUILD_SH),
        ("install.sh", linux::INSTALL_SH),
    ] {
        write_file_ctx(&root.join(name), template, ctx)?;
        make_executable(&root.join(name));
    }
    Ok(())
}

fn write_windows(app_path: &Path, ctx: &ClientCtx) -> Result<(), String> {
    let root = app_path.join("clients/windows");
    let proj = root.join(format!("{}Shell", ctx.scheme));
    write_file_ctx(&root.join("README.txt"), windows::README, ctx)?;
    write_file_ctx(
        &proj.join(format!("{}Shell.csproj", ctx.scheme)),
        windows::CSPROJ,
        ctx,
    )?;
    write_file_ctx(&proj.join("Program.cs"), windows::PROGRAM_CS, ctx)?;
    write_file_ctx(
        &root.join("register-protocol.ps1"),
        windows::REGISTER_PS1,
        ctx,
    )?;
    Ok(())
}

pub fn print_client_success_message(opts: &ClientOptions) {
    let dir = match (opts.platform.to_lowercase().as_str(), opts.fcm) {
        ("android", true) => "clients/android-fcm",
        ("android", false) => "clients/android",
        ("ios", _) => "clients/ios",
        ("linux", _) => "clients/linux",
        ("macos" | "mac", _) => "clients/macos",
        ("windows" | "win", _) => "clients/windows",
        _ => "clients/",
    };
    println!();
    println!("  \x1b[32mClient scaffold ready:\x1b[0m \x1b[36m{dir}\x1b[0m");
    println!("  See the README in that directory for build steps.");
    println!("  Register devices: \x1b[36msoli generate devices\x1b[0m");
    println!("  Deep-link proofs:  \x1b[36msoli generate app_links\x1b[0m");
    println!();
}

/// Resolve default package / name from folder when flags omitted.
pub fn defaults_from_folder(folder: &str) -> (String, String) {
    let name = PathBuf::from(folder)
        .canonicalize()
        .ok()
        .and_then(|p| p.file_name().map(|s| s.to_string_lossy().to_string()))
        .filter(|s| s != "." && !s.is_empty())
        .unwrap_or_else(|| "SoliApp".to_string());
    let scheme = name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_lowercase();
    let scheme = if scheme.is_empty() {
        "myapp".to_string()
    } else {
        scheme
    };
    let package = format!("net.example.{}", scheme);
    (name, package)
}

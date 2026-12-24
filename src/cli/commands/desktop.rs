//! `soli desktop build` — package an app as a self-contained desktop artifact.

use std::path::{Path, PathBuf};
use std::process;

use solilang::desktop::container::{self, ContainerInputs};
use solilang::desktop::manifest::{DatabaseMode, DesktopManifest, MANIFEST_VERSION};
use solilang::desktop::window::{self, Plan, Window};

use super::resolve_bundle_key;

/// Database release fetched when `--solidb` is not supplied.
///
/// Pinned rather than "latest": the embedded binary and the data directory it
/// creates must stay in step across rebuilds of the same app.
const DEFAULT_DB_VERSION: &str = "0.31.0";

/// This machine's release artifact name, for a host build.
fn host_target() -> String {
    let os = match std::env::consts::OS {
        "macos" => "darwin",
        other => other,
    };
    let arch = match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        other => other,
    };
    format!("{}-{}", os, arch)
}

/// Everything `soli desktop build` needs.
pub struct DesktopBuildArgs<'a> {
    pub folder: &'a str,
    pub app_id: &'a str,
    pub app_name: Option<&'a str>,
    pub output: Option<&'a str>,
    /// Path to a locally built database binary. When absent, the published
    /// release for the build target is downloaded and verified instead.
    pub db_binary: Option<&'a str>,
    /// Database release version to download. Defaults to `DEFAULT_DB_VERSION`.
    pub db_version: Option<&'a str>,
    /// Directory of `<collection>.ndjson` files shipped as reference data.
    pub seed: Option<&'a str>,
    pub protect: bool,
    pub target: Option<&'a str>,
    /// Auto-update channel base URL (`soli build --update-url` equivalent).
    pub update_url: Option<&'a str>,
    /// Base64 P-256 public key updates are verified against.
    pub update_key: Option<&'a str>,
    /// EUI component to open in a native window instead of a browser.
    pub eui: Option<&'a str>,
    /// `--no-db`: embed and start no database.
    pub no_db: bool,
    /// `--db-url <url>`: no embedded database; point the app at this one.
    pub db_url: Option<&'a str>,
    /// `--window`: `None` is native where the shell can be compiled.
    pub window: Option<Window>,
    /// `--dmg`: also package the macOS app as a disk image.
    pub dmg: bool,
    /// `--frameless`: the native window has no title bar.
    pub frameless: bool,
}

pub fn run(args: DesktopBuildArgs<'_>) {
    let source_dir = resolve_source_dir(args.folder);

    if let Err(e) = solilang::desktop::paths::validate_app_id(args.app_id) {
        eprintln!("Error: {}", e);
        process::exit(1);
    }

    if let Some(t) = args.target {
        if let Err(e) = crate::cli::standalone::validate_target(t) {
            eprintln!("Error: {}", e);
            process::exit(1);
        }
    }

    if let Some(component) = args.eui {
        // The window is this very binary: the artifact is stapled onto the
        // running runtime, so the runtime has to carry the EUI client, and a
        // cross-target runtime fetched prebuilt would not.
        if !cfg!(feature = "eui-desktop") {
            eprintln!("Error: --eui needs a soli built with `--features eui-desktop`; this one opens no EUI window");
            process::exit(1);
        }
        if args.target.is_some() {
            eprintln!("Error: --eui cannot be combined with --target yet: the runtime for another target is fetched without the EUI client");
            process::exit(1);
        }
        if component.is_empty() {
            eprintln!("Error: --eui needs a component name, the one given to router_eui");
            process::exit(1);
        }
        if args.window.is_some() || args.dmg || args.frameless {
            eprintln!(
                "Error: --eui opens a window of its own: it takes no --window, --frameless or --dmg"
            );
            process::exit(1);
        }
        println!("  EUI window: component '{}'", component);
    }

    let target = args.target.map_or_else(host_target, str::to_string);
    if args.frameless && args.window == Some(Window::Browser) {
        eprintln!("Error: --frameless is for the native window, not for --window browser");
        process::exit(1);
    }
    let plan = if args.eui.is_some() {
        Plan::Browser
    } else {
        window::plan(
            args.window,
            args.dmg,
            &target,
            &host_target(),
            window::missing_tool,
        )
        .unwrap_or_else(|e| {
            eprintln!("Error: {}", e);
            process::exit(1);
        })
    };

    // The key resolves through the same chain as `soli build --encrypt` and as
    // serving, and may live in the app's .env.
    solilang::serve::env_loader::load_env_files(&source_dir);

    println!("Building desktop app from {}...", source_dir.display());

    // 1. The application itself, encrypted. Always encrypted: an unprotected
    //    desktop artifact would ship its source in the clear to every user.
    let app_bundle = if args.protect {
        solilang::bundle::BundleBuilder::build_protected(&source_dir)
    } else {
        solilang::bundle::BundleBuilder::build(&source_dir)
    }
    .unwrap_or_else(|e| {
        eprintln!("Error building app bundle: {}", e);
        process::exit(1);
    });

    let (key, key_source) = resolve_bundle_key().unwrap_or_else(|e| {
        eprintln!("Error: {}", e);
        process::exit(1);
    });
    println!("  Encrypting application ({})", key_source);
    let encrypted_app = solilang::bundle::encrypt_bundle(&app_bundle, &key).unwrap_or_else(|e| {
        eprintln!("Error encrypting application: {}", e);
        process::exit(1);
    });

    // 2. The database: embedded unless told otherwise. Embedded means a
    //    binary — a local build if one was named, otherwise the published
    //    release for this target, downloaded and checksum-verified.
    let database = match (args.no_db, args.db_url) {
        (true, Some(_)) => {
            eprintln!("Error: --no-db and --db-url exclude each other");
            process::exit(1);
        }
        (true, None) => DatabaseMode::None,
        (false, Some(url)) => {
            if !(url.starts_with("http://") || url.starts_with("https://")) {
                eprintln!(
                    "Error: --db-url must be an http(s):// address, got '{}'",
                    url
                );
                process::exit(1);
            }
            DatabaseMode::Remote {
                url: url.trim_end_matches('/').to_string(),
            }
        }
        (false, None) => DatabaseMode::Embedded,
    };
    if database != DatabaseMode::Embedded && args.seed.is_some() {
        eprintln!("Error: --seed ships reference data into the embedded database; there is none with --no-db or --db-url");
        process::exit(1);
    }
    if database != DatabaseMode::Embedded && (args.db_binary.is_some() || args.db_version.is_some())
    {
        eprintln!("Error: --solidb and --solidb-version name the embedded database; there is none with --no-db or --db-url");
        process::exit(1);
    }
    let db_version = args.db_version.unwrap_or(DEFAULT_DB_VERSION);
    let (db_binary, db_version_label) = match (&database, args.db_binary) {
        (DatabaseMode::None, _) => {
            println!("  No database: none embedded, none started");
            (Vec::new(), "none".to_string())
        }
        (DatabaseMode::Remote { url }, _) => {
            println!("  Database at {} (none embedded)", url);
            (Vec::new(), format!("remote {}", url))
        }
        (DatabaseMode::Embedded, Some(path)) => {
            let path = Path::new(path);
            if !path.is_file() {
                eprintln!("Error: database binary '{}' not found", path.display());
                process::exit(1);
            }
            let bytes = std::fs::read(path).unwrap_or_else(|e| {
                eprintln!("Error reading {}: {}", path.display(), e);
                process::exit(1);
            });
            (bytes, read_db_version(path))
        }
        (DatabaseMode::Embedded, None) => {
            // Without --target this is a host build, so fetch the host's own
            // artifact name.
            let target = args
                .target
                .map(|t| t.to_string())
                .unwrap_or_else(host_target);
            let bytes = solilang::desktop::fetch::database_binary(&target, db_version)
                .unwrap_or_else(|e| {
                    eprintln!("Error: {}", e);
                    process::exit(1);
                });
            (bytes, format!("solidb {}", db_version))
        }
    };
    if database == DatabaseMode::Embedded {
        println!(
            "  Embedding database binary ({:.1} MB)",
            db_binary.len() as f64 / (1024.0 * 1024.0)
        );
    }

    // 3. Reference data.
    let seed = args
        .seed
        .map(|dir| collect_seed(Path::new(dir)))
        .unwrap_or_default();
    if !seed.is_empty() {
        println!("  Embedding {} reference collection(s)", seed.len());
    }

    let app_name = args
        .app_name
        .map(|s| s.to_string())
        .unwrap_or_else(|| default_app_name(&source_dir));

    let manifest = DesktopManifest {
        manifest_version: MANIFEST_VERSION,
        app_id: args.app_id.to_string(),
        app_name,
        soli_version: env!("CARGO_PKG_VERSION").to_string(),
        solidb_version: db_version_label,
        // Both filled in by `container::build` from the embedded bytes.
        solidb_sha256: String::new(),
        db_compression: None,
        seed_version: (!seed.is_empty()).then(|| container::seed_digest(&seed)[..16].to_string()),
        seed_sha256: None,
        eui: args.eui.map(|c| c.to_string()),
        database,
    };

    let manifest_database = manifest.database.clone();
    let payload = container::build(ContainerInputs {
        encrypted_app,
        db_binary,
        seed,
        manifest,
    })
    .unwrap_or_else(|e| {
        eprintln!("Error assembling desktop container: {}", e);
        process::exit(1);
    });

    // 3b. Embed the auto-update descriptor into the (plaintext) container
    //     bundle, so a running artifact can read it without the app key. The
    //     app version comes from soli.toml, like a standalone build.
    let payload = if let Some(url) = args.update_url {
        let descriptor = solilang::update::UpdateDescriptor {
            app_version: super::read_app_version(&source_dir),
            update_url: url.to_string(),
            channel: "stable".to_string(),
            pubkey: args.update_key.map(|k| k.to_string()),
        };
        let embedded = solilang::bundle::BundleBuilder::embed_update(&payload, &descriptor)
            .unwrap_or_else(|e| {
                eprintln!("Error embedding update descriptor: {}", e);
                process::exit(1);
            });
        println!(
            "  Auto-update enabled (channel stable, {}signed)",
            if args.update_key.is_some() { "" } else { "UN" }
        );
        embedded
    } else {
        payload
    };

    // 4. Staple onto a runtime, exactly as a standalone build does.
    let output_path = crate::cli::standalone::apply_exe_suffix(
        &resolve_output_path(args.output, &source_dir, args.target),
        args.target,
    );
    if output_path.is_dir() {
        eprintln!(
            "Error: output path '{}' is a directory — pass --output <file>",
            output_path.display()
        );
        process::exit(1);
    }

    crate::cli::standalone::write_standalone_exe(&payload, &output_path, args.target)
        .unwrap_or_else(|e| {
            eprintln!("Error writing desktop executable: {}", e);
            process::exit(1);
        });

    let size = std::fs::metadata(&output_path)
        .map(|m| m.len())
        .unwrap_or(0);
    println!(
        "\nWrote {} ({:.1} MB)",
        output_path.display(),
        size as f64 / (1024.0 * 1024.0)
    );
    println!(
        "Run it directly; it {} and opens the app.",
        match manifest_database {
            DatabaseMode::Embedded => "starts its own database".to_string(),
            DatabaseMode::None => "needs no database".to_string(),
            DatabaseMode::Remote { url } => format!("uses the database at {}", url),
        }
    );

    let scheme = scheme_from_app_id(args.app_id);
    match &plan {
        Plan::Native(platform) => {
            println!("\nCompiling the native window (clients/{platform})...");
            if let Err(e) = window::build(&window::ShellBuild {
                app_dir: &source_dir,
                platform,
                target: &target,
                server: &output_path,
                app_id: args.app_id,
                app_name: args.app_name,
                scheme: &scheme,
                version: &super::read_app_version(&source_dir),
                dmg: args.dmg,
                frameless: args.frameless,
            }) {
                eprintln!("Error: {}", e);
                eprintln!("  --window browser builds the artifact alone.");
                process::exit(1);
            }
        }
        Plan::Fallback(why) => {
            println!("\nNo native window: {why}.");
            println!(
                "  The artifact opens the app in a browser. To give it a window on the target"
            );
            println!("  system: soli generate client, then build.sh --server <artifact>.");
        }
        Plan::Browser => {}
    }

    // Deep-link install helpers next to the artifact (Linux .desktop, Windows ps1).
    // The native app registers the scheme itself.
    let app_label = args
        .app_name
        .map(|s| s.to_string())
        .unwrap_or_else(|| default_app_name(&source_dir));
    let helpers = if matches!(plan, Plan::Native(_)) {
        Ok(Vec::new())
    } else {
        solilang::desktop::protocol::write_registration_helpers(&output_path, &scheme, &app_label)
    };
    match helpers {
        Ok(paths) if paths.is_empty() => {}
        Ok(paths) => {
            println!("Deep-link helpers:");
            for p in paths {
                println!("  {}", p.display());
            }
            println!(
                "  Register with ./register-protocol.sh (Linux) or .\\register-protocol.ps1 (Windows)"
            );
            println!(
                "  Then open: {}://path  or  {} --open /path",
                scheme,
                output_path.display()
            );
        }
        Err(e) => eprintln!("  (could not write protocol helpers: {})", e),
    }

    if let Some(url) = args.update_url {
        super::emit_update_stub(
            &output_path,
            &super::read_app_version(&source_dir),
            args.target,
            url,
        );
    }
}

pub fn run_register_protocol(exe: &str, scheme: &str, app_name: &str) {
    let path = Path::new(exe);
    if !path.exists() {
        eprintln!("Error: executable '{}' not found", path.display());
        process::exit(1);
    }
    match solilang::desktop::protocol::write_registration_helpers(path, scheme, app_name) {
        Ok(paths) => {
            println!("Wrote deep-link helpers for scheme '{scheme}':");
            for p in paths {
                println!("  {}", p.display());
            }
            println!("Run ./register-protocol.sh or .\\register-protocol.ps1 to install.");
        }
        Err(e) => {
            eprintln!("Error: {}", e);
            process::exit(1);
        }
    }
}

/// Prefer the last reverse-DNS label as a URL scheme (`com.example.myapp` → `myapp`).
fn scheme_from_app_id(app_id: &str) -> String {
    let last = app_id.rsplit('.').next().unwrap_or(app_id);
    let cleaned: String = last
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '+' || *c == '-' || *c == '.')
        .collect::<String>()
        .to_lowercase();
    if cleaned.is_empty() || cleaned.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        "soliapp".to_string()
    } else {
        cleaned
    }
}

fn resolve_source_dir(folder: &str) -> PathBuf {
    let dir = if folder == "." {
        std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
    } else {
        PathBuf::from(folder)
    };
    if !dir.is_dir() {
        eprintln!("Error: '{}' is not a directory", folder);
        process::exit(1);
    }
    dir
}

fn default_app_name(source_dir: &Path) -> String {
    source_dir
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "app".to_string())
}

fn resolve_output_path(output: Option<&str>, source_dir: &Path, target: Option<&str>) -> PathBuf {
    match output {
        Some(path) => PathBuf::from(path),
        None => {
            let base = default_app_name(source_dir);
            let name = match target {
                Some(t) => format!("{}-{}", base, crate::cli::standalone::target_label(Some(t))),
                None => base,
            };
            PathBuf::from(name)
        }
    }
}

/// Ask the database binary for its version, for the manifest's diagnostics.
/// Best-effort: a binary for another architecture cannot be run here.
fn read_db_version(binary: &Path) -> String {
    std::process::Command::new(binary)
        .arg("--version")
        .output()
        .ok()
        .filter(|out| out.status.success())
        .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".to_string())
}

/// Read `<collection>.ndjson` files from a directory.
fn collect_seed(dir: &Path) -> Vec<(String, Vec<u8>)> {
    if !dir.is_dir() {
        eprintln!("Error: seed directory '{}' does not exist", dir.display());
        process::exit(1);
    }

    let mut seed = Vec::new();
    let entries = std::fs::read_dir(dir).unwrap_or_else(|e| {
        eprintln!("Error reading {}: {}", dir.display(), e);
        process::exit(1);
    });

    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("ndjson") {
            continue;
        }
        let Some(name) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let bytes = std::fs::read(&path).unwrap_or_else(|e| {
            eprintln!("Error reading {}: {}", path.display(), e);
            process::exit(1);
        });
        seed.push((name.to_string(), bytes));
    }

    seed.sort_by(|a, b| a.0.cmp(&b.0));
    seed
}

/// Database the app uses. Matches the model layer's own default, so an app that
/// never sets SOLIDB_DATABASE finds its reference data where it expects it.
const DEFAULT_DATABASE: &str = "default";

// ---------------------------------------------------------------------------
// Boot
// ---------------------------------------------------------------------------

/// Launch a desktop artifact.
///
/// Ordering is not incidental. The model layer latches `SOLIDB_HOST` the first
/// time it touches the database and caches it for the process lifetime, so the
/// database must be running and its address exported *before* the server
/// starts. And the key server is consulted before any of that, so a revoked
/// install fails fast instead of after paying for a database boot.
pub fn boot(
    payload: &[u8],
    port: u16,
    dev_mode: bool,
    workers: usize,
    origin: &str,
) -> Result<(), String> {
    let container = solilang::desktop::container::open(payload)?;
    let manifest = container.manifest.clone();

    println!("Starting {}...", manifest.app_name);

    // One person at one window: two server workers are plenty, and each
    // worker is an interpreter with every handler warmed — eight of them
    // cost a desktop app fifty megabytes for nothing. `--workers` and
    // `SOLI_WORKERS` still say otherwise when asked.
    let explicit =
        std::env::var_os("SOLI_WORKERS").is_some() || std::env::args().any(|a| a == "--workers");
    let workers = if explicit { workers } else { workers.min(2) };

    // Deep link / protocol handler: remember where to land after the launch token.
    if let Some(path) = solilang::desktop::deeplink::pending_from_env_and_args() {
        println!("  Opening path {}", path);
        solilang::desktop::deeplink::set_pending_path(path);
    }

    // In-app Updater.* reads the outer payload's update descriptor (not the
    // encrypted inner app). Stash it now so Updater.check() works in desktop.
    if let Ok(outer) = solilang::bundle::BundleReader::new(payload) {
        solilang::update::stash_active_descriptor(outer.entries());
    }

    // 1. One instance per install: two servers over one database directory
    //    would fail deep inside the storage engine with an unhelpful error.
    let paths = solilang::desktop::paths::for_app(&manifest.app_id)?;
    paths.ensure()?;
    let lock_path = paths.instance_lock();
    let _instance_lock = match solilang::platform::lock::try_acquire(&lock_path)? {
        Some(lock) => lock,
        None => {
            return Err(format!(
                "{} is already running (lock held at {})",
                manifest.app_name,
                lock_path.display()
            ))
        }
    };

    // 2. The key, before anything expensive. No key, no app — by design: the
    //    key is never persisted, so there is nothing to fall back to offline.
    let (key, key_source) =
        resolve_bundle_key().map_err(|e| format!("'{}' could not be unlocked — {}", origin, e))?;
    println!("  Unlocked ({})", key_source);

    // 3. The database. Embedded: the binary, extracted once and reused
    //    (`container::open` already verified it against the manifest, which
    //    is what makes reusing a copy from a user-writable cache safe), then
    //    started and the model layer pointed at it. Remote: pointed at the
    //    address the artifact was built with. None: nothing.
    let db = match &manifest.database {
        DatabaseMode::Embedded => {
            let db_binary_path = extract_db_binary(&paths.cache, &container.db_binary, &manifest)?;
            let options = solilang::desktop::db::DbOptions::new(
                db_binary_path,
                paths.data.clone(),
                paths.state.clone(),
            );
            let db = solilang::desktop::db::start(&options)?;
            println!("  Database ready on port {}", db.port);
            export_db_environment(&db);
            Some(db)
        }
        DatabaseMode::Remote { url } => {
            println!("  Database at {}", url);
            export_remote_db_environment(url);
            None
        }
        DatabaseMode::None => None,
    };

    // 4b. Reference data, only when it differs from what is installed. This
    //     replaces collections wholesale, so it runs before the app can serve
    //     a request against half-imported data.
    if let (Some(db), true) = (
        &db,
        solilang::desktop::seed::needs_import(&paths.state, &manifest),
    ) {
        let owned: Vec<(String, Vec<u8>)> = container
            .seed
            .iter()
            .map(|(name, bytes)| (name.clone(), bytes.to_vec()))
            .collect();
        println!("  Importing reference data...");
        solilang::desktop::seed::import(&db.host_url(), DEFAULT_DATABASE, &db.credentials, &owned)?;
        // Recorded only after success, so a failure part-way through leaves
        // the watermark stale and the next launch retries.
        solilang::desktop::seed::record_watermark(&paths.state, &manifest)?;
    }

    // 5. Decrypt and extract the application itself.
    let app_bundle = solilang::bundle::decrypt_bundle(container.encrypted_app, &key)?;
    let bundle = solilang::bundle::BundleReader::new(&app_bundle)?;
    solilang::bundle::check_bundle_meta(bundle.entries())?;

    // Symlink-free, for the same reason as the standalone path: the VFS is
    // rooted at this string while `serve_folder` canonicalizes it, and on macOS
    // the temp-dir fallback is `/var/folders/...` -> `/private/var/folders/...`.
    // A mismatch there costs every view lookup, silently.
    let tmp_dir = super::encrypted_extraction_dir()?;
    let tmp_dir = tmp_dir.canonicalize().unwrap_or(tmp_dir);
    solilang::cleanup::register_cleanup_dir(&tmp_dir);
    for (path, content) in bundle.entries() {
        let full_path = tmp_dir.join(path);
        if let Some(parent) = full_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("cannot create '{}': {}", parent.display(), e))?;
        }
        std::fs::write(&full_path, content)
            .map_err(|e| format!("cannot write '{}': {}", full_path.display(), e))?;
    }

    let vfs = solilang::virtual_fs::DiskFS::new(&tmp_dir.to_string_lossy());
    solilang::serve::init_global_vfs(vfs);

    // From here on a stop must close the database cleanly and take the
    // decrypted tree with it. Registered only once both exist, so shutdown
    // never races a half-built state.
    solilang::desktop::shutdown::register(db.as_ref().map_or(0, |d| d.child_pid()), &tmp_dir);
    solilang::desktop::shutdown::install();

    // 6. Loopback only. A desktop app has no business listening on the
    //    network, and pinning this also skips the outbound probe the
    //    all-interfaces path makes just to print a LAN URL.
    std::env::set_var("SOLI_HOST", "127.0.0.1");

    // Keep the database alive for the whole run: dropping the handle stops the
    // process, and serving blocks until shutdown.
    let db_guard = db;
    let app_name = manifest.app_name.clone();

    // An EUI artifact opens its own window instead of a browser: the server
    // runs on a thread, the window on this one, and closing it stops both.
    if let Some(component) = manifest.eui.clone() {
        let result = boot_eui(
            &tmp_dir, port, dev_mode, workers, &paths, &app_name, &component,
        );
        drop(db_guard);
        return result;
    }

    let result = solilang::serve::serve_folder_with_options_and_hooks(
        &tmp_dir,
        port,
        dev_mode,
        workers,
        Some(Box::new(move |bound| {
            // Arm the gate before opening anything: the launch URL carries the
            // one-shot token, so it cannot be minted any earlier (the port is
            // not known) or any later (the browser would race the gate).
            let launch_url = solilang::desktop::token::arm(bound);
            let opened = solilang::desktop::shell::open(&launch_url);
            match opened {
                solilang::desktop::shell::Opened::AppWindow => {
                    println!("\n{} opened in an app window.", app_name)
                }
                solilang::desktop::shell::Opened::BrowserTab => {
                    println!("\n{} opened in your browser.", app_name)
                }
                solilang::desktop::shell::Opened::Nothing => {
                    println!("\nCould not open a browser automatically.")
                }
                // An embedding wrapper is the window. It parses the URL below.
                solilang::desktop::shell::Opened::Suppressed => {}
            }

            // Always print the link, even when a window supposedly opened.
            // Launching only tells us a process *started*, not that a window
            // appeared — a browser that forwards to an existing instance and
            // exits looks identical to success. Staying quiet on that path
            // would leave the user with an armed gate and no way through it.
            println!("If it did not appear, open:\n  {}", launch_url);
        })),
    )
    .map_err(|e| e.to_string());

    drop(db_guard);
    result
}

/// Serve on a background thread and open the embedded EUI client on this
/// one. The loopback gate is armed with a session the client presents as a
/// cookie, so no other local process can reach the app; the publisher key
/// lives in the per-install state directory, never in the bundle.
#[cfg(feature = "eui-desktop")]
fn boot_eui(
    tmp_dir: &Path,
    port: u16,
    dev_mode: bool,
    workers: usize,
    paths: &solilang::desktop::paths::AppPaths,
    app_name: &str,
    component: &str,
) -> Result<(), String> {
    std::env::set_var("SOLI_EUI_KEY", paths.state.join("eui_publisher.pkcs8"));
    let (tx, rx) = std::sync::mpsc::channel::<(u16, String)>();
    let folder = tmp_dir.to_path_buf();
    std::thread::Builder::new()
        .name("soli-desktop-server".to_string())
        .spawn(move || {
            let hook: solilang::serve::BoundPortHook = Box::new(move |bound| {
                let session = solilang::desktop::token::arm_session();
                let _ = tx.send((bound, session));
            });
            if let Err(e) = solilang::serve::serve_folder_with_options_and_hooks(
                &folder,
                port,
                dev_mode,
                workers,
                Some(hook),
            ) {
                eprintln!("server: {}", e);
                solilang::desktop::shutdown::request();
            }
        })
        .map_err(|e| format!("cannot start the server thread: {}", e))?;
    let (bound, session) = rx
        .recv()
        .map_err(|_| "the server stopped before it was bound".to_string())?;
    let url = format!("ws://127.0.0.1:{}/_eui/session/{}", bound, component);
    let cookie = solilang::desktop::token::cookie_header_value(&session);

    // An embedding wrapper, or a headless test, may want the session
    // without the window: it gets the URL and the cookie, and serves on.
    if std::env::var_os(solilang::desktop::shell::NO_WINDOW_ENV)
        .is_some_and(|v| !v.is_empty() && v != "0")
    {
        println!(
            "\n{} is serving. Session:\n  {}\nCookie:\n  {}",
            app_name, url, cookie
        );
        loop {
            if solilang::desktop::shutdown::is_requested() {
                return Ok(());
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
    }

    println!("\n{} opening in its own window.", app_name);
    let launch = eui_client::app::Launch {
        url,
        // An installed application gets what its manifest asks for; the
        // person chose to install it, and there is no other prompt yet.
        allowed: eui_proto::caps::ALL,
        title: app_name.to_string(),
        cookie: Some(cookie),
        host_loopback: true,
    };
    let result = eui_client::app::launch(launch);
    solilang::desktop::shutdown::request();
    solilang::desktop::shutdown::run();
    result
}

#[cfg(not(feature = "eui-desktop"))]
fn boot_eui(
    _tmp_dir: &Path,
    _port: u16,
    _dev_mode: bool,
    _workers: usize,
    _paths: &solilang::desktop::paths::AppPaths,
    app_name: &str,
    component: &str,
) -> Result<(), String> {
    Err(format!(
        "{} opens the EUI component '{}' in a native window, but this runtime was built without the eui-desktop feature",
        app_name, component
    ))
}

/// Export the database address and credentials.
///
/// Must happen before the server starts: the model layer caches its connection
/// configuration on first use and never re-reads it.
fn export_db_environment(db: &solilang::desktop::db::DbHandle) {
    let host = db.host_url();
    std::env::set_var("SOLIDB_HOST", &host);
    std::env::set_var("SOLIDB_USERNAME", &db.credentials.username);
    std::env::set_var("SOLIDB_PASSWORD", &db.credentials.password);

    // The session store reads its own variable and does *not* fall back to
    // SOLIDB_HOST, so setting only the model-layer one would leave sessions
    // pointing at a default address where nothing is listening.
    std::env::set_var("SOLI_SOLIDB_HOST", &host);
    std::env::set_var("SOLIDB_DATABASE", DEFAULT_DATABASE);

    // A `.env` shipped inside the app must not be able to redirect the
    // database somewhere else.
    std::env::set_var(
        "SOLI_PROTECT_ENV",
        "SOLIDB_HOST,SOLIDB_USERNAME,SOLIDB_PASSWORD,SOLIDB_DATABASE,SOLI_SOLIDB_HOST",
    );
}

/// Point the model layer and the session store at a database elsewhere.
/// Credentials are the application's business — its `.env`, or the
/// environment — so only the address is pinned against a shipped `.env`.
fn export_remote_db_environment(url: &str) {
    std::env::set_var("SOLIDB_HOST", url);
    std::env::set_var("SOLI_SOLIDB_HOST", url);
    std::env::set_var("SOLI_PROTECT_ENV", "SOLIDB_HOST,SOLI_SOLIDB_HOST");
}

/// Write the database binary to the cache, reusing an identical existing copy.
///
/// Named by content hash so a new app version lands beside the old one rather
/// than racing to overwrite a binary a running instance may be executing.
fn extract_db_binary(
    cache_dir: &Path,
    bytes: &[u8],
    manifest: &DesktopManifest,
) -> Result<PathBuf, String> {
    std::fs::create_dir_all(cache_dir)
        .map_err(|e| format!("cannot create {}: {}", cache_dir.display(), e))?;

    let short = &manifest.solidb_sha256[..16.min(manifest.solidb_sha256.len())];
    let path = cache_dir.join(format!("solidb-{}", short));

    // Reuse only if the bytes on disk still match — the cache is user-writable
    // and may have been altered or truncated since the last launch.
    if let Ok(existing) = std::fs::read(&path) {
        if container::sha256_hex(&existing) == manifest.solidb_sha256 {
            return Ok(path);
        }
    }

    std::fs::write(&path, bytes).map_err(|e| format!("cannot write {}: {}", path.display(), e))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("cannot make {} executable: {}", path.display(), e))?;
    }
    Ok(path)
}

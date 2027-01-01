pub mod desktop;
pub mod edge;
pub mod eui;
pub mod i18n;
pub mod mobile;
mod progress;
mod publish;
mod test_runner;
pub mod zeus;
pub(super) use test_runner::preview_report;

pub use publish::run_publish;

use std::env;
#[cfg(unix)]
use std::fs::OpenOptions;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process;

use crate::cli::args::{
    print_usage, CiProvider, CloudAction, DbMigrateAction, DbSeedAction, EngineAction, EnvAction,
    JobsCommand, Options, RunnerScript, VERSION,
};

#[cfg(unix)]
use nix::sys::signal::{kill, Signal};
#[cfg(unix)]
use nix::unistd::Pid;

/// The app's own version from `soli.toml` `[package] version`, for the update
/// descriptor. Falls back to "0.0.0" when absent — an app that opts into
/// auto-update should set a version, but a missing one must not fail the build.
pub(crate) fn read_app_version(source_dir: &std::path::Path) -> String {
    let toml_path = source_dir.join("soli.toml");
    let Ok(text) = std::fs::read_to_string(&toml_path) else {
        return "0.0.0".to_string();
    };
    // Minimal: the first `version = "..."` after a `[package]` header.
    let mut in_package = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_package = trimmed == "[package]";
            continue;
        }
        if in_package {
            if let Some(rest) = trimmed.strip_prefix("version") {
                if let Some(eq) = rest.trim_start().strip_prefix('=') {
                    return eq.trim().trim_matches('"').to_string();
                }
            }
        }
    }
    "0.0.0".to_string()
}

/// Write a `<output>.update.json` stub next to a freshly built artifact: this
/// target's version, sha256 and size, ready to merge into the developer's
/// published `latest.json` (then sign with `soli sign-update`). The `url` is a
/// best-effort guess (`<update_url>/<channel>/<filename>`) the developer edits
/// to match where they actually host it.
pub(crate) fn emit_update_stub(
    output_path: &std::path::Path,
    version: &str,
    target: Option<&str>,
    update_url: &str,
) {
    let bytes = match std::fs::read(output_path) {
        Ok(b) => b,
        Err(_) => return,
    };
    let sha256 = solilang::desktop::container::sha256_hex(&bytes);
    let key = match target {
        Some(t) => t.to_string(),
        None => solilang::update::host_target().unwrap_or_else(|_| "unknown".to_string()),
    };
    let filename = output_path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let guessed_url = format!("{}/stable/{}", update_url.trim_end_matches('/'), filename);
    let stub = serde_json::json!({
        "version": version,
        "notes": "",
        "artifacts": {
            key: { "url": guessed_url, "sha256": sha256, "size": bytes.len() }
        }
    });
    let stub_path = {
        let mut p = output_path.as_os_str().to_os_string();
        p.push(".update.json");
        std::path::PathBuf::from(p)
    };
    let pretty = serde_json::to_string_pretty(&stub).unwrap_or_else(|_| "{}".to_string());
    if std::fs::write(&stub_path, pretty).is_ok() {
        println!(
            "    Update stub: {} (merge into latest.json, then `soli sign-update`)",
            stub_path.display()
        );
    }
}

/// `soli build tool.sl`: an executable that runs the script, with its
/// imports resolved and type-checked now, on any machine, without soli.
pub fn run_build_script(
    script: &str,
    output: Option<&str>,
    target: Option<&str>,
    engine: &str,
    type_check: bool,
    thin: bool,
) {
    let path = Path::new(script);
    if !path.is_file() {
        eprintln!("Error: script '{}' does not exist", script);
        process::exit(1);
    }
    if let Some(t) = target {
        if let Err(e) = crate::cli::standalone::validate_target(t) {
            eprintln!("Error: {}", e);
            process::exit(64);
        }
    }
    let stem = path
        .file_stem()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "script".to_string());
    let output_path = match output {
        Some(out) => Path::new(out).to_path_buf(),
        None => match target {
            Some(t) => Path::new(&format!(
                "{}-{}",
                stem,
                crate::cli::standalone::target_label(Some(t))
            ))
            .to_path_buf(),
            None => Path::new(&stem).to_path_buf(),
        },
    };
    // A thin script is run by soli, not by the OS loader: no `.exe`.
    let output_path = if thin {
        output_path
    } else {
        crate::cli::standalone::apply_exe_suffix(&output_path, target)
    };
    if output_path.is_dir() {
        eprintln!(
            "Error: output path '{}' is a directory — pass --output <file>",
            output_path.display()
        );
        process::exit(1);
    }
    println!(
        "Building {} from {}...",
        output_path.display(),
        path.display()
    );
    let built = if thin {
        crate::cli::standalone::build_script_thin(path, &output_path, engine, type_check)
    } else {
        crate::cli::standalone::build_script_exe(path, &output_path, target, engine, type_check)
    };
    if let Err(e) = built {
        eprintln!("Error: {}", e);
        process::exit(1);
    }
    let size = fs::metadata(&output_path).map(|m| m.len()).unwrap_or(0);
    if thin {
        println!(
            "  Built {} ({:.1} KB, runs with the installed soli {})",
            output_path.display(),
            size as f64 / 1024.0,
            env!("CARGO_PKG_VERSION")
        );
        return;
    }
    println!(
        "  Built {} ({:.1} MB, {}, runs on {})",
        output_path.display(),
        size as f64 / 1_048_576.0,
        crate::cli::standalone::target_label(target),
        match engine {
            "vm" => "the VM",
            _ => "the VM",
        }
    );
}

#[allow(clippy::too_many_arguments)]
pub fn run_build(
    folder: &str,
    output: Option<&str>,
    standalone: bool,
    encrypt: bool,
    protect: bool,
    target: Option<&str>,
    update_url: Option<&str>,
    update_key: Option<&str>,
) {
    // Resolve "." to current directory so file_name() works properly
    let source_dir = if folder == "." {
        std::env::current_dir().unwrap_or_else(|_| Path::new(".").to_path_buf())
    } else {
        Path::new(folder).to_path_buf()
    };

    if !source_dir.exists() {
        eprintln!("Error: Folder '{}' does not exist", folder);
        process::exit(1);
    }

    if !source_dir.is_dir() {
        eprintln!("Error: '{}' is not a directory", folder);
        process::exit(1);
    }

    // Catch a --target typo before doing any build work.
    if let Some(t) = target {
        if let Err(e) = crate::cli::standalone::validate_target(t) {
            eprintln!("Error: {}", e);
            process::exit(1);
        }
    }

    // The key comes from the same resolution chain as serve (SOLI_BUNDLE_KEY
    // or the key server), and the vars may live in the app's .env — load it
    // so `soli build --encrypt` works from a plain shell.
    if encrypt {
        solilang::serve::env_loader::load_env_files(&source_dir);
    }

    println!("Building bundle from {}...", source_dir.display());

    if let Err(wrong) = solilang::interpreter::builtins::zeus_block::for_bundle(&source_dir, target)
    {
        for error in wrong {
            eprintln!("Error: {error}");
        }
        process::exit(1);
    }

    let bundle_data = if protect {
        solilang::bundle::BundleBuilder::build_protected(&source_dir)
    } else {
        solilang::bundle::BundleBuilder::build(&source_dir)
    };
    let bundle_data = match bundle_data {
        Ok(data) => data,
        Err(e) => {
            eprintln!("Error building bundle: {}", e);
            process::exit(1);
        }
    };

    // Embed the auto-update descriptor (into the plaintext bundle, so it rides
    // inside the sealed payload rather than beside it). The app version comes
    // from the source soli.toml.
    let bundle_data = if let Some(url) = update_url {
        let descriptor = solilang::update::UpdateDescriptor {
            app_version: read_app_version(&source_dir),
            update_url: url.to_string(),
            channel: "stable".to_string(),
            pubkey: update_key.map(|k| k.to_string()),
        };
        match solilang::bundle::BundleBuilder::embed_update(&bundle_data, &descriptor) {
            Ok(data) => {
                println!(
                    "  Auto-update enabled (channel stable, {}signed)",
                    if update_key.is_some() { "" } else { "UN" }
                );
                data
            }
            Err(e) => {
                eprintln!("Error embedding update descriptor: {}", e);
                process::exit(1);
            }
        }
    } else {
        bundle_data
    };

    let bundle_data = if encrypt {
        let (key, source) = resolve_bundle_key().unwrap_or_else(|e| {
            eprintln!("Error: {}", e);
            process::exit(1);
        });
        println!("  Encrypting bundle ({})", source);
        solilang::bundle::encrypt_bundle(&bundle_data, &key).unwrap_or_else(|e| {
            eprintln!("Error encrypting bundle: {}", e);
            process::exit(1);
        })
    } else {
        bundle_data
    };

    let app_name = source_dir
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "app".to_string());
    let output_path = match output {
        Some(path) => Path::new(path).to_path_buf(),
        None if standalone => {
            // `<name>` for host builds, `<name>-<target>` for cross builds.
            let name = match target {
                Some(t) => format!(
                    "{}-{}",
                    app_name,
                    crate::cli::standalone::target_label(Some(t))
                ),
                None => app_name.clone(),
            };
            Path::new(&name).to_path_buf()
        }
        None => Path::new(&format!("{}.soli", app_name)).to_path_buf(),
    };

    // The extensionless standalone default collides with the source dir when
    // building from the parent directory (`soli build my_app --standalone`).
    if standalone && output_path.is_dir() {
        eprintln!(
            "Error: output path '{}' is a directory — pass --output <file>",
            output_path.display()
        );
        process::exit(1);
    }

    let mode = match (protect, encrypt) {
        (true, _) => "protected: binary AST, encrypted",
        (false, true) => "encrypted",
        _ => "",
    };

    if standalone {
        // A Windows artifact needs `.exe` even when cross-built from Linux.
        let output_path = crate::cli::standalone::apply_exe_suffix(&output_path, target);
        if let Err(e) =
            crate::cli::standalone::write_standalone_exe(&bundle_data, &output_path, target)
        {
            eprintln!("Error building standalone executable: {}", e);
            process::exit(1);
        }
        let total = std::fs::metadata(&output_path)
            .map(|m| m.len())
            .unwrap_or(0);
        let mode_suffix = if mode.is_empty() {
            String::new()
        } else {
            format!(", {}", mode)
        };
        println!(
            "  \x1b[32m\x1b[1m✓\x1b[0m Standalone executable written to {} ({:.1} MB, {:.1} KB app bundle{})",
            output_path.display(),
            total as f64 / (1024.0 * 1024.0),
            bundle_data.len() as f64 / 1024.0,
            mode_suffix
        );
        let run_name = output_path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| output_path.display().to_string());
        println!(
            "    Platform: {} — run it with: ./{} --port 8080",
            crate::cli::standalone::target_label(target),
            run_name
        );
        if let Some(url) = update_url {
            emit_update_stub(&output_path, &read_app_version(&source_dir), target, url);
        }
        return;
    }

    match std::fs::write(&output_path, &bundle_data) {
        Ok(_) => {
            let size_kb = bundle_data.len() as f64 / 1024.0;
            let mode_suffix = if mode.is_empty() {
                String::new()
            } else {
                format!(" ({})", mode)
            };
            println!(
                "  \x1b[32m\x1b[1m✓\x1b[0m Bundle written to {} ({:.1} KB){}",
                output_path.display(),
                size_kb,
                mode_suffix
            );
        }
        Err(e) => {
            eprintln!("Error writing bundle: {}", e);
            process::exit(1);
        }
    }
}

/// Resolve the bundle encryption/decryption key. Order: `SOLI_BUNDLE_KEY`
/// (the key itself), then `SOLI_BUNDLE_AUTH_URL` (a key server queried with
/// an optional `SOLI_BUNDLE_API_KEY` sent as `x-api-key`). Returns the key
/// material plus a human label of where it came from.
pub(crate) fn resolve_bundle_key() -> Result<(String, String), String> {
    if let Ok(key) = std::env::var("SOLI_BUNDLE_KEY") {
        if !key.trim().is_empty() {
            return Ok((
                key.trim().to_string(),
                "key from SOLI_BUNDLE_KEY".to_string(),
            ));
        }
    }
    if let Ok(url) = std::env::var("SOLI_BUNDLE_AUTH_URL") {
        if !url.trim().is_empty() {
            let api_key = std::env::var("SOLI_BUNDLE_API_KEY")
                .ok()
                .filter(|k| !k.trim().is_empty());
            let key = fetch_bundle_key(url.trim(), api_key.as_deref())?;
            return Ok((key, format!("key fetched from {}", url.trim())));
        }
    }
    Err("no bundle key configured. Provide it via:\n  \
         SOLI_BUNDLE_KEY        the key material itself, or\n  \
         SOLI_BUNDLE_AUTH_URL   URL returning the key (optional SOLI_BUNDLE_API_KEY sent as x-api-key)\n\
         Set them in the environment or in a .env file next to the .soli bundle."
        .to_string())
}

/// GET the key material from the key server. The response body (≤ 4 KB,
/// trimmed) is the key. Runs at single-threaded boot — blocking client, no
/// tokio runtime involved.
fn fetch_bundle_key(url: &str, api_key: Option<&str>) -> Result<String, String> {
    use std::io::Read;

    // The answer is the bundle's key, and the request may carry an API key:
    // neither goes over plain http to another machine.
    solilang::platform::credential_may_travel_to(url, "bundle key server")?;

    let client = reqwest::blocking::Client::builder()
        .user_agent("soli-lang-cli")
        .min_tls_version(reqwest::tls::Version::TLS_1_2)
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .map_err(|e| format!("Failed to create HTTP client: {}", e))?;

    let mut request = client.get(url);
    if let Some(key) = api_key {
        request = request.header("x-api-key", key);
    }

    let response = request
        .send()
        .map_err(|e| format!("key server request failed ({}): {}", url, e))?;

    let status = response.status();
    if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
        return Err(format!(
            "key server rejected the API key (HTTP {}) — was the key revoked?",
            status.as_u16()
        ));
    }
    if status == reqwest::StatusCode::NOT_FOUND {
        return Err("key not found on key server (HTTP 404) — was it revoked?".to_string());
    }
    if !status.is_success() {
        return Err(format!("key server returned HTTP {}", status.as_u16()));
    }

    let mut body = String::new();
    response
        .take(4096)
        .read_to_string(&mut body)
        .map_err(|e| format!("failed to read key server response: {}", e))?;
    let key = body.trim().to_string();
    if key.is_empty() {
        return Err("key server returned an empty body".to_string());
    }
    Ok(key)
}

/// `soli jobs` / `soli worker` — standalone worker, or list/retry/cancel.
pub fn run_jobs(cmd: &JobsCommand) {
    use std::path::Path;
    let result = match cmd {
        JobsCommand::Work { folder, workers } => {
            solilang::serve::job_worker::run_worker(Path::new(folder), *workers)
        }
        JobsCommand::List {
            folder,
            queue,
            state,
        } => solilang::serve::job_worker::run_list(
            Path::new(folder),
            queue.as_deref(),
            state.as_deref(),
        ),
        JobsCommand::Retry { folder, id } => {
            solilang::serve::job_worker::run_retry(Path::new(folder), id)
        }
        JobsCommand::Cancel { folder, id } => {
            solilang::serve::job_worker::run_cancel(Path::new(folder), id)
        }
    };
    if let Err(e) = result {
        eprintln!("Error: {e}");
        process::exit(1);
    }
}

pub fn run_serve(options: &crate::cli::args::ServeOptions) {
    let folder = options.folder.as_str();
    let port = options.port;
    let dev_mode = options.dev_mode;
    let workers = options.workers;
    let daemonize = options.daemonize;
    let mode = options.mode;
    let strict_port = options.strict_port;
    let assets = options.assets.as_slice();

    let path = Path::new(folder);

    if !path.exists() {
        eprintln!("Error: Folder '{}' does not exist", folder);
        process::exit(1);
    }

    // `--inspect`: open the debugging session and its port before the
    // workers start, so they compile with the debugger's stop markers.
    if let Some(addr) = &options.inspect {
        if !dev_mode {
            eprintln!("--inspect needs --dev: an attached debugger runs code in the server");
            process::exit(64);
        }
        match solilang::dap::start_inspector(addr, solilang::serve::dev_token().to_string()) {
            Ok(bound) => {
                eprintln!("Debugger: attach a DAP client to {bound} with the dev token");
                eprintln!("  token: {}", solilang::serve::dev_token());
            }
            Err(e) => {
                eprintln!("{e}");
                process::exit(1);
            }
        }
    }

    // Pin before boot: the bind loop reads this when the port is taken.
    if strict_port {
        solilang::serve::request_strict_port();
    }

    // Pin the mode before the server boots so its detection is bypassed.
    if let Some(mode) = mode {
        solilang::serve::files::request_mode(match mode {
            crate::cli::args::ServeModeArg::App => solilang::serve::files::ServeMode::App,
            crate::cli::args::ServeModeArg::Files => solilang::serve::files::ServeMode::Files,
        });
    }

    // A plain folder (Markdown, files) is served by one worker unless
    // `--workers N` or `SOLI_WORKERS` says otherwise: it runs no app code, and
    // a worker per core only cost memory. An app keeps its default.
    let workers = workers.unwrap_or_else(|| {
        if path.is_dir()
            && solilang::serve::files::resolve_mode(path)
                == solilang::serve::files::ServeMode::Files
        {
            1
        } else {
            solilang::serve::server_constants::resolve_http_workers_from_env()
        }
    });

    if !path.is_dir() {
        // Check if it's a .soli bundle file
        if folder.ends_with(".soli") && path.is_file() {
            // It's a bundle file - serve from the bundle
            if let Err(e) = serve_from_bundle(folder, port, dev_mode, workers) {
                eprintln!("Error: {}", e);
                process::exit(70);
            }
            return;
        }
        eprintln!("Error: '{}' is not a directory", folder);
        process::exit(1);
    }

    if let Err(msg) = solilang::module::enforce_min_soli_version(path) {
        eprintln!("{}", msg);
        process::exit(1);
    }

    // Extra static roots. Resolved to absolute paths here, before the server
    // may daemonize and change directory, and before the mode check below so a
    // typo is reported whichever mode the folder turns out to be.
    if !assets.is_empty() {
        let mut roots = Vec::with_capacity(assets.len());
        for dir in assets {
            let candidate = Path::new(dir);
            if !candidate.is_dir() {
                eprintln!("Error: --assets '{}' is not a directory", dir);
                process::exit(1);
            }
            match candidate.canonicalize() {
                Ok(absolute) => roots.push(absolute),
                Err(e) => {
                    eprintln!("Error: cannot resolve --assets '{}': {}", dir, e);
                    process::exit(1);
                }
            }
        }
        if solilang::serve::files::resolve_mode(path) == solilang::serve::files::ServeMode::App {
            // An MVC app already has `public/` as its static root; the flag
            // would silently do nothing, which is worth a word.
            eprintln!("Warning: --assets applies to static file mode; ignored for this Soli app");
        }
        solilang::serve::files::set_assets_roots(roots);
    }

    #[cfg(unix)]
    if daemonize {
        let pid_file = path.join("soli.pid");
        let log_file = path.join("soli.log");
        kill_previous_process(&pid_file);

        let log = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_file)
            .unwrap_or_else(|e| {
                eprintln!("Error: Cannot create log file: {}", e);
                process::exit(1);
            });

        println!("Starting soli daemon...");
        println!("  PID file: {}", pid_file.display());
        println!("  Log file: {}", log_file.display());

        match detach(path, &pid_file, &log) {
            Ok(_) => println!("Daemon started successfully"),
            Err(e) => {
                eprintln!("Error: Failed to daemonize: {}", e);
                process::exit(1);
            }
        }
    }

    #[cfg(not(unix))]
    if daemonize {
        eprintln!("Error: Daemonization is only supported on Unix systems");
        process::exit(1);
    }

    if let Err(e) = solilang::serve::serve_folder_with_options(path, port, dev_mode, workers) {
        eprintln!("Error: {}", e);
        process::exit(70);
    }
}

/// Detach `soli serve -d` from its terminal: the classic double fork, then a
/// pid file held locked for the daemon's lifetime, stdin on /dev/null and
/// stdout/stderr on the log. Runs before any thread exists, which is what
/// makes forking safe here.
#[cfg(unix)]
fn detach(working_dir: &Path, pid_file: &Path, log: &File) -> Result<(), String> {
    use std::io::Write;
    use std::os::unix::io::AsRawFd;

    let os_error = |what: &str| format!("{what}: {}", std::io::Error::last_os_error());
    // SAFETY: plain libc process calls on a single-threaded process. Each
    // parent leaves with `_exit`, so no destructor or atexit handler runs twice.
    unsafe {
        match libc::fork() {
            -1 => return Err(os_error("fork")),
            0 => {}
            _ => libc::_exit(0),
        }
        if libc::setsid() == -1 {
            return Err(os_error("setsid"));
        }
        // The second fork: a process that is not a session leader can never
        // acquire a controlling terminal again.
        match libc::fork() {
            -1 => return Err(os_error("fork")),
            0 => {}
            _ => libc::_exit(0),
        }
        libc::umask(0o027);
    }
    std::env::set_current_dir(working_dir)
        .map_err(|e| format!("cannot enter {}: {e}", working_dir.display()))?;

    let mut pid = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(pid_file)
        .map_err(|e| format!("cannot open {}: {e}", pid_file.display()))?;
    // SAFETY: flock on a descriptor this function owns.
    if unsafe { libc::flock(pid.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(format!(
            "{} is locked: a daemon is already running",
            pid_file.display()
        ));
    }
    pid.set_len(0)
        .and_then(|()| write!(pid, "{}", process::id()))
        .map_err(|e| format!("cannot write {}: {e}", pid_file.display()))?;
    // Keep the descriptor, and with it the lock, for the life of the process.
    std::mem::forget(pid);

    let null = File::open("/dev/null").map_err(|e| format!("/dev/null: {e}"))?;
    // SAFETY: dup2 onto the standard descriptors, from descriptors that are open.
    unsafe {
        if libc::dup2(null.as_raw_fd(), 0) == -1
            || libc::dup2(log.as_raw_fd(), 1) == -1
            || libc::dup2(log.as_raw_fd(), 2) == -1
        {
            return Err(os_error("dup2"));
        }
    }
    Ok(())
}

fn serve_from_bundle(
    bundle_path: &str,
    port: u16,
    dev_mode: bool,
    workers: usize,
) -> Result<(), String> {
    let bundle_data = std::fs::read(bundle_path)
        .map_err(|e| format!("Failed to read bundle '{}': {}", bundle_path, e))?;

    // The `.env` convention: config lives in the directory containing the
    // bundle file (dotfiles are deliberately excluded from bundles).
    let bundle_dir = Path::new(bundle_path)
        .canonicalize()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| std::path::PathBuf::from("."));

    serve_bundle_bytes(
        &bundle_data,
        &bundle_dir,
        port,
        dev_mode,
        workers,
        bundle_path,
    )
}

/// Serve a bundle from its raw bytes — the shared tail of `soli serve
/// app.soli` and standalone executables (`cli::standalone`), so both inherit
/// the same key resolution, /dev/shm extraction contract, and atexit cleanup.
/// `origin` is the human label used in error messages (a bundle path or the
/// standalone executable's name).
pub(crate) fn serve_bundle_bytes(
    bundle_data: &[u8],
    env_dir: &Path,
    port: u16,
    dev_mode: bool,
    workers: usize,
    origin: &str,
) -> Result<(), String> {
    // Load `.env` (and `.env.{APP_ENV}`) BEFORE anything else: the bundle
    // key config (SOLI_BUNDLE_KEY / SOLI_BUNDLE_AUTH_URL) may live there.
    // Secrets don't belong in a distributable artifact, so the operator
    // drops a `.env` next to it — the extracted temp dir that
    // `serve_folder` later scans never has one.
    solilang::serve::env_loader::load_env_files(env_dir);

    // A desktop artifact carries its own database and an encrypted app inside
    // a plain outer bundle, so it needs a different boot sequence: start the
    // database first, point the model layer at it, then serve the inner app.
    if solilang::desktop::container::is_desktop_payload(bundle_data) {
        return desktop::boot(bundle_data, port, dev_mode, workers, origin);
    }

    let encrypted = solilang::bundle::is_encrypted_bundle(bundle_data);
    let bundle_data = if encrypted {
        let (key, source) =
            resolve_bundle_key().map_err(|e| format!("'{}' is encrypted — {}", origin, e))?;
        println!("Decrypting bundle ({})", source);
        solilang::bundle::decrypt_bundle(bundle_data, &key)?
    } else {
        bundle_data.to_vec()
    };

    let bundle = solilang::bundle::BundleReader::new(&bundle_data)?;
    solilang::bundle::check_bundle_meta(bundle.entries())?;
    solilang::bundle::check_bundle_soli_version(bundle.entries())?;
    solilang::update::stash_active_descriptor(bundle.entries());

    // Extraction dir. Decrypted app trees go to RAM-backed tmpfs (/dev/shm)
    // with 0700 perms so plaintext never lands on persistent disk; plain
    // bundles keep the historical temp-dir behavior.
    let tmp_dir = if encrypted {
        let dir = encrypted_extraction_dir()?;
        dir.canonicalize().unwrap_or(dir)
    } else {
        plain_extraction_dir(&std::env::temp_dir())?
    };

    // Registered before the first file is written, so a boot that fails half
    // way leaves nothing either. A decrypted tree must not outlive the server,
    // and a plain one would fill a RAM-backed `/tmp` one restart at a time.
    solilang::cleanup::register_cleanup_dir(&tmp_dir);

    for (path, content) in bundle.entries() {
        let full_path = tmp_dir.join(path);
        if let Some(parent) = full_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create dir '{}': {}", parent.display(), e))?;
        }
        std::fs::write(&full_path, content)
            .map_err(|e| format!("Failed to write '{}': {}", full_path.display(), e))?;
    }

    if encrypted {
        println!(
            "Extracted bundle to {} (RAM-backed, removed on shutdown)",
            tmp_dir.display()
        );
    } else {
        println!(
            "Extracted bundle to {} (removed on shutdown)",
            tmp_dir.display()
        );
    }

    // Serve from the extracted temp directory
    let folder_path = tmp_dir.to_string_lossy().to_string();
    // Create a regular DiskFS pointing at the temp dir
    let vfs = solilang::virtual_fs::DiskFS::new(&folder_path);
    solilang::serve::init_global_vfs(vfs);

    solilang::serve::serve_folder_with_options(&tmp_dir, port, dev_mode, workers)
        .map_err(|e| e.to_string())
}

/// Extraction directory for a plain (unencrypted) bundle, under `base`.
///
/// The returned path is always symlink-free, and that is the point rather than
/// a detail. `serve_folder` canonicalizes the folder it is handed, while the
/// VFS is rooted at the path passed to `DiskFS::new` — so if this path contains
/// a symlink the two disagree about where the app lives. macOS is exactly that
/// case: `std::env::temp_dir()` is `/var/folders/...`, a symlink to
/// `/private/var/folders/...`. The failure is silent, not loud: view helpers
/// never load, no template is found for any action, and the auto-render path
/// serializes each action's nil return as the literal four-byte body `null`.
///
/// Trees left behind by dead servers (`kill -9`, out of memory) are swept first.
fn plain_extraction_dir(base: &Path) -> Result<std::path::PathBuf, String> {
    sweep_stale_extractions(base);

    let dir = new_extraction_dir(base)?;
    Ok(dir.canonicalize().unwrap_or(dir))
}

/// Pick the extraction directory for a DECRYPTED bundle, in `/dev/shm`
/// (RAM-backed tmpfs) with mode 0700. Without /dev/shm the boot is refused —
/// silently writing decrypted source to persistent disk would defeat the
/// encryption without the operator knowing. `SOLI_BUNDLE_ALLOW_DISK=1` is the
/// explicit opt-out (temp dir, still 0700, loud warning).
fn encrypted_extraction_dir() -> Result<std::path::PathBuf, String> {
    let shm = Path::new("/dev/shm");
    let base = if shm.is_dir() {
        shm.to_path_buf()
    } else if cfg!(target_os = "macos") {
        // macOS has no /dev/shm and no user-mountable tmpfs. Refusing here
        // would make every encrypted bundle unbootable on the platform —
        // including every desktop app, which is *always* encrypted — so the
        // refusal below would turn into "this feature does not exist on Mac".
        //
        // `temp_dir()` is confstr(_CS_DARWIN_USER_TEMP_DIR): a per-user,
        // per-boot directory under /var/folders that is already mode 0700 and
        // is swept by the OS. Not RAM, but not shared with other users either,
        // and the tree is unlinked on shutdown by `register_cleanup_dir`.
        std::env::temp_dir()
    } else if std::env::var("SOLI_BUNDLE_ALLOW_DISK").ok().as_deref() == Some("1") {
        eprintln!(
            "\x1b[33mWarning:\x1b[0m /dev/shm is not available — extracting the DECRYPTED \
             bundle to the temp dir on persistent disk (SOLI_BUNDLE_ALLOW_DISK=1)."
        );
        std::env::temp_dir()
    } else {
        return Err(
            "/dev/shm is not available on this system, so the decrypted bundle would be \
             written to persistent disk. Refusing to start. Set SOLI_BUNDLE_ALLOW_DISK=1 \
             to allow extraction to the temp dir anyway."
                .to_string(),
        );
    };

    sweep_stale_extractions(&base);

    new_extraction_dir(&base)
}

/// A new directory under `base`, for this server and its owner only.
///
/// `/tmp` and `/dev/shm` belong to every user of the machine. A name that can
/// be guessed can be taken first, by a directory (or a link) whose owner then
/// reads the application's source and replaces the code it runs: the name is
/// random, and one that exists is refused, never reused.
fn new_extraction_dir(base: &Path) -> Result<std::path::PathBuf, String> {
    let dir = base.join(format!(
        "soli_{}_{}",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    ));
    solilang::platform::dirs::create_private_dir(&dir)?;
    Ok(dir)
}

/// Best-effort removal of the `soli_<pid>_<random>` extraction dirs (and the
/// `soli_<pid>` of older versions) left behind by dead processes (`kill -9`, crash). Never touches a dir whose pid is alive.
fn sweep_stale_extractions(base: &Path) {
    let Ok(entries) = std::fs::read_dir(base) else {
        return;
    };
    let own_pid = std::process::id();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(pid_str) = name
            .to_string_lossy()
            .strip_prefix("soli_")
            .map(String::from)
        else {
            continue;
        };
        let pid = pid_str.split('_').next().unwrap_or_default();
        let Ok(pid) = pid.parse::<u32>() else {
            continue;
        };
        if pid == own_pid {
            continue;
        }
        // Only sweep a directory whose owning process is gone. This used to
        // call `nix::kill` directly with no cfg gate, which made the whole
        // module fail to compile off Unix.
        if !solilang::platform::process::is_alive(pid) {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

pub fn run_new(name: &str, template: Option<&str>, eui: bool, edge: bool) {
    use solilang::scaffold::app_generator::print_success_message;

    match solilang::scaffold::create_app(name, template, eui, edge) {
        Ok(()) => {
            print_success_message(name);
            if eui {
                solilang::scaffold::app_generator::print_eui_message();
            }
            if edge {
                solilang::scaffold::app_generator::print_edge_message();
            }
        }
        Err(e) => {
            eprintln!("Error: {}", e);
            process::exit(1);
        }
    }
}

pub fn run_generate(scaffold_name: &str, fields: &[String], folder: &str) {
    match solilang::scaffold::create_scaffold_with_fields(folder, scaffold_name, fields) {
        Ok(()) => solilang::scaffold::print_scaffold_success_message(scaffold_name),
        Err(e) => {
            eprintln!("Error: {}", e);
            process::exit(1);
        }
    }
}

/// `extras` is `[magic_link, api_tokens, impersonation]`.
pub fn run_generate_auth(folder: &str, passkeys: bool, two_factor: bool, extras: [bool; 3]) {
    let [magic_link, api_tokens, impersonation] = extras;
    let generated = solilang::scaffold::create_auth_with(folder, passkeys)
        .and_then(|()| {
            if two_factor {
                solilang::scaffold::create_two_factor(folder)
            } else {
                Ok(())
            }
        })
        .and_then(|()| {
            if magic_link {
                solilang::scaffold::create_magic_link(folder)?;
            }
            if api_tokens {
                solilang::scaffold::create_api_tokens(folder)?;
            }
            if impersonation {
                solilang::scaffold::create_impersonation(folder)?;
            }
            Ok(())
        });
    match generated {
        Ok(()) => {
            solilang::scaffold::print_auth_success_message();
            if passkeys {
                solilang::scaffold::print_passkeys_success_message(folder);
            }
            if two_factor {
                solilang::scaffold::print_two_factor_success_message(folder);
            }
            if magic_link || api_tokens || impersonation {
                solilang::scaffold::print_auth_extras_success_message(
                    magic_link,
                    api_tokens,
                    impersonation,
                );
            }
        }
        Err(e) => {
            eprintln!("Error: {}", e);
            process::exit(1);
        }
    }
}

pub fn run_generate_oidc_provider(folder: &str) {
    match solilang::scaffold::create_oidc_provider(folder) {
        Ok(()) => solilang::scaffold::print_oidc_success_message(),
        Err(e) => {
            eprintln!("Error: {}", e);
            process::exit(1);
        }
    }
}

pub fn run_generate_audit(folder: &str, chained: bool) {
    match solilang::scaffold::create_audit(folder, chained) {
        Ok(()) => solilang::scaffold::print_audit_success_message(chained),
        Err(e) => {
            eprintln!("Error: {}", e);
            process::exit(1);
        }
    }
}

pub fn run_generate_privacy(folder: &str) {
    match solilang::scaffold::create_privacy(folder) {
        Ok(()) => solilang::scaffold::print_privacy_success_message(),
        Err(e) => {
            eprintln!("Error: {}", e);
            process::exit(1);
        }
    }
}

pub fn run_generate_scim(folder: &str) {
    match solilang::scaffold::create_scim(folder) {
        Ok(()) => solilang::scaffold::print_scim_success_message(),
        Err(e) => {
            eprintln!("Error: {}", e);
            process::exit(1);
        }
    }
}

pub fn run_generate_saml(folder: &str) {
    match solilang::scaffold::create_saml(folder) {
        Ok(()) => solilang::scaffold::print_saml_success_message(),
        Err(e) => {
            eprintln!("Error: {}", e);
            process::exit(1);
        }
    }
}

pub fn run_generate_oauth(provider: &str, folder: &str) {
    match solilang::scaffold::create_oauth(folder, provider) {
        Ok(()) => {}
        Err(e) => {
            eprintln!("Error: {}", e);
            process::exit(1);
        }
    }
}

pub fn run_generate_feature(name: &str, folder: &str) {
    if let Err(e) = solilang::scaffold::create_feature(folder, name) {
        eprintln!("Error: {}", e);
        process::exit(1);
    }
}

pub fn run_generate_mailer(name: &str, actions: &[String], folder: &str) {
    match solilang::scaffold::create_mailer(folder, name, actions) {
        Ok(()) => {}
        Err(e) => {
            eprintln!("Error: {}", e);
            process::exit(1);
        }
    }
}

pub fn run_generate_component(name: &str, folder: &str, with_class: bool) {
    match solilang::scaffold::create_component(folder, name, with_class) {
        Ok(()) => {}
        Err(e) => {
            eprintln!("Error: {}", e);
            process::exit(1);
        }
    }
}

pub fn run_generate_devices(folder: &str) {
    match solilang::scaffold::create_devices(folder) {
        Ok(()) => solilang::scaffold::print_devices_success_message(),
        Err(e) => {
            eprintln!("Error: {}", e);
            process::exit(1);
        }
    }
}

pub fn run_generate_client(platform: &str, flags: &solilang::scaffold::ClientFlags, folder: &str) {
    let config = match solilang::mobile::config::load_or_default(std::path::Path::new(folder)) {
        Ok(config) => config,
        Err(e) => {
            eprintln!("Error: {}", e);
            process::exit(1);
        }
    };
    let opts = solilang::scaffold::ClientOptions::resolve(platform, folder, flags, &config);
    match solilang::scaffold::create_client(&opts) {
        Ok(()) => solilang::scaffold::print_client_success_message(&opts),
        Err(e) => {
            eprintln!("Error: {}", e);
            process::exit(1);
        }
    }
}

pub fn run_generate_app_links(
    android_package: &str,
    android_sha256: &str,
    apple_app_id: &str,
    paths: &[String],
    folder: &str,
) {
    let opts = solilang::scaffold::AppLinksOptions {
        android_package: android_package.to_string(),
        android_sha256: android_sha256.to_string(),
        apple_app_id: apple_app_id.to_string(),
        paths: paths.to_vec(),
    };
    match solilang::scaffold::create_app_links(folder, &opts) {
        Ok(()) => solilang::scaffold::print_app_links_success_message(),
        Err(e) => {
            eprintln!("Error: {}", e);
            process::exit(1);
        }
    }
}

pub fn run_generate_offline(folder: &str) {
    match solilang::scaffold::create_offline(folder) {
        Ok(()) => solilang::scaffold::print_offline_success_message(),
        Err(e) => {
            eprintln!("Error: {}", e);
            process::exit(1);
        }
    }
}

pub fn run_engine(action: &EngineAction) {
    match action {
        EngineAction::Create { name } => match solilang::scaffold::create_engine(name) {
            Ok(()) => {}
            Err(e) => {
                eprintln!("Error: {}", e);
                process::exit(1);
            }
        },
        EngineAction::DbMigrate { engine_name } => {
            let app_path = std::env::current_dir().unwrap_or_else(|_| Path::new(".").to_path_buf());

            if let Err(e) = solilang::serve::engine_loader::run_engine_migrations(
                &app_path,
                engine_name.as_deref(),
            ) {
                eprintln!("Error: {}", e);
                process::exit(1);
            }
        }
        EngineAction::DbRollback { engine_name } => {
            let app_path = std::env::current_dir().unwrap_or_else(|_| Path::new(".").to_path_buf());

            if let Err(e) = solilang::serve::engine_loader::run_engine_rollback(
                &app_path,
                engine_name.as_deref(),
            ) {
                eprintln!("Error: {}", e);
                process::exit(1);
            }
        }
    }
}

#[cfg(unix)]
fn kill_previous_process(pid_file: &Path) {
    if !pid_file.exists() {
        return;
    }

    let mut file = match File::open(pid_file) {
        Ok(f) => f,
        Err(_) => return,
    };

    let mut pid_str = String::new();
    if file.read_to_string(&mut pid_str).is_err() {
        return;
    }

    let pid: i32 = match pid_str.trim().parse() {
        Ok(p) => p,
        Err(_) => {
            let _ = fs::remove_file(pid_file);
            return;
        }
    };

    let cmdline_path = format!("/proc/{}/cmdline", pid);
    if let Ok(mut cmdline_file) = File::open(&cmdline_path) {
        let mut cmdline = String::new();
        if cmdline_file.read_to_string(&mut cmdline).is_ok() {
            let is_soli = cmdline.split('\0').any(|arg| {
                if arg.is_empty() {
                    return false;
                }
                if arg == "soli" {
                    return true;
                }
                Path::new(arg)
                    .file_name()
                    .map(|name| name == "soli")
                    .unwrap_or(false)
            });

            if is_soli {
                println!("Killing previous soli process (PID: {})", pid);
                if let Err(e) = kill(Pid::from_raw(pid), Signal::SIGTERM) {
                    eprintln!("Warning: Failed to kill process {}: {}", pid, e);
                } else {
                    std::thread::sleep(std::time::Duration::from_millis(500));
                    if Path::new(&cmdline_path).exists() {
                        println!("Process still running, sending SIGKILL...");
                        let _ = kill(Pid::from_raw(pid), Signal::SIGKILL);
                        std::thread::sleep(std::time::Duration::from_millis(200));
                    }
                }
            }
        }
    }

    let _ = fs::remove_file(pid_file);
}

/// The profile `--profile` started, with where to write it. Global so that
/// the exits buried in the test runner can still write it first.
struct ProfileSession {
    profiler: solilang::debug::profiler::Profiler,
    out: String,
    name: String,
}

static PROFILE_SESSION: std::sync::Mutex<Option<ProfileSession>> = std::sync::Mutex::new(None);

/// How many functions the `--profile` summary lists.
const PROFILE_TOP: usize = 15;

/// Start the sampling profiler for `--profile`. `name` labels the profile
/// (the script, or the test run).
pub(crate) fn start_profile(
    args: &crate::cli::args::ProfileArgs,
    name: &str,
    entry_file: Option<&str>,
) {
    let started = if args.alloc {
        solilang::debug::profiler::start_alloc(entry_file)
    } else {
        solilang::debug::profiler::start_with_entry(args.hz, entry_file)
    };
    let Some(profiler) = started else {
        return;
    };
    let out = args
        .out
        .clone()
        .unwrap_or_else(|| "soli-profile.folded".to_string());
    if let Ok(mut session) = PROFILE_SESSION.lock() {
        *session = Some(ProfileSession {
            profiler,
            out,
            name: name.to_string(),
        });
    }
}

/// Stop the profiler `--profile` started, if any, write the profile and print
/// the hottest functions on stderr. Safe to call more than once.
pub(crate) fn finish_profile() {
    let Some(session) = PROFILE_SESSION.lock().ok().and_then(|mut s| s.take()) else {
        return;
    };
    let report = session.profiler.finish();
    let body = if session.out.ends_with(".json") {
        report.to_speedscope(&session.name)
    } else {
        report.to_folded()
    };
    eprintln!();
    if report.unit == solilang::debug::profiler::Unit::Bytes {
        eprintln!(
            "Profile: {:.1} MB allocated by Soli code over {:.0} ms wall time",
            report.total_ticks() as f64 / (1024.0 * 1024.0),
            report.elapsed.as_secs_f64() * 1000.0,
        );
    } else {
        let total_ms = report.period.as_secs_f64() * 1000.0 * report.total_ticks() as f64;
        eprintln!(
            "Profile: {:.0} ms sampled over {:.0} ms wall time, every {} µs",
            total_ms,
            report.elapsed.as_secs_f64() * 1000.0,
            report.period.as_micros()
        );
    }
    eprint!("{}", report.top_table(PROFILE_TOP));
    match fs::write(&session.out, body) {
        Ok(()) => eprintln!("Profile written to {}", session.out),
        Err(err) => eprintln!("Could not write the profile to {}: {}", session.out, err),
    }
}

pub(crate) fn finish_retained(args: &crate::cli::args::ProfileArgs) {
    let Some(report) = solilang::debug::retained::finish() else {
        eprintln!("Retention profile unavailable");
        process::exit(1);
    };
    let path = args.out.as_deref().unwrap_or("soli-retained.json");
    eprintln!(
        "Instances: {} created, {} retained, {} in cycles",
        report.created, report.retained, report.cyclic_instances
    );
    for site in report
        .sites
        .iter()
        .filter(|s| s.retained > 0)
        .take(PROFILE_TOP)
    {
        eprintln!(
            "  {}/{} {} ({:?}:{})  direct={} closure={} indirect={} downstream={}",
            site.retained,
            site.created,
            site.class,
            site.file,
            site.line,
            site.direct_cycles,
            site.closure_cycles,
            site.indirect_cycles,
            site.downstream
        );
    }
    for path in &report.cycle_paths {
        eprintln!("  Retention path  {}", path.join(" -> "));
    }
    if report.skipped > 0 {
        eprintln!(
            "Incomplete retention profile: {} checks skipped. Reduce the workload.",
            report.skipped
        );
    }
    if let Err(e) = serde_json::to_vec_pretty(&report)
        .map_err(std::io::Error::other)
        .and_then(|data| fs::write(path, data))
    {
        eprintln!("Could not write retention profile: {e}");
        process::exit(1);
    }
    eprintln!("Retention profile written to {path}");
    if let Some(limit) = args.max_cycles {
        if report.skipped > 0 || report.cyclic_instances > limit {
            eprintln!("Cannot satisfy the limit of {limit} cyclic instances");
            process::exit(1);
        }
    }
}

pub fn run_file(path: &str, options: &Options) {
    let path = Path::new(path);

    // Enforce a `soli_version` floor if this script lives inside a project.
    // A standalone script with no enclosing soli.toml is unaffected.
    let start_dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    if let Err(msg) = solilang::module::enforce_min_soli_version(start_dir) {
        eprintln!("{}", msg);
        process::exit(1);
    }

    // A thin script (`soli build tool.sl --thin`) carries its program, not
    // its source.
    if let Ok(bytes) = fs::read(path) {
        if let Some(payload) = crate::cli::standalone::thin_script_payload(&bytes) {
            crate::cli::standalone::run_thin_script(path, payload);
        }
    }
    let result = solilang::run_script_file_report(path, !options.no_type_check, options.engine);
    // A script's HTTP.stream_to streams run on a runtime that dies with this
    // process: let them finish (their jobs enqueued) before it ends.
    solilang::interpreter::builtins::http_class::wait_for_background_streams();
    finish_profile();

    if let Err(failure) = result {
        report_run_failure(&failure);
        process::exit(70);
    }
}

pub fn run_eval(code: &str, options: &Options) {
    // The same engine choice as a script file, so `soli --vm -e` and
    // `soli --tree -e` check what they say they check.
    let result = solilang::run_script_report(code, None, !options.no_type_check, options.engine);
    finish_profile();

    if let Err(failure) = result {
        report_run_failure(&failure);
        process::exit(70);
    }
}

/// `Error: <message>` — the line scripts have always grepped for — then the
/// code frame under it, when the error's place is known.
fn report_run_failure(failure: &solilang::RunFailure) {
    eprintln!("Error: {}", failure.error);
    let options = solilang::error::render::RenderOptions {
        color: solilang::error::render::stderr_color(),
    };
    eprint!(
        "{}",
        solilang::error::render::frame(&failure.diagnostic(), &failure.sources, options)
    );
}

/// `soli explain [code]`: what an error code or lint rule means.
pub fn run_explain(query: Option<&str>) {
    let Some(query) = query else {
        print!("{}", solilang::error::codes::index());
        return;
    };
    match solilang::error::codes::explain(query) {
        Ok(text) => print!("{}", text),
        Err(suggestion) => {
            eprintln!("Error: no error code or lint rule named '{}'.", query);
            match suggestion {
                Some(close) => {
                    eprintln!("Did you mean '{}'? (`soli explain` lists them all)", close)
                }
                None => eprintln!("Run `soli explain` to list the error codes and lint rules."),
            }
            process::exit(1);
        }
    }
}

pub fn run_repl() {
    solilang::repl_tui::run_tui_repl().unwrap();
}

/// `soli dap`: the Debug Adapter Protocol server, on stdio.
pub fn run_dap() {
    solilang::dap::set_test_runner(|path, filter| {
        // One worker, so one thread runs every spec and the debugger stops
        // there; no coverage, whose tracker would only slow stepping down.
        test_runner::run_test(
            &[path.to_string()],
            crate::cli::args::TestSelection::Default,
            Some(1),
            &[],
            None,
            true,
            false,
            false,
            solilang::performance::Options::default(),
            false,
            false,
            filter,
            false,
            false,
            Some(false),
            None,
            crate::cli::args::TestEngine::Vm,
            None,
        );
    });
    std::process::exit(solilang::dap::run());
}

#[cfg(feature = "lsp")]
pub fn run_lsp() {
    // Logs go to stderr so they don't corrupt the LSP stdio framing.
    let level = std::env::var("RUST_LOG")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(log::LevelFilter::Info);
    if log::set_logger(&StderrLogger).is_ok() {
        log::set_max_level(level);
    }
    solilang::lsp::start_lsp();
}

/// The language server's logger: one line per record on stderr. `RUST_LOG`
/// takes a bare level (`debug`, `warn`, `off`…); the default is `info`.
#[cfg(feature = "lsp")]
struct StderrLogger;

#[cfg(feature = "lsp")]
impl log::Log for StderrLogger {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        metadata.level() <= log::max_level()
    }

    fn log(&self, record: &log::Record) {
        if self.enabled(record.metadata()) {
            eprintln!("[{} {}] {}", record.level(), record.target(), record.args());
        }
    }

    fn flush(&self) {}
}

/// The same command in a build without the `lsp` feature: an editor gets
/// a plain refusal on stderr instead of a server that never answers. The VS
/// Code extension recognises it by "built without the `lsp` feature"
/// (`editors/vscode/src/lint.ts`) and falls back to `soli lint`: keep that
/// phrase.
#[cfg(not(feature = "lsp"))]
pub fn run_lsp() {
    eprintln!("This build of soli has no language server: it was built without the `lsp` feature.");
    std::process::exit(1);
}

// Keep the first spelling and order for diagnostics when CLI targets overlap.
fn unique_paths(paths: &mut Vec<std::path::PathBuf>) {
    let mut seen = std::collections::HashSet::new();
    paths.retain(|path| seen.insert(path.canonicalize().unwrap_or_else(|_| path.clone())));
}

pub fn run_lint(paths: &[String], format: OutputFormat, frames: bool) {
    let mut targets: Vec<std::path::PathBuf> = if paths.is_empty() {
        let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
        vec![cwd]
    } else {
        paths.iter().map(std::path::PathBuf::from).collect()
    };

    unique_paths(&mut targets);
    let mut files: Vec<std::path::PathBuf> = Vec::new();
    // Translation tables are data, not code — walking into them yields
    // hundreds of unactionable style hits. A file named explicitly on the
    // command line is always linted, so the skip stays overridable.
    let mut skipped_locale_files = 0usize;
    for t in &targets {
        if !t.exists() {
            eprintln!("Error: Path '{}' does not exist", t.display());
            process::exit(1);
        }
        if t.is_file() {
            files.push(t.clone());
        } else {
            for path in test_runner::collect_lint_files(t) {
                if solilang::lint::ignore::is_locale_file(&path) {
                    skipped_locale_files += 1;
                } else {
                    files.push(path);
                }
            }
        }
    }

    unique_paths(&mut files);
    if files.is_empty() {
        if format == OutputFormat::Json {
            // Still one JSON document: a CI step parsing stdout must not
            // trip over prose.
            println!(
                "{}",
                serde_json::json!({ "files_linted": 0, "issues": 0, "diagnostics": [] })
            );
            return;
        }
        println!(
            "No .sl or .slv files found.{}",
            locale_skip_note(skipped_locale_files)
        );
        return;
    }

    let mut total_issues = 0;
    let mut performance_warnings = 0;
    let mut files_with_issues = 0;
    let mut json_findings: Vec<serde_json::Value> = Vec::new();
    let render_options = solilang::error::render::RenderOptions {
        color: solilang::error::render::stdout_color(),
    };

    // Names two files declare: the one loaded last replaces the other. A
    // project-wide question, so asked once per application directory given.
    for target in targets.iter().filter(|t| t.join("app").is_dir()) {
        for (file, line, name) in super::openapi::References::in_app(target).unknown() {
            files_with_issues += 1;
            total_issues += 1;
            let message = format!("unknown struct {name}");
            if format == OutputFormat::Json {
                json_findings.push(serde_json::json!({"severity":"warning","code":"docs/openapi","name":null,"message":message,"file":file.display().to_string(),"line":line,"column":1,"hint":null,"secondary":[],"notes":[]}));
            } else {
                println!("{}:{line}:1 - [docs/openapi] {message}", file.display());
            }
        }
        let found = solilang::serve::global_names::find_in_app(target);
        if !found.is_empty() {
            files_with_issues += found.len();
        }
        for duplicate in &found {
            if format == OutputFormat::Json {
                json_findings.push(serde_json::json!({
                    "severity": "warning",
                    "code": "smell/duplicate-global",
                    "name": null,
                    "message": duplicate.message(target),
                    "file": duplicate.again.file.display().to_string(),
                    "line": duplicate.again.line,
                    "column": 1,
                    "hint": null,
                    "secondary": [],
                    "notes": [],
                }));
                continue;
            }
            println!(
                "{}:{}:1 - [smell/duplicate-global] {}",
                duplicate.again.file.display(),
                duplicate.again.line,
                duplicate.message(target)
            );
        }
        total_issues += found.len();

        // A bounded context reaching one `soli.toml` [contexts] does not let
        // it use.
        let crossings = solilang::serve::context_map::find_in_app(target);
        files_with_issues += crossings.len();
        total_issues += crossings.len();
        for crossing in &crossings {
            if format == OutputFormat::Json {
                json_findings.push(serde_json::json!({
                    "severity": "warning",
                    "code": "smell/context-boundary",
                    "name": null,
                    "message": crossing.message,
                    "file": crossing.file.display().to_string(),
                    "line": crossing.line,
                    "column": 1,
                    "hint": null,
                    "secondary": [],
                    "notes": [],
                }));
                continue;
            }
            println!(
                "{}:{}:1 - [smell/context-boundary] {}",
                crossing.file.display(),
                crossing.line,
                crossing.message
            );
        }

        // A feature slice naming a class another slice declares, when
        // `soli.toml` has a [slices] table (#1299).
        let couplings = solilang::serve::slice_map::find_in_app(target);
        files_with_issues += couplings.len();
        total_issues += couplings.len();
        for coupling in &couplings {
            if format == OutputFormat::Json {
                json_findings.push(serde_json::json!({
                    "severity": "warning",
                    "code": "smell/slice-coupling",
                    "name": null,
                    "message": coupling.message,
                    "file": coupling.file.display().to_string(),
                    "line": coupling.line,
                    "column": 1,
                    "hint": null,
                    "secondary": [],
                    "notes": [],
                }));
                continue;
            }
            println!(
                "{}:{}:1 - [smell/slice-coupling] {}",
                coupling.file.display(),
                coupling.line,
                coupling.message
            );
        }

        // A class missing a method of an interface it implements: the type
        // checker never runs on an app's files, so this is where it shows.
        let broken = solilang::serve::interface_contracts::find_in_app(target);
        files_with_issues += broken.len();
        total_issues += broken.len();
        for contract in &broken {
            if format == OutputFormat::Json {
                json_findings.push(serde_json::json!({
                    "severity": "warning",
                    "code": "smell/unimplemented-interface",
                    "name": null,
                    "message": contract.message(target),
                    "file": contract.file.display().to_string(),
                    "line": contract.line,
                    "column": 1,
                    "hint": null,
                    "secondary": [],
                    "notes": [],
                }));
                continue;
            }
            println!(
                "{}:{}:1 - [smell/unimplemented-interface] {}",
                contract.file.display(),
                contract.line,
                contract.message(target)
            );
        }
    }

    // The application's other files, read once for the whole run.
    let index = std::rc::Rc::default();
    for file in &files {
        let source = match fs::read_to_string(file) {
            Ok(s) => s,
            Err(e) => {
                // A file that cannot be read is an issue too: nothing in it
                // was checked. (Not UTF-8, no permission, a dangling link.)
                files_with_issues += 1;
                total_issues += 1;
                if format == OutputFormat::Json {
                    json_findings.push(read_error_json(file, &e));
                } else {
                    println!(
                        "{}:1:1 - [io/error] error reading file: {}",
                        file.display(),
                        e
                    );
                }
                continue;
            }
        };

        let linted = solilang::lint_file_in_run(&source, &file.display().to_string(), &index);
        let diagnostics = match linted {
            Ok(d) => d,
            Err(e) => {
                // A file that does not parse is an issue, and the worst one:
                // none of its rules ran. It was printed and then left out of
                // the count, so the run ended "No issues found." with exit
                // code 0 on a file that could not be read as Soli at all.
                // Reported like any finding — on stdout, at the error's own
                // place — so an editor or a CI annotation lands on it.
                files_with_issues += 1;
                total_issues += 1;
                let sources = solilang::error::source_map::SourceSet::new(&source, Some(file));
                let diagnostic = solilang::error::Diagnostic::from_error(&e, &sources);
                if format == OutputFormat::Json {
                    json_findings.push(diagnostic_json(&diagnostic, &sources, file));
                } else {
                    let (line, column) = e
                        .span()
                        .map(|span| (span.line, span.column))
                        .unwrap_or((1, 1));
                    // (The diagnostic's message: the error's own ends in
                    // " at L:C", which the line already says.)
                    println!(
                        "{}:{}:{} - [parse/error] {}",
                        file.display(),
                        line,
                        column,
                        diagnostic.message
                    );
                    if frames {
                        print!(
                            "{}",
                            solilang::error::render::frame(&diagnostic, &sources, render_options)
                        );
                    }
                }
                continue;
            }
        };

        if !diagnostics.is_empty() {
            files_with_issues += 1;
            let sources = (format == OutputFormat::Json || frames)
                .then(|| solilang::error::source_map::SourceSet::new(&source, Some(file)));
            for d in &diagnostics {
                // Performance heuristics are advisory in both output formats.
                if d.rule.starts_with("performance/") {
                    performance_warnings += 1;
                }
                if let Some(sources) = sources.as_ref().filter(|_| format == OutputFormat::Json) {
                    let diagnostic = solilang::error::Diagnostic::from_lint_fields(
                        d.rule, &d.message, d.span, sources,
                    );
                    json_findings.push(diagnostic_json(&diagnostic, sources, file));
                    continue;
                }
                println!(
                    "{}:{}:{} - [{}] {}",
                    file.display(),
                    d.span.line,
                    d.span.column,
                    d.rule,
                    d.message
                );
                if let Some(sources) = &sources {
                    let diagnostic = solilang::error::Diagnostic::from_lint_fields(
                        d.rule, &d.message, d.span, sources,
                    );
                    print!(
                        "{}",
                        solilang::error::render::frame(&diagnostic, sources, render_options)
                    );
                }
            }
            total_issues += diagnostics.len();
        }
    }

    if format == OutputFormat::Json {
        let summary = serde_json::json!({
            "files_linted": files.len(),
            "issues": total_issues,
            "diagnostics": json_findings,
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&summary).unwrap_or_default()
        );
        if total_issues > performance_warnings {
            process::exit(1);
        }
        return;
    }

    if total_issues > 0 {
        println!();
        println!(
            "{} issue(s) found in {} file(s){}",
            total_issues,
            files_with_issues,
            locale_skip_note(skipped_locale_files)
        );
        if total_issues > performance_warnings {
            process::exit(1);
        }
        return;
    }

    println!("No issues found.{}", locale_skip_note(skipped_locale_files));
}

/// Report skipped locale files so the omission is visible rather than silent.
fn locale_skip_note(count: usize) -> String {
    match count {
        0 => String::new(),
        1 => " (1 locale file skipped)".to_string(),
        n => format!(" ({} locale files skipped)", n),
    }
}

/// How `soli check` and `soli lint` print what they found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OutputFormat {
    /// One line per finding (and, for `check`, its code frame).
    #[default]
    Text,
    /// One JSON document on stdout, for editors and CI.
    Json,
}

fn read_error_json(file: &Path, error: &dyn std::fmt::Display) -> serde_json::Value {
    serde_json::json!({
        "severity": "error",
        "code": "io/error",
        "name": null,
        "message": format!("error reading file: {error}"),
        "file": file.display().to_string(),
        "line": 1,
        "column": 1,
        "hint": null,
        "secondary": [],
        "notes": [],
    })
}

/// A diagnostic as a JSON object, its `file` falling back to the file being
/// checked when the diagnostic has no location of its own.
fn diagnostic_json(
    diagnostic: &solilang::error::Diagnostic,
    sources: &solilang::error::source_map::SourceSet,
    file: &Path,
) -> serde_json::Value {
    let mut json = diagnostic.to_json(sources);
    if json["file"].is_null() {
        json["file"] = serde_json::Value::String(file.display().to_string());
    }
    json
}

pub fn run_check(
    paths: &[String],
    format: OutputFormat,
    level: Option<solilang::check::Level>,
    views: bool,
) {
    if let Err(error) = write_check(paths, format, level, views, std::io::stdout()) {
        if error.kind() != std::io::ErrorKind::BrokenPipe {
            eprintln!("Cannot write check results: {error}");
        }
        process::exit(1);
    }
}

fn write_check(
    paths: &[String],
    format: OutputFormat,
    level: Option<solilang::check::Level>,
    views: bool,
    mut output: impl std::io::Write,
) -> std::io::Result<()> {
    let mut targets: Vec<std::path::PathBuf> = if paths.is_empty() {
        let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
        vec![cwd]
    } else {
        paths.iter().map(std::path::PathBuf::from).collect()
    };

    unique_paths(&mut targets);
    let mut files: Vec<std::path::PathBuf> = Vec::new();
    for t in &targets {
        if !t.exists() {
            eprintln!("Error: Path '{}' does not exist", t.display());
            process::exit(1);
        }
        // Soli programs, and with `--views` (or a view named outright) the
        // `.slv` templates' code.
        if t.is_file() {
            files.push(t.clone());
        } else {
            files.extend(solilang::check::source_files(t));
            if views {
                files.extend(solilang::check::view_files(t));
            }
        }
    }

    unique_paths(&mut files);
    if files.is_empty() {
        if format == OutputFormat::Json {
            writeln!(
                output,
                "{}",
                serde_json::json!({
                    "files_checked": 0,
                    "errors": 0,
                    "warnings": 0,
                    "diagnostics": [],
                })
            )?;
            return Ok(());
        }
        writeln!(output, "No .sl files found.")?;
        return Ok(());
    }

    // Project mode. A running server loads every auto-loaded directory into one
    // environment, so a helper declared in one controller is callable from its
    // neighbours with no import — and the checker, reading one file at a time,
    // called every such reference undefined. On a freshly scaffolded `--eui`
    // application that was 137 errors out of 176, all naming five functions
    // declared in a sibling file of the same catalogue.
    //
    // A directory target is its own project root; a subdirectory or a file
    // of an application is widened to that application's root (`soli check
    // app` sees the models `soli check .` sees). `soli check one.sl` on a
    // loose script has no project around it and keeps the narrower view.
    let project = solilang::check::project(&targets);

    let checked = files.len();
    let mut total_errors = 0;
    let mut total_warnings = 0;
    let mut files_with_errors = 0;
    let mut json_diagnostics: Vec<serde_json::Value> = Vec::new();
    let render_options = solilang::error::render::RenderOptions {
        color: solilang::error::render::stdout_color(),
    };

    for file in &files {
        let is_view = file.extension().and_then(|e| e.to_str()) == Some("slv");
        let checked = if is_view {
            solilang::check::check_view(file, &project, level)
        } else {
            solilang::check::check_file(file, &project, level)
        };
        let report = match checked {
            Ok(report) => report,
            Err(e) => {
                files_with_errors += 1;
                total_errors += 1;
                if format == OutputFormat::Json {
                    json_diagnostics.push(read_error_json(file, &e));
                } else {
                    eprintln!("{}: error reading file: {}", file.display(), e);
                }
                continue;
            }
        };
        let diagnostics = report.diagnostics();
        if report.errors.is_empty() {
            total_warnings += report.warnings.len();
        } else {
            files_with_errors += 1;
            total_errors += report.errors.len();
        }
        match format {
            OutputFormat::Json => {
                for diagnostic in &diagnostics {
                    json_diagnostics.push(diagnostic_json(diagnostic, &report.sources, file));
                }
            }
            OutputFormat::Text => {
                // The first line is the one tools have always read; the code
                // frame follows it.
                let lines: Vec<String> = if report.errors.is_empty() {
                    report.warnings.iter().map(|w| w.to_string()).collect()
                } else {
                    report.errors.iter().map(|e| e.to_string()).collect()
                };
                for (line, diagnostic) in lines.iter().zip(&diagnostics) {
                    writeln!(output, "{}: {}", file.display(), line)?;
                    write!(
                        output,
                        "{}",
                        solilang::error::render::frame(diagnostic, &report.sources, render_options)
                    )?;
                }
            }
        }
    }

    if format == OutputFormat::Json {
        let summary = serde_json::json!({
            "files_checked": checked,
            "errors": total_errors,
            "warnings": total_warnings,
            "diagnostics": json_diagnostics,
        });
        writeln!(
            output,
            "{}",
            serde_json::to_string_pretty(&summary).unwrap_or_default()
        )?;
        if total_errors > 0 {
            process::exit(1);
        }
        return Ok(());
    }

    if total_errors > 0 {
        writeln!(output)?;
        writeln!(
            output,
            "{} error(s){} in {} of {} file(s)",
            total_errors,
            if total_warnings > 0 {
                format!(", {} warning(s)", total_warnings)
            } else {
                String::new()
            },
            files_with_errors,
            checked
        )?;
        process::exit(1);
    }

    if total_warnings > 0 {
        writeln!(output)?;
        writeln!(
            output,
            "No type errors, {} warning(s). Checked {} file(s).",
            total_warnings, checked
        )?;
        return Ok(());
    }

    writeln!(output, "No type errors. Checked {} file(s).", checked)?;
    Ok(())
}

use solilang::module::replace_project_file;

pub fn run_fmt(paths: &[String], check: bool, stdin: bool, migrate_raw_strings: bool) {
    use std::io::Read;
    if stdin {
        let mut source = String::new();
        if let Err(e) = std::io::stdin().read_to_string(&mut source) {
            eprintln!("Error reading stdin: {}", e);
            process::exit(1);
        }
        if migrate_raw_strings {
            source = solilang::fmt::migrate_legacy_raw_strings(&source).0;
        }
        match solilang::fmt::format_source(&source) {
            Ok(formatted) => print!("{}", formatted),
            Err(e) => {
                eprintln!("fmt: {}", e);
                process::exit(1);
            }
        }
        return;
    }

    let mut targets: Vec<std::path::PathBuf> = if paths.is_empty() {
        let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
        vec![cwd]
    } else {
        paths.iter().map(std::path::PathBuf::from).collect()
    };

    unique_paths(&mut targets);
    let mut files: Vec<std::path::PathBuf> = Vec::new();
    for t in &targets {
        if !t.exists() {
            eprintln!("Error: Path '{}' does not exist", t.display());
            process::exit(1);
        }
        if t.is_file() {
            files.push(t.clone());
        } else {
            files.extend(test_runner::collect_test_files(t));
        }
    }

    unique_paths(&mut files);
    if files.is_empty() {
        println!("No .sl files found.");
        return;
    }

    let mut changed = 0usize;
    let mut errors = 0usize;
    for file in &files {
        let source = match fs::read_to_string(file) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("{}: error reading file: {}", file.display(), e);
                errors += 1;
                continue;
            }
        };
        // `--migrate-raw-strings`: the removed `[[ … ]]` strings become
        // `"""…"""` before formatting. One that holds `"""` is left for a
        // human, and named.
        let migrated = if migrate_raw_strings {
            let (migrated, converted, skipped) = solilang::fmt::migrate_legacy_raw_strings(&source);
            if converted > 0 {
                println!(
                    "{}: {} `[[ … ]]` string(s) rewritten as \"\"\"…\"\"\"",
                    file.display(),
                    converted
                );
            }
            for line in skipped {
                eprintln!(
                    "{}:{}: `[[ … ]]` string holds \"\"\" — rewrite it by hand",
                    file.display(),
                    line
                );
                errors += 1;
            }
            migrated
        } else {
            source.clone()
        };
        let formatted = match solilang::fmt::format_source(&migrated) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("{}: {}", file.display(), e);
                errors += 1;
                // The migration is worth keeping even when the file does not
                // format (yet): it is what makes it parse again.
                if !check && migrated != source {
                    if let Err(e) = replace_project_file(file, &source, &migrated) {
                        eprintln!("{}: error writing: {}", file.display(), e);
                    }
                }
                continue;
            }
        };
        if formatted == source {
            continue;
        }
        changed += 1;
        if check {
            println!("would reformat: {}", file.display());
            print_unified_diff(&source, &formatted);
        } else if let Err(e) = replace_project_file(file, &source, &formatted) {
            eprintln!("{}: error writing: {}", file.display(), e);
            errors += 1;
        } else {
            println!("formatted: {}", file.display());
        }
    }

    if changed == 0 && errors == 0 {
        println!("All files are already formatted.");
    }
    if errors > 0 {
        process::exit(1);
    }
    if check && changed > 0 {
        process::exit(1);
    }
}

/// Print a minimal unified-style diff so `soli fmt --check` shows what
/// would change (and on which lines), not just which files would change.
/// Groups runs of consecutive differences into hunks with line numbers.
fn print_unified_diff(a: &str, b: &str) {
    let a_lines: Vec<&str> = a.lines().collect();
    let b_lines: Vec<&str> = b.lines().collect();
    let (mut i, mut j) = (0usize, 0usize);
    while i < a_lines.len() || j < b_lines.len() {
        // Skip matching prefix.
        while i < a_lines.len() && j < b_lines.len() && a_lines[i] == b_lines[j] {
            i += 1;
            j += 1;
        }
        if i >= a_lines.len() && j >= b_lines.len() {
            break;
        }
        // Find the next sync point: the shortest pair (di, dj) such that
        // a[i+di..] starts with b[j+dj..] (or vice versa). Bounded search.
        let mut di = 0usize;
        let mut dj = 0usize;
        let max_look = 200usize;
        'outer: for d in 1..=max_look {
            for k in 0..=d {
                let ai = k;
                let bj = d - k;
                if i + ai <= a_lines.len() && j + bj <= b_lines.len() {
                    let a_after = a_lines.get(i + ai);
                    let b_after = b_lines.get(j + bj);
                    if a_after == b_after && a_after.is_some() {
                        di = ai;
                        dj = bj;
                        break 'outer;
                    }
                }
            }
        }
        if di == 0 && dj == 0 {
            // No sync within bounds — flush the rest.
            di = a_lines.len() - i;
            dj = b_lines.len() - j;
        }
        // Print the hunk header (1-indexed line numbers).
        println!("  @@ -{},{} +{},{} @@", i + 1, di, j + 1, dj);
        for k in 0..di {
            println!("  - {}", a_lines[i + k]);
        }
        for k in 0..dj {
            println!("  + {}", b_lines[j + k]);
        }
        i += di;
        j += dj;
    }
}

/// Deploy to a remote server over SSH.
///
/// Unix-only, because it drives the system `ssh` and `rsync`, and present only
/// with the `ssh` feature, which the default build has. The other arm reports
/// that rather than failing the build, so the rest of the CLI stays available
/// in a build that cannot deploy.
#[cfg(not(all(unix, feature = "ssh")))]
pub fn run_deploy(_folder: Option<&str>) {
    if cfg!(unix) {
        eprintln!("This build of soli has no `deploy`: it was built without the `ssh` feature.");
    } else {
        eprintln!("`soli deploy` is only available on Unix systems.");
    }
    std::process::exit(1);
}

/// `soli env <up|down|list|url>` — per-branch preview environments.
pub fn run_env(action: &EnvAction, folder: &str, server: Option<&str>, proxy_url: Option<&str>) {
    use solilang::module::preview;

    let app_path = Path::new(folder);
    if !app_path.exists() {
        eprintln!("Error: folder '{}' does not exist", folder);
        process::exit(1);
    }

    let config = match preview::PreviewConfig::load(app_path) {
        Ok(config) => config,
        Err(e) => {
            eprintln!("Error: {}", e);
            process::exit(1);
        }
    };

    // `--server` means a remote environment on the public domain base.
    let remote = server.is_some();

    if let EnvAction::List = action {
        match preview::list(app_path, &config, remote) {
            Ok(domains) if domains.is_empty() => println!("No preview environments."),
            Ok(domains) => {
                for domain in domains {
                    println!("{}", domain);
                }
            }
            Err(e) => {
                eprintln!("Error: {}", e);
                process::exit(1);
            }
        }
        return;
    }

    let requested_branch = match action {
        EnvAction::Up { branch, .. }
        | EnvAction::Down { branch, .. }
        | EnvAction::Url { branch } => branch.clone(),
        EnvAction::List => None,
    };

    let branch = match requested_branch.or_else(|| current_git_branch(app_path)) {
        Some(branch) => branch,
        None => {
            eprintln!(
                "Error: could not determine the branch — pass one explicitly, e.g. `soli env up --branch feat/x`"
            );
            process::exit(1);
        }
    };

    let env = match preview::resolve(app_path, &branch, &config, remote) {
        Ok(env) => env,
        Err(e) => {
            eprintln!("Error: {}", e);
            process::exit(1);
        }
    };

    let result = match action {
        // `--no-seed` and `seed = false` are both vetoes, so seeding needs both
        // to allow it.
        EnvAction::Up { no_seed, .. } => {
            preview::up(app_path, &config, &env, config.seed && !*no_seed)
        }
        EnvAction::Down { keep_data, .. } => {
            let url = proxy_url
                .map(str::to_string)
                .or_else(|| resolve_proxy_url(app_path, server));
            preview::down(&config, &env, url.as_deref(), *keep_data)
        }
        EnvAction::Url { .. } => {
            println!("{}", env.url());
            Ok(())
        }
        EnvAction::List => Ok(()),
    };

    if let Err(e) = result {
        eprintln!("Error: {}", e);
        process::exit(1);
    }
}

/// Current branch of the repo containing `folder`, if it is on one.
fn current_git_branch(folder: &Path) -> Option<String> {
    let output = std::process::Command::new("git")
        .current_dir(folder)
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let branch = String::from_utf8_lossy(&output.stdout).trim().to_string();
    // Detached HEAD has no branch to name an environment after.
    if branch.is_empty() || branch == "HEAD" {
        return None;
    }
    Some(branch)
}

/// Proxy admin URL used by teardown to stop the app.
///
/// A local environment always targets the local proxy. It deliberately never
/// falls back to a `deploy.toml` server: that would send a stop for a local
/// preview to a production proxy, where an app of the same name may be serving
/// real traffic.
fn resolve_proxy_url(folder: &Path, server: Option<&str>) -> Option<String> {
    const DEFAULT_LOCAL_PROXY_ADMIN: &str = "http://127.0.0.1:9090";

    let Some(name) = server else {
        return Some(
            std::env::var("SOLI_PROXY_ADMIN_URL")
                .ok()
                .filter(|url| !url.is_empty())
                .unwrap_or_else(|| DEFAULT_LOCAL_PROXY_ADMIN.to_string()),
        );
    };

    let config = solilang::module::deploy_config::load_deploy_config(folder).ok()?;
    config
        .servers
        .iter()
        .find(|entry| entry.name == name)
        .map(|entry| entry.proxy_url.clone())
        .filter(|url| !url.is_empty())
}

#[cfg(all(unix, feature = "ssh"))]
pub fn run_deploy(folder: Option<&str>) {
    let path = if let Some(f) = folder {
        Path::new(f).to_path_buf()
    } else {
        std::env::current_dir().expect("Failed to get current directory")
    };

    println!("Deploying from {}...", path.display());

    let config = match solilang::module::deploy_config::load_deploy_config(&path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("Error: {}", e);
            std::process::exit(1);
        }
    };

    if config.servers.is_empty() {
        eprintln!("Error: No servers configured in deploy.toml");
        std::process::exit(1);
    }

    println!(
        "Deploying to {} server(s) in parallel...",
        config.servers.len()
    );
    println!();

    let rt = tokio::runtime::Runtime::new().expect("Failed to create Tokio runtime");
    let results = match rt.block_on(solilang::module::deploy::deploy(config)) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("Error: {}", e);
            std::process::exit(1);
        }
    };

    solilang::module::deploy::print_summary(&results);

    let all_success = results.iter().all(|r| r.success);
    if !all_success {
        std::process::exit(1);
    }
}

#[allow(clippy::too_many_arguments)]
pub fn run_test(
    paths: &[String],
    selection: crate::cli::args::TestSelection,
    jobs: Option<usize>,
    coverage_formats: &[String],
    coverage_min: Option<f64>,
    no_coverage: bool,
    show_uncovered: bool,
    fail_on_n1: bool,
    performance: solilang::performance::Options,
    browser: bool,
    headed: bool,
    filter: Option<&str>,
    fail_fast: bool,
    require_assertions: bool,
    strict: Option<bool>,
    max_pending: Option<usize>,
    engine: crate::cli::args::TestEngine,
    known_failures: Option<&str>,
    watch: bool,
) {
    if watch {
        if PROFILE_SESSION.lock().is_ok_and(|s| s.is_some()) {
            eprintln!("--profile cannot be combined with --watch");
            process::exit(64);
        }
        watch_tests(paths);
        return;
    }
    test_runner::run_test(
        paths,
        selection,
        jobs,
        coverage_formats,
        coverage_min,
        no_coverage,
        show_uncovered,
        fail_on_n1,
        performance,
        browser,
        headed,
        filter,
        fail_fast,
        require_assertions,
        strict,
        max_pending,
        engine,
        known_failures,
    );
}

/// Newest modification time among the `.sl` / `.slv` files under `roots`.
fn newest_source_mtime(roots: &[PathBuf]) -> Option<web_time::SystemTime> {
    fn walk(dir: &Path, newest: &mut Option<web_time::SystemTime>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                let skip = matches!(
                    path.file_name().and_then(|n| n.to_str()),
                    Some("node_modules" | "target" | ".git" | "coverage")
                );
                if !skip {
                    walk(&path, newest);
                }
            } else if matches!(
                path.extension().and_then(|e| e.to_str()),
                Some("sl" | "slv")
            ) {
                if let Some(modified) = entry.metadata().ok().and_then(|m| m.modified().ok()) {
                    if newest.is_none_or(|current| modified > current) {
                        *newest = Some(modified);
                    }
                }
            }
        }
    }
    let mut newest = None;
    for root in roots {
        walk(root, &mut newest);
    }
    newest
}

/// `soli test --watch`: run the suite in a child process (so each run starts
/// from a clean interpreter), then poll the sources and rerun on change.
fn watch_tests(paths: &[String]) {
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("soli"));
    let child_args: Vec<String> = std::env::args()
        .skip(1)
        .filter(|arg| arg != "--watch" && arg != "-w")
        .collect();
    let mut roots: Vec<PathBuf> = ["app", "config", "lib", "tests", "db"]
        .iter()
        .map(PathBuf::from)
        .filter(|dir| dir.exists())
        .collect();
    roots.extend(paths.iter().map(PathBuf::from).filter(|path| path.exists()));
    if roots.is_empty() {
        roots.push(PathBuf::from("."));
    }

    loop {
        let seen = newest_source_mtime(&roots);
        println!("\x1b[2m--- soli test --watch: running ---\x1b[0m");
        let _ = process::Command::new(&exe).args(&child_args).status();
        println!("\x1b[2m--- watching for changes (Ctrl-C to stop) ---\x1b[0m");
        while newest_source_mtime(&roots) == seen {
            std::thread::sleep(std::time::Duration::from_millis(400));
        }
    }
}

pub fn run_init(ci: Option<CiProvider>) {
    if let Err(error) = init_project(ci) {
        eprintln!("soli init: {error}");
        process::exit(1);
    }
}

fn ci_workflow(provider: CiProvider) -> (&'static Path, String) {
    let (path, template) = match provider {
        CiProvider::GitHub => (".github/workflows/soli.yml", include_str!("soli-ci.yml")),
        CiProvider::GitLab => (".gitlab-ci.yml", include_str!("gitlab-ci.yml")),
    };
    // Embed the same Bash steps in both workflows at their YAML indentation.
    let mut rendered = String::new();
    for line in template.lines() {
        let script = match line.trim_start() {
            "__INSTALL__" => include_str!("ci-install.sh"),
            "__CHECKS__" => include_str!("ci-checks.sh"),
            _ => {
                rendered.push_str(line);
                rendered.push('\n');
                continue;
            }
        };
        let indent = &line[..line.len() - line.trim_start().len()];
        for command in script.lines() {
            rendered.push_str(indent);
            rendered.push_str(command);
            rendered.push('\n');
        }
    }
    (
        Path::new(path),
        rendered.replace("__SOLI_VERSION__", env!("CARGO_PKG_VERSION")),
    )
}

fn init_project(ci: Option<CiProvider>) -> std::io::Result<()> {
    use solilang::module::Package;
    use std::io::{Error, ErrorKind, Write};

    let manifest = Path::new("soli.toml");
    let exists = manifest.try_exists()? || manifest.is_symlink();
    if exists && (ci.is_none() || manifest.is_symlink() || !manifest.is_file()) {
        return Err(Error::new(
            ErrorKind::AlreadyExists,
            "soli.toml already exists in this directory",
        ));
    }
    let workflow = ci.map(ci_workflow);
    if let Some((path, template)) = &workflow {
        for dir in path
            .ancestors()
            .skip(1)
            .filter(|d| !d.as_os_str().is_empty())
        {
            if dir.is_symlink() || (dir.try_exists()? && !dir.is_dir()) {
                return Err(Error::other(format!(
                    "expected a local directory at {}",
                    dir.display()
                )));
            }
        }
        if path.is_symlink()
            || (path.try_exists()? && (!path.is_file() || fs::read(path)? != template.as_bytes()))
        {
            return Err(Error::new(
                ErrorKind::AlreadyExists,
                format!("{} already exists with different contents", path.display()),
            ));
        }
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
    }

    if !exists {
        let name = env::current_dir()?
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "my-package".to_string());
        File::create_new(manifest)?.write_all(Package::new(&name).to_toml().as_bytes())?;
        println!("Created soli.toml");
    }
    if let Some((path, template)) = workflow {
        if path.try_exists()? {
            println!("{} is up to date", path.display());
        } else {
            File::create_new(path)?.write_all(template.as_bytes())?;
            println!("Created {}", path.display());
        }
    }
    if ci.is_some() && !Path::new("tests").is_dir() && !Path::new("app/features").is_dir() {
        println!("Add a test with an assertion in tests/ before running CI.");
    }
    Ok(())
}

fn load_project_lock(path: &Path) -> solilang::module::lockfile::LockFile {
    solilang::module::lockfile::LockFile::load(path).unwrap_or_else(|error| {
        eprintln!("Error loading {}: {error}", path.display());
        process::exit(1);
    })
}

pub fn run_add(
    name: &str,
    git: &Option<String>,
    path: &Option<String>,
    tag: &Option<String>,
    branch: &Option<String>,
    rev: &Option<String>,
    version: &Option<String>,
) {
    use solilang::module::{installer, Dependency, Package};

    let toml_path = match Package::find(Path::new(".")) {
        Some(p) => p,
        None => {
            eprintln!("No soli.toml found. Run 'soli init' first.");
            process::exit(1);
        }
    };

    let mut pkg = Package::load(&toml_path).unwrap_or_else(|e| {
        eprintln!("Error: Failed to load soli.toml: {}", e);
        process::exit(1);
    });

    let dep = if let Some(git_url) = git {
        Dependency::Git {
            url: git_url.clone(),
            tag: tag.clone(),
            branch: branch.clone(),
            rev: rev.clone(),
        }
    } else if let Some(dep_path) = path {
        Dependency::Path(dep_path.clone())
    } else if let Some(ver) = version {
        Dependency::Version(ver.clone())
    } else {
        eprintln!("Error: Must specify --git, --path, or --version");
        print_usage();
        process::exit(64);
    };

    let lock_path = toml_path.with_file_name("soli.lock");
    let mut lock = load_project_lock(&lock_path);
    installer::add_dependency(&mut pkg, name, dep.clone());

    write_dependencies(&toml_path, &pkg).unwrap_or_else(|e| {
        eprintln!("Error: Failed to write soli.toml: {}", e);
        process::exit(1);
    });

    println!();
    println!("  \x1b[32m\x1b[1m✓\x1b[0m Added dependency '{}'", name);

    if matches!(dep, Dependency::Git { .. } | Dependency::Version(_)) {
        println!();
        println!("  Installing...");
        if let Err(e) = installer::install_all(&pkg, &mut lock, &lock_path) {
            eprintln!("  \x1b[31mError:\x1b[0m {}", e);
            process::exit(1);
        }
    }

    println!();
}

/// Write the package's dependencies into its `soli.toml`, the rest as it was.
fn write_dependencies(manifest: &Path, package: &solilang::module::Package) -> std::io::Result<()> {
    let text = fs::read_to_string(manifest)?;
    let updated = package.write_dependencies(&text);
    if text.parse::<toml::Table>().is_ok() {
        updated
            .parse::<toml::Table>()
            .map_err(std::io::Error::other)?;
    }
    replace_project_file(manifest, &text, &updated)
}

pub fn run_remove(name: &str) {
    use solilang::module::{installer, Package};

    let toml_path = match Package::find(Path::new(".")) {
        Some(p) => p,
        None => {
            eprintln!("No soli.toml found.");
            process::exit(1);
        }
    };

    let mut pkg = Package::load(&toml_path).unwrap_or_else(|e| {
        eprintln!("Error: Failed to load soli.toml: {}", e);
        process::exit(1);
    });

    if !pkg.dependencies.contains_key(name) {
        eprintln!("Error: Dependency '{}' not found in soli.toml", name);
        process::exit(1);
    }

    let lock_path = toml_path.with_file_name("soli.lock");
    let mut lock = load_project_lock(&lock_path);

    installer::remove_dependency(&mut pkg, name, &mut lock);

    write_dependencies(&toml_path, &pkg).unwrap_or_else(|e| {
        eprintln!("Error: Failed to write soli.toml: {}", e);
        process::exit(1);
    });

    if let Err(e) = lock.save(&lock_path) {
        eprintln!("Error: soli.toml changed but updating soli.lock failed: {e}");
        process::exit(1);
    }

    println!();
    println!("  \x1b[32m\x1b[1m✓\x1b[0m Removed dependency '{}'", name);
    println!();
}

pub fn run_install(frozen: bool) {
    use solilang::module::{installer, Package};

    let toml_path = match Package::find(Path::new(".")) {
        Some(p) => p,
        None => {
            eprintln!("No soli.toml found. Run 'soli init' first.");
            process::exit(1);
        }
    };

    let pkg = Package::load(&toml_path).unwrap_or_else(|e| {
        eprintln!("Error: Failed to load soli.toml: {}", e);
        process::exit(1);
    });

    let lock_path = toml_path.with_file_name("soli.lock");
    let mut lock = load_project_lock(&lock_path);

    let remote_deps: Vec<_> = pkg
        .dependencies
        .iter()
        .filter(|(_, d)| {
            matches!(
                d,
                solilang::module::Dependency::Git { .. } | solilang::module::Dependency::Version(_)
            )
        })
        .collect();

    if remote_deps.is_empty() {
        println!();
        println!("  No remote dependencies to install.");
        println!();
        return;
    }

    println!();
    println!("  \x1b[1mInstalling dependencies...\x1b[0m");
    println!();

    let installed = if frozen {
        installer::install_frozen(&pkg, &mut lock)
    } else {
        installer::install_all(&pkg, &mut lock, &lock_path)
    };
    if let Err(e) = installed {
        eprintln!("  \x1b[31mError:\x1b[0m {}", e);
        process::exit(1);
    }

    let summary = installer::installed_summary(&lock);
    if !summary.is_empty() {
        println!();
        println!(
            "  \x1b[32m\x1b[1m✓\x1b[0m {} package(s) installed",
            summary.len()
        );
        for (name, rev, _) in &summary {
            println!("    {} @ {}", name, rev);
        }
    }
    println!();
}

/// `soli update docs [folder]` — rewrite agent guides and bundled language
/// docs from the templates embedded in this `soli` binary (sourced from the
/// soli_lang tree at compile time). Use after upgrading soli so existing
/// projects pick up current CLAUDE.md / docs/ content.
pub fn run_update_docs(folder: &str) {
    use solilang::scaffold::app_generator::update_project_docs;

    let app_path = Path::new(folder);
    println!();
    println!(
        "  \x1b[1mUpdating project docs from soli {}…\x1b[0m",
        VERSION
    );
    println!();

    match update_project_docs(app_path) {
        Ok(paths) => {
            for rel in &paths {
                println!("    \x1b[36m{rel}\x1b[0m");
            }
            println!("    \x1b[36mdocs/\x1b[0m  (language reference from www/docs)");
            println!();
            println!(
                "  \x1b[32m\x1b[1m✓\x1b[0m Rewrote {} agent files + docs/ (custom edits in those paths were replaced)",
                paths.len()
            );
            println!(
                "  \x1b[2mTip: keep project-specific notes in a separate file, or re-apply them after update docs.\x1b[0m"
            );
            println!();
        }
        Err(e) => {
            eprintln!("  \x1b[31mError:\x1b[0m {e}");
            process::exit(1);
        }
    }
}

pub fn run_update(name: Option<&str>) {
    use solilang::module::{installer, Package};

    let toml_path = match Package::find(Path::new(".")) {
        Some(p) => p,
        None => {
            eprintln!("No soli.toml found. Run 'soli init' first.");
            process::exit(1);
        }
    };

    let pkg = Package::load(&toml_path).unwrap_or_else(|e| {
        eprintln!("Error: Failed to load soli.toml: {}", e);
        process::exit(1);
    });

    let lock_path = toml_path.with_file_name("soli.lock");
    let mut lock = load_project_lock(&lock_path);

    println!();
    println!("  \x1b[1mUpdating dependencies...\x1b[0m");
    println!();

    let result = if let Some(pkg_name) = name {
        installer::update_package(pkg_name, &pkg, &mut lock, &lock_path)
    } else {
        installer::update_all(&pkg, &mut lock, &lock_path)
    };

    if let Err(e) = result {
        eprintln!("  \x1b[31mError:\x1b[0m {}", e);
        process::exit(1);
    }

    let summary = installer::installed_summary(&lock);
    if !summary.is_empty() {
        println!();
        println!(
            "  \x1b[32m\x1b[1m✓\x1b[0m {} package(s) up to date",
            summary.len()
        );
        for (name, rev, _) in &summary {
            println!("    {} @ {}", name, rev);
        }
    }
    println!();
}

/// The latest release of `repo`, without the GitHub API when it can:
/// `github.com/<repo>/releases/latest` redirects to `/releases/tag/vX.Y.Z`,
/// read from its `Location` without following it. That page has no quota;
/// the API allows 60 unauthenticated calls an hour per address, shared with
/// every other tool on the machine or the network. The API is the fallback,
/// with `GITHUB_TOKEN` / `GH_TOKEN` when set (5,000 calls an hour).
fn latest_release_version(repo: &str) -> Result<String, String> {
    let no_redirect = reqwest::blocking::Client::builder()
        .user_agent("soli-lang-cli")
        .min_tls_version(reqwest::tls::Version::TLS_1_2)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| format!("Failed to create HTTP client: {e}"))?;
    let page = format!("https://github.com/{repo}/releases/latest");
    let redirect_error = match no_redirect.head(&page).send() {
        Ok(resp) => {
            let location = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|value| value.to_str().ok());
            match location.and_then(version_from_release_location) {
                Some(version) => return Ok(version),
                None => format!("{page} answered {} with no release tag", resp.status()),
            }
        }
        Err(e) => format!("{page}: {e}"),
    };
    latest_release_from_api(&no_redirect, repo)
        .map_err(|api_error| format!("{api_error} (and {redirect_error})"))
}

/// `https://github.com/o/r/releases/tag/v3.2.0` → `3.2.0`.
fn version_from_release_location(location: &str) -> Option<String> {
    let (_, tag) = location.rsplit_once("/releases/tag/")?;
    let version = tag.trim_end_matches('/').trim_start_matches('v');
    looks_like_version(version).then(|| version.to_string())
}

/// `3.2.0`, `3.2.0-rc.1`: what `soli update <arg>` takes as a release of
/// soli rather than a package's name.
pub(crate) fn looks_like_version(text: &str) -> bool {
    let core = text.trim_start_matches('v');
    let numbers = core.split(['-', '+']).next().unwrap_or("");
    let parts: Vec<&str> = numbers.split('.').collect();
    parts.len() >= 2
        && parts
            .iter()
            .all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit()))
}

fn latest_release_from_api(
    client: &reqwest::blocking::Client,
    repo: &str,
) -> Result<String, String> {
    let url = format!("https://api.github.com/repos/{repo}/releases/latest");
    let mut request = client.get(&url);
    let token = ["GITHUB_TOKEN", "GH_TOKEN"]
        .iter()
        .find_map(|name| std::env::var(name).ok().filter(|v| !v.trim().is_empty()));
    if let Some(token) = &token {
        request = request.bearer_auth(token.trim());
    }
    let resp = request
        .send()
        .map_err(|e| format!("Failed to fetch latest release: {e}"))?;
    let status = resp.status();
    let header = |name: &str| {
        resp.headers()
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string)
    };
    if (status == reqwest::StatusCode::FORBIDDEN
        || status == reqwest::StatusCode::TOO_MANY_REQUESTS)
        && header("x-ratelimit-remaining").as_deref() == Some("0")
    {
        return Err(rate_limit_message(
            header("x-ratelimit-reset").and_then(|s| s.parse().ok()),
            token.is_some(),
        ));
    }
    if status == reqwest::StatusCode::NOT_FOUND {
        return Err("Release not found".to_string());
    }
    let resp = resp
        .error_for_status()
        .map_err(|e| format!("GitHub API error: {e}"))?;
    let json: serde_json::Value = resp
        .json()
        .map_err(|e| format!("Failed to parse GitHub response: {e}"))?;
    json["tag_name"]
        .as_str()
        .map(|tag| tag.trim_start_matches('v').to_string())
        .ok_or_else(|| "GitHub's answer names no release".to_string())
}

/// What a 403 for an exhausted quota says, with the local time it resets.
fn rate_limit_message(reset_epoch: Option<i64>, had_token: bool) -> String {
    let when = reset_epoch
        .and_then(|secs| chrono::DateTime::from_timestamp(secs, 0))
        .map(|utc| {
            format!(
                "try again after {}",
                utc.with_timezone(&chrono::Local).format("%H:%M")
            )
        })
        .unwrap_or_else(|| "try again later".to_string());
    if had_token {
        format!("GitHub API quota used up: {when}, or run `soli update X.Y.Z` with the version")
    } else {
        format!(
            "GitHub API quota used up: {when}, set GITHUB_TOKEN, or run `soli update X.Y.Z` with the version"
        )
    }
}

pub fn run_self_update(requested: Option<String>) -> Result<(), Box<dyn std::error::Error>> {
    let repo = "solisoft/soli_lang";
    let current_version = VERSION;

    println!();
    println!("  \x1b[1mChecking for updates...\x1b[0m");
    println!();

    let os = match std::env::consts::OS {
        "linux" => "linux",
        "macos" => "darwin",
        _ => {
            eprintln!("  \x1b[31mError:\x1b[0m Unsupported operating system");
            process::exit(1);
        }
    };

    let arch = match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" | "arm64" => "arm64",
        _ => {
            eprintln!(
                "  \x1b[31mError:\x1b[0m Unsupported architecture: {}",
                std::env::consts::ARCH
            );
            process::exit(1);
        }
    };

    // SEC-042a: same TLS-1.2 floor as the shared runtime clients in
    // `http_class.rs`. The `rustls-tls` backend already refuses 1.0/1.1
    // today; the explicit setting prevents a silent regain of a
    // downgrade-prone handshake on a future backend swap.
    let client = reqwest::blocking::Client::builder()
        .user_agent("soli-lang-cli")
        .min_tls_version(reqwest::tls::Version::TLS_1_2)
        .build()
        .map_err(|e| format!("Failed to create HTTP client: {e}"))?;

    // A version asked for needs no lookup; otherwise the latest release.
    let latest = match requested.as_deref() {
        Some(version) => version.trim_start_matches('v').to_string(),
        None => match latest_release_version(repo) {
            Ok(version) => version,
            Err(e) => {
                eprintln!("  \x1b[31mError:\x1b[0m {}", e);
                process::exit(1);
            }
        },
    };
    let latest_tag = latest.as_str();
    let requested_is_some = requested.is_some();

    // Gate on a *numeric* comparison so we never downgrade. The previous
    // guard only short-circuited the exactly-equal case, so a machine running
    // a newer build than the latest published release (e.g. a locally built
    // or pre-release binary) would silently install the older release.
    match solilang::module::compare_versions(latest_tag, current_version) {
        std::cmp::Ordering::Equal => {
            println!(
                "  You are already running the latest version: v{}",
                current_version
            );
            println!();
            if let Ok(soli) = std::env::current_exe() {
                update_zeus(&soli, current_version);
            }
            return Ok(());
        }
        // A version named on the command line is installed even when older:
        // that is how a project goes back to the release it pins.
        std::cmp::Ordering::Less if requested_is_some => {}
        std::cmp::Ordering::Less => {
            println!("  Current version: v{}", current_version);
            println!("  Latest release:  v{}", latest_tag);
            println!();
            println!("  Your installed version is newer than the latest published release —");
            println!("  nothing to do (refusing to downgrade).");
            println!();
            return Ok(());
        }
        std::cmp::Ordering::Greater => {}
    }

    println!("  Current version: v{}", current_version);
    println!("  Latest version: v{}", latest_tag);
    println!();

    let tarball = format!("soli-{}-{}.tar.gz", os, arch);
    let download_url = format!(
        "https://github.com/{}/releases/download/v{}/{}",
        repo, latest_tag, tarball
    );

    println!("  Downloading {}...", tarball);

    // SEC-041: stage the tarball + extracted binary in a fresh, mode-0700,
    // randomly-named directory. The previous flow used `/tmp/<tarball>`
    // and `/tmp/soli`, both predictable shared-tmp paths — a co-tenant
    // could pre-create `/tmp/soli` as a symlink to `~/.cargo/bin/soli`
    // (or any privileged file) and the `tar::unpack` + `fs::rename` +
    // `chmod 0755` sequence would clobber the target. `tempfile::tempdir`
    // returns a unique directory whose name no other user can predict
    // and whose mode is 0700 on Unix. The dir is dropped (and its
    // contents wiped) when `_temp_dir` goes out of scope at the end of
    // this function, so cleanup is automatic on every exit path.
    let temp_dir = tempfile::Builder::new()
        .prefix("soli-update-")
        .tempdir()
        .map_err(|e| format!("Failed to create temp directory: {}", e))?;
    let tarball_path = temp_dir.path().join(&tarball);
    let binary_path = temp_dir.path().join("soli");

    let response = client
        .get(&download_url)
        .send()
        .map_err(|e| format!("Failed to download: {}", e))
        .and_then(|resp| {
            if resp.status() == reqwest::StatusCode::NOT_FOUND {
                Err(format!(
                    "Release asset not found: {} - may not be available for {}-{}",
                    latest_tag, os, arch
                ))
            } else {
                resp.error_for_status()
                    .map_err(|e| format!("Download error: {}", e))
            }
        });

    let mut response = match response {
        Ok(r) => r,
        Err(e) => {
            eprintln!("  \x1b[31mError:\x1b[0m {}", e);
            process::exit(1);
        }
    };

    let mut file = std::fs::File::create(&tarball_path)
        .map_err(|e| format!("Failed to create temp file: {}", e))
        .expect("Failed to create temp file");

    response
        .copy_to(&mut file)
        .map_err(|e| format!("Failed to write download: {}", e))
        .expect("Failed to write download");
    drop(file);

    // SEC-041: verify the tarball against the published SHA256 before any
    // extraction or privileged install step. Releases publish a
    // `<tarball>.sha256` sibling asset. If the asset is missing we warn
    // and continue (older releases predating this requirement won't have
    // it); a present-but-mismatched checksum hard-fails so a tampered
    // download cannot reach `tar::unpack` or `chmod 0755`.
    let actual_sha = match sha256_of_file(&tarball_path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("  \x1b[31mError:\x1b[0m hashing download: {}", e);
            process::exit(1);
        }
    };
    let sha_url = format!("{}.sha256", download_url);
    match client.get(&sha_url).send() {
        Ok(resp) if resp.status().is_success() => {
            let body = resp
                .text()
                .map_err(|e| format!("Failed to read .sha256: {}", e))?;
            let expected = body.split_whitespace().next().unwrap_or("").to_lowercase();
            if expected.is_empty() {
                eprintln!("  \x1b[31mError:\x1b[0m empty .sha256 file at {}", sha_url);
                process::exit(1);
            }
            if expected != actual_sha {
                eprintln!(
                    "  \x1b[31mError:\x1b[0m checksum mismatch: expected {}, got {}",
                    expected, actual_sha
                );
                process::exit(1);
            }
            println!("  Checksum verified.");
        }
        Ok(resp) if resp.status() == reqwest::StatusCode::NOT_FOUND => {
            // Every release publishes its digest. One that answers 404 for
            // it is not installed over the running binary on a warning:
            // the bytes would be run as they came.
            eprintln!(
                "  \x1b[31mError:\x1b[0m no .sha256 published for v{} — refusing to install \
                 an unverified binary.",
                latest_tag
            );
            process::exit(1);
        }
        Ok(resp) => {
            eprintln!(
                "  \x1b[31mError:\x1b[0m fetching .sha256: HTTP {}",
                resp.status()
            );
            process::exit(1);
        }
        Err(e) => {
            eprintln!("  \x1b[31mError:\x1b[0m fetching .sha256: {}", e);
            process::exit(1);
        }
    }

    // The digest is published beside the tarball: whoever can replace one
    // can replace the other. A binary built with a release key also wants
    // the signature (`<tarball>.sig`), which only the key's holder can make.
    if let Some(pubkey) = solilang::update::release_pubkey() {
        let sig_url = format!("{}.sig", download_url);
        let signature = match client.get(&sig_url).send() {
            Ok(resp) if resp.status().is_success() => resp
                .text()
                .map_err(|e| format!("Failed to read .sig: {}", e))?,
            Ok(resp) => {
                eprintln!(
                    "  \x1b[31mError:\x1b[0m no signature published for v{} (HTTP {}) — \
                     refusing to install a binary this release key did not sign.",
                    latest_tag,
                    resp.status()
                );
                process::exit(1);
            }
            Err(e) => {
                eprintln!("  \x1b[31mError:\x1b[0m fetching .sig: {}", e);
                process::exit(1);
            }
        };
        // Signed for this tag and this artifact, by name: an older release
        // served under the latest tag, or another artifact of the same key,
        // carries a signature that is not this one.
        if let Err(e) = solilang::update::verify_release(
            &format!("v{}", latest_tag),
            &tarball,
            &actual_sha,
            &signature,
            pubkey,
        ) {
            eprintln!("  \x1b[31mError:\x1b[0m {} — refusing to install.", e);
            process::exit(1);
        }
        println!("  Signature verified.");
    }

    println!("  Extracting...");
    let tf = std::fs::File::open(&tarball_path).expect("Failed to open tarball");
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(tf));
    archive
        .unpack(temp_dir.path())
        .expect("Failed to extract tarball");

    let current_exe = std::env::current_exe().expect("Failed to get current executable path");
    let backup_path = current_exe.parent().unwrap().join("soli.backup");

    // Map a permission-denied error into a friendly "re-run with sudo" hint —
    // soli is likely installed in a root-owned location (e.g. /usr/local/bin).
    let permission_hint = |e: &std::io::Error| {
        if e.kind() == std::io::ErrorKind::PermissionDenied {
            eprintln!();
            eprintln!(
                "  \x1b[31mError:\x1b[0m cannot write to {} (permission denied).",
                current_exe.display()
            );
            eprintln!(
                "  This soli is installed in a root-owned location. Re-run with: \x1b[1msudo soli update\x1b[0m"
            );
            eprintln!();
            process::exit(1);
        }
    };

    // Back up the current binary (rename if possible, else copy + remove).
    if std::fs::rename(&current_exe, &backup_path).is_err() {
        if let Err(e) = std::fs::copy(&current_exe, &backup_path) {
            permission_hint(&e);
            return Err(format!("Failed to backup current binary: {}", e).into());
        }
        if let Err(e) = std::fs::remove_file(&current_exe) {
            permission_hint(&e);
            return Err(format!("Failed to remove old binary: {}", e).into());
        }
    }
    // Move the freshly downloaded binary into place.
    if std::fs::rename(&binary_path, &current_exe).is_err() {
        if let Err(e) = std::fs::copy(&binary_path, &current_exe) {
            // The running binary was moved aside a moment ago: put it back,
            // or a failed update leaves no `soli` at all.
            if std::fs::rename(&backup_path, &current_exe).is_err()
                && std::fs::copy(&backup_path, &current_exe).is_err()
            {
                eprintln!(
                    "  \x1b[31mError:\x1b[0m the previous binary could not be put back; it is at {}",
                    backup_path.display()
                );
            }
            permission_hint(&e);
            return Err(format!("Failed to install new binary: {}", e).into());
        }
        std::fs::remove_file(&binary_path).ok();
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&current_exe, std::fs::Permissions::from_mode(0o755)).map_err(
            |e| {
                format!(
                    "Installed {} but could not make it executable ({e}); the previous binary is at {}",
                    current_exe.display(),
                    backup_path.display()
                )
            },
        )?;
    }

    std::fs::remove_file(&backup_path).ok();
    // `temp_dir` (and its contents — tarball + any extras) is removed when
    // the `TempDir` handle drops at the end of this scope.
    drop(temp_dir);

    println!();
    println!("  \x1b[32m\x1b[1m✓\x1b[0m Updated to v{}", latest_tag);
    println!();
    update_zeus(&current_exe, latest_tag);
    Ok(())
}

/// SEC-041: stream-hash a file with SHA-256, returning the lowercase hex
/// digest. Used to verify the downloaded release tarball against the
/// `.sha256` sibling asset before any extraction or `chmod 0755` step.
pub(crate) fn sha256_of_file(path: &Path) -> Result<String, String> {
    use sha2::{Digest, Sha256};
    let mut file = File::open(path).map_err(|e| format!("open {}: {}", path.display(), e))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("read {}: {}", path.display(), e))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|b| format!("{:02x}", b))
        .collect())
}

pub fn run_login(registry: Option<&str>, token: Option<&str>) {
    use solilang::module::credentials::{save_credentials, Credentials};
    use solilang::module::registry::DEFAULT_REGISTRY;

    let registry_url = registry.unwrap_or(DEFAULT_REGISTRY);

    let token_value = if let Some(t) = token {
        t.to_string()
    } else {
        eprint!("  Enter API token: ");
        let mut input = String::new();
        std::io::stdin().read_line(&mut input).unwrap_or_else(|e| {
            eprintln!("Error reading input: {}", e);
            process::exit(1);
        });
        let input = input.trim().to_string();
        if input.is_empty() {
            eprintln!("Error: Token cannot be empty");
            process::exit(1);
        }
        input
    };

    let creds = Credentials {
        url: registry_url.to_string(),
        token: token_value,
    };

    save_credentials(&creds).unwrap_or_else(|e| {
        eprintln!("Error: {}", e);
        process::exit(1);
    });

    println!();
    println!("  \x1b[32m\x1b[1m✓\x1b[0m Logged in to {}", registry_url);
    println!();
}

/// `soli db:schema:dump` / `soli db:schema:load`.
/// `--tenant KEY` on a `db:*` command: act on that tenant's database. The
/// connection the command targets must hold one database per tenant —
/// `--tenant` on any other connection would be silently ignored, so it is
/// refused instead.
fn select_cli_tenant(tenant: Option<&str>, connection: Option<&str>, quiet: bool) {
    let Some(key) = tenant else {
        return;
    };
    let tenant = match solilang::db::tenancy::Tenant::new(key) {
        Ok(tenant) => tenant,
        Err(e) => {
            eprintln!("  \x1b[31mError:\x1b[0m --tenant: {e}");
            process::exit(64);
        }
    };
    let reg = solilang::db::registry();
    // Without --connection, the connection with `{tenant}` in it: the
    // migrations name theirs, and create/drop/schema need one to act on.
    let target = reg
        .resolve(tenant_connection(connection, Some(key)).as_deref())
        .ok()
        .cloned();
    match target {
        Some(spec) if solilang::db::tenancy::is_template(&spec) && quiet => {}
        Some(spec) if solilang::db::tenancy::is_template(&spec) => {
            println!();
            println!("  \x1b[1mTenant:\x1b[0m {key} (connection {})", spec.name);
        }
        _ => {
            eprintln!(
                "  \x1b[31mError:\x1b[0m --tenant needs a connection with one database per \
                 tenant: put {{tenant}} in its url (or its SoliDB database) in \
                 config/database.toml."
            );
            process::exit(1);
        }
    }
    solilang::db::tenancy::set(Some(tenant));
}

/// The connection a create/drop/schema command acts on: `--connection`, or
/// with `--tenant` and none, the connection with one database per tenant.
fn tenant_connection(connection: Option<&str>, tenant: Option<&str>) -> Option<String> {
    if connection.is_some() || tenant.is_none() {
        return connection.map(str::to_string);
    }
    let reg = solilang::db::registry();
    if solilang::db::tenancy::is_template(reg.default_spec()) {
        return None;
    }
    let mut names: Vec<_> = reg
        .connections
        .values()
        .filter(|spec| solilang::db::tenancy::is_template(spec))
        .map(|spec| spec.name.clone())
        .collect();
    names.sort();
    names.into_iter().next()
}

pub fn run_db_schema(folder: &str, connection: Option<&str>, tenant: Option<&str>, load: bool) {
    use std::path::PathBuf;
    // `.env` first, like `db:create` and `db:migrate`. Without it a
    // `DATABASE_URL` that lives in `.env` was invisible, so `db:schema:dump`
    // and `db:schema:load` reported "needs a SQL connection" in the one setup
    // where every other db command works.
    solilang::serve::env_loader::load_env_files(std::path::Path::new(folder));
    solilang::db::init_from_app_path(std::path::Path::new(folder)).ok();
    select_cli_tenant(tenant, connection, false);
    let connection = tenant_connection(connection, tenant);
    let connection = connection.as_deref();
    let path = PathBuf::from(folder).join("db/schema.sql");
    let run = || {
        if !solilang::db::is_sql() {
            eprintln!(
                "  \x1b[31mError:\x1b[0m db:schema:{} needs a SQL connection.",
                if load { "load" } else { "dump" }
            );
            process::exit(1);
        }
        if load {
            let dump = match std::fs::read_to_string(&path) {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("  \x1b[31mError:\x1b[0m reading {}: {e}", path.display());
                    process::exit(1);
                }
            };
            match solilang::db::sql::load_schema(&dump) {
                Ok(()) => {
                    println!("  \x1b[32mLoaded\x1b[0m {}", path.display());
                }
                Err(e) => {
                    eprintln!("  \x1b[31mError:\x1b[0m {e}");
                    process::exit(1);
                }
            }
        } else {
            match solilang::db::sql::dump_schema() {
                Ok(dump) => {
                    if let Some(parent) = path.parent() {
                        let _ = std::fs::create_dir_all(parent);
                    }
                    if let Err(e) = std::fs::write(&path, dump) {
                        eprintln!("  \x1b[31mError:\x1b[0m writing {}: {e}", path.display());
                        process::exit(1);
                    }
                    println!("  \x1b[32mWrote\x1b[0m {}", path.display());
                }
                Err(e) => {
                    eprintln!("  \x1b[31mError:\x1b[0m {e}");
                    process::exit(1);
                }
            }
        }
    };
    match connection {
        Some(name) => solilang::db::with_connection(name, run),
        None => run(),
    }
}

/// `soli db:create` / `soli db:drop` — create or drop the target database.
///
/// SoliDB creates its database on first use, but a SQL server does not: pointing
/// `DATABASE_URL` at a database nobody has created yet fails at boot with a
/// driver error. This is the missing step.
pub fn run_db_create_or_drop(
    folder: &str,
    connection: Option<&str>,
    tenant: Option<&str>,
    drop: bool,
) {
    let app_path = Path::new(folder);
    if !app_path.exists() {
        eprintln!("Error: Folder '{}' does not exist", folder);
        process::exit(1);
    }
    solilang::serve::env_loader::load_env_files(app_path);
    if let Err(e) = solilang::db::init_from_app_path(app_path) {
        eprintln!("  \x1b[31mError:\x1b[0m {}", e.message());
        process::exit(1);
    }
    select_cli_tenant(tenant, connection, false);
    let connection = tenant_connection(connection, tenant);
    let connection = connection.as_deref();
    if let Some(name) = connection {
        let reg = solilang::db::registry();
        if !reg.connections.contains_key(name) {
            let known: Vec<_> = reg.connections.keys().cloned().collect();
            eprintln!(
                "  \x1b[31mError:\x1b[0m Unknown database connection {name:?}. Known: {}.",
                if known.is_empty() {
                    "(none — no database.toml?)".into()
                } else {
                    known.join(", ")
                }
            );
            process::exit(1);
        }
    }

    let run = || {
        if drop {
            // Dropping a database is not recoverable, so say which one.
            println!();
            println!(
                "  \x1b[1mDropping\x1b[0m {} ({})",
                solilang::db::active_connection_name(),
                solilang::db::adapter_label()
            );
        }
        if !solilang::db::is_sql() {
            eprintln!(
                "  \x1b[31mError:\x1b[0m db:{} needs a SQL connection. SoliDB creates its \
                 database on first use.",
                if drop { "drop" } else { "create" }
            );
            process::exit(1);
        }
        match solilang::db::sql::create_or_drop_database(drop) {
            Ok(summary) => {
                println!();
                println!("  \x1b[32m{summary}\x1b[0m");
                println!();
            }
            Err(e) => {
                eprintln!("  \x1b[31mError:\x1b[0m {e}");
                process::exit(1);
            }
        }
    };

    match connection {
        Some(name) => solilang::db::with_connection(name, run),
        None => run(),
    }
}

pub fn run_db_migrate(
    action: &DbMigrateAction,
    folder: &str,
    connection: Option<&str>,
    tenant: Option<&str>,
) {
    use solilang::migration::{DbConfig, MigrationRunner};

    let json = matches!(action, DbMigrateAction::Verify { json: true });
    let app_path = Path::new(folder);

    if !app_path.exists() {
        eprintln!("Error: Folder '{}' does not exist", folder);
        process::exit(1);
    }

    // Load .env + named connections so SQL secondaries resolve before migrate.
    solilang::serve::env_loader::load_env_files(app_path);
    if let Err(e) = solilang::db::init_from_app_path(app_path) {
        eprintln!("  \x1b[31mError:\x1b[0m {}", e.message());
        process::exit(1);
    }

    if let Some(name) = connection {
        let reg = solilang::db::registry();
        if !reg.connections.contains_key(name) {
            let known: Vec<_> = reg.connections.keys().cloned().collect();
            eprintln!(
                "  \x1b[31mError:\x1b[0m Unknown database connection {name:?}. \
                 Known: {}. See config/database.toml.",
                if known.is_empty() {
                    "(none — no database.toml?)".into()
                } else {
                    known.join(", ")
                }
            );
            process::exit(1);
        }
        if !json {
            println!();
            println!(
                "  \x1b[1mConnection:\x1b[0m {} ({})",
                name,
                reg.connections
                    .get(name)
                    .map(|s| s.adapter.as_str())
                    .unwrap_or("?")
            );
        }
    }
    select_cli_tenant(tenant, connection, json);

    let run = || {
        let config = DbConfig::from_env(app_path);
        match action {
            DbMigrateAction::Up => {
                println!();
                println!("  \x1b[1mRunning migrations...\x1b[0m");
                println!();

                let runner =
                    MigrationRunner::new(config, app_path).with_connection_filter(connection);
                match runner.migrate_up() {
                    Ok(result) => {
                        println!();
                        println!("  \x1b[32m{}\x1b[0m", result.message);
                        println!();
                    }
                    Err(e) => {
                        eprintln!("  \x1b[31mError:\x1b[0m {}", e);
                        process::exit(1);
                    }
                }
            }
            DbMigrateAction::Down { step, to } => {
                println!();
                println!("  \x1b[1mRolling back migration...\x1b[0m");
                println!();

                let runner =
                    MigrationRunner::new(config, app_path).with_connection_filter(connection);
                let outcome = match to {
                    Some(version) => runner.migrate_down_to(version),
                    None => runner.migrate_down_steps(Some(*step)),
                };
                match outcome {
                    Ok(result) => {
                        println!();
                        println!("  \x1b[32m{}\x1b[0m", result.message);
                        println!();
                    }
                    Err(e) => {
                        eprintln!("  \x1b[31mError:\x1b[0m {}", e);
                        process::exit(1);
                    }
                }
            }
            DbMigrateAction::Redo | DbMigrateAction::Reset => {
                let all = matches!(action, DbMigrateAction::Reset);
                println!();
                println!(
                    "  \x1b[1m{}\x1b[0m",
                    if all {
                        "Resetting database..."
                    } else {
                        "Redoing last migration..."
                    }
                );
                println!();

                let runner =
                    MigrationRunner::new(config, app_path).with_connection_filter(connection);
                let outcome = if all {
                    runner
                        .migrate_down_steps(None)
                        .and_then(|_| runner.migrate_up())
                } else {
                    runner.migrate_redo()
                };
                match outcome {
                    Ok(result) => {
                        println!();
                        println!("  \x1b[32m{}\x1b[0m", result.message);
                        println!();
                    }
                    Err(e) => {
                        eprintln!("  \x1b[31mError:\x1b[0m {}", e);
                        process::exit(1);
                    }
                }
            }
            DbMigrateAction::Verify { .. } => {
                let runner =
                    MigrationRunner::new(config, app_path).with_connection_filter(connection);
                let checks = match runner.verify() {
                    Ok(checks) => checks,
                    Err(error) => {
                        if json {
                            println!(
                                "{}",
                                serde_json::json!({"schema":1,"status":"error","exit":2,"reason":"inventory_failed"})
                            );
                        }
                        eprintln!("{error}");
                        process::exit(2);
                    }
                };
                let failures = checks.iter().filter(|row| !row.passes()).count();
                let exit = if failures == 0 { 0 } else { 1 };
                if json {
                    println!(
                        "{}",
                        serde_json::json!({"schema":1,"status":if exit==0 {"ok"}else{"failed"},"exit":exit,"failures":failures,"entries":checks})
                    );
                } else {
                    for row in &checks {
                        println!(
                            "  [{}] {}_{}.sl  {:?}",
                            row.connection, row.version, row.name, row.integrity
                        );
                    }
                    println!("{} migration(s) checked, {failures} issue(s)", checks.len());
                }
                if exit != 0 {
                    process::exit(exit);
                }
            }
            DbMigrateAction::Status => {
                let runner =
                    MigrationRunner::new(config, app_path).with_connection_filter(connection);
                match runner.status() {
                    Ok(status) => {
                        solilang::migration::print_status(&status);
                    }
                    Err(e) => {
                        eprintln!("  \x1b[31mError:\x1b[0m {}", e);
                        process::exit(1);
                    }
                }
            }
            DbMigrateAction::Generate { name } => {
                match solilang::migration::generate_migration(app_path, name) {
                    Ok(path) => {
                        println!();
                        println!("  \x1b[32mCreated migration:\x1b[0m {}", path.display());
                        println!();
                    }
                    Err(e) => {
                        eprintln!("  \x1b[31mError:\x1b[0m {}", e);
                        process::exit(1);
                    }
                }
            }
        }
    };

    // Each migration picks its own connection (its own `connection "name"`, or
    // the --connection flag as the fallback), so the runner does the routing
    // rather than the whole command running inside one connection.
    run();
}

/// `soli db:indexes [folder]` — load the app's models (so the class-body
/// index DSL registers), then create any missing declared indexes. The
/// production counterpart of the dev-boot auto-sync; safe to run repeatedly.
pub fn run_db_indexes(folder: &str) {
    let app_path = Path::new(folder);

    if !app_path.exists() {
        eprintln!("Error: Folder '{}' does not exist", folder);
        process::exit(1);
    }

    // Same bootstrap as db:seed: env + DB config, then the model files so
    // every `index`/`vector_index`/`fulltext_index`/`geo_index` declaration
    // lands in the model registry.
    solilang::serve::app_loader::boot_app_env(app_path);

    let models_dir = app_path.join("app").join("models");
    if models_dir.is_dir() {
        // The server's order, subfolders included: a model that includes a
        // concern of app/models/concerns/ loads here too.
        for path in solilang::serve::sl_load_order(&models_dir) {
            let Ok(source) = fs::read_to_string(&path) else {
                continue;
            };
            if let Err(e) = solilang::run_with_options(&source, false) {
                eprintln!(
                    "  \x1b[33mWarning:\x1b[0m {} failed to load: {}",
                    path.display(),
                    e
                );
            }
        }
    } else {
        eprintln!(
            "  \x1b[33mWarning:\x1b[0m no app/models directory under '{}'",
            folder
        );
    }

    println!();
    println!("  \x1b[1mSyncing declared indexes...\x1b[0m");
    println!();
    let report = solilang::interpreter::builtins::model::index_sync::sync_declared_indexes();
    if report.is_empty() {
        println!("  Nothing to do — no index declarations found (or all exist).");
    } else {
        for line in &report {
            println!("  {}", line);
        }
    }
    println!();
}

/// `soli routes [folder]` — print the app's expanded route table without
/// starting the server. Routes load in the exact server-boot order
/// (middleware → engine mounts → routes DSL → config/routes.sl → engine
/// routes), so the listing and its row order match what production registers.
pub fn run_routes(folder: &str, grep: Option<&str>, json: bool) {
    use solilang::serve::route_listing;

    let listing = match route_listing::collect_routes(Path::new(folder)) {
        Ok(listing) => listing,
        Err(e) => {
            eprintln!("\x1b[31mError:\x1b[0m {}", e);
            process::exit(1);
        }
    };

    if json {
        println!("{}", route_listing::format_json(&listing, grep));
    } else {
        print!("{}", route_listing::format_table(&listing, grep));
    }
}

/// `soli zeus build [folder]` — compile the app's `@zeus{ … }` blocks.
#[cfg(unix)]
pub fn run_zeus_build(folder: &str) {
    match solilang::interpreter::builtins::zeus_block::build(Path::new(folder)) {
        Ok(built) if built.is_empty() => {
            println!("no @zeus block in this application")
        }
        Ok(built) => {
            for block in &built {
                println!("{block}");
            }
            println!("{} compiled into native/zeus", built.len());
        }
        Err(wrong) => {
            for message in &wrong {
                eprintln!("\x1b[31mError:\x1b[0m {message}\n");
            }
            process::exit(1);
        }
    }
}

/// `soli zeus install`: the compiler, now and not with the first block.
#[cfg(unix)]
pub fn run_zeus_install() {
    use solilang::zeus_compiler;
    match zeus_compiler::install() {
        Ok(zeus) if zeus.ends_with("zeus") => {
            println!("Soli uses the `zeus` of the PATH: {}", zeus.display());
        }
        Ok(zeus) => println!("Zeus {} is at {}", zeus_compiler::VERSION, zeus.display()),
        Err(why) => {
            eprintln!("\x1b[31mError:\x1b[0m {why}");
            process::exit(1);
        }
    }
    if !zeus_compiler::has_clang() {
        println!("{}", zeus_compiler::NEEDS_CLANG);
    }
}

#[cfg(not(unix))]
pub fn run_zeus_install() {
    eprintln!("soli zeus install works on Linux and macOS only");
    process::exit(1);
}

/// With `soli update`: the Zeus that the new `soli` wants, which it knows
/// itself.
#[cfg(unix)]
fn update_zeus(soli: &Path, version: &str) {
    let knows_it = solilang::module::compare_versions(version, "3.13.0").is_ge();
    // Each user has theirs, and `sudo` can keep the HOME of who called it.
    let is_root = unsafe { libc::geteuid() } == 0;
    if !knows_it || is_root || solilang::zeus_compiler::is_refused() {
        return;
    }
    let done = process::Command::new(soli)
        .args(["zeus", "install"])
        .env("SOLI_NO_PIN", "1")
        .status();
    if !done.is_ok_and(|status| status.success()) {
        println!("  Zeus was not installed. Soli tries again when an application needs it.");
    }
}

#[cfg(not(unix))]
fn update_zeus(_soli: &Path, _version: &str) {}

#[cfg(not(unix))]
pub fn run_zeus_build(_folder: &str) {
    eprintln!("soli zeus build works on Linux and macOS only");
    process::exit(1);
}

/// `soli graph build [folder]` — extract the project's code graph and store it
/// in SolidB (nodes = files/classes/methods/routes/views, edges = imports/
/// inherits/calls/renders/routes_to/relates), embedding node text so agents can
/// retrieve code by semantic search and traverse relationships (graph RAG).
/// `--dry-run` prints the graph as JSON and touches neither SolidB nor the
/// embedding API.
#[allow(clippy::too_many_arguments)]
pub fn run_graph(
    folder: &str,
    no_embed: bool,
    database: Option<&str>,
    dry_run: bool,
    fresh: bool,
    ext: Option<&str>,
    exclude: Option<&str>,
    config_path: Option<&str>,
) {
    use solilang::graph;

    let app_path = Path::new(folder);

    // Choose the extractor: the generic multi-language path when the user asked
    // for extensions (via --ext or a .soligraph.toml), otherwise the Soli-app
    // extractor.
    let config = graph::GraphConfig::load(app_path, ext, exclude, config_path);
    let generic = config.has_extensions();

    // Pass 1 (parse) — the CPU-bound phase that scales with project size.
    let mut build_bar = progress::ProgressBar::new("Building graph");
    let build_result = if generic {
        graph::build_generic_graph(app_path, &config, &mut |done, total| {
            build_bar.set(done, total)
        })
    } else {
        graph::build_graph_with_progress(app_path, &mut |done, total| build_bar.set(done, total))
    };
    build_bar.finish();
    let mut project_graph = match build_result {
        Ok(g) => g,
        Err(e) => {
            eprintln!("\x1b[31mError:\x1b[0m {}", e);
            process::exit(1);
        }
    };

    if dry_run {
        println!("{}", project_graph.to_pretty_json());
        return;
    }

    // Load `.env` (+ `.env.{APP_ENV}`) and cache the DB config so the graph can
    // reach SoliDB — same preamble as `db:seed`. JWT is acquired lazily on the
    // first authenticated call.
    solilang::serve::app_loader::boot_app_env(app_path);

    // Reach (or create) the database now: a wrong host or a missing database
    // found after the embedding phase would throw that work away.
    if let Err(e) = graph::ensure_database(database) {
        eprintln!("\x1b[31mError:\x1b[0m {}", e);
        process::exit(1);
    }

    let embed = !no_embed;
    let opts = graph::SyncOptions {
        database: database.map(str::to_string),
        embed,
    };

    // Default is an incremental, non-destructive sync: skip when nothing
    // changed, reuse embeddings for unchanged nodes, and upsert/prune instead
    // of dropping. `--fresh` forces a full clean rebuild.
    if !fresh && graph::is_up_to_date(&project_graph.file_hashes, database) {
        println!();
        println!(
            "  \x1b[32m✓\x1b[0m code graph already up to date \x1b[2m({} files unchanged)\x1b[0m",
            project_graph.file_hashes.len()
        );
        println!();
        return;
    }

    let mut reused = 0usize;
    let mut reembedded = 0usize;

    // Embedding — the slow, network-bound phase (sequential API round-trips).
    if fresh {
        if embed {
            let mut embed_bar = progress::ProgressBar::new(&format!(
                "Embedding {} nodes",
                project_graph.nodes.len()
            ));
            let result = graph::embed_graph(&mut project_graph, &mut |done, total| {
                embed_bar.set(done, total)
            });
            embed_bar.finish();
            if let Err(e) = result {
                eprintln!("  \x1b[31mError:\x1b[0m {}", e);
                process::exit(1);
            }
        }
    } else {
        // Reuse cached vectors for unchanged nodes; embed only the deltas.
        let mut embed_bar = progress::ProgressBar::new("Embedding changed nodes");
        let result = graph::embed_incremental(&mut project_graph, &opts, &mut |done, total| {
            embed_bar.set(done, total)
        });
        embed_bar.finish();
        match result {
            Ok((r, e)) => {
                reused = r;
                reembedded = e;
            }
            Err(e) => {
                eprintln!("  \x1b[31mError:\x1b[0m {}", e);
                process::exit(1);
            }
        }
    }

    // Write to SolidB: clean rebuild for --fresh, non-destructive sync otherwise.
    let mut write_bar = progress::ProgressBar::new(if fresh {
        "Writing to SolidB"
    } else {
        "Syncing to SolidB"
    });
    let write_result = if fresh {
        graph::write_graph(&project_graph, &opts, &mut |done, total| {
            write_bar.set(done, total)
        })
    } else {
        graph::sync_graph(&project_graph, &opts, &mut |done, total| {
            write_bar.set(done, total)
        })
    };
    write_bar.finish();
    let report = match write_result {
        Ok(r) => r,
        Err(e) => {
            eprintln!("  \x1b[31mError:\x1b[0m {}", e);
            process::exit(1);
        }
    };

    let embed_note = if report.embedded {
        if fresh {
            format!(", embedded (dim {})", report.dimension)
        } else {
            format!(", embeddings: {} reused / {} refreshed", reused, reembedded)
        }
    } else {
        ", no embeddings".to_string()
    };
    let verb = if fresh { "rebuilt" } else { "synced" };
    println!();
    println!(
        "  \x1b[32m→\x1b[0m {} {} nodes, {} edges{} → SolidB \x1b[1m{}\x1b[0m",
        verb, report.nodes, report.edges, embed_note, report.database
    );
    if project_graph.unresolved_calls > 0 {
        println!(
            "  \x1b[2m({} ambiguous function call(s) left unlinked)\x1b[0m",
            project_graph.unresolved_calls
        );
    }
    println!();
}

/// `soli graph query "<question>" [folder]` — retrieve the code most relevant
/// to a task from the graph in SolidB (semantic seed + graph expansion), for
/// agents. `--json` emits a structured result; otherwise a scannable summary.
#[allow(clippy::too_many_arguments)]
pub fn run_graph_query(
    question: &str,
    folder: &str,
    database: Option<&str>,
    limit: usize,
    hops: usize,
    path: Option<&str>,
    kind: Option<&str>,
    json: bool,
) {
    use solilang::graph;

    let app_path = Path::new(folder);
    solilang::serve::app_loader::boot_app_env(app_path);

    let kinds = kind.map(graph::parse_kinds).unwrap_or_default();
    let opts = graph::QueryOptions {
        database: database.map(str::to_string),
        limit,
        hops,
        path: path.map(str::to_string),
        kinds,
    };
    let result = match graph::run_query(question, &opts) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("\x1b[31mError:\x1b[0m {}", e);
            process::exit(1);
        }
    };

    if json {
        println!("{}", result.to_pretty_json());
        return;
    }

    let noun = if result.results.len() == 1 {
        "result"
    } else {
        "results"
    };
    let mut scope_parts = Vec::new();
    if let Some(p) = path {
        if !p.is_empty() {
            scope_parts.push(format!("path {}", p));
        }
    }
    if let Some(k) = kind {
        if !k.is_empty() {
            scope_parts.push(format!("kind {}", k));
        }
    }
    let scope = if scope_parts.is_empty() {
        String::new()
    } else {
        format!(", {}", scope_parts.join(", "))
    };
    println!();
    println!(
        "  \x1b[1mQuery\x1b[0m \"{}\"  \x1b[2m({}, {} {}{})\x1b[0m",
        result.query,
        result.mode,
        result.results.len(),
        noun,
        scope
    );
    if result.results.is_empty() {
        println!();
        println!("  No matching code found. Has the graph been built? (soli graph build)");
        println!();
        return;
    }
    for (idx, hit) in result.results.iter().enumerate() {
        println!();
        let loc = if hit.file.is_empty() {
            String::new()
        } else {
            format!("  \x1b[2m{}:{}\x1b[0m", hit.file, hit.line)
        };
        println!(
            "  \x1b[1m{}.\x1b[0m \x1b[36m{}\x1b[0m  {}{}  \x1b[2m[{:.2}]\x1b[0m",
            idx + 1,
            hit.kind,
            hit.qualified_name,
            loc,
            hit.score
        );
        if !hit.signature.is_empty() {
            println!("     \x1b[2m{}\x1b[0m", hit.signature);
        }
        if !hit.snippet.is_empty() {
            // One line of context for humans; full snippet is in --json. The
            // composed snippet begins with the synthetic `<kind> <qualified>`
            // header and signature already printed above, so skip those and
            // surface the doc/body instead of duplicated metadata.
            let header = format!("{} {}", hit.kind, hit.qualified_name);
            let context: String = hit
                .snippet
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty() && *line != header && *line != hit.signature)
                .take(2)
                .collect::<Vec<_>>()
                .join(" · ");
            if !context.is_empty() {
                let context = if context.chars().count() > 120 {
                    let mut end = 117;
                    while end > 0 && !context.is_char_boundary(end) {
                        end -= 1;
                    }
                    format!("{}…", &context[..end])
                } else {
                    context
                };
                println!("     \x1b[2m{}\x1b[0m", context);
            }
        }
        if hit.via == "note" {
            println!("     \x1b[2m(from a note)\x1b[0m");
        }
        // Show a bounded set of relationships; the rest stay in --json.
        let shown = hit.neighbors.iter().take(12);
        for nb in shown {
            let arrow = if nb.direction == "out" { "→" } else { "←" };
            let edge = if nb.relation.is_empty() {
                nb.edge_kind.clone()
            } else {
                format!("{} {}", nb.edge_kind, nb.relation)
            };
            println!(
                "       {} \x1b[33m{:<18}\x1b[0m {}:{}",
                arrow, edge, nb.kind, nb.name
            );
        }
        if hit.neighbors.len() > 12 {
            println!(
                "       \x1b[2m(+{} more relationships)\x1b[0m",
                hit.neighbors.len() - 12
            );
        }
    }
    if !result.insights.is_empty() {
        println!();
        println!("  \x1b[1mNotes\x1b[0m");
        for note in &result.insights {
            print_note(note);
        }
    }
    if !result.related_queries.is_empty() {
        println!();
        println!("  \x1b[1mAsked before\x1b[0m");
        for past in &result.related_queries {
            println!(
                "    \"{}\"  \x1b[2m→ {}\x1b[0m",
                past.question,
                past.results
                    .iter()
                    .take(4)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }
    }
    println!();
}

fn print_note(note: &solilang::graph::InsightHit) {
    let stale = if note.stale {
        "  \x1b[33m(stale: the code changed since)\x1b[0m"
    } else {
        ""
    };
    println!("    \x1b[36m{}\x1b[0m  {}{}", note.key, note.text, stale);
    if !note.question.is_empty() {
        println!("      \x1b[2masked: {}\x1b[0m", note.question);
    }
    println!("      \x1b[2mon: {}\x1b[0m", note.anchors.join(", "));
}

/// `soli graph note "<finding>" --on NAME…` — keep a finding with the graph.
pub fn run_graph_note(
    text: &str,
    anchors: &[String],
    question: Option<&str>,
    folder: &str,
    database: Option<&str>,
    json: bool,
) {
    solilang::serve::app_loader::boot_app_env(Path::new(folder));
    match solilang::graph::add_note(text, anchors, question, database) {
        Ok(note) if json => println!(
            "{}",
            serde_json::to_string_pretty(&note).unwrap_or_else(|_| "{}".to_string())
        ),
        Ok(note) => {
            println!(
                "  \x1b[32m✓\x1b[0m noted \x1b[36m{}\x1b[0m on {}",
                note.key,
                note.anchors.join(", ")
            );
        }
        Err(e) => {
            eprintln!("\x1b[31mError:\x1b[0m {}", e);
            process::exit(1);
        }
    }
}

/// `soli graph notes` — every note, stale ones marked.
pub fn run_graph_notes(folder: &str, database: Option<&str>, json: bool) {
    solilang::serve::app_loader::boot_app_env(Path::new(folder));
    let notes = match solilang::graph::list_notes(database) {
        Ok(notes) => notes,
        Err(e) => {
            eprintln!("\x1b[31mError:\x1b[0m {}", e);
            process::exit(1);
        }
    };
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&notes).unwrap_or_else(|_| "[]".to_string())
        );
        return;
    }
    if notes.is_empty() {
        println!("  No notes yet. Add one with soli graph note \"<finding>\" --on NAME");
        return;
    }
    let stale = notes.iter().filter(|n| n.stale).count();
    println!();
    println!("  \x1b[1m{} note(s)\x1b[0m, {} stale", notes.len(), stale);
    for note in &notes {
        print_note(note);
    }
    println!();
}

/// `soli graph forget <key>` — delete a note.
pub fn run_graph_forget(key: &str, folder: &str, database: Option<&str>) {
    solilang::serve::app_loader::boot_app_env(Path::new(folder));
    if let Err(e) = solilang::graph::forget_note(key, database) {
        eprintln!("\x1b[31mError:\x1b[0m {}", e);
        process::exit(1);
    }
    println!("  \x1b[32m✓\x1b[0m forgot {}", key);
}

/// `soli db:import [collection…]` — SoliDB → SQL document tables (Phase 3).
pub fn run_db_import(collections: &[String]) {
    // Load .env from cwd so SOLIDB_* / DATABASE_URL / SOLI_DB_ADAPTER apply.
    let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
    solilang::serve::env_loader::load_env_files(&cwd);
    match solilang::db::import::import_collections(collections) {
        Ok(results) => {
            if results.is_empty() {
                println!("  No collections to import.");
                return;
            }
            println!();
            for r in &results {
                if r.errors.is_empty() {
                    println!(
                        "  \x1b[32mimported\x1b[0m {} — {} document(s)",
                        r.collection, r.imported
                    );
                } else {
                    println!(
                        "  \x1b[33mimported\x1b[0m {} — {} ok, {} error(s)",
                        r.collection,
                        r.imported,
                        r.errors.len()
                    );
                    for e in r.errors.iter().take(5) {
                        println!("    \x1b[31m-\x1b[0m {e}");
                    }
                }
            }
            println!();
        }
        Err(e) => {
            eprintln!("  \x1b[31mError:\x1b[0m {e}");
            process::exit(1);
        }
    }
}

/// What a script run "with the app loaded" gets, for `db:seed` and
/// `soli runner`: `.env` (+ `.env.{APP_ENV}`) and the cached database config,
/// so the Model layer reaches its database (JWT auth is acquired lazily by the
/// CRUD layer on the first authenticated call, as in the test runner), and
/// the application's classes as a preamble, so a script calls
/// `User.create({...})` without imports, matching migrations and the test
/// runner (recursive, top-down).
fn load_app_context(app_path: &Path) -> Vec<(std::path::PathBuf, String)> {
    solilang::serve::app_loader::boot_app_env(app_path);
    solilang::migration::collect_model_preamble_files(app_path)
}

/// `soli runner <file.sl | -e code> [folder]`: run code with the app loaded,
/// from the app's folder. A script path is resolved from where the command
/// was typed, then the working directory becomes the app's, as for `serve`.
pub fn run_runner(script: &RunnerScript, folder: &str) {
    let app_path = Path::new(folder);
    if !app_path.join("app").is_dir() {
        eprintln!(
            "Error: '{}' is not a Soli app (no app/ folder); pass the app's folder: soli runner <file.sl> <folder>",
            folder
        );
        process::exit(64);
    }
    let (source, script_path) = match script {
        RunnerScript::Code(code) => (code.clone(), None),
        RunnerScript::File(file) => {
            let path = Path::new(file);
            let path = if path.is_file() {
                path.to_path_buf()
            } else {
                app_path.join(file)
            };
            match fs::read_to_string(&path) {
                Ok(source) => (source, Some(path.canonicalize().unwrap_or(path))),
                Err(e) => {
                    eprintln!("Error: cannot read {}: {}", file, e);
                    process::exit(66);
                }
            }
        }
    };
    let app_path = app_path
        .canonicalize()
        .unwrap_or_else(|_| app_path.to_path_buf());
    if let Err(e) = std::env::set_current_dir(&app_path) {
        eprintln!("Error: cannot enter {}: {}", app_path.display(), e);
        process::exit(66);
    }
    let preamble = load_app_context(&app_path);
    let result = solilang::run_app_script_on_vm(&source, script_path.as_deref(), &preamble);
    if let Err(e) = result {
        eprintln!("Error: {}", e);
        process::exit(70);
    }
}

pub fn run_db_seed(action: &DbSeedAction, folder: &str) {
    let app_path = Path::new(folder);

    if !app_path.exists() {
        eprintln!("Error: Folder '{}' does not exist", folder);
        process::exit(1);
    }

    match action {
        DbSeedAction::Generate { name } => {
            match solilang::scaffold::seed_generator::generate_seed(app_path, name) {
                Ok(path) => {
                    println!();
                    println!("  \x1b[32mCreated seed:\x1b[0m {}", path.display());
                    println!();
                }
                Err(e) => {
                    eprintln!("  \x1b[31mError:\x1b[0m {}", e);
                    process::exit(1);
                }
            }
        }
        DbSeedAction::Run { file } => {
            // Collect the seed files to run. When a specific file is given,
            // run only that one (resolved relative to the project folder).
            // Otherwise discover them in order: the single-file `db/seeds.sl`
            // first, then every `db/seeds/*.sl` sorted by name (timestamp
            // prefixes give a deterministic order). Each file runs every
            // invocation — seeds are not tracked, so authors make them
            // idempotent themselves (e.g. find_or_create).
            let mut seed_files: Vec<std::path::PathBuf> = Vec::new();
            if let Some(file) = file {
                let path = app_path.join(file);
                if !path.is_file() {
                    eprintln!();
                    eprintln!(
                        "  \x1b[31mError:\x1b[0m seed file not found: {}",
                        path.display()
                    );
                    process::exit(1);
                }
                seed_files.push(path);
            } else {
                let single = app_path.join("db/seeds.sl");
                if single.is_file() {
                    seed_files.push(single);
                }
                let seeds_dir = app_path.join("db/seeds");
                if seeds_dir.is_dir() {
                    if let Ok(entries) = fs::read_dir(&seeds_dir) {
                        let mut dir_files: Vec<std::path::PathBuf> = entries
                            .flatten()
                            .map(|e| e.path())
                            .filter(|p| p.extension().is_some_and(|ext| ext == "sl"))
                            .collect();
                        dir_files.sort();
                        seed_files.extend(dir_files);
                    }
                }
            }

            if seed_files.is_empty() {
                println!();
                println!(
                    "  No seed files found. Create \x1b[1mdb/seeds.sl\x1b[0m or run \x1b[1msoli db:seed generate <name>\x1b[0m."
                );
                println!();
                return;
            }

            let model_preamble_files = load_app_context(app_path);

            println!();
            println!("  \x1b[1mSeeding database...\x1b[0m");
            println!();

            for path in &seed_files {
                let display = path
                    .strip_prefix(app_path)
                    .unwrap_or(path.as_path())
                    .display();
                let source = match fs::read_to_string(path) {
                    Ok(s) => s,
                    Err(e) => {
                        eprintln!("  \x1b[31mError:\x1b[0m failed to read {}: {}", display, e);
                        process::exit(1);
                    }
                };

                println!("  \x1b[2mSeeding\x1b[0m {}", display);

                let result =
                    solilang::run_app_script_on_vm(&source, Some(path), &model_preamble_files);
                if let Err(e) = result {
                    eprintln!();
                    eprintln!("  \x1b[31mError seeding {}:\x1b[0m {}", display, e);
                    process::exit(1);
                }
            }

            println!();
            println!("  \x1b[32mSeeding complete.\x1b[0m");
            println!();
        }
    }
}

/// `soli cloud <deploy|rollback|releases>`.
///
/// The chain the SaaS rests on: build → immutable release → alias. Everything
/// it decides is in `cloud::plan`, and `--dry-run` prints that same plan rather
/// than a description of it.
pub fn run_cloud(
    action: &CloudAction,
    folder: &str,
    app: Option<&str>,
    server: Option<&str>,
    domains: &[String],
    dry_run: bool,
) {
    use crate::cloud::{plan, proxy, release, run};
    use solilang::module::builder::{BuildSource, Builder};
    use solilang::module::deploy_config::load_deploy_config;

    let app_path = Path::new(folder);
    if !app_path.exists() {
        eprintln!("Error: folder '{}' does not exist", folder);
        process::exit(1);
    }

    // The target comes from `deploy.toml`, which every deployable app in this
    // workspace already has. A second config file describing the same servers
    // is a second thing to keep in sync.
    let config = match load_deploy_config(app_path) {
        Ok(config) => config,
        Err(e) => {
            eprintln!("Error: {e}");
            eprintln!("`soli cloud` reads the servers from deploy.toml.");
            process::exit(1);
        }
    };
    let target_server = match (server, config.servers.len()) {
        (Some(name), _) => config.servers.iter().find(|s| s.name == name),
        (None, 1) => config.servers.first(),
        (None, 0) => None,
        (None, _) => {
            eprintln!("Error: deploy.toml has several servers — pass --server <name>");
            process::exit(1);
        }
    };
    let Some(target_server) = target_server else {
        eprintln!("Error: no matching server in deploy.toml");
        process::exit(1);
    };

    let app_name = app
        .map(str::to_string)
        .or_else(|| {
            app_path
                .canonicalize()
                .ok()?
                .file_name()?
                .to_str()
                .map(str::to_string)
        })
        .unwrap_or_default();
    if app_name.is_empty() {
        eprintln!("Error: could not determine the app name — pass --app <name>");
        process::exit(1);
    }

    let layout = release::Layout::new(target_server.folder.clone(), app_name.clone());
    let api_key = std::env::var("SOLI_PROXY_API_KEY").unwrap_or_default();
    if api_key.is_empty() && !dry_run {
        eprintln!("Error: SOLI_PROXY_API_KEY is not set — the proxy admin API needs it");
        process::exit(1);
    }
    let target = run::Target {
        ssh: format!("{}@{}", target_server.username, target_server.ip),
        admin: proxy::Admin::new(target_server.proxy_url.clone(), api_key),
    };

    // Read-only, and done even for a dry run: a plan computed from an invented
    // view of the host is not a dry run, it is a guess. Rollback in particular
    // is *entirely* a question about what is already there.
    //
    // A dry run that cannot reach the host still prints something useful, but
    // says plainly that it is working blind — the alternative is a confident
    // plan built on nothing.
    let (existing, live) = match (target.releases(&layout), target.live(&layout)) {
        (Ok(releases), Ok(live)) => (releases, live),
        (Err(e), _) | (_, Err(e)) => {
            if dry_run {
                eprintln!("warning: could not read {} ({e})", target.ssh);
                eprintln!("warning: the plan below assumes the host has no releases yet");
                (Vec::new(), None)
            } else {
                eprintln!("Error: could not read the releases on {}: {e}", target.ssh);
                process::exit(1);
            }
        }
    };

    let health_url = domains
        .first()
        .map(|d| format!("https://{d}/up"))
        .unwrap_or_default();

    let steps = match action {
        CloudAction::Releases => {
            if existing.is_empty() {
                println!("no releases in {}", layout.releases_dir());
            }
            for id in &existing {
                let marker = if Some(id) == live.as_ref() { "*" } else { " " };
                println!("{marker} {id}");
            }
            println!();
            println!("* = live ({})", layout.live_link());
            return;
        }
        CloudAction::Rollback { to } => {
            let chosen = match to {
                Some(name) => release::ReleaseId::parse(name),
                None => release::previous(existing.clone(), live.as_ref()),
            };
            let Some(chosen) = chosen else {
                eprintln!("Error: nothing to roll back to.");
                eprintln!("`soli cloud releases` lists what is on the host.");
                process::exit(1);
            };
            if Some(&chosen) == live.as_ref() {
                eprintln!("Error: {chosen} is already live — this would be a no-op.");
                process::exit(1);
            }
            println!("rolling back {app_name} to {chosen}");
            plan::rollback_plan(&layout, &chosen, &health_url, 90)
        }
        CloudAction::Deploy => {
            let commit = git_head(app_path).unwrap_or_default();
            let now = web_time::SystemTime::now()
                .duration_since(web_time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let id = release::ReleaseId::new(now, &commit);

            let artifact = if dry_run {
                println!("(dry run: skipping the build)");
                format!("{}/.soli", folder)
            } else {
                let builder = Builder::new(app_path);
                match builder.build(&BuildSource::Local(app_path.to_path_buf())) {
                    Ok(outcome) => {
                        println!(
                            "built {} ({})",
                            outcome.artifact.display(),
                            outcome.cache_key
                        );
                        outcome.artifact.display().to_string()
                    }
                    Err(e) => {
                        eprintln!("Error: build failed: {e}");
                        process::exit(1);
                    }
                }
            };

            plan::plan(&plan::Deployment {
                layout: layout.clone(),
                release: id,
                artifact,
                domains: domains.to_vec(),
                health_url,
                health_timeout_secs: 90,
                existing,
                keep: release::KEEP_RELEASES,
            })
        }
    };

    if dry_run {
        println!("plan for {app_name} on {}:", target.ssh);
        for step in &steps {
            println!("  {}", step.describe());
        }
        println!();
        println!("nothing was changed: --dry-run");
        return;
    }

    // From the first user-visible step, a failure is reported with what is
    // live rather than silently retried — and never rolled back automatically,
    // which would be a second uncontrolled change on top of the first.
    let mut passed_point_of_no_return = false;
    for step in &steps {
        passed_point_of_no_return |= step.is_user_visible();
        print!("  {} … ", step.describe());
        use std::io::Write;
        let _ = std::io::stdout().flush();

        match run::execute(step, &target) {
            run::Outcome::Done(note) if note.is_empty() => println!("ok"),
            run::Outcome::Done(note) => println!("{note}"),
            run::Outcome::Failed(why) => {
                println!("FAILED");
                eprintln!();
                eprintln!("Error: {why}");
                if passed_point_of_no_return {
                    eprintln!();
                    eprintln!("This deployment is partly applied. Nothing was rolled back —");
                    eprintln!("an automatic rollback here is a second uncontrolled change.");
                    match live {
                        Some(previous) => eprintln!(
                            "To go back:  soli cloud rollback --app {app_name} --to {previous}"
                        ),
                        None => eprintln!("`soli cloud releases` lists what is on the host."),
                    }
                }
                process::exit(1);
            }
        }
    }

    println!();
    for domain in domains {
        println!("  https://{domain}");
    }
}

/// The current commit, for the release id. Absent is fine — a dirty tree or a
/// non-git directory still deploys.
fn git_head(dir: &Path) -> Option<String> {
    let out = std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(dir)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

#[cfg(test)]
mod tests {
    use solilang::module::compare_versions;
    use std::cmp::Ordering;

    /// `soli update` reads the latest release from where
    /// `github.com/<repo>/releases/latest` redirects, not from the API.
    #[test]
    fn the_latest_release_is_read_from_the_redirect() {
        let read = super::version_from_release_location;
        assert_eq!(
            read("https://github.com/solisoft/soli_lang/releases/tag/v3.2.0").as_deref(),
            Some("3.2.0")
        );
        assert_eq!(
            read("/solisoft/soli_lang/releases/tag/v3.2.1-rc.1/").as_deref(),
            Some("3.2.1-rc.1")
        );
        assert_eq!(read("https://github.com/solisoft/soli_lang/releases"), None);
        assert_eq!(read("https://github.com/login?return_to=x"), None);
    }

    /// `soli update 3.2.0` names a release of soli; `soli update leftpad` a
    /// package.
    #[test]
    fn a_version_is_told_from_a_package_name() {
        for version in ["3.2.0", "v3.2.0", "3.2", "3.2.1-rc.1"] {
            assert!(super::looks_like_version(version), "{version}");
        }
        for name in ["leftpad", "v3", "3", "3.x", "my.pkg", ""] {
            assert!(!super::looks_like_version(name), "{name}");
        }
    }

    #[test]
    fn an_exhausted_quota_says_when_and_what_to_do() {
        let message = super::rate_limit_message(Some(0), false);
        assert!(message.contains("try again after "), "{message}");
        assert!(message.contains("GITHUB_TOKEN"), "{message}");
        assert!(message.contains("soli update X.Y.Z"), "{message}");
        let with_token = super::rate_limit_message(None, true);
        assert!(with_token.contains("try again later"), "{with_token}");
        assert!(!with_token.contains("GITHUB_TOKEN"), "{with_token}");
    }

    /// The macOS `null` regression: `std::env::temp_dir()` is a symlink there
    /// (`/var/folders/...` -> `/private/var/folders/...`), and a VFS rooted at
    /// the symlinked path disagrees with the canonicalized path `serve_folder`
    /// uses — so no view is ever found and every action renders as `null`.
    #[test]
    fn plain_extraction_dir_is_symlink_free() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real");
        let link = dir.path().join("link");
        std::fs::create_dir(&real).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&real, &link).unwrap();
        #[cfg(windows)]
        std::os::windows::fs::symlink_dir(&real, &link).unwrap();

        let extracted = super::plain_extraction_dir(&link).unwrap();

        assert_eq!(
            extracted,
            extracted.canonicalize().unwrap(),
            "extraction dir must already be canonical"
        );
        assert!(
            extracted.starts_with(real.canonicalize().unwrap()),
            "expected a path under {}, got {}",
            real.display(),
            extracted.display()
        );
    }

    /// Anyone may write in `/tmp`: a directory waiting at the name the server
    /// used to take is neither reused nor written to.
    #[cfg(unix)]
    #[test]
    fn a_directory_made_beforehand_is_not_used() -> Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::fs::PermissionsExt;
        let base = tempfile::tempdir()?;
        let elsewhere = tempfile::tempdir()?;
        let trap = base.path().join(format!("soli_{}", std::process::id()));
        std::os::unix::fs::symlink(elsewhere.path(), &trap)?;

        let first = super::plain_extraction_dir(base.path())?;
        let second = super::plain_extraction_dir(base.path())?;

        assert_ne!(first, second);
        for dir in [first, second] {
            assert_eq!(dir.parent(), Some(base.path().canonicalize()?.as_path()));
            assert_ne!(dir, elsewhere.path().canonicalize()?);
            let mode = std::fs::metadata(&dir)?.permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
        }
        Ok(())
    }

    /// A server killed outright runs no exit hook: the next boot removes the
    /// tree it left, and only that one.
    #[cfg(unix)]
    #[test]
    fn plain_extraction_sweeps_the_trees_of_dead_servers() -> Result<(), Box<dyn std::error::Error>>
    {
        let base = tempfile::tempdir()?;
        let mut child = std::process::Command::new("true").spawn()?;
        child.wait()?;
        let dead = base.path().join(format!("soli_{}", child.id()));
        // The parent of this process is alive for as long as the test is.
        let live = base
            .path()
            .join(format!("soli_{}", std::os::unix::process::parent_id()));
        let other = base.path().join("soli_notes");
        let dead_too = base.path().join(format!("soli_{}_0a1b", child.id()));
        for dir in [&dead, &dead_too, &live, &other] {
            std::fs::create_dir(dir)?;
        }

        let extracted = super::plain_extraction_dir(base.path())?;

        assert!(!dead.exists(), "the dead server's tree is still there");
        assert!(!dead_too.exists(), "the dead server's tree is still there");
        assert!(live.exists(), "a running server's tree was removed");
        assert!(other.exists(), "a directory that is no tree was removed");
        assert!(extracted.is_dir());
        Ok(())
    }

    #[test]
    fn newer_release_is_greater() {
        assert_eq!(compare_versions("1.9.0", "1.8.28"), Ordering::Greater);
        assert_eq!(compare_versions("2.0.0", "1.9.0"), Ordering::Greater);
    }

    #[test]
    fn equal_versions() {
        assert_eq!(compare_versions("1.9.0", "1.9.0"), Ordering::Equal);
        assert_eq!(compare_versions("v1.9.0", "1.9.0"), Ordering::Equal);
    }

    #[test]
    fn downgrade_is_less() {
        // The exact regression: installed 1.9.0, "latest" published 1.8.28.
        assert_eq!(compare_versions("1.8.28", "1.9.0"), Ordering::Less);
    }

    #[test]
    fn numeric_not_lexicographic() {
        // A string compare would put "1.10.0" before "1.9.0"; numeric must not.
        assert_eq!(compare_versions("1.10.0", "1.9.0"), Ordering::Greater);
        assert_eq!(compare_versions("1.8.28", "1.8.9"), Ordering::Greater);
    }

    #[test]
    fn prerelease_suffix_ignored_for_ordering() {
        assert_eq!(compare_versions("1.10.0-rc1", "1.10.0"), Ordering::Equal);
        assert_eq!(compare_versions("1.10.0-rc1", "1.9.0"), Ordering::Greater);
    }
}

//! `soli deploy` against folders of this machine: a stand-in `ssh` runs the
//! remote commands locally (rsync's own server process included), a stand-in
//! `soli` answers for the migrations, and a loopback listener for soli-proxy.
#![cfg(unix)]

use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

type TestResult = Result<(), Box<dyn std::error::Error>>;

struct Site {
    _scratch: tempfile::TempDir,
    app: PathBuf,
    server: PathBuf,
    bin: PathBuf,
    /// How many times the proxy was asked to switch traffic.
    switches: Arc<AtomicUsize>,
}

/// Options, then `user@host` (or `-l user host`, as rsync calls it), then the
/// command.
const SSH: &str = r#"#!/bin/sh
while [ $# -gt 0 ]; do
  case "$1" in
    -o|-l) shift 2 ;;
    --) shift ;;
    *) break ;;
  esac
done
shift
exec sh -c "$*"
"#;

const SOLI: &str = r#"#!/bin/sh
echo "$@ in $(pwd)" >> "$SOLI_TEST_CALLS"
if [ -n "$SOLI_TEST_FAIL" ]; then echo boom >&2; exit 1; fi
"#;

fn write(path: &Path, content: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, content)
}

fn script(path: &Path, content: &str) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    write(path, content)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
}

fn proxy(switches: Arc<AtomicUsize>) -> std::io::Result<String> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let url = format!("http://{}", listener.local_addr()?);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let mut request = [0; 4096];
            let read = stream.read(&mut request).unwrap_or(0);
            if request[..read].starts_with(b"POST /api/v1/apps/") {
                switches.fetch_add(1, Ordering::SeqCst);
            }
            let body = r#"{"data":{"slot":"green"}}"#;
            let answer = format!(
                "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            if stream.write_all(answer.as_bytes()).is_err() {
                return;
            }
        }
    });
    Ok(url)
}

impl Site {
    /// An application of one file and one migration, never deployed yet.
    fn new(settings: &str) -> Result<Option<Site>, Box<dyn std::error::Error>> {
        if Command::new("rsync").arg("--version").output().is_err() {
            solilang::platform::test_skip::skip("rsync", "no rsync on this machine");
            return Ok(None);
        }
        let scratch = tempfile::tempdir()?;
        let root = scratch.path().canonicalize()?;
        let switches = Arc::new(AtomicUsize::new(0));
        let site = Site {
            app: root.join("app"),
            server: root.join("srv/shop"),
            bin: root.join("bin"),
            switches: switches.clone(),
            _scratch: scratch,
        };
        script(&site.bin.join("ssh"), SSH)?;
        script(&site.bin.join("soli"), SOLI)?;
        write(&site.app.join("app/new.sl"), "x = 1\n")?;
        write(&site.app.join("db/migrations/1_a.sl"), "")?;
        write(
            &site.app.join("deploy.toml"),
            &format!(
                "{settings}\n[[servers]]\nname = \"prod\"\nusername = \"deploy\"\n\
                 ip = \"server.invalid\"\nfolder = \"{}\"\nproxy_url = \"{}\"\n",
                site.server.display(),
                proxy(switches)?
            ),
        )?;
        Ok(Some(site))
    }

    fn deploy(&self, migration_fails: bool) -> std::io::Result<Output> {
        let path = std::env::var("PATH").unwrap_or_default();
        Command::new(env!("CARGO_BIN_EXE_soli"))
            .arg("deploy")
            .current_dir(&self.app)
            .env("PATH", format!("{}:{path}", self.bin.display()))
            .env("SOLI_DEPLOY_API_KEY", "test")
            .env("SOLI_TEST_CALLS", self.bin.join("calls"))
            .env("SOLI_TEST_FAIL", if migration_fails { "1" } else { "" })
            .output()
    }

    /// Every file on the server, with its content.
    fn deployed(&self) -> BTreeSet<String> {
        walkdir::WalkDir::new(&self.server)
            .into_iter()
            .flatten()
            .filter(|entry| !entry.file_type().is_dir())
            .filter_map(|entry| {
                let name = entry.path().strip_prefix(&self.server).ok()?.display();
                let content = std::fs::read_to_string(entry.path()).unwrap_or_default();
                Some(format!("{name}={}", content.trim()))
            })
            .collect()
    }
}

fn said(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

#[test]
fn a_local_deploy_replaces_the_code_and_leaves_the_data() -> TestResult {
    let Some(site) = Site::new("mode = \"local\"\nlocal_excludes = [\"/notes\"]")? else {
        return Ok(());
    };
    // Production, with its data in the usual places and in the ones its own
    // `.env` and the database configuration name.
    let env = "SOLI_ATTACHMENTS_PATH=./media/files\nDATABASE_URL=sqlite://var/shop.data\n";
    let kept = [
        ".env",
        "app.infos",
        "db/app.sqlite3",
        "db/app.sqlite3-wal",
        "media/files/1/data",
        "notes/a",
        "public/uploads/me.png",
        "sessions/s1.json",
        "storage/attachments/1",
        "tenants/acme.box",
        "var/shop.data",
        "var/shop.data-wal",
    ];
    for name in kept {
        write(&site.server.join(name), "production")?;
    }
    write(&site.server.join(".env"), env)?;
    let database = "[connections.sites]\nadapter = \"sqlite\"\nurl = \"tenants/{tenant}.box\"\n";
    write(&site.app.join("config/database.toml"), database)?;
    for name in ["app/old.sl", "app/views/sessions/old.slv", "public/old.css"] {
        write(&site.server.join(name), "stale")?;
    }
    write(&site.server.join("app/new.sl"), "previous release")?;
    // The developer has a file of the same name for each of them.
    for name in kept.iter().filter(|name| **name != "app.infos") {
        write(&site.app.join(name), "development")?;
    }
    write(&site.app.join(".env"), "APP_ENV=development\n")?;
    write(&site.app.join("app/views/sessions/new.slv"), "sign in")?;
    write(&site.app.join("public/new.css"), "css")?;

    let output = site.deploy(false)?;
    assert!(output.status.success(), "{}", said(&output));
    assert_eq!(site.switches.load(Ordering::SeqCst), 1);

    let mut expected: BTreeSet<String> = kept
        .iter()
        .filter(|name| **name != ".env")
        .map(|name| format!("{name}=production"))
        .collect();
    expected.insert(format!(".env={}", env.trim()));
    expected.insert(format!("config/database.toml={}", database.trim()));
    for file in [
        "app/new.sl=x = 1",
        "app/views/sessions/new.slv=sign in",
        "db/migrations/1_a.sl=",
        "public/new.css=css",
    ] {
        expected.insert(file.to_string());
    }
    let mut deployed = site.deployed();
    deployed.retain(|file| !file.starts_with("deploy.toml="));
    assert_eq!(deployed, expected);
    Ok(())
}

#[test]
fn data_behind_a_symbolic_link_stays_linked() -> TestResult {
    let Some(site) = Site::new("mode = \"local\"")? else {
        return Ok(());
    };
    let disk = site.bin.with_file_name("disk");
    write(&disk.join("attachments/1"), "production")?;
    write(
        &site.server.join(".env"),
        "SOLI_TUS_DIR=shared/attachments\n",
    )?;
    std::os::unix::fs::symlink(&disk, site.server.join("storage"))?;
    std::os::unix::fs::symlink(&disk, site.server.join("shared"))?;
    let output = site.deploy(false)?;
    assert!(output.status.success(), "{}", said(&output));
    for link in ["storage", "shared"] {
        let file = site.server.join(link).join("attachments/1");
        assert_eq!(std::fs::read_to_string(file)?, "production", "{link}");
    }
    Ok(())
}

#[test]
fn a_deploy_that_cannot_tell_where_the_data_is_changes_nothing() -> TestResult {
    let Some(site) = Site::new("mode = \"local\"")? else {
        return Ok(());
    };
    write(
        &site.app.join("config/database.toml"),
        "[connections.primary]\nadapter = \"sqlite\"\nurl = \"${SOLI_TEST_UNSET_FILE}\"\n",
    )?;
    write(&site.server.join("var/shop.data"), "production")?;
    let output = site.deploy(false)?;
    assert!(!output.status.success(), "{}", said(&output));
    assert!(
        said(&output).contains("SOLI_TEST_UNSET_FILE"),
        "{}",
        said(&output)
    );
    assert_eq!(
        site.deployed(),
        BTreeSet::from(["var/shop.data=production".to_string()])
    );
    assert_eq!(site.switches.load(Ordering::SeqCst), 0);
    Ok(())
}

#[test]
fn a_failed_migration_stops_the_deploy_before_the_switch() -> TestResult {
    let Some(site) = Site::new("mode = \"local\"")? else {
        return Ok(());
    };
    let output = site.deploy(true)?;
    assert!(!output.status.success(), "{}", said(&output));
    assert!(said(&output).contains("boom"), "{}", said(&output));
    assert!(said(&output).contains("0/1 servers"), "{}", said(&output));
    assert_eq!(site.switches.load(Ordering::SeqCst), 0);
    // Once the migration passes, the same command goes through.
    let output = site.deploy(false)?;
    assert!(output.status.success(), "{}", said(&output));
    assert_eq!(site.switches.load(Ordering::SeqCst), 1);
    Ok(())
}

#[test]
fn a_bundle_or_an_app_without_migrations_is_deployed_without_running_any() -> TestResult {
    let Some(site) = Site::new("mode = \"bundle\"\nbundle_source = \"shop.soli\"")? else {
        return Ok(());
    };
    write(&site.app.join("shop.soli"), "bundle")?;
    let output = site.deploy(true)?;
    assert!(output.status.success(), "{}", said(&output));
    assert_eq!(
        site.deployed(),
        BTreeSet::from(["shop.soli=bundle".to_string()])
    );
    assert_eq!(site.switches.load(Ordering::SeqCst), 1);

    let Some(site) = Site::new("mode = \"local\"")? else {
        return Ok(());
    };
    std::fs::remove_dir_all(site.app.join("db"))?;
    let output = site.deploy(true)?;
    assert!(output.status.success(), "{}", said(&output));
    assert!(!site.bin.join("calls").exists());
    Ok(())
}

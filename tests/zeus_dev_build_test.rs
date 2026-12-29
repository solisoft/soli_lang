//! Under `soli serve --dev`, `Zeus.load` compiles `native/NAME.zs` and follows
//! its edits; without `--dev` it never runs a compiler. The `zeus` here is a
//! script: it builds `tests/fixtures/zeus/demo.c`, whose `answer` is the number
//! in the source, or in `number.zs` when it says `imported`.
#![cfg(unix)]

use std::path::Path;
use std::time::{Duration, Instant};

use solilang::platform::test_skip;

type Res<T = ()> = Result<T, Box<dyn std::error::Error>>;

const ZEUS: &str = concat!(
    r#"#!/bin/sh
# zeus build native/demo.zs --lib -o OUT
echo "$1 $2 $3" >> compiled.log
number=$(sed -n 's/^answer //p' "$2")
if [ -z "$number" ]; then
  echo "error: there is no answer" >&2
  echo "  --> $2:1:1" >&2
  exit 1
fi
if [ "$number" = imported ]; then
  number=$(cat native/number.zs)
  echo '{"sources": ["demo.zs", "number.zs"]}' > "$(dirname "$5")/demo.json"
fi
exec cc -shared -fPIC "-DANSWER=$number" -o "$5" ""#,
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/zeus/demo.c\"\n"
);

fn write(root: &Path, path: &str, body: &str) -> Res {
    let file = root.join(path);
    std::fs::create_dir_all(file.parent().ok_or("no parent")?)?;
    std::fs::write(file, body)?;
    Ok(())
}

/// `/now` loads the library in the action; `/held` uses the one a class got
/// when its file was loaded.
fn app(root: &Path) -> Res {
    use std::os::unix::fs::PermissionsExt;
    write(root, "bin/zeus", ZEUS)?;
    std::fs::set_permissions(
        root.join("bin/zeus"),
        std::fs::Permissions::from_mode(0o755),
    )?;
    write(
        root,
        "config/routes.sl",
        "get(\"/up\", \"numbers#up\")\nget(\"/now\", \"numbers#now\")\nget(\"/held\", \"numbers#held\")\n",
    )?;
    write(
        root,
        "app/services/numbers.sl",
        "class Numbers\n  static demo = Zeus.load(\"demo\")\nend\n",
    )?;
    write(
        root,
        "app/controllers/numbers_controller.sl",
        r##"class NumbersController < Controller
  # GET /up
  def up
    render_text("ok")
  end

  # GET /now
  def now
    render_text("now #{Zeus.load("demo").answer}")
  end

  # GET /held
  def held
    render_text("held #{Numbers.demo.answer}")
  end
end
"##,
    )
}

struct Server(std::process::Child, u16);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn serve(root: &Path, dev: bool) -> Res<Server> {
    let port = std::net::TcpListener::bind("127.0.0.1:0")?
        .local_addr()?
        .port();
    let path = std::env::var("PATH").unwrap_or_default();
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_soli"));
    command
        .arg("serve")
        .arg(root)
        .args(["--port", &port.to_string(), "--workers", "2"])
        .current_dir(root)
        .env("PATH", format!("{}:{path}", root.join("bin").display()))
        .env("SOLI_DB_ADAPTER", "sqlite")
        .env(
            "DATABASE_URL",
            format!("sqlite://{}/app.sqlite3", root.display()),
        )
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    if dev {
        command.arg("--dev");
    }
    let server = Server(command.spawn()?, port);
    until("the server is up", || Ok(get(&server, "/up")?.0 == 200))?;
    Ok(server)
}

fn until(what: &str, mut done: impl FnMut() -> Res<bool>) -> Res {
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        if done().unwrap_or(false) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err(format!("not in 30 s: {what}").into())
}

fn get(server: &Server, path: &str) -> Res<(u16, String)> {
    let url = format!("http://127.0.0.1:{}{path}", server.1);
    let answer = match ureq::get(&url).timeout(Duration::from_secs(10)).call() {
        Ok(answer) | Err(ureq::Error::Status(_, answer)) => answer,
        Err(e) => return Err(e.into()),
    };
    Ok((answer.status(), answer.into_string()?))
}

fn no_compiler() -> bool {
    match std::process::Command::new("cc").arg("--version").output() {
        Ok(_) => false,
        Err(e) => {
            test_skip::skip("cc", &e.to_string());
            true
        }
    }
}

#[test]
fn a_source_is_compiled_when_loaded_and_again_when_edited() -> Res {
    if no_compiler() {
        return Ok(());
    }
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    app(root)?;
    write(root, "native/demo.zs", "answer 7\n")?;
    let server = serve(root, true)?;
    assert_eq!(get(&server, "/now")?, (200, "now 7".to_string()));
    assert_eq!(get(&server, "/held")?, (200, "held 7".to_string()));
    // Two workers and two places that load it: compiled once.
    let compiled = std::fs::read_to_string(root.join("compiled.log"))?;
    assert_eq!(compiled, "build native/demo.zs --lib\n");

    // An error says what the compiler says, and the next edit is compiled.
    write(root, "native/demo.zs", "nothing\n")?;
    let (status, page) = get(&server, "/now")?;
    assert_eq!(status, 500);
    assert!(page.contains("native/demo.zs does not compile"), "{page}");
    assert!(page.contains("there is no answer"), "{page}");

    write(root, "native/demo.zs", "answer 8\n")?;
    assert_eq!(get(&server, "/now")?, (200, "now 8".to_string()));
    until("the class holds the new library", || {
        Ok(get(&server, "/held")? == (200, "held 8".to_string()))
    })?;

    // So is an edit of a file that the source imports.
    write(root, "native/number.zs", "9")?;
    write(root, "native/demo.zs", "answer imported\n")?;
    assert_eq!(get(&server, "/now")?, (200, "now 9".to_string()));
    write(root, "native/number.zs", "10")?;
    assert_eq!(get(&server, "/now")?, (200, "now 10".to_string()));
    until("the class holds the library of the new import", || {
        Ok(get(&server, "/held")? == (200, "held 10".to_string()))
    })?;
    write(root, "native/demo.zs", "answer 11\n")?;
    std::fs::remove_file(root.join("native/number.zs"))?;
    assert_eq!(get(&server, "/now")?, (200, "now 11".to_string()));

    // Only the last build is kept, and nothing is written beside the source.
    let suffix = std::env::consts::DLL_SUFFIX;
    let built = std::fs::read_dir(root.join("tmp/zeus"))?
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().ends_with(suffix))
        .count();
    assert_eq!(built, 1);
    assert_eq!(std::fs::read_dir(root.join("native"))?.count(), 1);
    Ok(())
}

#[test]
fn a_server_in_production_never_compiles() -> Res {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    app(root)?;
    write(root, "app/services/numbers.sl", "class Numbers\nend\n")?;
    write(root, "native/demo.zs", "answer 7\n")?;
    let server = serve(root, false)?;
    assert_eq!(get(&server, "/now")?.0, 500);
    assert!(!root.join("compiled.log").exists());
    assert!(!root.join("tmp/zeus").exists());
    Ok(())
}

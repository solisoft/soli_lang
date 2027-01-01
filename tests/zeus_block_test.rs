//! `Name = @zeus{ … }`: compiled when a script or `soli serve --dev` runs it,
//! by `soli zeus build` and `soli build` for production. The `zeus` here is a
//! script: it builds `tests/fixtures/zeus/demo.c`, whose `answer` is the number
//! after `# answer` in the block.
#![cfg(unix)]

use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use solilang::platform::test_skip;

#[path = "fixtures/zeus/http.rs"]
mod http;

type Res<T = ()> = Result<T, Box<dyn std::error::Error>>;

const ZEUS: &str = concat!(
    r#"#!/bin/sh
# zeus build FILE --lib -o OUT, zeus check FILE --json
echo "$1 $2" >> "$ZEUS_LOG"
if [ "$1" = check ]; then
  if grep -q wrong "$2"; then
    at=$(grep -b -o wrong "$2" | head -1 | cut -d: -f1)
    echo "{\"ok\": false, \"diagnostics\": [{\"code\": \"E0201\", \"message\": \"there is no variable\", \"help\": \"did you mean right?\", \"span\": {\"start\": $at, \"end\": $((at + 5))}}]}"
    exit 1
  fi
  echo '{"ok": true, "diagnostics": []}'
  exit 0
fi
number=$(sed -n 's/^ *# answer //p' "$2")
if [ -z "$number" ]; then
  echo "error[E0001]: there is no answer" >&2
  echo "  --> $2:4:3" >&2
  exit 1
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

fn block(answer: &str) -> String {
    format!("# The answer.\nDemo = @zeus{{\n  # {answer}\n  def answer -> Int\n    0\n  end\n}}\n")
}

/// An application with a block in `app/services`, and `zeus` in `bin/`.
fn app(root: &Path) -> Res {
    use std::os::unix::fs::PermissionsExt;
    write(root, "bin/zeus", ZEUS)?;
    write(root, "clang/clang", "#!/bin/sh\n")?;
    for program in ["bin/zeus", "clang/clang"] {
        let program = root.join(program);
        std::fs::set_permissions(program, std::fs::Permissions::from_mode(0o755))?;
    }
    write(
        root,
        "app/config/routes.sl",
        "get(\"/up\", \"numbers#up\")\nget(\"/now\", \"numbers#now\")\nget(\"/view\", \"numbers#view\")\n",
    )?;
    write(root, "app/app/services/demo.sl", &block("answer 7"))?;
    write(
        root,
        "app/app/controllers/numbers_controller.sl",
        r##"class NumbersController < Controller
  # GET /up
  def up
    render_text("ok")
  end

  # GET /now
  def now
    render_text("now #{Demo.answer}")
  end

  # GET /view
  def view
    render("numbers/view", {"layout": false})
  end
end
"##,
    )
}

/// `soli …` in the application, with or without the compiler. The cache is of
/// this test.
fn soli(root: &Path, zeus: bool, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_soli"));
    let path = std::env::var("PATH").unwrap_or_default();
    // Without: only what `soli` itself may need, as on a server.
    let path = if zeus {
        format!("{}:{path}", root.join("bin").display())
    } else {
        // `clang` is not in every /usr/bin: this one is always there.
        format!("{}:/usr/bin:/bin", root.join("clang").display())
    };
    command
        .args(args)
        .current_dir(root.join("app"))
        .env("PATH", path)
        .env("ZEUS_LOG", root.join("zeus.log"))
        .env("XDG_CACHE_HOME", root.join("cache"))
        // Where a compiler is downloaded to, and never from the network.
        .env("HOME", root.join("home"))
        .env("SOLI_ZEUS_RELEASE_BASE_URL", "http://127.0.0.1:9")
        .env("SOLI_BUNDLE_KEY", "a key for this test")
        .env("SOLI_HTTP_ALLOW_HOSTS", "127.0.0.1")
        .env("SOLI_DB_ADAPTER", "sqlite")
        .env(
            "DATABASE_URL",
            format!("sqlite://{}/app.sqlite3", root.display()),
        );
    command
}

fn said(output: &Output) -> String {
    let out = String::from_utf8_lossy(&output.stdout);
    format!("{out}{}", String::from_utf8_lossy(&output.stderr))
}

fn runs(root: &Path) -> usize {
    let log = std::fs::read_to_string(root.join("zeus.log")).unwrap_or_default();
    log.lines().filter(|line| line.starts_with("build")).count()
}

struct Server(std::process::Child, u16);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn serve(root: &Path, zeus: bool, what: &str, dev: bool) -> Res<Server> {
    let port = std::net::TcpListener::bind("127.0.0.1:0")?
        .local_addr()?
        .port();
    let mut command = soli(root, zeus, &["serve", what, "--workers", "2"]);
    command.args(["--port", &port.to_string()]);
    if dev {
        command.arg("--dev");
    }
    let child = command
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let server = Server(child, port);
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
    match Command::new("cc").arg("--version").output() {
        Ok(_) => false,
        Err(e) => {
            test_skip::skip("cc", &e.to_string());
            true
        }
    }
}

#[test]
fn a_script_compiles_its_blocks_once() -> Res {
    if no_compiler() {
        return Ok(());
    }
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    app(root)?;
    let script = block("answer 5")
        + "print(Demo.answer + 1)\nclass Held\n  static NATIVE = Demo\nend\nprint(Held.NATIVE.answer)\n";
    write(root, "app/five.sl", &script)?;
    for _ in 0..2 {
        let output = soli(root, true, &["five.sl"]).output()?;
        assert_eq!(said(&output), "6\n5\n");
    }
    assert_eq!(runs(root), 1);

    // Another source is another library; the first one is still there.
    write(root, "app/five.sl", &script.replace("answer 5", "answer 8"))?;
    assert_eq!(said(&soli(root, true, &["five.sl"]).output()?), "9\n8\n");
    assert_eq!(runs(root), 2);

    write(root, "app/none.sl", &block("nothing"))?;
    let output = soli(root, true, &["none.sl"]).output()?;
    assert!(!output.status.success());
    let text = said(&output);
    assert!(
        text.contains("the @zeus block of none.sl:2 does not compile"),
        "{text}"
    );
    assert!(text.contains("none.sl:4:3"), "{text}");

    Ok(())
}

#[test]
fn a_compiler_is_downloaded_where_there_is_none() -> Res {
    if no_compiler() {
        return Ok(());
    }
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    app(root)?;
    write(
        root,
        "app/five.sl",
        &(block("answer 5") + "print(Demo.answer)\n"),
    )?;
    let refused = |command: &mut Command, why: &str| -> Res {
        let output = command.output()?;
        assert!(!output.status.success());
        let text = said(&output);
        let wanted = "the @zeus block of five.sl:2 cannot be compiled: ";
        assert!(text.contains(wanted) && text.contains(why), "{text}");
        assert!(!root.join("home/.soli/bin").exists(), "nothing was kept");
        Ok(())
    };

    // Nothing answers there, or it answers something else than Zeus.
    let mut command = soli(root, false, &["five.sl"]);
    refused(&mut command, "http://127.0.0.1:9/v")?;
    let server = std::net::TcpListener::bind("127.0.0.1:0")?;
    let url = format!("http://{}/mirror/", server.local_addr()?);
    let asked = std::thread::spawn(move || -> std::io::Result<String> {
        use std::io::{Read, Write};
        let (mut stream, _) = server.accept()?;
        let mut request = [0; 1024];
        let read = stream.read(&mut request)?;
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\nzeus")?;
        Ok(String::from_utf8_lossy(&request[..read]).into_owned())
    });
    if solilang::zeus_compiler::has_a_release() {
        let mut command = soli(root, false, &["five.sl"]);
        command.env("SOLI_ZEUS_RELEASE_BASE_URL", url);
        refused(&mut command, "its SHA-256 is ")?;
        let asked = asked.join().map_err(|_| "the mirror stopped")??;
        assert!(asked.starts_with("GET /mirror/v"), "{asked}");
    }

    let mut command = soli(root, false, &["five.sl"]);
    command.env("SOLI_ZEUS_DOWNLOAD", "0");
    refused(&mut command, "SOLI_ZEUS_DOWNLOAD forbids")?;
    let mut command = soli(root, false, &["five.sl"]);
    refused(command.env("PATH", "/nowhere"), "Zeus needs `clang`")?;

    // Once it is there, no `zeus` on the PATH is needed.
    let version = solilang::zeus_compiler::VERSION;
    let kept = root.join(format!("home/.soli/bin/zeus-{version}"));
    std::fs::create_dir_all(kept.parent().ok_or("no parent")?)?;
    std::fs::copy(root.join("bin/zeus"), &kept)?;
    let output = soli(root, false, &["five.sl"]).output()?;
    assert_eq!(said(&output), "5\n");
    let output = soli(root, false, &["zeus", "install"]).output()?;
    let wanted = format!("Zeus {version} is at {}\n", kept.display());
    assert_eq!(said(&output), wanted);
    let output = soli(root, true, &["zeus", "install"]).output()?;
    assert!(said(&output).contains("the `zeus` of the PATH"));
    Ok(())
}

/// The release that Soli asks for, from where it is published: its digest, and
/// what the two say to each other.
#[test]
fn the_real_compiler_compiles_a_block() -> Res {
    if std::env::var_os("CI").is_none() {
        test_skip::skip("zeus", "it is downloaded from GitHub only where CI is set");
        return Ok(());
    }
    if !solilang::zeus_compiler::has_a_release() {
        test_skip::skip("zeus", "there is no release of Zeus for this system");
        return Ok(());
    }
    if let Err(e) = Command::new("clang").arg("--version").output() {
        test_skip::skip("clang", &e.to_string());
        return Ok(());
    }
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let script = r#"Tools = @zeus{
  def lines(text: String) -> Int
    count = 0
    for byte in text.bytes
      count += 1 if byte == 10
    end
    count
  end

  def scale(values: Float[], by: Float) -> Float[]
    result = Array.new(values.length, 0.0)
    for i in 0...values.length
      result[i] = values[i] * by
    end
    result
  end

  def at(values: Int[], place: Int) -> Int
    values[place]
  end
}
print(Tools.lines("one\ntwo\n"))
print(Tools.scale([1.5, 2], 1.5))
print(Tools.at([7, 8], 1))
print(Tools.at([7, 8], 2) rescue "out of bounds")
"#;
    write(root, "real.sl", script)?;
    let soli = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_soli"))
            .args(args)
            .current_dir(root)
            .env("HOME", root)
            .env("XDG_CACHE_HOME", root.join("cache"))
            .output()
    };
    // GitHub may not answer the first time.
    let mut tries = 1;
    while !soli(&["zeus", "install"])?.status.success() && tries < 4 {
        tries += 1;
        std::thread::sleep(Duration::from_secs(5));
    }
    let output = soli(&["real.sl"])?;
    assert_eq!(said(&output), "2\n[2.25, 3]\n8\nout of bounds\n");
    let output = soli(&["check", "real.sl"])?;
    assert!(output.status.success(), "{}", said(&output));
    Ok(())
}

#[test]
fn a_server_in_development_follows_the_edits_of_a_block() -> Res {
    if no_compiler() {
        return Ok(());
    }
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    app(root)?;
    write(
        root,
        "app/app/views/numbers/view.html.slv",
        "<% n = @zeus{\n  # answer 1\n  def answer -> Int\n  end\n} %>\n<%= n.answer %>\n",
    )?;
    let server = serve(root, true, ".", true)?;
    assert_eq!(get(&server, "/now")?, (200, "now 7".to_string()));
    write(root, "app/app/services/demo.sl", &block("answer 8"))?;
    until("the new block answers", || {
        Ok(get(&server, "/now")? == (200, "now 8".to_string()))
    })?;

    // In a view, as in production: no.
    let (status, page) = get(&server, "/view")?;
    assert_eq!(status, 500);
    assert!(
        page.contains("a @zeus block does not go in a view"),
        "{page}"
    );
    // Nothing is written in the application.
    assert!(!root.join("app/native").exists());
    Ok(())
}

#[test]
fn production_takes_the_blocks_that_were_built() -> Res {
    if no_compiler() {
        return Ok(());
    }
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    app(root)?;
    // It does not start, compiler or not.
    let output = soli(root, true, &["serve", ".", "--port", "0"]).output()?;
    assert!(!output.status.success());
    assert!(
        said(&output).contains("run `soli zeus build`"),
        "{}",
        said(&output)
    );
    assert_eq!(runs(root), 0);

    let output = soli(root, true, &["zeus", "build"]).output()?;
    assert_eq!(
        said(&output),
        "app/services/demo.sl:2  Demo\n1 compiled into native/zeus\n"
    );
    let server = serve(root, false, ".", false)?;
    assert_eq!(get(&server, "/now")?, (200, "now 7".to_string()));
    drop(server);

    // The library of a block that changed takes the place of the former one.
    write(root, "app/app/services/demo.sl", &block("answer 9"))?;
    assert!(soli(root, true, &["zeus", "build"])
        .output()?
        .status
        .success());
    let system = std::fs::read_dir(root.join("app/native/zeus"))?;
    let system = system.flatten().next().ok_or("nothing was built")?.path();
    assert_eq!(std::fs::read_dir(system)?.count(), 1);

    write(
        root,
        "app/app/views/numbers/view.html.slv",
        "<p>Write @zeus{ in a service.</p>\n",
    )?;
    assert!(soli(root, true, &["zeus", "build"])
        .output()?
        .status
        .success());
    write(
        root,
        "app/app/views/numbers/view.html.slv",
        "<% n = @zeus{\n  def f\n  end\n} %>\n",
    )?;
    let output = soli(root, true, &["zeus", "build"]).output()?;
    assert!(!output.status.success());
    assert!(
        said(&output).contains("app/views/numbers/view.html.slv: "),
        "{}",
        said(&output)
    );
    Ok(())
}

/// A script gets a `Future` from `HTTP.get`, and a request under `soli serve`
/// the answer. A block takes both, and `soli check` lets them through.
#[test]
fn a_block_takes_the_answer_of_a_request() -> Res {
    if no_compiler() {
        return Ok(());
    }
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    app(root)?;
    let site = http::serve(&[("/text", "zeus")])?;
    let demo =
        "Demo = @zeus{\n  # answer 7\n  def shout(text: String) -> String\n    text\n  end\n}\n";
    let script = format!(
        "{demo}page = HTTP.get(\"{site}/text\")\nprint(Demo.shout(page))\nprint(Demo.shout(HTTP.get(\"{site}/gone\")))\n"
    );
    write(root, "app/page.sl", &script)?;
    let output = said(&soli(root, true, &["page.sl"]).output()?);
    assert!(output.starts_with("ZEUS\n"), "{output}");
    assert!(output.contains("HTTP 500 error: broken at"), "{output}");
    assert!(!output.contains("Demo.shout:"), "{output}");

    write(root, "app/app/services/demo.sl", demo)?;
    let controller = r##"class NumbersController < Controller
  # GET /up
  def up
    render_text("ok")
  end

  # GET /now
  def now
    render_text(Demo.shout(HTTP.get("SITE/text")))
  end

  # GET /view
  def view
    command = Demo.shout(System.run(["echo", "hi"])) rescue "refused"
    request = Demo.shout(HTTP.get("SITE/gone")) rescue "failed"
    render_text("#{command} #{request}")
  end
end
"##;
    write(
        root,
        "app/app/controllers/numbers_controller.sl",
        &controller.replace("SITE", &site),
    )?;
    let output = soli(root, true, &["check", "app"]).output()?;
    assert!(
        said(&output).contains("No type errors."),
        "{}",
        said(&output)
    );
    let server = serve(root, true, ".", true)?;
    assert_eq!(get(&server, "/now")?, (200, "ZEUS".to_string()));
    assert_eq!(get(&server, "/view")?, (200, "refused failed".to_string()));
    Ok(())
}

#[test]
fn a_bundle_takes_the_libraries_along() -> Res {
    if no_compiler() {
        return Ok(());
    }
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    app(root)?;
    let bundle = root.join("app.soli").display().to_string();
    let build = ["build", ".", "-o", &bundle];
    let output = soli(root, false, &build).output()?;
    assert!(!output.status.success());
    assert!(
        said(&output).contains("the @zeus block of app/services/demo.sl:2 cannot be compiled"),
        "{}",
        said(&output)
    );

    let compiled = soli(root, true, &build).output()?;
    assert!(compiled.status.success(), "{}", said(&compiled));
    let server = serve(root, false, &bundle, false)?;
    assert_eq!(get(&server, "/now")?, (200, "now 7".to_string()));
    drop(server);

    // Protected: the same library, and no source.
    let mark = b"The answer of the block";
    let service = block("answer 7").replace("    0\n", "    # The answer of the block\n    0\n");
    write(root, "app/app/services/demo.sl", &service)?;
    let holds = |path: &str| -> Res<bool> {
        Ok(std::fs::read(path)?.windows(mark.len()).any(|w| w == mark))
    };
    assert!(soli(root, true, &build).output()?.status.success());
    assert!(holds(&bundle)?);
    let output = soli(root, true, &["build", ".", "--protect", "-o", &bundle]).output()?;
    assert!(output.status.success(), "{}", said(&output));
    assert!(!holds(&bundle)?);
    let server = serve(root, false, &bundle, false)?;
    assert_eq!(get(&server, "/now")?, (200, "now 7".to_string()));
    Ok(())
}

#[test]
fn soli_check_knows_the_functions_of_a_block() -> Res {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    app(root)?;
    let service = "Codec = @zeus{\n  def size(text: String, xs: Float[]) -> Int\n    0\n  end\n\n  def _own -> Int\n    0\n  end\n}\n";
    write(root, "app/app/services/demo.sl", service)?;
    let check = |zeus: bool, body: &str| -> Res<String> {
        write(root, "app/app/services/use.sl", body)?;
        Ok(said(
            &soli(root, zeus, &["check", "app/services"]).output()?,
        ))
    };
    let good = "def total(text)\n  let n: Int = Codec.size(text, [1, 2.5])\n  n + Codec.size(\"a\", [])\nend\n";
    assert_eq!(check(true, good)?, "No type errors. Checked 2 file(s).\n");
    let floats = "def total(n: Int)\n  xs = Floats.new(n)\n  xs[0] = 1\n  xs[-1] += 2.5\n  let first: Float = xs[0]\n  for x in xs\n    first += x\n  end\n  Codec.size(\"a\", xs) + Codec.size(\"a\", xs.fill(2).to_array) + xs.length\nend\n";
    assert_eq!(check(true, floats)?, "No type errors. Checked 2 file(s).\n");
    let futures = "def total(url: String)\n  page = HTTP.get(url)\n  Codec.size(page, HTTP.get_json(url)) + Codec.size(HTTP.head(url), [1])\nend\n";
    assert_eq!(
        check(true, futures)?,
        "No type errors. Checked 2 file(s).\n"
    );
    for (body, wanted) in [
        ("def f\n  Codec.size(Floats.new(1), [])\nend\n", "String"),
        ("def f\n  Floats.new(\"5\")\nend\n", "Int"),
        ("def f\n  Floats.new(5)[\"a\"]\nend\n", "Int"),
        ("def f\n  Codec.size(1, [])\nend\n", "String"),
        (
            "def f\n  Codec.size(\"a\", HTTP.head(\"b\"))\nend\n",
            "Future<String>",
        ),
        ("def f\n  Codec.size(\"a\", [\"b\"])\nend\n", "Float"),
        ("def f\n  Codec.sise(\"a\", [])\nend\n", "size"),
        ("def f\n  Codec._own\nend\n", "_own"),
        (
            "def f\n  let s: String = Codec.size(\"a\", [])\n  s\nend\n",
            "Int",
        ),
    ] {
        let text = check(true, body)?;
        assert!(
            text.contains("1 error(s)") && text.contains(wanted),
            "{body}\n{text}"
        );
        assert!(text.contains("use.sl:2:"), "{body}\n{text}");
    }

    // What Zeus says, at its place in the Soli file.
    write(
        root,
        "app/app/services/demo.sl",
        &service.replacen("    0\n", "    1 + wrong\n", 1),
    )?;
    let text = check(true, good)?;
    let wanted = "Zeus E0201: there is no variable (did you mean right?)";
    assert!(
        text.contains(wanted) && text.contains("demo.sl:3:9"),
        "{text}"
    );
    assert_eq!(check(false, good)?, "No type errors. Checked 2 file(s).\n");
    Ok(())
}

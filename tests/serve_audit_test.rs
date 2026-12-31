//! The serve audit of 2026-12 (cards #1368, #1381, #1382, #1383, #1385), each
//! finding checked on a served application: production mode, SQLite, no other
//! service.

use std::io::{Read, Write};
use std::path::Path;
use std::time::{Duration, Instant};

type Fallible<T> = Result<T, Box<dyn std::error::Error>>;
type Outcome = Fallible<()>;

const ROUTES: &str = r#"
get("/up", "home#up")
get("/trace", "home#trace")
middleware("scoped_auth", -> { get("/scoped", "home#trace") })
middleware("regular", -> { get("/twice", "home#trace") })
get("/boom", "home#boom")
get("/login", "home#login")
get("/me", "home#me")
post("/post", "home#me")
get("/visit", "home#visit")
post("/gz", "home#gz")
post("/raw", "home#raw")
get("/query", "home#query")
get("/sent-query", "home#sent_query")
get("/clients", "home#clients")
get("/mklogo", "home#mklogo")
get("/enqueue", "home#enqueue")
uploads("logos", "pic")
router_websocket("/ws/chat", "chat#handle")
router_websocket("/ws/room/:room_id", "chat#room")
router_websocket("/ws/room/lobby", "chat#lobby")
router_websocket("/ws/echo", "chat#echo")
router_websocket("/ws/burst", "chat#burst")
router_websocket("/ws/rooms", "chat#rooms")
"#;

const HOME: &str = r#"class HomeController < Controller
  static {
    this.before_action(:boom, fn(req) { throw "secret-dsn postgres://u:pw@db/x" })
  }

  # GET /up
  def up
    render_text("ok")
  end

  # GET /trace
  def trace
    render_text(req["trace"] ?? "")
  end

  # GET /boom
  def boom
    render_text("not reached")
  end

  # GET /login
  def login
    session_set("user", "alice")
    render_text("ok")
  end

  # GET /me
  def me
    render_text("user=" + str(session_get("user")) + " theme=" + str(cookies["theme"]))
  end

  # GET /visit
  def visit
    session_set("visits", (session_get("visits") ?? 0) + 1)
    set_cookie("seen", "1")
    render("home/visit", {}, {"layout": false})
  end

  # POST /gz
  def gz
    sleep(2)
    render_json({"n": req["body"].length})
  end

  # POST /raw
  def raw
    { "status": 200, "body": raw_body() ?? "read as files" }
  end

  # GET /sent-query
  def sent_query
    render_text(raw_query() ?? "none")
  end

  # GET /query
  def query
    page = [req["query"]["page"], req["all"]["page"], req["params"]["page"], params["page"]]
    render_text(page.map { |value| value ?? "none" }.join(" "))
  end

  # GET /clients
  def clients
    render_text(str(Channel.count))
  end

  # GET /mklogo
  def mklogo
    render_text(str(Logo.create({"name": "x"}).id))
  end

  # GET /enqueue
  def enqueue
    params["n"].to_i.times { |i| Job.enqueue("SlowJob", {"n": i}) }
    render_text("ok")
  end
end
"#;

const CHAT: &str = r#"def handle(event)
  return { "join": "lobby" } if event["type"] == "connect"
  return { "broadcast_room": event["message"] } if event["type"] == "message"
  {}
end

def room(event)
  return {} if event["type"] == "disconnect"
  { "send": "room #{event["params"]["room_id"]} #{event["query"]["room_id"]} #{event["params"]["tab"]}" }
end

def lobby(event)
  return {} if event["type"] == "disconnect"
  { "send": "the lobby" }
end

# The first of a burst takes the longest.
def echo(event)
  return {} unless event["type"] == "message"

  sleep(0.2) if event["message"] == "0"
  { "send": event["message"] }
end

def burst(event)
  return { "join": "burst" } if event["type"] == "connect"
  return {} unless event["type"] == "message"

  50.times { |i| Channel.send(event["connection_id"], "sent #{i}") }
  50.times { |i| Channel.broadcast_room("burst", "room #{i}") }
  Channel.send(event["connection_id"], Bytes.from_array([0, 159, 255]))
  {}
end

# "+name" joins a room, "-name" leaves it, the rest goes to the last joined.
def rooms(event)
  return {} unless event["type"] == "message"

  message = event["message"]
  return { "join": message.replace("+", "") } if message.starts_with?("+")
  return { "leave": message.replace("-", "") } if message.starts_with?("-")

  { "broadcast_room": message }
end
"#;

const MIDDLEWARE: &str = r#"# order: 20
# scope_only: true
def scoped_auth(req)
  req["trace"] = (req["trace"] ?? "") + "auth "
  req
end

# order: 30
def regular(req)
  req["trace"] = (req["trace"] ?? "") + "regular "
  req
end

# order: 50
# global_only: true
def late_global(req)
  req["trace"] = (req["trace"] ?? "") + "late "
  req
end
"#;

/// Each run leaves a file of its own, so a job run twice leaves two.
const JOB: &str = r#"class SlowJob
  static def perform(args)
    File.write("runs/#{args["n"]}-start-#{UUID.v4()}", "")
    sleep((getenv("JOB_SECS") ?? "0").to_i)
    File.write("runs/#{args["n"]}-end-#{UUID.v4()}", "")
  end
end
"#;

fn write(root: &Path, path: &str, body: &str) -> Outcome {
    let file = root.join(path);
    std::fs::create_dir_all(file.parent().ok_or("no parent")?)?;
    std::fs::write(file, body)?;
    Ok(())
}

fn app() -> Fallible<tempfile::TempDir> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    write(root, "config/routes.sl", ROUTES)?;
    write(root, "app/controllers/home_controller.sl", HOME)?;
    write(root, "app/controllers/chat_controller.sl", CHAT)?;
    write(root, "app/middleware/trace.sl", MIDDLEWARE)?;
    write(root, "app/views/home/visit.html.slv", "<h1>visit</h1>\n")?;
    write(root, "app/jobs/slow_job.sl", JOB)?;
    write(
        root,
        "app/services/slow_load.sl",
        "sleep((getenv(\"LOAD_SECS\") ?? \"0\").to_i)\n",
    )?;
    write(
        root,
        "app/models/logo.sl",
        "class Logo < Model\n  has_one_attached(\"pic\", {\"content_types\": \
         [\"image/svg+xml\", \"image/png\"]})\nend\n",
    )?;
    std::fs::create_dir_all(root.join("runs"))?;
    Ok(dir)
}

struct Process(std::process::Child, u16);

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Process {
    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.1)
    }

    #[cfg(unix)]
    fn signal(&self, signal: &str) -> Outcome {
        let sent = std::process::Command::new("kill")
            .args([signal, &self.0.id().to_string()])
            .status()?;
        assert!(sent.success(), "kill {signal}");
        Ok(())
    }
}

fn soli(root: &Path, args: &[&str], env: &[(&str, &str)]) -> std::process::Command {
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_soli"));
    command
        .args(args)
        .current_dir(root)
        .env("SOLI_HOST", "127.0.0.1")
        .env("SOLI_DB_ADAPTER", "sqlite")
        .env(
            "DATABASE_URL",
            format!("sqlite://{}/app.sqlite3", root.display()),
        )
        .env(
            "SOLI_SESSION_SECRET",
            "0123456789abcdef0123456789abcdef0123456789abcdef",
        )
        .envs(env.iter().copied());
    command
}

fn log_file(root: &Path) -> Fallible<std::fs::File> {
    Ok(std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(root.join("server.log"))?)
}

fn spawn(root: &Path, args: &[&str], env: &[(&str, &str)], port: u16) -> Fallible<Process> {
    let child = soli(root, args, env)
        .stdout(log_file(root)?)
        .stderr(log_file(root)?)
        .spawn()?;
    Ok(Process(child, port))
}

fn serve(root: &Path, env: &[(&str, &str)]) -> Fallible<Process> {
    let port = port_not_given_before()?;
    let given = port.to_string();
    let mut all = vec![("SOLI_JOB_WORKERS", "0")];
    all.extend_from_slice(env);
    let server = spawn(
        root,
        &["serve", ".", "--port", &given, "--workers", "8"],
        &all,
        port,
    )?;
    until(|| Ok(ureq::get(&server.url("/up")).call()?.status() == 200))?;
    Ok(server)
}

/// A port is never given twice: the next test could get it before the first
/// server binds it.
fn port_not_given_before() -> Fallible<u16> {
    use std::sync::Mutex;
    static GIVEN: Mutex<Vec<u16>> = Mutex::new(Vec::new());
    loop {
        let port = std::net::TcpListener::bind("127.0.0.1:0")?
            .local_addr()?
            .port();
        let mut given = GIVEN.lock().map_err(|e| e.to_string())?;
        if !given.contains(&port) {
            given.push(port);
            return Ok(port);
        }
    }
}

fn until(mut done: impl FnMut() -> Fallible<bool>) -> Outcome {
    let deadline = Instant::now() + Duration::from_secs(40);
    while Instant::now() < deadline {
        if done().unwrap_or(false) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Err("it did not happen in 40 s".into())
}

/// The answer whatever its status.
fn answered(result: Result<ureq::Response, ureq::Error>) -> Fallible<ureq::Response> {
    match result {
        Ok(answer) | Err(ureq::Error::Status(_, answer)) => Ok(answer),
        Err(e) => Err(e.into()),
    }
}

fn body(server: &Process, path: &str) -> Fallible<String> {
    Ok(answered(ureq::get(&server.url(path)).call())?.into_string()?)
}

// ---------- #1368: gzip bodies and the in-flight budget ----------

#[test]
fn concurrent_gzip_bodies_are_charged_for_what_they_inflate_to() -> Outcome {
    const INFLATED: usize = 2_900_000;
    let dir = app()?;
    // Room for one inflated body at a time; the eight are 3 KB each on the wire.
    let server = serve(
        dir.path(),
        &[
            ("SOLI_MAX_INFLIGHT_BODY_BYTES", "4500000"),
            ("SOLI_BODY_BUDGET_PER_IP_BYTES", "0"),
            ("SOLI_MAX_INFLATED_BODY_SIZE", "3000000"),
        ],
    )?;
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
    encoder.write_all(&vec![b'a'; INFLATED])?;
    let wire = encoder.finish()?;
    let url = server.url("/gz");
    let post = move |wire: Vec<u8>| -> Result<(u16, String), String> {
        let sent = ureq::post(&url)
            .set("Content-Encoding", "gzip")
            .set("Content-Type", "text/plain")
            .send_bytes(&wire);
        let answer = answered(sent).map_err(|e| e.to_string())?;
        let status = answer.status();
        Ok((status, answer.into_string().map_err(|e| e.to_string())?))
    };
    let posts: Vec<_> = (0..8)
        .map(|_| {
            let (post, wire) = (post.clone(), wire.clone());
            std::thread::spawn(move || post(wire))
        })
        .collect();
    let mut accepted = 0;
    let mut busy = 0;
    for one in posts {
        match one.join().map_err(|_| "a client panicked")?? {
            (200, body) => {
                assert!(body.contains(&INFLATED.to_string()), "{body}");
                accepted += 1;
            }
            (503, _) => busy += 1,
            other => return Err(format!("unexpected answer {other:?}").into()),
        }
    }
    assert!(
        accepted <= 2,
        "{accepted} accepted, {busy} refused: more was held than the budget"
    );
    // The budget is back once they are answered.
    assert_eq!(post(wire)?.0, 200);
    Ok(())
}

/// Eight bodies of two bytes, sent without a length, held at once: with 64 KiB
/// claimed for each until its answer, the third was refused under this share.
#[test]
fn small_chunked_bodies_do_not_fill_the_share_of_a_client() -> Outcome {
    let dir = app()?;
    let server = serve(dir.path(), &[("SOLI_BODY_BUDGET_PER_IP_BYTES", "131072")])?;
    let url = server.url("/gz");
    let posts: Vec<_> = (0..8)
        .map(|_| {
            let url = url.clone();
            std::thread::spawn(move || -> Result<(u16, String), String> {
                // A reader has no known length: ureq sends it chunked.
                let answer =
                    answered(ureq::post(&url).send(&b"ok"[..])).map_err(|e| e.to_string())?;
                let status = answer.status();
                Ok((status, answer.into_string().map_err(|e| e.to_string())?))
            })
        })
        .collect();
    for one in posts {
        let (status, body) = one.join().map_err(|_| "a client panicked")??;
        assert_eq!((status, body.as_str()), (200, r#"{"n":2}"#));
    }
    Ok(())
}

/// The docs read `req["query"]["page"]`: on a URL without a query it raised.
#[test]
fn the_query_of_a_url_without_one_is_an_empty_hash() -> Outcome {
    let dir = app()?;
    let server = serve(dir.path(), &[])?;
    assert_eq!(body(&server, "/query")?, "none none none none");
    assert_eq!(body(&server, "/query?page=2")?, "2 2 none 2");
    Ok(())
}

// ---------- one network runtime per worker ----------

/// The threads of the network runtimes of a server.
#[cfg(target_os = "linux")]
fn net_threads(server: &Process) -> Fallible<usize> {
    let mut count = 0;
    for task in std::fs::read_dir(format!("/proc/{}/task", server.0.id()))? {
        let name = std::fs::read_to_string(task?.path().join("comm"));
        count += usize::from(name.is_ok_and(|name| name.trim() == "soli-net"));
    }
    Ok(count)
}

#[cfg(target_os = "linux")]
#[test]
fn connections_are_spread_over_one_runtime_per_worker() -> Outcome {
    let dir = app()?;
    // Not the workers' own runtimes, which have no threads.
    let server = serve(dir.path(), &[("SOLI_WORKER_IO", "0")])?;
    assert!(net_threads(&server)? >= 8);
    let clients: Vec<_> = (0..32)
        .map(|n| {
            let url = server.url(&format!("/query?page={n}"));
            std::thread::spawn(move || -> Result<(), String> {
                let agent = ureq::agent();
                for _ in 0..20 {
                    let answer = agent.get(&url).call().map_err(|e| e.to_string())?;
                    let body = answer.into_string().map_err(|e| e.to_string())?;
                    assert_eq!(body, format!("{n} {n} none {n}"));
                }
                Ok(())
            })
        })
        .collect();
    for client in clients {
        client.join().map_err(|_| "a client panicked")??;
    }

    let alone = serve(dir.path(), &[("SOLI_NET_RUNTIMES", "1")])?;
    assert_eq!(net_threads(&alone)?, 0);
    assert_eq!(body(&alone, "/up")?, "ready");
    Ok(())
}

/// Listeners that share a port would take in those of a second server too.
#[test]
fn a_second_server_is_refused_the_port_of_the_first() -> Outcome {
    let dir = app()?;
    let server = serve(dir.path(), &[])?;
    let port = server.1.to_string();
    let second = soli(
        dir.path(),
        &[
            "serve",
            ".",
            "--port",
            &port,
            "--strict-port",
            "--workers",
            "8",
        ],
        &[("SOLI_JOB_WORKERS", "0")],
    )
    .output()?;
    assert!(!second.status.success());
    let said = String::from_utf8_lossy(&second.stderr);
    assert!(said.contains("already in use"), "{said}");
    Ok(())
}

// ---------- #1382 and the WebSocket path parameters ----------

type Socket = tungstenite::WebSocket<tungstenite::stream::MaybeTlsStream<std::net::TcpStream>>;

fn socket(server: &Process, path: &str) -> Fallible<Socket> {
    let (socket, _) = tungstenite::connect(format!("ws://127.0.0.1:{}{path}", server.1))?;
    if let tungstenite::stream::MaybeTlsStream::Plain(stream) = socket.get_ref() {
        stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    }
    Ok(socket)
}

#[test]
fn a_client_that_stops_reading_does_not_hold_the_broadcasts_of_a_room() -> Outcome {
    let dir = app()?;
    let server = serve(dir.path(), &[("SOLI_WS_SLOW_CLIENT_SECS", "1")])?;
    let stalled = socket(&server, "/ws/chat")?;
    let mut reading = socket(&server, "/ws/chat")?;
    until(|| Ok(body(&server, "/clients")? == "2"))?;
    std::thread::sleep(Duration::from_millis(300));

    let filler = "x".repeat(60_000);
    // More than the kernel buffers and the connection's queue hold together.
    for n in 0..400 {
        let message = format!("{n} {filler}");
        reading.send(tungstenite::Message::Text(message.clone()))?;
        let got = reading
            .read()
            .map_err(|e| format!("broadcast {n} never came: {e}"))?;
        assert!(
            got.to_text()? == message,
            "broadcast {n} lost or out of order"
        );
        std::thread::sleep(Duration::from_millis(12));
    }
    // The one that does not read is let go of, and does not count any more.
    until(|| Ok(body(&server, "/clients")? == "1"))?;
    drop(stalled);
    Ok(())
}

#[test]
fn a_websocket_route_takes_path_parameters() -> Outcome {
    let dir = app()?;
    let server = serve(dir.path(), &[])?;
    let mut room = socket(&server, "/ws/room/7?room_id=8&tab=2")?;
    // The route's parameter wins over a query one of the same name.
    assert_eq!(room.read()?.to_text()?, "room 7 8 2");
    // A path written out wins over a pattern, declared first or not.
    let mut lobby = socket(&server, "/ws/room/lobby")?;
    assert_eq!(lobby.read()?.to_text()?, "the lobby");
    assert!(socket(&server, "/ws/room/7/more").is_err());
    Ok(())
}

// ---------- order and bytes, on sockets and in bodies ----------

/// One socket's messages ran on several workers at once, and the replies came
/// back in whichever order the handlers finished.
#[test]
fn the_messages_of_a_socket_are_answered_in_order() -> Outcome {
    let dir = app()?;
    let server = serve(dir.path(), &[("SOLI_WS_MAX_MESSAGES_PER_SEC", "0")])?;
    let mut echo = socket(&server, "/ws/echo")?;
    let mut other = socket(&server, "/ws/echo")?;
    for n in 0..200 {
        echo.send(tungstenite::Message::text(n.to_string()))?;
    }
    // The slow message holds up its own socket only.
    let started = Instant::now();
    other.send(tungstenite::Message::text("quick"))?;
    assert_eq!(other.read()?.to_text()?, "quick");
    assert!(
        started.elapsed() < Duration::from_millis(150),
        "waited {:?} behind another socket",
        started.elapsed()
    );
    for n in 0..200 {
        assert_eq!(echo.read()?.to_text()?, n.to_string());
    }
    Ok(())
}

#[test]
fn what_a_handler_sends_arrives_in_the_order_it_was_sent() -> Outcome {
    let dir = app()?;
    let server = serve(dir.path(), &[])?;
    let mut burst = socket(&server, "/ws/burst")?;
    for _ in 0..5 {
        burst.send(tungstenite::Message::text("go"))?;
        for n in 0..50 {
            assert_eq!(burst.read()?.to_text()?, format!("sent {n}"));
        }
        for n in 0..50 {
            assert_eq!(burst.read()?.to_text()?, format!("room {n}"));
        }
        assert_eq!(
            burst.read()?,
            tungstenite::Message::Binary(vec![0, 159, 255])
        );
    }

    // Each message finds the joins and leaves of the ones before it done.
    let mut rooms = socket(&server, "/ws/rooms")?;
    for n in 0..50 {
        for message in [
            format!("+room {n}"),
            format!("in {n}"),
            format!("-room {n}"),
        ] {
            rooms.send(tungstenite::Message::text(message))?;
        }
        rooms.send(tungstenite::Message::text("to nobody"))?;
    }
    for n in 0..50 {
        assert_eq!(rooms.read()?.to_text()?, format!("in {n}"));
    }
    Ok(())
}

#[test]
fn a_binary_message_reaches_the_handler_and_comes_back_binary() -> Outcome {
    let dir = app()?;
    let server = serve(dir.path(), &[])?;
    let mut echo = socket(&server, "/ws/echo")?;
    let every_byte: Vec<u8> = (0..=255).collect();
    // The last one is valid UTF-8, and a binary message all the same.
    for sent in [every_byte, Vec::new(), b"plain".to_vec()] {
        echo.send(tungstenite::Message::Binary(sent.clone()))?;
        assert_eq!(echo.read()?, tungstenite::Message::Binary(sent));
    }
    Ok(())
}

#[test]
fn raw_body_gives_the_request_back_byte_for_byte() -> Outcome {
    let dir = app()?;
    let server = serve(dir.path(), &[])?;
    let every_byte: Vec<u8> = (0..=255).cycle().take(100_000).collect();
    for sent in [&every_byte[..], "déjà".as_bytes(), b"{\"a\": 1}", b""] {
        let answer = ureq::post(&server.url("/raw"))
            .set("Content-Type", "application/octet-stream")
            .send_bytes(sent)?;
        let content_type = answer.header("content-type").map(str::to_string);
        let mut got = Vec::new();
        answer.into_reader().read_to_end(&mut got)?;
        assert!(
            got == sent,
            "{} bytes came back as {}",
            sent.len(),
            got.len()
        );
        if !sent.is_empty() {
            assert_eq!(content_type.as_deref(), Some("application/octet-stream"));
        }
    }

    let form = "--b\r\nContent-Disposition: form-data; name=\"a\"\r\n\r\n1\r\n--b--\r\n";
    let answer = ureq::post(&server.url("/raw"))
        .set("Content-Type", "multipart/form-data; boundary=b")
        .send_string(form)?;
    assert_eq!(answer.into_string()?, "read as files");
    Ok(())
}

/// Not decoded and encoded again: `%2B` and `%2b` are the same text, and not
/// the same bytes under a signature.
#[test]
fn raw_query_gives_the_query_back_as_it_was_sent() -> Outcome {
    let dir = app()?;
    let server = serve(dir.path(), &[])?;
    for sent in ["a=%2B&b=%2b&c=+&&d", "a=1&a=2", "%C3%A9=%c3%a9"] {
        assert_eq!(body(&server, &format!("/sent-query?{sent}"))?, sent);
        // Whichever worker answers, it does not read the one before.
        assert_eq!(body(&server, "/sent-query")?, "none");
    }
    Ok(())
}

// ---------- #1383: middleware order ----------

#[test]
fn scoped_middleware_keeps_its_order_and_runs_once() -> Outcome {
    let dir = app()?;
    let server = serve(dir.path(), &[])?;
    assert_eq!(body(&server, "/trace")?, "regular late ");
    assert_eq!(body(&server, "/scoped")?, "auth regular late ");
    assert_eq!(body(&server, "/twice")?, "regular late ");
    Ok(())
}

// ---------- #1381: jobs ----------

fn runs(root: &Path, kind: &str) -> Fallible<Vec<String>> {
    let mut names = Vec::new();
    for entry in std::fs::read_dir(root.join("runs"))? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        if name.contains(kind) {
            names.push(name);
        }
    }
    names.sort();
    Ok(names)
}

fn enqueue(root: &Path, count: usize) -> Outcome {
    let server = serve(root, &[])?;
    assert_eq!(body(&server, &format!("/enqueue?n={count}"))?, "ok");
    Ok(())
}

fn jobs_in(root: &Path, state: &str) -> Fallible<usize> {
    let output = soli(root, &["jobs", "list", "--state", state], &[]).output()?;
    let said = String::from_utf8(output.stdout)?;
    Ok(said.lines().filter(|l| l.contains("SlowJob")).count())
}

#[cfg(unix)]
#[test]
fn a_worker_still_loading_claims_no_more_than_its_slots() -> Outcome {
    let dir = app()?;
    let root = dir.path();
    enqueue(root, 12)?;
    let _worker = spawn(
        root,
        &["jobs", "--workers", "2"],
        &[("LOAD_SECS", "6"), ("SOLI_JOBS_POLL_MS", "100")],
        0,
    )?;
    until(|| Ok(jobs_in(root, "running")? > 0))?;
    // Many polls later, none has started: the pool is loading.
    std::thread::sleep(Duration::from_secs(2));
    assert!(runs(root, "start")?.is_empty(), "the load was not slow");
    assert_eq!(jobs_in(root, "running")?, 2);
    until(|| Ok(runs(root, "end")?.len() == 12))?;
    Ok(())
}

#[cfg(unix)]
#[test]
fn a_job_taken_back_while_it_waited_for_the_pool_is_not_run_again() -> Outcome {
    let dir = app()?;
    let root = dir.path();
    enqueue(root, 2)?;
    let lease = [("SOLI_JOBS_LEASE_SECS", "5"), ("SOLI_JOBS_POLL_MS", "100")];
    let mut slow = vec![("LOAD_SECS", "9")];
    slow.extend_from_slice(&lease);
    let frozen = spawn(root, &["jobs", "--workers", "2"], &slow, 0)?;
    until(|| Ok(jobs_in(root, "running")? == 2))?;
    frozen.signal("-STOP")?;
    let _second = spawn(root, &["jobs", "--workers", "2"], &lease, 0)?;
    until(|| Ok(runs(root, "end")?.len() == 2))?;
    frozen.signal("-CONT")?;
    std::thread::sleep(Duration::from_secs(8));
    let ran = runs(root, "start")?;
    assert_eq!(ran.len(), 2, "a job ran twice: {ran:?}");
    let log = std::fs::read_to_string(root.join("server.log"))?;
    assert!(log.contains("not run here"), "{log}");
    Ok(())
}

#[cfg(unix)]
#[test]
fn soli_jobs_finishes_what_it_runs_before_it_stops() -> Outcome {
    let dir = app()?;
    let root = dir.path();
    enqueue(root, 1)?;
    let mut worker = spawn(
        root,
        &["jobs", "--workers", "1"],
        &[("JOB_SECS", "4"), ("SOLI_JOBS_POLL_MS", "100")],
        0,
    )?;
    until(|| Ok(runs(root, "start")?.len() == 1))?;
    worker.signal("-TERM")?;
    let status = worker.0.wait()?;
    assert!(status.success(), "{status}");
    let log = std::fs::read_to_string(root.join("server.log"))?;
    let ended = runs(root, "end")?.len();
    assert_eq!(ended, 1, "the running job was cut: {log}");
    assert_eq!(jobs_in(root, "done")?, 1, "its outcome was not recorded");
    Ok(())
}

// ---------- #1385: attachments ----------

const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";

fn attach(server: &Process, name: &str, content_type: &str, bytes: &[u8]) -> Fallible<String> {
    let id = body(server, "/mklogo")?;
    let mut form = format!(
        "--edge\r\nContent-Disposition: form-data; name=\"pic\"; filename=\"{name}\"\r\n\
         Content-Type: {content_type}\r\n\r\n"
    )
    .into_bytes();
    form.extend_from_slice(bytes);
    form.extend_from_slice(b"\r\n--edge--\r\n");
    let path = format!("/logos/{id}/pic");
    let answer = answered(
        ureq::post(&server.url(&path))
            .set("Content-Type", "multipart/form-data; boundary=edge")
            .send_bytes(&form),
    )?;
    assert_eq!(answer.status(), 204, "{}", answer.into_string()?);
    Ok(path)
}

#[test]
fn an_svg_downloads_with_transform_parameters_too() -> Outcome {
    let dir = app()?;
    let server = serve(dir.path(), &[])?;
    let svg = b"<svg xmlns=\"http://www.w3.org/2000/svg\"><script>alert(1)</script></svg>";
    let path = attach(&server, "a.svg", "image/svg+xml", svg)?;
    for query in ["", "?w=1", "?fmt=png", "?gray=1&q=50"] {
        let answer = answered(ureq::get(&server.url(&format!("{path}{query}"))).call())?;
        assert_eq!(answer.status(), 200, "{query}");
        assert_eq!(
            answer.header("content-disposition"),
            Some("attachment"),
            "{query}"
        );
    }
    // Bytes that are no image, under an image's type: the transform fails and
    // the original goes out, typed and disposed of as it is without one.
    let path = attach(&server, "a.png", "image/png", b"not an image")?;
    let answer = answered(ureq::get(&server.url(&format!("{path}?w=1"))).call())?;
    assert_eq!(answer.header("content-disposition"), Some("inline"));
    Ok(())
}

#[test]
fn a_transformed_attachment_is_private_unless_the_operator_says_otherwise() -> Outcome {
    use base64::Engine;
    let png = base64::engine::general_purpose::STANDARD.decode(PNG)?;
    let dir = app()?;
    for (env, expected) in [
        (&[][..], "private, max-age=86400"),
        (
            &[("SOLI_ATTACHMENTS_PUBLIC_CACHE", "1")][..],
            "public, max-age=86400",
        ),
    ] {
        let server = serve(dir.path(), env)?;
        let path = attach(&server, "a.png", "image/png", &png)?;
        let answer = answered(ureq::get(&server.url(&format!("{path}?w=1"))).call())?;
        assert_eq!(answer.status(), 200);
        assert_eq!(answer.header("cache-control"), Some(expected));
        assert_eq!(answer.header("content-disposition"), Some("inline"));
    }
    Ok(())
}

// ---------- #1385: responses ----------

#[test]
fn a_304_keeps_the_cookies_the_action_set() -> Outcome {
    let dir = app()?;
    let server = serve(dir.path(), &[("SOLI_SESSION_DRIVER", "cookie")])?;
    let first = answered(ureq::get(&server.url("/visit")).call())?;
    let etag = first.header("etag").ok_or("no ETag")?.to_string();
    let names = |answer: &ureq::Response| -> Vec<String> {
        answer
            .all("set-cookie")
            .iter()
            .filter_map(|c| c.split('=').next().map(str::to_string))
            .collect()
    };
    let set = names(&first);
    assert!(set.len() >= 2, "{set:?}");
    let again = answered(
        ureq::get(&server.url("/visit"))
            .set("If-None-Match", &etag)
            .call(),
    )?;
    assert_eq!(again.status(), 304);
    assert_eq!(names(&again), set);
    Ok(())
}

#[test]
fn a_before_action_that_raises_is_logged_and_not_shown() -> Outcome {
    let dir = app()?;
    let server = serve(dir.path(), &[])?;
    let answer = answered(ureq::get(&server.url("/boom")).call())?;
    assert_eq!(answer.status(), 500);
    let page = answer.into_string()?;
    assert!(!page.contains("secret-dsn"), "{page}");
    until(|| Ok(std::fs::read_to_string(dir.path().join("server.log"))?.contains("secret-dsn")))?;
    Ok(())
}

#[test]
fn http2_requests_have_their_cookies_and_their_host() -> Outcome {
    let dir = app()?;
    let server = serve(dir.path(), &[])?;
    let login = answered(ureq::get(&server.url("/login")).call())?;
    let session = login
        .all("set-cookie")
        .iter()
        .find(|c| c.contains("session_id="))
        .and_then(|c| c.split(';').next())
        .ok_or("no session cookie")?
        .to_string();
    let runtime = tokio::runtime::Runtime::new()?;
    runtime.block_on(async {
        let client = reqwest::Client::builder()
            .http2_prior_knowledge()
            .no_proxy()
            .build()?;
        // One field per cookie, as an HTTP/2 client may send them.
        for request in [
            client.get(server.url("/me")),
            client
                .post(server.url("/post"))
                .header("Origin", server.url("")),
        ] {
            let answer = request
                .header("Cookie", "theme=dark")
                .header("Cookie", &session)
                .send()
                .await?;
            assert_eq!(answer.version(), reqwest::Version::HTTP_2);
            let status = answer.status();
            let text = answer.text().await?;
            assert_eq!(status, 200, "{text}");
            assert_eq!(text, "user=alice theme=dark");
        }
        Ok(())
    })
}

/// A socket is refused its upgrade, not left hanging, on a path no route has.
#[test]
fn an_unknown_websocket_path_is_a_404() -> Outcome {
    let dir = app()?;
    let server = serve(dir.path(), &[])?;
    let mut stream = std::net::TcpStream::connect(("127.0.0.1", server.1))?;
    write!(
        stream,
        "GET /ws/nothing HTTP/1.1\r\nHost: 127.0.0.1\r\nUpgrade: websocket\r\n\
         Connection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
         Sec-WebSocket-Version: 13\r\n\r\n"
    )?;
    let mut head = [0u8; 12];
    stream.read_exact(&mut head)?;
    assert_eq!(&head, b"HTTP/1.1 404");
    Ok(())
}

// ---------- HTTPS in `soli serve` ----------

/// A certificate for localhost and its key, made by the `openssl` command.
fn certificate(root: &Path, name: &str) -> Fallible<(String, String)> {
    let path = |ext: &str| root.join(format!("{name}.{ext}")).display().to_string();
    let (cert, key) = (path("crt"), path("key"));
    let made = std::process::Command::new("openssl")
        .args(["req", "-x509", "-newkey", "ec", "-pkeyopt"])
        .args(["ec_paramgen_curve:P-256", "-nodes", "-days", "2"])
        .args(["-subj", &format!("/CN={name}"), "-addext"])
        .args(["subjectAltName=DNS:localhost", "-addext"])
        .args(["basicConstraints=critical,CA:FALSE"])
        .args(["-keyout", &key, "-out", &cert])
        .output()?;
    if !made.status.success() {
        return Err(String::from_utf8_lossy(&made.stderr).into());
    }
    Ok((cert, key))
}

/// `curl` with that certificate as the only one it trusts: a server that
/// answers with another one fails the call.
fn curl(port: u16, cert: &str, path: &str, more: &[&str]) -> Fallible<String> {
    let answered = std::process::Command::new("curl")
        .args(["-sS", "--max-time", "10", "--cacert", cert])
        .args(["--resolve", &format!("localhost:{port}:127.0.0.1")])
        .args(more)
        .arg(format!("https://localhost:{port}{path}"))
        .output()?;
    if !answered.status.success() {
        return Err(String::from_utf8_lossy(&answered.stderr).into());
    }
    Ok(String::from_utf8_lossy(&answered.stdout).into_owned())
}

#[test]
fn https_has_a_port_of_its_own_beside_plain_http() -> Outcome {
    let dir = app()?;
    let (cert, key) = certificate(dir.path(), "first")?;
    let https = port_not_given_before()?;
    let port = https.to_string();
    let server = serve(
        dir.path(),
        &[
            ("SOLI_TLS_CERT", &cert),
            ("SOLI_TLS_KEY", &key),
            ("SOLI_TLS_PORT", &port),
        ],
    )?;
    assert_eq!(body(&server, "/up")?, "ready");
    for version in ["--http1.1", "--http2"] {
        let seen = curl(
            https,
            &cert,
            "/up",
            &[version, "-w", " %{http_version} %{ssl_verify_result}"],
        )?;
        let expected = if version == "--http2" { "2" } else { "1.1" };
        assert_eq!(seen, format!("ready {expected} 0"));
    }

    // A session cookie is Secure where the connection is.
    let secure = curl(https, &cert, "/login", &["-o", "/dev/null", "-D", "-"])?;
    assert!(secure.to_lowercase().contains("; secure"), "{secure}");
    let plain = answered(ureq::get(&server.url("/login")).call())?;
    let cookie = plain.header("set-cookie").unwrap_or_default();
    assert!(!cookie.to_lowercase().contains("; secure"), "{cookie}");

    // The http page of the same host is another origin.
    let status = |scheme: &str| {
        let origin = format!("Origin: {scheme}://localhost:{https}");
        let more = ["-X", "POST", "-H", &origin, "-o", "/dev/null", "-w"];
        curl(
            https,
            &cert,
            "/post",
            &[&more[..], &["%{http_code}"]].concat(),
        )
    };
    assert_eq!(status("https")?, "200");
    assert_eq!(status("http")?, "403");

    // A connection that never starts its handshake holds nobody up.
    let _silent = std::net::TcpStream::connect(("127.0.0.1", https))?;
    assert_eq!(curl(https, &cert, "/up", &[])?, "ready");
    Ok(())
}

/// `curl` over plain HTTP.
fn plain(port: u16, path: &str, more: &[&str]) -> Fallible<String> {
    let answered = std::process::Command::new("curl")
        .args(["-sS", "--max-time", "10"])
        .args(more)
        .arg(format!("http://127.0.0.1:{port}{path}"))
        .output()?;
    if !answered.status.success() {
        return Err(String::from_utf8_lossy(&answered.stderr).into());
    }
    Ok(String::from_utf8_lossy(&answered.stdout).into_owned())
}

#[test]
fn a_server_answers_on_every_port_it_is_given() -> Outcome {
    let dir = app()?;
    let (cert, key) = certificate(dir.path(), "first")?;
    let https = [port_not_given_before()?, port_not_given_before()?];
    let http = [port_not_given_before()?, port_not_given_before()?];
    let both = |ports: [u16; 2]| format!("{},{}", ports[0], ports[1]);
    let server = serve(
        dir.path(),
        &[
            ("SOLI_TLS_CERT", &cert),
            ("SOLI_TLS_KEY", &key),
            ("SOLI_TLS_PORT", &both(https)),
            ("SOLI_HTTP_PORTS", &both(http)),
        ],
    )?;
    assert_eq!(body(&server, "/up")?, "ready");
    for port in https {
        assert_eq!(curl(port, &cert, "/up", &["--http2"])?, "ready");
    }
    for port in http {
        assert_eq!(plain(port, "/up", &[])?, "ready");
        // HTTP/2 without TLS, for a client that knows the server speaks it.
        let h2 = ["--http2-prior-knowledge", "-w", " %{http_version}"];
        assert_eq!(plain(port, "/up", &h2)?, "ready 2");
    }
    Ok(())
}

#[test]
fn a_port_beside_the_others_is_plain_when_the_servers_own_is_https() -> Outcome {
    let dir = app()?;
    let (cert, key) = certificate(dir.path(), "first")?;
    let (port, http) = (port_not_given_before()?, port_not_given_before()?);
    let _server = spawn(
        dir.path(),
        &["serve", ".", "--port", &port.to_string(), "--workers", "2"],
        &[
            ("SOLI_JOB_WORKERS", "0"),
            ("SOLI_TLS_CERT", &cert),
            ("SOLI_TLS_KEY", &key),
            ("SOLI_HTTP_PORTS", &http.to_string()),
        ],
        port,
    )?;
    until(|| Ok(curl(port, &cert, "/up", &[]).is_ok_and(|up| up == "ready")))?;
    assert_eq!(plain(http, "/up", &[])?, "ready");
    Ok(())
}

/// A TLS connection that trusts `cert` alone and offers `protocols`.
fn tls_stream(
    port: u16,
    cert: &str,
    protocols: &[&str],
) -> Fallible<rustls::StreamOwned<rustls::ClientConnection, std::net::TcpStream>> {
    use rustls_pki_types::pem::PemObject;
    let mut roots = rustls::RootCertStore::empty();
    roots.add(rustls_pki_types::CertificateDer::from_pem_file(cert)?)?;
    let provider = std::sync::Arc::new(rustls::crypto::ring::default_provider());
    let mut config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_no_client_auth();
    config.alpn_protocols = protocols.iter().map(|p| p.as_bytes().to_vec()).collect();
    let mut stream = std::net::TcpStream::connect(("127.0.0.1", port))?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut tls = rustls::ClientConnection::new(config.into(), "localhost".try_into()?)?;
    tls.complete_io(&mut stream)?;
    Ok(rustls::StreamOwned::new(tls, stream))
}

#[test]
fn a_websocket_and_the_client_protocols_over_https() -> Outcome {
    let dir = app()?;
    let (cert, key) = certificate(dir.path(), "first")?;
    let https = port_not_given_before()?;
    let _server = serve(
        dir.path(),
        &[
            ("SOLI_TLS_CERT", &cert),
            ("SOLI_TLS_KEY", &key),
            ("SOLI_TLS_PORT", &https.to_string()),
        ],
    )?;
    // The protocol answered is one that was offered, or none.
    for (offered, chosen) in [
        (&["http/1.1"][..], Some(&b"http/1.1"[..])),
        (&["h2", "http/1.1"], Some(b"h2")),
        (&[], None),
    ] {
        let stream = tls_stream(https, &cert, offered)?;
        assert_eq!(stream.conn.alpn_protocol(), chosen, "{offered:?}");
        assert_eq!(
            stream.conn.protocol_version(),
            Some(rustls::ProtocolVersion::TLSv1_3)
        );
    }

    let stream = tls_stream(https, &cert, &["http/1.1"])?;
    let (mut echo, _) = tungstenite::client(format!("wss://localhost:{https}/ws/echo"), stream)
        .map_err(|e| e.to_string())?;
    let sent: Vec<u8> = (0..=255).cycle().take(100_000).collect();
    echo.send(tungstenite::Message::Binary(sent.clone()))?;
    assert_eq!(echo.read()?, tungstenite::Message::Binary(sent));
    Ok(())
}

#[test]
fn a_renewed_certificate_is_served_without_a_restart() -> Outcome {
    let dir = app()?;
    let (cert, key) = certificate(dir.path(), "first")?;
    let port = port_not_given_before()?;
    // With no port of its own, HTTPS has the server's.
    let _server = spawn(
        dir.path(),
        &["serve", ".", "--port", &port.to_string(), "--workers", "2"],
        &[
            ("SOLI_JOB_WORKERS", "0"),
            ("SOLI_TLS_CERT", &cert),
            ("SOLI_TLS_KEY", &key),
        ],
        port,
    )?;
    until(|| Ok(curl(port, &cert, "/up", &[]).is_ok_and(|up| up == "ready")))?;

    let (renewed, renewed_key) = certificate(dir.path(), "second")?;
    // The certificate is written first: that pair does not match, and the
    // former one goes on being served.
    std::fs::copy(&renewed, &cert)?;
    std::thread::sleep(Duration::from_secs(1));
    std::fs::copy(&renewed_key, &key)?;
    until(|| Ok(curl(port, &renewed, "/up", &[]).is_ok_and(|up| up == "ready")))?;
    Ok(())
}

#[test]
fn a_server_that_cannot_do_the_https_it_was_asked_for_does_not_start() -> Outcome {
    let dir = app()?;
    let (cert, _) = certificate(dir.path(), "first")?;
    let (_, other_key) = certificate(dir.path(), "second")?;
    let port = port_not_given_before()?.to_string();
    let refused = |env: &[(&str, &str)]| -> Fallible<String> {
        let ended = soli(dir.path(), &["serve", ".", "--port", &port], env).output()?;
        assert!(!ended.status.success(), "it started with {env:?}");
        Ok(String::from_utf8_lossy(&ended.stderr).into_owned())
    };
    let half = refused(&[("SOLI_TLS_CERT", &cert)])?;
    assert!(
        half.contains("both SOLI_TLS_CERT and SOLI_TLS_KEY"),
        "{half}"
    );
    let mismatched = refused(&[("SOLI_TLS_CERT", &cert), ("SOLI_TLS_KEY", &other_key)])?;
    assert!(mismatched.contains("not a usable pair"), "{mismatched}");
    let not_a_port = refused(&[("SOLI_HTTP_PORTS", "8080;8082")])?;
    assert!(not_a_port.contains("SOLI_HTTP_PORTS"), "{not_a_port}");
    let taken = std::net::TcpListener::bind("127.0.0.1:0")?;
    let taken = taken.local_addr()?.port().to_string();
    let refused = refused(&[("SOLI_HTTP_PORTS", &taken)])?;
    assert!(refused.contains(&taken), "{refused}");
    Ok(())
}

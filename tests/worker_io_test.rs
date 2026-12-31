//! `SOLI_WORKER_IO=1`: each worker reads connections of its own. What a slow
//! action must not do to the other connections of its worker, checked on a
//! served application. The rest of the server is checked in this mode by the
//! other served suites, which CI runs a second time with the variable set.
#![cfg(target_os = "linux")]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

type Fallible<T> = Result<T, Box<dyn std::error::Error>>;
type Outcome = Fallible<()>;

const ROUTES: &str = r#"
get("/ping", "home#ping")
get("/busy", "home#busy")
get("/long", "home#long")
post("/size", "home#size")
websocket("/ws", "talk#handle")
"#;

const TALK: &str = r##"# ws /ws
def handle(event)
  return {} if event["type"] != "message"

  id = event["connection_id"]
  words = event["message"].split(" ")
  case words[0]
  when "join"
    return {"join": "room", "send": "joined"}
  when "room"
    return {"broadcast_room": words[1]}
  when "busy"
    finish = clock() + words[1].to_f
    turns = 0
    while clock() < finish
      turns += 1
    end
    return {"send": "done"}
  when "burst"
    (1..words[1].to_i).each { |i| ws_send(id, "#{i}") }
    return {"send": "end"}
  when "both"
    ws_send(id, "#{words[1]} first")
    return {"send": "#{words[1]} second"}
  end
  {"send": event["message"]}
end
"##;

const HOME: &str = r#"class HomeController < Controller
  # GET /ping
  def ping
    render_text("ok")
  end

  # GET /busy
  def busy
    finish = clock() + (params["secs"] ?? "1").to_f
    turns = 0
    while clock() < finish
      turns += 1
    end
    render_text("done")
  end

  # GET /long
  def long
    render_text((1..60000).map { |i| "line #{i} of #{params["n"]}" }.join("\n"))
  end

  # POST /size
  def size
    render_text(str(raw_body().length))
  end
end
"#;

struct Server {
    process: std::process::Child,
    port: u16,
    dir: tempfile::TempDir,
}

impl Drop for Server {
    fn drop(&mut self) {
        // ignored: it may have ended by itself
        let _ = self.process.kill();
        let _ = self.process.wait(); // ignored: same
    }
}

impl Server {
    fn start(workers: usize, env: &[(&str, &str)]) -> Fallible<Self> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        for (path, body) in [
            ("config/routes.sl", ROUTES),
            ("app/controllers/home_controller.sl", HOME),
            ("app/controllers/talk_controller.sl", TALK),
        ] {
            let file = root.join(path);
            std::fs::create_dir_all(file.parent().ok_or("no parent")?)?;
            std::fs::write(file, body)?;
        }
        let port = port_not_given_before()?;
        let log = std::fs::File::create(root.join("server.log"))?;
        let process = std::process::Command::new(env!("CARGO_BIN_EXE_soli"))
            .args(["serve", ".", "--port", &port.to_string()])
            .args(["--workers", &workers.to_string()])
            .current_dir(root)
            .env("SOLI_HOST", "127.0.0.1")
            .env("SOLI_DB_ADAPTER", "sqlite")
            .env("DATABASE_URL", "sqlite://app.sqlite3")
            .env("SOLI_JOB_WORKERS", "0")
            .env("SOLI_WORKER_IO", "1")
            .envs(env.iter().copied())
            .stderr(log.try_clone()?)
            .stdout(log)
            .spawn()?;
        let server = Self { process, port, dir };
        let deadline = Instant::now() + Duration::from_secs(40);
        while !ureq::get(&server.url("/ping"))
            .call()
            .is_ok_and(|r| r.status() == 200)
        {
            assert!(Instant::now() < deadline, "{}", server.log()?);
            std::thread::sleep(Duration::from_millis(50));
        }
        Ok(server)
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    fn log(&self) -> Fallible<String> {
        Ok(std::fs::read_to_string(self.dir.path().join("server.log"))?)
    }

    /// Clock ticks of processor time since it started.
    fn processor_time(&self) -> Fallible<u64> {
        let stat = std::fs::read_to_string(format!("/proc/{}/stat", self.process.id()))?;
        let after_name = stat.rsplit(')').next().ok_or("no name")?;
        let fields: Vec<&str> = after_name.split_whitespace().collect();
        Ok(fields[11].parse::<u64>()? + fields[12].parse::<u64>()?)
    }
}

type Socket = tungstenite::WebSocket<tungstenite::stream::MaybeTlsStream<TcpStream>>;

/// `count` WebSockets, each of which has had an answer.
fn sockets(server: &Server, count: usize) -> Fallible<Vec<Socket>> {
    let mut open = Vec::new();
    for _ in 0..count {
        let url = format!("ws://127.0.0.1:{}/ws", server.port);
        let (mut socket, _) = tungstenite::connect(url)?;
        if let tungstenite::stream::MaybeTlsStream::Plain(stream) = socket.get_ref() {
            stream.set_read_timeout(Some(Duration::from_secs(20)))?;
        }
        say(&mut socket, "hello")?;
        assert_eq!(hear(&mut socket)?, "hello");
        open.push(socket);
    }
    Ok(open)
}

fn say(socket: &mut Socket, text: &str) -> Outcome {
    Ok(socket.send(tungstenite::Message::text(text))?)
}

fn hear(socket: &mut Socket) -> Fallible<String> {
    loop {
        match socket.read()? {
            tungstenite::Message::Text(text) => return Ok(text.to_string()),
            tungstenite::Message::Ping(_) => {}
            other => return Err(format!("not a text: {other:?}").into()),
        }
    }
}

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

/// A connection that stays with the worker that accepted it.
struct Connection(BufReader<TcpStream>);

impl Connection {
    fn open(server: &Server) -> Fallible<Self> {
        let stream = TcpStream::connect(("127.0.0.1", server.port))?;
        stream.set_read_timeout(Some(Duration::from_secs(20)))?;
        Ok(Self(BufReader::new(stream)))
    }

    fn ask(&mut self, path: &str) -> Outcome {
        let request =
            format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAccept-Encoding: gzip\r\n\r\n");
        Ok(self.0.get_mut().write_all(request.as_bytes())?)
    }

    fn answer(&mut self) -> Fallible<String> {
        Ok(String::from_utf8(self.head_and_body()?.1)?)
    }

    fn head_and_body(&mut self) -> Fallible<(String, Vec<u8>)> {
        let mut head = String::new();
        while !head.ends_with("\r\n\r\n") {
            assert!(self.0.read_line(&mut head)? > 0, "closed after {head:?}");
        }
        let head = head.to_ascii_lowercase();
        let length = head
            .lines()
            .find_map(|line| line.strip_prefix("content-length: "))
            .ok_or("no length")?;
        let mut body = vec![0; length.parse()?];
        self.0.read_exact(&mut body)?;
        Ok((head, body))
    }
}

/// `count` connections, each of which has had an answer.
fn connections(server: &Server, count: usize) -> Fallible<Vec<Connection>> {
    let mut open = Vec::new();
    for _ in 0..count {
        let mut connection = Connection::open(server)?;
        connection.ask("/ping")?;
        assert_eq!(connection.answer()?, "ok");
        open.push(connection);
    }
    Ok(open)
}

/// Two workers and forty connections: whichever worker computes, it has others.
#[test]
fn an_action_that_computes_holds_up_no_other_connection() -> Outcome {
    let server = Server::start(2, &[])?;
    let mut others = connections(&server, 40)?;
    let mut slow = Connection::open(&server)?;
    let started = Instant::now();
    slow.ask("/busy")?;
    for round in 0..5 {
        // At once, so that some of them wait behind the slow one.
        for one in &mut others {
            one.ask("/ping")?;
        }
        for one in &mut others {
            assert_eq!(one.answer()?, "ok");
        }
        assert!(
            started.elapsed() < Duration::from_millis(800),
            "round {round} took {:?}",
            started.elapsed()
        );
    }
    assert_eq!(slow.answer()?, "done");
    assert!(started.elapsed() >= Duration::from_secs(1));
    Ok(())
}

/// The answers a worker has ready do not wait for the slow action it runs next.
#[test]
fn an_action_that_computes_holds_up_no_answer() -> Outcome {
    let server = Server::start(2, &[])?;
    let mut others = connections(&server, 60)?;
    let mut slow = Connection::open(&server)?;
    for round in 0..5 {
        let started = Instant::now();
        for one in &mut others[..50] {
            one.ask("/ping")?;
        }
        slow.ask("/busy?secs=0.6")?;
        for one in &mut others[50..] {
            one.ask("/ping")?;
        }
        for one in &mut others {
            assert_eq!(one.answer()?, "ok");
        }
        let took = started.elapsed();
        assert!(took < Duration::from_millis(450), "round {round}: {took:?}");
        assert_eq!(slow.answer()?, "done");
    }
    Ok(())
}

/// All the workers compute: the connections are still read, and those that ask
/// are answered as soon as one worker is free.
#[test]
fn requests_wait_for_a_worker_when_all_compute() -> Outcome {
    let server = Server::start(2, &[])?;
    let mut slow = connections(&server, 2)?;
    let mut others = connections(&server, 20)?;
    for one in &mut slow {
        one.ask("/busy")?;
    }
    std::thread::sleep(Duration::from_millis(100));
    for one in &mut others {
        one.ask("/ping")?;
    }
    for one in &mut others {
        assert_eq!(one.answer()?, "ok");
    }
    for one in &mut slow {
        assert_eq!(one.answer()?, "done");
    }
    Ok(())
}

/// More connections than a worker used to keep waiting for itself. Those it
/// kept had half of its time, all the others together the other half: some
/// answers came after several turns of the rest.
#[test]
fn no_request_waits_much_longer_than_another() -> Outcome {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    const CONNECTIONS: usize = 400;
    let server = Server::start(1, &[])?;
    let open = connections(&server, CONNECTIONS)?;
    let (answers, over) = (AtomicUsize::new(0), AtomicBool::new(false));
    // How many answers the others had while each request waited for its own.
    let ask_on = |mut one: Connection| {
        let mut waits = Vec::new();
        while !over.load(Ordering::Relaxed) {
            let before = answers.load(Ordering::Relaxed);
            one.ask("/busy?secs=0.0003").map_err(|e| e.to_string())?;
            one.answer().map_err(|e| e.to_string())?;
            waits.push(answers.fetch_add(1, Ordering::Relaxed) - before);
        }
        Ok::<_, String>(waits)
    };
    let mut waits = std::thread::scope(|scope| -> Fallible<Vec<usize>> {
        let asking: Vec<_> = open
            .into_iter()
            .map(|one| scope.spawn(|| ask_on(one)))
            .collect();
        std::thread::sleep(Duration::from_secs(3));
        over.store(true, Ordering::Relaxed);
        let mut all = Vec::new();
        for one in asking {
            all.extend(one.join().map_err(|_| "a connection failed")??);
        }
        Ok(all)
    })?;
    waits.sort_unstable();
    let at = |percent: usize| waits[waits.len() * percent / 100];
    let seen = format!("{} answers, {} {} {}", waits.len(), at(10), at(50), at(95));
    println!("{seen}");
    assert!(at(95) < CONNECTIONS * 3 / 2, "{seen}");
    Ok(())
}

#[test]
fn a_long_page_is_compressed_and_whole() -> Outcome {
    let server = Server::start(1, &[("SOLI_COMPRESS", "1")])?;
    let mut others = connections(&server, 4)?;
    let mut pages = connections(&server, 4)?;
    for (n, page) in pages.iter_mut().enumerate() {
        page.ask(&format!("/long?n={n}"))?;
    }
    for one in &mut others {
        one.ask("/ping")?;
        assert_eq!(one.answer()?, "ok");
    }
    for (n, page) in pages.iter_mut().enumerate() {
        let (head, body) = page.head_and_body()?;
        assert!(head.contains("\r\ncontent-encoding: gzip\r\n"), "{head}");
        let mut text = String::new();
        flate2::read::GzDecoder::new(&body[..]).read_to_string(&mut text)?;
        let expected: Vec<String> = (1..=60000).map(|i| format!("line {i} of {n}")).collect();
        assert!(
            text == expected.join("\n"),
            "page {n}: {} bytes",
            text.len()
        );
    }
    Ok(())
}

/// The worker gives memory back once idle, then waits for its connections
/// without using the processor.
#[test]
fn an_idle_server_sleeps_after_a_large_body() -> Outcome {
    let server = Server::start(2, &[])?;
    let mut others = connections(&server, 8)?;
    let body = "x".repeat(3 << 20);
    let answer = ureq::post(&server.url("/size")).send_string(&body)?;
    assert_eq!(answer.into_string()?, body.len().to_string());
    std::thread::sleep(Duration::from_millis(500));
    let before = server.processor_time()?;
    std::thread::sleep(Duration::from_secs(1));
    let used = server.processor_time()? - before;
    // Out of a hundred.
    assert!(
        used <= 5,
        "{used} ticks of processor time in an idle second"
    );
    for one in &mut others {
        one.ask("/ping")?;
        assert_eq!(one.answer()?, "ok");
    }
    Ok(())
}

#[test]
fn the_realtime_workers_are_added_and_the_queues_counted() -> Outcome {
    let server = Server::start(4, &[("SOLI_METRICS", "1")])?;
    let log = server.log()?;
    assert!(
        log.contains("Worker pool: 4 HTTP, reading their own connections + 1 realtime"),
        "{log}"
    );
    let metrics = ureq::get(&server.url("/_metrics")).call()?.into_string()?;
    // 1024 for each worker, and 64 for each in the queue they share.
    assert!(
        metrics.contains("soli_http_queue_capacity 4352\n"),
        "{metrics}"
    );
    assert!(metrics.contains("soli_http_queue_depth 0\n"), "{metrics}");
    Ok(())
}

/// Off unless asked for.
#[test]
fn without_the_setting_the_connections_have_threads_of_their_own() -> Outcome {
    let server = Server::start(2, &[("SOLI_WORKER_IO", "0")])?;
    assert!(!server.log()?.contains("their own connections"));
    Ok(())
}

/// The workers of a pool this small run the events of their own sockets; with
/// some reserved for realtime, those do. Either way, a socket hears its answers
/// in the order of its messages, whichever way each was sent.
#[test]
fn a_socket_hears_its_answers_in_order() -> Outcome {
    for reserved in ["0", "1"] {
        let server = Server::start(2, &[("SOLI_WS_WORKERS", reserved)])?;
        let mut open = sockets(&server, 24)?;
        for socket in &mut open {
            for n in 0..40 {
                say(socket, &format!("{n}"))?;
                say(socket, &format!("both {n}"))?;
            }
        }
        for socket in &mut open {
            for n in 0..40 {
                assert_eq!(hear(socket)?, format!("{n}"));
                assert_eq!(hear(socket)?, format!("{n} first"));
                assert_eq!(hear(socket)?, format!("{n} second"));
            }
        }
    }
    Ok(())
}

/// Whichever worker runs the slow handler, it has other sockets and other
/// connections.
#[test]
fn a_socket_handler_that_computes_holds_up_nobody_else() -> Outcome {
    let server = Server::start(2, &[("SOLI_WS_WORKERS", "0")])?;
    let mut others = connections(&server, 20)?;
    let mut open = sockets(&server, 20)?;
    let mut slow = sockets(&server, 1)?;
    let started = Instant::now();
    say(&mut slow[0], "busy 1")?;
    for round in 0..5 {
        for one in &mut others {
            one.ask("/ping")?;
        }
        for socket in &mut open {
            say(socket, "still there?")?;
        }
        for one in &mut others {
            assert_eq!(one.answer()?, "ok");
        }
        for socket in &mut open {
            assert_eq!(hear(socket)?, "still there?");
        }
        let took = started.elapsed();
        assert!(took < Duration::from_millis(800), "round {round}: {took:?}");
    }
    assert_eq!(hear(&mut slow[0])?, "done");
    assert!(started.elapsed() >= Duration::from_secs(1));
    Ok(())
}

/// Several slow handlers on the sockets of few workers run at the same time.
#[test]
fn slow_socket_handlers_go_to_the_workers_that_are_free() -> Outcome {
    let server = Server::start(4, &[("SOLI_WS_WORKERS", "0")])?;
    let mut open = sockets(&server, 4)?;
    let started = Instant::now();
    for socket in &mut open {
        say(socket, "busy 0.5")?;
    }
    for socket in &mut open {
        assert_eq!(hear(socket)?, "done");
    }
    let took = started.elapsed();
    assert!(took < Duration::from_millis(1300), "{took:?}");
    Ok(())
}

/// Its own worker cannot send while the handler runs. The client reads: it is
/// not taken for one that does not.
#[test]
fn a_burst_from_a_handler_arrives_whole() -> Outcome {
    let server = Server::start(2, &[("SOLI_WS_WORKERS", "0")])?;
    let mut open = sockets(&server, 2)?;
    for socket in &mut open {
        for _ in 0..3 {
            say(socket, "burst 1000")?;
            for n in 1..=1000 {
                assert_eq!(hear(socket)?, format!("{n}"));
            }
            assert_eq!(hear(socket)?, "end");
        }
    }
    Ok(())
}

#[test]
fn a_room_reaches_the_sockets_of_every_worker() -> Outcome {
    let server = Server::start(4, &[("SOLI_WS_WORKERS", "0")])?;
    let mut open = sockets(&server, 16)?;
    for socket in &mut open {
        say(socket, "join")?;
        assert_eq!(hear(socket)?, "joined");
    }
    for from in 0..open.len() {
        say(&mut open[from], &format!("room from-{from}"))?;
        for socket in &mut open {
            assert_eq!(hear(socket)?, format!("from-{from}"));
        }
    }
    Ok(())
}

/// Sockets that close, properly or not, leave nothing that turns.
#[test]
fn sockets_that_wait_use_no_processor() -> Outcome {
    let server = Server::start(2, &[("SOLI_WS_WORKERS", "0")])?;
    let mut open = sockets(&server, 20)?;
    for mut socket in open.drain(..5) {
        socket.close(None)?;
    }
    drop(open.drain(..5));
    std::thread::sleep(Duration::from_millis(500));
    let before = server.processor_time()?;
    std::thread::sleep(Duration::from_secs(1));
    let used = server.processor_time()? - before;
    // Out of a hundred.
    assert!(
        used <= 5,
        "{used} ticks of processor time in an idle second"
    );
    for socket in &mut open {
        say(socket, "still there?")?;
        assert_eq!(hear(socket)?, "still there?");
    }
    Ok(())
}

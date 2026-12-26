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
"#;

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
    // 64 for each worker, and as many in the queue they share.
    assert!(
        metrics.contains("soli_http_queue_capacity 512\n"),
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

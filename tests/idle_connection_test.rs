//! `SOLI_CONN_IDLE_TIMEOUT_SECS`: a connection nothing is asked on for that
//! long is closed, and one that goes on asking is kept, whoever reads the
//! connections of the server.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::{Duration, Instant};

type Fallible<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

const HOME: &str = r#"class HomeController < Controller
  # GET /
  def index
    render_text("ok")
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
    /// One that closes a connection idle for two seconds, up to twice that.
    fn start(port: u16, worker_io: &str) -> Fallible<Self> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        std::fs::create_dir_all(root.join("config"))?;
        std::fs::create_dir_all(root.join("app/controllers"))?;
        std::fs::write(
            root.join("config/routes.sl"),
            "get(\"/\", \"home#index\")\n",
        )?;
        std::fs::write(root.join("app/controllers/home_controller.sl"), HOME)?;
        let log = std::fs::File::create(root.join("server.log"))?;
        let process = std::process::Command::new(env!("CARGO_BIN_EXE_soli"))
            .args(["serve", ".", "--port", &port.to_string(), "--workers", "2"])
            .current_dir(root)
            .env("SOLI_HOST", "127.0.0.1")
            .env("SOLI_DB_ADAPTER", "sqlite")
            .env("DATABASE_URL", "sqlite://app.sqlite3")
            .env("SOLI_JOB_WORKERS", "0")
            .env("SOLI_CONN_IDLE_TIMEOUT_SECS", "2")
            .env("SOLI_WORKER_IO", worker_io)
            .stderr(log.try_clone()?)
            .stdout(log)
            .spawn()?;
        let server = Self { process, port, dir };
        let deadline = Instant::now() + Duration::from_secs(40);
        while !server.connect().and_then(|mut c| ask(&mut c)).is_ok() {
            let log = std::fs::read_to_string(server.dir.path().join("server.log"))?;
            assert!(Instant::now() < deadline, "{log}");
            std::thread::sleep(Duration::from_millis(50));
        }
        Ok(server)
    }

    fn connect(&self) -> Fallible<BufReader<TcpStream>> {
        let stream = TcpStream::connect(("127.0.0.1", self.port))?;
        stream.set_read_timeout(Some(Duration::from_secs(20)))?;
        Ok(BufReader::new(stream))
    }
}

/// One request on a connection that is kept, and its whole answer.
fn ask(connection: &mut BufReader<TcpStream>) -> Fallible<()> {
    connection
        .get_mut()
        .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n")?;
    let mut status = String::new();
    connection.read_line(&mut status)?;
    let mut length = 0;
    loop {
        let mut line = String::new();
        if connection.read_line(&mut line)? <= 2 {
            break;
        }
        let line = line.to_ascii_lowercase();
        if let Some(value) = line.strip_prefix("content-length:") {
            length = value.trim().parse()?;
        }
    }
    let mut body = vec![0; length];
    connection.read_exact(&mut body)?;
    if status.starts_with("HTTP/1.1 200") && body == b"ok" {
        return Ok(());
    }
    Err(format!("{status} {body:?}").into())
}

fn closes_only_the_idle_one(port: u16, worker_io: &str) -> Fallible<()> {
    let server = Server::start(port, worker_io)?;
    let mut connection = server.connect()?;
    // Asked again and again for longer than two periods.
    for _ in 0..20 {
        ask(&mut connection)?;
        std::thread::sleep(Duration::from_millis(250));
    }
    ask(&mut connection)?;
    let idle = Instant::now();
    let mut rest = Vec::new();
    connection.read_to_end(&mut rest)?;
    assert!(rest.is_empty(), "{:?}", String::from_utf8_lossy(&rest));
    // hyper gives up on the next request after ten: this is the setting's.
    let waited = idle.elapsed();
    let expected = Duration::from_millis(1900)..Duration::from_secs(8);
    assert!(
        expected.contains(&waited),
        "closed after {waited:?} with SOLI_WORKER_IO={worker_io}"
    );
    Ok(())
}

#[test]
fn an_idle_connection_is_closed_and_a_busy_one_is_kept() -> Fallible<()> {
    // Both are held until both are chosen, so they are not the same one.
    let held = [
        TcpListener::bind("127.0.0.1:0")?,
        TcpListener::bind("127.0.0.1:0")?,
    ];
    let [threads, workers] = [held[0].local_addr()?.port(), held[1].local_addr()?.port()];
    drop(held);
    std::thread::scope(|scope| {
        let threads = scope.spawn(move || closes_only_the_idle_one(threads, "0"));
        let workers = scope.spawn(move || closes_only_the_idle_one(workers, "1"));
        for served in [threads, workers] {
            served.join().map_err(|_| "a check failed, see above")??;
        }
        Ok(())
    })
}

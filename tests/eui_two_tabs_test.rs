//! Two tabs of one person on one EUI component: two sockets, one instance.
//! Closing one of them is not the end of the other (#1391).
#![cfg(feature = "eui")]

use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use eui_proto::{Chunked, EventFrame, EventKind, Frame, Hello, Transfer, Value, Viewport};
use tungstenite::client::IntoClientRequest;
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Message, WebSocket};

type Outcome<T = ()> = Result<T, Box<dyn std::error::Error>>;

const COOKIE: &str = "session_id=3f2b7c1e-9a4d-4e8f-b6c0-1d2e3f4a5b6c";

/// Each event goes to the log, and a click changes the tree.
const CONTROLLER: &str = r#"def desk(event_data)
  event = event_data["event"]
  state = event_data["state"]
  path = event == "file_upload" ? event_data["params"]["payload"]["path"] : "-"
  print("EVENT " + event + " " + path)
  count = state["count"] ?? 0
  count = count + 1 if event == "add"
  {"count": count}
end

def desk_view(state)
  {"k": "box", "on": {"click": "add", "file_pick": "picked"}, "c": [{"k": "text", "t": (state["count"] ?? 0).to_s}]}
end
"#;

struct Server {
    child: Child,
    port: u16,
    app: tempfile::TempDir,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill(); // ignored: already exited
        let _ = self.child.wait(); // ignored: nothing to reap
    }
}

impl Server {
    /// The second words of the log's `EVENT <name> <path>` lines for `name`.
    fn events(&self, name: &str) -> Vec<String> {
        std::fs::read_to_string(self.app.path().join("server.log"))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| {
                let mut words = line.split_once("EVENT ")?.1.split(' ');
                (words.next()? == name).then(|| words.next().unwrap_or_default().to_string())
            })
            .collect()
    }

    /// Wait until `count` events named `name` were handled, and return them.
    fn wait_for(&self, name: &str, count: usize) -> Outcome<Vec<String>> {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let seen = self.events(name);
            if seen.len() >= count {
                return Ok(seen);
            }
            if Instant::now() > deadline {
                let log = std::fs::read_to_string(self.app.path().join("server.log"))?;
                return Err(format!("{name}: {} of {count}\n{log}", seen.len()).into());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

struct Tab(WebSocket<MaybeTlsStream<std::net::TcpStream>>);

impl Tab {
    fn open(server: &Server) -> Outcome<Tab> {
        let url = format!("ws://127.0.0.1:{}/_eui/session/desk", server.port);
        let mut request = url.into_client_request()?;
        request.headers_mut().insert("Cookie", COOKIE.parse()?);
        let origin = format!("http://127.0.0.1:{}", server.port);
        request.headers_mut().insert("Origin", origin.parse()?);
        let (socket, _) = tungstenite::connect(request)?;
        if let MaybeTlsStream::Plain(stream) = socket.get_ref() {
            stream.set_read_timeout(Some(Duration::from_secs(10)))?;
        }
        let mut tab = Tab(socket);
        tab.send(Frame::Hello(Hello {
            version: eui_proto::PROTOCOL_VERSION,
            viewport: Viewport::default(),
            granted: 0,
            resume: None,
        }))?;
        tab.batch()?;
        Ok(tab)
    }

    fn send(&mut self, frame: Frame) -> Outcome {
        Ok(self.0.send(Message::Binary(frame.encode()))?)
    }

    /// Read until the server sends a tree or a change to it.
    fn batch(&mut self) -> Outcome {
        loop {
            if let Message::Binary(bytes) = self.0.read()? {
                match Frame::decode(&bytes)? {
                    Frame::Batch(_) => return Ok(()),
                    Frame::Error { code, message } => {
                        return Err(format!("{code}: {message}").into())
                    }
                    _ => {}
                }
            }
        }
    }

    /// An event on the box. Which id it was given is the encoder's business:
    /// the first few are tried, and one with no handler for it is ignored.
    fn event(&mut self, event: EventKind, payload: Value) -> Outcome {
        for node in 0..4 {
            self.send(Frame::Event(EventFrame {
                node,
                event,
                name: 1,
                payload: payload.clone(),
            }))?;
        }
        Ok(())
    }

    fn pick(&mut self, size: i64) -> Outcome {
        self.event(
            EventKind::FilePick,
            Value::List(vec![
                Value::Int(1),
                Value::Str("notes.txt".into()),
                Value::Int(size),
            ]),
        )
    }

    fn upload(&mut self, seq: u32, flag: Chunked, bytes: &[u8]) -> Outcome {
        self.send(Frame::Upload(Transfer {
            id: 1,
            seq,
            flag,
            bytes: bytes.to_vec(),
        }))
    }
}

fn serve() -> Outcome<Server> {
    let app = tempfile::tempdir()?;
    for (path, text) in [
        (
            "config/routes.sl",
            "router_eui(\"desk\", \"live#desk\", \"live#desk_view\")\n",
        ),
        ("app/controllers/live_controller.sl", CONTROLLER),
    ] {
        let path = app.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap_or(Path::new(".")))?;
        std::fs::write(path, text)?;
    }
    let port = std::net::TcpListener::bind("127.0.0.1:0")?
        .local_addr()?
        .port();
    let log = std::fs::File::create(app.path().join("server.log"))?;
    let child = Command::new(env!("CARGO_BIN_EXE_soli"))
        .arg("serve")
        .arg(app.path())
        .args(["--port", &port.to_string(), "--workers", "1"])
        .env("SOLI_HOST", "127.0.0.1")
        .env("SOLI_SESSION_SECRET", "eui-tabs-secret-0123456789abcdef")
        // No database: nothing here needs one.
        .env("SOLIDB_HOST", "http://127.0.0.1:1")
        .env_remove("APP_ENV")
        .stdout(log.try_clone()?)
        .stderr(Stdio::from(log))
        .spawn()?;
    let server = Server { child, port, app };
    let deadline = Instant::now() + Duration::from_secs(60);
    while std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
        if Instant::now() > deadline {
            return Err("the server did not start".into());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(server)
}

#[test]
fn closing_one_tab_leaves_the_other_its_session_and_its_uploads() -> Outcome {
    let server = serve()?;
    let mut first = Tab::open(&server)?;
    let mut second = Tab::open(&server)?;

    // The same upload id and name in both, one finished and one under way.
    first.pick(5)?;
    second.pick(5)?;
    server.wait_for("picked", 2)?;
    second.upload(0, Chunked::More, b"la")?;
    first.upload(0, Chunked::Last, b"first")?;
    let done = server.wait_for("file_upload", 1)?;
    let of_first = server.app.path().join(&done[0]);
    assert_eq!(std::fs::read(&of_first)?, b"first");

    // The first tab closes: its file goes with it.
    first.0.close(None)?;
    let deadline = Instant::now() + Duration::from_secs(20);
    while of_first.exists() {
        assert!(Instant::now() < deadline, "the closed tab's file stayed");
        std::thread::sleep(Duration::from_millis(50));
    }

    // The other finishes its upload, and its events are still handled.
    second.upload(1, Chunked::Last, b"ter")?;
    let done = server.wait_for("file_upload", 2)?;
    let of_second = server.app.path().join(&done[1]);
    assert_eq!(std::fs::read(&of_second)?, b"later");
    second.event(
        EventKind::Click,
        Value::List(vec![Value::Float(1.0), Value::Float(2.0)]),
    )?;
    server.wait_for("add", 1)?;
    second.batch()?;
    assert_eq!(
        server.events("disconnect").len(),
        0,
        "the person is still there"
    );

    // Theirs is the last to close, and `disconnect` runs once.
    second.0.close(None)?;
    server.wait_for("disconnect", 1)?;
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(server.events("disconnect").len(), 1);
    assert_eq!(server.events("connect").len(), 1);
    Ok(())
}

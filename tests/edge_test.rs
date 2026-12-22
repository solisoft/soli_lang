//! The edge (Cloudflare Workers) entry point, run natively: mount an app in
//! memory as the Worker host does, boot it, answer requests. The app is
//! `examples/cloudflare-worker`, the one deployed at cf.solisoft.net.
//!
//! One test, because mounting, the environment and the booted app are
//! process-wide — as they are in a Worker isolate.

use std::path::Path;

use solilang::serve::edge::{self, EdgeRequest};

/// A controller the example app does not have, mounted only here: it echoes
/// an upload back, to prove bytes cross the edge entry point intact both ways.
const PROBE_CONTROLLER: &str = r##"
class ProbeController < Controller
  # GET /probe/boom — a handler that raises
  def boom(req)
    undefined_thing_here()
  end

  # GET /probe/mail — Mailer over HTTP, from a handler on the edge
  def mail(req)
    Mailer.configure({"delivery_method": "http", "url": params["url"], "api_key": "k-edge", "from": "desk@example.com"})
    if params["later"] == "1"
      Message.new({"data": {"to": "bo@example.com", "subject": "Later from the edge", "text": "hi"}}).deliver_later
    else
      Mailer.deliver({"to": "ana@example.com", "subject": "From the edge", "text": "hi"})
    end
    render_json({"sent": true})
  end

  # POST /probe
  def create(req)
    file = find_uploaded_file(req, "file")
    {
      "status": 200,
      "headers": {"Content-Type": file["content_type"], "X-Name": file["filename"], "X-Note": params["note"]},
      "body_base64": file["data"]
    }
  end

  # PATCH /probe
  def update(req)
    {"status": 200, "body": "patched #{params["title"]}"}
  end

  # GET /probe/tenant — the tenant the middleware chose
  def tenant(req)
    {"status": 200, "body": "tenant=#{current_tenant()}"}
  end

  # GET /probe/jobs
  def jobs(req)
    ProbeJob.perform_later({"n": params["n"].to_i})
    ProbeJob.perform_in("1 hour", {"n": 1})
    late = ProbeJob.perform_in("13 hours", {"n": 2}) rescue "refused"
    listed = Job.list() rescue "refused"
    {"status": 200, "body": "#{late} #{listed}"}
  end
end
"##;

/// A job the probe enqueues; it fails on 13, so a failure is visible too.
const PROBE_JOB: &str = r#"
class ProbeJob
  static def perform(args)
    throw "unlucky" if args["n"] == 13
    args["n"]
  end
end
"#;

/// A middleware choosing the tenant from a header: it only runs if the edge
/// boot finds `app/middleware` in the mounted tree.
const PROBE_MIDDLEWARE: &str = r#"# order: 10
def probe_site(req)
  key = req["headers"]["x-site"]
  switch_tenant(key) unless key.blank?
  req
end
"#;

/// A connection with one database per tenant, in Durable Objects, and a model
/// on it: the app boots only if `config/database.toml` is read on the edge.
const PROBE_DATABASE_TOML: &str = r#"default = "primary"

[connections.primary]
adapter = "d1"
url = "d1://DB"

[connections.probe]
adapter = "d1"
url = "do://PROBE/{tenant}"
"#;

const PROBE_MODEL: &str = "class ProbeNote < Model\n  connection \"probe\"\nend\n";

/// `static cron` jobs: two on the same daily slot (one fails), one every half hour.
const CRON_JOBS: [(&str, &str); 3] = [
    (
        "/app/app/jobs/nightly_probe_job.sl",
        "class NightlyProbeJob\n  static cron = Cron.daily_at(\"03:00\")\n\n  static def perform(args)\n    \"swept\"\n  end\nend\n",
    ),
    (
        "/app/app/jobs/grumpy_cron_job.sl",
        "class GrumpyCronJob\n  static cron = \"0 0 3 * * *\"\n\n  static def perform(args)\n    throw \"not today\"\n  end\nend\n",
    ),
    (
        "/app/app/jobs/hourly_probe_job.sl",
        "class HourlyProbeJob\n  static cron = Cron.every(\"30 minutes\")\n\n  static def perform(args)\n    1\n  end\nend\n",
    ),
];

/// A local server for one HTTP request: its port, and the request it got.
fn accept_one() -> (u16, std::thread::JoinHandle<String>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let received = std::thread::spawn(move || {
        use std::io::{Read, Write};
        let (mut stream, _) = listener.accept().unwrap();
        let mut buf = vec![0u8; 65536];
        let mut got = Vec::new();
        loop {
            let n = stream.read(&mut buf).unwrap();
            got.extend_from_slice(&buf[..n]);
            let text = String::from_utf8_lossy(&got);
            if let Some(head_end) = text.find("\r\n\r\n") {
                let length = text[..head_end]
                    .lines()
                    .find_map(|l| {
                        l.to_ascii_lowercase()
                            .strip_prefix("content-length:")
                            .map(|v| v.trim().parse::<usize>().unwrap())
                    })
                    .unwrap_or(0);
                if got.len() >= head_end + 4 + length {
                    break;
                }
            }
        }
        let _ = stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}");
        String::from_utf8_lossy(&got).into_owned()
    });
    (port, received)
}

/// A LiveView, as an app declares one: a template, `router_live`, a handler.
const TALLY_TEMPLATE: &str = r#"<div class="tally">
  <span id="count"><%= count || 0 %></span>
  <button soli-click="increment">+</button>
</div>
"#;

const TALLY_CONTROLLER: &str = r#"def probe_tally(event_data)
  state = event_data["state"]
  count = state["count"] || 0
  return state.merge({"count": count + 1}) if event_data["event"] == "increment"

  start = event_data["params"]["start"]
  return state.merge({"count": start.to_i, "room": event_data["params"]["room"]}) if event_data["event"] == "connect" && start

  state
end
"#;

/// What `soli_queue_send` would have handed to Cloudflare.
#[derive(Default)]
struct SentMessages(std::sync::Mutex<Vec<(String, serde_json::Value, u32)>>);

impl solilang::jobs::queues::QueueSender for SentMessages {
    fn send(&self, binding: &str, body: &serde_json::Value, delay: u32) -> Result<(), String> {
        self.0
            .lock()
            .unwrap()
            .push((binding.to_string(), body.clone(), delay));
        Ok(())
    }
}

fn example_files() -> Vec<(String, Vec<u8>)> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/cloudflare-worker");
    let mut files = Vec::new();
    for dir in ["app", "config"] {
        for entry in walkdir::WalkDir::new(root.join(dir)) {
            let entry = entry.unwrap();
            if entry.file_type().is_file() {
                let relative = entry.path().strip_prefix(&root).unwrap();
                let key = format!("/app/{}", relative.to_string_lossy().replace('\\', "/"));
                files.push((key, std::fs::read(entry.path()).unwrap()));
            }
        }
    }
    for (path, contents) in files.iter_mut() {
        if path == "/app/config/routes.sl" {
            contents.extend_from_slice(
                b"\nrouter_live(\"probe_tally\", \"live#probe_tally\")\npost(\"/probe\", \"probe#create\")\npatch(\"/probe\", \"probe#update\")\nget(\"/probe/jobs\", \"probe#jobs\")\nget(\"/probe/tenant\", \"probe#tenant\")\nget(\"/probe/mail\", \"probe#mail\")\nget(\"/probe/boom\", \"probe#boom\")\npatch(\"/:section/probe\", \"probe#update\")\n",
            );
        }
    }
    files.push((
        "/app/app/controllers/probe_controller.sl".to_string(),
        PROBE_CONTROLLER.as_bytes().to_vec(),
    ));
    files.push((
        "/app/app/jobs/probe_job.sl".to_string(),
        PROBE_JOB.as_bytes().to_vec(),
    ));
    files.push((
        "/app/app/middleware/probe_site.sl".to_string(),
        PROBE_MIDDLEWARE.as_bytes().to_vec(),
    ));
    files.push((
        "/app/config/database.toml".to_string(),
        PROBE_DATABASE_TOML.as_bytes().to_vec(),
    ));
    files.push((
        "/app/app/models/probe_note.sl".to_string(),
        PROBE_MODEL.as_bytes().to_vec(),
    ));
    for (path, source) in CRON_JOBS {
        files.push((path.to_string(), source.as_bytes().to_vec()));
    }
    files.push((
        "/app/app/views/live/probe_tally.html.slv".to_string(),
        TALLY_TEMPLATE.as_bytes().to_vec(),
    ));
    files.push((
        "/app/app/controllers/probe_live_controller.sl".to_string(),
        TALLY_CONTROLLER.as_bytes().to_vec(),
    ));
    files
}

fn post(content_type: &str, body: Vec<u8>) -> edge::EdgeResponse {
    edge::handle(EdgeRequest {
        method: "POST".to_string(),
        path: "/probe".to_string(),
        query: String::new(),
        headers: vec![
            ("host".to_string(), "cf.example.test".to_string()),
            ("content-type".to_string(), content_type.to_string()),
        ],
        body,
    })
}

fn get(path: &str, query: &str) -> (u16, String) {
    let response = edge::handle(EdgeRequest {
        method: "GET".to_string(),
        path: path.to_string(),
        query: query.to_string(),
        headers: vec![
            ("host".to_string(), "cf.example.test".to_string()),
            ("cf-colo".to_string(), "MRS".to_string()),
            ("cf-ipcountry".to_string(), "FR".to_string()),
        ],
        body: Vec::new(),
    });
    (response.status, String::from_utf8(response.body).unwrap())
}

#[test]
fn boots_a_mounted_app_and_answers_requests() {
    // The interpreter recurses deeply in debug builds; give it a Worker-sized stack.
    std::thread::Builder::new()
        .stack_size(64 * 1024 * 1024)
        .spawn(|| {
            // Before boot every request is a 503, not a panic.
            assert_eq!(get("/", "").0, 503);

            solilang::platform::fs::mount(example_files());
            solilang::platform::env::set(vec![
                ("SOLI_RUNTIME".to_string(), "cloudflare-workers".to_string()),
                ("SOLI_VERSION".to_string(), "test".to_string()),
                ("SOLI_HTTP_ALLOW_HOSTS".to_string(), "127.0.0.1".to_string()),
                ("SOLI_MAX_BODY_SIZE".to_string(), "65536".to_string()),
            ]);
            edge::boot(Path::new("/app")).expect("boot");

            let (status, body) = get("/", "");
            assert_eq!(status, 200, "{body}");
            assert!(body.contains("Soli on Cloudflare Workers"), "{body}");
            // The layout wrapped the view, with the @runtime the action set.
            assert!(body.contains("<strong>MRS</strong>"), "{body}");

            let (status, body) = get("/try", "text=edge+soli+edge");
            assert_eq!(status, 200, "{body}");
            assert!(body.contains("<span>3</span> words"), "{body}");
            assert!(body.contains("<span>2</span> distinct"), "{body}");

            // getenv() reads the table the host set, not the process environment.
            let (status, body) = get("/api/info", "");
            assert_eq!(status, 200, "{body}");
            let info: serde_json::Value = serde_json::from_str(&body).unwrap();
            assert_eq!(info["runtime"], "cloudflare-workers");
            assert_eq!(info["version"], "test");
            assert_eq!(info["colo"], "MRS");

            assert_eq!(get("/no/such/page", "").0, 404);

            // The app's middleware runs on the edge, and the tenant it chose
            // lasts for its request only.
            let tenant = |site: Option<&str>| {
                let mut headers = vec![("host".to_string(), "cf.example.test".to_string())];
                if let Some(site) = site {
                    headers.push(("x-site".to_string(), site.to_string()));
                }
                let response = edge::handle(EdgeRequest {
                    method: "GET".to_string(),
                    path: "/probe/tenant".to_string(),
                    query: String::new(),
                    headers,
                    body: Vec::new(),
                });
                String::from_utf8(response.body).unwrap()
            };
            assert_eq!(tenant(Some("acme")), "tenant=acme");
            assert_eq!(tenant(None), "tenant=null", "no tenant carried into the next request");

            // A multipart upload of bytes that are not UTF-8 reaches the action
            // whole, and an action answering bytes sends them back unchanged.
            let image: Vec<u8> = (0..=255u8).cycle().take(4096).collect();
            let mut body = b"--XyZ\r\nContent-Disposition: form-data; name=\"note\"\r\n\r\nhello\r\n--XyZ\r\nContent-Disposition: form-data; name=\"file\"; filename=\"pixels.png\"\r\nContent-Type: image/png\r\n\r\n".to_vec();
            body.extend_from_slice(&image);
            body.extend_from_slice(b"\r\n--XyZ--\r\n");
            let response = post("multipart/form-data; boundary=XyZ", body);
            assert_eq!(response.status, 200, "{}", String::from_utf8_lossy(&response.body));
            assert_eq!(response.body, image);
            let header = |name: &str| {
                response
                    .headers
                    .iter()
                    .find(|(n, _)| n.eq_ignore_ascii_case(name))
                    .map(|(_, v)| v.clone())
            };
            assert_eq!(header("content-type").as_deref(), Some("image/png"));
            assert_eq!(header("x-name").as_deref(), Some("pixels.png"));
            assert_eq!(header("x-note").as_deref(), Some("hello"));

            // A cross-origin POST is refused before routing, as under `soli serve`.
            let response = edge::handle(EdgeRequest {
                method: "POST".to_string(),
                path: "/probe".to_string(),
                query: String::new(),
                headers: vec![
                    ("host".to_string(), "cf.example.test".to_string()),
                    ("origin".to_string(), "https://evil.example".to_string()),
                    ("content-type".to_string(), "application/x-www-form-urlencoded".to_string()),
                ],
                body: b"_method=PATCH&title=edge".to_vec(),
            });
            assert_eq!(response.status, 403);
            assert!(String::from_utf8_lossy(&response.body).contains("CSRF check failed"));

            // The reserved `/__soli/…` namespace is exempt from the CSRF gate,
            // which is sound only because no application route ever sees it:
            // `soli serve` answers 404 for what no framework handler claimed.
            // The edge must too, or `patch("/:section/probe")` takes a
            // cross-site PATCH to `/__soli/probe` with no CSRF check at all.
            let forged = edge::handle(EdgeRequest {
                method: "PATCH".to_string(),
                path: "/__soli/probe".to_string(),
                query: String::new(),
                headers: vec![
                    ("host".to_string(), "cf.example.test".to_string()),
                    ("origin".to_string(), "https://evil.example".to_string()),
                    ("content-type".to_string(), "application/x-www-form-urlencoded".to_string()),
                ],
                body: b"title=forged".to_vec(),
            });
            assert_eq!(
                forged.status,
                404,
                "{}",
                String::from_utf8_lossy(&forged.body)
            );
            // The same route, outside the reserved namespace, still answers.
            let routed = edge::handle(EdgeRequest {
                method: "PATCH".to_string(),
                path: "/notes/probe".to_string(),
                query: String::new(),
                headers: vec![
                    ("host".to_string(), "cf.example.test".to_string()),
                    ("content-type".to_string(), "application/x-www-form-urlencoded".to_string()),
                ],
                body: b"title=routed".to_vec(),
            });
            assert_eq!(String::from_utf8(routed.body).unwrap(), "patched routed");
            // A body over the app's cap is refused before anything parses it,
            // as `soli serve` refuses it while reading.
            let oversized = post("application/octet-stream", vec![b'x'; 65537]);
            assert_eq!(oversized.status, 413);
            assert_ne!(
                post("application/octet-stream", vec![b'x'; 65536]).status,
                413,
                "a body at the cap is accepted"
            );

            // The framework's own scripts in that namespace are still served.
            assert_eq!(get("/__soli/nav.js", "").0, 200);

            // A form's `_method` field picks the verb, as under `soli serve`.
            let response = post(
                "application/x-www-form-urlencoded",
                b"_method=PATCH&title=edge".to_vec(),
            );
            assert_eq!(response.status, 200);
            assert_eq!(String::from_utf8(response.body).unwrap(), "patched edge");

            // An enqueue on the edge becomes a Cloudflare Queue message — the
            // job row, delayed until its run_at — and the row operations a
            // queue has no equivalent for are refused.
            let sent = std::sync::Arc::new(SentMessages::default());
            solilang::jobs::queues::set_sender(sent.clone());
            let (status, body) = get("/probe/jobs", "n=7");
            assert_eq!(status, 200, "{body}");
            assert_eq!(body, "refused refused");
            let messages = sent.0.lock().unwrap().clone();
            assert_eq!(messages.len(), 2, "{messages:?}");
            let (binding, job, delay) = &messages[0];
            assert_eq!(binding, "JOBS");
            assert_eq!(job["handler"], "ProbeJob");
            assert_eq!(job["args"]["n"], 7);
            assert_eq!(*delay, 0);
            assert!((3590..=3600).contains(&messages[1].2), "{messages:?}");

            // The Worker's queue() handler runs each message's job: done, or
            // retried after the backoff until max_retries, then dead.
            let report = edge::run_job(&job.to_string(), 1);
            assert_eq!(report["status"], "done", "{report}");
            let mut unlucky = job.clone();
            unlucky["args"]["n"] = 13.into();
            let report = edge::run_job(&unlucky.to_string(), 1);
            assert_eq!(report["status"], "retry", "{report}");
            assert!(report["delay"].as_u64().unwrap() >= 5, "{report}");
            assert!(report["error"].as_str().unwrap().contains("unlucky"), "{report}");
            let retries = unlucky["max_retries"].as_u64().unwrap() as u32;
            let report = edge::run_job(&unlucky.to_string(), retries + 1);
            assert_eq!(report["status"], "dead", "{report}");

            // The instance a socket joins: `?room=` counts only for a component
            // `live_rooms` declared, so an undeclared room shares nothing.
            let id = edge::live_frame(&serde_json::json!({
                "op": "id", "component": "probe_tally", "cookie": "session_id=abc", "room": "lobby",
            }));
            assert_eq!(id["session"], "abc", "{id}");
            let own = id["id"].as_str().unwrap().to_string();
            assert!(own.starts_with("lv-") && own.ends_with(":probe_tally"), "{id}");
            // The cookie is read by `soli serve`'s rules: the `__Host-` one wins
            // whatever the order, since a sibling subdomain can set the other;
            // a `sess-*` value is a client naming itself, and no cookie is a
            // socket of its own.
            let session = |cookie: Option<&str>| {
                let id = edge::live_frame(&serde_json::json!({
                    "op": "id", "component": "probe_tally", "cookie": cookie,
                }));
                id["session"].as_str().unwrap_or_default().to_string()
            };
            assert_eq!(session(Some("session_id=theirs; __Host-session_id=mine")), "mine");
            assert_eq!(session(Some("__Host-session_id=mine; session_id=theirs")), "mine");
            for anonymous in [None, Some("session_id=sess-chosen"), Some("other=1")] {
                let minted = session(anonymous);
                assert!(minted.starts_with("sess-") && minted != "sess-chosen", "{minted}");
            }
            // The site's own board is declared with `live_rooms("tally")`.
            let id = edge::live_frame(&serde_json::json!({
                "op": "id", "component": "tally", "cookie": "session_id=abc", "room": "lobby",
            }));
            assert_eq!(id["id"], "room:lobby:tally", "{id}");

            // A LiveView with no process to live in: each frame gets the instance
            // the previous one returned, as a hibernating Durable Object would
            // hand it back from its storage.
            let mounted = edge::live_frame(&serde_json::json!({
                "op": "mount", "component": "probe_tally", "session": "sess-edge",
            }));
            assert!(mounted.get("error").is_none(), "{mounted}");
            let instance = mounted["instance"].clone();
            // Mounting renders the initial state ({id}) without calling the handler,
            // as under `soli serve`: `count || 0` writes 0.
            assert!(instance["last_html"].as_str().unwrap().contains(r#"<span id="count">0</span>"#), "{mounted}");
            assert!(mounted["messages"][0].as_str().unwrap().contains(r#""type":"Render""#), "{mounted}");
            let mut instance = instance;
            for expected in [1, 2] {
                let frame = edge::live_frame(&serde_json::json!({
                    "op": "event", "instance": instance, "event": "increment",
                }));
                assert!(frame.get("error").is_none(), "{frame}");
                assert_eq!(frame["instance"]["state"]["count"], expected, "{frame}");
                let html = frame["instance"]["last_html"].as_str().unwrap();
                assert!(html.contains(&format!(r#"<span id="count">{expected}</span>"#)), "{frame}");
                assert!(frame["messages"][0].as_str().unwrap().contains(r#""type":"Patch""#), "{frame}");
                instance = frame["instance"].clone();
            }
            // Nothing stayed behind in the isolate.
            assert!(solilang::live::view::live_registry().get(instance["id"].as_str().unwrap()).is_none());

            // `connect` gets the mount URL's query, as under `soli serve`: the
            // worker passes it as "query". `room` in it is not a param — this
            // component declares no rooms, so none was accepted.
            let mounted = edge::live_frame(&serde_json::json!({
                "op": "mount", "component": "probe_tally", "session": "sess-edge-query",
                "query": "start=5&room=forged",
            }));
            assert!(mounted.get("error").is_none(), "{mounted}");
            assert_eq!(mounted["instance"]["state"]["count"], 5, "{mounted}");
            assert!(mounted["instance"]["state"]["room"].is_null(), "{mounted}");
            assert!(mounted["instance"]["last_html"].as_str().unwrap().contains(r#"<span id="count">5</span>"#), "{mounted}");

            // The next socket of that instance runs `connect` too, with its own
            // query, on the state as it is: what changed goes to every socket.
            let joined = edge::live_frame(&serde_json::json!({
                "op": "connect", "instance": mounted["instance"], "session": "sess-edge-query",
                "query": "start=9&room=forged",
            }));
            assert!(joined.get("error").is_none(), "{joined}");
            assert_eq!(joined["instance"]["state"]["count"], 9, "{joined}");
            assert!(joined["instance"]["state"]["room"].is_null(), "{joined}");
            assert_eq!(joined["instance"]["state"]["id"], mounted["instance"]["state"]["id"], "{joined}");
            assert!(joined["messages"][0].as_str().unwrap().contains(">9<"), "{joined}");

            // Cron Triggers: the daily trigger runs both jobs declared on it, one
            // failing does not stop the other; the half-hourly one runs alone.
            let report = edge::run_cron("0 3 * * *");
            let mut ran: Vec<(String, String)> = report["ran"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| (r["job"].as_str().unwrap().to_string(), r["status"].as_str().unwrap().to_string()))
                .collect();
            ran.sort();
            assert_eq!(
                ran,
                [
                    ("GrumpyCronJob".to_string(), "failed".to_string()),
                    ("NightlyProbeJob".to_string(), "done".to_string())
                ],
                "{report}"
            );
            assert!(report.to_string().contains("not today"), "{report}");
            let report = edge::run_cron("*/30 * * * *");
            assert_eq!(report["ran"][0]["job"], "HourlyProbeJob", "{report}");
            assert_eq!(report["ran"].as_array().unwrap().len(), 1, "{report}");
            assert!(edge::run_cron("1 2 * * *")["ran"].as_array().unwrap().is_empty());

            // The LiveView client revalidates (no-cache + an ETag of its text),
            // so a fixed client reaches browsers at once.
            let client = edge::handle(EdgeRequest {
                method: "GET".to_string(),
                path: "/live/client.js".to_string(),
                ..Default::default()
            });
            assert_eq!(client.status, 200);
            let header = |r: &edge::EdgeResponse, name: &str| {
                r.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.clone())
            };
            assert_eq!(header(&client, "cache-control").as_deref(), Some("no-cache"));
            let etag = header(&client, "etag").expect("an ETag");
            let again = edge::handle(EdgeRequest {
                method: "GET".to_string(),
                path: "/live/client.js".to_string(),
                headers: vec![("if-none-match".to_string(), etag)],
                ..Default::default()
            });
            assert_eq!(again.status, 304);
            assert!(again.body.is_empty());

            // A handler that raises answers the production 500 page, and the next
            // request is served as usual. On wasm the error path used to read
            // std's clock (`tenant_writer::Stats::problem_now`) and panic.
            let (status, body) = get("/probe/boom", "");
            assert_eq!(status, 500);
            assert!(body.contains("500 Internal Server Error"), "{body}");
            assert_eq!(get("/api/info", "").0, 200);

            // Mail over HTTP from a handler: the request reaches the provider.
            let (port, received) = accept_one();
            let (status, body) = get("/probe/mail", &format!("url=http://127.0.0.1:{port}/send"));
            assert_eq!(status, 200, "{body}");
            let request = received.join().unwrap();
            assert!(request.starts_with("POST /send"), "{request}");
            assert!(request.contains("\"subject\":\"From the edge\""), "{request}");
            assert!(request.to_ascii_lowercase().contains("authorization: bearer k-edge"), "{request}");

            // deliver_later on the edge is a Cloudflare Queue message; the
            // Worker's queue() handler then sends it, through the same road.
            let queued = sent.0.lock().unwrap().len();
            let (port, received) = accept_one();
            let (status, body) =
                get("/probe/mail", &format!("url=http://127.0.0.1:{port}/send&later=1"));
            assert_eq!(status, 200, "{body}");
            let job = sent.0.lock().unwrap()[queued].1.clone();
            assert_eq!(job["handler"], "__MailDelivery", "{job}");
            let report = edge::run_job(&job.to_string(), 1);
            assert_eq!(report["status"], "done", "{report}");
            let request = received.join().unwrap();
            assert!(request.contains("Later from the edge"), "{request}");

            // The instant-navigation script every page links to.
            let (status, body) = get("/__soli/nav.js", "v=1");
            assert_eq!(status, 200);
            assert!(
                body.contains("soli:load"),
                "{}",
                &body[..80.min(body.len())]
            );
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn refuses_to_boot_a_folder_that_is_not_an_app() {
    // Nothing is mounted in this process yet, so this reads the real disk.
    let err = edge::boot(Path::new("/definitely/not/a/soli/app")).unwrap_err();
    assert!(err.to_string().contains("not a Soli app"), "{err}");
}

/// The Worker's LiveView socket answers the app's own origin and no other:
/// WebSockets are not held to the same-origin policy, and the visitor's
/// cookie goes along with an upgrade another site starts. The script runs
/// `liveSocket` as it is written in edge/js/worker.js, under Node.
#[test]
fn the_edge_live_socket_refuses_another_sites_origin() {
    let Some(lines) = under_node("live_socket_origin.mjs") else {
        return;
    };
    assert_eq!(
        lines,
        [
            "same origin: 200 room=null session=session of undefined",
            "another site: 403 room=- session=-",
            "a look-alike host: 403 room=- session=-",
            "a malformed origin: 403 room=- session=-",
            "a declared second host: 200 room=null session=session of undefined",
            "no origin (not a browser): 200 room=null session=session of undefined",
            "the cookie goes to the server's rules: 200 room=null \
             session=session of session_id=a; __Host-session_id=b",
            "a client-written session header: 200 room=null session=session of undefined",
            "a client-written room header: 200 room=null session=session of undefined",
        ]
    );
}

/// A panic takes the wasm instance with it. What was queued behind it runs on
/// a fresh one instead of failing on none, and still one at a time.
#[test]
fn requests_queued_behind_a_panic_are_served() {
    let Some(lines) = under_node("panic_queue.mjs") else {
        return;
    };
    assert_eq!(
        lines,
        [
            "answers: 200 500 200 200 200",
            "boots: 2",
            "most at once: 1"
        ]
    );
}

/// The Durable Object of a LiveView: `connect` on every socket, and nothing
/// kept once the last one has been gone for the grace `soli serve` gives.
#[test]
fn a_live_object_connects_every_socket_and_does_not_outlive_them() {
    let Some(lines) = under_node("live_object.mjs") else {
        return;
    };
    let grace = solilang::live::view::DETACHED_GRACE.as_secs();
    assert_eq!(
        lines,
        [
            "frames: mount?id=1 connect?id=2",
            "second socket: Render Patch",
            "kept: <p>id=2</p>",
            "one left, alarm: none",
            "event to the one left: Patch",
            &format!("none left, alarm: {grace}"),
            "back, alarm: none, last frame: connect?id=3",
            "an alarm with a socket open keeps: 1",
            "after the grace: 0",
            &format!("failed connect, alarm: {grace}"),
        ]
    );
}

/// The lines a script of tests/edge/ prints; `None` where there is no Node
/// (the build server) — CI requires it.
fn under_node(script: &str) -> Option<Vec<String>> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/edge")
        .join(script);
    let Ok(output) = std::process::Command::new("node").arg(path).output() else {
        solilang::platform::test_skip::skip("node", "node is not installed");
        return None;
    };
    let text = String::from_utf8_lossy(&output.stdout).to_string();
    assert!(
        output.status.success(),
        "{text}{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Some(text.lines().map(str::to_string).collect())
}

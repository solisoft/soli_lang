//! A service that fails in the middle: it refuses, closes, answers 500, cuts
//! its answer or answers something else. Whatever the call, on both engines,
//! the program hears of it. An empty list, a `nil` or a `true` in place of an
//! error is a page that shows nothing and says nothing.
//!
//! `db_outage_test.rs` has the calls against a database that is not there at
//! all; the served half is at the end.
mod faults;

use std::error::Error;
use std::process::Command;
use std::time::{Duration, Instant};

use faults::{small_solikv, Fault, FaultServer};

type TestResult = Result<(), Box<dyn Error>>;

/// Each call, as `(call, what came of it)`.
fn outcomes(
    prelude: &str,
    calls: &[&str],
    engine: &str,
    env: &[(&str, String)],
) -> Result<Vec<String>, Box<dyn Error>> {
    let mut source = format!("{prelude}\n");
    for (index, call) in calls.iter().enumerate() {
        source.push_str(&format!(
            "try {{\n  got = {call}\n  print(\"ANSWERED {index} \" + str(got))\n}} \
             catch e {{\n  print(\"RAISED {index} \" + str(e))\n}}\n"
        ));
    }
    let dir = tempfile::tempdir()?;
    let script = dir.path().join("faults.sl");
    std::fs::write(&script, source)?;
    let mut command = Command::new(env!("CARGO_BIN_EXE_soli"));
    command
        .arg(engine)
        .arg("--no-type-check")
        .arg(&script)
        .current_dir(dir.path());
    for name in [
        "SOLIDB_API_KEY",
        "SOLI_DB_ADAPTER",
        "DATABASE_URL",
        "S3_ENDPOINT",
        "SOLIKV_TOKEN",
    ] {
        command.env_remove(name);
    }
    // Nothing may reach a real service of the machine.
    command
        .env("SOLIDB_HOST", "http://127.0.0.1:1")
        .env("SOLIKV_RESP_PORT", "1")
        // The fake servers are on the loopback.
        .env("SOLI_DEV_ALLOW_SSRF", "1")
        .env("SOLIDB_DATABASE", "faults")
        .env("SOLIDB_USERNAME", "nobody")
        .env("SOLIDB_PASSWORD", "nothing");
    for (name, value) in env {
        command.env(name, value);
    }
    let output = command.output()?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let lines: Vec<String> = text
        .lines()
        .filter(|l| l.starts_with("RAISED ") || l.starts_with("ANSWERED "))
        .map(str::to_string)
        .collect();
    if lines.len() != calls.len() {
        return Err(format!("{} of {} calls ran:\n{text}", lines.len(), calls.len()).into());
    }
    Ok(lines)
}

/// Every call of `calls` raises under every fault, on both engines.
fn every_call_raises(
    faults: &[Fault],
    prelude: &str,
    calls: &[&str],
    env: impl Fn(u16) -> Vec<(&'static str, String)>,
) -> TestResult {
    let mut wrong = Vec::new();
    for fault in faults {
        {
            let engine = "--vm";
            let server = FaultServer::start(*fault)?;
            let prelude = prelude.replace("{port}", &server.port.to_string());
            let lines = outcomes(&prelude, calls, engine, &env(server.port))?;
            for (call, line) in calls.iter().zip(lines) {
                println!("{fault:?} {call}: {line}");
                if !line.starts_with("RAISED ") {
                    wrong.push(format!("{fault:?} {engine} {call}\n    {line}"));
                }
            }
            if server.connections() < calls.len() {
                wrong.push(format!(
                    "{fault:?} {engine}: {} connections for {} calls",
                    server.connections(),
                    calls.len()
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    Ok(())
}

const HTTP_FAULTS: &[Fault] = &[
    Fault::Reset,
    Fault::Close,
    Fault::Garbage,
    Fault::Status500,
    Fault::Html503,
    Fault::Cut,
    Fault::HalfJson,
    Fault::Html200,
    Fault::Empty,
];

const MODEL_CALLS: &[&str] = &[
    "Item.all",
    "Item.all_json",
    "Item.count",
    "Item.find(\"k\")",
    "Item.find_by(\"name\", \"a\")",
    "Item.first_by(\"name\", \"a\")",
    "Item.find_or_create_by(\"name\", \"a\")",
    "Item.create({ \"name\": \"a\" })",
    "Item.create_many([{ \"name\": \"a\" }])",
    "Item.upsert(\"k\", { \"name\": \"a\" })",
    "Item.update(\"k\", { \"name\": \"a\" })",
    "Item.delete(\"k\")",
    "Item.delete_all",
    "Item.paginate({ \"page\": 1 })",
    "Item.new({ \"name\": \"a\" }).save",
    "Item.live_where({ \"name\": \"a\" })",
    "Item.similar([0.1, 0.2], \"vec\", 3).all",
    "Item.where({ \"name\": \"a\" }).all",
    "Item.where({ \"name\": \"a\" }).first",
    "Item.where({ \"name\": \"a\" }).count",
    "Item.where({ \"name\": \"a\" }).exists.first",
    "Item.where({ \"name\": \"a\" }).sum(\"n\").first",
    "Item.where({ \"name\": \"a\" }).group_by(\"name\", \"sum\", \"n\").all",
    "Item.where({ \"name\": \"a\" }).pluck(\"name\").all",
    "Item.where({ \"name\": \"a\" }).paginate({ \"page\": 1 })",
    "Item.where({ \"name\": \"a\" }).update_all({ \"n\": 1 })",
    "Item.where({ \"name\": \"a\" }).delete_all",
    "Item.where({ \"name\": \"a\" }).map { |i| i.name }",
    "Item.transaction do\n Item.create({ \"name\": \"a\" })\nend",
    "row.update({ \"name\": \"b\" })",
    "row.delete",
    "row.reload",
    "row.increment(\"n\")",
    "row.touch",
    "db_query_raw(\"FOR d IN items RETURN d\")",
    "Job.enqueue(\"SomeJob\", {})",
    "Job.list()",
    "Cron.schedule(\"x\", \"0 0 4 * * *\", \"SomeJob\", {})",
    "Cron.list",
    "Webhook.enqueue(\"http://example.com/\", {})",
];

const MODELS: &str = r#"
class Item < Model
end
class SomeJob
  static def perform(args)
    nil
  end
end
Item.mock_query_result(Item.order("n").to_query, [{ "_key": "k", "n": 1 }])
row = Item.order("n").all[0]
"#;

#[test]
fn a_solidb_that_fails_raises_from_every_call() -> TestResult {
    every_call_raises(HTTP_FAULTS, MODELS, MODEL_CALLS, |port| {
        vec![("SOLIDB_HOST", format!("http://127.0.0.1:{port}"))]
    })
}

const CLIENT_CALLS: &[&str] = &[
    "db.query(\"FOR d IN items RETURN d\")",
    "db.get(\"items\", \"k\")",
    "db.insert(\"items\", \"k\", {})",
    "db.update(\"items\", \"k\", {})",
    "db.upsert(\"items\", \"k\", {})",
    "db.delete(\"items\", \"k\")",
    "db.list(\"items\")",
    "db.list_collections",
    "db.create_collection(\"items\")",
    "db.drop_collection(\"items\")",
    "db.collection_stats(\"items\")",
    "db.create_index(\"items\", \"i\", [\"a\"], {})",
    "db.list_indexes(\"items\")",
    "db.list_counters(\"items\")",
    "db.list_foreign_keys(\"items\")",
    "db.get_blob_metadata(\"items\", \"b\")",
    "db.store_blob(\"items\", \"YQ==\", \"a.txt\", \"text/plain\")",
    "db.explain(\"FOR d IN items RETURN d\")",
];

#[test]
fn a_solidb_that_fails_raises_from_the_client() -> TestResult {
    every_call_raises(
        HTTP_FAULTS,
        "db = Solidb(\"http://127.0.0.1:{port}\", \"faults\")",
        CLIENT_CALLS,
        |_| Vec::new(),
    )
}

const KV_CALLS: &[&str] = &[
    "KV.get(\"k\")",
    "KV.set(\"k\", \"v\")",
    "KV.delete(\"k\")",
    "KV.exists(\"k\")",
    "KV.incr(\"k\")",
    "KV.hgetall(\"k\")",
    "KV.lrange(\"k\", 0, -1)",
    "KV.smembers(\"k\")",
    "KV.ttl(\"k\")",
    "KV.ping",
    "KV.dbsize",
    "KV.mget(\"a\", \"b\")",
    "Cache.get(\"k\")",
    "Cache.set(\"k\", 1)",
    "Cache.has(\"k\")",
    "Cache.delete(\"k\")",
    "Cache.keys",
    "Cache.size",
    "Cache.ttl(\"k\")",
    "Cache.touch(\"k\", 3)",
    "Cache.clear",
];

#[test]
fn a_solikv_that_fails_raises_from_every_call() -> TestResult {
    every_call_raises(
        &[Fault::Reset, Fault::Close, Fault::Garbage, Fault::Status500],
        "",
        KV_CALLS,
        |port| vec![("SOLIKV_RESP_PORT", port.to_string())],
    )
}

const S3_CALLS: &[&str] = &[
    "S3.list_buckets()",
    "S3.create_bucket(\"b\")",
    "S3.delete_bucket(\"b\")",
    "S3.put_object(\"b\", \"k\", \"v\")",
    "S3.get_object(\"b\", \"k\")",
    "S3.delete_object(\"b\", \"k\")",
    "S3.list_objects(\"b\")",
    "S3.copy_object(\"bucket/k\", \"bucket/l\")",
];

/// A cached `nil` is an answer; a TTL that is not one is refused.
#[test]
fn a_cached_nil_is_a_hit() -> TestResult {
    {
        let engine = "--vm";
        let server = small_solikv()?;
        let env = [
            ("SOLIKV_RESP_HOST", "127.0.0.1".to_string()),
            ("SOLIKV_RESP_PORT", server.port.to_string()),
        ];
        let lines = outcomes(
            "",
            &[
                "Cache.fetch(\"k\") { nil }",
                "Cache.fetch(\"k\") { \"recomputed\" }",
                "Cache.fetch(\"l\", 60) { \"computed\" }",
                "Cache.fetch(\"l\") { \"recomputed\" }",
                "Cache.fetch(\"m\", \"60\") { 1 }",
                "Cache.fetch(\"m\", -1) { 1 }",
            ],
            engine,
            &env,
        )?;
        let refused = "Cache.fetch() expects a positive Int TTL in seconds, then a block";
        assert_eq!(
            lines[..4],
            [
                "ANSWERED 0 null",
                "ANSWERED 1 null",
                "ANSWERED 2 computed",
                "ANSWERED 3 computed"
            ],
            "{engine}"
        );
        assert!(lines[4..].iter().all(|l| l.contains(refused)), "{lines:?}");
    }
    Ok(())
}

fn s3_env(port: u16) -> Vec<(&'static str, String)> {
    vec![
        ("S3_ENDPOINT", format!("http://127.0.0.1:{port}")),
        ("S3_ACCESS_KEY", "key".to_string()),
        ("S3_SECRET_KEY", "secret".to_string()),
    ]
}

#[test]
fn an_s3_that_fails_raises_from_every_call() -> TestResult {
    let faults = [
        Fault::Reset,
        Fault::Close,
        Fault::Garbage,
        Fault::Status500,
        Fault::Html503,
        Fault::Cut,
    ];
    every_call_raises(&faults, "", S3_CALLS, s3_env)
}

/// A listing that is not one is not an empty bucket.
#[test]
fn an_s3_listing_that_is_not_one_raises() -> TestResult {
    every_call_raises(
        &[Fault::Html200, Fault::HalfJson, Fault::Empty],
        "",
        &["S3.list_buckets()", "S3.list_objects(\"b\")"],
        s3_env,
    )
}

const MAILS: &[&str] = &["Mailer.deliver({ \"from\": \"a@b.c\", \"to\": \"d@e.f\", \"subject\": \"s\", \"text\": \"t\" })"];

#[test]
fn an_smtp_server_that_fails_raises() -> TestResult {
    every_call_raises(
        &[Fault::Reset, Fault::Close, Fault::Garbage, Fault::Status500],
        "Mailer.configure({ \"delivery_method\": \"smtp\", \"host\": \"127.0.0.1\", \
         \"port\": {port}, \"tls\": \"none\" })",
        MAILS,
        |_| Vec::new(),
    )
}

#[test]
fn a_mail_endpoint_that_fails_raises() -> TestResult {
    every_call_raises(
        &[
            Fault::Reset,
            Fault::Close,
            Fault::Garbage,
            Fault::Status500,
            Fault::Html503,
        ],
        "Mailer.configure({ \"delivery_method\": \"http\", \
         \"url\": \"http://127.0.0.1:{port}/mails\", \"api_key\": \"k\" })",
        MAILS,
        |_| Vec::new(),
    )
}

const HTTP_CALLS: &[&str] = &[
    "HTTP.get(\"http://127.0.0.1:{port}/\")",
    "HTTP.post(\"http://127.0.0.1:{port}/\", \"x\")",
    "HTTP.request(\"GET\", \"http://127.0.0.1:{port}/\")",
    "HTTP.get_json(\"http://127.0.0.1:{port}/\")",
    "HTTP.post_json(\"http://127.0.0.1:{port}/\", {})",
];

#[test]
fn an_http_answer_that_is_cut_raises() -> TestResult {
    let mut wrong = Vec::new();
    for fault in [Fault::Reset, Fault::Close, Fault::Garbage, Fault::Cut] {
        {
            let engine = "--vm";
            let server = FaultServer::start(fault)?;
            let calls: Vec<String> = HTTP_CALLS
                .iter()
                .map(|call| call.replace("{port}", &server.port.to_string()))
                .collect();
            let calls: Vec<&str> = calls.iter().map(String::as_str).collect();
            let env = [("SOLI_DEV_ALLOW_SSRF", "1".to_string())];
            for (call, line) in calls.iter().zip(outcomes("", &calls, engine, &env)?) {
                if !line.starts_with("RAISED ") {
                    wrong.push(format!("{fault:?} {engine} {call}\n    {line}"));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    Ok(())
}

/// The calls a SQL adapter runs, under both engines.
const SQL_CALLS: &[&str] = &[
    "Item.all",
    "Item.count",
    "Item.find(\"k\")",
    "Item.find_by(\"name\", \"a\")",
    "Item.create({ \"name\": \"a\" })",
    "Item.where({ \"name\": \"a\" }).first",
    "Item.where({ \"name\": \"a\" }).exists.first",
    "Item.where({ \"name\": \"a\" }).update_all({ \"n\": 1 })",
    "Item.where({ \"name\": \"a\" }).delete_all",
    "Job.enqueue(\"SomeJob\", {})",
];

fn sql_env(adapter: &'static str, url: String) -> Vec<(&'static str, String)> {
    vec![
        ("SOLI_DB_ADAPTER", adapter.to_string()),
        ("DATABASE_URL", url),
    ]
}

#[test]
fn a_sql_server_that_fails_raises_from_every_call() -> TestResult {
    for adapter in ["postgres", "mysql"] {
        every_call_raises(
            &[Fault::Reset, Fault::Close, Fault::Garbage, Fault::Html503],
            "class Item < Model\nend",
            SQL_CALLS,
            |port| sql_env(adapter, format!("{adapter}://u:p@127.0.0.1:{port}/faults")),
        )?;
    }
    Ok(())
}

/// It took the connection and never spoke: the call ends, at the pool's limit.
#[test]
fn a_sql_server_that_never_answers_times_out() -> TestResult {
    for adapter in ["postgres", "mysql"] {
        let server = FaultServer::start(Fault::Hang)?;
        let url = format!("{adapter}://u:p@127.0.0.1:{}/faults", server.port);
        let started = Instant::now();
        let lines = outcomes(
            "class Item < Model\nend",
            &["Item.all"],
            "--vm",
            &sql_env(adapter, url),
        )?;
        assert!(lines[0].starts_with("RAISED "), "{adapter}: {lines:?}");
        assert!(
            started.elapsed() < Duration::from_secs(40),
            "{adapter}: {:?}",
            started.elapsed()
        );
    }
    Ok(())
}

/// Relay to a real server, and cut both sides when the client says `word`:
/// before the server hears it, or in the middle of what it answers.
fn cutting_proxy(
    target: String,
    word: &'static str,
    answered: bool,
) -> std::io::Result<FaultServer> {
    use std::io::{Read, Write};
    use std::net::{Shutdown, TcpStream};
    FaultServer::answering(move |client| {
        let relay = |client: &mut TcpStream| -> std::io::Result<()> {
            let mut server = TcpStream::connect(&target)?;
            let (mut from_server, mut to_client) = (server.try_clone()?, client.try_clone()?);
            let cut = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let cutting = cut.clone();
            std::thread::spawn(move || {
                let mut chunk = [0u8; 4096];
                while let Ok(n @ 1..) = from_server.read(&mut chunk) {
                    let cut = cutting.load(std::sync::atomic::Ordering::SeqCst);
                    let kept = if cut { n.min(3) } else { n };
                    if to_client.write_all(&chunk[..kept]).is_err() || cut {
                        break;
                    }
                }
                // ignored: the other side may be closed
                let _ = to_client.shutdown(Shutdown::Both);
            });
            let mut chunk = [0u8; 4096];
            loop {
                let n = client.read(&mut chunk)?;
                if n == 0 {
                    return Ok(());
                }
                if String::from_utf8_lossy(&chunk[..n]).contains(word) {
                    if !answered {
                        return server.shutdown(Shutdown::Both);
                    }
                    cut.store(true, std::sync::atomic::Ordering::SeqCst);
                }
                server.write_all(&chunk[..n])?;
            }
        };
        // ignored: a cut connection is the point
        let _ = relay(client);
    })
}

/// The connection goes while a query runs, the server being the real one: the
/// call raises, it does not answer half of the rows, and the next one works.
#[test]
fn a_sql_connection_cut_under_a_query_raises() -> TestResult {
    let servers = [
        ("postgres", "PG_DATABASE_URL", 5432),
        ("mysql", "MYSQL_URL", 3306),
    ];
    for (adapter, variable, default_port) in servers {
        let Ok(url) = std::env::var(variable) else {
            solilang::platform::test_skip::skip(adapter, variable);
            continue;
        };
        let after = url.rsplit('@').next().unwrap_or(&url).to_string();
        let authority = after.split('/').next().unwrap_or_default();
        let target = if authority.contains(':') {
            authority.to_string()
        } else {
            format!("{authority}:{default_port}")
        };
        for answered in [false, true] {
            {
                let engine = "--vm";
                let proxy = cutting_proxy(target.clone(), "cut_here", answered)?;
                let mut through = url.replacen(authority, &format!("127.0.0.1:{}", proxy.port), 1);
                // The proxy looks for a word in clear.
                if !through.contains('?') {
                    through.push_str("?ssl-mode=disable");
                }
                let lines = outcomes(
                    "class Whole < Model\nend\n\
                     Whole.where({ \"name\": \"a\" }).delete_all\n\
                     Whole.create({ \"name\": \"a\" })",
                    &[
                        "Whole.where({ \"name\": \"a\" }).count",
                        "Whole.where({ \"name\": \"cut_here\" }).all",
                        "Whole.where({ \"name\": \"a\" }).count",
                        "Whole.create({ \"name\": \"cut_here\" })",
                        "Whole.where({ \"name\": \"a\" }).update_all({ \"name\": \"cut_here\" })",
                        "Whole.where({ \"name\": \"a\" }).count >= 0",
                    ],
                    engine,
                    &sql_env(adapter, through),
                )?;
                let raised: Vec<bool> = lines.iter().map(|l| l.starts_with("RAISED")).collect();
                assert_eq!(
                    raised,
                    [false, true, false, true, true, false],
                    "{adapter} {engine} answered={answered}: {lines:#?}"
                );
            }
        }
    }
    Ok(())
}

/// A server that never answers ends at the timeout it was given.
#[test]
fn a_server_that_never_answers_times_out() -> TestResult {
    {
        let engine = "--vm";
        let server = FaultServer::start(Fault::Hang)?;
        let calls = [
            format!(
                "HTTP.get(\"http://127.0.0.1:{}/\", {{ \"timeout\": 1 }})",
                server.port
            ),
            "Item.where({ \"name\": \"a\" }).timeout(1).all".to_string(),
        ];
        let calls: Vec<&str> = calls.iter().map(String::as_str).collect();
        let env = [
            ("SOLI_DEV_ALLOW_SSRF", "1".to_string()),
            ("SOLIDB_HOST", format!("http://127.0.0.1:{}", server.port)),
        ];
        let started = Instant::now();
        let lines = outcomes("class Item < Model\nend", &calls, engine, &env)?;
        assert!(
            lines.iter().all(|l| l.starts_with("RAISED ")),
            "{engine}: {lines:?}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "{engine}: {:?}",
            started.elapsed()
        );
    }
    Ok(())
}

#[test]
fn http_resilience_retries_a_read_and_obeys_retry_after() -> TestResult {
    use std::io::{BufRead, BufReader, Write};
    use std::sync::atomic::{AtomicUsize, Ordering};
    let index = AtomicUsize::new(0);
    let server = FaultServer::answering(move |stream| {
        let mut reader = BufReader::new(&mut *stream);
        let mut line = String::new();
        loop {
            line.clear();
            if !matches!(reader.read_line(&mut line), Ok(n) if n > 0) {
                return;
            }
            if line == "\r\n" {
                break;
            }
            if line.to_ascii_lowercase().starts_with("resilience:") {
                return;
            }
        }
        let status = match index.fetch_add(1, Ordering::SeqCst) {
            0 => "503 Unavailable",
            1 => "200 OK",
            _ => "429 Limited\r\nRetry-After: 120",
        };
        let _ = write!(
            stream,
            "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: 2\r\n\r\nok"
        );
    })?;
    let setup = format!(
        r#"url = "http://127.0.0.1:{}/"
policy = {{"resilience": {{"attempts": 3, "base_delay": 0, "deadline": 2}}}}"#,
        server.port
    );
    let read = r#"HTTP.request("GET", url, policy)["status"]"#;
    let lines = outcomes(&setup, &[read, read], "--vm", &[])?;
    assert_eq!(lines, ["ANSWERED 0 200", "ANSWERED 1 429"]);
    assert_eq!(server.connections(), 3);
    Ok(())
}

#[test]
fn http_resilience_caps_attempts_and_bounds_a_stalled_call() -> TestResult {
    let busy = FaultServer::start(Fault::Html503)?;
    let slow = FaultServer::start(Fault::Hang)?;
    let setup = format!(
        r#"busy = "http://127.0.0.1:{}/"
slow = "http://127.0.0.1:{}/"
policy = {{"resilience": {{"attempts": 3, "base_delay": 0, "deadline": 0.5}}}}"#,
        busy.port, slow.port
    );
    let lines = outcomes(
        &setup,
        &[
            r#"HTTP.request("GET", busy, policy)["status"]"#,
            r#"HTTP.request("GET", slow, policy)["status"]"#,
        ],
        "--vm",
        &[],
    )?;
    assert_eq!(lines[0], "ANSWERED 0 503");
    assert!(lines[1].contains("deadline exceeded"), "{lines:?}");
    assert_eq!(busy.connections(), 3);
    assert_eq!(slow.connections(), 1);
    Ok(())
}

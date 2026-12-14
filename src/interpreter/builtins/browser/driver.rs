//! The native driver stays dependency-free. The optional Playwright process
//! owns one browser per worker and a new context per test.
use super::{active_viewport, json, Viewport, HEADED};
use crate::cdp::Browser as Chrome;
use serde_json::Value as Json;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{atomic::Ordering, mpsc, OnceLock};
use std::time::{Duration, Instant};

#[derive(Default)]
pub struct BrowserOptions {
    pub engine: Option<String>,
    pub trace: bool,
    pub video: bool,
    pub update_snapshots: bool,
}

static OPTIONS: OnceLock<BrowserOptions> = OnceLock::new();
pub fn configure(options: BrowserOptions) -> Result<(), String> {
    if let Some(engine) = &options.engine {
        if !matches!(
            engine.as_str(),
            "chromium" | "firefox" | "webkit" | "playwright"
        ) {
            return Err(format!(
                "unknown browser {engine}. Choose chromium, playwright, firefox or webkit"
            ));
        }
    }
    OPTIONS
        .set(options)
        // ignored: OnceLock returns the rejected options, not a diagnostic.
        .map_err(|_| "browser options already set".to_owned())
}
pub(super) fn options() -> &'static BrowserOptions {
    OPTIONS.get_or_init(Default::default)
}
pub fn uses_playwright() -> bool {
    let opts = options();
    opts.video
        || opts.trace
        || matches!(
            opts.engine.as_deref(),
            Some("firefox" | "webkit" | "playwright")
        )
}
pub(super) fn engine() -> &'static str {
    match options().engine.as_deref() {
        Some("firefox") => "firefox",
        Some("webkit") => "webkit",
        _ => "chromium",
    }
}

pub(super) enum Browser {
    Native(Box<Chrome>),
    Playwright(Bridge),
}

pub(super) struct Bridge {
    child: Child,
    input: ChildStdin,
    replies: mpsc::Receiver<String>,
}
impl Bridge {
    fn launch() -> Result<Self, String> {
        let mut command = Command::new("node");
        command
            .args(["-e", include_str!("playwright.cjs")])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        crate::platform::process::arm_parent_death(&mut command);
        let mut child = command
            .spawn()
            .map_err(|e| format!("Playwright requires node and npm install -D playwright: {e}"))?;
        let input = child.stdin.take().ok_or("missing Playwright input")?;
        let output = child.stdout.take().ok_or("missing Playwright output")?;
        let (tx, replies) = mpsc::sync_channel(1);
        std::thread::spawn(move || {
            for line in BufReader::new(output).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        Ok(Self {
            child,
            input,
            replies,
        })
    }
    fn call(&mut self, op: &str, args: Json) -> Result<Json, String> {
        writeln!(self.input, "{}", json!({"op":op,"args":args})).map_err(|e| e.to_string())?;
        let line = self
            .replies
            .recv_timeout(Duration::from_secs(35))
            .map_err(|e| {
                // ignored: the bridge may have exited before the reply timed out.
                let _ = self.child.kill();
                format!("Playwright {op}: {e}")
            })?;
        let mut reply: Json =
            serde_json::from_str(&line).map_err(|e| format!("invalid Playwright reply: {e}"))?;
        if let Some(message) = reply["error"].as_str() {
            return Err(format!("Playwright {op}: {message}"));
        }
        Ok(reply["value"].take())
    }
    fn run(&mut self, op: &str, args: Json) -> Result<(), String> {
        self.call(op, args).map(drop)
    }
}
impl Drop for Bridge {
    fn drop(&mut self) {
        // ignored: a disconnected bridge cannot acknowledge shutdown.
        let _ = self.run("shutdown", Json::Null);
        // ignored: shutdown may already have terminated the child.
        let _ = self.child.kill();
        // ignored: Drop cannot propagate a failure to reap the child.
        let _ = self.child.wait();
    }
}

fn metrics(v: Viewport) -> Json {
    json!({"width":v.width,"height":v.height,"scale":v.scale,"mobile":v.mobile})
}

impl Browser {
    pub(super) fn launch() -> Result<Self, String> {
        let mut browser = if uses_playwright() {
            Self::Playwright(Bridge::launch()?)
        } else {
            Self::Native(Box::new(Chrome::launch(HEADED.load(Ordering::SeqCst))?))
        };
        browser.start(false)?;
        Ok(browser)
    }
    pub(super) fn start(&mut self, reuse: bool) -> Result<(), String> {
        let viewport = active_viewport();
        match self {
            Self::Native(b) => {
                if reuse {
                    b.fresh_context()?;
                }
                self.viewport(viewport)
            }
            Self::Playwright(p) => {
                let mut args = json!({"engine":engine(),"headed":HEADED.load(Ordering::SeqCst),"viewport":metrics(viewport),
                    "chrome":crate::platform::browser::find_chrome()});
                if options().trace || options().video {
                    let dir = super::artifacts::directory()?;
                    if options().trace {
                        args["trace"] = json!(dir.join("trace.zip"));
                    }
                    if options().video {
                        args["video"] = json!(dir);
                    }
                }
                p.run("start", args)
            }
        }
    }
    pub(super) fn end(&mut self) -> Result<(), String> {
        match self {
            Self::Native(b) => b.dispose_context(),
            Self::Playwright(p) => p.run("end", Json::Null),
        }
    }
    pub(super) fn viewport(&mut self, v: Viewport) -> Result<(), String> {
        match self {
            Self::Native(b) => b.set_viewport(v.width, v.height, v.scale, v.mobile),
            Self::Playwright(p) => p.run("viewport", metrics(v)),
        }
    }
    pub(super) fn evaluate(&mut self, expr: &str) -> Result<Json, String> {
        match self {
            Self::Native(b) => b.evaluate(expr),
            Self::Playwright(p) => p.call("evaluate", json!(expr)),
        }
    }
    pub(super) fn wait_until(&mut self, expr: &str, timeout: Duration) -> Result<(), String> {
        if let Self::Native(b) = self {
            return b.wait_until(expr, timeout);
        }
        let start = Instant::now();
        loop {
            if self.evaluate(expr).is_ok_and(|v| v == true) {
                return Ok(());
            }
            if start.elapsed() >= timeout {
                return Err(format!("timeout waiting for {expr}"));
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }
    pub(super) fn navigate(&mut self, url: &str) -> Result<(), String> {
        match self {
            Self::Native(b) => b.navigate(url),
            Self::Playwright(p) => p.run("navigate", json!(url)),
        }
    }
    pub(super) fn click_at(&mut self, x: f64, y: f64) -> Result<(), String> {
        match self {
            Self::Native(b) => b.click_at(x, y),
            Self::Playwright(p) => p.run("click", json!([x, y])),
        }
    }
    pub(super) fn press_key(&mut self, key: &str, modifiers: u32) -> Result<(), String> {
        match self {
            Self::Native(b) => b.press_key(key, modifiers),
            Self::Playwright(p) => {
                let chord = [(1, "Alt+"), (2, "Control+"), (4, "Meta+"), (8, "Shift+")]
                    .into_iter()
                    .filter(|(bit, _)| modifiers & bit != 0)
                    .map(|(_, name)| name)
                    .collect::<String>()
                    + key;
                p.run("press", json!(chord))
            }
        }
    }
    pub(super) fn insert_text(&mut self, s: &str) -> Result<(), String> {
        match self {
            Self::Native(b) => b.insert_text(s),
            Self::Playwright(p) => p.run("insert", json!(s)),
        }
    }
    pub(super) fn set_cookie(&mut self, name: &str, value: &str, url: &str) -> Result<(), String> {
        match self {
            Self::Native(b) => b.set_cookie(name, value, url),
            Self::Playwright(p) => p.run("cookie", json!({"name":name,"value":value,"url":url})),
        }
    }
    pub(super) fn cookies(&mut self, url: &str) -> Result<Vec<(String, String)>, String> {
        match self {
            Self::Native(b) => b.cookies(url),
            Self::Playwright(p) => {
                serde_json::from_value(p.call("cookies", json!(url))?).map_err(|e| e.to_string())
            }
        }
    }
    pub(super) fn screenshot(&mut self) -> Result<Vec<u8>, String> {
        use base64::Engine;
        match self {
            Self::Native(b) => b.screenshot(),
            Self::Playwright(p) => base64::engine::general_purpose::STANDARD
                .decode(
                    p.call("screenshot", Json::Null)?
                        .as_str()
                        .ok_or("missing screenshot")?,
                )
                .map_err(|e| e.to_string()),
        }
    }
    pub(super) fn errors(&mut self) -> Result<Vec<String>, String> {
        match self {
            Self::Native(b) => {
                b.pump_events();
                Ok(b.page_errors().to_vec())
            }
            Self::Playwright(p) => {
                serde_json::from_value(p.call("errors", Json::Null)?).map_err(|e| e.to_string())
            }
        }
    }
    pub(super) fn send(&mut self, method: &str, params: Json) -> Result<Json, String> {
        match self {
            Self::Native(b) => b.send(method, params),
            Self::Playwright(p) if engine() == "chromium" => {
                p.call("cdp", json!({"method":method,"params":params}))
            }
            Self::Playwright(_) => Err(format!("{method} requires Chromium")),
        }
    }
    pub(super) fn mock_response(&mut self, url: String, reply: Json) -> Result<(), String> {
        match self {
            Self::Native(b) => b.mock_response(url, reply),
            Self::Playwright(p) => p.run("mock", json!({"url":url,"reply":reply})),
        }
    }
    pub(super) fn tab_count(&mut self) -> Result<usize, String> {
        match self {
            Self::Native(b) => b.tab_count(),
            Self::Playwright(p) => {
                serde_json::from_value(p.call("count", Json::Null)?).map_err(|e| e.to_string())
            }
        }
    }
    pub(super) fn tab(&mut self, index: Option<usize>) -> Result<(), String> {
        match self {
            Self::Native(b) => {
                if let Some(i) = index {
                    b.switch_tab(i)?
                } else {
                    b.new_tab()?
                }
                self.viewport(active_viewport())
            }
            Self::Playwright(p) => {
                p.run(if index.is_some() { "tab" } else { "newTab" }, json!(index))
            }
        }
    }
    pub(super) fn frame(&mut self, selector: Option<&str>) -> Result<(), String> {
        match self {
            Self::Native(b) => b.select_frame(selector),
            Self::Playwright(p) => p.run("frame", json!(selector)),
        }
    }
}

//! The score engraver, loaded from the application as WebAssembly.
//!
//! eui-score used to be compiled into this binary, so an application that
//! engraves on its server (Score: score.solisoft.net) waited for a Soli
//! release for every fix to its engraver, and had to pin the same revision
//! in its browser module. The application now ships the engraver itself:
//! `soli.toml` names a module built from eui-score at the app's own pin,
//!
//! ```toml
//! [eui]
//! score_wasm = "engraver/eui_score_server.wasm"
//! ```
//!
//! and `eui_score_*` (`score.rs`) and an older EUI client's pictures
//! (`tree.rs`) ask it. An application that names none engraves with the
//! module this Soli pins (`PINNED`): eui publishes it as a release asset,
//! and Soli downloads it the first time it is needed, holds it to the
//! digest pinned here and keeps it in `~/.cache/soli/engraver/`. The
//! engraver is eui's, under eui's licence (AGPL or commercial): it is not
//! part of this binary. The module's door is one function and JSON, no
//! bindings (ABI 1): `eui_alloc(len) -> ptr` for the request, `eui_call(ptr,
//! len) -> (ptr << 32 | len)` for the answer, `eui_free(ptr, len)` for both,
//! and `eui_abi() -> 1`. An answer is `{"ok": …}` or `{"err": message}`.
//!
//! The module is compiled once per file (and again when the file changes, so
//! a rebuilt engraver is picked up without a restart); each thread runs its
//! own instance, as a `Value` never leaves its thread. A fault inside the
//! engraver traps its instance: the call answers an error and the next one
//! starts a fresh instance.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;

use wasmtime::{Engine, Instance, Memory, Module, Store, TypedFunc};

/// The version of the door this host speaks.
pub const ABI: u32 = 1;

/// A module file as it was when compiled: its modified time and length.
type Stamp = (Option<SystemTime>, u64);

struct Compiled {
    stamp: Stamp,
    module: Module,
}

struct Running {
    stamp: Stamp,
    store: Store<()>,
    memory: Memory,
    alloc: TypedFunc<u32, u32>,
    free: TypedFunc<(u32, u32), ()>,
    call: TypedFunc<(u32, u32), u64>,
}

thread_local! {
    static RUNNING: RefCell<HashMap<PathBuf, Running>> = RefCell::new(HashMap::new());
}

fn engine() -> &'static Engine {
    static ENGINE: OnceLock<Engine> = OnceLock::new();
    ENGINE.get_or_init(Engine::default)
}

fn compiled() -> &'static Mutex<HashMap<PathBuf, Arc<Compiled>>> {
    static COMPILED: OnceLock<Mutex<HashMap<PathBuf, Arc<Compiled>>>> = OnceLock::new();
    COMPILED.get_or_init(|| Mutex::new(HashMap::new()))
}

/// `[eui] score_wasm` of the application at `root`, read once per root.
fn configured(root: &Path) -> Option<PathBuf> {
    static READ: OnceLock<Mutex<HashMap<PathBuf, Option<PathBuf>>>> = OnceLock::new();
    let read = READ.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(found) = read.lock().ok().and_then(|r| r.get(root).cloned()) {
        return found;
    }
    let named = std::fs::read_to_string(root.join("soli.toml"))
        .ok()
        .and_then(|text| text.parse::<toml::Value>().ok())
        .and_then(|t| {
            t.get("eui")?
                .get("score_wasm")?
                .as_str()
                .map(str::to_string)
        })
        .map(|p| root.join(p));
    if let Ok(mut r) = read.lock() {
        r.insert(root.to_path_buf(), named.clone());
    }
    named
}

/// The engraver this Soli engraves with for an application that names none
/// of its own: eui's `eui_score_server.wasm`, published under the tag
/// `tag` (eui's `.github/workflows/engraver.yml`), held to its sha256.
/// An application that ships its engraver names it, and moves its pin
/// without waiting for Soli.
pub struct Pin {
    /// The eui release tag, `engraver-<short sha>`.
    pub tag: &'static str,
    /// The module's sha256, hex.
    pub sha256: &'static str,
}

/// The engraver this Soli downloads.
pub const PINNED: Pin = Pin {
    tag: "engraver-3020119",
    sha256: "479d83503b45fe4c8e2fb956fe446712b685f75cbf8e28cac1333b482cce57cc",
};

/// Where eui publishes it; `SOLI_ENGRAVER_BASE_URL` names a mirror (the
/// digest is checked whichever host answers).
const RELEASES: &str = "https://github.com/solisoft/eui/releases/download";

/// The name the pinned module goes by among the compiled and the running.
const PINNED_NAME: &str = "<eui-score-server, downloaded>";

/// The engraver module of the application on this thread: the one its
/// `soli.toml` names, or the pinned one.
pub fn module_path() -> PathBuf {
    module_for(&crate::serve::tenant::app_root())
}

/// The engraver module of the application at `root`.
pub fn module_for(root: &Path) -> PathBuf {
    configured(root).unwrap_or_else(default_module)
}

/// What an application that names no module engraves with: the pinned
/// module — in this crate's unit tests, the docs site's, so that they
/// engrave without the network (the download has tests of its own).
fn default_module() -> PathBuf {
    #[cfg(test)]
    {
        PathBuf::from(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/www/engraver/eui_score_server.wasm"
        ))
    }
    #[cfg(not(test))]
    {
        PathBuf::from(PINNED_NAME)
    }
}

fn pinned(path: &Path) -> bool {
    path.as_os_str() == PINNED_NAME
}

fn stamp_of(path: &Path) -> Result<Stamp, String> {
    if pinned(path) {
        return Ok((None, 0));
    }
    let meta = std::fs::metadata(path)
        .map_err(|e| format!("score: the engraver {} cannot be read: {e}", path.display()))?;
    Ok((meta.modified().ok(), meta.len()))
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// `~/.cache/soli/engraver/` (`$XDG_CACHE_HOME/soli/engraver/`).
fn cache_dir() -> Result<PathBuf, String> {
    let base = match std::env::var("XDG_CACHE_HOME") {
        Ok(x) if !x.is_empty() => PathBuf::from(x),
        _ => PathBuf::from(
            std::env::var("HOME").map_err(|e| format!("no HOME to keep the engraver in: {e}"))?,
        )
        .join(".cache"),
    };
    Ok(base.join("soli").join("engraver"))
}

/// The pinned module's bytes: from the cache, else downloaded once — one
/// download for every thread that wants it at the same time.
fn pinned_bytes() -> Result<Vec<u8>, String> {
    let base = std::env::var("SOLI_ENGRAVER_BASE_URL")
        .ok()
        .map(|u| u.trim().trim_end_matches('/').to_string())
        .filter(|u| !u.is_empty())
        .unwrap_or_else(|| RELEASES.to_string());
    let url = format!("{base}/{}/eui_score_server.wasm", PINNED.tag);
    let dir = cache_dir().map_err(|e| format!("score: {e}"))?;
    // One download at a time, and a failed one not tried again for a
    // minute: offline, every score would otherwise wait for the timeout.
    static FETCHING: Mutex<Option<(std::time::Instant, String)>> = Mutex::new(None);
    let mut failed = FETCHING.lock().unwrap_or_else(|p| p.into_inner());
    if let Some((when, why)) = failed.as_ref() {
        if when.elapsed() < std::time::Duration::from_secs(60) {
            return Err(why.clone());
        }
    }
    let got = fetch_pinned(&url, PINNED.sha256, &dir);
    *failed = got
        .as_ref()
        .err()
        .map(|why| (std::time::Instant::now(), why.clone()));
    got
}

/// The module at `url` whose sha256 is `sha256`, kept in `dir`: read from
/// there when it holds those bytes, else downloaded, checked and put there.
fn fetch_pinned(url: &str, sha256: &str, dir: &Path) -> Result<Vec<u8>, String> {
    let short = sha256.get(..16).unwrap_or(sha256);
    let kept = dir.join(format!("eui_score_server-{short}.wasm"));
    if let Ok(bytes) = std::fs::read(&kept) {
        if sha256_hex(&bytes) == sha256 {
            return Ok(bytes);
        }
    }
    let offline = |why: String| {
        format!(
            "score: the engraver is downloaded on first use and this one could not be: {why}. \
             Offline, put eui's eui_score_server.wasm ({}) at {}, or name a module in soli.toml \
             ([eui] score_wasm)",
            PINNED.tag,
            kept.display()
        )
    };
    let bytes = download(url).map_err(offline)?;
    let got = sha256_hex(&bytes);
    if got != sha256 {
        return Err(format!(
            "score: the engraver downloaded from {url} is not the one this Soli pins \
             (sha256 {got}, expected {sha256}): refused"
        ));
    }
    std::fs::create_dir_all(dir)
        .map_err(|e| offline(format!("{} cannot be made: {e}", dir.display())))?;
    let tmp = dir.join(format!(".eui_score_server-{short}.{}", std::process::id()));
    let kept_ok = std::fs::write(&tmp, &bytes).and_then(|()| std::fs::rename(&tmp, &kept));
    if let Err(e) = kept_ok {
        // ignored: the module is in hand; it is fetched again next time.
        let _ = std::fs::remove_file(&tmp);
        eprintln!(
            "soli: the score engraver could not be kept in {}: {e}",
            dir.display()
        );
    }
    Ok(bytes)
}

/// A GET, off any async runtime: a blocking client inside a Tokio worker
/// panics, and the first score may be engraved on one.
fn download(url: &str) -> Result<Vec<u8>, String> {
    let url = url.to_string();
    eprintln!("soli: downloading the score engraver from {url}");
    std::thread::spawn(move || -> Result<Vec<u8>, String> {
        let client = reqwest::blocking::Client::builder()
            .user_agent("soli-engraver-fetch")
            .min_tls_version(reqwest::tls::Version::TLS_1_2)
            .timeout(std::time::Duration::from_secs(60))
            .build()
            .map_err(|e| e.to_string())?;
        let resp = client
            .get(&url)
            .send()
            .and_then(reqwest::blocking::Response::error_for_status)
            .map_err(|e| e.to_string())?;
        resp.bytes().map(|b| b.to_vec()).map_err(|e| e.to_string())
    })
    .join()
    // ignored: a panic's payload says no more than that the download panicked.
    .map_err(|_| "the download thread panicked".to_string())?
}

fn compile(path: &Path, stamp: Stamp) -> Result<Arc<Compiled>, String> {
    if let Some(hit) = compiled().lock().ok().and_then(|c| c.get(path).cloned()) {
        if hit.stamp == stamp {
            return Ok(hit);
        }
    }
    let bytes = if pinned(path) {
        pinned_bytes()?
    } else {
        std::fs::read(path)
            .map_err(|e| format!("score: the engraver {} cannot be read: {e}", path.display()))?
    };
    let module = Module::new(engine(), &bytes).map_err(|e| {
        format!(
            "score: the engraver {} is not a WebAssembly module: {e}",
            path.display()
        )
    })?;
    let fresh = Arc::new(Compiled { stamp, module });
    if let Ok(mut c) = compiled().lock() {
        c.insert(path.to_path_buf(), fresh.clone());
    }
    Ok(fresh)
}

fn start(path: &Path, c: &Compiled) -> Result<Running, String> {
    let fault =
        |e: wasmtime::Error| format!("score: the engraver {} cannot start: {e}", path.display());
    let mut store = Store::new(engine(), ());
    let instance = Instance::new(&mut store, &c.module, &[]).map_err(fault)?;
    let abi = instance
        .get_typed_func::<(), u32>(&mut store, "eui_abi")
        .map_err(fault)?
        .call(&mut store, ())
        .map_err(fault)?;
    if abi != ABI {
        return Err(format!(
            "score: the engraver {} speaks ABI {abi}, this Soli speaks {ABI}: rebuild it from an eui-score that matches",
            path.display()
        ));
    }
    let memory = instance
        .get_memory(&mut store, "memory")
        .ok_or_else(|| format!("score: the engraver {} exports no memory", path.display()))?;
    Ok(Running {
        stamp: c.stamp,
        memory,
        alloc: instance
            .get_typed_func(&mut store, "eui_alloc")
            .map_err(fault)?,
        free: instance
            .get_typed_func(&mut store, "eui_free")
            .map_err(fault)?,
        call: instance
            .get_typed_func(&mut store, "eui_call")
            .map_err(fault)?,
        store,
    })
}

fn ask(r: &mut Running, request: &[u8]) -> Result<Vec<u8>, wasmtime::Error> {
    let len = u32::try_from(request.len()).map_err(|_| wasmtime::Error::msg("request too long"))?;
    let at = r.alloc.call(&mut r.store, len)?;
    r.memory.write(&mut r.store, at as usize, request)?;
    let packed = r.call.call(&mut r.store, (at, len))?;
    let (out, out_len) = ((packed >> 32) as u32, packed as u32);
    let mut answer = vec![0u8; out_len as usize];
    r.memory.read(&r.store, out as usize, &mut answer)?;
    r.free.call(&mut r.store, (at, len))?;
    r.free.call(&mut r.store, (out, out_len))?;
    Ok(answer)
}

/// Asks the application's engraver: its `ok` answer, or the engraver's
/// refusal ("score: … (at character N)") or a fault as the error.
pub fn call(request: &serde_json::Value) -> Result<serde_json::Value, String> {
    call_module(&module_path(), request)
}

/// `call`, with the module at `path`.
pub fn call_module(path: &Path, request: &serde_json::Value) -> Result<serde_json::Value, String> {
    let stamp = stamp_of(path)?;
    let bytes = serde_json::to_vec(request).map_err(|e| e.to_string())?;
    let answer = RUNNING.with(|running| -> Result<Vec<u8>, String> {
        let mut running = running.borrow_mut();
        if running.get(path).is_none_or(|r| r.stamp != stamp) {
            let c = compile(path, stamp)?;
            running.insert(path.to_path_buf(), start(path, &c)?);
        }
        let Some(r) = running.get_mut(path) else {
            return Err("score: the engraver did not start".into());
        };
        match ask(r, &bytes) {
            Ok(answer) => Ok(answer),
            Err(e) => {
                // A trap leaves the instance in no state to go on: the next
                // call starts another.
                running.remove(path);
                Err(format!("score: the engraver failed (internal fault): {e}"))
            }
        }
    })?;
    let mut parsed: serde_json::Value = serde_json::from_slice(&answer)
        .map_err(|e| format!("score: the engraver's answer is not JSON: {e}"))?;
    if let Some(err) = parsed.get("err").and_then(serde_json::Value::as_str) {
        return Err(err.to_string());
    }
    Ok(parsed
        .get_mut("ok")
        .map(serde_json::Value::take)
        .unwrap_or(serde_json::Value::Null))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn www_module() -> PathBuf {
        default_module()
    }

    type Res = Result<(), Box<dyn std::error::Error>>;

    /// A server on 127.0.0.1 that answers every request with `body`, its
    /// URL, and how many requests it has had.
    fn serving(body: Vec<u8>) -> std::io::Result<(String, Arc<std::sync::atomic::AtomicUsize>)> {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        let url = format!(
            "http://{}/engraver-x/eui_score_server.wasm",
            listener.local_addr()?
        );
        let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = hits.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let mut req = [0u8; 2048];
                // ignored: the client is answered whatever it sent.
                let _ = stream.read(&mut req);
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                // ignored: a client that left needs no answer.
                let _ = stream
                    .write_all(head.as_bytes())
                    .and_then(|()| stream.write_all(&body));
            }
        });
        Ok((url, hits))
    }

    #[test]
    fn an_app_that_names_no_engraver_engraves_with_the_default_one() -> Res {
        let dir = tempfile::tempdir()?;
        assert_eq!(module_for(dir.path()), default_module());
        let laid = call_module(
            &module_for(dir.path()),
            &json!({"fn": "layout", "src": "{ c'4 d' }", "width": 40}),
        )?;
        assert!(laid["height"].as_f64().unwrap_or(0.0) > 0.0);
        Ok(())
    }

    #[test]
    fn the_pin_names_an_engraver_tag_and_a_sha256() {
        assert!(PINNED.tag.starts_with("engraver-") && PINNED.tag.len() > "engraver-".len());
        assert!(
            PINNED.sha256.len() == 64
                && PINNED
                    .sha256
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
            "{}",
            PINNED.sha256
        );
    }

    #[test]
    fn the_pinned_module_is_downloaded_once_held_to_its_digest_and_kept() -> Res {
        let module = std::fs::read(www_module())?;
        let digest = sha256_hex(&module);
        let (url, hits) = serving(module.clone())?;
        let cache = tempfile::tempdir()?;
        assert_eq!(fetch_pinned(&url, &digest, cache.path())?, module);
        assert_eq!(fetch_pinned(&url, &digest, cache.path())?, module);
        assert_eq!(
            hits.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "the second is read from the cache"
        );
        let kept = std::fs::read_dir(cache.path())?.count();
        assert_eq!(kept, 1);
        Ok(())
    }

    #[test]
    fn a_module_that_is_not_the_pinned_one_is_refused_and_not_kept() -> Res {
        let (url, _) = serving(b"another module".to_vec())?;
        let cache = tempfile::tempdir()?;
        let digest = sha256_hex(b"the pinned module");
        let err = fetch_pinned(&url, &digest, cache.path())
            .err()
            .unwrap_or_default();
        assert!(
            err.contains("not the one this Soli pins") && err.contains(&digest),
            "{err}"
        );
        assert_eq!(
            std::fs::read_dir(cache.path())
                .map(Iterator::count)
                .unwrap_or(0),
            0
        );
        Ok(())
    }

    #[test]
    fn offline_the_error_says_where_to_put_the_module() -> Res {
        let closed = std::net::TcpListener::bind("127.0.0.1:0")?;
        let url = format!("http://{}/x.wasm", closed.local_addr()?);
        drop(closed);
        let cache = tempfile::tempdir()?;
        let err = fetch_pinned(&url, &sha256_hex(b"m"), cache.path())
            .err()
            .unwrap_or_default();
        assert!(
            err.contains("score_wasm") && err.contains(&cache.path().display().to_string()),
            "{err}"
        );
        Ok(())
    }

    #[test]
    fn an_app_that_names_its_engraver_engraves_with_it() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("soli.toml"),
            "[eui]\nscore_wasm = \"engraver.wasm\"\n",
        )
        .unwrap();
        let module = module_for(dir.path());
        assert_eq!(module, dir.path().join("engraver.wasm"));
        let err = call_module(&module, &json!({"fn": "protocol", "src": "{ c'4 }"})).unwrap_err();
        assert!(
            err.contains("engraver.wasm") && err.contains("cannot be read"),
            "{err}"
        );
    }

    #[test]
    fn the_module_engraves_and_says_a_refusal_as_the_engraver_says_it() {
        let laid = call_module(
            &www_module(),
            &json!({"fn": "layout", "src": "{ c'4 d' e' f' }", "width": 60}),
        )
        .unwrap();
        assert!(laid["height"].as_f64().unwrap() > 0.0);
        let refused = call_module(
            &www_module(),
            &json!({"fn": "midi", "src": "{ c'4 \\nosuchcommand }"}),
        )
        .unwrap_err();
        assert!(refused.starts_with("score:"), "{refused}");
        // The instance goes on after a refusal: it was an answer, not a fault.
        assert!(call_module(&www_module(), &json!({"fn": "protocol", "src": "{ c'4 }"})).is_ok());
    }

    /// #1267: `"fit": true` lays a score out as its PDF prints it, and
    /// `eui_score_layout` hands the sheet it is laid on to the catalogue.
    #[test]
    fn a_fitted_layout_answers_its_sheet() -> Res {
        use crate::interpreter::value::{hash_from_pairs, Value};
        let src = Value::String(
            format!(
                "\\relative c'' {{ {} }}",
                "c8 d e f g a b c | c b a g f e d c | ".repeat(120)
            )
            .into(),
        );
        let fit = hash_from_pairs([("fit", Value::Bool(true))]);
        let laid = crate::serve::eui::score::layout(&[src, Value::Float(170.0), fit])?;
        let Value::Hash(pairs) = &laid else {
            return Err("eui_score_layout answered no hash".into());
        };
        let sheet = crate::interpreter::value::hash_get_value(
            &pairs.borrow(),
            &Value::String("sheet".into()),
        )
        .cloned();
        assert!(matches!(sheet, Some(Value::Hash(_))), "{sheet:?}");
        Ok(())
    }

    /// #1261: the module typesets a formula, and a refusal comes back as
    /// `{error}` for the catalogue to throw.
    #[test]
    fn eui_math_typesets_a_formula_with_the_docs_sites_module() -> Res {
        use crate::interpreter::value::{hash_from_pairs, hash_get_value, Value};
        let opts = hash_from_pairs([("display", Value::Bool(true)), ("size", Value::Float(20.0))]);
        let set =
            crate::serve::eui::score::math(&[Value::String("\\frac{a}{b}".into()), opts.clone()])?;
        let Value::Hash(pairs) = &set else {
            return Err("eui_math answered no hash".into());
        };
        let get = |k: &str| hash_get_value(&pairs.borrow(), &Value::String(k.into())).cloned();
        assert!(
            matches!(get("width"), Some(Value::Float(w)) if w > 0.0),
            "{set:?}"
        );
        assert!(
            matches!(get("paths"), Some(Value::Array(p)) if !p.borrow().is_empty()),
            "{set:?}"
        );
        assert!(
            matches!(get("svg"), Some(Value::String(s)) if s.starts_with("<svg")),
            "{set:?}"
        );
        let refused = crate::serve::eui::score::math(&[Value::String("\\foo".into()), opts])?;
        assert!(
            format!("{refused:?}").contains("unknown command"),
            "{refused:?}"
        );
        Ok(())
    }

    /// #1308: what `eui_math` answers sets inline in a PDF paragraph, as a
    /// vector picture, with no warning.
    #[test]
    fn a_formula_sets_inline_in_a_pdf_paragraph() -> Res {
        use crate::interpreter::value::{hash_from_pairs, hash_get_value, Value};
        let opts = hash_from_pairs([("size", Value::Float(12.0))]);
        let set =
            crate::serve::eui::score::math(&[Value::String("x^2 + \\frac{1}{2}".into()), opts])?;
        let Value::Hash(pairs) = &set else {
            return Err("eui_math answered no hash".into());
        };
        let get = |k: &str| hash_get_value(&pairs.borrow(), &Value::String(k.into())).cloned();
        let num = |k: &str| match get(k) {
            Some(Value::Float(f)) => Ok(f),
            Some(Value::Int(i)) => Ok(i as f64),
            other => Err(format!("{k}: {other:?}")),
        };
        let Some(Value::String(svg)) = get("svg") else {
            return Err(format!("no svg: {set:?}").into());
        };
        let template = serde_json::json!({
            "fonts": ["titillium"],
            "content": [{ "type": "paragraph", "spans": [
                { "text": "so " },
                { "svg": svg, "width": num("width")?, "height": num("height")?, "depth": num("depth")?, "alt": "x squared plus one half" },
                { "text": " holds" }
            ] }]
        });
        let opts = soli_pdf::RenderOptions {
            fetch_images: false,
            font_dirs: vec![format!("{}/font", env!("CARGO_MANIFEST_DIR")).into()],
            ..Default::default()
        };
        let out = soli_pdf::render_with_warnings(template.to_string().as_bytes(), b"{}", &opts)?;
        assert!(out.warnings.is_empty(), "{:?}", out.warnings);
        let text = soli_pdf::extract_text(&out.pdf, None)?.join("\n");
        assert!(text.contains("so") && text.contains("holds"), "{text}");
        Ok(())
    }

    #[test]
    fn eui_score_parse_reads_a_source_back_with_the_docs_sites_module() -> Res {
        // The docs site's module (eui 3020119) has the door's `parse`.
        let src = crate::interpreter::value::Value::String("{ c'4 d'8 }".into());
        let read = crate::serve::eui::score::parse(&[src])?;
        let text = format!("{read:?}");
        assert!(text.contains("staves"), "{text}");
        Ok(())
    }

    #[test]
    fn a_file_that_is_not_a_module_is_refused_with_its_name() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("engraver.wasm");
        std::fs::write(&path, b"not wasm").unwrap();
        let err = call_module(&path, &json!({"fn": "protocol", "src": ""})).unwrap_err();
        assert!(
            err.contains("not a WebAssembly module") && err.contains("engraver.wasm"),
            "{err}"
        );
    }

    #[test]
    fn a_rebuilt_module_is_picked_up_without_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("engraver.wasm");
        std::fs::write(&path, b"not wasm").unwrap();
        assert!(call_module(&path, &json!({"fn": "protocol", "src": "{ c'4 }"})).is_err());
        std::fs::copy(www_module(), &path).unwrap();
        assert!(call_module(&path, &json!({"fn": "protocol", "src": "{ c'4 }"})).is_ok());
    }
}

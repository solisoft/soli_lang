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
//! module this Soli was released with (`BUILT_IN`). The module's door is one function and JSON, no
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

/// The engraver this Soli was released with (`www/engraver`, eui at the
/// revision `www/engraver/REVISION` names): what an application that names
/// none of its own engraves with — `score()` in an EUI app works as it did.
/// An application that ships its engraver names it, and moves its pin
/// without waiting for Soli.
const BUILT_IN: &[u8] = include_bytes!("../../../www/engraver/eui_score_server.wasm");

/// The name the built-in module goes by among the compiled and the running.
const BUILT_IN_NAME: &str = "<soli's built-in eui-score-server>";

/// The engraver module of the application on this thread: the one its
/// `soli.toml` names, or the built-in one.
pub fn module_path() -> PathBuf {
    module_for(&crate::serve::tenant::app_root())
}

/// The engraver module of the application at `root`.
pub fn module_for(root: &Path) -> PathBuf {
    configured(root).unwrap_or_else(|| PathBuf::from(BUILT_IN_NAME))
}

fn built_in(path: &Path) -> bool {
    path.as_os_str() == BUILT_IN_NAME
}

fn stamp_of(path: &Path) -> Result<Stamp, String> {
    if built_in(path) {
        return Ok((None, BUILT_IN.len() as u64));
    }
    let meta = std::fs::metadata(path)
        .map_err(|e| format!("score: the engraver {} cannot be read: {e}", path.display()))?;
    Ok((meta.modified().ok(), meta.len()))
}

fn compile(path: &Path, stamp: Stamp) -> Result<Arc<Compiled>, String> {
    if let Some(hit) = compiled().lock().ok().and_then(|c| c.get(path).cloned()) {
        if hit.stamp == stamp {
            return Ok(hit);
        }
    }
    let bytes = if built_in(path) {
        BUILT_IN.to_vec()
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
        PathBuf::from(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/www/engraver/eui_score_server.wasm"
        ))
    }

    #[test]
    fn an_app_that_names_no_engraver_engraves_with_the_built_in_one() {
        let dir = tempfile::tempdir().unwrap();
        let module = module_for(dir.path());
        assert!(built_in(&module));
        let laid = call_module(
            &module,
            &json!({"fn": "layout", "src": "{ c'4 d' }", "width": 40}),
        )
        .unwrap();
        assert!(laid["height"].as_f64().unwrap() > 0.0);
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

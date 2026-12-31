//! `Zeus`: functions compiled by Zeus, the compiled language that goes with Soli,
//! called from Soli.
//!
//! ```soli
//! stats = Zeus.load("stats")           # native/libstats.so
//! stats.summary(samples, out)
//! ```
//!
//! `zeus build stats.zs --lib` makes a shared library that describes itself:
//! `zeus_manifest` lists its functions with the types of their arguments, and
//! `zeus_call` runs one of them from an array of 16-byte slots. Four C symbols
//! are all this file needs, whatever the functions take.
//!
//! A Soli array is a list of tagged values and a Zeus array is a flat buffer,
//! so arrays are copied on the way in — and on the way out for the ones the
//! manifest says the function may write. A `Floats` is such a buffer already, so
//! a `Float[]` gets it as it is. An index out of bounds, a division by
//! zero or an overflow in the library comes back as an error, which Soli
//! raises; nothing is copied back then.
//!
//! Loading runs native code with the rights of the process, like `System.run`:
//! the path belongs to the application, never to a request.
//!
//! Under `soli serve --dev`, `Zeus.load("stats")` compiles `native/stats.zs`
//! itself, and again after an edit. Only there: a server in production has no
//! compiler, and its first request would wait for one.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use crate::interpreter::environment::Environment;
use crate::interpreter::value::{Class, NativeFunction, Value};

pub fn register_zeus_class(env: &mut Environment) {
    let mut methods: HashMap<String, Rc<NativeFunction>> = HashMap::new();
    methods.insert(
        "load".to_string(),
        Rc::new(NativeFunction::new("Zeus.load", Some(1), |args| {
            let Some(Value::String(name)) = args.first() else {
                let got = args.first().map_or("nothing".into(), Value::type_name);
                return Err(format!("Zeus.load() expects a name or a path, got {got}"));
            };
            host::load(name).map(Value::Class)
        })),
    );
    let class = Class {
        name: "Zeus".to_string(),
        native_static_methods: methods,
        ..Default::default()
    };
    env.define("Zeus".to_string(), Value::Class(Rc::new(class)));
}

#[cfg(not(unix))]
mod host {
    use super::{Class, Rc};

    pub fn class_at(_path: &std::path::Path, name: &str) -> Result<Rc<Class>, String> {
        load(name)
    }

    pub fn compiler() -> Option<std::path::PathBuf> {
        None
    }

    pub fn load(_name: &str) -> Result<Rc<Class>, String> {
        #[cfg(target_arch = "wasm32")]
        return Err(crate::platform::unsupported_on_edge("Zeus.load"));
        #[cfg(not(target_arch = "wasm32"))]
        Err("Zeus.load() works on Linux and macOS only".to_string())
    }
}

/// The library at `path`, as a class called `name`.
pub(super) fn class_at(path: &std::path::Path, name: &str) -> Result<Rc<Class>, String> {
    host::class_at(path, name)
}

/// The Zeus compiler of this machine.
pub(super) fn compiler() -> Option<std::path::PathBuf> {
    host::compiler()
}

#[cfg(unix)]
mod host {
    use std::borrow::Cow;
    use std::ffi::{c_char, c_void, CStr, CString};
    use std::hash::{Hash, Hasher};
    use std::os::unix::ffi::OsStrExt;
    use std::path::{Path, PathBuf};
    use std::sync::{Mutex, PoisonError};
    use std::time::SystemTime;

    use serde_json::Value as Json;

    use super::*;
    use crate::interpreter::builtins::floats::prefer_huge_pages;
    use crate::interpreter::floats;

    /// The versions of `zeus_call` and of the manifest this file speaks. The
    /// second one adds arrays as results.
    const ABI: std::ops::RangeInclusive<i64> = 1..=2;

    /// One argument or result: a number, or an address and a length.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Slot {
        bits: u64,
        len: i64,
    }

    type Text = unsafe extern "C" fn() -> *const c_char;
    type Call = unsafe extern "C" fn(i32, *const Slot, *mut Slot) -> i32;
    type Free = unsafe extern "C" fn(*mut c_void);

    #[derive(Clone, Copy, PartialEq)]
    enum Scalar {
        Int,
        Float,
        Float32,
        Bool,
        Byte,
    }

    #[derive(Clone, Copy)]
    enum Type {
        Scalar(Scalar),
        String,
        Array { of: Scalar, written: bool },
    }

    struct Param {
        name: String,
        ty: Type,
    }

    struct Function {
        name: String,
        index: i32,
        params: Vec<Param>,
        returns: Option<Type>,
        /// It prints or calls C: a cached page may not stand for the call.
        outside: bool,
    }

    /// A loaded library. It is never unloaded, as closures keep pointing at it.
    struct Library {
        module: String,
        functions: Vec<Function>,
        call: Call,
        error: Text,
        free: Free,
        /// The file as it was when it was loaded.
        stamp: Option<(SystemTime, u64)>,
    }

    /// Every library of the process: one is loaded once, whoever asks.
    static LIBRARIES: Mutex<Vec<(PathBuf, &'static Library)>> = Mutex::new(Vec::new());

    thread_local! {
        /// The class of each library, which holds `Rc`s and so is per thread.
        static CLASSES: RefCell<HashMap<PathBuf, Rc<Class>>> = RefCell::new(HashMap::new());
    }

    pub fn load(name: &str) -> Result<Rc<Class>, String> {
        class_at(&locate(name)?, "")
    }

    /// The class of the library at `path`, called `name` or, without one, as
    /// the library is.
    pub fn class_at(path: &Path, name: &str) -> Result<Rc<Class>, String> {
        if let Some(class) = CLASSES.with(|c| c.borrow().get(path).cloned()) {
            return Ok(class);
        }
        let class = Rc::new(class_of(library(path)?, name));
        CLASSES.with(|c| c.borrow_mut().insert(path.to_path_buf(), class.clone()));
        Ok(class)
    }

    /// `"stats"` is `native/libstats.so` of the application (`.dylib` on
    /// macOS); anything with a slash or a dot is a path.
    fn locate(name: &str) -> Result<PathBuf, String> {
        let short = !name.is_empty() && !name.contains(['/', '.']);
        if short && crate::interpreter::builtins::template::is_dev_mode() {
            if let Some(built) = build(name)? {
                return Ok(built);
            }
        }
        let path = if short {
            format!("native/lib{name}{}", std::env::consts::DLL_SUFFIX)
        } else {
            name.to_string()
        };
        let full = super::super::file::resolve_readable_path(&path, "Zeus.load")?;
        // The canonical path, so one library is not loaded under two names —
        // and has a slash in it: `dlopen` searches the system for a bare name.
        std::fs::canonicalize(&full).map_err(|e| {
            let hint = if short {
                format!(" — build it with `zeus build native/{name}.zs --lib`")
            } else {
                String::new()
            };
            format!("Zeus.load() cannot find {path}: {e}{hint}")
        })
    }

    /// The library of `native/{name}.zs`, compiled unless it already was.
    /// `None` where [`locate`] has to find one: there is no source, or there
    /// is a library and no compiler here.
    ///
    /// It goes to `tmp/zeus`, away from the `native/lib{name}.so` that is
    /// deployed, under a name made from what it is built from: `dlopen` gives
    /// back the library it has for a name it knows, whatever the file holds.
    /// The files that the source imports count too. The compiler lists them, and
    /// `{name}.sources` keeps the list of the last build.
    fn build(name: &str) -> Result<Option<PathBuf>, String> {
        /// One compilation at a time: the workers often ask together.
        static BUILDING: Mutex<()> = Mutex::new(());

        let shown = format!("native/{name}.zs");
        let source = super::super::file::resolve_readable_path(&shown, "Zeus.load")?;
        match std::fs::File::open(&source) {
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(format!("Zeus.load() cannot read {shown}: {e}")),
        }
        let suffix = std::env::consts::DLL_SUFFIX;
        let Some(zeus) = compiler() else {
            let library = source.with_file_name(format!("lib{name}{suffix}"));
            if !library.exists() {
                return Err(format!(
                    "Zeus.load() cannot compile {shown}: there is no `zeus` on the PATH — see \
                     https://github.com/solisoft/zeus"
                ));
            }
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| {
                eprintln!(
                    "warning: there is no `zeus` on the PATH, so {shown} is not compiled: \
                     using lib{name}{suffix} as it is"
                );
            });
            return Ok(None);
        };

        let failed = |what: &str, e: std::io::Error| format!("Zeus.load({name}): {what}: {e}");
        // `native/stats.zs` of this folder, which is `.` for a relative path.
        let root = source
            .ancestors()
            .nth(2)
            .filter(|p| !p.as_os_str().is_empty());
        let root = std::fs::canonicalize(root.unwrap_or(Path::new(".")))
            .map_err(|e| failed("the application's folder", e))?;
        let folder = root.join("tmp/zeus");
        let listed = folder.join(format!("{name}.sources"));

        let _one = BUILDING.lock().unwrap_or_else(PoisonError::into_inner);
        let native = root.join("native");
        let mut sources = match std::fs::read_to_string(&listed) {
            Ok(list) => list.lines().map(str::to_string).collect(),
            // ignored: no list yet, this is the first compilation.
            Err(_) => vec![format!("{name}.zs")],
        };
        let target = |sources: &[String]| {
            let mut hasher = std::hash::DefaultHasher::new();
            (&zeus, stamp(&zeus)).hash(&mut hasher);
            for file in sources {
                // ignored: the compiler says what is wrong with a missing file.
                (file, std::fs::read(native.join(file)).ok()).hash(&mut hasher);
            }
            folder.join(format!("lib{name}-{:016x}{suffix}", hasher.finish()))
        };
        let mut built = target(&sources);
        if built.exists() {
            return Ok(Some(built));
        }
        let scratch = std::fs::create_dir_all(&folder)
            .and_then(|()| std::fs::write(folder.join(".gitignore"), "*\n"))
            .and_then(|()| tempfile::tempdir_in(&folder))
            .map_err(|e| failed("cannot write to tmp/zeus", e))?;
        let out = scratch.path().join("built");
        loop {
            let done = std::process::Command::new(&zeus)
                .args(["build", &shown, "--lib", "-o"])
                .arg(&out)
                .current_dir(&root)
                .stdin(std::process::Stdio::null())
                .output()
                .map_err(|e| failed("cannot run zeus", e))?;
            if !done.status.success() {
                let why = String::from_utf8_lossy(&done.stderr);
                return Err(format!(
                    "Zeus.load(): {shown} does not compile\n\n{}",
                    why.trim_end()
                ));
            }
            let used = sources_of(&scratch.path().join(format!("{name}.json")))
                .unwrap_or_else(|| vec![format!("{name}.zs")]);
            if used == sources {
                break;
            }
            // The name was made from other files than these, which may have
            // changed since the compiler read them: once more, with the list.
            sources = used;
            built = target(&sources);
        }
        std::fs::write(&listed, sources.join("\n"))
            .map_err(|e| failed("cannot keep the list", e))?;
        // Whole or absent, for another server of the same application.
        std::fs::rename(&out, &built).map_err(|e| failed("cannot keep the library", e))?;
        forget_former_builds(&folder, name, &built);
        Ok(Some(built))
    }

    /// The files that a library was compiled from, seen from the folder of the
    /// first. The compiler lists them in the manifest that it writes.
    fn sources_of(manifest: &Path) -> Option<Vec<String>> {
        // ignored: an older compiler writes no list, and imports are not followed.
        let manifest = std::fs::read(manifest).ok()?;
        let json: Json = serde_json::from_slice(&manifest).ok()?;
        let files = json["sources"].as_array()?.iter();
        files.map(|f| f.as_str().map(str::to_string)).collect()
    }

    /// `zeus`, as the shell would find it.
    pub fn compiler() -> Option<PathBuf> {
        std::env::split_paths(&std::env::var_os("PATH")?)
            .map(|dir| dir.join("zeus"))
            .find(|file| file.is_file())
            .and_then(|file| std::path::absolute(file).ok())
    }

    /// Removes the libraries of the versions before this one. One that is
    /// loaded stays usable: the system keeps the file until it is closed.
    fn forget_former_builds(folder: &Path, name: &str, built: &Path) {
        let former = |file: &str| {
            let hash = file
                .strip_prefix("lib")
                .and_then(|f| f.strip_prefix(name))
                .and_then(|f| f.strip_prefix('-'))
                .and_then(|f| f.strip_suffix(std::env::consts::DLL_SUFFIX));
            hash.is_some_and(|h| h.len() == 16 && h.bytes().all(|b| b.is_ascii_hexdigit()))
        };
        for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
            if former(&entry.file_name().to_string_lossy()) && entry.path() != built {
                if let Err(e) = std::fs::remove_file(entry.path()) {
                    eprintln!("warning: cannot remove {}: {e}", entry.path().display());
                }
            }
        }
    }

    fn stamp(path: &Path) -> Option<(SystemTime, u64)> {
        let meta = std::fs::metadata(path).ok()?;
        Some((meta.modified().ok()?, meta.len()))
    }

    fn library(path: &Path) -> Result<&'static Library, String> {
        let mut all = LIBRARIES.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((_, library)) = all.iter().find(|(p, _)| p == path) {
            if library.stamp != stamp(path) {
                eprintln!(
                    "warning: {} changed after it was loaded; restart to use the new one",
                    path.display()
                );
            }
            return Ok(library);
        }
        let library: &'static Library = Box::leak(Box::new(open(path)?));
        all.push((path.to_path_buf(), library));
        Ok(library)
    }

    fn dlopen(path: &CStr) -> Result<*mut c_void, String> {
        // SAFETY: a valid C string. Loading runs the library's constructors,
        // which is what asking for native code means (see the module doc).
        let handle = unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        if handle.is_null() {
            // SAFETY: `dlerror` returns null or a string that is valid until
            // the next `dl*` call of this thread, and it is copied before.
            return Err(unsafe { text(libc::dlerror()) });
        }
        Ok(handle)
    }

    /// Whether the file is on a volume mounted with `noexec`.
    #[cfg(target_os = "linux")]
    fn lets_nothing_run(path: &CStr) -> bool {
        // SAFETY: a structure of integers, which the call fills.
        let mut volume: libc::statvfs = unsafe { std::mem::zeroed() };
        // SAFETY: a valid C string and a structure of the type it wants.
        let read = unsafe { libc::statvfs(path.as_ptr(), &mut volume) };
        read == 0 && volume.f_flag & libc::ST_NOEXEC != 0
    }

    /// Copies a library to a file that is in memory only, and gives the path to
    /// open it by. An encrypted bundle is unpacked in `/dev/shm`, from where
    /// Docker lets nothing run, and what it holds may not go to a disk.
    #[cfg(target_os = "linux")]
    fn in_memory(path: &Path) -> Result<CString, String> {
        use std::os::fd::{FromRawFd, IntoRawFd};

        let copied = || -> std::io::Result<i32> {
            let mut library = std::fs::File::open(path)?;
            // SAFETY: a valid C string. The result is checked before its use.
            let fd = unsafe { libc::memfd_create(c"zeus".as_ptr(), libc::MFD_CLOEXEC) };
            if fd < 0 {
                return Err(std::io::Error::last_os_error());
            }
            // SAFETY: a descriptor that was just made and that nothing else has.
            let mut copy = unsafe { std::fs::File::from_raw_fd(fd) };
            std::io::copy(&mut library, &mut copy)?;
            // Never closed: another file would get its number, and `dlopen`
            // gives back the library it has for a name it knows.
            Ok(copy.into_raw_fd())
        };
        let fd = copied().map_err(|e| format!("nothing may run from its folder, and {e}"))?;
        CString::new(format!("/proc/self/fd/{fd}")).map_err(|e| e.to_string())
    }

    fn open(path: &Path) -> Result<Library, String> {
        let shown = path.display();
        let c_path = CString::new(path.as_os_str().as_bytes())
            .map_err(|_| format!("Zeus.load(): {shown} is not a path"))?;
        let opened = dlopen(&c_path);
        #[cfg(target_os = "linux")]
        let opened = match opened {
            Err(_) if lets_nothing_run(&c_path) => in_memory(path).and_then(|copy| dlopen(&copy)),
            as_it_is => as_it_is,
        };
        let handle = opened.map_err(|why| format!("Zeus.load() cannot load {shown}: {why}"))?;
        let symbol = |name: &CStr| {
            // SAFETY: a handle that was just opened and is never closed.
            let found = unsafe { libc::dlsym(handle, name.as_ptr()) };
            if found.is_null() {
                return Err(format!(
                    "Zeus.load(): {shown} is not a Zeus library this Soli can call (no `{}`) — \
                     build it with `zeus build FILE.zs --lib`",
                    name.to_string_lossy()
                ));
            }
            Ok(found)
        };
        let (manifest, call) = (symbol(c"zeus_manifest")?, symbol(c"zeus_call")?);
        let (error, free) = (symbol(c"zeus_error")?, symbol(c"zeus_free")?);
        // SAFETY: the four symbols of the Zeus ABI, with the types it gives
        // them. The manifest is a constant of the library.
        let (manifest, call, error, free) = unsafe {
            (
                std::mem::transmute::<*mut c_void, Text>(manifest),
                std::mem::transmute::<*mut c_void, Call>(call),
                std::mem::transmute::<*mut c_void, Text>(error),
                std::mem::transmute::<*mut c_void, Free>(free),
            )
        };
        // SAFETY: see above.
        let manifest = unsafe { text(manifest()) };
        let (module, functions) =
            describe(&manifest).map_err(|e| format!("Zeus.load(): {shown}: {e}"))?;
        Ok(Library {
            module,
            functions,
            call,
            error,
            free,
            stamp: stamp(path),
        })
    }

    /// # Safety
    /// `p` is null or a C string.
    unsafe fn text(p: *const c_char) -> String {
        if p.is_null() {
            return "unknown error".to_string();
        }
        CStr::from_ptr(p).to_string_lossy().into_owned()
    }

    // ---- the manifest ------------------------------------------------------

    fn describe(manifest: &str) -> Result<(String, Vec<Function>), String> {
        let json: Json =
            serde_json::from_str(manifest).map_err(|e| format!("its manifest is not JSON: {e}"))?;
        let abi = json["abi"].as_i64().unwrap_or(0);
        if !ABI.contains(&abi) {
            return Err(format!(
                "it was built for version {abi} of the calling convention, and this Soli uses \
                 versions {} to {}: update the older of the two",
                ABI.start(),
                ABI.end()
            ));
        }
        let word = |v: &Json, what: &str| {
            v.as_str()
                .map(str::to_string)
                .ok_or_else(|| format!("its manifest has no {what}"))
        };
        let list = |v: &Json| v.as_array().cloned().unwrap_or_default();
        let mut functions = Vec::new();
        for (index, f) in list(&json["functions"]).iter().enumerate() {
            let mut params = Vec::new();
            for p in list(&f["params"]) {
                params.push(Param {
                    name: word(&p["name"], "parameter name")?,
                    ty: type_of(&word(&p["type"], "parameter type")?, p["writes"] != false)?,
                });
            }
            functions.push(Function {
                name: word(&f["name"], "function name")?,
                index: i32::try_from(index).map_err(|e| e.to_string())?,
                params,
                returns: match &f["returns"] {
                    Json::Null => None,
                    t => Some(type_of(&word(t, "return type")?, false)?),
                },
                outside: list(&f["effects"]).iter().any(|e| e != "allocates"),
            });
        }
        Ok((word(&json["module"], "module")?, functions))
    }

    fn type_of(name: &str, written: bool) -> Result<Type, String> {
        let scalar = |name: &str| match name {
            "Int" => Some(Scalar::Int),
            "Float" => Some(Scalar::Float),
            "Float32" => Some(Scalar::Float32),
            "Bool" => Some(Scalar::Bool),
            "Byte" => Some(Scalar::Byte),
            _ => None,
        };
        let found = match name.strip_suffix("[]") {
            Some(of) => scalar(of).map(|of| Type::Array { of, written }),
            None if name == "String" => Some(Type::String),
            None => scalar(name).map(Type::Scalar),
        };
        found.ok_or_else(|| format!("this Soli does not know its type `{name}`"))
    }

    fn class_of(library: &'static Library, called: &str) -> Class {
        let named = if called.is_empty() {
            library.module.as_str()
        } else {
            called
        };
        let mut chars = named.chars();
        let name: String = chars
            .next()
            .map(|c| c.to_uppercase().chain(chars).collect())
            .unwrap_or_default();
        let methods = library.functions.iter().map(|f| {
            let title = format!("{name}.{}", f.name);
            let label = title.clone();
            let native = NativeFunction::new_with_auto(
                title,
                Some(f.params.len()),
                f.params.is_empty(),
                move |args| {
                    let settled;
                    let args = if args.iter().any(Value::is_future) {
                        settled = awaited(args)?;
                        &settled
                    } else {
                        args
                    };
                    invoke(library, f, args).map_err(|e| format!("{label}: {e}"))
                },
            );
            (f.name.clone(), Rc::new(native))
        });
        Class {
            native_static_methods: methods.collect(),
            name: name.clone(),
            ..Default::default()
        }
    }

    // ---- a call ------------------------------------------------------------

    /// The arguments, once the requests and commands among them (`HTTP.get`,
    /// `System.run`) have answered. One that failed raises its own error. The
    /// array that a `Future` holds is the one its variable shows, so what the
    /// function writes is seen there.
    #[cold]
    fn awaited(args: &[Value]) -> Result<Vec<Value>, String> {
        args.iter().map(|arg| arg.clone().resolve()).collect()
    }

    enum Buffer<'a> {
        Int(Vec<i64>),
        Float(Vec<f64>),
        Float32(Vec<f32>),
        /// Borrowed for a string that the function only reads.
        Byte(Cow<'a, [u8]>),
    }

    impl Buffer<'_> {
        fn slot(&mut self) -> Slot {
            let (p, len) = match self {
                Buffer::Int(v) => (v.as_mut_ptr() as u64, v.len()),
                Buffer::Float(v) => (v.as_mut_ptr() as u64, v.len()),
                Buffer::Float32(v) => (v.as_mut_ptr() as u64, v.len()),
                Buffer::Byte(Cow::Borrowed(v)) => (v.as_ptr() as u64, v.len()),
                Buffer::Byte(Cow::Owned(v)) => (v.as_mut_ptr() as u64, v.len()),
            };
            Slot {
                bits: p,
                len: len as i64,
            }
        }
    }

    /// Where the items of a buffer came from.
    enum Source {
        Array(Rc<RefCell<Vec<Value>>>),
        Floats(floats::Numbers),
        /// Bytes, which the library cannot change.
        Fixed,
    }

    /// A buffer lent to the library, and what to copy it back to.
    struct Lent<'a> {
        slot: Slot,
        buffer: Buffer<'a>,
        of: Scalar,
        source: Source,
        written: bool,
    }

    fn invoke(library: &Library, f: &Function, args: &[Value]) -> Result<Value, String> {
        if args.len() != f.params.len() {
            return Err(format!(
                "expected {} arguments, got {}",
                f.params.len(),
                args.len()
            ));
        }
        if f.outside {
            soli_ctx::render_reads::note_outside();
        }
        let mut lent: Vec<Lent> = Vec::new();
        // On the stack for the calls that are worth making fast.
        let mut few = [Slot { bits: 0, len: 0 }; 8];
        let mut many = Vec::new();
        let slots = match few.get_mut(..args.len()) {
            Some(slots) => slots,
            None => {
                many.resize(args.len(), Slot { bits: 0, len: 0 });
                &mut many[..]
            }
        };
        for ((p, arg), slot) in f.params.iter().zip(args).zip(slots.iter_mut()) {
            *slot = match (p.ty, arg) {
                (Type::Array { of, written }, _) => lend(&mut lent, p, of, written, arg)?,
                (Type::Scalar(of), _) => Slot {
                    bits: scalar(of, arg).ok_or_else(|| wrong(&p.name, name_of(of), arg))?,
                    len: 0,
                },
                (Type::String, Value::String(s)) => Slot {
                    bits: s.as_ptr() as u64,
                    len: s.len() as i64,
                },
                (Type::String, _) => return Err(wrong(&p.name, "a String", arg)),
            };
        }
        let mut result = Slot { bits: 0, len: 0 };
        // SAFETY: the manifest inside the library gives the type of each slot,
        // and each was filled to match. Buffers and strings outlive the call,
        // the lengths are theirs, and Zeus checks every index against them. The
        // numbers of a `Floats` are lent as they are: `args` keeps them, and
        // nothing else reads or resizes them, as a library never calls Soli.
        let failed = unsafe { (library.call)(f.index, slots.as_ptr(), &mut result) };
        if failed != 0 {
            // SAFETY: a string of this thread, valid until its next call.
            return Err(unsafe { text((library.error)()) });
        }
        for l in lent.iter().filter(|l| l.written) {
            match &l.source {
                Source::Array(array) => copy_back(l, &mut array.borrow_mut()),
                Source::Floats(numbers) => {
                    if let Buffer::Float32(v) = &l.buffer {
                        let mut numbers = numbers.borrow_mut();
                        numbers
                            .iter_mut()
                            .zip(v)
                            .for_each(|(o, x)| *o = f64::from(*x));
                    }
                }
                Source::Fixed => {}
            }
        }
        Ok(match f.returns {
            None => Value::Null,
            // A `Float32` crosses as a `Float`.
            Some(Type::Scalar(Scalar::Float | Scalar::Float32)) => {
                Value::Float(f64::from_bits(result.bits))
            }
            Some(Type::Scalar(Scalar::Bool)) => Value::Bool(result.bits != 0),
            Some(Type::Scalar(_)) => Value::Int(result.bits as i64),
            // SAFETY: the manifest says what the items of the result are.
            Some(ty) => unsafe {
                match ty {
                    Type::Array {
                        of: Scalar::Int, ..
                    } => received(library, result, |v: &[i64]| list(v, |x| Value::Int(*x))),
                    Type::Array {
                        of: Scalar::Float, ..
                    } => received(library, result, |v: &[f64]| list(v, |x| Value::Float(*x))),
                    Type::Array {
                        of: Scalar::Float32,
                        ..
                    } => received(library, result, |v: &[f32]| {
                        list(v, |x| Value::Float(f64::from(*x)))
                    }),
                    Type::Array {
                        of: Scalar::Bool, ..
                    } => received(library, result, |v: &[u8]| {
                        list(v, |x| Value::Bool(*x != 0))
                    }),
                    Type::Array {
                        of: Scalar::Byte, ..
                    } => received(library, result, soli_stdlib::bytes::from_slice)?,
                    Type::String | Type::Scalar(_) => {
                        let bytes = received(library, result, |v: &[u8]| v.to_vec());
                        // ignored: where the bytes go wrong helps nobody.
                        let s = String::from_utf8(bytes).map_err(|_| {
                            "it returned a String that is not valid UTF-8".to_string()
                        })?;
                        Value::String(s.into())
                    }
                }
            },
        })
    }

    /// Reads what the library allocated for this caller, then releases it.
    ///
    /// # Safety
    /// `result` is the address and the length of an array of `T` that a call to
    /// `library` just returned.
    unsafe fn received<T, R>(library: &Library, result: Slot, read: impl FnOnce(&[T]) -> R) -> R {
        let p = result.bits as *mut T;
        // Rust has no slice at a null address, even an empty one.
        let items = if p.is_null() {
            &[]
        } else {
            std::slice::from_raw_parts(p, result.len as usize)
        };
        let value = read(items);
        (library.free)(p.cast());
        value
    }

    fn list<T>(items: &[T], value: impl Fn(&T) -> Value) -> Value {
        let mut out = Vec::with_capacity(items.len());
        prefer_huge_pages(out.spare_capacity_mut());
        out.extend(items.iter().map(value));
        Value::Array(Rc::new(RefCell::new(out)))
    }

    /// The buffer for an array argument. One array given twice is one buffer,
    /// so the function sees them as the same array, as Zeus code would.
    fn lend<'a>(
        lent: &mut Vec<Lent<'a>>,
        p: &Param,
        of: Scalar,
        written: bool,
        arg: &'a Value,
    ) -> Result<Slot, String> {
        if of == Scalar::Float {
            if let Some(numbers) = floats::of(arg) {
                let mut numbers = numbers.borrow_mut();
                return Ok(Slot {
                    bits: numbers.as_mut_ptr() as u64,
                    len: numbers.len() as i64,
                });
            }
        }
        let wanted = || format!("an array of {}", name_of(of).trim_start_matches("a "));
        let (mut buffer, source) = match arg {
            Value::Array(array) => {
                let same = |l: &Lent| {
                    l.of == of && matches!(&l.source, Source::Array(s) if Rc::ptr_eq(s, array))
                };
                if let Some(i) = lent.iter().position(same) {
                    lent[i].written |= written;
                    return Ok(lent[i].slot);
                }
                let flat = flatten(&array.borrow(), p, of)?;
                (flat, Source::Array(array.clone()))
            }
            // Binary data and text are bytes already, but cannot be changed.
            _ if of == Scalar::Byte => {
                let bytes = match arg {
                    Value::String(s) => Some(Cow::Borrowed(s.as_bytes())),
                    _ => soli_stdlib::bytes::contents(arg).map(Cow::Owned),
                };
                let bytes = bytes.ok_or_else(|| wrong(&p.name, &wanted(), arg))?;
                if written {
                    return Err(format!(
                        "it writes to `{}`, so pass an array: a {} cannot be changed",
                        p.name,
                        arg.type_name()
                    ));
                }
                (Buffer::Byte(bytes), Source::Fixed)
            }
            _ => {
                let numbers = floats::of(arg).filter(|_| of == Scalar::Float32);
                let numbers = numbers.ok_or_else(|| wrong(&p.name, &wanted(), arg))?;
                let same =
                    |l: &Lent| matches!(&l.source, Source::Floats(s) if Rc::ptr_eq(s, &numbers));
                if let Some(i) = lent.iter().position(same) {
                    lent[i].written |= written;
                    return Ok(lent[i].slot);
                }
                let flat = numbers.borrow().iter().map(|x| *x as f32).collect();
                (Buffer::Float32(flat), Source::Floats(numbers))
            }
        };
        // Moving the buffer into the list moves its descriptor, not its items.
        let slot = buffer.slot();
        lent.push(Lent {
            slot,
            buffer,
            of,
            source,
            written,
        });
        Ok(slot)
    }

    fn flatten(values: &[Value], p: &Param, of: Scalar) -> Result<Buffer<'static>, String> {
        let flat = match of {
            Scalar::Int => gather(values, |v| match v {
                Value::Int(n) => Some(*n),
                _ => None,
            })
            .map(Buffer::Int),
            Scalar::Float => gather(values, |v| match v {
                Value::Float(x) => Some(*x),
                Value::Int(n) => Some(*n as f64),
                _ => None,
            })
            .map(Buffer::Float),
            Scalar::Float32 => gather(values, |v| match v {
                Value::Float(x) => Some(*x as f32),
                Value::Int(n) => Some(*n as f32),
                _ => None,
            })
            .map(Buffer::Float32),
            _ => gather(values, |v| scalar(of, v).map(|b| b as u8))
                .map(|v| Buffer::Byte(Cow::Owned(v))),
        };
        flat.map_err(|i| wrong(&format!("{}[{i}]", p.name), name_of(of), &values[i]))
    }

    /// The items side by side, or the index of the first one `read` refuses.
    fn gather<T: Default>(
        values: &[Value],
        read: impl Fn(&Value) -> Option<T>,
    ) -> Result<Vec<T>, usize> {
        let mut flat: Vec<T> = Vec::with_capacity(values.len());
        prefer_huge_pages(flat.spare_capacity_mut());
        let mut refused = None;
        flat.extend(values.iter().enumerate().map(|(i, v)| {
            read(v).unwrap_or_else(|| {
                refused.get_or_insert(i);
                T::default()
            })
        }));
        refused.map_or(Ok(flat), Err)
    }

    fn copy_back(l: &Lent, out: &mut [Value]) {
        // An item keeps its type nearly always. Then only the number is
        // written: replacing the whole value would first drop the former one.
        match &l.buffer {
            Buffer::Int(v) => out.iter_mut().zip(v).for_each(|(o, x)| match o {
                Value::Int(o) => *o = *x,
                o => *o = Value::Int(*x),
            }),
            Buffer::Float(v) => out.iter_mut().zip(v).for_each(|(o, x)| match o {
                Value::Float(o) => *o = *x,
                o => *o = Value::Float(*x),
            }),
            Buffer::Float32(v) => out.iter_mut().zip(v).for_each(|(o, x)| match o {
                Value::Float(o) => *o = f64::from(*x),
                o => *o = Value::Float(f64::from(*x)),
            }),
            Buffer::Byte(v) if l.of == Scalar::Bool => {
                out.iter_mut()
                    .zip(v.iter())
                    .for_each(|(o, x)| *o = Value::Bool(*x != 0));
            }
            Buffer::Byte(v) => {
                out.iter_mut()
                    .zip(v.iter())
                    .for_each(|(o, x)| *o = Value::Int(i64::from(*x)));
            }
        }
    }

    /// The bits of a number, as the slot of a `zeus_call` holds them.
    fn scalar(of: Scalar, v: &Value) -> Option<u64> {
        match (of, v) {
            (Scalar::Int, Value::Int(n)) => Some(*n as u64),
            // The library rounds a number that it wants in 32 bits.
            (Scalar::Float | Scalar::Float32, Value::Float(x)) => Some(x.to_bits()),
            (Scalar::Float | Scalar::Float32, Value::Int(n)) => Some((*n as f64).to_bits()),
            (Scalar::Bool, Value::Bool(b)) => Some(u64::from(*b)),
            (Scalar::Byte, Value::Int(n)) => u8::try_from(*n).ok().map(u64::from),
            _ => None,
        }
    }

    fn name_of(of: Scalar) -> &'static str {
        match of {
            Scalar::Int => "an Int",
            Scalar::Float | Scalar::Float32 => "a Float",
            Scalar::Bool => "a Bool",
            Scalar::Byte => "an Int from 0 to 255",
        }
    }

    fn wrong(name: &str, wanted: &str, got: &Value) -> String {
        let shown = match got {
            Value::Int(n) => n.to_string(),
            other => other.type_name().to_string(),
        };
        format!("`{name}` must be {wanted}, got {shown}")
    }

    #[cfg(all(test, target_os = "linux"))]
    mod tests {
        use super::*;

        type Res = Result<(), Box<dyn std::error::Error>>;

        /// A copy in memory is a library like the file, and each has its own.
        #[test]
        fn a_library_opens_from_memory() -> Res {
            let dir = tempfile::tempdir()?;
            let built = dir.path().join("libdemo.so");
            let made = std::process::Command::new("cc")
                .args(["-shared", "-fPIC", "-o"])
                .arg(&built)
                .arg(concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/tests/fixtures/zeus/demo.c"
                ))
                .status();
            match made {
                Ok(status) => assert!(status.success(), "cc refused the fixture"),
                Err(e) => {
                    crate::platform::test_skip::skip("cc", &e.to_string());
                    return Ok(());
                }
            }
            let copy = in_memory(&built)?;
            assert_ne!(copy, in_memory(&built)?);
            std::fs::remove_file(&built)?;
            let handle = dlopen(&copy)?;
            // SAFETY: a handle that was just opened and is never closed.
            let found = unsafe { libc::dlsym(handle, c"zeus_manifest".as_ptr()) };
            assert!(!found.is_null());
            Ok(())
        }

        /// `/proc` is always mounted `noexec`; this test runs from its folder.
        #[test]
        fn a_volume_that_lets_nothing_run_is_known() -> Res {
            assert!(lets_nothing_run(c"/proc"));
            let here = std::env::current_exe()?;
            let here = CString::new(here.as_os_str().as_bytes())?;
            assert!(!lets_nothing_run(&here));
            assert!(!lets_nothing_run(c"/no/such/file"));
            Ok(())
        }
    }
}

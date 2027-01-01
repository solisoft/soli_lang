//! `Stats = @zeus{ … }`: functions in Zeus, written in a Soli file.
//!
//! ```soli
//! Stats = @zeus{
//!   def count_lines(text: String) -> Int
//!     …
//!   end
//! }
//! Stats.count_lines(body)
//! ```
//!
//! The block is a class whose methods are its functions, but for those whose
//! name starts with `_`. It is compiled when the file runs, once for each
//! source, and kept in `~/.cache/soli/zeus`. A server in production never
//! compiles: `soli zeus build` puts the libraries in `native/zeus` before the
//! deployment, and a block that is missing there raises as the application loads.
//!
//! There is no `#{…}` into a block, so machine code is never made from data.
//!
//! The compiler gets a file that has the name of the Soli one and the block on
//! its own lines, so what it says about a mistake, and what the library says
//! about an index out of bounds, names the place in the Soli file.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use sha2::{Digest, Sha256};

use crate::ast::ExprKind;
use crate::error::TypeError;
use crate::interpreter::environment::Environment;
use crate::interpreter::value::{Class, NativeFunction, Value};
use crate::lexer::TokenKind;
use crate::span::Span;

const OPENING: &str = "@zeus{";

/// In a protected bundle, what a block holds instead of its source.
const SEAL: &str = "sha256:";

/// How long the cache keeps a library that nothing opens.
const UNUSED: Duration = Duration::from_secs(30 * 24 * 60 * 60);

const EXPORT: &str = "export ";

/// Set by a server in production.
static ONLY_COMPILED: AtomicBool = AtomicBool::new(false);

pub fn only_compiled(yes: bool) {
    ONLY_COMPILED.store(yes, Ordering::Relaxed);
}

pub fn register(env: &mut Environment) {
    let block = NativeFunction::new("__zeus_block", Some(4), |args| {
        let [Value::String(name), Value::String(source), Value::String(file), Value::Int(line)] =
            args
        else {
            return Err("__zeus_block expects a name, a source, a file and a line".to_string());
        };
        let root = crate::serve::tenant::app_root();
        let block = Block {
            name,
            source,
            file: place(Path::new(&**file), &root),
            line: usize::try_from(*line).unwrap_or(1),
        };
        block.class(&root).map(Value::Class)
    });
    env.define("__zeus_block".to_string(), Value::NativeFunction(block));
}

struct Block<'a> {
    name: &'a str,
    source: &'a str,
    /// The Soli file, seen from the application.
    file: PathBuf,
    line: usize,
}

/// `file` seen from `root`, or its name alone when it is elsewhere.
fn place(file: &Path, root: &Path) -> PathBuf {
    let real = |path: &Path| std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let file = real(file);
    let inside = file.strip_prefix(real(root)).ok().map(Path::to_path_buf);
    inside
        .or_else(|| file.file_name().map(PathBuf::from))
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| PathBuf::from("inline.sl"))
}

fn this_system() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

/// Where `soli zeus build` puts the libraries of a system.
fn deployed(root: &Path, system: &str) -> PathBuf {
    root.join("native/zeus").join(system)
}

fn hex(bytes: impl IntoIterator<Item = u8>) -> String {
    bytes.into_iter().map(|b| format!("{b:02x}")).collect()
}

/// What stands for a source in the name of its library, and in a protected
/// bundle.
fn seal(source: &str) -> String {
    match source.trim() {
        sealed if sealed.starts_with(SEAL) => sealed.to_string(),
        _ => format!("{SEAL}{}", hex(Sha256::digest(source))),
    }
}

impl Block<'_> {
    fn at(&self) -> String {
        format!("{}:{}", self.file.display(), self.line)
    }

    /// The file of the library: made from all that goes in it.
    fn library(&self, made_with: &str) -> String {
        let mut hash = Sha256::new();
        for part in [self.name, &seal(self.source), &self.at(), made_with] {
            hash.update(part.len().to_le_bytes());
            hash.update(part);
        }
        let key = hex(hash.finalize().into_iter().take(8));
        let stem = self.file.file_stem().unwrap_or_default().to_string_lossy();
        format!("{stem}-{key}")
    }

    fn class(&self, root: &Path) -> Result<Rc<Class>, String> {
        let suffix = std::env::consts::DLL_SUFFIX;
        let ready = deployed(root, &this_system()).join(self.library("") + suffix);
        if ready.exists() {
            return super::zeus::class_at(&ready, self.name);
        }
        if ONLY_COMPILED.load(Ordering::Relaxed) || self.source.trim().starts_with(SEAL) {
            return Err(format!(
                "the @zeus block of {} is not compiled for this system: run `soli zeus build` \
                 before the deployment, and deploy native/zeus",
                self.at()
            ));
        }
        let compiler = compiler(&self.at())?;
        let cache = cache()?;
        let stamp = std::fs::metadata(&compiler).and_then(|m| m.modified()).ok();
        let made_with = format!("{} {stamp:?}", compiler.display());
        let library = cache.join(self.library(&made_with) + suffix);
        if !library.exists() {
            // One at a time: the workers of a server load the same files together.
            static BUILDING: Mutex<()> = Mutex::new(());
            let _one = BUILDING.lock().unwrap_or_else(PoisonError::into_inner);
            if !library.exists() {
                self.compile(&compiler, &library)?;
                sweep(&cache, SystemTime::now());
            }
        }
        mark_used(&library);
        super::zeus::class_at(&library, self.name)
    }

    fn compile(&self, compiler: &Path, library: &Path) -> Result<(), String> {
        let failed = |what: &str, e: std::io::Error| format!("@zeus of {}: {what}: {e}", self.at());
        let folder = library.parent().unwrap_or(Path::new("."));
        std::fs::create_dir_all(folder).map_err(|e| failed("cannot keep the library", e))?;
        let scratch = tempfile::tempdir_in(folder).map_err(|e| failed("no room to compile", e))?;
        let source = scratch.path().join(&self.file);
        std::fs::create_dir_all(source.parent().unwrap_or(scratch.path()))
            .and_then(|()| std::fs::write(&source, exported(self.source, self.line)))
            .map_err(|e| failed("no room to compile", e))?;

        let done = std::process::Command::new(compiler)
            .arg("build")
            .arg(&self.file)
            .args(["--lib", "-o", "built"])
            .current_dir(scratch.path())
            .stdin(std::process::Stdio::null())
            .output()
            .map_err(|e| failed("cannot run zeus", e))?;
        if !done.status.success() {
            let said = String::from_utf8_lossy(&done.stderr);
            return Err(format!(
                "the @zeus block of {} does not compile\n\n{}",
                self.at(),
                as_written(said.trim_end())
            ));
        }
        // Whole or absent, for another process that compiles the same.
        std::fs::rename(scratch.path().join("built"), library)
            .map_err(|e| failed("cannot keep the library", e))
    }
}

/// `~/.cache/soli/zeus`, beside the runtimes that Soli downloads.
fn cache() -> Result<PathBuf, String> {
    let folder = |name: &str| {
        std::env::var_os(name)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    let base = folder("XDG_CACHE_HOME").or_else(|| Some(folder("HOME")?.join(".cache")));
    let base = base.ok_or("there is no HOME to keep the library of a @zeus block in")?;
    Ok(base.join("soli/zeus"))
}

/// Removes from the cache what was not opened for [`UNUSED`]: each edit of a
/// block leaves a library behind.
fn sweep(cache: &Path, now: SystemTime) {
    for entry in std::fs::read_dir(cache).into_iter().flatten().flatten() {
        let used = entry.metadata().and_then(|m| m.modified());
        let idle = used.is_ok_and(|used| now.duration_since(used).is_ok_and(|age| age > UNUSED));
        if !idle {
            continue;
        }
        let path = entry.path();
        // A folder is what a compilation that was killed left.
        let gone = if path.is_dir() {
            std::fs::remove_dir_all(&path)
        } else {
            std::fs::remove_file(&path)
        };
        if let Err(e) = gone {
            eprintln!("warning: cannot remove {}: {e}", path.display());
        }
    }
}

/// Dates a library of the cache from today, once a day.
fn mark_used(library: &Path) {
    let Ok(file) = std::fs::File::open(library) else {
        return;
    };
    let old = file.metadata().and_then(|m| m.modified()).is_ok_and(|at| {
        let age = at.elapsed().unwrap_or_default();
        age > Duration::from_secs(24 * 60 * 60)
    });
    if old {
        // ignored: a library whose date stays old is only compiled once more.
        let _ = file.set_modified(SystemTime::now());
    }
}

fn compiler(at: &str) -> Result<PathBuf, String> {
    crate::zeus_compiler::get()
        .map_err(|why| format!("the @zeus block of {at} cannot be compiled: {why}"))
}

/// The block on its own lines of a file, with its functions exported.
fn exported(source: &str, line: usize) -> String {
    let mut text = "\n".repeat(line.saturating_sub(1));
    let mut done = 0;
    for at in to_export(source) {
        text.extend([&source[done..at], EXPORT]);
        done = at;
    }
    text + &source[done..]
}

/// Where [`exported`] writes an `export`.
fn to_export(source: &str) -> impl Iterator<Item = usize> + '_ {
    let functions = crate::lexer::zeus_functions(source).into_iter();
    functions.filter_map(|function| function.to_export)
}

/// What the compiler says, without the `export` that [`exported`] added: the
/// `--> file:line:column`, the line and its carets.
fn as_written(said: &str) -> String {
    let lines: Vec<&str> = said.lines().collect();
    let mut out: Vec<String> = lines.iter().map(|line| line.to_string()).collect();
    for (i, line) in lines.iter().enumerate() {
        let Some((gutter, code)) = line.split_once(" | ") else {
            continue;
        };
        let margin = code.len() - code.trim_start().len();
        if gutter.trim().parse::<usize>().is_err() || !code[margin..].starts_with("export def ") {
            continue;
        }
        out[i] = line.replacen(EXPORT, "", 1);
        let Some((place, column)) = i
            .checked_sub(2)
            .and_then(|i| lines[i].rsplit_once(':'))
            .and_then(|(place, column)| Some((place, column.parse::<usize>().ok()?)))
        else {
            continue;
        };
        if column > margin + EXPORT.len() {
            out[i - 2] = format!("{place}:{}", column - EXPORT.len());
            if let Some(carets) = lines.get(i + 1) {
                out[i + 1] = carets.replacen(&" ".repeat(EXPORT.len()), "", 1);
            }
        }
    }
    out.join("\n")
}

/// `soli zeus build`: every block of the application at `root`, compiled for
/// this system. Gives what was built, or everything that went wrong.
pub fn build(root: &Path) -> Result<Vec<String>, Vec<String>> {
    let folder = deployed(root, &this_system());
    let (mut built, mut kept) = (Vec::new(), Vec::new());
    let mut wrong = each_block(root, |block| {
        let library = folder.join(block.library("") + std::env::consts::DLL_SUFFIX);
        kept.push(library.clone());
        block.compile(&compiler(&block.at())?, &library)?;
        built.push(format!("{}  {}", block.at(), block.name));
        Ok(())
    });
    let mut views = Vec::new();
    views_with_a_block(&root.join("app"), &mut views);
    for view in views {
        wrong.push(format!(
            "{}: a @zeus block does not go in a view: move it to app/services",
            place(&view, root).display()
        ));
    }
    if !wrong.is_empty() {
        return Err(wrong);
    }
    for entry in std::fs::read_dir(&folder).into_iter().flatten().flatten() {
        if !kept.contains(&entry.path()) {
            if let Err(e) = std::fs::remove_file(entry.path()) {
                eprintln!("warning: cannot remove {}: {e}", entry.path().display());
            }
        }
    }
    Ok(built)
}

/// Before `soli build`: the libraries that the bundle takes along, compiled now
/// when it is for this system. `target` is a name such as `linux-arm64`.
pub fn for_bundle(root: &Path, target: Option<&str>) -> Result<(), Vec<String>> {
    let system = target.map_or_else(this_system, |target| {
        let (os, processor) = target.split_once('-').unwrap_or((target, ""));
        let os = if os == "darwin" { "macos" } else { os };
        let processor = match processor {
            "amd64" => "x86_64",
            "arm64" => "aarch64",
            other => other,
        };
        format!("{os}-{processor}")
    });
    let suffix = match system.split_once('-') {
        Some(("macos", _)) => ".dylib",
        _ => ".so",
    };
    let folder = deployed(root, &system);
    let missing = each_block(root, |block| {
        if folder.join(block.library("") + suffix).exists() {
            return Ok(());
        }
        Err(format!(
            "the @zeus block of {} is not compiled for {system}: run `soli zeus build` on that \
             system, and bring its native/zeus/{system} here",
            block.at()
        ))
    });
    // A compiler is worth a download for the blocks that are not there only.
    let here = system == this_system();
    if here && (!missing.is_empty() || crate::zeus_compiler::ready().is_some()) {
        for block in build(root)? {
            println!("  Compiled {block}");
        }
        return Ok(());
    }
    if missing.is_empty() {
        Ok(())
    } else {
        Err(missing)
    }
}

/// Runs `f` on every block of the code of the application, and gives what went
/// wrong.
fn each_block(root: &Path, mut f: impl FnMut(&Block) -> Result<(), String>) -> Vec<String> {
    let mut wrong = Vec::new();
    let folders = ["app", "config", "lib", "stdlib", "engines"];
    let code = folders.map(|folder| crate::serve::sl_load_order(&root.join(folder)));
    for path in code.into_iter().flatten() {
        let blocks = blocks_of(&path).unwrap_or_else(|e| {
            wrong.push(format!("{}: {e}", path.display()));
            Vec::new()
        });
        for (name, source, line) in blocks {
            let block = Block {
                name: &name,
                source: &source,
                file: place(&path, root),
                line,
            };
            wrong.extend(f(&block).err());
        }
    }
    wrong
}

fn views_with_a_block(folder: &Path, found: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let path = entry.path();
        // Not through a link, which may lead back here.
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            views_with_a_block(&path, found);
        } else if path.extension().is_some_and(|e| e == "slv" || e == "erb") {
            let text = std::fs::read_to_string(&path).unwrap_or_default();
            // In its code: a page may well explain what a block is.
            let has_one = text.contains(OPENING)
                && crate::template::parser::extract_lintable_code(&text)
                    .is_ok_and(|code| code.contains(OPENING));
            if has_one {
                found.push(path);
            }
        }
    }
}

/// The name, the source and the line of each block of a file.
fn blocks_of(path: &Path) -> Result<Vec<(String, String, usize)>, String> {
    let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    if !text.contains(OPENING) {
        return Ok(Vec::new());
    }
    let tokens = crate::lexer::Scanner::new(&text).scan_tokens();
    let tokens = tokens.map_err(|e| e.to_string())?;
    let program = crate::parser::Parser::new(tokens)
        .parse()
        .map_err(|e| e.to_string())?;
    let mut blocks = Vec::new();
    crate::ast::walk::walk_program(&program, &mut |_| {}, &mut |expr| {
        if let ExprKind::ZeusBlock { name, source } = &expr.kind {
            let name = name.clone().unwrap_or_default();
            blocks.push((name, source.clone(), expr.span.line as usize));
        }
    });
    Ok(blocks)
}

/// Where the source of each block of `text` starts, and what it is.
fn sources_in(text: &str) -> Vec<(usize, String)> {
    if !text.contains(OPENING) {
        return Vec::new();
    }
    let tokens = crate::lexer::Scanner::new(text).scan_tokens();
    let blocks = tokens.unwrap_or_default().into_iter();
    blocks
        .filter_map(|token| match token.kind {
            TokenKind::ZeusBlock(source) => {
                Some((token.span.start as usize + OPENING.len(), source))
            }
            _ => None,
        })
        .collect()
}

/// `text` with a seal in place of the source of each block: a protected bundle
/// carries the libraries, and no source. The lines that follow do not move.
pub fn sealed(text: &str) -> String {
    let mut out = String::new();
    let mut done = 0;
    for (start, source) in sources_in(text) {
        out.push_str(&text[done..start]);
        out.push_str(&seal(&source));
        out.push_str(&"\n".repeat(source.matches('\n').count()));
        done = start + source.len();
    }
    out + &text[done..]
}

/// `soli check`: what Zeus finds wrong in the blocks of `text`, at its place in
/// the Soli file. Nothing without the compiler: they are then only known to be
/// well closed.
pub fn mistakes(text: &str) -> Vec<TypeError> {
    let blocks = sources_in(text);
    if blocks.is_empty() {
        return Vec::new();
    }
    let Some(zeus) = crate::zeus_compiler::checker() else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for (start, source) in blocks {
        let answer = check(&zeus, &exported(&source, 1));
        let listed = answer.and_then(|answer| {
            let list = answer["diagnostics"].as_array().cloned();
            list.ok_or_else(|| "its answer holds no diagnostics".to_string())
        });
        match listed {
            Ok(list) => found.extend(list.iter().map(|said| {
                let offset = |key: &str| {
                    let at = said["span"][key].as_u64().unwrap_or(0) as usize;
                    start + in_source(&source, at)
                };
                let mut message = format!(
                    "Zeus {}: {}",
                    said["code"].as_str().unwrap_or("error"),
                    said["message"].as_str().unwrap_or("this is not right")
                );
                if let Some(help) = said["help"].as_str() {
                    message.push_str(&format!(" ({help})"));
                }
                TypeError::General {
                    message,
                    span: span_of(text, offset("start"), offset("end")),
                }
            })),
            Err(e) => found.push(TypeError::General {
                message: format!("`zeus check` does not answer: {e}"),
                span: span_of(text, start - OPENING.len(), start),
            }),
        }
    }
    found
}

fn check(zeus: &Path, source: &str) -> Result<serde_json::Value, String> {
    let scratch = tempfile::tempdir().map_err(|e| e.to_string())?;
    std::fs::write(scratch.path().join("block.zs"), source).map_err(|e| e.to_string())?;
    let done = std::process::Command::new(zeus)
        .args(["check", "block.zs", "--json"])
        .current_dir(scratch.path())
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| e.to_string())?;
    serde_json::from_slice(&done.stdout).map_err(|e| {
        let said = String::from_utf8_lossy(&done.stderr);
        format!("{e} {}", said.trim()).trim_end().to_string()
    })
}

/// The place in a source of an offset in what [`exported`] made of it.
fn in_source(source: &str, at: usize) -> usize {
    let mut added = 0;
    for def in to_export(source) {
        if at < def + added + EXPORT.len() {
            return if at < def + added { at - added } else { def };
        }
        added += EXPORT.len();
    }
    at - added
}

fn span_of(text: &str, start: usize, end: usize) -> Span {
    let near = |mut at: usize| {
        at = at.min(text.len());
        while !text.is_char_boundary(at) {
            at -= 1;
        }
        at
    };
    let start = near(start);
    let before = &text[..start];
    let line = before.rfind('\n').map_or(0, |at| at + 1);
    Span::new(
        start,
        near(end).max(start),
        before.matches('\n').count() + 1,
        before[line..].chars().count() + 1,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn functions_are_exported_but_for_helpers() {
        let source = "\n  def f(x: Int) -> Int\n    x\n  end\n\n  def _g\n  end\n  def h<T>(x: T)\n  end\n  export def i\n  end\n    def j\n";
        let wanted = "\n\n\n  export def f(x: Int) -> Int\n    x\n  end\n\n  def _g\n  end\n  def h<T>(x: T)\n  end\n  export def i\n  end\n    def j\n";
        assert_eq!(exported(source, 3), wanted);
    }

    #[test]
    fn a_place_in_what_zeus_reads_is_a_place_in_the_source() {
        let source = "\n  def f\n  end\n  def _g\n  end\n  def h\n  end\n";
        let made = exported(source, 1);
        for word in ["def f", "def _g", "def h"] {
            let (from, to) = (made.find(word), source.find(word));
            assert_eq!(from.map(|at| in_source(source, at)), to, "{word}");
        }
        // The `export` that is not in the source is its `def`.
        assert_eq!(
            made.find("export def h").map(|at| in_source(source, at)),
            source.find("def h")
        );
        assert_eq!(in_source(source, made.len()), source.len());

        let text = "é = 1\nn = @zeus{ é y }";
        let at = text.find(" y").unwrap_or(0) + 1;
        let span = span_of(text, at, at + 1);
        assert_eq!((span.line, span.column), (2, 14));
        assert_eq!(&text[span.start as usize..span.end as usize], "y");
    }

    #[test]
    fn a_sealed_block_keeps_its_library_and_the_lines_after_it() {
        let text = "a = 1\nS = @zeus{\n  def f -> Int\n    1\n  end\n}\nb = 2\n";
        let kept = sealed(text);
        assert!(!kept.contains("def f"), "{kept}");
        assert_eq!(kept.lines().count(), text.lines().count());
        assert!(kept.ends_with("}\nb = 2\n"));
        let library = |text: &str| {
            let (_, source) = sources_in(text).remove(0);
            let file = PathBuf::from("app/s.sl");
            let (name, line) = ("S", 2);
            Block {
                name,
                source: &source,
                file,
                line,
            }
            .library("")
        };
        assert_eq!(library(&kept), library(text));
        assert_ne!(library(text), library(&text.replace("    1", "    2")));
        assert_eq!(sealed("x = 1\n"), "x = 1\n");
    }

    #[test]
    fn the_cache_drops_what_was_not_opened_for_a_month() -> std::io::Result<()> {
        let cache = tempfile::tempdir()?;
        let at = |name: &str| cache.path().join(name);
        for name in ["old.so", "new.so"] {
            std::fs::write(at(name), "")?;
        }
        std::fs::create_dir(at(".tmpkilled"))?;
        let long_ago = SystemTime::now() - 2 * UNUSED;
        std::fs::File::open(at("old.so"))?.set_modified(long_ago)?;
        sweep(cache.path(), SystemTime::now());
        assert!(!at("old.so").exists() && at("new.so").exists() && at(".tmpkilled").exists());

        std::fs::File::open(at("new.so"))?.set_modified(long_ago)?;
        mark_used(&at("new.so"));
        sweep(cache.path(), SystemTime::now());
        assert!(at("new.so").exists());
        sweep(cache.path(), SystemTime::now() + 2 * UNUSED);
        assert_eq!(std::fs::read_dir(cache.path())?.count(), 0);
        Ok(())
    }

    #[test]
    fn a_mistake_is_shown_as_it_was_written() {
        let said = "error[E0211]: `P` cannot cross to C\n --> a.sl:8:21\n  |\n8 |   export def bad(p: P) -> Int\n  |                     ^\n";
        let wanted = "error[E0211]: `P` cannot cross to C\n --> a.sl:8:14\n  |\n8 |   def bad(p: P) -> Int\n  |              ^";
        assert_eq!(as_written(said.trim_end()), wanted);
        let other = " --> a.sl:9:11\n  |\n9 |     p.x + y\n  |           ^";
        assert_eq!(as_written(other), other);
    }
}

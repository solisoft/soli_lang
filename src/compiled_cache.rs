//! Compiled module cache for avoiding repeated compilation.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use crate::error::SolilangError;
use crate::lexer::Scanner;
use crate::module::ModuleResolver;
use crate::parser::Parser;
use crate::types::TypeChecker;
use crate::vm::chunk::CompiledModule;
use crate::vm::Compiler;

/// Most compiled modules kept (see `get_or_compile`).
const MODULE_CACHE_MAX: usize = 128;

#[derive(Hash, PartialEq, Eq)]
struct CacheKey {
    source: String,
    path: Option<std::path::PathBuf>,
    type_check: bool,
    markers: (bool, bool),
}

static MODULE_CACHE: OnceLock<Arc<Mutex<HashMap<CacheKey, CompiledModule>>>> = OnceLock::new();

fn get_cache() -> &'static Arc<Mutex<HashMap<CacheKey, CompiledModule>>> {
    MODULE_CACHE.get_or_init(|| Arc::new(Mutex::new(HashMap::new())))
}

pub fn get_or_compile(
    source: &str,
    source_path: Option<&std::path::Path>,
    type_check: bool,
) -> Result<CompiledModule, SolilangError> {
    // The markers a module carries depend on what was listening when it was
    // compiled (`Op::CoverLine` under coverage, `Op::DebugStmt` under a
    // debugger), so that is part of the key: bytecode compiled without them
    // must not be handed to a process that needs them, nor the reverse.
    let markers = (
        crate::coverage::global_coverage_tracker_installed(),
        crate::debug::is_debuggee(),
    );
    let cache_key = CacheKey {
        source: source.to_owned(),
        path: source_path.map(|p| p.to_owned()),
        type_check,
        markers,
    };

    if let Some(cached) = get_cache().lock().unwrap().get(&cache_key) {
        return Ok(cached.clone());
    }

    let (compiled, cacheable) = compile(source, source_path, type_check)?;
    // Imports are inlined. The same source can resolve to edited dependencies.
    if !cacheable {
        return Ok(compiled);
    }

    {
        let mut cache = get_cache().lock().unwrap();
        // Keyed by the whole source, so each edited version of a file is a new
        // entry that the old ones never make room for. Past the cap, start over:
        // a recompile is cheap next to keeping every revision for the process's
        // life.
        if cache.len() >= MODULE_CACHE_MAX {
            cache.clear();
        }
        cache.insert(cache_key, compiled.clone());
    }

    Ok(compiled)
}

fn compile(
    source: &str,
    source_path: Option<&std::path::Path>,
    type_check: bool,
) -> Result<(CompiledModule, bool), SolilangError> {
    // `run_vm` can be the first entry point a library caller or a test hits:
    // without the hooks the type checker sees an empty builtin table.
    crate::install_runtime_hooks();
    let tokens = Scanner::new(source).scan_tokens()?;

    let mut program = Parser::new(tokens).parse()?;

    let imports = crate::has_imports(&program);
    if let Some(path) = source_path.filter(|_| imports) {
        let base_dir = crate::import_base_dir(path);
        let mut resolver = ModuleResolver::new(base_dir);
        program = resolver
            .resolve(program, path)
            .map_err(crate::module_resolution_error)?;
    }

    if type_check {
        let mut checker = TypeChecker::new();
        if let Err(errors) = checker.check(&program) {
            return Err(errors.into_iter().next().unwrap().into());
        }
    }

    let module = Compiler::compile(&program).map_err(|e| crate::error::RuntimeError::General {
        message: format!("Compile error: {}", e),
        span: crate::span::Span::new(0, 0, 1, 1),
    })?;

    Ok((module, !imports))
}

pub fn clear_cache() {
    if let Some(cache) = MODULE_CACHE.get() {
        cache.lock().unwrap().clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn imports_are_resolved_again_after_a_path_or_dependency_change() {
        let dir = tempfile::tempdir().expect("tempdir");
        let other = tempfile::tempdir().expect("other");
        let main = dir.path().join("main.sl");
        let dependency = dir.path().join("helper.sl");
        let source = "import \"./helper.sl\"\n";
        std::fs::write(&main, source).expect("main");
        std::fs::write(&dependency, "let helper_value = 1\n").expect("helper");
        assert!(get_or_compile(source, Some(&main), false).is_ok());
        assert!(get_or_compile(source, Some(&other.path().join("main.sl")), false).is_err());
        std::fs::write(&dependency, "let =\n").expect("edit");
        assert!(get_or_compile(source, Some(&main), false).is_err());
    }

    #[test]
    fn unchecked_compilation_does_not_bypass_type_checking() {
        let source = "let cache_test: Int = \"wrong\"";
        assert!(get_or_compile(source, None, false).is_ok());
        assert!(get_or_compile(source, None, true).is_err());
    }
}

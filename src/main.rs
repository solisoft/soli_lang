//! Soli CLI: Execute files or run the REPL.

mod cli;
use soli_cloud as cloud;

#[cfg(not(target_arch = "wasm32"))]
use mimalloc::MiMalloc;

/// mimalloc, telling the allocation profiler (`--profile=alloc`) how many
/// bytes each allocation asks for, and `soli test`'s heap meter how many each
/// allocation takes and each free gives back. Without an allocation profile
/// or `soli test`, each report is one relaxed atomic load.
#[cfg(not(target_arch = "wasm32"))]
struct CountingAlloc;

#[cfg(not(target_arch = "wasm32"))]
impl CountingAlloc {
    /// Counts the memory at `ptr`, unless the system had none to give: a
    /// program goes on after `Floats.new` of a length that no machine holds.
    #[inline]
    fn count(ptr: *mut u8, size: usize) -> *mut u8 {
        if !ptr.is_null() {
            solilang::debug::profiler::note_alloc(size);
            solilang::debug::heap::note_alloc(size);
        }
        ptr
    }
}

#[cfg(not(target_arch = "wasm32"))]
unsafe impl std::alloc::GlobalAlloc for CountingAlloc {
    #[inline]
    unsafe fn alloc(&self, layout: std::alloc::Layout) -> *mut u8 {
        Self::count(MiMalloc.alloc(layout), layout.size())
    }

    #[inline]
    unsafe fn alloc_zeroed(&self, layout: std::alloc::Layout) -> *mut u8 {
        Self::count(MiMalloc.alloc_zeroed(layout), layout.size())
    }

    #[inline]
    unsafe fn dealloc(&self, ptr: *mut u8, layout: std::alloc::Layout) {
        solilang::debug::heap::note_free(layout.size());
        MiMalloc.dealloc(ptr, layout)
    }

    #[inline]
    unsafe fn realloc(&self, ptr: *mut u8, layout: std::alloc::Layout, new_size: usize) -> *mut u8 {
        let moved = MiMalloc.realloc(ptr, layout, new_size);
        if new_size > layout.size() {
            return Self::count(moved, new_size - layout.size());
        }
        solilang::debug::heap::note_free(layout.size() - new_size);
        moved
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

/// On macOS mimalloc tags the memory it maps with `mi_option_os_tag`, 100 by
/// default: the number macOS names `VM_MEMORY_IOACCELERATOR`. vmmap,
/// Instruments and memory reports then file the whole heap of a server's
/// workers as GPU memory. 240 is `VM_MEMORY_APPLICATION_SPECIFIC_1`.
///
/// mimalloc reads the tag when it maps memory, and its first arena (1 GiB
/// reserved) keeps the tag of the first allocation: `main` is too late, Rust's
/// runtime has allocated by then. A dyld initializer of the binary runs before
/// that; no dependency allocates from one. `MIMALLOC_OS_TAG`, when set, wins.
#[cfg(target_os = "macos")]
#[used]
#[link_section = "__DATA,__mod_init_func"]
static TAG_HEAP_MEMORY: extern "C" fn() = tag_heap_memory;

#[cfg(target_os = "macos")]
extern "C" fn tag_heap_memory() {
    extern "C" {
        fn mi_option_set(option: std::ffi::c_int, value: std::ffi::c_long);
    }
    const MI_OPTION_OS_TAG: std::ffi::c_int = 18;
    const VM_MEMORY_APPLICATION_SPECIFIC_1: std::ffi::c_long = 240;
    // `std::env` would allocate, mapping the first arena with the old tag.
    // SAFETY: a NUL-terminated name; the result is only compared to null.
    if !unsafe { libc::getenv(c"MIMALLOC_OS_TAG".as_ptr()) }.is_null() {
        return;
    }
    // SAFETY: plain integers; mimalloc's options are statics, usable before
    // its own initialization.
    unsafe { mi_option_set(MI_OPTION_OS_TAG, VM_MEMORY_APPLICATION_SPECIFIC_1) }
}

/// Install a SIGTERM/SIGINT handler that exits via `process::exit(0)` so atexit
/// handlers run on graceful shutdown — including the LLVM coverage profile
/// flush used by `cargo llvm-cov`. Without this, coverage data from the
/// `soli serve` subprocess is lost when integration tests kill it.
#[cfg(unix)]
fn install_graceful_shutdown_handler() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Once;

    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        use nix::sys::signal::{sigaction, SaFlags, SigAction, SigHandler, SigSet, Signal};

        static EXITING: AtomicBool = AtomicBool::new(false);

        extern "C" fn handle_signal(_sig: i32) {
            if EXITING.swap(true, Ordering::SeqCst) {
                return;
            }
            // An EUI window is up: exiting under a live GPU device from a
            // signal handler segfaults in the driver's teardown. Ask the
            // window to close instead; the main thread then shuts down in
            // order and returns.
            #[cfg(feature = "eui-desktop")]
            if eui_client::app::window_is_open() {
                eui_client::app::request_exit();
                return;
            }
            std::process::exit(0);
        }

        let action = SigAction::new(
            SigHandler::Handler(handle_signal),
            SaFlags::empty(),
            SigSet::empty(),
        );
        // Best-effort: ignore failures — production behavior is unchanged
        // if the install fails for any reason.
        unsafe {
            let _ = sigaction(Signal::SIGTERM, &action);
            let _ = sigaction(Signal::SIGINT, &action);
        }
    });
}

#[cfg(not(unix))]
fn install_graceful_shutdown_handler() {}

/// SEC-084: the test runner mints a fresh UUID v4 per run and hands it
/// to each child server via `SOLI_INTERNAL_TEST_RUNNER`. The previous
/// gate accepted the literal `"1"`, which any deploy-script env leak
/// (`export SOLI_INTERNAL_TEST_RUNNER=1` on a build machine, a CI step
/// that re-uses a parent shell's environment, ...) would silently turn
/// into "SSRF guardrail off". Requiring a well-formed UUID raises the
/// bar — operators don't accidentally generate UUIDs by mistake.
///
/// This is a configuration foot-gun reduction, not a cryptographic
/// gate: a determined attacker who can write to the server process's
/// environment already owns the box. The goal is to refuse the easy
/// accidental misconfigurations.
fn is_internal_test_runner_token(value: &str) -> bool {
    match uuid::Uuid::parse_str(value.trim()) {
        Ok(uuid) => uuid.get_version_num() == 4,
        Err(_) => false,
    }
}

fn main() {
    // Spawned by an EUI window as its confined worker: take that role and
    // nothing else, before anything here touches a file or a signal.
    #[cfg(feature = "eui-desktop")]
    {
        let args: Vec<String> = std::env::args().skip(1).collect();
        if let Some(code) = eui_client::worker::entry(&args) {
            std::process::exit(code);
        }
    }

    install_graceful_shutdown_handler();
    solilang::install_runtime_hooks();

    // SEC-017 / SEC-084: the test runner (`soli test`) signals child
    // processes (test-server `soli serve` instances) that they should
    // permit loopback / private-IP outbound requests by setting
    // `SOLI_INTERNAL_TEST_RUNNER=<uuid-v4>`. Translate that env signal
    // *once* here, into the in-process `AtomicBool` the SSRF blocklist
    // consults — after this point env vars are never trusted again for
    // that decision. The value must be a well-formed UUID v4 minted by
    // the test runner; legacy `=1` payloads (and any other shape) are
    // rejected so an accidental env leak in production cannot disable
    // the SSRF guardrail.
    if let Ok(value) = std::env::var("SOLI_INTERNAL_TEST_RUNNER") {
        if is_internal_test_runner_token(&value) {
            solilang::interpreter::builtins::http_class::enable_ssrf_test_mode();
        }
    }

    cli::run();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_runner_token_accepts_uuid_v4() {
        // A real UUID v4 — what the test runner actually mints.
        let token = uuid::Uuid::new_v4().to_string();
        assert!(
            is_internal_test_runner_token(&token),
            "expected UUID v4 to be accepted: {}",
            token
        );
        // Tolerate surrounding whitespace from accidental env-var quoting.
        assert!(is_internal_test_runner_token(&format!("  {}  ", token)));
    }

    #[test]
    fn test_runner_token_rejects_legacy_and_garbage_values() {
        // SEC-084: the previous gate accepted "1" — that's the exact
        // foot-gun this refactor closes. Anything other than a v4 UUID
        // must be rejected outright.
        for v in [
            "",
            "1",
            "true",
            "yes",
            "on",
            // UUID v1 / v3 / v5 — wrong version.
            "00000000-0000-0000-0000-000000000000",
            "550e8400-e29b-11d4-a716-446655440000", // v1
            // Plausible-looking strings that aren't UUIDs at all.
            "abcdef0123456789",
            "test-runner",
            "550e8400-e29b-41d4-a716-44665544", // truncated
        ] {
            assert!(
                !is_internal_test_runner_token(v),
                "expected {:?} to be rejected",
                v
            );
        }
    }
}

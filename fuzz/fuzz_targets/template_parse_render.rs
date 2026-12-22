#![no_main]
//! Fuzz the template engine: tokenize, parse, and compile for the view VM.
//! Any input must produce a program or a clean error — never a panic or stack
//! overflow.
//!
//! The compiled view is not run. `<%= … %>` is the whole language: with the
//! builtins a view sees, fuzzer bytes could spawn a shell, write files or loop
//! without end on the host. (Until 3.2 the tree-walking renderer ran here.)

use libfuzzer_sys::fuzz_target;
use solilang::template::parser::parse_template;
use solilang::template::vm_template::VmTemplate;

fuzz_target!(|data: &[u8]| {
    let Ok(source) = std::str::from_utf8(data) else {
        return;
    };
    let Ok(nodes) = parse_template(source) else {
        return;
    };
    let _ = VmTemplate::compile_for_serve(&nodes);
});

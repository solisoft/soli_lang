//! Exit status matters when the locale comparison gates a release.
use std::process::{Command, Output};

fn compare(yaml: &str, reference: &str) -> Output {
    compare_target(yaml, reference, "target")
}

fn compare_target(yaml: &str, reference: &str, target: &str) -> Output {
    let dir = tempfile::tempdir().unwrap();
    let locales = dir.path().join("config/locales");
    std::fs::create_dir_all(&locales).unwrap();
    std::fs::write(locales.join("app.yml"), yaml).unwrap();
    Command::new(env!("CARGO_BIN_EXE_soli"))
        .current_dir(dir.path())
        .args(["i18n:missing", target, "--from", reference])
        .output()
        .unwrap()
}

#[test]
fn missing_keys_requires_a_nonempty_reference() {
    let yaml = "custom:\n  name: Hello\ntarget:\n  name: Bonjour\n";
    assert!(compare(yaml, "custom").status.success());
    assert_eq!(compare(yaml, "en").status.code(), Some(1));
    for output in [compare(yaml, "typo"), compare("custom: {}\n", "custom")] {
        assert_eq!(output.status.code(), Some(64));
        assert!(String::from_utf8_lossy(&output.stderr).contains("no translation keys"));
    }
}

#[test]
fn broken_yaml_cannot_pass_through_builtin_fallback() {
    for yaml in ["fr: [broken\n", "- invalid root\n"] {
        let output = compare_target(yaml, "en", "fr");
        assert_eq!(output.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&output.stderr).contains("app.yml"));
        assert!(!String::from_utf8_lossy(&output.stdout).contains("nothing missing"));
    }
}

#[test]
fn verbose_version_identifies_the_compiled_sources() -> Result<(), Box<dyn std::error::Error>> {
    let run = |args: &[&str]| -> Result<String, Box<dyn std::error::Error>> {
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_soli"))
            .args(args)
            .output()?;
        assert!(out.status.success());
        Ok(String::from_utf8(out.stdout)?)
    };
    let short = run(&["--version"])?;
    assert_eq!(short.trim(), format!("Soli {}", env!("CARGO_PKG_VERSION")));
    let detail = run(&["--version", "--verbose"])?;
    assert!(detail.starts_with(&short));
    for label in ["commit: ", "tree: ", "profile: ", "target: ", "features: "] {
        assert!(
            detail.lines().any(|line| line.starts_with(label)),
            "{detail}"
        );
    }
    let digest = detail
        .lines()
        .find_map(|line| line.strip_prefix("source-sha256: "))
        .ok_or("missing source digest")?;
    assert_eq!(digest.len(), 64);
    assert!(digest.bytes().all(|b| b.is_ascii_hexdigit()));
    Ok(())
}

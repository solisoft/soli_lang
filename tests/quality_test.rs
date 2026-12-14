use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    path::Path,
    process::Command,
};

fn run(root: &Path, args: &[&str], ok: bool) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_soli"))
        .args(args)
        .current_dir(root)
        .env("SOLI_NO_PIN", "1")
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.status.success(), ok, "{args:?}: {text}");
    text
}

#[test]
fn contracts_are_checked_against_the_saved_shape() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir(root.join("src")).unwrap();
    let path = root.join("src/order.sl");
    fs::write(&path, "struct Order\n  amount: Float\nend\n").unwrap();
    run(root, &["quality", "--baseline"], true);
    run(root, &["quality"], true);
    fs::write(&path, "struct Order\n  amount: String\nend\n").unwrap();
    assert!(run(root, &["quality"], false).contains("Order: contract changed"));
    fs::remove_file(root.join("soli-contracts.json")).unwrap();
    assert!(run(root, &["quality", "--ci"], false).contains("browser_path"));
}

#[test]
fn dependencies_come_from_the_code_and_strict_requires_a_map() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir_all(root.join("app/services")).unwrap();
    fs::write(
        root.join("app/services/domains.sl"),
        r#"
module A
  class One
    def load()
      B::Two.new()
    end
  end
end
module B
  class Two
    def load()
      A::One.new()
    end
  end
end"#,
    )
    .unwrap();
    fs::write(
        root.join("soli.toml"),
        "[architecture]\nstrict=true\n[contexts]\nA=[]",
    )
    .unwrap();
    let report = run(root, &["lint", "--architecture"], false);
    assert!(
        report.contains("A -> B -> A")
            && report.contains("missing [contexts] entry for B")
            && report.contains("does not let"),
        "{report}"
    );
    let graph: serde_json::Value =
        serde_json::from_str(&run(root, &["graph", "--domains"], true)).unwrap();
    assert_eq!(graph["A"][0], "B");
    fs::write(
        root.join("soli.toml"),
        "[architecture]\nallow_cycles=true\n[contexts]\nA=['B']\nB=['A']",
    )
    .unwrap();
    run(root, &["lint", "--architecture"], true);
    run(root, &["lint", "--cycles"], false);
}

#[test]
fn duplicate_bodies_ignore_local_names_and_keep_literals() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir(root.join("src")).unwrap();
    fs::write(
        root.join("soli.toml"),
        "[quality]\nmin_duplicate_statements=2\nmax_complexity=1",
    )
    .unwrap();
    fs::write(root.join("src/fees.sl"),"def first(x)\n let a = x + 1\n return a\nend\ndef second(y)\n let b = y + 1\n return b\nend\ndef third(z)\n let c = z + 2\n return c\nend\ndef choose(n)\n if n\n return 1\n end\nend").unwrap();
    let report = run(root, &["lint", "--duplicates"], false);
    assert!(
        report.contains("second: duplicate body") && !report.contains("third"),
        "{report}"
    );
    assert!(run(root, &["lint", "--complexity"], false).contains("choose: complexity"));
}

#[test]
fn benchmarks_fail_for_excess_queries() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        for _ in 0..6 {
            let (mut socket, _) = listener.accept().unwrap();
            let mut buffer = [0; 4096];
            assert!(socket.read(&mut buffer).unwrap() > 0);
            socket.write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\nx-soli-test-query-count: 3\r\nContent-Length: 2\r\n\r\nOK").unwrap();
        }
    });
    let config = |limit| {
        fs::write(
            root.join("soli.toml"),
            format!("[performance]\nurl='{url}'\nsamples=1\nmax_queries={limit}"),
        )
        .unwrap()
    };
    config(3);
    run(root, &["bench", "--baseline"], true);
    run(root, &["bench", "--check"], true);
    config(2);
    assert!(run(root, &["bench", "--check"], false).contains("queries: 3"));
    server.join().unwrap();
}

#[test]
fn shared_blocks_are_found_inside_distinct_functions() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir(root.join("src")).unwrap();
    fs::write(
        root.join("soli.toml"),
        "[quality]\nmin_duplicate_statements=2",
    )
    .unwrap();
    fs::write(root.join("src/blocks.sl"),"def first(x)\n print(x)\n print(x+1)\n return 0\nend\ndef second(y)\n print(y)\n print(y+1)\n return 2\nend").unwrap();
    assert!(run(root, &["lint", "--duplicates"], false).contains("duplicate block"));
}

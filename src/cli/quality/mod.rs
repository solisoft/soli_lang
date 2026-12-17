//! Project-wide checks. Only explicit CI runs start a browser or make HTTP requests.
mod analysis;
mod performance;
use serde::Deserialize;
use std::{env, fs, path::Path, process::Command};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const CONTRACTS: &str = "soli-contracts.json";

#[derive(Default, Deserialize)]
struct Config {
    #[serde(default)]
    architecture: Architecture,
    #[serde(default)]
    quality: Quality,
    performance: Option<performance::Budget>,
}
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Architecture {
    strict: bool,
    allow_cycles: bool,
}
#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Quality {
    min_duplicate_statements: usize,
    min_duplicate_body_statements: Option<usize>,
    mirrored_functions: Vec<[String; 2]>,
    max_complexity: usize,
    browser_path: String,
    browsers: Vec<String>,
}
impl Default for Quality {
    fn default() -> Self {
        Self {
            min_duplicate_statements: 6,
            min_duplicate_body_statements: None,
            mirrored_functions: Vec::new(),
            max_complexity: 15,
            browser_path: "tests/browser".into(),
            browsers: vec!["chromium".into()],
        }
    }
}

pub fn dispatch() {
    let mut args = env::args_os().skip(1);
    let Some(cmd) = args.next().and_then(|v| v.into_string().ok()) else {
        return;
    };
    if !matches!(cmd.as_str(), "quality" | "bench" | "graph" | "lint") {
        return;
    }
    let flags: Vec<_> = args.map(|v| v.to_string_lossy().into_owned()).collect();
    let first = flags.first().map_or("", String::as_str);
    let selected = match cmd.as_str() {
        "quality" | "bench" => true,
        "graph" => first == "--domains",
        "lint" => matches!(
            first,
            "--architecture" | "--cycles" | "--duplicates" | "--complexity"
        ),
        _ => false,
    };
    if !selected {
        return;
    }
    let threshold = match flags.as_slice() {
        [_, option, count]
            if first == "--duplicates"
                && matches!(
                    option.as_str(),
                    "--min-statements" | "--min-body-statements"
                ) =>
        {
            let Ok(n) = count.parse::<std::num::NonZeroUsize>() else {
                eprintln!("{option} requires a positive integer");
                std::process::exit(64)
            };
            Some((option.as_str(), n.get()))
        }
        _ => None,
    };
    if (flags.len() > 1 && threshold.is_none())
        || (cmd == "quality" && !matches!(first, "" | "--ci" | "--baseline"))
        || (cmd == "bench" && !matches!(first, "--check" | "--baseline"))
    {
        eprintln!("Usage: soli quality [--ci|--baseline], soli bench --check|--baseline, soli graph --domains, soli lint --architecture|--cycles|--duplicates|--complexity, soli lint --duplicates [--min-body-statements N | --min-statements N]");
        std::process::exit(if first == "--help" { 0 } else { 64 })
    }
    match run(&cmd, first, threshold) {
        Ok(()) => std::process::exit(0),
        Err(e) => {
            eprintln!("{cmd}: {e}");
            std::process::exit(1)
        }
    }
}

fn run(cmd: &str, flag: &str, threshold: Option<(&str, usize)>) -> Result<()> {
    let mut config: Config = match fs::read_to_string("soli.toml") {
        Ok(text) => toml::from_str(&text)?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Config::default(),
        Err(e) => return Err(e.into()),
    };
    if cmd == "bench" {
        return performance::run(
            config
                .performance
                .as_ref()
                .ok_or("missing [performance] in soli.toml")?,
            flag == "--baseline",
        );
    }
    let all = cmd == "quality";
    if let Some((option, n)) = threshold {
        if option == "--min-statements" {
            config.quality.min_duplicate_statements = n;
        }
        config.quality.min_duplicate_body_statements = Some(n);
    }
    if config.quality.min_duplicate_body_statements == Some(0) {
        return Err("min_duplicate_body_statements must be positive".into());
    }
    if config.quality.min_duplicate_statements == 0 {
        return Err("min_duplicate_statements must be positive".into());
    }
    let root = Path::new(".");
    let dir = if Path::new("app").is_dir() {
        "app"
    } else {
        "src"
    };
    let mut audit = analysis::Audit::new(&config.quality)?;
    let mut references = super::openapi::References::default();
    let mut files = vec![];
    for path in solilang::check::source_files(Path::new(dir)) {
        if solilang::app_layout::is_slice_spec(&path) {
            continue;
        }
        let source = fs::read_to_string(&path)?;
        let tokens = solilang::lexer::Scanner::new(&source)
            .scan_tokens()
            .map_err(|e| format!("{}: {e}", path.display()))?;
        let program = solilang::parser::Parser::new(tokens)
            .parse()
            .map_err(|e| format!("{}: {e}", path.display()))?;
        if all || matches!(flag, "--duplicates" | "--complexity") {
            audit.file(&path, &program, &config.quality)?;
        }
        if all {
            references.file(&path, &source, &program);
        }
        files.push((path, program, false));
    }
    if files.is_empty() {
        return Err(format!("no Soli source under {dir}/").into());
    }
    let architecture =
        solilang::serve::context_map::analyze(root, &files, config.architecture.strict)?;
    let graph = &architecture.dependencies;
    if cmd == "graph" {
        println!("{}", serde_json::to_string_pretty(graph)?);
        return Ok(());
    }
    let mut issues = vec![];
    if all || flag == "--architecture" {
        for v in architecture.violations {
            issues.push(format!("{}:{} {}", v.file.display(), v.line, v.message));
        }
    }
    if flag == "--cycles"
        || ((all || flag == "--architecture") && !config.architecture.allow_cycles)
    {
        issues.extend(analysis::cycles(graph));
    }
    if all || flag == "--duplicates" {
        issues.extend(audit.mirror_issues(&config.quality));
        issues.extend(audit.duplicates)
    }
    if all || flag == "--complexity" {
        issues.extend(audit.complexity)
    }
    println!("{} files, {} domains", files.len(), graph.len());
    if all {
        println!(
            "{} contracts, {} functions and methods",
            audit.contracts.len(),
            audit.functions
        );
        let unknown = references.unknown();
        if !unknown.is_empty() {
            return Err(unknown
                .iter()
                .map(|(path, line, name)| {
                    format!("{}:{line}: unknown struct {name}", path.display())
                })
                .collect::<Vec<_>>()
                .join("\n")
                .into());
        }
        audit.contracts.extend(references.bindings());
        child(&["check", dir, "--no-views"])?;
        if flag == "--baseline" {
            fs::write(
                CONTRACTS,
                serde_json::to_string_pretty(&audit.contracts)? + "\n",
            )?;
            println!("Wrote {CONTRACTS}");
            return Ok(());
        }
        if Path::new(CONTRACTS).try_exists()? {
            let previous: std::collections::BTreeMap<String, serde_json::Value> =
                serde_json::from_slice(&fs::read(CONTRACTS)?)?;
            for (name, old) in previous {
                if audit.contracts.get(&name) != Some(&old) {
                    issues.push(format!(
                        "{name}: contract changed or removed since {CONTRACTS}"
                    ))
                }
            }
        }
    }
    if !issues.is_empty() {
        return Err(issues.join("\n").into());
    }
    if flag == "--ci" {
        let q = &config.quality;
        if q.browsers.is_empty()
            || !Path::new(&q.browser_path).is_dir()
            || q.browser_path.starts_with('-')
        {
            return Err(
                "CI requires browser engines and an existing browser_path directory".into(),
            );
        }
        if !solilang::check::source_files(Path::new(&q.browser_path))
            .iter()
            .any(|path| path.to_string_lossy().ends_with("_spec.sl"))
        {
            return Err("CI requires at least one browser _spec.sl file".into());
        }
        for engine in &q.browsers {
            child(&[
                "test",
                &q.browser_path,
                &format!("--browser={engine}"),
                "--strict",
                "--max-pending",
                "0",
                "--require-assertions",
                "--no-coverage",
                "--reporter=html",
            ])?;
        }
        if let Some(budget) = config.performance.filter(|b| !b.url.is_empty()) {
            performance::run(&budget, false)?
        }
    }
    println!("Quality checks passed");
    Ok(())
}

fn child(args: &[&str]) -> Result<()> {
    let status = Command::new(env::current_exe()?).args(args).status()?;
    if !status.success() {
        return Err(format!("soli {} failed ({status})", args.join(" ")).into());
    }
    Ok(())
}

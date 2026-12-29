//! Migration module tests — exercises the parts that don't need a live
//! SoliDB (filename parsing, file generation, name sanitization, model
//! preamble collection).

use std::fs;
use std::path::PathBuf;

use solilang::migration::{collect_model_preamble_files, generate_migration, Migration};

#[test]
fn from_path_parses_well_formed_filename() {
    let p = PathBuf::from("db/migrations/20260101120000_create_users.sl");
    let m = Migration::from_path(&p).expect("should parse");
    assert_eq!(m.version, "20260101120000");
    assert_eq!(m.name, "create_users");
    assert_eq!(m.full_name(), "20260101120000_create_users");
}

#[test]
fn from_path_rejects_no_underscore() {
    let p = PathBuf::from("db/migrations/20260101120000.sl");
    assert!(Migration::from_path(&p).is_none());
}

#[test]
fn from_path_rejects_non_numeric_version() {
    let p = PathBuf::from("db/migrations/oops_create_users.sl");
    assert!(Migration::from_path(&p).is_none());
}

#[test]
fn from_path_handles_multi_underscore_name() {
    let p = PathBuf::from("db/migrations/20260101120000_add_email_index.sl");
    let m = Migration::from_path(&p).expect("parse");
    assert_eq!(m.version, "20260101120000");
    // splitn(2, '_') keeps everything after first underscore intact
    assert_eq!(m.name, "add_email_index");
}

#[test]
fn generate_migration_writes_template_and_returns_path() {
    let tmp = tempfile::tempdir().unwrap();
    let path = generate_migration(tmp.path(), "create_users").expect("generate");

    assert!(path.exists(), "migration file not created");
    assert!(path
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .ends_with("_create_users.sl"));

    let contents = std::fs::read_to_string(&path).unwrap();
    assert!(contents.contains("fn up(db: Any)"));
    assert!(contents.contains("fn down(db: Any)"));
    assert!(contents.contains("# Migration: create_users"));
    assert!(
        contents.contains("db.create_table"),
        "template should show the SQL column DSL"
    );
}

#[test]
fn generate_migration_sanitizes_name() {
    let tmp = tempfile::tempdir().unwrap();
    // Spaces and dashes get replaced with underscores
    let path =
        generate_migration(tmp.path(), "add my-cool index!").expect("generate with weird name");
    let stem = path.file_stem().unwrap().to_str().unwrap();
    assert!(
        stem.contains("add_my_cool_index_"),
        "name not sanitized: {}",
        stem
    );
}

#[test]
fn generate_migration_creates_db_migrations_dir_if_missing() {
    let tmp = tempfile::tempdir().unwrap();
    // Don't pre-create db/migrations — generate_migration should mkdir -p.
    assert!(!tmp.path().join("db/migrations").exists());
    generate_migration(tmp.path(), "init").expect("generate");
    assert!(tmp.path().join("db/migrations").is_dir());
}

#[test]
fn migrations_with_consecutive_timestamps_sort_lexicographically() {
    let m1 = Migration::from_path(&PathBuf::from("db/migrations/20260101120000_a.sl")).unwrap();
    let m2 = Migration::from_path(&PathBuf::from("db/migrations/20260101120100_b.sl")).unwrap();
    let m3 = Migration::from_path(&PathBuf::from("db/migrations/20260102000000_c.sl")).unwrap();

    let mut versions = vec![&m3.version, &m1.version, &m2.version];
    versions.sort();
    assert_eq!(
        versions,
        vec![&m1.version, &m2.version, &m3.version],
        "string-sortable timestamps should produce chronological order"
    );
}

#[test]
fn collect_model_preamble_files_is_empty_without_app_dirs() {
    let tmp = tempfile::tempdir().unwrap();
    let files = collect_model_preamble_files(tmp.path());
    assert!(files.is_empty());
}

#[test]
fn collect_model_preamble_files_loads_models_and_services_recursively() {
    let tmp = tempfile::tempdir().unwrap();
    let models = tmp.path().join("app/models");
    let nested = models.join("billing");
    let services = tmp.path().join("app/services");
    fs::create_dir_all(&nested).unwrap();
    fs::create_dir_all(&services).unwrap();

    // Top-level model first alphabetically, then nested, then service.
    fs::write(models.join("user.sl"), "class User < Model\nend\n").unwrap();
    fs::write(models.join("account.sl"), "class Account < Model\nend\n").unwrap();
    fs::write(nested.join("invoice.sl"), "class Invoice < Model\nend\n").unwrap();
    fs::write(services.join("mailer.sl"), "class Mailer\nend\n").unwrap();
    // Non-.sl files are ignored.
    fs::write(models.join("README.md"), "ignore me").unwrap();

    let files = collect_model_preamble_files(tmp.path());
    let names: Vec<String> = files
        .iter()
        .map(|(p, _)| p.file_name().unwrap().to_string_lossy().into_owned())
        .collect();

    // Models (top-level alphabetical, then subdirs) then services.
    assert_eq!(
        names,
        vec![
            "account.sl".to_string(),
            "user.sl".to_string(),
            "invoice.sl".to_string(),
            "mailer.sl".to_string(),
        ]
    );
    assert!(files.iter().any(|(_, src)| src.contains("class Invoice")));
}

/// The folders `soli serve` loads with the models, in its order. The specs of
/// a feature, its controllers and its jobs are not classes a migration uses.
#[test]
fn the_preamble_holds_what_the_server_loads_with_the_models() -> std::io::Result<()> {
    let tmp = tempfile::tempdir()?;
    for file in [
        "app/models/order.sl",
        "app/services/tax.sl",
        "app/policies/order_policy.sl",
        "app/mailers/order_mailer.sl",
        "app/features/billing/pay/pay.sl",
        "app/features/billing/pay/pay_spec.sl",
        "app/features/billing/pay/pay_controller.sl",
        "app/features/billing/pay/remind_job.sl",
        "app/controllers/orders_controller.sl",
        "config/adapters.sl",
    ] {
        let path = tmp.path().join(file);
        fs::create_dir_all(path.parent().unwrap_or(tmp.path()))?;
        fs::write(path, "class Anything\nend\n")?;
    }
    let root = tmp.path().canonicalize()?;
    let loaded: Vec<String> = collect_model_preamble_files(tmp.path())
        .iter()
        .filter_map(|(path, _)| path.strip_prefix(&root).ok())
        .map(|path| path.to_string_lossy().replace('\\', "/"))
        .collect();
    assert_eq!(
        loaded,
        [
            "app/models/order.sl",
            "app/services/tax.sl",
            "app/policies/order_policy.sl",
            "app/mailers/order_mailer.sl",
            "app/features/billing/pay/pay.sl",
            "config/adapters.sl",
        ]
    );
    Ok(())
}

#[test]
fn migration_preamble_exposes_model_classes_without_import() {
    // End-to-end of the auto-load path used by execute_migration: models
    // land in the interpreter before the migration source runs.
    let tmp = tempfile::tempdir().unwrap();
    let models = tmp.path().join("app/models");
    fs::create_dir_all(&models).unwrap();
    fs::write(
        models.join("user.sl"),
        r#"
class User < Model
end
"#,
    )
    .unwrap();

    let preamble = collect_model_preamble_files(tmp.path());
    assert_eq!(preamble.len(), 1);

    // Migration body that only checks the class is bound — no live DB.
    let source = r#"
fn up(db) {
  # Would raise "undefined variable: User" if models were not preloaded.
  assert(User != null)
}
up(null)
"#;

    let (_assertions, result) =
        solilang::run_with_path_and_coverage(source, None, false, None, None, &preamble);
    assert!(
        result.is_ok(),
        "model class should be available in migration scope: {:?}",
        result.err()
    );
}

#[test]
#[cfg(feature = "sqlite")]
fn migration_verify_reports_all_discrepancies_without_running_files(
) -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let files = root.join("db/migrations");
    fs::create_dir_all(&files)?;
    let source = "def up(db)\nend\ndef down(db)\nend\n";
    for file in ["1_first.sl", "2_second.sl", "3_third.sl"] {
        fs::write(files.join(file), source)?;
    }
    let run = |args: &[&str]| {
        std::process::Command::new(env!("CARGO_BIN_EXE_soli"))
            .current_dir(root)
            .env("SOLI_NO_PIN", "1")
            .env("SOLI_DB_ADAPTER", "sqlite")
            .env(
                "DATABASE_URL",
                format!("sqlite://{}", root.join("app.sqlite").display()),
            )
            .arg("db:migrate")
            .args(args)
            .output()
    };
    let output = run(&["up"])?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let verify = || run(&["verify", "--json"]);
    let clean = verify()?;
    assert_eq!(clean.status.code(), Some(0));
    let json: serde_json::Value = serde_json::from_slice(&clean.stdout)?;
    assert_eq!(json["entries"][0]["integrity"], "verified");
    fs::write(files.join("1_first.sl"), "# private marker\n")?;
    fs::rename(files.join("2_second.sl"), files.join("2_changed.sl"))?;
    fs::remove_file(files.join("3_third.sl"))?;
    fs::write(files.join("4_pending.sl"), "throw \"private marker\"")?;
    let result = verify()?;
    assert_eq!(result.status.code(), Some(1));
    let report: serde_json::Value = serde_json::from_slice(&result.stdout)?;
    assert_eq!(report["failures"], 3);
    for (i, state) in ["modified", "renamed", "missing", "pending"]
        .iter()
        .enumerate()
    {
        assert_eq!(report["entries"][i]["integrity"], *state);
    }
    assert!(!report.to_string().contains("private marker"));
    assert_eq!(result.stdout, verify()?.stdout);
    Ok(())
}

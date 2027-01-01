pub mod args;
mod assist;
mod commands;
mod macho;
mod openapi;
mod perf;
mod quality;
mod standalone;
mod toolchain;

use args::{parse_args, Command};

pub fn run() {
    // A standalone app executable (soli runtime + embedded bundle) boots the
    // app here and never reaches the soli CLI. Regular soli binaries have no
    // embedded payload and fall straight through.
    standalone::boot_if_standalone();

    // A project can pin the exact soli it runs on (`soli_version = "=2.0.3"`).
    // When the pin names another version, this replaces the process with it and
    // never returns. Strictly after `boot_if_standalone`: a standalone artifact
    // *is* the app and must never be redirected by a manifest in its directory.
    toolchain::reexec_if_pinned();
    assist::dispatch();
    openapi::dispatch();
    quality::dispatch();

    let options = parse_args();

    // `--profile`: sample the script, `-e` code or test run (`crate::debug`).
    if let Some(profile) = &options.profile {
        let name = match &options.command {
            Command::Run { file } => file.clone(),
            Command::Eval { .. } => "-e".to_string(),
            Command::Test { .. } => "soli test".to_string(),
            _ => {
                eprintln!("--profile applies to a script, -e or soli test");
                std::process::exit(64);
            }
        };
        let entry_file = match &options.command {
            Command::Run { file } => Some(file.as_str()),
            _ => None,
        };
        if profile.retained {
            if matches!(options.command, Command::Test { .. }) {
                eprintln!("--profile=retained requires a script or -e");
                std::process::exit(64);
            }
            solilang::debug::retained::start();
        } else {
            if profile.max_cycles.is_some() {
                eprintln!("--profile-max-cycles requires --profile=retained");
                std::process::exit(64);
            }
            commands::start_profile(profile, &name, entry_file);
        }
    }

    // These run or package an application, as `serve`, `test`, a script and
    // `jobs work` do, which check for themselves.
    let app_folder = match &options.command {
        Command::DbMigrate { folder, .. }
        | Command::DbSeed { folder, .. }
        | Command::Runner { folder, .. }
        | Command::Build { folder, .. }
        | Command::DesktopBuild { folder, .. }
        | Command::EdgeBuild { folder, .. }
        | Command::EdgeDev { folder, .. } => Some(folder.as_str()),
        Command::Engine {
            action: args::EngineAction::DbMigrate { .. } | args::EngineAction::DbRollback { .. },
        } => Some("."),
        _ => None,
    };
    if let Some(folder) = app_folder {
        if let Err(message) =
            solilang::module::enforce_min_soli_version(std::path::Path::new(folder))
        {
            eprintln!("{message}");
            std::process::exit(1);
        }
    }

    match &options.command {
        Command::Repl => commands::run_repl(),
        Command::Run { file } => commands::run_file(file, &options),
        Command::Eval { code } => commands::run_eval(code, &options),
        Command::New {
            name,
            template,
            eui,
            edge,
        } => commands::run_new(name, template.as_deref(), *eui, *edge),
        Command::Generate {
            scaffold_name,
            fields,
            folder,
        } => commands::run_generate(scaffold_name, fields, folder),
        Command::GenerateAuth {
            folder,
            passkeys,
            two_factor,
            magic_link,
            api_tokens,
            impersonation,
        } => commands::run_generate_auth(
            folder,
            *passkeys,
            *two_factor,
            [*magic_link, *api_tokens, *impersonation],
        ),
        Command::GenerateOidcProvider { folder } => commands::run_generate_oidc_provider(folder),
        Command::GenerateSaml { folder } => commands::run_generate_saml(folder),
        Command::GenerateScim { folder } => commands::run_generate_scim(folder),
        Command::GeneratePrivacy { folder } => commands::run_generate_privacy(folder),
        Command::GenerateAudit { folder, chained } => {
            commands::run_generate_audit(folder, *chained)
        }
        Command::GenerateOauth { provider, folder } => {
            commands::run_generate_oauth(provider, folder)
        }
        Command::GenerateFeature { name, folder } => commands::run_generate_feature(name, folder),
        Command::GenerateMailer {
            name,
            actions,
            folder,
        } => commands::run_generate_mailer(name, actions, folder),
        Command::GenerateComponent {
            name,
            folder,
            with_class,
        } => commands::run_generate_component(name, folder, *with_class),
        Command::GenerateDevices { folder } => commands::run_generate_devices(folder),
        Command::GenerateClient {
            platform,
            flags,
            folder,
        } => commands::run_generate_client(platform, flags, folder),
        Command::GenerateAppLinks {
            android_package,
            android_sha256,
            apple_app_id,
            paths,
            folder,
        } => commands::run_generate_app_links(
            android_package,
            android_sha256,
            apple_app_id,
            paths,
            folder,
        ),
        Command::GenerateOffline { folder } => commands::run_generate_offline(folder),
        Command::DbMigrate {
            action,
            folder,
            connection,
            tenant,
        } => commands::run_db_migrate(action, folder, connection.as_deref(), tenant.as_deref()),
        Command::DbSeed { action, folder } => commands::run_db_seed(action, folder),
        Command::Runner { folder, script } => commands::run_runner(script, folder),
        Command::DbImport { collections } => commands::run_db_import(collections),
        Command::DbIndexes { folder } => commands::run_db_indexes(folder),
        Command::DbSchemaDump {
            folder,
            connection,
            tenant,
        } => commands::run_db_schema(folder, connection.as_deref(), tenant.as_deref(), false),
        Command::DbSchemaLoad {
            folder,
            connection,
            tenant,
        } => commands::run_db_schema(folder, connection.as_deref(), tenant.as_deref(), true),
        Command::DbCreate {
            folder,
            connection,
            tenant,
        } => {
            commands::run_db_create_or_drop(folder, connection.as_deref(), tenant.as_deref(), false)
        }
        Command::DbDrop {
            folder,
            connection,
            tenant,
        } => {
            commands::run_db_create_or_drop(folder, connection.as_deref(), tenant.as_deref(), true)
        }
        Command::I18nExport {
            locale,
            folder,
            force,
        } => commands::i18n::run_i18n_export(locale, folder, *force),
        Command::I18nMissing {
            locale,
            folder,
            from,
        } => commands::i18n::run_i18n_missing(locale, folder, from.as_deref()),
        Command::ZeusBuild { folder } => commands::run_zeus_build(folder),
        Command::ZeusInstall => commands::run_zeus_install(),
        Command::ZeusSuggest {
            path,
            profile,
            all,
            json,
        } => commands::zeus::suggest(path, profile.as_deref(), *all, *json),
        Command::Routes { folder, grep, json } => {
            commands::run_routes(folder, grep.as_deref(), *json)
        }
        Command::Graph {
            folder,
            no_embed,
            database,
            dry_run,
            fresh,
            ext,
            exclude,
            config,
        } => commands::run_graph(
            folder,
            *no_embed,
            database.as_deref(),
            *dry_run,
            *fresh,
            ext.as_deref(),
            exclude.as_deref(),
            config.as_deref(),
        ),
        Command::GraphQuery {
            question,
            folder,
            database,
            limit,
            hops,
            path,
            kind,
            json,
        } => commands::run_graph_query(
            question,
            folder,
            database.as_deref(),
            *limit,
            *hops,
            path.as_deref(),
            kind.as_deref(),
            *json,
        ),
        Command::GraphNote {
            text,
            anchors,
            question,
            folder,
            database,
            json,
        } => commands::run_graph_note(
            text,
            anchors,
            question.as_deref(),
            folder,
            database.as_deref(),
            *json,
        ),
        Command::GraphNotes {
            folder,
            database,
            json,
        } => commands::run_graph_notes(folder, database.as_deref(), *json),
        Command::GraphForget {
            key,
            folder,
            database,
        } => commands::run_graph_forget(key, folder, database.as_deref()),
        Command::Perf(options) => perf::run(options),
        Command::Agent { port, dev_token } => {
            let dir = std::env::current_dir().unwrap_or_else(|_| ".".into());
            std::process::exit(solilang::dev_agent::run(solilang::dev_agent::Options {
                dir,
                port: *port,
                dev_token: dev_token.clone(),
            }));
        }
        Command::Serve(serve) => commands::run_serve(serve),
        Command::Jobs(cmd) => commands::run_jobs(cmd),
        Command::Lint {
            paths,
            json,
            frames,
        } => commands::run_lint(paths, output_format(*json), *frames),
        Command::Check {
            paths,
            json,
            level,
            views,
        } => commands::run_check(paths, output_format(*json), *level, *views),
        Command::Explain { query } => commands::run_explain(query.as_deref()),
        Command::Fmt {
            paths,
            check,
            stdin,
            migrate_raw_strings,
        } => commands::run_fmt(paths, *check, *stdin, *migrate_raw_strings),
        Command::Cloud {
            action,
            folder,
            app,
            server,
            domains,
            dry_run,
        } => commands::run_cloud(
            action,
            folder,
            app.as_deref(),
            server.as_deref(),
            domains,
            *dry_run,
        ),
        Command::Deploy { folder } => commands::run_deploy(folder.as_deref()),
        Command::Env {
            action,
            folder,
            server,
            proxy_url,
        } => commands::run_env(action, folder, server.as_deref(), proxy_url.as_deref()),
        Command::Init { ci } => commands::run_init(*ci),
        Command::Add {
            name,
            git,
            path,
            tag,
            branch,
            rev,
            version,
        } => commands::run_add(name, git, path, tag, branch, rev, version),
        Command::Remove { name } => commands::run_remove(name),
        Command::Install { frozen } => commands::run_install(*frozen),
        Command::Update { name } => commands::run_update(name.as_deref()),
        Command::UpdateDocs { folder } => commands::run_update_docs(folder),
        Command::UpdateKeygen => {
            if let Err(e) = run_update_keygen() {
                eprintln!("Error: {}", e);
                std::process::exit(1);
            }
        }
        Command::SignUpdate { manifest, key_path } => {
            if let Err(e) = run_sign_update(manifest, key_path) {
                eprintln!("Error: {}", e);
                std::process::exit(1);
            }
        }
        Command::SelfUpdate { version } => commands::run_self_update(version.clone())
            .map_err(|e| e.to_string())
            .expect("Update failed"),
        Command::Which => toolchain::print_which(),
        Command::Login { registry, token } => {
            commands::run_login(registry.as_deref(), token.as_deref())
        }
        Command::Publish { registry } => commands::run_publish(registry.as_deref()),
        Command::Test {
            paths,
            selection,
            jobs,
            coverage_formats,
            coverage_min,
            no_coverage,
            show_uncovered,
            fail_on_n1,
            performance,
            browser,
            headed,
            filter,
            fail_fast,
            require_assertions,
            strict,
            max_pending,
            engine,
            known_failures,
            watch,
            reporters,
            report_dir,
            only,
        } => {
            solilang::interpreter::builtins::test_progress::set_only(only.clone());
            solilang::interpreter::builtins::test_report::request(
                reporters.clone(),
                report_dir.as_ref().map(std::path::PathBuf::from),
            );
            commands::run_test(
                paths,
                selection.clone(),
                *jobs,
                coverage_formats,
                *coverage_min,
                *no_coverage,
                *show_uncovered,
                *fail_on_n1,
                *performance,
                *browser,
                *headed,
                filter.as_deref(),
                *fail_fast,
                *require_assertions,
                *strict,
                *max_pending,
                *engine,
                known_failures.as_deref(),
                *watch,
            )
        }
        Command::Engine { action } => commands::run_engine(action),
        Command::Lsp => commands::run_lsp(),
        Command::Dap => commands::run_dap(),
        Command::BuildScript {
            script,
            output,
            target,
            engine,
            type_check,
            thin,
        } => commands::run_build_script(
            script,
            output.as_deref(),
            target.as_deref(),
            engine,
            *type_check,
            *thin,
        ),
        Command::Build {
            folder,
            output,
            standalone,
            encrypt,
            protect,
            target,
            update_url,
            update_key,
        } => commands::run_build(
            folder,
            output.as_deref(),
            *standalone,
            *encrypt,
            *protect,
            target.as_deref(),
            update_url.as_deref(),
            update_key.as_deref(),
        ),
        Command::DesktopBuild {
            folder,
            app_id,
            app_name,
            output,
            db_binary,
            db_version,
            seed,
            protect,
            target,
            update_url,
            update_key,
            eui,
            no_db,
            db_url,
            window,
            dmg,
            frameless,
        } => commands::desktop::run(commands::desktop::DesktopBuildArgs {
            folder,
            app_id,
            app_name: app_name.as_deref(),
            output: output.as_deref(),
            db_binary: db_binary.as_deref(),
            db_version: db_version.as_deref(),
            seed: seed.as_deref(),
            protect: *protect,
            target: target.as_deref(),
            update_url: update_url.as_deref(),
            update_key: update_key.as_deref(),
            eui: eui.as_deref(),
            no_db: *no_db,
            db_url: db_url.as_deref(),
            window: *window,
            dmg: *dmg,
            frameless: *frameless,
        }),
        Command::DesktopRegisterProtocol {
            exe,
            scheme,
            app_name,
        } => commands::desktop::run_register_protocol(exe, scheme, app_name),
        Command::EuiOpen { url, allow } => commands::eui::open(url, allow),
        Command::EdgeBuild {
            folder,
            out,
            runtime,
            sql,
            pdf,
        } => commands::edge::build(
            folder,
            out.as_deref(),
            runtime.as_deref(),
            sql.as_deref(),
            *pdf,
        ),
        Command::EdgeDev {
            folder,
            port,
            runtime,
            sql,
            pdf,
        } => commands::edge::dev(folder, *port, runtime.as_deref(), sql.as_deref(), *pdf),
        Command::MobileBuild {
            platform,
            folder,
            fcm,
            build_number,
            out,
            keystore,
            export,
            team_id,
            publish,
            notes,
            url,
        } => commands::mobile::build(commands::mobile::BuildArgs {
            platform,
            folder,
            fcm: *fcm,
            build_number: build_number.as_deref(),
            out: out.as_deref(),
            keystore: keystore.as_deref(),
            export,
            team_id: team_id.as_deref(),
            publish: *publish,
            notes: notes.as_deref(),
            url: url.as_deref(),
        }),
        Command::MobilePublish {
            file,
            latest,
            folder,
            notes,
            url,
        } => commands::mobile::publish(
            file.as_deref(),
            latest.as_deref(),
            folder,
            notes.as_deref(),
            url.as_deref(),
        ),
    }
    // A command that returned normally; the ones that exit write it first.
    commands::finish_profile();
    if let Some(profile) = options.profile.as_ref().filter(|p| p.retained) {
        commands::finish_retained(profile);
    }
}

/// `soli update-keygen` — a P-256 keypair for signing update manifests.
fn run_update_keygen() -> Result<(), Box<dyn std::error::Error>> {
    let (private_pem, public_b64) = solilang::update::generate_keypair()?;
    println!("{}", private_pem.trim());
    println!();
    println!("# Public key — pass to `soli build --update-key`:");
    println!("{}", public_b64);
    Ok(())
}

/// `soli sign-update <latest.json> --key <private.pem>`.
fn run_sign_update(manifest: &str, key_path: &str) -> Result<(), Box<dyn std::error::Error>> {
    let key_pem = std::fs::read_to_string(key_path)
        .map_err(|e| format!("cannot read key {}: {}", key_path, e))?;
    solilang::update::sign_manifest_file(std::path::Path::new(manifest), &key_pem)?;
    println!("Signed {}", manifest);
    Ok(())
}

fn output_format(json: bool) -> commands::OutputFormat {
    if json {
        commands::OutputFormat::Json
    } else {
        commands::OutputFormat::Text
    }
}

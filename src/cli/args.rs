use std::env;
use std::process;

pub const VERSION: &str = env!("CARGO_PKG_VERSION", "0.2.0");

/// How `soli serve` was told to treat the folder. Without either flag the
/// server detects it: an MVC app if there is `app/controllers/` or
/// `config/routes.sl`, otherwise a plain directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServeModeArg {
    /// `--app` — MVC app, and fail if the folder isn't one.
    App,
    /// `--static` — plain directory: files, Markdown, templates.
    Files,
}

/// Everything `soli serve` was asked for.
///
/// A struct rather than eight positional parameters threaded from the parser
/// through the dispatch into `run_serve`: the flag list keeps growing, and at
/// eight `bool`/`usize` arguments in a row a swapped pair type-checks.
#[derive(Debug, Clone)]
pub struct ServeOptions {
    pub folder: String,
    pub port: u16,
    pub dev_mode: bool,
    /// `--workers N`, else `SOLI_WORKERS`. `None`: the server picks — one
    /// worker for a plain folder, the app default otherwise.
    pub workers: Option<usize>,
    pub daemonize: bool,
    /// `--static` / `--app`. `None` lets the server detect which one the
    /// folder is; an explicit choice overrides detection.
    pub mode: Option<ServeModeArg>,
    /// `--strict-port` — bind the requested port or exit, rather than scanning
    /// upward. Use under a supervisor that health-checks the port it assigned.
    pub strict_port: bool,
    /// `--assets DIR` (repeatable) — extra read-only static roots for file
    /// mode, consulted in order when the served folder has no match. Lets a
    /// docs folder reach images that live beside it rather than in it.
    pub assets: Vec<String>,
    /// `--inspect[=ADDR]`: the step debugger's port (`--dev` only).
    pub inspect: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TestSelection {
    Default,
    Affected {
        base: Option<String>,
        explain: bool,
    },
    Preview {
        base: Option<String>,
        json: bool,
        explain: bool,
    },
}

/// What `soli test` runs hooks and test bodies on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TestEngine {
    /// The bytecode VM, as `soli serve` runs an application in production
    /// (the only engine since the tree-walker was removed).
    #[default]
    Vm,
}

impl TestEngine {
    pub fn name(self) -> &'static str {
        match self {
            Self::Vm => "vm",
        }
    }
}

/// What `soli cloud` should do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CloudAction {
    Deploy,
    /// `--to` names a release; without it, the one before the live release.
    Rollback {
        to: Option<String>,
    },
    Releases,
}

#[derive(Clone, Copy)]
pub enum CiProvider {
    GitHub,
    GitLab,
}

pub enum Command {
    Perf(super::perf::Options),
    Run {
        file: String,
    },
    Eval {
        code: String,
    },
    Repl,
    New {
        name: String,
        template: Option<String>,
        /// `--eui`: also write the widget catalogue and a first EUI
        /// component. Never set together with `template`.
        eui: bool,
        /// `--edge`: set up to deploy to Cloudflare Workers.
        edge: bool,
    },
    Generate {
        scaffold_name: String,
        fields: Vec<String>,
        folder: String,
    },
    /// `soli generate auth [folder] [--passkeys] [--two-factor]` — scaffold
    /// session-based authentication (User model + login/signup/logout) and a
    /// Pundit-style Policy layer; `--passkeys` adds passkey (WebAuthn)
    /// sign-in, `--two-factor` an authenticator app (TOTP) as second factor.
    GenerateAuth {
        folder: String,
        passkeys: bool,
        two_factor: bool,
        /// `--magic-link`: sign in with a link sent by email.
        magic_link: bool,
        /// `--api-tokens`: personal access tokens (`Authorization: Bearer`).
        api_tokens: bool,
        /// `--impersonation`: an administrator acts as a user.
        impersonation: bool,
    },
    /// `soli generate audit [folder] [--chain]` — scaffold an audit log (the
    /// `Audited` concern and the `Audit` model); `--chain` links the entries
    /// by hash.
    GenerateAudit {
        folder: String,
        chained: bool,
    },
    /// `soli generate privacy [folder]` — scaffold export and erasure of a
    /// user's personal data (needs `generate auth`).
    GeneratePrivacy {
        folder: String,
    },
    /// `soli generate scim [folder]` — scaffold a SCIM 2.0 server for a
    /// directory to provision users (needs `generate auth`).
    GenerateScim {
        folder: String,
    },
    /// `soli generate saml [folder]` — scaffold SAML 2.0 single sign-on with
    /// an identity provider (needs `generate auth`).
    GenerateSaml {
        folder: String,
    },
    /// `soli generate oidc_provider [folder]` — scaffold an OpenID Connect
    /// provider (Authorization Code + PKCE).
    GenerateOidcProvider {
        folder: String,
    },
    /// `soli generate oauth <apple|github|google|gitlab|discord|linkedin|microsoft> [folder]` — OAuth *client*
    /// (sign in with a provider). Requires `soli generate auth` first.
    GenerateOauth {
        provider: String,
        folder: String,
    },
    /// `soli generate mailer <Name> <action...> [folder]` — scaffold a mailer
    /// class (app/mailers/<name>_mailer.sl) and one HTML view per action.
    GenerateMailer {
        name: String,
        actions: Vec<String>,
        folder: String,
    },
    /// `soli generate feature <context/use_case> [folder]` — a feature slice:
    /// app/features/<context>/<use_case>/ with the use case, its controller
    /// and its spec, and the route in config/routes.sl.
    GenerateFeature {
        name: String,
        folder: String,
    },
    /// `soli generate component <name> [--class] [folder]` — scaffold a view component
    /// (app/views/components/<name>.html.slv).
    GenerateComponent {
        /// `--class`: also write `app/components/<name>_component.sl`.
        with_class: bool,
        name: String,
        folder: String,
    },
    /// `soli generate devices [folder]` — Device model + register endpoint for push.
    GenerateDevices {
        folder: String,
    },
    /// `soli generate client <platform> [options] [folder]` — native shell project.
    GenerateClient {
        platform: String,
        /// Flags given; the rest come from `config/mobile.toml`, then defaults.
        flags: solilang::scaffold::ClientFlags,
        folder: String,
    },
    /// `soli generate app_links [options] [folder]` — well-known deep-link proof files.
    GenerateAppLinks {
        android_package: String,
        android_sha256: String,
        apple_app_id: String,
        paths: Vec<String>,
        folder: String,
    },
    /// `soli generate offline [folder]` — outbox sync push/pull + client helper.
    GenerateOffline {
        folder: String,
    },
    Serve(ServeOptions),
    Test {
        paths: Vec<String>,
        selection: TestSelection,
        /// `None` = user didn't pass `--jobs`; the runner picks a default
        /// once it knows whether the app needs a test server (apps with
        /// `app/controllers/` pay a per-worker subprocess-spawn cost that
        /// makes high parallelism a regression — see test_runner.rs).
        jobs: Option<usize>,
        /// Additional output format(s) beyond the console summary. Accepted
        /// via `--coverage=html`, `--coverage=json`, `--coverage=xml`.
        /// Empty = console only.
        coverage_formats: Vec<String>,
        coverage_min: Option<f64>,
        no_coverage: bool,
        /// List every uncovered executable line under the coverage summary.
        /// Opt-in via `--show-uncovered` — by default the report only shows
        /// the per-file percentages so the summary stays scannable.
        show_uncovered: bool,
        /// Fail any request spec whose response triggered an N+1 query
        /// pattern, without a per-test `assert_no_n_plus_one`. Opt-in via
        /// `--fail-on-n1`; a project-wide guard over the same detection the
        /// dev-bar N+1 badge uses.
        fail_on_n1: bool,
        performance: solilang::performance::Options,
        /// Run browser specs, which drive a real headless Chrome. Opt-in via
        /// `--browser` because they need a browser installed and cost seconds
        /// rather than milliseconds — the default suite stays fast and has no
        /// dependency beyond the binary itself.
        browser: bool,
        /// Show the browser window instead of running headless. Debugging aid;
        /// implies `--browser`.
        headed: bool,
        /// `--filter <text>` / `-n <text>`: run only tests whose full
        /// description (describe names + test name) contains the text.
        filter: Option<String>,
        /// `--fail-fast`: stop after the first failing test.
        fail_fast: bool,
        /// `--require-assertions`: a test that asserts nothing fails.
        require_assertions: bool,
        /// `--strict` / `--no-strict`: `None` follows `[test] strict` in the
        /// project's `soli.toml`, then `SOLI_TEST_STRICT`.
        strict: Option<bool>,
        /// `--max-pending N`: fail when more than N tests did not run.
        max_pending: Option<usize>,
        /// `--engine tree|vm`: what test bodies and hooks run on.
        engine: TestEngine,
        /// `--known-failures FILE`: the tests allowed to fail.
        known_failures: Option<String>,
        /// `--watch`: rerun the suite whenever a `.sl`/`.slv` file changes.
        watch: bool,
        /// `--reporter=html,markdown,junit,json`: the reports the run writes,
        /// with every test's suites, steps and `ref:`s.
        reporters: Vec<String>,
        /// `--report-dir=DIR`: where they go (default `tmp/test-report`).
        report_dir: Option<String>,
        /// `--only "Feature › Scenario"` (repeatable): run exactly that test,
        /// or every test of that suite, by its full path. `--filter` matches a
        /// part of a name: "Paying" also runs "Paying twice".
        only: Vec<String>,
    },
    DbMigrate {
        action: DbMigrateAction,
        folder: String,
        /// Named connection from `config/database.toml` (SQL secondaries).
        connection: Option<String>,
        /// `--tenant KEY`: migrate that tenant's database (connections with
        /// `{tenant}` in their url).
        tenant: Option<String>,
    },
    DbSeed {
        action: DbSeedAction,
        folder: String,
    },
    /// `soli runner <file.sl | -e code> [folder]`: run code with the app
    /// loaded (`.env`, the database config, the models and the classes beside
    /// them).
    Runner {
        folder: String,
        script: RunnerScript,
    },
    /// `soli db:import [collection…]` — copy SoliDB collections into the
    /// configured SQL document backend (`SOLI_DB_ADAPTER=postgres|mysql|sqlite` +
    /// `DATABASE_URL`). Reads from SOLIDB_*; writes JSON document tables.
    DbImport {
        collections: Vec<String>,
    },
    /// `soli db:create [folder]` / `soli db:drop [folder]` — create or drop the
    /// database the active connection points at. SoliDB creates its database on
    /// first use, but a SQL server does not: without this, a fresh Postgres or
    /// MySQL target fails at boot with a driver error.
    DbCreate {
        folder: String,
        connection: Option<String>,
        /// `--tenant KEY`: that tenant's database.
        tenant: Option<String>,
    },
    DbDrop {
        folder: String,
        connection: Option<String>,
        /// `--tenant KEY`: that tenant's database.
        tenant: Option<String>,
    },
    /// `soli db:schema:dump [folder]` / `soli db:schema:load [folder]`
    DbSchemaDump {
        folder: String,
        connection: Option<String>,
        /// `--tenant KEY`: that tenant's database.
        tenant: Option<String>,
    },
    DbSchemaLoad {
        folder: String,
        connection: Option<String>,
        /// `--tenant KEY`: that tenant's database.
        tenant: Option<String>,
    },
    /// `soli db:indexes [folder]` — create any missing indexes declared with
    /// the class-body DSL (`index`, `vector_index`, `fulltext_index`,
    /// `geo_index`). Idempotent; the production counterpart of the dev-boot
    /// auto-sync.
    DbIndexes {
        folder: String,
    },
    /// `soli i18n:export <locale> [folder] [--force]` — write Soli's built-in
    /// validation messages for a locale to `config/locales/soli.<locale>.yml`.
    I18nExport {
        locale: String,
        folder: String,
        force: bool,
    },
    /// `soli i18n:missing <locale> [folder] [--from <locale>]` — the keys a
    /// locale lacks against the reference one (exit 1 when any).
    I18nMissing {
        locale: String,
        folder: String,
        from: Option<String>,
    },
    /// `soli routes [folder]` — print the app's expanded route table
    /// (everything `config/routes.sl` + engines register) without starting
    /// the server.
    Routes {
        folder: String,
        /// Case-insensitive substring filter over method/path/handler/helper.
        grep: Option<String>,
        /// Emit a machine-readable JSON array instead of the table.
        json: bool,
    },
    /// `soli zeus suggest [path]`: the functions worth writing in Zeus.
    ZeusSuggest {
        path: String,
        profile: Option<String>,
        all: bool,
        json: bool,
    },
    /// `soli zeus install`: the Zeus compiler, without waiting for a block.
    ZeusInstall,
    /// `soli zeus build [folder]` — compile the app's `@zeus{ … }` blocks into
    /// `native/zeus`, which is where a server in production looks for them.
    ZeusBuild {
        folder: String,
    },
    /// `soli graph build [folder]` — extract a code graph (files, classes,
    /// methods, routes, views and their relationships) and store it in SolidB
    /// so agents can retrieve code by semantic search and graph traversal.
    Graph {
        folder: String,
        /// Skip embeddings + the vector index (structural graph only).
        no_embed: bool,
        /// Target database (default: SOLIDB_DATABASE).
        database: Option<String>,
        /// Print the graph as JSON instead of writing to SolidB.
        dry_run: bool,
        /// Force a full clean rebuild (drop + recreate) instead of the default
        /// incremental, hash-based, non-destructive sync.
        fresh: bool,
        /// Comma-separated file extensions to index (e.g. `rb,erb,slim`). When
        /// set (or a `.soligraph.toml` is present), the generic multi-language
        /// extractor is used instead of the Soli-app extractor.
        ext: Option<String>,
        /// Comma-separated path substrings to exclude.
        exclude: Option<String>,
        /// Path to the config file (default: `.soligraph.toml` in the folder).
        config: Option<String>,
    },
    /// `soli graph query "<question>" [folder]` — retrieve the code most
    /// relevant to a task (semantic seed + graph expansion), for agents.
    GraphQuery {
        question: String,
        folder: String,
        database: Option<String>,
        /// Number of seed results (default 6).
        limit: usize,
        /// Neighbour-expansion depth (default 1).
        hops: usize,
        /// Keep only results whose file starts with this path prefix
        /// (e.g. `api/` or `app/`). `None` = no path constraint.
        path: Option<String>,
        /// Comma-separated node kinds to keep (e.g. `method,controller`).
        kind: Option<String>,
        /// Emit JSON instead of the human-readable summary.
        json: bool,
    },
    /// `soli graph note "<finding>" --on NAME[,NAME…]` — keep what an agent
    /// learnt about the code, anchored to graph nodes.
    GraphNote {
        text: String,
        anchors: Vec<String>,
        question: Option<String>,
        folder: String,
        database: Option<String>,
        json: bool,
    },
    /// `soli graph notes` — list the notes, stale ones marked.
    GraphNotes {
        folder: String,
        database: Option<String>,
        json: bool,
    },
    /// `soli graph forget <key>` — delete a note.
    GraphForget {
        key: String,
        folder: String,
        database: Option<String>,
    },
    /// `soli agent` — a local MCP server on stdin/stdout that lets a coding
    /// agent read the running `soli serve --dev` (requests, queries, errors),
    /// replay a request, run one spec and use the dev REPL.
    Agent {
        /// Tests only: talk to this port instead of reading `.soli/dev-server.json`.
        port: Option<u16>,
        /// Tests only, with `--port`: the dev REPL token.
        dev_token: Option<String>,
    },
    Lint {
        paths: Vec<String>,
        /// `--format json`: one JSON document instead of one line per issue.
        json: bool,
        /// `--frames`: a code frame under each issue.
        frames: bool,
    },
    /// `soli check [paths...]` — static type-check without executing.
    Check {
        paths: Vec<String>,
        /// `--format json`: one JSON document instead of framed text.
        json: bool,
        /// `--level off|loose|standard|strict`; a file's `# soli:` line wins.
        level: Option<solilang::check::Level>,
        /// Check the `.slv` views under the targets too (`--no-views` skips them).
        views: bool,
    },
    /// `soli explain [code]` — what an error code or a lint rule means.
    Explain {
        query: Option<String>,
    },
    Fmt {
        paths: Vec<String>,
        /// Don't rewrite — exit non-zero if any file isn't already formatted.
        check: bool,
        /// Read source from stdin, write formatted output to stdout.
        stdin: bool,
        /// Rewrite the removed `[[ … ]]` raw strings as `"""…"""` first.
        migrate_raw_strings: bool,
    },
    Init {
        ci: Option<CiProvider>,
    },
    Add {
        name: String,
        git: Option<String>,
        path: Option<String>,
        tag: Option<String>,
        branch: Option<String>,
        rev: Option<String>,
        version: Option<String>,
    },
    Remove {
        name: String,
    },
    Install {
        /// `--frozen`: only what soli.lock pins, and soli.lock is not written.
        frozen: bool,
    },
    /// `soli update` (the latest release) or `soli update 3.2.0` (that one).
    SelfUpdate {
        version: Option<String>,
    },
    /// Report which soli version runs in this directory, and why.
    Which,
    /// Generate a P-256 keypair for signing update manifests.
    UpdateKeygen,
    /// Sign an update manifest in place with a P-256 private key.
    SignUpdate {
        manifest: String,
        key_path: String,
    },
    Update {
        name: Option<String>,
    },
    /// `soli update docs [folder]` — rewrite agent guides + bundled language
    /// docs from the templates embedded in this `soli` binary.
    UpdateDocs {
        folder: String,
    },
    Login {
        registry: Option<String>,
        token: Option<String>,
    },
    Publish {
        registry: Option<String>,
    },
    /// `soli cloud <deploy|rollback|releases>` — immutable releases with a
    /// mutable alias. Distinct from `deploy` (which rsyncs a working tree) and
    /// from `env` (per-branch previews): a deployment here is a built artifact
    /// that is never modified, and rollback is repointing a symlink.
    Cloud {
        action: CloudAction,
        folder: String,
        /// App name as the proxy knows it. Defaults to the folder name.
        app: Option<String>,
        /// Server from `deploy.toml`. Defaults to the only one, or errors.
        server: Option<String>,
        domains: Vec<String>,
        /// Print the plan and change nothing.
        dry_run: bool,
    },
    Deploy {
        folder: Option<String>,
    },
    /// `soli env <up|down|list|url>` — per-branch preview environments.
    Env {
        action: EnvAction,
        folder: String,
        /// `--server <name>` targets a `[[servers]]` entry from deploy.toml and
        /// uses the public `domain_base`; absent means a local environment.
        server: Option<String>,
        /// Overrides the proxy admin URL that `down` calls to stop the app.
        proxy_url: Option<String>,
    },
    Engine {
        action: EngineAction,
    },
    /// Start the Soli LSP server on stdio. Used by editor plugins
    /// (Nova, VS Code, etc.) — not typically run interactively.
    Lsp,
    /// `soli dap`: a Debug Adapter Protocol server on stdio.
    Dap,
    Build {
        folder: String,
        output: Option<String>,
        standalone: bool,
        /// Encrypt the bundle (AES-256-GCM, key from SOLI_BUNDLE_KEY or the
        /// key server at SOLI_BUNDLE_AUTH_URL).
        encrypt: bool,
        /// Replace `.sl` sources with serialized binary ASTs (implies
        /// `encrypt`) so no readable source ships in the bundle.
        protect: bool,
        /// Platform to embed for `--standalone` (release artifact name:
        /// linux-amd64, linux-arm64, darwin-amd64, darwin-arm64,
        /// windows-amd64). None = host platform.
        target: Option<String>,
        /// Base URL an artifact checks for updates (`--update-url`).
        update_url: Option<String>,
        /// Base64 P-256 public key to verify update manifests (`--update-key`).
        update_key: Option<String>,
    },
    /// Package an app as a self-contained desktop application.
    /// `soli build tool.sl`: a single executable that runs the script.
    BuildScript {
        script: String,
        output: Option<String>,
        target: Option<String>,
        /// `auto` or `vm`: both run on the VM, the only engine.
        engine: String,
        type_check: bool,
        /// A few-KB file run by the installed soli (`#!/usr/bin/env soli`)
        /// instead of an executable carrying the runtime.
        thin: bool,
    },
    DesktopBuild {
        folder: String,
        app_id: String,
        app_name: Option<String>,
        output: Option<String>,
        db_binary: Option<String>,
        db_version: Option<String>,
        seed: Option<String>,
        protect: bool,
        target: Option<String>,
        update_url: Option<String>,
        update_key: Option<String>,
        /// `--eui <component>`: open this EUI component in a native window.
        eui: Option<String>,
        /// `--no-db`: embed and start no database.
        no_db: bool,
        /// `--db-url <url>`: no embedded database; the app uses this one.
        db_url: Option<String>,
        /// `--window native|browser`; native where it can be built by default.
        window: Option<solilang::desktop::window::Window>,
        /// `--dmg`: also package the macOS app as a disk image.
        dmg: bool,
        /// `--frameless`: a native window without a title bar.
        frameless: bool,
    },
    /// `soli desktop register-protocol --exe <path> --scheme <s> [--name <n>]`
    DesktopRegisterProtocol {
        exe: String,
        scheme: String,
        app_name: String,
    },
    /// `soli edge build [folder]` — the app as a Cloudflare Worker project.
    EdgeBuild {
        folder: String,
        out: Option<String>,
        runtime: Option<String>,
        sql: Option<String>,
        pdf: bool,
    },
    /// `soli edge dev [folder]` — the app on workerd, repackaged on every change.
    EdgeDev {
        folder: String,
        port: u16,
        runtime: Option<String>,
        sql: Option<String>,
        pdf: bool,
    },
    /// `soli mobile build android|ios [folder]` — an installable, versioned
    /// APK or IPA from `clients/<platform>/`.
    MobileBuild {
        platform: String,
        folder: String,
        fcm: Option<bool>,
        build_number: Option<String>,
        out: Option<String>,
        keystore: Option<String>,
        export: String,
        team_id: Option<String>,
        /// `--publish`: upload it right after.
        publish: bool,
        notes: Option<String>,
        url: Option<String>,
    },
    /// `soli mobile publish <file> | --latest android|ios` — upload to an
    /// app's `/__soli/mobile`.
    MobilePublish {
        file: Option<String>,
        latest: Option<String>,
        folder: String,
        notes: Option<String>,
        url: Option<String>,
    },
    /// `soli eui <wss://host/_eui/session/app> [--allow cap,cap]` — open an
    /// EUI application in a native window (needs the `eui-desktop` feature).
    EuiOpen {
        url: String,
        allow: Vec<String>,
    },
    /// `soli jobs` / `soli worker` — run a standalone job worker, or
    /// inspect/retry/cancel queue rows without starting HTTP.
    Jobs(JobsCommand),
}

pub enum EngineAction {
    Create { name: String },
    DbMigrate { engine_name: Option<String> },
    DbRollback { engine_name: Option<String> },
}

pub enum DbMigrateAction {
    Up,
    /// Roll back `step` migrations (default 1), or every migration newer
    /// than `to` when a version is given.
    Down {
        step: usize,
        to: Option<String>,
    },
    /// `down` then `up` for the newest migration, to re-run it.
    Redo,
    /// Roll back everything, then migrate up again.
    Reset,
    Status,
    Verify {
        json: bool,
    },
    Generate {
        name: String,
    },
}

/// Subcommands of `soli env`. `branch` defaults to the folder's current git
/// branch everywhere it is optional.
pub enum EnvAction {
    Up {
        branch: Option<String>,
        /// `--no-seed` runs migrations but skips `db:seed`.
        no_seed: bool,
    },
    Down {
        branch: Option<String>,
        /// `--keep-data` leaves the preview database in place.
        keep_data: bool,
    },
    List,
    /// Print the environment's URL without creating anything.
    Url {
        branch: Option<String>,
    },
}

/// Subcommands of `soli jobs` (alias: `soli worker` for the work action).
pub enum JobsCommand {
    /// Claim and run jobs until SIGINT/SIGTERM. `workers: None` means
    /// "use SOLI_JOB_WORKERS / the serve default".
    Work {
        folder: String,
        workers: Option<usize>,
    },
    List {
        folder: String,
        queue: Option<String>,
        state: Option<String>,
    },
    Retry {
        folder: String,
        id: String,
    },
    Cancel {
        folder: String,
        id: String,
    },
}

/// What `soli runner` runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunnerScript {
    File(String),
    Code(String),
}

pub enum DbSeedAction {
    /// Run the project's seed scripts. When `file` is `Some`, run only that
    /// single seed file (resolved relative to the project folder) instead of
    /// the default `db/seeds.sl` then `db/seeds/*.sl` discovery.
    Run { file: Option<String> },
    /// Scaffold a new timestamped seed file under `db/seeds/`.
    Generate { name: String },
}

/// `--profile[=cpu]`, `--profile-out FILE`, `--profile-hz N` on `soli
/// <script>`, `soli -e` and `soli test`: run under the sampling profiler.
#[derive(Debug, Clone)]
pub struct ProfileArgs {
    /// Where to write the profile: `*.json` gets speedscope JSON, anything
    /// else folded stacks. `None` writes `soli-profile.folded`.
    pub out: Option<String>,
    /// Samples per second.
    pub hz: u32,
    /// `--profile=alloc`: weigh bytes allocated instead of time.
    pub alloc: bool,
    pub retained: bool,
    pub max_cycles: Option<u64>,
}

impl Default for ProfileArgs {
    fn default() -> Self {
        Self {
            out: None,
            hz: solilang::debug::profiler::DEFAULT_HZ,
            alloc: false,
            retained: false,
            max_cycles: None,
        }
    }
}

const ZEUS_SUGGEST_USAGE: &str =
    "soli zeus suggest [path] [--profile FILE.folded] [--all] [--json]";

fn parse_zeus_suggest(args: &[String]) -> Command {
    let refuse = |why: String| -> ! {
        eprintln!("zeus suggest: {why}\nUsage: {ZEUS_SUGGEST_USAGE}");
        process::exit(64);
    };
    let (mut path, mut profile) = (None, None);
    let (mut all, mut json) = (false, false);
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--all" => all = true,
            "--json" => json = true,
            "--profile" => match args.next() {
                Some(file) => profile = Some(file.clone()),
                None => refuse("--profile takes a file".into()),
            },
            "-h" | "--help" => {
                println!("Usage: {ZEUS_SUGGEST_USAGE}");
                process::exit(0);
            }
            other if other.starts_with("--profile=") => {
                profile = Some(other["--profile=".len()..].to_string());
            }
            other if other.starts_with('-') => refuse(format!("unknown option {other}")),
            _ if path.is_some() => refuse("takes one path".into()),
            other => path = Some(other.to_string()),
        }
    }
    Command::ZeusSuggest {
        path: path.unwrap_or_else(|| ".".to_string()),
        profile,
        all,
        json,
    }
}

/// Parse the profiler flag at `args[*i]` (any argument starting with
/// `--profile`), advancing `*i` past a separate value. Any of them turns the
/// profiler on.
fn parse_profile_flag(args: &[String], i: &mut usize, profile: &mut Option<ProfileArgs>) {
    let arg = args[*i].as_str();
    let (flag, inline_value) = match arg.split_once('=') {
        Some((flag, value)) => (flag, Some(value.to_string())),
        None => (arg, None),
    };
    let mut value_for = |flag: &str| -> String {
        if let Some(value) = &inline_value {
            return value.clone();
        }
        *i += 1;
        match args.get(*i) {
            Some(value) => value.clone(),
            None => {
                eprintln!("{} requires a value", flag);
                process::exit(64);
            }
        }
    };
    match flag {
        "--profile" => {
            let alloc = match inline_value.as_deref() {
                None | Some("cpu" | "retained") => false,
                Some("alloc") => true,
                Some(kind) => {
                    eprintln!(
                        "Unknown profile kind '{}': --profile=cpu (the default) or --profile=alloc or --profile=retained",
                        kind
                    );
                    process::exit(64);
                }
            };
            let profile = profile.get_or_insert_with(ProfileArgs::default);
            profile.alloc = alloc;
            profile.retained = inline_value.as_deref() == Some("retained");
        }
        "--profile-max-cycles" => {
            let count = value_for(flag).parse::<u64>().unwrap_or_else(|_| {
                eprintln!("--profile-max-cycles expects a non-negative integer");
                process::exit(64);
            });
            profile.get_or_insert_with(ProfileArgs::default).max_cycles = Some(count);
        }
        "--profile-out" => {
            let out = value_for(flag);
            profile.get_or_insert_with(ProfileArgs::default).out = Some(out);
        }
        "--profile-hz" => {
            let raw = value_for(flag);
            let max = solilang::debug::profiler::MAX_HZ;
            let hz = match raw.parse::<u32>() {
                Ok(hz) if (1..=max).contains(&hz) => hz,
                _ => {
                    eprintln!(
                        "Invalid --profile-hz '{}': expected a number from 1 to {}",
                        raw, max
                    );
                    process::exit(64);
                }
            };
            profile.get_or_insert_with(ProfileArgs::default).hz = hz;
        }
        other => {
            eprintln!(
                "Unknown option: {} (profiler options: --profile[=cpu|alloc|retained], --profile-out FILE, --profile-hz N)",
                other
            );
            process::exit(64);
        }
    }
}

pub struct Options {
    /// `--profile` and friends: run under the sampling profiler.
    pub profile: Option<ProfileArgs>,
    pub command: Command,
    pub no_type_check: bool,
    /// What `--vm` or `SOLI_ENGINE` named for a script or `-e`, otherwise
    /// `Auto`: the VM either way. `--tree` warns that its engine is gone.
    pub engine: solilang::Engine,
}

/// `--format json|text` (or `--format=json`) at `args[*i]`, advancing `*i`
/// past a separate value: whether JSON was asked for.
fn parse_output_format(args: &[String], i: &mut usize, command: &str) -> bool {
    let value = match args[*i].split_once('=') {
        Some((_, value)) => value.to_string(),
        None => {
            *i += 1;
            args.get(*i).cloned().unwrap_or_default()
        }
    };
    match value.as_str() {
        "json" => true,
        "text" => false,
        other => {
            eprintln!(
                "Unknown format for {}: '{}' (expected json or text)",
                command, other
            );
            process::exit(64);
        }
    }
}

pub fn print_usage() {
    eprintln!("Soli {} - Solilang Interpreter", VERSION);
    eprintln!();
    eprintln!("Usage: soli [options] [script.sl] [script arguments…]");
    eprintln!("       soli new <app_name>");
    eprintln!("       soli init [--ci [github|gitlab]]");
    eprintln!("       soli add <name> --git <url> [--tag TAG] [--branch BRANCH] [--rev REV]");
    eprintln!("       soli add <name> --path <path>");
    eprintln!("       soli add <name> --version <version>");
    eprintln!("       soli remove <name>");
    eprintln!("       soli install");
    eprintln!("       soli update [name | X.Y.Z]");
    eprintln!("       soli update docs [folder]");
    eprintln!("       soli login [--registry URL] [--token TOKEN]");
    eprintln!("       soli publish [--registry URL]");
    eprintln!("       soli generate scaffold <name> [fields...] [folder]");
    eprintln!("       soli generate auth [folder] [--passkeys] [--two-factor] [--magic-link] [--api-tokens] [--impersonation]");
    eprintln!("       soli generate oidc_provider [folder]");
    eprintln!("       soli generate saml [folder]");
    eprintln!("       soli generate scim [folder]");
    eprintln!("       soli generate privacy [folder]");
    eprintln!("       soli generate audit [folder] [--chain]");
    eprintln!(
        "       soli generate oauth <apple|github|google|gitlab|discord|linkedin|microsoft> [folder]"
    );
    eprintln!("       soli generate feature <context/use_case> [folder]");
    eprintln!("       soli generate component <name> [folder]");
    eprintln!("       soli generate devices [folder]");
    eprintln!("       soli generate client <android|ios|linux|macos|windows> [--url URL] [--package ID] [--scheme S] [--fcm] [folder]");
    eprintln!("       soli generate app_links [--android-package P] [--sha256 H] [--apple-app-id ID] [folder]");
    eprintln!("       soli generate offline [folder]");
    eprintln!(
        "       soli serve <folder> [-d] [--dev] [--port PORT] [--workers N] [--static|--app] [--assets DIR]\n       soli eui <wss://host/_eui/session/app> [--allow cap,cap]"
    );
    eprintln!("       soli jobs [folder] [--workers N]");
    eprintln!("       soli jobs list [--queue NAME] [--state STATE] [folder]");
    eprintln!("       soli jobs retry <id> [folder]");
    eprintln!("       soli jobs cancel <id> [folder]");
    eprintln!("       soli worker [folder] [--workers N]");
    eprintln!("       soli test --mutation --history [--report html] [--json]");
    eprintln!("       soli test --mutation [--baseline REF] [--record] [--fail-on-regression] [--fail-on-new-survivors] [--watch [--dashboard]] [--changed [--base REF]] [--file PATH] [--limit N] [--jobs N] [--cache] [--report html] [--min-score PERCENT] [--dry-run | --suggest | --verify-suggestions | --export-suggestions | --apply-suggestions [--dry-run]] [--verify-improvement] [--target-score PERCENT] [--optimize-suggestions] [--budget 60s] [--resume] [--explain] [--json]");
    eprintln!("       soli test [paths... | --affected [--base REF] [--explain] [--dry-run [--json]]] [--jobs N] [--coverage] [--coverage=FORMAT] [--coverage-min N] [--show-uncovered] [--no-coverage] [--fail-on-n1] [--performance] [--fail-on-overfetch] [--fail-on-performance-budget] [--performance-report=json] [--filter TEXT] [--only PATH] [--fail-fast] [--require-assertions] [--strict] [--max-pending N] [--engine vm] [--known-failures FILE] [--watch] [--browser] [--headed] [--profile]");
    eprintln!("       soli lint [paths...]");
    eprintln!("       soli lint --duplicates [--min-body-statements N | --min-statements N]");
    eprintln!("       soli openapi --soli SPEC.json | --typescript SPEC.json | --check BASE.json CURRENT.json");
    eprintln!("       soli quality [--ci|--baseline] | bench --baseline|--check");
    eprintln!("       soli zeus build [folder] | install | suggest [path] [--profile FILE] [--all] [--json]");
    eprintln!(
        "       soli lint --architecture|--cycles|--duplicates|--complexity | graph --domains"
    );
    eprintln!("       soli check [--level off|loose|standard|strict] [--no-views] [paths...]");
    eprintln!("       soli lsp");
    eprintln!("  soli build <folder> [-o <file>] [--encrypt] [--protect] [--standalone] [--target PLATFORM]");
    eprintln!("  soli build <script.sl> [-o <file>] [--thin] [--target PLATFORM] [--vm]");
    eprintln!("  soli deploy [--folder <path>]");
    eprintln!("  soli serve <folder> [--strict-port]   (fail instead of scanning for a free port)");
    eprintln!(
        "  soli serve <folder> --dev --inspect[=127.0.0.1:9229]   (a DAP port: attach a debugger)"
    );
    eprintln!("  soli env up [branch] [--server <name>] [--no-seed]");
    eprintln!("  soli env down [branch] [--server <name>] [--keep-data]");
    eprintln!("  soli env <list|url> [branch] [--server <name>]");
    eprintln!("  soli db:schema:dump [--connection NAME] [--tenant KEY] [folder]");
    eprintln!("  soli db:schema:load [--connection NAME] [--tenant KEY] [folder]");
    eprintln!(
        "  soli db:migrate <up|down|redo|reset|status|verify> [--connection NAME] [--tenant KEY] [folder]"
    );
    eprintln!("  soli db:migrate generate <name> [folder]");
    eprintln!("  soli db:seed [folder] [file.sl]");
    eprintln!("  soli db:seed generate <name> [folder]");
    eprintln!("  soli db:create [folder] [--connection NAME] [--tenant KEY]");
    eprintln!("  soli db:drop [folder] [--connection NAME] [--tenant KEY]");
    eprintln!("  soli db:indexes [folder]");
    eprintln!("  soli routes [folder] [-g PATTERN] [--json]");
    eprintln!("  soli zeus build [folder]");
    eprintln!("  soli zeus install");
    eprintln!("  {ZEUS_SUGGEST_USAGE}");
    eprintln!("  soli i18n:export <locale> [folder] [--force]");
    eprintln!("  soli i18n:missing <locale> [folder] [--from <locale>]");
    eprintln!("  soli graph build [folder] [--no-embed] [--database NAME] [--dry-run] [--fresh]");
    eprintln!("  soli graph query \"<question>\" [folder] [--json] [--limit N] [--hops N] [--path PREFIX] [--kind KINDS]");
    eprintln!("  soli graph note \"<finding>\" --on NAME[,NAME…] [--question Q] [folder] [--json]");
    eprintln!("  soli graph notes [folder] [--json]  |  soli graph forget <key> [folder]");
    eprintln!("  soli agent");
    eprintln!();
    eprintln!("Commands:");
    eprintln!("  new <app_name>       Create a new Soli MVC application");
    eprintln!("  new <app_name> --template <url>  Create from custom template URL");
    eprintln!("  new <app_name> --edge  Create an app that deploys to Cloudflare Workers");
    eprintln!("  init                 Create soli.toml in current directory");
    eprintln!("  add <name> --git <url>  Add a git dependency");
    eprintln!("  add <name> --path <path>  Add a local path dependency");
    eprintln!("  add <name> --version <ver>  Add a registry dependency");
    eprintln!("  remove <name>        Remove a dependency");
    eprintln!("  login                Login to the package registry");
    eprintln!("  publish              Publish the current package to the registry");
    eprintln!("  install [--frozen]   Install all dependencies from soli.toml (--frozen: exactly what soli.lock pins, for CI)");
    eprintln!(
        "  update [name]      Update a dependency (soli update = self-update to latest release; soli update 3.2.0 = that release)"
    );
    eprintln!("  hooks install|status|uninstall [--pre-commit | --pre-push] [--json]  Manage repository Git hooks");
    eprintln!(
        "  ci --plan [--explain] [--json]    Preview checks, test files, thresholds and mutations"
    );
    eprintln!(
        "  ci --plan --compare LEFT RIGHT    Compare test files, thresholds and mutation workload"
    );
    eprintln!(
        "  ci --plan --recommend --budget 2m    Recommend a profile using recorded durations"
    );
    eprintln!("  ci --calibrate [--plan] [--profile NAME] [--samples N]    Record timings for adaptive CI");
    eprintln!("  ci --adaptive --budget 2m [--fallback fail|project|fast|standard|strict]    Run a compatible profile");
    eprintln!("  ci --plan --estimate    Estimate check times from local CI recordings");
    eprintln!("  ci --profile fast|standard|strict|auto  Select CI checks configured in soli.toml");
    eprintln!("  ci --fix --staged  Preview indexed sources or correct matching working files without staging");
    eprintln!("  ci --fix --changed [--base REF]  Restrict edits to Git changes, including untracked files");
    eprintln!("  ci --fix --only RULE  Restrict edits to format or idiom/prefer-includes (also with --dry-run or --diff)");
    eprintln!("  ci --fix --diff [--json]  Preview a Git patch containing source code without writing files");
    eprintln!("  ci --fix --dry-run [--json]  Preview corrections without writing files or running checks");
    eprintln!(
        "  ci --watch [--dashboard] [--base REF] [--json]  Rerun CI on changes with an optional local dashboard"
    );
    eprintln!("  ci --record [--watch]  Save coverage, timings and test outcomes locally");
    eprintln!("  ci --bisect --good REF [--bad REF] [--coverage-min N | --test-max-ms N] [--explain] [--reproduce] [--json]  Locate a regression along first parents");
    eprintln!("  ci --replay FILE [--verify-fix [--strict]] [--json]  Replay the regression and optionally check the local fix");
    eprintln!("  ci --history [--json]  Review recorded runs, slowdowns and unstable tests");
    eprintln!("  ci --report-dir DIR  Save report.json, soli.sarif and junit.xml from one CI run");
    eprintln!("  ci [--fix] [--base REF] [--coverage-min N] [--baseline FILE] [--json | --format sarif | --format junit]  Check project and run affected tests");
    eprintln!("  verify [--changed] [--base REV] [--baseline FILE] [--coverage-min N] [--json]");
    eprintln!("  inspect security [--summary] [--json]       Inventory local access controls and data protections");
    eprintln!("  inspect tests [--summary | --file FILE | --changed [--base REF] | model NAME | route METHOD PATH] [--json]");
    eprintln!("  inspect route METHOD PATH [--json]          Trace a literal route to its action, views and data");
    eprintln!(
        "  inspect model NAME [--json]                 Show model declarations and dependencies"
    );
    eprintln!("  inspect symbol FILE LINE COLUMN [--rename NAME] [--json]  Resolve a local binding or preview a rename");
    eprintln!("  inspect app [--summary | --file PATH] [--json]  Map application symbols and relationships");
    eprintln!("  impact --changed [--base REF] [--json]     Compare affected routes before and after Git changes");
    eprintln!("  impact FILE [--json]                       Trace dependent symbols and routes");
    eprintln!("  context SYMBOL [--budget BYTES] [--json]    Local project evidence");
    eprintln!("  doctor --ai [--json]                        Advisory review");
    eprintln!("  explain CODE --json                         Structured diagnostic help");
    eprintln!("  --version --verbose  Show build revision, source digest and compiler settings");
    eprintln!("  which                Show which soli version runs here, and why");
    eprintln!(
        "  update docs [folder]  Rewrite agent guides + docs/ from this soli binary's templates"
    );
    eprintln!("  generate scaffold    Generate model, controller, and views for a resource");
    eprintln!("                       Fields: name:string email:email text:description");
    eprintln!("  generate auth        Scaffold session auth (User + login/signup) and policies");
    eprintln!("                       --passkeys adds passkey (WebAuthn) sign-in");
    eprintln!(
        "                       --two-factor adds an authenticator app (TOTP) as second factor"
    );
    eprintln!("                       --magic-link adds sign-in by a link sent by email");
    eprintln!(
        "                       --api-tokens adds personal access tokens (Authorization: Bearer)"
    );
    eprintln!("                       --impersonation lets an administrator act as a user");
    eprintln!("  generate oidc_provider  Scaffold an OpenID Connect provider (code + PKCE)");
    eprintln!(
        "  generate saml        SAML 2.0 single sign-on with an identity provider (needs auth)"
    );
    eprintln!("  generate scim        SCIM 2.0: a directory provisions users (needs auth)");
    eprintln!("  generate privacy     Export and erasure of a user's personal data (needs auth)");
    eprintln!("  generate audit       Audit log: who changed what (--chain: tamper-evident)");
    eprintln!("  generate oauth       OAuth client: sign in with apple|github|google|gitlab|discord|linkedin|microsoft (needs auth)");
    eprintln!(
        "  generate component   Scaffold a view component (app/views/components/<name>.html.slv)"
    );
    eprintln!("  generate devices     Device model + POST /devices for push token registration");
    eprintln!(
        "  generate client      Native shell (android|ios|linux|macos|windows); --fcm for Android FCM"
    );
    eprintln!("  generate app_links   Well-known assetlinks + apple-app-site-association routes");
    eprintln!("  mobile build <android|ios> [folder]  Installable APK/IPA in dist/mobile");
    eprintln!("                       --build-number N, --out DIR, --fcm, --keystore PATH,");
    eprintln!("                       --export ad-hoc|enterprise, --team-id ID, --publish");
    eprintln!("  mobile publish <file>  Upload a build to the app's /__soli/mobile page");
    eprintln!("                       --latest android|ios, --notes TEXT, --url URL");
    eprintln!("                       (token from SOLI_MOBILE_TOKEN; URL from config/mobile.toml)");
    eprintln!("  edge build [folder]  Package the app as a Cloudflare Worker in dist/edge");
    eprintln!("  edge dev [folder]    Run it on workerd (wrangler dev), repackaged as you edit");
    eprintln!("                       --out DIR, --runtime DIR (or SOLI_EDGE_RUNTIME)");
    eprintln!("                       --pdf  Package the runtime with the pdf_* builtins");
    eprintln!("  generate offline     Outbox sync endpoints + public/js/soli_outbox.js helper");
    eprintln!("  build <folder>       Bundle app into a single .soli file");
    eprintln!("                       --output, -o <file>  Custom output path");
    eprintln!("                       --encrypt      Encrypt the bundle (AES-256-GCM; key from");
    eprintln!("                                      SOLI_BUNDLE_KEY or SOLI_BUNDLE_AUTH_URL)");
    eprintln!("                       --protect      Ship binary ASTs instead of .sl sources");
    eprintln!("                                      (implies --encrypt)");
    eprintln!("                       --standalone   Emit a self-contained executable (embeds the");
    eprintln!(
        "                                      soli runtime; composes with --encrypt/--protect)"
    );
    eprintln!("                       --target T     Platform for --standalone: linux-amd64,");
    eprintln!("                                      linux-arm64, darwin-amd64, darwin-arm64,");
    eprintln!("                                      windows-amd64 (default: this machine)");
    eprintln!("                       --update-url U Enable auto-update: the artifact checks");
    eprintln!("                                      U/<channel>/latest.json and self-replaces");
    eprintln!("                       --update-key K Base64 P-256 pubkey update manifests must");
    eprintln!("                                      be signed with (omit only for local testing)");
    eprintln!("  update-keygen        Generate a P-256 keypair for signing update manifests");
    eprintln!("  sign-update <file> --key <pem>  Sign an update manifest in place");
    eprintln!("  serve <folder>       Start MVC server from a project folder");
    eprintln!("                       Supports .soli bundle files");
    eprintln!("                       A folder that is not a Soli app is served as files:");
    eprintln!("                       static assets, rendered Markdown, .slv/.erb templates");
    eprintln!("  jobs [folder]        Run a standalone job worker (no HTTP). Alias: worker");
    eprintln!("                       jobs list / retry <id> / cancel <id> inspect the queue");
    eprintln!("  test [paths...]      Run tests (default: tests/ directory)");
    eprintln!("  lint [paths...]      Lint .sl files for style issues and code smells");
    eprintln!("                       --frames: a code frame under each issue; --format json");
    eprintln!("  check [paths...]     Static type-check .sl files without running them");
    eprintln!("                       --format json: one JSON document (editors, CI)");
    eprintln!("  explain [code]       What an error code (E0301) or a lint rule means");
    eprintln!("  lsp                  Start the Soli LSP server on stdio (for editor plugins)");
    eprintln!("  dap                  Start the Soli debug adapter (DAP) on stdio (for editors)");
    eprintln!(
        "  fmt [paths...]       Format .sl files in place (--check to dry-run, --stdin to filter)"
    );
    eprintln!(
        "                       --migrate-raw-strings: rewrite the removed [[ … ]] strings as \"\"\"…\"\"\""
    );
    eprintln!("  deploy [--folder <path>]  Deploy application to servers via deploy.toml");
    eprintln!(
        "  env <up|down|list|url>    Per-branch preview environments (own subdomain + database)"
    );
    eprintln!("  db:migrate           Database migration commands");
    eprintln!("  db:seed              Run database seed scripts (db/seeds.sl, db/seeds/*.sl, or a given file)");
    eprintln!("  routes [folder]      Print the app's route table (-g PATTERN to filter, --json for tooling)");
    eprintln!("  perf                 Inspect requests, traces and metrics [--trace FILE | --live PORT | --metrics FILE] [--json]");
    eprintln!("  i18n:export <locale> Write Soli's built-in validation messages to config/locales to edit");
    eprintln!("  i18n:missing <locale> List the translation keys a locale lacks (exit 1 when any)");
    eprintln!("  graph build [folder] Build a code graph in SolidB for agents (graph RAG); --dry-run for JSON");
    eprintln!("  graph query <q>      Retrieve the code most relevant to a task (semantic + graph); --json for agents, --path PREFIX / --kind KINDS to filter");
    eprintln!("  graph note <text>    Keep a finding about the code (--on NAME…); later queries return it");
    eprintln!("  agent                MCP server on stdio: lets a coding agent read the running `serve --dev` (requests, queries, errors), replay, test, REPL");
    eprintln!("  engine               Engine commands (create, db:migrate, db:rollback)");
    eprintln!("  runner <file.sl>     Run a script with the app loaded (.env, database, models, services)");
    eprintln!(
        "  runner -e <code>     Same, for one line of code: soli runner -e 'print(User.count)'"
    );
    eprintln!("  -e <code>            Evaluate code and print result (no app loaded: see runner)");
    eprintln!();
    eprintln!("Options:");
    eprintln!("  --no-type-check Skip type checking");
    eprintln!("  --vm            Run a script on the bytecode VM (the default and only engine)");
    eprintln!("  --no-native     Run typed numeric functions interpreted, not as native code");
    eprintln!("  --profile       Sample a script, -e or soli test; print the hottest functions");
    eprintln!("  --profile=retained  Inspect surviving script instances and cycles (JSON). Use --profile-max-cycles N for CI");
    eprintln!("  --profile-out F Write the profile to F (*.json: speedscope; else folded stacks)");
    eprintln!("  --profile-hz N  Samples per second for --profile (default: 1000)");
    eprintln!("  -d              Daemonize server (creates soli.pid and soli.log)");
    eprintln!("  --dev           Enable development mode (hot reload, no caching)");
    eprintln!("  --port PORT     Port for serve command (default: 5011)");
    eprintln!("  --workers N     Worker threads (default: CPU cores; APP_ENV=production → 2; a plain folder → 1)");
    eprintln!("  --static        Serve the folder as plain files, even if it is a Soli app");
    eprintln!("  --app           Require a Soli app; fail if the folder is not one");
    eprintln!(
        "  --assets DIR    Extra static root for file mode, used when the served folder has no match (repeatable)"
    );
    eprintln!("  --jobs N        Number of parallel test workers (default: 3 for apps with app/controllers/, 1 otherwise)");
    eprintln!("  --coverage           Generate coverage report (console)");
    eprintln!("  --coverage=FORMAT    Also generate FORMAT reports: html, json, xml (comma-sep)");
    eprintln!("  --coverage-min N     Fail if coverage is below N% (default: no minimum)");
    eprintln!("  --show-uncovered     List every uncovered line and unreached route in the console report");
    eprintln!(
        "  --affected           Run tests linked to Git changes, falling back to the full suite"
    );
    eprintln!(
        "  --dry-run [--json]   Preview --affected without starting the app or running tests"
    );
    eprintln!("  --base REF           Include commits since the merge base with REF (--affected)");
    eprintln!("  --explain            Show why --affected chose each spec or kept the full suite");
    eprintln!("  --no-coverage        Skip coverage collection");
    eprintln!("  --browser            Run browser specs in a real headless Chrome");
    eprintln!("  --codegen=URL        Record a browser journey and print a Soli spec");
    eprintln!("  --browser=ENGINE     chromium (native), playwright (Chromium), firefox or webkit");
    eprintln!("  --trace, --video     Save Playwright traces or videos under tmp/test-results");
    eprintln!("  --update-snapshots   Write visual baselines in tests/snapshots");
    eprintln!("  --headed             Show the browser window (implies --browser)");
    eprintln!("  --help, -h      Show this help message");
    eprintln!();
    eprintln!("Examples:");
    eprintln!("  soli                          Start interactive REPL");
    eprintln!("  soli script.sl                Run a script file");
    eprintln!("  soli new my_app               Create a new MVC application");
    eprintln!(
        "  soli new my_app --eui         Same, plus the EUI widget catalogue and a component"
    );
    eprintln!("  soli new my_app --template https://github.com/user/template/archive/main.tar.gz  Create from custom template");
    eprintln!("  soli init [--ci [github|gitlab]]  Create soli.toml and optionally a CI workflow");
    eprintln!("  soli add math --git https://github.com/user/soli-math --tag v1.0.0");
    eprintln!("  soli add utils --path ../shared/utils");
    eprintln!("  soli remove math              Remove dependency");
    eprintln!("  soli install                  Install all dependencies");
    eprintln!("  soli update                    Update soli CLI to latest release");
    eprintln!("  soli which                     Show which soli version runs in this directory");
    eprintln!("  soli update math               Update a specific dependency");
    eprintln!("  soli update docs               Refresh project CLAUDE.md / docs/ from this soli");
    eprintln!("  soli update docs ./myapp       Same, for a project at ./myapp");
    eprintln!("  soli generate scaffold users  Generate users model, controller, views");
    eprintln!("  soli generate scaffold users name:string email:email  Generate with fields");
    eprintln!("  soli generate auth            Scaffold authentication + policy layer");
    eprintln!("  soli generate auth --passkeys  ... plus passkey (WebAuthn) sign-in");
    eprintln!(
        "  soli generate auth --two-factor  ... plus an authenticator app (TOTP) as second factor"
    );
    eprintln!("  soli generate oidc_provider   Scaffold an OpenID Connect provider");
    eprintln!("  soli generate saml            Sign in through a SAML identity provider");
    eprintln!("  soli generate scim            Let a directory (Okta, Entra ID) provision users");
    eprintln!("  soli generate privacy         Export and erase a user's personal data");
    eprintln!(
        "  soli generate audit           Log who changed what on the models that include Audited"
    );
    eprintln!("  soli generate oauth github    Sign in with GitHub (OAuth client)");
    eprintln!("  soli build my_app             Bundle app into my_app.soli");
    eprintln!("  soli build my_app -o release.soli  Custom bundle output path");
    eprintln!("  soli build my_app --standalone     Self-contained executable ./my_app");
    eprintln!("  soli build my_app --standalone --protect --target linux-arm64");
    eprintln!(
        "                                Cross-build ./my_app-linux-arm64 (encrypted, no source)"
    );
    eprintln!("  soli serve my_app.soli       Serve app from bundle (no source files needed)");
    eprintln!("  soli serve my_app             Start production server (no hot reload)");
    eprintln!("  soli serve my_app -d          Start as daemon (background process)");
    eprintln!("  soli serve my_app --dev       Start development server (with hot reload)");
    eprintln!("  soli serve my_app --port 8080 Start on custom port");
    eprintln!("  soli serve my_app --workers 16 Start server with 16 workers");
    eprintln!("  soli serve ./notes --dev      Serve a plain folder: Markdown, files, index pages");
    eprintln!("  soli test                     Run all tests in tests/");
    eprintln!("  soli test spec.sl             Run specific test file");
    eprintln!("  soli test --coverage          Run tests with coverage");
    eprintln!("  soli test --jobs=4            Run tests with 4 workers");
    eprintln!("  soli test --performance       Summarize database costs per HTTP request");
    eprintln!("  soli test --fail-on-overfetch Fail request specs on excessive reads");
    eprintln!("  soli test --fail-on-performance-budget  Enforce configured request limits");
    eprintln!("  soli test --performance-report=json     Write performance-report.json");
    eprintln!("  soli test --fail-on-n1        Fail any request spec that triggers an N+1");
    eprintln!(
        "  soli test --filter TEXT       Run only tests whose describe/test names contain TEXT"
    );
    eprintln!("  soli test --only \"A › B\"      Run exactly the test (or suite) at that path");
    eprintln!("  soli test --fail-fast         Stop after the first failing test");
    eprintln!("  soli test --require-assertions  Fail any test that makes no assertion");
    eprintln!("  soli test --strict            Fail a run that passes without checking anything");
    eprintln!("  soli test --max-pending N     Fail when more than N tests did not run");
    eprintln!("  soli test --watch             Rerun the suite whenever a .sl/.slv file changes");
    eprintln!("  soli test --browser           Also run browser specs (needs Chrome)");
    eprintln!("  soli test --profile           Profile the specs; hottest functions on stderr");
    eprintln!("  soli app.sl --profile --profile-out app.json  Profile a script for speedscope");
    eprintln!("  soli db:migrate up            Run pending migrations");
    eprintln!("  soli db:migrate down          Rollback last migration");
    eprintln!("  soli db:migrate down --step 3 Rollback the last 3 migrations (or STEP=3)");
    eprintln!("  soli db:migrate down --to VERSION  Rollback everything newer than VERSION");
    eprintln!("  soli db:migrate redo          Rollback the last migration and re-run it");
    eprintln!("  soli db:migrate reset         Rollback everything, then migrate up");
    eprintln!("  soli db:migrate verify [--json]  Check applied migration files and checksums");
    eprintln!("  soli db:migrate status        Show migration status");
    eprintln!("  soli db:migrate up --connection legacy  Migrate a named SQL connection");
    eprintln!("  soli db:migrate up --tenant acme      Migrate one tenant's database");
    eprintln!("  soli db:migrate generate create_users  Generate new migration");
    eprintln!("  soli db:seed                  Run db/seeds.sl and db/seeds/*.sl");
    eprintln!("  soli db:seed db/seeds/demo.sl  Run a single seed file");
    eprintln!("  soli db:seed generate demo_users  Generate new seed file");
    eprintln!("  soli db:import [coll…]        SoliDB → SQL document import (Phase 3)");
    eprintln!("  soli routes                   Print the route table of the app in .");
    eprintln!("  soli routes -g posts          Only routes matching 'posts'");
    eprintln!("  soli engine create shop       Create a new engine named 'shop'");
    eprintln!("  soli engine db:migrate        Run all engine migrations");
    eprintln!("  soli engine db:migrate shop   Run migrations for 'shop' engine only");
    eprintln!("  soli engine db:rollback shop  Rollback last migration of 'shop'");
    eprintln!("  soli -e 'print(1 + 1)'        Evaluate code directly");
}

/// For a command that acts as soon as it is typed, and takes no option of its
/// own: `--help` prints `help` and does nothing else, and any other option is
/// refused. They used to be skipped, so `soli update --help` updated soli and
/// `soli db:seed --help` ran the seeds.
fn help_or_refuse_options(command: &str, rest: &[String], help: &str) {
    if rest.iter().any(|a| matches!(a.as_str(), "--help" | "-h")) {
        println!("{help}");
        process::exit(0);
    }
    if let Some(option) = rest.iter().find(|a| a.starts_with('-')) {
        eprintln!("Unknown option for {command}: {option}\n\n{help}");
        process::exit(64);
    }
}

const UPDATE_HELP: &str = "\
Usage: soli update [X.Y.Z]
       soli update <package>
       soli update docs [folder]

  soli update            replace this soli with the latest release
  soli update 3.2.0      install that release, older or newer
  soli update math       update the dependency `math` of this project
  soli update docs       rewrite the project's agent guides and docs/ from this
                         soli (in the current directory when no folder is given)";

const DB_SEED_HELP: &str = "\
Usage: soli db:seed [folder] [file.sl]
       soli db:seed generate <name> [folder]

Run db/seeds.sl and db/seeds/*.sl, or the one file given.
`generate` writes a new seed file instead.";

const DB_IMPORT_HELP: &str = "\
Usage: soli db:import [collection...]

Copy SoliDB collections into the SQL database of this app: the ones named, or
all of them.";

const DB_INDEXES_HELP: &str = "\
Usage: soli db:indexes [folder]

Create the missing indexes that the models declare.";

const UPDATE_KEYGEN_HELP: &str = "\
Usage: soli update-keygen

Print a new P-256 key pair for signing update manifests: the private key, then
the public key to pass to `soli build --update-key`.";

pub fn parse_args() -> Options {
    let args: Vec<String> = env::args().skip(1).collect();
    let mut options = Options {
        profile: None,
        command: Command::Repl,
        no_type_check: false,
        engine: solilang::Engine::from_env().unwrap_or(solilang::Engine::Auto),
    };

    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        // Once the script is named, the first argument that is not one of the
        // runner's own options starts the script's arguments, as with `python`
        // or `ruby`: a `#!/usr/bin/env soli` script then takes `./tool a b`
        // and `./tool --verbose`. Those options keep working after the script
        // (`soli x.sl --vm`); a script that wants one of them uses `--`.
        if matches!(options.command, Command::Run { .. })
            && !matches!(
                arg.as_str(),
                "--" | "--vm" | "--tree" | "--no-type-check" | "--no-native"
            )
            && !arg.starts_with("--profile")
        {
            solilang::interpreter::builtins::system::set_script_args(args[i..].to_vec());
            break;
        }
        if arg.starts_with("--profile") {
            parse_profile_flag(&args, &mut i, &mut options.profile);
            i += 1;
            continue;
        }
        match arg.as_str() {
            "new" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("new command requires an app name");
                    print_usage();
                    process::exit(64);
                }
                let name = args[i].clone();
                // `soli new --help` created an application named `--help`.
                if matches!(name.as_str(), "--help" | "-h") {
                    println!(
                        "Usage: soli new <app_name> [--edge | --eui | --template <url>]\n\n\
                         Create a Soli application in ./<app_name>.\n\n\
                         Options:\n  \
                           --edge            deploys to Cloudflare Workers (wrangler.toml, D1)\n  \
                           --eui             an EUI application (native window views)\n  \
                           --template <url>  start from a template tarball instead"
                    );
                    process::exit(0);
                }
                if name.starts_with('-') {
                    eprintln!(
                        "new: the app name comes first, and cannot start with '-' (got {name})"
                    );
                    print_usage();
                    process::exit(64);
                }
                i += 1;
                let mut template = None;
                let mut eui = false;
                let mut edge = false;
                while i < args.len() {
                    match args[i].as_str() {
                        "--eui" => eui = true,
                        "--edge" | "--cloudflare" => edge = true,
                        "--template" => {
                            i += 1;
                            if i >= args.len() {
                                eprintln!("--template requires a URL");
                                print_usage();
                                process::exit(64);
                            }
                            template = Some(args[i].clone());
                        }
                        value if value.starts_with('-') => {
                            eprintln!("Unknown option for new command: {}", value);
                            print_usage();
                            process::exit(64);
                        }
                        _ => {
                            eprintln!("Unexpected argument: {}", args[i]);
                            print_usage();
                            process::exit(64);
                        }
                    }
                    i += 1;
                }
                if edge && (eui || template.is_some()) {
                    eprintln!(
                        "new: --edge cannot be combined with --eui (a Worker has no WebSockets) or --template"
                    );
                    process::exit(64);
                }
                if eui && template.is_some() {
                    eprintln!(
                        "new: --eui and --template are exclusive; the template decides what the application holds"
                    );
                    process::exit(64);
                }
                if eui && !cfg!(feature = "eui") {
                    eprintln!(
                        "new: this build of soli has no EUI: it was built without the `eui` feature."
                    );
                    process::exit(1);
                }
                options.command = Command::New {
                    name,
                    template,
                    eui,
                    edge,
                };
                return options;
            }
            "generate" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("generate command requires a subcommand (scaffold)");
                    print_usage();
                    process::exit(64);
                }
                let subcommand = args[i].clone();
                match subcommand.as_str() {
                    "scaffold" => {
                        i += 1;
                        if i >= args.len() {
                            eprintln!("generate scaffold requires a resource name");
                            print_usage();
                            process::exit(64);
                        }
                        let scaffold_name = args[i].clone();
                        let mut fields = Vec::new();
                        i += 1;
                        while i < args.len() && !args[i].starts_with('-') {
                            let value = &args[i];
                            if value.contains(':') {
                                fields.push(value.clone());
                            } else if value == "." || value == "/" || !value.is_empty() {
                                break;
                            }
                            i += 1;
                        }
                        let folder = if i < args.len() && !args[i].starts_with('-') {
                            args[i].clone()
                        } else {
                            ".".to_string()
                        };
                        options.command = Command::Generate {
                            scaffold_name,
                            fields,
                            folder,
                        };
                        return options;
                    }
                    "auth" => {
                        // `--passkeys` / `--two-factor` before or after the folder.
                        let mut folder: Option<String> = None;
                        let mut passkeys = false;
                        let mut two_factor = false;
                        let mut magic_link = false;
                        let mut api_tokens = false;
                        let mut impersonation = false;
                        for arg in &args[i + 1..] {
                            match arg.as_str() {
                                "--passkeys" => passkeys = true,
                                "--two-factor" => two_factor = true,
                                "--magic-link" => magic_link = true,
                                "--api-tokens" => api_tokens = true,
                                "--impersonation" => impersonation = true,
                                flag if flag.starts_with('-') => {
                                    eprintln!("generate auth: unknown option {flag}");
                                    print_usage();
                                    process::exit(64);
                                }
                                value if folder.is_none() => folder = Some(value.to_string()),
                                extra => {
                                    eprintln!("generate auth: unexpected argument {extra}");
                                    print_usage();
                                    process::exit(64);
                                }
                            }
                        }
                        options.command = Command::GenerateAuth {
                            folder: folder.unwrap_or_else(|| ".".to_string()),
                            passkeys,
                            two_factor,
                            magic_link,
                            api_tokens,
                            impersonation,
                        };
                        return options;
                    }
                    "audit" => {
                        let mut folder: Option<String> = None;
                        let mut chained = false;
                        for arg in &args[i + 1..] {
                            match arg.as_str() {
                                "--chain" => chained = true,
                                flag if flag.starts_with('-') => {
                                    eprintln!("generate audit: unknown option {flag}");
                                    print_usage();
                                    process::exit(64);
                                }
                                value if folder.is_none() => folder = Some(value.to_string()),
                                extra => {
                                    eprintln!("generate audit: unexpected argument {extra}");
                                    print_usage();
                                    process::exit(64);
                                }
                            }
                        }
                        options.command = Command::GenerateAudit {
                            folder: folder.unwrap_or_else(|| ".".to_string()),
                            chained,
                        };
                        return options;
                    }
                    "privacy" => {
                        i += 1;
                        let folder = if i < args.len() && !args[i].starts_with('-') {
                            args[i].clone()
                        } else {
                            ".".to_string()
                        };
                        options.command = Command::GeneratePrivacy { folder };
                        return options;
                    }
                    "scim" => {
                        i += 1;
                        let folder = if i < args.len() && !args[i].starts_with('-') {
                            args[i].clone()
                        } else {
                            ".".to_string()
                        };
                        options.command = Command::GenerateScim { folder };
                        return options;
                    }
                    "saml" => {
                        i += 1;
                        let folder = if i < args.len() && !args[i].starts_with('-') {
                            args[i].clone()
                        } else {
                            ".".to_string()
                        };
                        options.command = Command::GenerateSaml { folder };
                        return options;
                    }
                    "oidc_provider" | "oidc" => {
                        i += 1;
                        let folder = if i < args.len() && !args[i].starts_with('-') {
                            args[i].clone()
                        } else {
                            ".".to_string()
                        };
                        options.command = Command::GenerateOidcProvider { folder };
                        return options;
                    }
                    "oauth" => {
                        i += 1;
                        if i >= args.len() {
                            eprintln!("generate oauth requires a provider (apple|github|google|gitlab|discord|linkedin|microsoft)");
                            print_usage();
                            process::exit(64);
                        }
                        let provider = args[i].clone();
                        i += 1;
                        let folder = if i < args.len() && !args[i].starts_with('-') {
                            args[i].clone()
                        } else {
                            ".".to_string()
                        };
                        options.command = Command::GenerateOauth { provider, folder };
                        return options;
                    }
                    "mailer" => {
                        i += 1;
                        if i >= args.len() {
                            eprintln!("generate mailer requires a name (e.g. User)");
                            print_usage();
                            process::exit(64);
                        }
                        let name = args[i].clone();
                        i += 1;
                        // Remaining bare args are action names; a trailing path
                        // (".", "/", or containing a separator) is the folder.
                        let mut actions = Vec::new();
                        let mut folder = ".".to_string();
                        for value in &args[i..] {
                            if value.starts_with('-') {
                                break;
                            }
                            if value == "." || value == "/" || value.contains('/') {
                                folder = value.clone();
                                break;
                            }
                            actions.push(value.clone());
                        }
                        options.command = Command::GenerateMailer {
                            name,
                            actions,
                            folder,
                        };
                        return options;
                    }
                    "feature" => {
                        i += 1;
                        if i >= args.len() {
                            eprintln!("generate feature requires context/use_case (e.g. billing/pay_invoice)");
                            print_usage();
                            process::exit(64);
                        }
                        let name = args[i].clone();
                        i += 1;
                        let folder = if i < args.len() && !args[i].starts_with('-') {
                            args[i].clone()
                        } else {
                            ".".to_string()
                        };
                        options.command = Command::GenerateFeature { name, folder };
                        return options;
                    }
                    "component" => {
                        i += 1;
                        if i >= args.len() {
                            eprintln!("generate component requires a name (e.g. stats_card)");
                            print_usage();
                            process::exit(64);
                        }
                        let name = args[i].clone();
                        i += 1;
                        let mut with_class = false;
                        let mut folder = ".".to_string();
                        // Optional `--class` and trailing folder (name itself may
                        // contain `/` for a subdirectory component, so it is not
                        // the folder).
                        while i < args.len() {
                            if args[i] == "--class" {
                                with_class = true;
                            } else if !args[i].starts_with('-') {
                                folder = args[i].clone();
                            }
                            i += 1;
                        }
                        options.command = Command::GenerateComponent {
                            name,
                            folder,
                            with_class,
                        };
                        return options;
                    }
                    "devices" => {
                        i += 1;
                        let folder = if i < args.len() && !args[i].starts_with('-') {
                            args[i].clone()
                        } else {
                            ".".to_string()
                        };
                        options.command = Command::GenerateDevices { folder };
                        return options;
                    }
                    "client" => {
                        i += 1;
                        if i >= args.len() {
                            eprintln!(
                                "generate client requires a platform (android, ios, linux, macos, windows)"
                            );
                            print_usage();
                            process::exit(64);
                        }
                        let platform = args[i].clone();
                        i += 1;
                        let mut flags = solilang::scaffold::ClientFlags::default();
                        let mut folder = ".".to_string();
                        while i < args.len() {
                            let value = |i: &mut usize| -> Option<String> {
                                *i += 1;
                                args.get(*i).cloned()
                            };
                            match args[i].as_str() {
                                "--url" => flags.url = value(&mut i),
                                "--package" | "--package-id" | "--bundle-id" => {
                                    flags.package_id = value(&mut i)
                                }
                                "--scheme" => flags.scheme = value(&mut i),
                                "--name" | "--app-name" => flags.app_name = value(&mut i),
                                "--team-id" => flags.team_id = value(&mut i),
                                "--fcm" => flags.fcm = Some(true),
                                flag if flag.starts_with('-') => {
                                    eprintln!("Unknown flag for generate client: {}", flag);
                                    process::exit(64);
                                }
                                other => {
                                    folder = other.to_string();
                                    break;
                                }
                            }
                            i += 1;
                        }
                        options.command = Command::GenerateClient {
                            platform,
                            flags,
                            folder,
                        };
                        return options;
                    }
                    "app_links" | "applinks" => {
                        i += 1;
                        let mut android_package = "net.example.app".to_string();
                        let mut android_sha256 = "00".repeat(32);
                        let mut apple_app_id = "TEAMID.net.example.app".to_string();
                        let mut paths = vec!["*".to_string()];
                        let mut folder = ".".to_string();
                        while i < args.len() {
                            match args[i].as_str() {
                                "--android-package" | "--package" => {
                                    i += 1;
                                    if i < args.len() {
                                        android_package = args[i].clone();
                                    }
                                }
                                "--sha256" | "--android-sha256" => {
                                    i += 1;
                                    if i < args.len() {
                                        android_sha256 = args[i].clone();
                                    }
                                }
                                "--apple-app-id" | "--app-id" => {
                                    i += 1;
                                    if i < args.len() {
                                        apple_app_id = args[i].clone();
                                    }
                                }
                                "--paths" => {
                                    i += 1;
                                    if i < args.len() {
                                        paths = args[i]
                                            .split(',')
                                            .map(|s| s.trim().to_string())
                                            .filter(|s| !s.is_empty())
                                            .collect();
                                    }
                                }
                                flag if flag.starts_with('-') => {
                                    eprintln!("Unknown flag for generate app_links: {}", flag);
                                    process::exit(64);
                                }
                                other => {
                                    folder = other.to_string();
                                    break;
                                }
                            }
                            i += 1;
                        }
                        options.command = Command::GenerateAppLinks {
                            android_package,
                            android_sha256,
                            apple_app_id,
                            paths,
                            folder,
                        };
                        return options;
                    }
                    "offline" => {
                        i += 1;
                        let folder = if i < args.len() && !args[i].starts_with('-') {
                            args[i].clone()
                        } else {
                            ".".to_string()
                        };
                        options.command = Command::GenerateOffline { folder };
                        return options;
                    }
                    _ => {
                        eprintln!(
                            "Unknown generate subcommand: {} (try: scaffold, auth, oidc_provider, saml, scim, privacy, audit, oauth, mailer, component, devices, client, app_links, offline)",
                            subcommand
                        );
                        print_usage();
                        process::exit(64);
                    }
                }
            }
            "db:migrate" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("db:migrate command requires an action (up, down, redo, reset, status, verify, generate)");
                    print_usage();
                    process::exit(64);
                }
                let action_str = args[i].clone();
                let action = match action_str.as_str() {
                    "up" => DbMigrateAction::Up,
                    "down" => DbMigrateAction::Down {
                        step: std::env::var("STEP")
                            .ok()
                            .and_then(|value| value.parse().ok())
                            .unwrap_or(1),
                        to: None,
                    },
                    "redo" => DbMigrateAction::Redo,
                    "reset" => DbMigrateAction::Reset,
                    "status" => DbMigrateAction::Status,
                    "verify" => DbMigrateAction::Verify { json: false },
                    "generate" => {
                        i += 1;
                        if i >= args.len() {
                            eprintln!("db:migrate generate requires a migration name");
                            print_usage();
                            process::exit(64);
                        }
                        DbMigrateAction::Generate {
                            name: args[i].clone(),
                        }
                    }
                    _ => {
                        eprintln!(
                            "Unknown db:migrate action: {} (valid: up, down, redo, reset, status, verify, generate)",
                            action_str
                        );
                        print_usage();
                        process::exit(64);
                    }
                };
                i += 1;
                let mut connection: Option<String> = None;
                let mut tenant: Option<String> = None;
                let mut folder = ".".to_string();
                let mut action = action;
                while i < args.len() {
                    match args[i].as_str() {
                        "--json" if matches!(action, DbMigrateAction::Verify { .. }) => {
                            action = DbMigrateAction::Verify { json: true };
                            i += 1;
                        }
                        "--step" | "--to" | "--version" => {
                            let flag = args[i].clone();
                            i += 1;
                            if i >= args.len() {
                                eprintln!("db:migrate {flag} requires a value");
                                process::exit(64);
                            }
                            let DbMigrateAction::Down { step, to } = &mut action else {
                                eprintln!("db:migrate {flag} only applies to `down`");
                                process::exit(64);
                            };
                            if flag == "--step" {
                                *step = args[i].parse().unwrap_or_else(|_| {
                                    eprintln!("Invalid --step number: {}", args[i]);
                                    process::exit(64);
                                });
                            } else {
                                *to = Some(args[i].clone());
                            }
                            i += 1;
                        }
                        "--connection" | "-c" => {
                            i += 1;
                            if i >= args.len() {
                                eprintln!("db:migrate --connection requires a connection name");
                                process::exit(64);
                            }
                            connection = Some(args[i].clone());
                            i += 1;
                        }
                        flag if flag.starts_with("--connection=") => {
                            connection = Some(flag["--connection=".len()..].to_string());
                            i += 1;
                        }
                        "--tenant" => {
                            i += 1;
                            if i >= args.len() {
                                eprintln!("db:migrate --tenant requires a tenant key");
                                process::exit(64);
                            }
                            tenant = Some(args[i].clone());
                            i += 1;
                        }
                        flag if flag.starts_with("--tenant=") => {
                            tenant = Some(flag["--tenant=".len()..].to_string());
                            i += 1;
                        }
                        other if other.starts_with('-') => {
                            eprintln!("Unknown db:migrate flag: {other}");
                            process::exit(64);
                        }
                        other => {
                            folder = other.to_string();
                            i += 1;
                        }
                    }
                }
                options.command = Command::DbMigrate {
                    action,
                    folder,
                    connection,
                    tenant,
                };
                return options;
            }
            "db:create" | "db:drop" => {
                let dropping = args[i] == "db:drop";
                i += 1;
                let mut folder = ".".to_string();
                let mut connection = None;
                let mut tenant: Option<String> = None;
                let cmd = if dropping { "db:drop" } else { "db:create" };
                while i < args.len() {
                    match args[i].as_str() {
                        "--connection" | "-c" => {
                            i += 1;
                            if i >= args.len() {
                                eprintln!("{cmd} --connection requires a connection name");
                                process::exit(64);
                            }
                            connection = Some(args[i].clone());
                            i += 1;
                        }
                        flag if flag.starts_with("--connection=") => {
                            connection = Some(flag["--connection=".len()..].to_string());
                            i += 1;
                        }
                        "--tenant" => {
                            i += 1;
                            if i >= args.len() {
                                eprintln!("{cmd} --tenant requires a tenant key");
                                process::exit(64);
                            }
                            tenant = Some(args[i].clone());
                            i += 1;
                        }
                        flag if flag.starts_with("--tenant=") => {
                            tenant = Some(flag["--tenant=".len()..].to_string());
                            i += 1;
                        }
                        // Never fall through on an unrecognised flag. A typo'd
                        // or value-less `--connection` used to leave
                        // `connection` as None and silently act on the DEFAULT
                        // database — for `db:drop`, unrecoverably.
                        other if other.starts_with('-') => {
                            eprintln!("Unknown {cmd} flag: {other}");
                            process::exit(64);
                        }
                        other => {
                            folder = other.to_string();
                            i += 1;
                        }
                    }
                }
                options.command = if dropping {
                    Command::DbDrop {
                        folder,
                        connection,
                        tenant,
                    }
                } else {
                    Command::DbCreate {
                        folder,
                        connection,
                        tenant,
                    }
                };
                return options;
            }
            "db:schema:dump" | "db:schema:load" => {
                let loading = args[i] == "db:schema:load";
                i += 1;
                let mut folder = ".".to_string();
                let mut connection = None;
                let mut tenant: Option<String> = None;
                let cmd = if loading {
                    "db:schema:load"
                } else {
                    "db:schema:dump"
                };
                while i < args.len() {
                    match args[i].as_str() {
                        "--connection" | "-c" => {
                            i += 1;
                            if i >= args.len() {
                                eprintln!("{cmd} --connection requires a connection name");
                                process::exit(64);
                            }
                            connection = Some(args[i].clone());
                            i += 1;
                        }
                        flag if flag.starts_with("--connection=") => {
                            connection = Some(flag["--connection=".len()..].to_string());
                            i += 1;
                        }
                        "--tenant" => {
                            i += 1;
                            if i >= args.len() {
                                eprintln!("{cmd} --tenant requires a tenant key");
                                process::exit(64);
                            }
                            tenant = Some(args[i].clone());
                            i += 1;
                        }
                        flag if flag.starts_with("--tenant=") => {
                            tenant = Some(flag["--tenant=".len()..].to_string());
                            i += 1;
                        }
                        // Never fall through on an unrecognised flag. A typo'd
                        // or value-less `--connection` used to leave
                        // `connection` as None and silently act on the DEFAULT
                        // database — for `db:drop`, unrecoverably.
                        other if other.starts_with('-') => {
                            eprintln!("Unknown {cmd} flag: {other}");
                            process::exit(64);
                        }
                        other => {
                            folder = other.to_string();
                            i += 1;
                        }
                    }
                }
                options.command = if loading {
                    Command::DbSchemaLoad {
                        folder,
                        connection,
                        tenant,
                    }
                } else {
                    Command::DbSchemaDump {
                        folder,
                        connection,
                        tenant,
                    }
                };
                return options;
            }
            "db:indexes" => {
                i += 1;
                help_or_refuse_options("db:indexes", &args[i..], DB_INDEXES_HELP);
                let folder = if i < args.len() && !args[i].starts_with('-') {
                    args[i].clone()
                } else {
                    ".".to_string()
                };
                options.command = Command::DbIndexes { folder };
                return options;
            }
            "i18n:export" | "i18n:missing" => {
                let command = args[i].clone();
                i += 1;
                let mut locale: Option<String> = None;
                let mut folder = ".".to_string();
                let mut force = false;
                let mut from: Option<String> = None;
                while i < args.len() {
                    match args[i].as_str() {
                        "--force" if command == "i18n:export" => force = true,
                        "--from" if command == "i18n:missing" => {
                            i += 1;
                            if i >= args.len() {
                                eprintln!("{command}: --from requires a locale");
                                process::exit(64);
                            }
                            from = Some(args[i].clone());
                        }
                        arg if !arg.starts_with('-') && locale.is_none() => {
                            locale = Some(arg.to_string());
                        }
                        arg if !arg.starts_with('-') => folder = arg.to_string(),
                        other => {
                            eprintln!("Unknown option for {command}: {other}");
                            print_usage();
                            process::exit(64);
                        }
                    }
                    i += 1;
                }
                let Some(locale) = locale else {
                    eprintln!("{command}: which locale? e.g. soli {command} fr");
                    process::exit(64);
                };
                options.command = if command == "i18n:export" {
                    Command::I18nExport {
                        locale,
                        folder,
                        force,
                    }
                } else {
                    Command::I18nMissing {
                        locale,
                        folder,
                        from,
                    }
                };
                return options;
            }
            "zeus" if args.get(i + 1).is_some_and(|arg| arg == "suggest") => {
                options.command = parse_zeus_suggest(&args[i + 2..]);
                return options;
            }
            "zeus" => {
                let folder = match &args[i + 1..] {
                    [install] if install == "install" => {
                        options.command = Command::ZeusInstall;
                        return options;
                    }
                    [build] if build == "build" => ".".to_string(),
                    [build, folder] if build == "build" && !folder.starts_with('-') => {
                        folder.clone()
                    }
                    _ => {
                        eprintln!("Usage: soli zeus build [folder]");
                        eprintln!("       soli zeus install");
                        eprintln!("       {ZEUS_SUGGEST_USAGE}");
                        process::exit(64);
                    }
                };
                options.command = Command::ZeusBuild { folder };
                return options;
            }
            "routes" => {
                i += 1;
                let mut folder = ".".to_string();
                let mut folder_set = false;
                let mut grep: Option<String> = None;
                let mut json = false;
                while i < args.len() {
                    match args[i].as_str() {
                        "-g" | "--grep" => {
                            i += 1;
                            if i >= args.len() {
                                eprintln!("routes: {} requires a pattern", args[i - 1]);
                                process::exit(64);
                            }
                            grep = Some(args[i].clone());
                        }
                        arg if arg.starts_with("--grep=") => {
                            grep = Some(arg["--grep=".len()..].to_string());
                        }
                        "--json" => json = true,
                        arg if !arg.starts_with('-') && !folder_set => {
                            folder = arg.to_string();
                            folder_set = true;
                        }
                        other => {
                            eprintln!("Unknown option for routes: {}", other);
                            print_usage();
                            process::exit(64);
                        }
                    }
                    i += 1;
                }
                options.command = Command::Routes { folder, grep, json };
                return options;
            }
            "perf" => {
                options.command =
                    Command::Perf(super::perf::parse(&args[i + 1..]).unwrap_or_else(|error| {
                        eprintln!("soli perf: {error}");
                        process::exit(64);
                    }));
                return options;
            }
            "agent" => {
                i += 1;
                let mut port: Option<u16> = None;
                let mut dev_token: Option<String> = None;
                while i < args.len() {
                    match args[i].as_str() {
                        "--port" => {
                            i += 1;
                            port = args.get(i).and_then(|v| v.parse().ok());
                            if port.is_none() {
                                eprintln!("agent: --port needs a port number");
                                process::exit(64);
                            }
                        }
                        "--dev-token" => {
                            i += 1;
                            dev_token = args.get(i).cloned();
                        }
                        other => {
                            eprintln!("Unknown option for agent: {}", other);
                            print_usage();
                            process::exit(64);
                        }
                    }
                    i += 1;
                }
                options.command = Command::Agent { port, dev_token };
                return options;
            }
            "graph" => {
                i += 1;
                let action = args.get(i).cloned().unwrap_or_default();
                match action.as_str() {
                    "build" => {
                        i += 1; // consume "build"
                        let mut folder = ".".to_string();
                        let mut folder_set = false;
                        let mut no_embed = false;
                        let mut database: Option<String> = None;
                        let mut dry_run = false;
                        let mut fresh = false;
                        let mut ext: Option<String> = None;
                        let mut exclude: Option<String> = None;
                        let mut config: Option<String> = None;
                        while i < args.len() {
                            match args[i].as_str() {
                                "--no-embed" => no_embed = true,
                                "--dry-run" => dry_run = true,
                                "--fresh" => fresh = true,
                                "--database" => {
                                    i += 1;
                                    if i >= args.len() {
                                        eprintln!("--database requires a name");
                                        process::exit(64);
                                    }
                                    database = Some(args[i].clone());
                                }
                                arg if arg.starts_with("--database=") => {
                                    database = Some(arg["--database=".len()..].to_string());
                                }
                                "--ext" => {
                                    i += 1;
                                    if i >= args.len() {
                                        eprintln!("--ext requires a comma-separated list");
                                        process::exit(64);
                                    }
                                    ext = Some(args[i].clone());
                                }
                                arg if arg.starts_with("--ext=") => {
                                    ext = Some(arg["--ext=".len()..].to_string());
                                }
                                "--exclude" => {
                                    i += 1;
                                    if i >= args.len() {
                                        eprintln!("--exclude requires a comma-separated list");
                                        process::exit(64);
                                    }
                                    exclude = Some(args[i].clone());
                                }
                                arg if arg.starts_with("--exclude=") => {
                                    exclude = Some(arg["--exclude=".len()..].to_string());
                                }
                                "--config" => {
                                    i += 1;
                                    if i >= args.len() {
                                        eprintln!("--config requires a path");
                                        process::exit(64);
                                    }
                                    config = Some(args[i].clone());
                                }
                                arg if arg.starts_with("--config=") => {
                                    config = Some(arg["--config=".len()..].to_string());
                                }
                                arg if !arg.starts_with('-') && !folder_set => {
                                    folder = arg.to_string();
                                    folder_set = true;
                                }
                                other => {
                                    eprintln!("Unknown option for graph build: {}", other);
                                    print_usage();
                                    process::exit(64);
                                }
                            }
                            i += 1;
                        }
                        options.command = Command::Graph {
                            folder,
                            no_embed,
                            database,
                            dry_run,
                            fresh,
                            ext,
                            exclude,
                            config,
                        };
                        return options;
                    }
                    "query" => {
                        i += 1; // consume "query"
                        let mut positionals: Vec<String> = Vec::new();
                        let mut database: Option<String> = None;
                        let mut limit = 6usize;
                        let mut hops = 1usize;
                        let mut path: Option<String> = None;
                        let mut kind: Option<String> = None;
                        let mut json = false;
                        while i < args.len() {
                            match args[i].as_str() {
                                "--json" => json = true,
                                "--database" => {
                                    i += 1;
                                    if i >= args.len() {
                                        eprintln!("--database requires a name");
                                        process::exit(64);
                                    }
                                    database = Some(args[i].clone());
                                }
                                arg if arg.starts_with("--database=") => {
                                    database = Some(arg["--database=".len()..].to_string());
                                }
                                "--limit" => {
                                    i += 1;
                                    if i >= args.len() {
                                        eprintln!("--limit requires a number");
                                        process::exit(64);
                                    }
                                    limit = args[i].parse().unwrap_or_else(|_| {
                                        eprintln!("Invalid --limit: {}", args[i]);
                                        process::exit(64);
                                    });
                                }
                                "--hops" => {
                                    i += 1;
                                    if i >= args.len() {
                                        eprintln!("--hops requires a number");
                                        process::exit(64);
                                    }
                                    hops = args[i].parse().unwrap_or_else(|_| {
                                        eprintln!("Invalid --hops: {}", args[i]);
                                        process::exit(64);
                                    });
                                }
                                "--path" => {
                                    i += 1;
                                    if i >= args.len() {
                                        eprintln!("--path requires a path prefix");
                                        process::exit(64);
                                    }
                                    path = Some(args[i].clone());
                                }
                                arg if arg.starts_with("--path=") => {
                                    path = Some(arg["--path=".len()..].to_string());
                                }
                                "--kind" => {
                                    i += 1;
                                    if i >= args.len() {
                                        eprintln!(
                                            "--kind requires a comma-separated list (e.g. method,controller)"
                                        );
                                        process::exit(64);
                                    }
                                    kind = Some(args[i].clone());
                                }
                                arg if arg.starts_with("--kind=") => {
                                    kind = Some(arg["--kind=".len()..].to_string());
                                }
                                arg if arg.starts_with('-') => {
                                    eprintln!("Unknown option for graph query: {}", arg);
                                    print_usage();
                                    process::exit(64);
                                }
                                _ => positionals.push(args[i].clone()),
                            }
                            i += 1;
                        }
                        if positionals.is_empty() {
                            eprintln!("graph query requires a question: soli graph query \"<question>\" [folder]");
                            print_usage();
                            process::exit(64);
                        }
                        let question = positionals[0].clone();
                        let folder = positionals
                            .get(1)
                            .cloned()
                            .unwrap_or_else(|| ".".to_string());
                        options.command = Command::GraphQuery {
                            question,
                            folder,
                            database,
                            limit,
                            hops,
                            path,
                            kind,
                            json,
                        };
                        return options;
                    }
                    "note" | "notes" | "forget" => {
                        i += 1; // consume the subcommand
                        let mut positionals: Vec<String> = Vec::new();
                        let mut database: Option<String> = None;
                        let mut anchors: Vec<String> = Vec::new();
                        let mut question: Option<String> = None;
                        let mut json = false;
                        while i < args.len() {
                            let value_of = |i: usize, flag: &str| -> String {
                                match args.get(i + 1) {
                                    Some(value) => value.clone(),
                                    None => {
                                        eprintln!("{} requires a value", flag);
                                        process::exit(64);
                                    }
                                }
                            };
                            match args[i].as_str() {
                                "--json" => json = true,
                                "--on" => {
                                    anchors.extend(parse_kinds_list(&value_of(i, "--on")));
                                    i += 1;
                                }
                                arg if arg.starts_with("--on=") => {
                                    anchors.extend(parse_kinds_list(&arg["--on=".len()..]));
                                }
                                "--question" => {
                                    question = Some(value_of(i, "--question"));
                                    i += 1;
                                }
                                arg if arg.starts_with("--question=") => {
                                    question = Some(arg["--question=".len()..].to_string());
                                }
                                "--database" => {
                                    database = Some(value_of(i, "--database"));
                                    i += 1;
                                }
                                arg if arg.starts_with("--database=") => {
                                    database = Some(arg["--database=".len()..].to_string());
                                }
                                arg if arg.starts_with('-') => {
                                    eprintln!("Unknown option for graph {}: {}", action, arg);
                                    print_usage();
                                    process::exit(64);
                                }
                                _ => positionals.push(args[i].clone()),
                            }
                            i += 1;
                        }
                        let mut positionals = positionals.into_iter();
                        options.command = match action.as_str() {
                            "note" => {
                                let Some(text) = positionals.next() else {
                                    eprintln!("graph note requires the finding: soli graph note \"<text>\" --on NAME");
                                    process::exit(64);
                                };
                                Command::GraphNote {
                                    text,
                                    anchors,
                                    question,
                                    folder: positionals.next().unwrap_or_else(|| ".".to_string()),
                                    database,
                                    json,
                                }
                            }
                            "notes" => Command::GraphNotes {
                                folder: positionals.next().unwrap_or_else(|| ".".to_string()),
                                database,
                                json,
                            },
                            _ => {
                                let Some(key) = positionals.next() else {
                                    eprintln!("graph forget requires a note key (soli graph notes lists them)");
                                    process::exit(64);
                                };
                                Command::GraphForget {
                                    key,
                                    folder: positionals.next().unwrap_or_else(|| ".".to_string()),
                                    database,
                                }
                            }
                        };
                        return options;
                    }
                    other => {
                        eprintln!(
                            "graph requires a subcommand: build, query, note, notes or forget (got '{}')",
                            other
                        );
                        print_usage();
                        process::exit(64);
                    }
                }
            }
            "db:import" => {
                i += 1;
                help_or_refuse_options("db:import", &args[i..], DB_IMPORT_HELP);
                let mut collections = Vec::new();
                while i < args.len() && !args[i].starts_with('-') {
                    collections.push(args[i].clone());
                    i += 1;
                }
                options.command = Command::DbImport { collections };
                return options;
            }
            "runner" => {
                // `soli runner <file.sl> [folder]` or `soli runner -e '<code>' [folder]`,
                // in any order: a `.sl` positional is the script, any other
                // positional the app folder (default ".").
                i += 1;
                let mut folder = ".".to_string();
                let mut script: Option<RunnerScript> = None;
                while i < args.len() {
                    match args[i].as_str() {
                        "-e" => {
                            i += 1;
                            let Some(code) = args.get(i) else {
                                eprintln!("runner -e requires code to run");
                                process::exit(64);
                            };
                            script = Some(RunnerScript::Code(code.clone()));
                        }
                        arg if arg.ends_with(".sl") => {
                            script = Some(RunnerScript::File(arg.to_string()))
                        }
                        arg if arg.starts_with('-') => {
                            eprintln!("runner: unknown option {arg}");
                            process::exit(64);
                        }
                        arg => folder = arg.to_string(),
                    }
                    i += 1;
                }
                let Some(script) = script else {
                    eprintln!("runner requires a script (file.sl) or -e '<code>'");
                    eprintln!("  soli runner tmp/fix_orders.sl");
                    eprintln!("  soli runner -e 'print(User.count)'");
                    process::exit(64);
                };
                options.command = Command::Runner { folder, script };
                return options;
            }
            "db:seed" => {
                // Unlike `db:migrate`, a bare `soli db:seed` is valid and
                // means "run the seeds". Only `generate` is a sub-action.
                i += 1;
                help_or_refuse_options("db:seed", &args[i..], DB_SEED_HELP);
                let gen_name = if i < args.len() && args[i] == "generate" {
                    i += 1;
                    if i >= args.len() {
                        eprintln!("db:seed generate requires a seed name");
                        print_usage();
                        process::exit(64);
                    }
                    let name = args[i].clone();
                    i += 1;
                    Some(name)
                } else {
                    None
                };
                // Remaining positionals (any order): a `.sl` arg selects a
                // single seed file to run; any other positional is the app
                // folder (defaults to ".").
                let mut folder = ".".to_string();
                let mut file: Option<String> = None;
                while i < args.len() && !args[i].starts_with('-') {
                    if args[i].ends_with(".sl") {
                        file = Some(args[i].clone());
                    } else {
                        folder = args[i].clone();
                    }
                    i += 1;
                }
                let action = match gen_name {
                    Some(name) => DbSeedAction::Generate { name },
                    None => DbSeedAction::Run { file },
                };
                options.command = Command::DbSeed { action, folder };
                return options;
            }
            "serve" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("serve command requires a folder argument");
                    print_usage();
                    process::exit(64);
                }
                let folder = args[i].clone();
                let mut port = 5011u16;
                let mut dev_mode = false;
                let mut daemonize = false;
                let mut mode: Option<ServeModeArg> = None;
                let mut inspect: Option<String> = None;
                let mut strict_port = false;
                let mut assets: Vec<String> = Vec::new();
                // Worker count: `--workers N` below, else `SOLI_WORKERS`; when
                // neither is given `run_serve` picks once it knows the mode.
                let mut workers = solilang::serve::server_constants::workers_env_override();
                i += 1;
                while i < args.len() {
                    if args[i] == "--port" {
                        i += 1;
                        if i >= args.len() {
                            eprintln!("--port requires a port number");
                            print_usage();
                            process::exit(64);
                        }
                        port = args[i].parse().unwrap_or_else(|_| {
                            eprintln!("Invalid port number: {}", args[i]);
                            process::exit(64);
                        });
                    } else if args[i] == "--workers" {
                        i += 1;
                        if i >= args.len() {
                            eprintln!("--workers requires a number");
                            print_usage();
                            process::exit(64);
                        }
                        workers = Some(args[i].parse().unwrap_or_else(|_| {
                            eprintln!("Invalid workers number: {}", args[i]);
                            process::exit(64);
                        }));
                    } else if args[i] == "-d" {
                        daemonize = true;
                    } else if args[i] == "--dev" {
                        dev_mode = true;
                    } else if args[i] == "--strict-port" {
                        strict_port = true;
                    } else if args[i] == "--inspect" {
                        inspect = Some("127.0.0.1:9229".to_string());
                    } else if let Some(addr) = args[i].strip_prefix("--inspect=") {
                        inspect = Some(addr.to_string());
                    } else if args[i] == "--static" || args[i] == "--app" {
                        let requested = if args[i] == "--static" {
                            ServeModeArg::Files
                        } else {
                            ServeModeArg::App
                        };
                        if mode.is_some_and(|existing| existing != requested) {
                            eprintln!("--static and --app cannot be combined");
                            process::exit(64);
                        }
                        mode = Some(requested);
                    } else if args[i] == "--assets" {
                        i += 1;
                        if i >= args.len() {
                            eprintln!("--assets requires a directory");
                            print_usage();
                            process::exit(64);
                        }
                        // Repeatable: roots are consulted in the order given.
                        assets.push(args[i].clone());
                    } else if args[i].starts_with('-') {
                        eprintln!("Unknown option for serve: {}", args[i]);
                        print_usage();
                        process::exit(64);
                    }
                    i += 1;
                }
                options.command = Command::Serve(ServeOptions {
                    folder,
                    port,
                    dev_mode,
                    workers,
                    daemonize,
                    mode,
                    strict_port,
                    assets,
                    inspect,
                });
                return options;
            }
            "jobs" | "worker" => {
                let worker_alias = args[i] == "worker";
                i += 1;
                if !worker_alias {
                    match args.get(i).map(|s| s.as_str()) {
                        Some("list") => {
                            i += 1;
                            let mut folder = ".".to_string();
                            let mut folder_set = false;
                            let mut queue = None;
                            let mut state = None;
                            while i < args.len() {
                                match args[i].as_str() {
                                    "--queue" | "-q" => {
                                        i += 1;
                                        if i >= args.len() {
                                            eprintln!("jobs list --queue requires a name");
                                            process::exit(64);
                                        }
                                        queue = Some(args[i].clone());
                                    }
                                    arg if arg.starts_with("--queue=") => {
                                        queue = Some(arg["--queue=".len()..].to_string());
                                    }
                                    "--state" | "-s" => {
                                        i += 1;
                                        if i >= args.len() {
                                            eprintln!("jobs list --state requires a state");
                                            process::exit(64);
                                        }
                                        state = Some(args[i].clone());
                                    }
                                    arg if arg.starts_with("--state=") => {
                                        state = Some(arg["--state=".len()..].to_string());
                                    }
                                    arg if !arg.starts_with('-') && !folder_set => {
                                        folder = arg.to_string();
                                        folder_set = true;
                                    }
                                    other => {
                                        eprintln!("Unknown option for jobs list: {other}");
                                        print_usage();
                                        process::exit(64);
                                    }
                                }
                                i += 1;
                            }
                            options.command = Command::Jobs(JobsCommand::List {
                                folder,
                                queue,
                                state,
                            });
                            return options;
                        }
                        Some("retry") | Some("cancel") => {
                            let retrying = args[i] == "retry";
                            i += 1;
                            if i >= args.len() || args[i].starts_with('-') {
                                eprintln!(
                                    "jobs {} requires a job id",
                                    if retrying { "retry" } else { "cancel" }
                                );
                                process::exit(64);
                            }
                            let id = args[i].clone();
                            i += 1;
                            let folder = if i < args.len() && !args[i].starts_with('-') {
                                args[i].clone()
                            } else if i < args.len() {
                                eprintln!(
                                    "Unknown option for jobs {}: {}",
                                    if retrying { "retry" } else { "cancel" },
                                    args[i]
                                );
                                process::exit(64);
                            } else {
                                ".".to_string()
                            };
                            options.command = Command::Jobs(if retrying {
                                JobsCommand::Retry { folder, id }
                            } else {
                                JobsCommand::Cancel { folder, id }
                            });
                            return options;
                        }
                        Some("work") => {
                            i += 1;
                        }
                        _ => {}
                    }
                }
                let mut folder = ".".to_string();
                let mut folder_set = false;
                let mut workers: Option<usize> = None;
                while i < args.len() {
                    match args[i].as_str() {
                        "--workers" | "-w" => {
                            i += 1;
                            if i >= args.len() {
                                eprintln!("jobs --workers requires a number");
                                process::exit(64);
                            }
                            workers = Some(args[i].parse().unwrap_or_else(|_| {
                                eprintln!("Invalid workers number: {}", args[i]);
                                process::exit(64);
                            }));
                        }
                        arg if arg.starts_with("--workers=") => {
                            let n = &arg["--workers=".len()..];
                            workers = Some(n.parse().unwrap_or_else(|_| {
                                eprintln!("Invalid workers number: {n}");
                                process::exit(64);
                            }));
                        }
                        arg if !arg.starts_with('-') && !folder_set => {
                            folder = arg.to_string();
                            folder_set = true;
                        }
                        other => {
                            eprintln!("Unknown option for jobs: {other}");
                            print_usage();
                            process::exit(64);
                        }
                    }
                    i += 1;
                }
                options.command = Command::Jobs(JobsCommand::Work { folder, workers });
                return options;
            }
            "init" => {
                let ci = match &args[i + 1..] {
                    [] => None,
                    [flag] if flag == "--ci" => Some(CiProvider::GitHub),
                    [flag, provider] if flag == "--ci" && provider == "github" => {
                        Some(CiProvider::GitHub)
                    }
                    [flag, provider] if flag == "--ci" && provider == "gitlab" => {
                        Some(CiProvider::GitLab)
                    }
                    [flag] if flag == "--help" || flag == "-h" => {
                        println!("soli init [--ci [github|gitlab]]\nCreate soli.toml. With --ci, add GitHub Actions (default) or GitLab CI and preserve existing files.");
                        process::exit(0);
                    }
                    _ => {
                        eprintln!("Usage: soli init [--ci [github|gitlab]]");
                        process::exit(64);
                    }
                };
                options.command = Command::Init { ci };
                return options;
            }
            "add" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("add command requires a package name");
                    print_usage();
                    process::exit(64);
                }
                let name = args[i].clone();
                i += 1;
                let mut git = None;
                let mut path = None;
                let mut tag = None;
                let mut branch = None;
                let mut rev = None;
                let mut version = None;
                while i < args.len() {
                    match args[i].as_str() {
                        "--git" => {
                            i += 1;
                            if i >= args.len() {
                                eprintln!("--git requires a URL");
                                process::exit(64);
                            }
                            git = Some(args[i].clone());
                        }
                        "--path" => {
                            i += 1;
                            if i >= args.len() {
                                eprintln!("--path requires a path");
                                process::exit(64);
                            }
                            path = Some(args[i].clone());
                        }
                        "--tag" => {
                            i += 1;
                            if i >= args.len() {
                                eprintln!("--tag requires a value");
                                process::exit(64);
                            }
                            tag = Some(args[i].clone());
                        }
                        "--branch" => {
                            i += 1;
                            if i >= args.len() {
                                eprintln!("--branch requires a value");
                                process::exit(64);
                            }
                            branch = Some(args[i].clone());
                        }
                        "--rev" => {
                            i += 1;
                            if i >= args.len() {
                                eprintln!("--rev requires a value");
                                process::exit(64);
                            }
                            rev = Some(args[i].clone());
                        }
                        "--version" => {
                            i += 1;
                            if i >= args.len() {
                                eprintln!("--version requires a value");
                                process::exit(64);
                            }
                            version = Some(args[i].clone());
                        }
                        _ => {
                            eprintln!("Unknown option for add: {}", args[i]);
                            print_usage();
                            process::exit(64);
                        }
                    }
                    i += 1;
                }
                options.command = Command::Add {
                    name,
                    git,
                    path,
                    tag,
                    branch,
                    rev,
                    version,
                };
                return options;
            }
            "remove" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("remove command requires a package name");
                    print_usage();
                    process::exit(64);
                }
                options.command = Command::Remove {
                    name: args[i].clone(),
                };
                return options;
            }
            "install" => {
                let mut frozen = false;
                for arg in &args[i + 1..] {
                    if arg != "--frozen" {
                        eprintln!("Unknown option for install: {}", arg);
                        print_usage();
                        process::exit(64);
                    }
                    frozen = true;
                }
                options.command = Command::Install { frozen };
                return options;
            }
            "login" => {
                i += 1;
                let mut registry = None;
                let mut token = None;
                while i < args.len() {
                    match args[i].as_str() {
                        "--registry" => {
                            i += 1;
                            if i >= args.len() {
                                eprintln!("--registry requires a URL");
                                process::exit(64);
                            }
                            registry = Some(args[i].clone());
                        }
                        "--token" => {
                            i += 1;
                            if i >= args.len() {
                                eprintln!("--token requires a value");
                                process::exit(64);
                            }
                            token = Some(args[i].clone());
                        }
                        _ => {
                            eprintln!("Unknown option for login: {}", args[i]);
                            print_usage();
                            process::exit(64);
                        }
                    }
                    i += 1;
                }
                options.command = Command::Login { registry, token };
                return options;
            }
            "publish" => {
                i += 1;
                let mut registry = None;
                while i < args.len() {
                    match args[i].as_str() {
                        "--registry" => {
                            i += 1;
                            if i >= args.len() {
                                eprintln!("--registry requires a URL");
                                process::exit(64);
                            }
                            registry = Some(args[i].clone());
                        }
                        _ => {
                            eprintln!("Unknown option for publish: {}", args[i]);
                            print_usage();
                            process::exit(64);
                        }
                    }
                    i += 1;
                }
                options.command = Command::Publish { registry };
                return options;
            }
            "update-keygen" => {
                help_or_refuse_options("update-keygen", &args[i + 1..], UPDATE_KEYGEN_HELP);
                options.command = Command::UpdateKeygen;
                return options;
            }
            "sign-update" => {
                i += 1;
                let mut manifest: Option<String> = None;
                let mut key_path: Option<String> = None;
                while i < args.len() {
                    match args[i].as_str() {
                        "--key" => {
                            i += 1;
                            key_path = args.get(i).cloned();
                        }
                        other if !other.starts_with('-') && manifest.is_none() => {
                            manifest = Some(other.to_string());
                        }
                        other => {
                            eprintln!("Unknown argument '{}' for sign-update", other);
                            process::exit(64);
                        }
                    }
                    i += 1;
                }
                let (Some(manifest), Some(key_path)) = (manifest, key_path) else {
                    eprintln!("Usage: soli sign-update <latest.json> --key <private.pem>");
                    process::exit(64);
                };
                options.command = Command::SignUpdate { manifest, key_path };
                return options;
            }
            "which" => {
                options.command = Command::Which;
                return options;
            }
            "update" => {
                i += 1;
                help_or_refuse_options("update", &args[i..], UPDATE_HELP);
                // `soli update docs [folder]` — project agent/language docs,
                // not a package named "docs".
                if i < args.len() && args[i] == "docs" {
                    i += 1;
                    let folder = if i < args.len() && !args[i].starts_with('-') {
                        args[i].clone()
                    } else {
                        ".".to_string()
                    };
                    options.command = Command::UpdateDocs { folder };
                    return options;
                }
                let name = if i < args.len() && !args[i].starts_with('-') {
                    Some(args[i].clone())
                } else {
                    None
                };
                // `soli update 3.2.0`: that release of soli, not a package
                // (a package name never reads as a version).
                options.command = match name {
                    None => Command::SelfUpdate { version: None },
                    Some(arg) if crate::cli::commands::looks_like_version(&arg) => {
                        Command::SelfUpdate { version: Some(arg) }
                    }
                    Some(arg) => Command::Update { name: Some(arg) },
                };
                return options;
            }
            "--no-type-check" => options.no_type_check = true,
            "--vm" => options.engine = solilang::Engine::Vm,
            "--tree" => {
                solilang::note_tree_engine_removed("--tree");
                options.engine = solilang::Engine::Vm
            }
            // Native kernels are process-wide: no option to carry around.
            "--no-native" => solilang::native::set_enabled(false),
            "lsp" => {
                options.command = Command::Lsp;
                return options;
            }
            "dap" => {
                options.command = Command::Dap;
                return options;
            }
            "lint" => {
                i += 1;
                let mut paths: Vec<String> = Vec::new();
                let mut json = false;
                let mut frames = false;
                while i < args.len() {
                    match args[i].as_str() {
                        "--frames" => frames = true,
                        "--format" | "--format=json" | "--format=text" => {
                            json = parse_output_format(&args, &mut i, "lint");
                        }
                        s if !s.starts_with('-') => paths.push(args[i].clone()),
                        other => {
                            eprintln!("Unknown option for lint: {}", other);
                            print_usage();
                            process::exit(64);
                        }
                    }
                    i += 1;
                }
                options.command = Command::Lint {
                    paths,
                    json,
                    frames,
                };
                return options;
            }
            "check" => {
                i += 1;
                let mut paths: Vec<String> = Vec::new();
                let mut json = false;
                let mut level = None;
                let mut views = true;
                while i < args.len() {
                    match args[i].as_str() {
                        "--format" | "--format=json" | "--format=text" => {
                            json = parse_output_format(&args, &mut i, "check");
                        }
                        "--no-views" => views = false,
                        arg if arg == "--level" || arg.starts_with("--level=") => {
                            let value = match arg.strip_prefix("--level=") {
                                Some(value) => value.to_string(),
                                None => {
                                    i += 1;
                                    args.get(i).cloned().unwrap_or_default()
                                }
                            };
                            let Some(parsed) = solilang::check::Level::parse(&value) else {
                                eprintln!(
                                    "soli check: --level takes off, loose, standard or strict (got '{value}')"
                                );
                                process::exit(64);
                            };
                            level = Some(parsed);
                        }
                        s if !s.starts_with('-') => paths.push(args[i].clone()),
                        other => {
                            eprintln!("Unknown option for check: {}", other);
                            print_usage();
                            process::exit(64);
                        }
                    }
                    i += 1;
                }
                options.command = Command::Check {
                    paths,
                    json,
                    level,
                    views,
                };
                return options;
            }
            "explain" => {
                let query = args.get(i + 1).cloned();
                if args.len() > i + 2 {
                    eprintln!("Usage: soli explain [code or lint rule]");
                    process::exit(64);
                }
                options.command = Command::Explain { query };
                return options;
            }
            "fmt" => {
                i += 1;
                let mut paths: Vec<String> = Vec::new();
                let mut check = false;
                let mut stdin = false;
                let mut migrate_raw_strings = false;
                while i < args.len() {
                    match args[i].as_str() {
                        "--check" => check = true,
                        "--stdin" => stdin = true,
                        "--migrate-raw-strings" => migrate_raw_strings = true,
                        "--help" | "-h" => {
                            println!(
                                "Usage: soli fmt [paths...] [--check] [--stdin] [--migrate-raw-strings]\n\n\
                                 Format .sl files in place (the current directory when no path is given).\n\n\
                                 Options:\n  \
                                   --check                exit 1 if a file would change; write nothing\n  \
                                   --stdin                read source on stdin, print it formatted\n  \
                                   --migrate-raw-strings  rewrite the removed [[ … ]] raw strings"
                            );
                            process::exit(0);
                        }
                        s if !s.starts_with('-') => paths.push(args[i].clone()),
                        other => {
                            eprintln!("Unknown option for fmt: {}", other);
                            print_usage();
                            process::exit(64);
                        }
                    }
                    i += 1;
                }
                options.command = Command::Fmt {
                    paths,
                    check,
                    stdin,
                    migrate_raw_strings,
                };
                return options;
            }
            "cloud" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("cloud requires a subcommand: deploy, rollback, or releases");
                    print_usage();
                    process::exit(64);
                }
                let action = match args[i].as_str() {
                    "deploy" => CloudAction::Deploy,
                    "rollback" => CloudAction::Rollback { to: None },
                    "releases" | "list" => CloudAction::Releases,
                    other => {
                        eprintln!("Unknown cloud subcommand: {other}");
                        print_usage();
                        process::exit(64);
                    }
                };
                i += 1;

                let mut folder = ".".to_string();
                let mut app: Option<String> = None;
                let mut server: Option<String> = None;
                let mut domains: Vec<String> = Vec::new();
                let mut dry_run = false;
                let mut to: Option<String> = None;

                while i < args.len() {
                    let need = |i: usize, flag: &str| -> String {
                        if i >= args.len() {
                            eprintln!("{flag} requires a value");
                            print_usage();
                            process::exit(64);
                        }
                        args[i].clone()
                    };
                    match args[i].as_str() {
                        "--app" => {
                            i += 1;
                            app = Some(need(i, "--app"));
                        }
                        "--server" | "-s" => {
                            i += 1;
                            server = Some(need(i, "--server"));
                        }
                        "--domain" | "-d" => {
                            i += 1;
                            domains.push(need(i, "--domain"));
                        }
                        "--to" => {
                            i += 1;
                            to = Some(need(i, "--to"));
                        }
                        "--dry-run" | "-n" => dry_run = true,
                        "--folder" | "-f" => {
                            i += 1;
                            folder = need(i, "--folder");
                        }
                        other if !other.starts_with('-') => folder = other.to_string(),
                        other => {
                            eprintln!("Unknown option for cloud: {other}");
                            print_usage();
                            process::exit(64);
                        }
                    }
                    i += 1;
                }

                let action = match action {
                    CloudAction::Rollback { .. } => CloudAction::Rollback { to },
                    other => other,
                };
                options.command = Command::Cloud {
                    action,
                    folder,
                    app,
                    server,
                    domains,
                    dry_run,
                };
                return options;
            }
            "deploy" => {
                i += 1;
                let mut folder: Option<String> = None;
                while i < args.len() {
                    if args[i] == "--folder" || args[i] == "-f" {
                        i += 1;
                        if i >= args.len() {
                            eprintln!("--folder requires a path");
                            print_usage();
                            process::exit(64);
                        }
                        folder = Some(args[i].clone());
                    } else {
                        eprintln!("Unknown option for deploy: {}", args[i]);
                        print_usage();
                        process::exit(64);
                    }
                    i += 1;
                }
                options.command = Command::Deploy { folder };
                return options;
            }
            "env" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("env requires a subcommand: up, down, list, or url");
                    print_usage();
                    process::exit(64);
                }
                let subcommand = args[i].clone();
                i += 1;

                let mut folder = ".".to_string();
                let mut branch: Option<String> = None;
                let mut server: Option<String> = None;
                let mut proxy_url: Option<String> = None;
                let mut no_seed = false;
                let mut keep_data = false;

                while i < args.len() {
                    match args[i].as_str() {
                        "--branch" | "-b" => {
                            i += 1;
                            if i >= args.len() {
                                eprintln!("--branch requires a branch name");
                                process::exit(64);
                            }
                            branch = Some(args[i].clone());
                        }
                        "--folder" | "-f" => {
                            i += 1;
                            if i >= args.len() {
                                eprintln!("--folder requires a path");
                                process::exit(64);
                            }
                            folder = args[i].clone();
                        }
                        "--server" => {
                            i += 1;
                            if i >= args.len() {
                                eprintln!("--server requires a server name");
                                process::exit(64);
                            }
                            server = Some(args[i].clone());
                        }
                        "--proxy-url" => {
                            i += 1;
                            if i >= args.len() {
                                eprintln!("--proxy-url requires a URL");
                                process::exit(64);
                            }
                            proxy_url = Some(args[i].clone());
                        }
                        "--no-seed" => no_seed = true,
                        "--keep-data" => keep_data = true,
                        other if other.starts_with('-') => {
                            eprintln!("Unknown option for env: {}", other);
                            print_usage();
                            process::exit(64);
                        }
                        // A bare word is the branch for up/down/url, since
                        // `soli env down feat/cart` is the natural phrasing.
                        other => {
                            if branch.is_none() && subcommand != "list" {
                                branch = Some(other.to_string());
                            } else {
                                folder = other.to_string();
                            }
                        }
                    }
                    i += 1;
                }

                let action = match subcommand.as_str() {
                    "up" => EnvAction::Up { branch, no_seed },
                    "down" | "rm" => EnvAction::Down { branch, keep_data },
                    "list" | "ls" => EnvAction::List,
                    "url" => EnvAction::Url { branch },
                    other => {
                        eprintln!("Unknown env subcommand: {}", other);
                        eprintln!("Expected one of: up, down, list, url");
                        process::exit(64);
                    }
                };

                options.command = Command::Env {
                    action,
                    folder,
                    server,
                    proxy_url,
                };
                return options;
            }
            "engine" => {
                i += 1;
                if i >= args.len() {
                    eprintln!(
                        "engine command requires an action (create, db:migrate, db:rollback)"
                    );
                    print_usage();
                    process::exit(64);
                }
                let action = match args[i].as_str() {
                    "create" => {
                        i += 1;
                        if i >= args.len() {
                            eprintln!("engine create requires an engine name");
                            print_usage();
                            process::exit(64);
                        }
                        EngineAction::Create {
                            name: args[i].clone(),
                        }
                    }
                    "db:migrate" => {
                        i += 1;
                        let engine_name = if i < args.len() && !args[i].starts_with('-') {
                            Some(args[i].clone())
                        } else {
                            None
                        };
                        EngineAction::DbMigrate { engine_name }
                    }
                    "db:rollback" => {
                        i += 1;
                        let engine_name = if i < args.len() && !args[i].starts_with('-') {
                            Some(args[i].clone())
                        } else {
                            None
                        };
                        EngineAction::DbRollback { engine_name }
                    }
                    _ => {
                        eprintln!(
                            "Unknown engine action: {} (valid: create, db:migrate, db:rollback)",
                            args[i]
                        );
                        print_usage();
                        process::exit(64);
                    }
                };
                options.command = Command::Engine { action };
                return options;
            }
            "test" => {
                i += 1;
                let mut paths: Vec<String> = Vec::new();
                let mut affected = false;
                let mut base = None;
                let mut dry_run = false;
                let mut json = false;
                let mut explain = false;
                let mut jobs: Option<usize> = None;
                let mut coverage_formats: Vec<String> = vec!["console".to_string()];
                let mut coverage_min: Option<f64> = None;
                let percentage = |s: &str| {
                    s.parse::<f64>()
                        .ok()
                        .filter(|n| (0.0..=100.0).contains(n))
                        .unwrap_or_else(|| {
                            eprintln!("Invalid coverage percentage: {s} (expected 0 to 100)");
                            process::exit(64);
                        })
                };
                let mut no_coverage = false;
                let mut show_uncovered = false;
                let mut fail_on_n1 = false;
                let mut performance = solilang::performance::Options::default();
                let mut browser = false;
                let mut browser_options =
                    solilang::interpreter::builtins::browser::BrowserOptions::default();
                let mut headed = false;
                let mut filter: Option<String> = None;
                let mut fail_fast = false;
                let mut require_assertions = false;
                let mut strict: Option<bool> = None;
                let mut engine = TestEngine::Vm;
                let mut known_failures: Option<String> = None;
                let mut max_pending: Option<usize> = None;
                let mut watch = false;
                let mut reporters: Vec<String> = Vec::new();
                let mut report_dir: Option<String> = None;
                let mut only: Vec<String> = Vec::new();
                while i < args.len() {
                    if args[i].starts_with("--profile") {
                        parse_profile_flag(&args, &mut i, &mut options.profile);
                        i += 1;
                        continue;
                    }
                    if args[i].starts_with('-') {
                        // Support `--coverage=html`, `--coverage=json,xml`,
                        // `--coverage=html --coverage=json`, etc. Any non-empty
                        // value implies --coverage.
                        if let Some(rest) = args[i].strip_prefix("--coverage=") {
                            no_coverage = false;
                            for fmt in rest.split(',') {
                                let fmt = fmt.trim();
                                if fmt.is_empty() {
                                    continue;
                                }
                                let normalized = fmt.to_ascii_lowercase();
                                if !matches!(
                                    normalized.as_str(),
                                    "console" | "html" | "json" | "xml"
                                ) {
                                    eprintln!(
                                        "Unknown --coverage format '{}'. Valid: console, html, json, xml",
                                        fmt
                                    );
                                    process::exit(64);
                                }
                                if !coverage_formats.iter().any(|f| f == &normalized) {
                                    coverage_formats.push(normalized);
                                }
                            }
                            i += 1;
                            continue;
                        }
                        // `--reporter=html,junit`: what the run also writes,
                        // in `--report-dir` (default `tmp/test-report`).
                        if let Some(rest) = args[i].strip_prefix("--reporter=") {
                            for format in rest.split(',').map(str::trim).filter(|f| !f.is_empty()) {
                                let format = match format.to_ascii_lowercase().as_str() {
                                    "md" => "markdown".to_string(),
                                    "xml" => "junit".to_string(),
                                    other => other.to_string(),
                                };
                                if !solilang::interpreter::builtins::test_report::FORMATS
                                    .contains(&format.as_str())
                                {
                                    eprintln!(
                                        "Unknown --reporter format '{}'. Valid: html, markdown, junit, json",
                                        format
                                    );
                                    process::exit(64);
                                }
                                if !reporters.contains(&format) {
                                    reporters.push(format);
                                }
                            }
                            i += 1;
                            continue;
                        }
                        if let Some(rest) = args[i].strip_prefix("--report-dir=") {
                            report_dir = Some(rest.to_string());
                            i += 1;
                            continue;
                        }
                        if let Some(rest) = args[i].strip_prefix("--jobs=") {
                            jobs = Some(rest.parse().unwrap_or_else(|_| {
                                eprintln!("Invalid jobs number: {}", rest);
                                process::exit(64);
                            }));
                            i += 1;
                            continue;
                        }
                        if let Some(rest) = args[i].strip_prefix("--max-pending=") {
                            max_pending = Some(rest.parse().unwrap_or_else(|_| {
                                eprintln!("Invalid --max-pending number: {}", rest);
                                process::exit(64);
                            }));
                            i += 1;
                            continue;
                        }
                        if let Some(rest) = args[i].strip_prefix("--coverage-min=") {
                            coverage_min = Some(percentage(rest));
                            i += 1;
                            continue;
                        }
                        match args[i].as_str() {
                            "--jobs" => {
                                i += 1;
                                if i >= args.len() {
                                    eprintln!("--jobs requires a number");
                                    print_usage();
                                    process::exit(64);
                                }
                                jobs = Some(args[i].parse().unwrap_or_else(|_| {
                                    eprintln!("Invalid jobs number: {}", args[i]);
                                    process::exit(64);
                                }));
                            }
                            "--coverage" => {
                                no_coverage = false;
                                if !coverage_formats.iter().any(|f| f == "console") {
                                    coverage_formats.push("console".to_string());
                                }
                            }
                            "--affected" => affected = true,
                            flag if flag == "--base" || flag.starts_with("--base=") => {
                                let value = if flag == "--base" {
                                    i += 1;
                                    args.get(i).map(String::as_str)
                                } else {
                                    flag.strip_prefix("--base=")
                                };
                                let Some(value) = value.filter(|v| {
                                    base.is_none() && !v.is_empty() && !v.starts_with('-')
                                }) else {
                                    eprintln!("--base requires a single Git revision");
                                    process::exit(64);
                                };
                                base = Some(value.to_owned());
                            }
                            "--dry-run" => dry_run = true,
                            "--json" => json = true,
                            "--explain" => explain = true,
                            "--no-coverage" => {
                                no_coverage = true;
                            }
                            "--show-uncovered" => {
                                show_uncovered = true;
                            }
                            "--performance" => performance.summary = true,
                            "--fail-on-overfetch" => performance.fail_overfetch = true,
                            "--fail-on-performance-budget" => performance.fail_budget = true,
                            "--performance-report=json" => performance.json = true,
                            "--fail-on-n1" => {
                                fail_on_n1 = true;
                            }
                            "--fail-fast" => {
                                fail_fast = true;
                            }
                            "--require-assertions" => {
                                require_assertions = true;
                            }
                            "--strict" => {
                                strict = Some(true);
                            }
                            "--no-strict" => {
                                strict = Some(false);
                            }
                            "--max-pending" => {
                                i += 1;
                                let Some(value) = args.get(i) else {
                                    eprintln!("--max-pending requires a number");
                                    print_usage();
                                    process::exit(64);
                                };
                                max_pending = Some(value.parse().unwrap_or_else(|_| {
                                    eprintln!("Invalid --max-pending number: {}", value);
                                    process::exit(64);
                                }));
                            }
                            "--known-failures" => {
                                i += 1;
                                let Some(path) = args.get(i) else {
                                    eprintln!("--known-failures requires a file");
                                    process::exit(64);
                                };
                                known_failures = Some(path.clone());
                            }
                            "--engine" => {
                                i += 1;
                                engine = match args.get(i).map(String::as_str) {
                                    Some("tree") => {
                                        solilang::note_tree_engine_removed("--engine tree");
                                        TestEngine::Vm
                                    }
                                    Some("vm") => TestEngine::Vm,
                                    other => {
                                        eprintln!(
                                            "--engine takes vm (got '{}')",
                                            other.unwrap_or_default()
                                        );
                                        process::exit(64);
                                    }
                                };
                            }
                            "--watch" | "-w" => {
                                watch = true;
                            }
                            "--filter" | "-n" => {
                                i += 1;
                                if i >= args.len() {
                                    eprintln!("--filter requires text to match");
                                    print_usage();
                                    process::exit(64);
                                }
                                filter = Some(args[i].clone());
                            }
                            "--only" => {
                                i += 1;
                                if i >= args.len() {
                                    eprintln!(
                                        "--only requires a test's path: \"Feature › Scenario\""
                                    );
                                    print_usage();
                                    process::exit(64);
                                }
                                only.push(args[i].clone());
                            }
                            flag if flag.starts_with("--codegen=") => {
                                if args.iter().any(|a| a == "--dry-run") {
                                    eprintln!("--dry-run cannot be combined with --codegen");
                                    process::exit(64);
                                }
                                let chrome =
                                    solilang::platform::browser::find_chrome().unwrap_or_default();
                                let script=concat!(include_str!("../interpreter/builtins/browser/codegen.cjs"),
                                    "\nmain().catch(e=>{ console.error(e.message); process.exitCode=1 })");
                                let result = std::process::Command::new("node")
                                    .args(["-e", script, "--", &flag["--codegen=".len()..]])
                                    .arg(chrome)
                                    .status();
                                match result {
                                    Ok(status) => process::exit(status.code().unwrap_or(1)),
                                    Err(error) => {
                                        eprintln!("Recording needs Node and Playwright: {error}");
                                        process::exit(1);
                                    }
                                }
                            }
                            flag if flag.starts_with("--browser=") => {
                                browser = true;
                                browser_options.engine =
                                    Some(flag["--browser=".len()..].to_string());
                            }
                            "--trace" => {
                                browser = true;
                                browser_options.trace = true;
                            }
                            "--video" => {
                                browser = true;
                                browser_options.video = true;
                            }
                            "--update-snapshots" => {
                                browser = true;
                                browser_options.update_snapshots = true;
                            }
                            "--browser" => {
                                browser = true;
                            }
                            "--headed" => {
                                // Showing the window is only meaningful if a
                                // browser is running at all, so asking for one
                                // implies the other.
                                headed = true;
                                browser = true;
                            }
                            "--coverage-min" => {
                                i += 1;
                                if i >= args.len() {
                                    eprintln!("--coverage-min requires a percentage");
                                    print_usage();
                                    process::exit(64);
                                }
                                coverage_min = Some(percentage(&args[i]));
                            }
                            _ => {
                                eprintln!("Unknown option for test: {}", args[i]);
                                print_usage();
                                process::exit(64);
                            }
                        }
                    } else {
                        paths.push(args[i].clone());
                    }
                    i += 1;
                }
                if json && !dry_run {
                    eprintln!("soli test --json requires --dry-run");
                    process::exit(64);
                }
                if dry_run && (!affected || watch || options.profile.is_some()) {
                    eprintln!("--dry-run requires --affected and cannot be combined with --watch or --profile");
                    process::exit(64);
                }
                if browser && !dry_run {
                    if let Err(e) =
                        solilang::interpreter::builtins::browser::configure(browser_options)
                    {
                        eprintln!("{e}");
                        process::exit(64);
                    }
                }
                if base.is_some() && !affected {
                    eprintln!("--base requires --affected");
                    process::exit(64);
                }
                if explain && !affected {
                    eprintln!("--explain requires --affected");
                    process::exit(64);
                }
                if affected && (!paths.is_empty() || filter.is_some() || !only.is_empty()) {
                    eprintln!("--affected cannot be combined with paths, --filter or --only");
                    process::exit(64);
                }
                if no_coverage && coverage_min.is_some() {
                    eprintln!("--coverage-min requires coverage; remove --no-coverage");
                    process::exit(64);
                }
                options.command = Command::Test {
                    paths,
                    selection: if dry_run {
                        TestSelection::Preview {
                            base,
                            json,
                            explain,
                        }
                    } else if affected {
                        TestSelection::Affected { base, explain }
                    } else {
                        TestSelection::Default
                    },
                    jobs,
                    coverage_formats: if no_coverage {
                        vec![]
                    } else {
                        coverage_formats
                    },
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
                };
                return options;
            }
            "eui" => {
                i += 1;
                let mut url: Option<String> = None;
                let mut allow: Vec<String> = Vec::new();
                while i < args.len() {
                    match args[i].as_str() {
                        "--allow" => {
                            i += 1;
                            let list = args.get(i).cloned().unwrap_or_else(|| {
                                eprintln!("--allow requires a value, e.g. --allow clipboard.read");
                                process::exit(64);
                            });
                            allow.extend(
                                list.split(',')
                                    .map(str::trim)
                                    .filter(|c| !c.is_empty())
                                    .map(String::from),
                            );
                        }
                        other if other.starts_with('-') => {
                            eprintln!("Unknown option '{}' for soli eui", other);
                            process::exit(64);
                        }
                        other => {
                            if url.is_some() {
                                eprintln!("Unexpected argument '{}'", other);
                                process::exit(64);
                            }
                            url = Some(other.to_string());
                        }
                    }
                    i += 1;
                }
                let Some(url) = url else {
                    eprintln!("Usage: soli eui <wss://host/_eui/session/app> [--allow cap,cap]");
                    process::exit(64);
                };
                options.command = Command::EuiOpen { url, allow };
                return options;
            }
            "edge" => {
                i += 1;
                let usage = "Usage: soli edge build [folder] [--out DIR] [--runtime DIR] \
                             [--sql postgres|none] [--pdf]\n       \
                             soli edge dev [folder] [--port N] [--runtime DIR] [--sql postgres|none] \
                             [--pdf]";
                let sub = args.get(i).cloned().unwrap_or_default();
                if sub != "build" && sub != "dev" {
                    eprintln!("{usage}");
                    process::exit(64);
                }
                i += 1;
                let mut folder: Option<String> = None;
                let mut out = None;
                let mut runtime = None;
                let mut sql = None;
                let mut pdf = false;
                let mut port: u16 = 8787;
                while i < args.len() {
                    match args[i].as_str() {
                        // soli-proxy appends `--dev` to every `soli …` start
                        // script; `edge dev` is a dev server already.
                        "--dev" if sub == "dev" => {}
                        "--pdf" => pdf = true,
                        "--port" | "-p" if sub == "dev" => {
                            i += 1;
                            port = match args.get(i).and_then(|p| p.parse().ok()) {
                                Some(p) => p,
                                None => {
                                    eprintln!("--port requires a port number");
                                    process::exit(64);
                                }
                            };
                        }
                        flag @ ("--out" | "-o" | "--runtime" | "--sql") => {
                            i += 1;
                            let Some(value) = args.get(i).cloned() else {
                                eprintln!("{flag} requires a value");
                                process::exit(64);
                            };
                            match flag {
                                "--runtime" => runtime = Some(value),
                                "--sql" => sql = Some(value),
                                _ => out = Some(value),
                            }
                        }
                        other if other.starts_with('-') => {
                            eprintln!("Unknown option '{other}' for edge {sub}\n{usage}");
                            process::exit(64);
                        }
                        other if folder.is_none() => folder = Some(other.to_string()),
                        other => {
                            eprintln!("Unexpected argument '{other}'\n{usage}");
                            process::exit(64);
                        }
                    }
                    i += 1;
                }
                let folder = folder.unwrap_or_else(|| ".".to_string());
                if sub == "dev" {
                    if out.is_some() {
                        eprintln!("soli edge dev always builds into <folder>/dist/edge\n{usage}");
                        process::exit(64);
                    }
                    options.command = Command::EdgeDev {
                        folder,
                        port,
                        runtime,
                        sql,
                        pdf,
                    };
                    return options;
                }
                options.command = Command::EdgeBuild {
                    folder,
                    out,
                    runtime,
                    sql,
                    pdf,
                };
                return options;
            }
            "mobile" => {
                i += 1;
                let usage = "Usage: soli mobile build <android|ios> [folder] [options]\n       \
                             soli mobile publish <file.apk|file.ipa> | --latest <android|ios> [options]";
                let sub = args.get(i).cloned().unwrap_or_default();
                i += 1;
                let take_value = |i: &mut usize, flag: &str| -> String {
                    *i += 1;
                    args.get(*i).cloned().unwrap_or_else(|| {
                        eprintln!("{} requires a value", flag);
                        process::exit(64);
                    })
                };
                match sub.as_str() {
                    "build" => {
                        let Some(platform) = args.get(i).cloned().filter(|p| !p.starts_with('-'))
                        else {
                            eprintln!("{usage}");
                            process::exit(64);
                        };
                        i += 1;
                        let mut folder: Option<String> = None;
                        let mut fcm = None;
                        let mut build_number = None;
                        let mut out = None;
                        let mut keystore = None;
                        let mut export = "ad-hoc".to_string();
                        let mut team_id = None;
                        let mut publish = false;
                        let mut notes = None;
                        let mut url = None;
                        while i < args.len() {
                            match args[i].as_str() {
                                "--fcm" => fcm = Some(true),
                                "--build-number" => {
                                    build_number = Some(take_value(&mut i, "--build-number"))
                                }
                                "--out" | "-o" => out = Some(take_value(&mut i, "--out")),
                                "--keystore" => keystore = Some(take_value(&mut i, "--keystore")),
                                "--export" => export = take_value(&mut i, "--export"),
                                "--team-id" => team_id = Some(take_value(&mut i, "--team-id")),
                                "--publish" => publish = true,
                                "--notes" => notes = Some(take_value(&mut i, "--notes")),
                                "--url" => url = Some(take_value(&mut i, "--url")),
                                other if other.starts_with('-') => {
                                    eprintln!("Unknown option '{}' for mobile build", other);
                                    process::exit(64);
                                }
                                other if folder.is_none() => folder = Some(other.to_string()),
                                other => {
                                    eprintln!("Unexpected argument '{}'", other);
                                    process::exit(64);
                                }
                            }
                            i += 1;
                        }
                        options.command = Command::MobileBuild {
                            platform,
                            folder: folder.unwrap_or_else(|| ".".to_string()),
                            fcm,
                            build_number,
                            out,
                            keystore,
                            export,
                            team_id,
                            publish,
                            notes,
                            url,
                        };
                    }
                    "publish" => {
                        let mut file = None;
                        let mut latest = None;
                        let mut folder = ".".to_string();
                        let mut notes = None;
                        let mut url = None;
                        while i < args.len() {
                            match args[i].as_str() {
                                "--latest" => latest = Some(take_value(&mut i, "--latest")),
                                "--folder" | "--app" => folder = take_value(&mut i, "--folder"),
                                "--notes" => notes = Some(take_value(&mut i, "--notes")),
                                "--url" => url = Some(take_value(&mut i, "--url")),
                                "--token" => {
                                    eprintln!(
                                        "--token is not accepted (it would show in `ps` and CI \
                                         logs): set SOLI_MOBILE_TOKEN instead"
                                    );
                                    process::exit(64);
                                }
                                other if other.starts_with('-') => {
                                    eprintln!("Unknown option '{}' for mobile publish", other);
                                    process::exit(64);
                                }
                                other if file.is_none() => file = Some(other.to_string()),
                                other => {
                                    eprintln!("Unexpected argument '{}'", other);
                                    process::exit(64);
                                }
                            }
                            i += 1;
                        }
                        if file.is_none() == latest.is_none() {
                            eprintln!("{usage}");
                            process::exit(64);
                        }
                        options.command = Command::MobilePublish {
                            file,
                            latest,
                            folder,
                            notes,
                            url,
                        };
                    }
                    _ => {
                        eprintln!("{usage}");
                        process::exit(64);
                    }
                }
                return options;
            }
            "desktop" => {
                i += 1;
                match args.get(i).map(|s| s.as_str()) {
                    Some("build") => i += 1,
                    Some("register-protocol") | Some("register") => {
                        i += 1;
                        let mut exe: Option<String> = None;
                        let mut scheme: Option<String> = None;
                        let mut app_name = "Soli App".to_string();
                        while i < args.len() {
                            match args[i].as_str() {
                                "--exe" | "--binary" => {
                                    i += 1;
                                    exe = args.get(i).cloned();
                                }
                                "--scheme" => {
                                    i += 1;
                                    scheme = args.get(i).cloned();
                                }
                                "--name" => {
                                    i += 1;
                                    if let Some(n) = args.get(i) {
                                        app_name = n.clone();
                                    }
                                }
                                other if other.starts_with('-') => {
                                    eprintln!(
                                        "Unknown option '{}' for desktop register-protocol",
                                        other
                                    );
                                    process::exit(64);
                                }
                                other => {
                                    if exe.is_none() {
                                        exe = Some(other.to_string());
                                    } else {
                                        eprintln!("Unexpected argument '{}'", other);
                                        process::exit(64);
                                    }
                                }
                            }
                            i += 1;
                        }
                        let Some(exe) = exe else {
                            eprintln!(
                                "Usage: soli desktop register-protocol --exe <path> --scheme <scheme> [--name Name]"
                            );
                            process::exit(64);
                        };
                        let Some(scheme) = scheme else {
                            eprintln!("desktop register-protocol requires --scheme <scheme>");
                            process::exit(64);
                        };
                        options.command = Command::DesktopRegisterProtocol {
                            exe,
                            scheme,
                            app_name,
                        };
                        return options;
                    }
                    Some(other) => {
                        eprintln!(
                            "Unknown desktop subcommand '{}' — expected 'build' or 'register-protocol'",
                            other
                        );
                        process::exit(64);
                    }
                    None => {
                        eprintln!(
                            "Usage: soli desktop build <folder> --app-id <id> [--window native|browser] [--frameless] [--dmg]\n       soli desktop register-protocol --exe <path> --scheme <scheme>"
                        );
                        process::exit(64);
                    }
                }

                let mut folder: Option<String> = None;
                let mut app_id: Option<String> = None;
                let mut app_name: Option<String> = None;
                let mut output: Option<String> = None;
                let mut db_binary: Option<String> = None;
                let mut db_version: Option<String> = None;
                let mut seed: Option<String> = None;
                let mut protect = false;
                let mut target: Option<String> = None;
                let mut update_url: Option<String> = None;
                let mut update_key: Option<String> = None;
                let mut eui: Option<String> = None;
                let mut no_db = false;
                let mut db_url: Option<String> = None;
                let mut window = None;
                let mut dmg = false;
                let mut frameless = false;

                // Same positional-anywhere convention as `soli build`.
                while i < args.len() {
                    let take_value = |i: &mut usize, flag: &str| -> String {
                        *i += 1;
                        args.get(*i).cloned().unwrap_or_else(|| {
                            eprintln!("{} requires a value", flag);
                            process::exit(64);
                        })
                    };
                    match args[i].as_str() {
                        "--app-id" => app_id = Some(take_value(&mut i, "--app-id")),
                        "--name" => app_name = Some(take_value(&mut i, "--name")),
                        "--output" | "-o" => output = Some(take_value(&mut i, "--output")),
                        "--solidb" => db_binary = Some(take_value(&mut i, "--solidb")),
                        "--solidb-version" => {
                            db_version = Some(take_value(&mut i, "--solidb-version"))
                        }
                        "--seed" => seed = Some(take_value(&mut i, "--seed")),
                        "--target" => target = Some(take_value(&mut i, "--target")),
                        "--update-url" => update_url = Some(take_value(&mut i, "--update-url")),
                        "--update-key" => update_key = Some(take_value(&mut i, "--update-key")),
                        "--eui" => eui = Some(take_value(&mut i, "--eui")),
                        "--no-db" => no_db = true,
                        "--db-url" => db_url = Some(take_value(&mut i, "--db-url")),
                        "--window" => {
                            let kind = take_value(&mut i, "--window");
                            window = solilang::desktop::window::Window::parse(&kind);
                            if window.is_none() {
                                eprintln!("--window is native or browser, not '{}'", kind);
                                process::exit(64);
                            }
                        }
                        "--dmg" => dmg = true,
                        "--frameless" => frameless = true,
                        "--protect" => protect = true,
                        other if other.starts_with('-') => {
                            eprintln!("Unknown option '{}' for desktop build", other);
                            process::exit(64);
                        }
                        other => {
                            if folder.is_none() {
                                folder = Some(other.to_string());
                            } else {
                                eprintln!("Unexpected argument '{}'", other);
                                process::exit(64);
                            }
                        }
                    }
                    i += 1;
                }

                let Some(app_id) = app_id else {
                    eprintln!("desktop build requires --app-id <reverse.dns.id>");
                    process::exit(64);
                };
                options.command = Command::DesktopBuild {
                    folder: folder.unwrap_or_else(|| ".".to_string()),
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
                };
                return options;
            }
            "build" => {
                i += 1;
                // The folder is positional but may appear in any position
                // relative to the flags (`soli build --protect app` and
                // `soli build app --protect` both work). Collect the first
                // non-flag token as the folder.
                let mut folder: Option<String> = None;
                let mut output = None;
                let mut standalone = false;
                let mut encrypt = false;
                let mut protect = false;
                let mut target: Option<String> = None;
                let mut update_url: Option<String> = None;
                let mut update_key: Option<String> = None;
                // Only for a script (`soli build tool.sl`).
                let mut script_engine: Option<&'static str> = None;
                let mut script_no_type_check = false;
                let mut script_thin = false;
                while i < args.len() {
                    match args[i].as_str() {
                        "--vm" => script_engine = Some("vm"),
                        "--tree" => {
                            solilang::note_tree_engine_removed("--tree");
                            script_engine = Some("vm")
                        }
                        "--no-type-check" => script_no_type_check = true,
                        "--thin" => script_thin = true,
                        "--output" | "-o" => {
                            i += 1;
                            if i >= args.len() {
                                eprintln!("--output requires a path");
                                print_usage();
                                process::exit(64);
                            }
                            output = Some(args[i].clone());
                        }
                        "--standalone" => {
                            standalone = true;
                        }
                        "--target" => {
                            i += 1;
                            if i >= args.len() {
                                eprintln!(
                                    "--target requires a platform (linux-amd64, linux-arm64, darwin-amd64, darwin-arm64, windows-amd64)"
                                );
                                print_usage();
                                process::exit(64);
                            }
                            target = Some(args[i].clone());
                        }
                        "--encrypt" => {
                            encrypt = true;
                        }
                        "--protect" => {
                            protect = true;
                            encrypt = true;
                        }
                        "--update-url" => {
                            i += 1;
                            if i >= args.len() {
                                eprintln!("--update-url requires a URL");
                                process::exit(64);
                            }
                            update_url = Some(args[i].clone());
                        }
                        "--update-key" => {
                            i += 1;
                            if i >= args.len() {
                                eprintln!("--update-key requires a base64 public key");
                                process::exit(64);
                            }
                            update_key = Some(args[i].clone());
                        }
                        other if other.starts_with('-') => {
                            eprintln!("Unknown option for build: {}", other);
                            print_usage();
                            process::exit(64);
                        }
                        other => {
                            if folder.is_some() {
                                eprintln!(
                                    "build takes a single folder argument (got an extra '{}')",
                                    other
                                );
                                print_usage();
                                process::exit(64);
                            }
                            folder = Some(other.to_string());
                        }
                    }
                    i += 1;
                }
                let folder = folder.unwrap_or_else(|| {
                    eprintln!("build command requires a folder argument");
                    print_usage();
                    process::exit(64);
                });
                // A script builds an executable that runs it, not an app bundle.
                if folder.ends_with(".sl") {
                    let refused = [
                        (encrypt && !protect, "--encrypt"),
                        (protect, "--protect"),
                        (
                            update_url.is_some() || update_key.is_some(),
                            "--update-url / --update-key",
                        ),
                    ];
                    if let Some((_, flag)) = refused.iter().find(|(set, _)| *set) {
                        eprintln!("{flag} applies to app bundles, not to a script executable");
                        process::exit(64);
                    }
                    if script_thin && target.is_some() {
                        eprintln!(
                            "--thin embeds no runtime, so there is no platform to target: drop --target"
                        );
                        process::exit(64);
                    }
                    options.command = Command::BuildScript {
                        thin: script_thin,
                        script: folder,
                        output,
                        target,
                        engine: script_engine.unwrap_or("auto").to_string(),
                        type_check: !script_no_type_check,
                    };
                    return options;
                }
                if script_engine.is_some() || script_no_type_check || script_thin {
                    eprintln!(
                        "--vm, --tree, --no-type-check and --thin apply to a script build: soli build tool.sl"
                    );
                    process::exit(64);
                }
                if target.is_some() && !standalone {
                    eprintln!("--target only applies to --standalone builds");
                    print_usage();
                    process::exit(64);
                }
                if (update_url.is_some() || update_key.is_some()) && !standalone {
                    eprintln!("--update-url / --update-key only apply to --standalone builds");
                    process::exit(64);
                }
                options.command = Command::Build {
                    folder,
                    output,
                    standalone,
                    encrypt,
                    protect,
                    target,
                    update_url,
                    update_key,
                };
                return options;
            }
            "--help" | "-h" => {
                print_usage();
                process::exit(0);
            }
            "--version" | "-v" => {
                println!("Soli {}", VERSION);
                if args.get(i + 1).is_some_and(|s| s == "--verbose") {
                    println!(
                        "commit: {}\ntree: {}\nsource-sha256: {}",
                        env!("SOLI_REVISION"),
                        env!("SOLI_TREE"),
                        env!("SOLI_SOURCE_SHA256")
                    );
                    println!(
                        "profile: {} (opt-level {}, debug {})\ntarget: {}\nfeatures: {}",
                        env!("SOLI_PROFILE"),
                        env!("SOLI_OPT_LEVEL"),
                        env!("SOLI_DEBUG"),
                        env!("SOLI_TARGET"),
                        env!("SOLI_FEATURES")
                    );
                }
                process::exit(0);
            }
            "-e" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("-e requires a code argument");
                    print_usage();
                    process::exit(64);
                }
                options.command = Command::Eval {
                    code: args[i].clone(),
                };
            }
            // `soli script.sl -- a b`: everything after `--` belongs to the
            // script, which reads it as `System.argv`.
            "--" if matches!(options.command, Command::Run { .. } | Command::Eval { .. }) => {
                solilang::interpreter::builtins::system::set_script_args(args[i + 1..].to_vec());
                break;
            }
            "--" => {
                eprintln!("`--` passes arguments to a script: soli script.sl -- arg1 arg2");
                print_usage();
                process::exit(64);
            }
            _ if arg.starts_with('-') => {
                eprintln!("Unknown option: {}", arg);
                print_usage();
                process::exit(64);
            }
            // A second positional never gets here: once the script is named,
            // the loop's first check hands it to the script.
            _ => {
                options.command = Command::Run { file: arg.clone() };
            }
        }
        i += 1;
    }

    options
}

/// A comma-separated list of names, trimmed, empties dropped.
fn parse_kinds_list(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

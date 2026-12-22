use std::fs;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use solilang::coverage::data::AggregatedCoverage;
use solilang::coverage::tracker::{clear_global_coverage_tracker, set_global_coverage_tracker};
use solilang::coverage::{CoverageConfig, CoverageReporter, CoverageTracker, OutputFormat};
use solilang::platform::process::arm_parent_death;

/// What the aggregate bar and the final summary draw.
///
/// `passed`/`failed` count *files*; `tests_passed`/`tests_failed` count the
/// `test(...)` blocks inside them. Both are worth showing — a suite of 158
/// files says nothing about whether it exercises four hundred tests or four
/// thousand.
struct ProgressState {
    passed: usize,
    failed: usize,
    total_assertions: i64,
    tests_passed: usize,
    tests_failed: usize,
}

#[derive(Clone)]
struct WorkerSlot {
    worker_id: usize,
    /// Basename (no extension) of the file the worker is currently running.
    /// `None` when the worker is between files (idle / done).
    current_file: Option<String>,
    /// When the current file started running. Used for live elapsed display.
    started_at: Option<web_time::Instant>,
    files_done: usize,
    files_failed: usize,
    /// Last terminal status: '✓', '✗', or ' ' (no file finished yet).
    last_status: char,
}

impl WorkerSlot {
    fn new(worker_id: usize) -> Self {
        Self {
            worker_id,
            current_file: None,
            started_at: None,
            files_done: 0,
            files_failed: 0,
            last_status: ' ',
        }
    }
}

/// Truncates to `max` visible characters, keeping the *end*: a spec path
/// loses its leading folders before its filename, which is the part that
/// identifies it.
fn truncate_chars_left(s: &str, max: usize) -> String {
    if max == 0 {
        return String::new();
    }
    let count = s.chars().count();
    if count <= max {
        return s.to_string();
    }
    let mut t = String::from('…');
    t.extend(s.chars().skip(count - max.saturating_sub(1)));
    t
}

/// The folder of a spec relative to the directory under test, or `None` when
/// it sits at the top. `Path::parent` of a bare filename is `Some("")`, not
/// `"."`, which is how the report once printed `/architecture_acces_spec.sl`.
fn relative_parent(path: &Path, test_dir: &Path) -> Option<String> {
    let relative = path.strip_prefix(test_dir).unwrap_or(path);
    let parent = relative.parent()?.to_string_lossy().to_string();
    if parent.is_empty() || parent == "." {
        None
    } else {
        Some(parent)
    }
}

/// What a worker row shows for a spec: its path under the directory being
/// tested, without the `.sl` extension or a `_test` suffix — enough to tell
/// `controllers/api/api_debit_spec` from a `models/` spec of the same stem.
fn spec_label(path: &Path, test_dir: &Path) -> String {
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| path.to_string_lossy().to_string());
    let stem = stem
        .strip_suffix("_test")
        .map(str::to_string)
        .unwrap_or(stem);
    match relative_parent(path, test_dir) {
        Some(parent) => format!("{parent}/{stem}"),
        None => stem,
    }
}

fn pad_chars(s: &str, width: usize) -> String {
    let count = s.chars().count();
    if count >= width {
        return s.to_string();
    }
    let mut t = String::with_capacity(s.len() + (width - count));
    t.push_str(s);
    for _ in count..width {
        t.push(' ');
    }
    t
}

/// One full-width row for a single worker: label, per-worker progress bar,
/// status icon, current file (truncated to fit), elapsed, and `done/share`
/// counter. The "share" denominator is an even split of the total file
/// count across workers — workers don't have a fixed quota (the queue is
/// shared LPT) so this is an estimate, capped at 100%.
fn render_worker_row(
    slot: &WorkerSlot,
    total_files: usize,
    num_workers: usize,
    term_width: usize,
    spinner_char: char,
    all_done: bool,
) -> String {
    let label = format!("W{:<2}", slot.worker_id); // 3 visible chars

    let icon = if slot.current_file.is_some() {
        spinner_char
    } else if slot.last_status != ' ' {
        slot.last_status
    } else {
        '·'
    };
    let icon_color = if slot.files_failed > 0 || slot.last_status == '✗' {
        31 // red
    } else if slot.current_file.is_some() {
        36 // cyan (running)
    } else if slot.last_status == '✓' {
        32 // green
    } else {
        90 // dim
    };

    let elapsed_str = match slot.started_at {
        Some(t) => {
            let secs = t.elapsed().as_secs_f64();
            if secs < 10.0 {
                format!("{:>4.1}s", secs)
            } else if secs < 100.0 {
                format!("{:>4}s", secs as u64)
            } else {
                ">99s".to_string()
            }
        }
        None => "     ".to_string(),
    };

    let counter = slot.files_done.to_string();
    let counter_visible = counter.chars().count();

    // The row is laid out by priority, because the filename is what it is
    // actually for. Always drawn: " W0 " + icon + " " + name + trailing
    // space (CHROME). The rest are fitted in order — counter, elapsed, then
    // bar — and each is dropped rather than squeezing the name below
    // FILE_MIN. The bar goes first: the aggregate bar below still shows
    // overall progress, so a per-worker bar is the least informative thing
    // on the row. Whatever survives the fitting is handed to the name.
    const CHROME: usize = 8;
    const BAR_MAX: usize = 14;
    const BAR_MIN: usize = 6;
    const FILE_MIN: usize = 14;
    const FILE_TARGET: usize = 28;
    // One spare column: a row that fills the terminal exactly makes an
    // auto-margin terminal emit its own newline, which desynchronises the
    // rewind count in `redraw_grid` and stacks the display.
    let usable = term_width.saturating_sub(1);

    let counter_cost = counter_visible + 1;
    let elapsed_cost = 6;

    // Counts first, each dropped rather than pushing the name under FILE_MIN.
    let budget = usable.saturating_sub(CHROME + FILE_MIN);
    let show_counter = budget >= counter_cost;
    let budget = budget - if show_counter { counter_cost } else { 0 };
    let show_elapsed = budget >= elapsed_cost;
    let used =
        if show_elapsed { elapsed_cost } else { 0 } + if show_counter { counter_cost } else { 0 };

    // What is left once the counts have been placed is the name's, and the
    // bar only ever spends the surplus above FILE_TARGET. Below that the bar
    // is not drawn and the name is capped at FILE_TARGET rather than taking
    // the cells the bar would occupy: widening the terminal then never makes
    // a name shorter, which is what the alternative (bar reappearing and
    // clawing back its cells) would do.
    let for_name_and_bar = usable.saturating_sub(CHROME + used);
    let (bar_len, file_w) = if for_name_and_bar >= FILE_TARGET + BAR_MIN + 3 {
        let bar = (for_name_and_bar - FILE_TARGET - 3).min(BAR_MAX);
        (bar, for_name_and_bar - (bar + 3))
    } else {
        (0, for_name_and_bar.min(FILE_TARGET))
    };
    let file_w = file_w.max(4);

    let expected_share = total_files.div_ceil(num_workers.max(1)).max(1);
    // Once the suite's done, every worker's bar shows 100% regardless of
    // how many files they actually pulled — LPT scheduling produces uneven
    // splits, so a fast worker may have processed more than its even share
    // while a slow one processed less. The aggregate bar at the bottom is
    // the authoritative total.
    let filled = if all_done {
        bar_len
    } else {
        let raw = ((bar_len as f64) * (slot.files_done as f64) / (expected_share as f64)) as usize;
        raw.min(bar_len)
    };
    let empty = bar_len - filled;
    let bar_color = if slot.files_failed > 0 { "31" } else { "32" };

    let file_text = slot.current_file.clone().unwrap_or_else(|| {
        if slot.files_done > 0 || slot.files_failed > 0 {
            "idle".to_string()
        } else {
            "—".to_string()
        }
    });

    let file_truncated = truncate_chars_left(&file_text, file_w);
    let file_padded = pad_chars(&file_truncated, file_w);

    let bar = if bar_len > 0 {
        format!(
            "\x1b[{bar_color}m[\x1b[{bar_color}m{}\x1b[0m\x1b[90m{}\x1b[0m\x1b[{bar_color}m]\x1b[0m ",
            "█".repeat(filled),
            "░".repeat(empty),
        )
    } else {
        String::new()
    };
    let elapsed = if show_elapsed {
        format!(" \x1b[90m{elapsed_str}\x1b[0m")
    } else {
        String::new()
    };
    let counter = if show_counter {
        format!(" \x1b[{bar_color}m{counter}\x1b[0m")
    } else {
        String::new()
    };

    format!(" {label} {bar}\x1b[{icon_color}m{icon}\x1b[0m {file_padded}{elapsed}{counter} ")
}

/// `1 file`, `2 files`. The counts sit next to each other in the summary, so
/// a stray plural on a one-file run is the kind of thing that reads as a bug
/// in the runner rather than a detail of English.
fn plural(n: usize, one: &'static str, many: &'static str) -> &'static str {
    if n == 1 {
        one
    } else {
        many
    }
}

fn render_progress_bar(
    state: &ProgressState,
    total_files: usize,
    icon: &str,
    term_width: usize,
) -> String {
    let done = state.passed + state.failed;
    let color = if state.failed > 0 { "31" } else { "32" };

    // Failing tests are called out in red even while the run is green so far:
    // the file they are in has not finished, so nothing else on screen shows
    // them yet.
    let (tests, tests_visible) = if state.tests_failed > 0 {
        let total = state.tests_passed + state.tests_failed;
        (
            format!(
                "\x1b[90m{} tests \x1b[0m\x1b[31m{} failed\x1b[0m\x1b[90m",
                total, state.tests_failed
            ),
            format!("{} tests {} failed", total, state.tests_failed)
                .chars()
                .count(),
        )
    } else {
        let t = format!("{} tests", state.tests_passed + state.tests_failed);
        let n = t.chars().count();
        (t, n)
    };
    let assertions = format!(" · {} assertions", state.total_assertions);
    let assertions_visible = assertions.chars().count();

    // Fitted like the worker rows: the counts are what matter, the bar gives
    // up width for them, and anything that still does not fit is dropped
    // rather than wrapped — a wrapped line desynchronises the rewind count in
    // `redraw_grid` and makes the whole display stack on every tick.
    const BAR_MAX: usize = 30;
    const BAR_MIN: usize = 6;
    let head = format!("{}/{}", done, total_files);
    let mandatory = icon.chars().count() + 1 + head.chars().count();
    let usable = term_width.saturating_sub(1);

    let mut budget = usable.saturating_sub(mandatory);
    let show_tests = budget > tests_visible;
    if show_tests {
        budget -= tests_visible + 1;
    }
    // Reserve the assertion count before widening the bar past its minimum.
    let reserved = if show_tests && budget >= BAR_MIN + 3 + assertions_visible {
        assertions_visible
    } else {
        0
    };
    let bar_len = if budget.saturating_sub(reserved) >= BAR_MIN + 3 {
        budget
            .saturating_sub(reserved)
            .saturating_sub(3)
            .min(BAR_MAX)
    } else {
        0
    };
    if bar_len > 0 {
        budget -= bar_len + 3;
    }
    let show_assertions = show_tests && budget >= assertions_visible;

    let filled = if total_files == 0 {
        0
    } else {
        (((bar_len as f64) * (done as f64) / (total_files as f64)) as usize).min(bar_len)
    };
    let empty = bar_len - filled;

    let bar = if bar_len > 0 {
        format!(
            "\x1b[{color}m\x1b[1m[\x1b[{color}m{}\x1b[0m\x1b[90m{}\x1b[0m\x1b[{color}m\x1b[1m]\x1b[0m ",
            "█".repeat(filled),
            "░".repeat(empty),
        )
    } else {
        String::new()
    };
    let tail = if show_tests {
        format!(
            " \x1b[90m{tests}{}\x1b[0m",
            if show_assertions { &assertions } else { "" }
        )
    } else {
        String::new()
    };

    format!("{bar}\x1b[{color}m\x1b[1m{icon}\x1b[0m {head}{tail}")
}

/// Redraw one row per worker (with its own progress bar) plus the aggregate
/// bar at the bottom, in place. Single-column layout — no terminal-width
/// arithmetic, no auto-wrap traps. Returns the number of newlines emitted
/// so the next call can rewind by exactly that count.
fn redraw_grid(
    slots: &[WorkerSlot],
    state: &ProgressState,
    total_files: usize,
    spinner_char: char,
    last_lines: usize,
) -> usize {
    use std::fmt::Write as _;

    // `COLUMNS` wins when it is set, so a pane whose real width we cannot ask
    // for (or get a useless answer for) can be told what it is. A detached or
    // emulated terminal can report 0 from the ioctl, which would collapse
    // every column to its floor, so that answer is discarded too.
    let term_width = std::env::var("COLUMNS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|w| *w > 0)
        .or_else(|| {
            crossterm::terminal::size()
                .ok()
                .map(|(c, _)| c as usize)
                .filter(|w| *w > 0)
        })
        .unwrap_or(80);
    let num_workers = slots.len();
    let all_done = total_files > 0 && state.passed + state.failed >= total_files;

    let mut buf = String::new();
    if last_lines > 0 {
        // Rewind to col 1 of the line `last_lines` above (CPL = Cursor
        // Previous Line), then erase everything from there to end of
        // screen. The `\x1b[J` makes us robust against any extra newlines
        // a test worker might have leaked to stderr — without it, one
        // off-count line causes the display to drift each tick and stack.
        write!(buf, "\x1b[{last_lines}F\x1b[J").unwrap();
    }

    for slot in slots {
        buf.push_str(&render_worker_row(
            slot,
            total_files,
            num_workers,
            term_width,
            spinner_char,
            all_done,
        ));
        buf.push_str("\x1b[K\n");
    }

    // Blank separator line between the per-worker rows and the aggregate.
    buf.push_str("\x1b[K\n");

    buf.push_str(&render_progress_bar(
        state,
        total_files,
        &spinner_char.to_string(),
        term_width,
    ));
    buf.push_str("\x1b[K");

    eprint!("{buf}");
    let _ = io::stderr().flush();

    // Newlines just emitted: one per worker row + the blank separator.
    // The aggregate bar leaves the cursor on the same line it was drawn on
    // (no trailing `\n`), so the count matches the number of `\n`s written.
    num_workers + 1
}

/// Whether `dir` looks like the root of a Soli application.
///
/// `soli.toml` is the manifest `soli new` writes; `app/` beside `config/` is
/// what an application looks like even where no manifest was created. Either
/// is enough, and neither is true of a `tests/` directory or of one nested
/// inside it — which is what makes this usable as a stopping condition.
fn is_app_root(dir: &Path) -> bool {
    dir.join("soli.toml").is_file() || (dir.join("app").is_dir() && dir.join("config").is_dir())
}

/// Walk up from `start` looking for the directory that holds the application.
///
/// Textual, not canonicalised: a relative argument keeps producing a relative
/// answer, which is what the error messages and the `soli serve` argument have
/// always shown. `Path::parent()` answers `Some("")` rather than `None` when
/// there is nothing above the current component, so the empty path is folded
/// to `.` and `.` is the last thing checked before giving up.
fn find_app_root(start: &Path) -> Option<PathBuf> {
    let mut dir = if start.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        start.to_path_buf()
    };
    loop {
        if is_app_root(&dir) {
            return Some(dir);
        }
        if dir.as_os_str() == "." {
            return None;
        }
        dir = match dir.parent() {
            Some(parent) if parent.as_os_str().is_empty() => PathBuf::from("."),
            Some(parent) => parent.to_path_buf(),
            None => return None,
        };
    }
}

/// Compute the app/project root for a given test invocation.
///
/// `test_path` is what the user passed (or the implicit `tests/` default);
/// `is_file` is whether it points at a single spec rather than a directory.
///
/// This used to count levels — one parent for a directory, two for a file — on
/// the assumption that specs sit exactly one level under the root. Browser
/// specs do not: `is_browser_spec` recognises them by a path component named
/// `browser`, so they must live in `tests/browser/`, and `soli test
/// tests/browser` resolved the root to `tests` and died looking for
/// `tests/.env.test`. The layout the feature requires was the one the resolver
/// could not read.
///
/// So the root is now *found* rather than counted, and the level counting
/// stays only as the fallback for a tree with no marker in it — a bare
/// `foo.sl`, or the temp directories the tests below run in.
fn resolve_app_dir(test_path: &Path, is_file: bool) -> PathBuf {
    let start = if is_file {
        test_path.parent()
    } else {
        Some(test_path)
    };
    if let Some(root) = start.and_then(find_app_root) {
        return root;
    }
    // A spec in a slice (`app/features/billing/pay/pay_spec.sl`, or `soli
    // test app/features`): the root is the parent of its `app/`, however deep.
    if let Some(root) = test_path
        .ancestors()
        .find(|dir| dir.file_name().is_some_and(|name| name == "app"))
        .and_then(Path::parent)
    {
        return if root.as_os_str().is_empty() {
            PathBuf::from(".")
        } else {
            root.to_path_buf()
        };
    }

    let parent_chain = if is_file {
        test_path.parent().and_then(|p| p.parent())
    } else {
        test_path.parent()
    };
    parent_chain
        .filter(|p| !p.as_os_str().is_empty())
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."))
}

fn format_duration(duration: Duration) -> String {
    let micros = duration.as_micros();
    if micros < 1000 {
        format!("{}µs", micros)
    } else if micros < 1_000_000 {
        format!("{}ms", (micros + 500) / 1000)
    } else {
        format!(
            "{}.{:02}s",
            micros / 1_000_000,
            (micros % 1_000_000) / 10000
        )
    }
}

fn discover_tests(test_paths: &[PathBuf], app_dir: &Path, browser: bool) -> (Vec<PathBuf>, usize) {
    let mut test_files: Vec<PathBuf> = Vec::new();
    for p in test_paths {
        if p.is_file() {
            test_files.push(p.clone());
        } else {
            test_files.extend(
                collect_test_files(p)
                    .into_iter()
                    .filter(|file| is_spec_file(file, app_dir)),
            );
        }
    }
    deduplicate_test_files(&mut test_files);

    // Browser specs are opt-in. Without `--browser` they are set aside rather
    // than run: they need a browser installed and cost seconds each, and a
    // default `soli test` that suddenly required Chrome would be a bad trade
    // for everyone whose suite has none.
    let mut browser_specs_skipped = 0usize;
    if !browser {
        let before = test_files.len();
        test_files.retain(|path| !is_browser_spec(path));
        browser_specs_skipped = before - test_files.len();
    }

    (test_files, browser_specs_skipped)
}

#[derive(Default)]
struct AffectedPlan {
    revision: Option<String>,
    eligible: usize,
    fallback: Option<&'static str>,
    details: Vec<String>,
    reasons: std::collections::BTreeMap<PathBuf, std::collections::BTreeSet<String>>,
}

impl AffectedPlan {
    fn summary(&self, count: usize) -> String {
        match self.fallback {
            Some(reason) => format!("--affected running full suite ({reason})"),
            None => format!(
                "--affected selected {count} of {} test files",
                self.eligible
            ),
        }
    }
}

fn affected_plan(
    files: &mut Vec<PathBuf>,
    root: &Path,
    coverage_min: Option<f64>,
    explain: bool,
    base: Option<&str>,
) -> AffectedPlan {
    let mut plan = AffectedPlan {
        eligible: files.len(),
        ..Default::default()
    };
    let selection = if coverage_min.is_some() {
        Err("coverage_min")
    } else {
        crate::cli::assist::affected_tests(base, explain, &mut plan.details, &mut plan.revision)
    };
    // Never apply only part of a plan, including when browser specs are disabled.
    match selection {
        Ok(selected) if !selected.is_empty() && selected.keys().all(|p| files.contains(p)) => {
            files.retain(|p| selected.contains_key(p));
            plan.reasons = selected;
        }
        Ok(selected) => {
            if explain {
                for path in selected.keys().filter(|p| !files.contains(p)) {
                    plan.details.push(format!(
                        "Spec outside the eligible suite {:?}",
                        path.strip_prefix(root).unwrap_or(path)
                    ));
                }
            }
            plan.fallback = Some("selection_unavailable");
        }
        Err(reason) => {
            if explain {
                let detail = match reason {
                    "coverage_min" => Some("--coverage-min applies to the full suite"),
                    "no_changes" => Some("Git reported no changes in the selected range"),
                    "missing_base" => Some(
                        "Could not resolve the Git reference or find a common ancestor with HEAD",
                    ),
                    "git_unavailable" => Some("Could not read the Git working tree"),
                    _ => None,
                };
                if let Some(detail) = detail {
                    plan.details.push(detail.to_owned());
                }
            }
            plan.fallback = Some(reason);
        }
    }
    plan
}

fn preview_tests(
    browser: bool,
    coverage_min: Option<f64>,
    explain: bool,
    json: bool,
    base: Option<&str>,
) {
    use serde_json::json;
    let report=preview_report(browser,coverage_min,explain,base,false).unwrap_or_else(|reason|json!({
        "schema":1,"scope":"test_plan","status":"incomplete","exit":2,"reason":reason,"dry_run":true
    }));
    if json {
        println!("{report}");
    } else {
        println!("{report:#}");
    }
    if report["exit"] != 0 {
        solilang::debug::session::exit(2);
    }
}

pub(in crate::cli) fn preview_report(
    browser: bool,
    coverage_min: Option<f64>,
    explain: bool,
    base: Option<&str>,
    full: bool,
) -> Result<serde_json::Value, &'static str> {
    use serde_json::json;
    let root = std::env::current_dir().map_err(|_| "missing_project")?;
    let paths = default_test_paths(&root);
    // The regular runner permits linked fixtures. A read-only preview must
    // never enumerate a linked tree or silently return a partial file list.
    if root.join("app").is_symlink() {
        return Err("linked_test_path");
    }
    for path in &paths {
        if !path.exists() {
            return Err("missing_test_path");
        }
        for entry in walkdir::WalkDir::new(path)
            .follow_root_links(false)
            .into_iter()
            .filter_entry(|e| {
                e.depth() == 0
                    || !e.file_type().is_dir()
                    || !e.file_name().to_string_lossy().starts_with(['.', '_'])
            })
        {
            let entry = entry.map_err(|_| "unreadable_test_path")?;
            if entry.file_type().is_symlink() {
                return Err("linked_test_path");
            }
        }
    }
    let (mut files, skipped) = discover_tests(&paths, &root, browser);
    let plan = if full {
        AffectedPlan {
            eligible: files.len(),
            fallback: Some("strict_profile"),
            details: vec!["The strict CI profile runs the full suite".into()],
            ..Default::default()
        }
    } else {
        affected_plan(&mut files, &root, coverage_min, explain, base)
    };
    let mut names = Vec::new();
    let mut reasons = std::collections::BTreeMap::new();
    for file in &files {
        let name = file
            .strip_prefix(&root)
            .ok()
            .and_then(Path::to_str)
            .ok_or("invalid_path")?
            .replace(std::path::MAIN_SEPARATOR, "/");
        if let Some(evidence) = plan.reasons.get(file).filter(|_| explain) {
            reasons.insert(name.clone(), evidence);
        }
        names.push(name);
    }
    names.sort();
    Ok(
        json!({"schema":1,"scope":"test_plan","status":"ok","exit":0,"dry_run":true,
            "base":base,"revision":plan.revision,
            "mode":if plan.fallback.is_some(){"full"}else{"affected"},
            "fallback_reason":plan.fallback,"details":plan.details,"test_files":names,"reasons":reasons,
            "summary":{"eligible_files":plan.eligible,"selected_files":files.len(),"browser_specs_skipped":skipped}
        }),
    )
}

// The CI snapshot has no Git metadata. Apply the parent's plan to the
// runner's own discovery, preserving the app root and browser exclusions.
fn apply_ci_plan(files: &mut Vec<PathBuf>, manifest: &Path) -> bool {
    let Ok(data) = fs::read(manifest) else {
        return false;
    };
    let Ok(names) = serde_json::from_slice::<Vec<String>>(&data) else {
        return false;
    };
    let Ok(root) = std::env::current_dir() else {
        return false;
    };
    let wanted: std::collections::BTreeSet<_> = names.iter().map(|name| root.join(name)).collect();
    files.retain(|file| wanted.contains(file));
    !files.is_empty() && files.len() == names.len()
}

#[allow(clippy::too_many_arguments)]
pub fn run_test(
    paths: &[String],
    selection: crate::cli::args::TestSelection,
    jobs: Option<usize>,
    coverage_formats: &[String],
    coverage_min: Option<f64>,
    no_coverage: bool,
    show_uncovered: bool,
    fail_on_n1: bool,
    performance: solilang::performance::Options,
    browser: bool,
    headed: bool,
    filter: Option<&str>,
    fail_fast: bool,
    require_assertions: bool,
    strict: Option<bool>,
    max_pending: Option<usize>,
    engine: crate::cli::args::TestEngine,
    known_failures: Option<&str>,
) {
    use crate::cli::args::TestSelection;
    if let TestSelection::Preview {
        base,
        json,
        explain,
    } = selection
    {
        preview_tests(browser, coverage_min, explain, json, base.as_deref());
        return;
    }
    let test_paths: Vec<PathBuf> = if paths.is_empty() {
        default_test_paths(&std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
    } else {
        paths.iter().map(PathBuf::from).collect()
    };

    for p in &test_paths {
        if !p.exists() {
            eprintln!("Error: Test path '{}' does not exist", p.display());
            solilang::debug::session::exit(1);
        }
    }

    // The first target anchors app_dir resolution and the display root; we
    // assume all targets live within the same Soli project.
    let test_path = test_paths[0].clone();
    let app_dir = resolve_app_dir(&test_path, test_path.is_file());
    // Resolve Git changes and discovery before application boot can write files.
    let (mut test_files, browser_specs_skipped) = discover_tests(&test_paths, &app_dir, browser);
    if std::env::var("SOLI_VERIFY_RUN").as_deref() == Ok("1") {
        if let Some(manifest) = std::env::var_os("SOLI_VERIFY_SELECTION") {
            if !apply_ci_plan(&mut test_files, Path::new(&manifest)) {
                eprintln!("The CI plan does not match the test files in the snapshot");
                solilang::debug::session::exit(2);
            }
        }
    }
    if let TestSelection::Affected { base, explain } = selection {
        let plan = affected_plan(
            &mut test_files,
            &app_dir,
            coverage_min,
            explain,
            base.as_deref(),
        );
        eprintln!("{}", plan.summary(test_files.len()));
        for line in plan.details.iter().chain(plan.reasons.values().flatten()) {
            eprintln!("  {line}");
        }
    }

    // `--profile`: the specs run on worker threads; this one only waits.
    solilang::debug::profiler::detach_thread();

    std::env::set_var("APP_ENV", "test");
    // Specs create their fixture users in this process, so the cheap hashing
    // profile has to be on here as well as on the servers spawned below —
    // otherwise the suite still pays full Argon2 for every `User.create`.
    // `crypto::argon2_hasher` explains what it does and does not weaken.
    std::env::set_var("SOLI_ARGON2_FAST", "1");
    // A spec that runs a script through the CLI needs the binary running it:
    // `soli` on PATH or `target/debug/soli` is the right one only on some
    // hosts (a remote or release build has neither), and may be another
    // version. `System.run_sync([getenv("SOLI_TEST_EXE"), "script.sl"])`.
    if let Ok(exe) = std::env::current_exe() {
        std::env::set_var("SOLI_TEST_EXE", exe);
    }

    // SEC-017: tell the SSRF blocklist this process is a test runner so
    // loopback/private addresses are reachable for spec fixtures. The
    // flag is process-local (an `AtomicBool` in `http_class.rs`) — env
    // vars are explicitly NOT trusted for this decision so a production
    // deployment that happens to have `APP_ENV=test` set can't lose
    // the guardrail. Children spawned below get a separate signal via
    // `SOLI_INTERNAL_TEST_RUNNER` which `main.rs` translates into the
    // same in-process flag.
    solilang::interpreter::builtins::http_class::enable_ssrf_test_mode();

    // `--fail-on-n1`: arm the process-local guard so every request spec that
    // triggers an N+1 fails without a per-test `assert_no_n_plus_one`. The
    // check lives at the response-building choke point in `request_helpers`;
    // test files run in worker threads of this same runner process, so a
    // process-global flag reaches them (same shape as the SSRF flag above).
    if fail_on_n1 {
        solilang::interpreter::builtins::request_helpers::enable_fail_on_n1();
    }
    solilang::interpreter::builtins::test_progress::set_name_filter(filter.map(str::to_string));
    solilang::interpreter::builtins::test_progress::set_fail_fast(fail_fast);
    solilang::interpreter::builtins::test_progress::set_require_assertions(require_assertions);

    // `--browser`: fail now rather than at the first `visit()`. Discovering
    // there is no browser thirty seconds into a suite, from inside a worker
    // thread, is a much worse way to learn it.
    if browser {
        if let Err(message) = check_browser_available() {
            eprintln!("{}", message);
            solilang::debug::session::exit(1);
        }
        solilang::interpreter::builtins::browser::enable_browser_tests();
        if headed {
            solilang::interpreter::builtins::browser::enable_headed();
        }
    }
    let strict = strict.unwrap_or_else(|| strict_by_default(&app_dir));
    solilang::interpreter::builtins::test_progress::set_strict(strict);
    solilang::interpreter::builtins::test_progress::set_on_vm(
        engine == crate::cli::args::TestEngine::Vm,
    );

    if let Some(path) = known_failures {
        let read = fs::read_to_string(path)
            .map_err(|e| e.to_string())
            .and_then(|list| {
                solilang::interpreter::builtins::test_progress::set_known_failures(&list)
            });
        if let Err(error) = read {
            eprintln!("--known-failures {path}: {error}");
            solilang::debug::session::exit(64);
        }
    }

    if let Err(msg) = solilang::module::enforce_min_soli_version(&app_dir) {
        eprintln!("{}", msg);
        solilang::debug::session::exit(1);
    }

    if let Err(e) = solilang::performance::start(performance, &app_dir) {
        eprintln!("{e}");
        solilang::debug::session::exit(64);
    }
    let env_test_path = app_dir.join(".env.test");
    if !env_test_path.exists() {
        eprintln!(
            "Error: .env.test file not found at '{}'. Create one with test database configuration.",
            env_test_path.display()
        );
        solilang::debug::session::exit(1);
    }
    solilang::serve::env_loader::load_env_files(&app_dir);
    apply_test_solidb_host_override();

    // The application's locales, as `soli serve` loads them: without them a
    // model spec saw Soli's built-in validation messages and never the
    // application's own (`errors.messages.*`, `models.*`), nor what
    // `I18n.translate` reads in a spec; and without the default locale it
    // read them in English.
    solilang::serve::app_loader::boot_app_locales(&app_dir);

    // The named connections, as `soli serve` loads them: from the application's
    // folder, not from wherever the command was run.
    if let Err(e) = solilang::db::init_from_app_path(&app_dir) {
        eprintln!("Error: {}", e.message());
        solilang::debug::session::exit(1);
    }

    solilang::interpreter::builtins::model::init_db_config();

    // Specs call services, and services send mail: a mailer renders
    // `app/views/<mailer>/<action>.html.slv`, which needs the template system
    // the server initialises at boot. Without it a preloaded mailer failed
    // with "Template system not initialized" (#676).
    let views_dir = app_dir.join("app").join("views");
    if views_dir.is_dir() {
        solilang::interpreter::builtins::template::init_templates(views_dir);
    }

    if test_files.is_empty() {
        if browser_specs_skipped > 0 {
            // Every file found was a browser spec, so "no tests found" would be
            // actively misleading — the tests exist, they were just not asked for.
            println!(
                "No tests run: {} browser spec(s) found. Add --browser to run them.",
                browser_specs_skipped
            );
        } else {
            println!("No test files found.");
        }
        if strict {
            eprintln!("❌ No test ran (--strict).");
            solilang::debug::session::exit(1);
        }
        return;
    }

    if browser_specs_skipped > 0 {
        println!(
            "Skipping {} browser spec(s) — add --browser to run them.",
            browser_specs_skipped
        );
    }

    let mut model_preamble_files: Vec<(PathBuf, String)> = Vec::new();

    // Load every `.sl` in app/models, app/policies, app/services, app/helpers,
    // app/middleware, app/jobs into the test interpreter. Models and services
    // define classes used in tests; helpers and middleware define top-level
    // `def` functions that unit tests can call directly (without going through
    // an HTTP request) — e.g. `authorize_admin(req)` or
    // `active_link(path, current)`. Jobs are also classes that specs invoke
    // directly (`EmailJob.perform(...)`); without preloading them, the call
    // throws "undefined" and a `try/catch` in the spec can pass vacuously.
    //
    // Policies are classes too (`ApplicationPolicy`, `<Model>Policy`), so a spec
    // can exercise the predicates directly instead of only through an HTTP
    // request — the base-class defaults and the fail-closed `policy_for` branch
    // are otherwise unreachable, since every concrete policy overrides them.
    // They sort before `helpers`, whose `current_user` / `signed_in?` must stay
    // the ones a spec sees (`app/policies/application_policy.sl` defines
    // identical globals; last write wins).
    //
    // Controllers come before helpers, whose globals must stay the ones a spec
    // sees, and only those whose top-level `def`s shadow no test-DSL name (see
    // `redefines_builtin`): the EUI handler and view a `--eui` app ships are
    // top-level functions a spec calls directly.
    //
    // Mailers and subscribers complete the list `soli serve` loads: a service
    // that sends `AlertMailer.alert(...).deliver` failed in a spec with
    // "Undefined variable 'AlertMailer'" (#676), and a service that publishes
    // an event ran without the handlers `app/subscribers/` registers.
    // Subscribers load last, after the jobs and mailers they name; the
    // registry is emptied before each spec file (`run_with_path_and_coverage`)
    // so a worker thread never subscribes a handler twice.
    for sub in [
        "models",
        "policies",
        "services",
        "mailers",
        // `app/features/`, one folder per use case, splits by file name as
        // the server loads it (`feature_files`): its model-like files after
        // the mailers, its jobs after `app/jobs/`, its subscribers last.
        "features",
        "controllers",
        "features:controllers",
        "helpers",
        "middleware",
        "jobs",
        "features:jobs",
        "subscribers",
        "features:subscribers",
        // `config/adapters.sl`, then `config/adapters/test.sl`: the ports a
        // service asks `adapter(...)` for, bound as the test server binds them.
        "config:adapters",
    ] {
        let features = sub.starts_with("features") || sub == "config:adapters";
        let dir = app_dir.join("app").join(sub);
        if !features && !dir.is_dir() {
            continue;
        }
        // The framework's upload prelude (`AttachmentsController`, the
        // `attach_upload` helpers) goes in before the controllers, as the
        // server loads it: `class UploadsController < AttachmentsController`
        // failed every spec with "Undefined variable 'AttachmentsController'".
        // A synthetic `<…>` path keeps it out of the coverage report.
        if sub == "controllers" {
            model_preamble_files.push((
                PathBuf::from("<uploads-prelude>"),
                solilang::serve::uploads_prelude_source(),
            ));
        }
        // The server's order, subfolders included: a bounded context keeps
        // its models in `app/models/billing/`, and a spec that names
        // `Billing::Invoice` needs it preloaded like the server has it.
        // Controllers parents first, as the server loads them: alphabetical
        // order put `account_controller.sl` (`< AccountDashboardController`)
        // before `account/dashboard_controller.sl`, and every spec of the
        // app failed with "Undefined variable 'AccountDashboardController'".
        let files = match sub {
            "controllers" => solilang::serve::controller_load_order(&dir),
            "features" => solilang::serve::feature_files(&app_dir.join("app")).code,
            "features:controllers" => {
                solilang::serve::feature_files(&app_dir.join("app")).controllers
            }
            "features:jobs" => solilang::serve::feature_files(&app_dir.join("app")).jobs,
            "features:subscribers" => {
                solilang::serve::feature_files(&app_dir.join("app")).subscribers
            }
            "config:adapters" => solilang::serve::adapter_files(&app_dir, false),
            _ => solilang::serve::sl_load_order(&dir),
        };
        for path in files {
            if let Ok(content) = fs::read_to_string(&path) {
                // A controller's top-level `def`s (function-style actions, an
                // EUI component and its catalogue) are callable from a spec
                // like a helper's — unless one is named after the test DSL: a
                // function-style `def delete(req)` loaded here would replace
                // the spec's own `delete("/posts/1")`. Such a file stays out.
                if sub.ends_with("controllers") && redefines_builtin(&content) {
                    continue;
                }
                let absolute = solilang::coverage::coverage_path_key(&path);
                model_preamble_files.push((absolute, content));
            }
        }
    }

    let test_dir = if test_path.is_file() {
        test_path.parent().unwrap_or(&test_path).to_path_buf()
    } else {
        test_path.clone()
    };

    let enable_coverage = !no_coverage;
    // Console is always present; every other accepted name adds its format.
    let output_formats = {
        let mut formats = vec![OutputFormat::Console];
        for name in coverage_formats {
            let variant = match name.as_str() {
                "console" => continue, // already added
                "html" => OutputFormat::Html,
                "json" => OutputFormat::Json,
                "xml" => OutputFormat::Xml,
                other => {
                    eprintln!("Unknown --coverage format '{}'.", other);
                    solilang::debug::session::exit(64);
                }
            };
            if !formats.contains(&variant) {
                formats.push(variant);
            }
        }
        formats
    };
    let tracker = if enable_coverage {
        let tracker = CoverageTracker::new();
        let tracker = Arc::new(Mutex::new(tracker));
        {
            let mut tracker_guard = tracker.lock().unwrap();
            register_app_source_lines(&mut tracker_guard, &app_dir);
        }
        set_global_coverage_tracker(tracker.clone());
        Some(tracker)
    } else {
        None
    };

    // Start one test server per worker (each with its own DB) whenever the
    // app has controllers — any test that calls get()/post()/login()/etc
    // needs the server, not just files named *integration*. Per-worker
    // isolation: tests on worker `i` write to `{base}_w{i}` and hit
    // `127.0.0.1:{port_i}`, so concurrent workers don't trample each
    // other's rows or sessions.
    let needs_test_server = app_dir.join("app").join("controllers").is_dir()
        || !solilang::serve::feature_files(&app_dir.join("app"))
            .controllers
            .is_empty();

    // Spawning a `soli serve` subprocess per worker is the dominant cost
    // when controllers are present: 8 parallel boots take ~12× a single
    // boot's time on a 16-core box, so high `--jobs` reliably regresses
    // wall time. Default to 3 in that case (sweet spot in benches), and
    // 1 otherwise (no subprocesses → linear scaling, but `lang/`-style
    // suites are short enough that a single worker is fine by default).
    // Cap at the number of test files — a single-file run pays no benefit
    // from spawning spare workers, and each spare test-server subprocess is
    // ~80-120ms of boot+probe before it sits idle for the entire suite.
    let num_workers = jobs
        .unwrap_or(if needs_test_server { 3 } else { 1 })
        .max(1)
        .min(test_files.len())
        .max(1);
    println!(
        "Running {} test(s) with {} worker(s)...",
        test_files.len(),
        num_workers
    );
    println!();

    // Each worker's heap meter: how much a spec file held at most while it
    // ran, reported under the suite's summary.
    solilang::debug::heap::enable();
    // `SOLI_TEST_TRUNCATE_EACH_FILE=1`: every spec file starts on an empty
    // database, instead of the rows every earlier file of its worker left.
    let truncate_each_file = std::env::var("SOLI_TEST_TRUNCATE_EACH_FILE").as_deref() == Ok("1");

    let worker_databases = worker_database_names(num_workers, &base_test_database());
    // Collect this app's stranded worker databases before setting up: a run
    // that was interrupted, or one made with more workers than this one,
    // leaves `{stem}_w{N}` databases nothing will ever reuse. The post-suite
    // drop cannot catch those — it only knows the names of the run it ends.
    sweep_orphaned_worker_databases(&worker_databases);
    // An interrupted run leaves its tenant databases too. They go at both ends
    // of a run: the first use of a tenant creates its database and migrates it.
    let base_worker = worker_databases.first().cloned().unwrap_or_default();
    solilang::db::tenancy::enable_test_run(&base_worker, &app_dir);
    drop_tenant_test_databases(&worker_databases);
    let mut database_errors = ensure_test_databases(&worker_databases, &app_dir);

    #[derive(Clone)]
    struct WorkerEnv {
        port: Option<u16>,
        database: String,
    }

    struct ChildGuard(Vec<std::process::Child>);
    impl Drop for ChildGuard {
        fn drop(&mut self) {
            // Kill all first, THEN wait. The previous loop did
            // kill+wait per child sequentially, which (for 8 children
            // taking ~400ms each to fully exit) added ~3s of post-suite
            // wall time on `--jobs 8`. Sending SIGKILL to all up front
            // overlaps their kernel-side cleanup; we then just wait for
            // the slowest.
            for c in &mut self.0 {
                let _ = c.kill();
            }
            for mut c in self.0.drain(..) {
                let _ = c.wait();
                solilang::platform::process::forget_exit_kill(c.id());
            }
        }
    }
    let mut test_server_children = ChildGuard(Vec::new());
    let mut worker_envs: Vec<WorkerEnv> = worker_databases
        .iter()
        .map(|db| WorkerEnv {
            port: None,
            database: db.clone(),
        })
        .collect();

    // SEC-080: per-process random token gating the `/__coverage__` dump.
    // Minted once and shared across the spawned children + the runner's
    // collection request so an accidentally-enabled coverage endpoint can
    // never be scraped without proving knowledge of this token.
    let coverage_token = if needs_test_server && enable_coverage {
        Some(uuid::Uuid::new_v4().to_string())
    } else {
        None
    };

    // SEC-084: per-run UUID v4 the test runner hands children via
    // `SOLI_INTERNAL_TEST_RUNNER`. Children's `main.rs` only honours the
    // signal when the value parses as a UUID v4 — replacing the previous
    // `=1` token, which was easy for an operator to set accidentally
    // (or to inherit from a shell that happened to export it) and would
    // silently disable the SSRF guardrail.
    let internal_test_runner_token = if needs_test_server {
        uuid::Uuid::new_v4().to_string()
    } else {
        String::new()
    };

    // The spec client presents the same token to `/__soli/test/session`, so
    // `with_session` / `as_user` / `sign_in` write where the server reads.
    solilang::interpreter::builtins::test_server::set_internal_runner_token(
        internal_test_runner_token.clone(),
    );

    if needs_test_server {
        println!("Starting {} test server(s)...", num_workers);

        let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("soli"));
        let solidb_host =
            std::env::var("SOLIDB_HOST").unwrap_or_else(|_| "http://localhost:6745".to_string());
        let solidb_user = std::env::var("SOLIDB_USERNAME").unwrap_or_default();
        let solidb_pass = std::env::var("SOLIDB_PASSWORD").unwrap_or_default();

        // One `/auth/login` for the whole run: children inherit the token
        // via SOLIDB_JWT instead of each logging in at boot. N parallel
        // boots from one IP trip SoliDB's per-IP login rate limit
        // (20/min), and a process that boots into a poisoned window falls
        // back to basic auth with a login retry storm that keeps the
        // bucket full for every subsequent run.
        let shared_jwt = solilang::interpreter::builtins::model::db_config::get_jwt_token();

        for (i, env) in worker_envs.iter_mut().enumerate() {
            let port = {
                let listener = std::net::TcpListener::bind("127.0.0.1:0")
                    .expect("Failed to bind to random port");
                listener.local_addr().unwrap().port()
            };
            env.port = Some(port);

            // Run the server in dev mode so handlers execute via the
            // tree-walking interpreter. Class-based controllers don't
            // fully work through the VM path — a quick `/bench/*` spot
            // test passed, but running the full crm controller suite
            // without --dev caused 2-11 of 31 tests to fail (something
            // the VM doesn't reproduce: probably session middleware,
            // ERB-via-VM, or a class-feature edge case). Subprocess
            // isolation also avoids the reqwest+block_on cross-runtime
            // deadlock that bites when server and runner share a process.
            // `--workers 1` because each test server only serves a single
            // runner worker — extra hyper threads were dead weight that
            // contended for cores during the suite.
            let log_path = test_server_log(i);
            // Production mode, deliberately. A test server used to run with
            // `--dev`, which meant a suite never once exercised the bytecode
            // VM — `serve` only builds one when `!dev_mode`, so every spec
            // ran on the tree-walking interpreter while production ran on
            // the VM. A handler the VM refuses passed every spec, and
            // `SOLI_FAIL_ON_VM_DEMOTION` could not see it, because there was
            // no VM to demote from.
            //
            // Nothing is lost by dropping it for an ordinary suite: hot reload
            // is pointless for a process that lives one run and watches files
            // nobody edits, and the per-request dev instrumentation — the AQL
            // log behind `dev_queries()`, the render-time headers, the dev-bar
            // request snapshots — is work most specs never look at.
            //
            // A spec that tests a *dev-only* feature is the exception, and
            // there is exactly one: `tests-e2e/browser/specs/dev_bar_spec.sl`
            // covers the dev bar, which `serve` only injects under `--dev`.
            // Dropping the flag left it asserting against a page that no
            // longer had a bar, and the red browser job blocked a release.
            // `SOLI_TEST_SERVER_DEV=1` puts the flag back for such a run —
            // run those specs in their own invocation so the rest of the
            // suite keeps its VM coverage.
            let dev_server = matches!(
                std::env::var("SOLI_TEST_SERVER_DEV").as_deref(),
                Ok("1") | Ok("true") | Ok("yes")
            );
            let mut cmd = std::process::Command::new(&exe);
            cmd.arg("serve")
                .arg(&app_dir)
                .arg("--port")
                .arg(port.to_string())
                .arg("--workers")
                .arg("1")
                .env("APP_ENV", "test")
                .env("SOLI_TEST_ENGINE", engine.name())
                // SEC-017 / SEC-084: hidden internal-only env signal for
                // the SSRF bypass on test-server children. The value is
                // a fresh UUID v4 minted per `soli test` run; `main.rs`
                // only honours the signal when the value parses as v4
                // so an operator who accidentally sets `=1` (legacy
                // shape) doesn't silently lose the SSRF guardrail.
                .env("SOLI_INTERNAL_TEST_RUNNER", &internal_test_runner_token)
                .env("SOLIDB_JWT", shared_jwt.as_deref().unwrap_or(""))
                .env("SOLIDB_HOST", &solidb_host)
                .env("SOLIDB_DATABASE", &env.database)
                .env("SOLIDB_USERNAME", &solidb_user)
                .env("SOLIDB_PASSWORD", &solidb_pass)
                // Pin SOLIDB_DATABASE so the server's `.env.test` reload
                // (override_existing=true) doesn't clobber the per-worker
                // value we just set — and SOLIDB_HOST, so a server talks to
                // the same SoliDB as the runner that created its database
                // (`SOLI_TEST_SOLIDB_HOST`, see `apply_test_solidb_host_override`).
                .env("SOLI_PROTECT_ENV", "SOLIDB_DATABASE,SOLIDB_HOST")
                // Fixture passwords are hashed at a cost meant for real ones.
                // A suite pays it twice per authenticated test — once here,
                // creating the user, once on the server verifying the login —
                // and on a real application that was 38 of 106 seconds. See
                // `crypto::argon2_hasher`: it changes hashing only, and a
                // stored hash keeps whatever cost it was made at.
                .env("SOLI_ARGON2_FAST", "1")
                .stdout(
                    std::fs::File::create(&log_path)
                        .map(std::process::Stdio::from)
                        .unwrap_or(std::process::Stdio::null()),
                )
                .stderr(
                    std::fs::File::options()
                        .append(true)
                        .create(true)
                        .open(&log_path)
                        .map(std::process::Stdio::from)
                        .unwrap_or(std::process::Stdio::null()),
                );
            if dev_server {
                cmd.arg("--dev");
            }
            if enable_coverage {
                cmd.env("SOLI_COVERAGE_ENABLED", "1");
                if let Some(ref token) = coverage_token {
                    // SEC-080: child server gates `/__coverage__` on this token.
                    cmd.env("SOLI_COVERAGE_TOKEN", token);
                }
            }
            // `ChildGuard` kills these when the suite ends, but `Drop` does
            // not run when the runner is killed outright — a `Ctrl-C` that
            // escalates, a `timeout`, an OOM kill. Three of these were found
            // alive six hours after the run that spawned them died, still
            // holding SoliDB connections and re-creating their `_test`
            // databases the moment anything dropped them. The kernel is the
            // only party that can promise this, so ask it.
            arm_parent_death(&mut cmd);
            let child = cmd.spawn().expect("Failed to spawn test server subprocess");
            // `Drop` is skipped by `process::exit` — the Ctrl-C handler's
            // and this runner's own early exits — and PDEATHSIG is Linux
            // only, so on macOS those paths orphaned the servers (#679).
            solilang::platform::process::kill_on_exit(child.id());
            test_server_children.0.push(child);
        }

        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(2))
            .build()
            .unwrap();
        // Probe every server concurrently. 50ms retry interval — an
        // isolated boot is ~80-120ms (now that Tailwind is skipped in
        // test mode via APP_ENV), so this typically converges in 1-3
        // attempts even under N-way parallel boot.
        let failed_port = std::thread::scope(|s| {
            let mut handles = Vec::new();
            for env in &worker_envs {
                let port = env.port.unwrap();
                let client = &client;
                handles.push(s.spawn(move || {
                    let base_url = format!("http://127.0.0.1:{}", port);
                    for attempt in 0..200 {
                        if attempt > 0 {
                            std::thread::sleep(Duration::from_millis(50));
                        }
                        if client.get(format!("{}/health", base_url)).send().is_ok() {
                            return None;
                        }
                    }
                    Some(port)
                }));
            }
            handles.into_iter().find_map(|h| h.join().unwrap())
        });
        if let Some(port) = failed_port {
            eprintln!("Error: Test server failed to start on port {}", port);
            if let Some(worker) = worker_envs.iter().position(|env| env.port == Some(port)) {
                print_server_log_tail(&test_server_log(worker));
            }
            drop(test_server_children);
            solilang::debug::session::exit(1);
        }

        // Mark the global "test server is running" flag so that code paths
        // reading the old global atomic (e.g. coverage code on the main
        // thread before per-thread overrides exist) see a sane port.
        solilang::interpreter::builtins::test_server::start_test_server_on_port(
            worker_envs[0].port.unwrap(),
        );

        let ports: Vec<String> = worker_envs
            .iter()
            .map(|e| e.port.unwrap().to_string())
            .collect();
        println!("Test servers running on ports {}", ports.join(", "));
        println!();
        std::io::stdout().flush().unwrap();
    }

    let total_files = test_files.len();
    // One suite is one accumulation. Nothing else resets these, so a second
    // run in the same process would otherwise keep counting from the first.
    solilang::interpreter::builtins::test_progress::reset();
    let ci_junit = std::env::var("SOLI_VERIFY_JUNIT").as_deref() == Ok("1");
    if ci_junit || solilang::interpreter::builtins::test_report::requested().is_some() {
        solilang::interpreter::builtins::test_report::enable();
    }
    let progress = Arc::new(Mutex::new(ProgressState {
        passed: 0,
        failed: 0,
        total_assertions: 0,
        tests_passed: 0,
        tests_failed: 0,
    }));
    /// The file, whether it passed, its error, how long, how many
    /// assertions, and the code frame of each failing test (by test name).
    // The last field is what the file printed (`print`, `println`, `puts`):
    // captured per worker thread while it ran, shown under its row once the
    // live progress display is gone.
    type TestResult = (
        PathBuf,
        bool,
        String,
        Duration,
        i64,
        Vec<(String, String)>,
        String,
        FileMemory,
    );
    let all_results_shared: Arc<Mutex<Vec<TestResult>>> = Arc::new(Mutex::new(Vec::new()));

    // Per-worker live state for the grid display. Each worker writes only
    // to its own slot (independent Mutex per slot) so contention is nil
    // even at high `--jobs`.
    let worker_slots: Arc<Vec<Mutex<WorkerSlot>>> = Arc::new(
        (0..num_workers)
            .map(|i| Mutex::new(WorkerSlot::new(i)))
            .collect(),
    );

    let stop_animation = Arc::new(AtomicBool::new(false));
    let animate = std::io::stderr().is_terminal();
    // Shared with the animation thread so the main thread's final-state
    // repaint knows how many lines to rewind over.
    let last_lines_drawn = Arc::new(AtomicUsize::new(0));

    let anim_handle = if animate {
        let progress = progress.clone();
        let stop = stop_animation.clone();
        let slots = worker_slots.clone();
        let last_lines_drawn = last_lines_drawn.clone();
        Some(std::thread::spawn(move || {
            let spinner = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];
            let mut frame = 0usize;
            let mut last_lines = 0usize;
            while !stop.load(Ordering::Relaxed) {
                // Files come from the shared tally, which only moves when a
                // file ends. Assertions and tests come from the global
                // counters instead: they are what makes the numbers advance
                // *during* a long file rather than jumping when it finishes.
                let live = solilang::interpreter::builtins::test_progress::snapshot();
                let snapshot = {
                    let p = progress.lock().unwrap();
                    ProgressState {
                        passed: p.passed,
                        failed: p.failed,
                        total_assertions: live.assertions,
                        tests_passed: live.tests_passed,
                        tests_failed: live.tests_failed,
                    }
                };
                let slot_snapshot: Vec<WorkerSlot> =
                    slots.iter().map(|m| m.lock().unwrap().clone()).collect();
                last_lines = redraw_grid(
                    &slot_snapshot,
                    &snapshot,
                    total_files,
                    spinner[frame],
                    last_lines,
                );
                last_lines_drawn.store(last_lines, Ordering::Relaxed);
                std::thread::sleep(Duration::from_millis(80));
                frame = (frame + 1) % spinner.len();
            }
        }))
    } else {
        None
    };

    // Share a single multi-threaded tokio runtime across all worker threads.
    // Without this, each worker uses its own thread-local current-thread
    // runtime to drive the *shared* reqwest HTTP_CLIENT — and connections
    // in the pool get bound to whichever thread's runtime first opened
    // them. When another worker reuses such a connection through its own
    // runtime, the I/O driver isn't running and the future deadlocks.
    // Same root cause as the test-server subprocess workaround above; that
    // workaround alone doesn't help the runner's *own* parallel workers.
    //
    // A single worker gets the runtime too. Without a handle, `HTTP.request`
    // and friends answer with a Future whose failure only surfaced at the
    // first read of the response — past the `try`/`rescue` around the call —
    // so the same spec caught the error under `--jobs 2` and missed it under
    // `--jobs 1`, and never matched the server, where the call blocks.
    let shared_rt = Some(
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(num_workers.max(1))
            .enable_all()
            .build()
            .expect("Failed to build shared tokio runtime for test workers"),
    );
    let shared_rt_handle = shared_rt.as_ref().map(|rt| rt.handle().clone());

    // Shared work queue, ordered largest-first (LPT scheduling). Workers pop
    // one file at a time so a heavy file can't trap a chunk while peers
    // idle — replaces the old static `test_files.chunks(N)` partition.
    let work_queue: Arc<Mutex<Vec<PathBuf>>> = {
        let mut files = test_files.clone();
        files.sort_by_key(|p| std::cmp::Reverse(fs::metadata(p).map(|m| m.len()).unwrap_or(0)));
        // Workers pop from the end, so reverse so the largest is popped first.
        files.reverse();
        Arc::new(Mutex::new(files))
    };

    let suite_start = web_time::Instant::now();
    std::thread::scope(|s| {
        let mut handles = Vec::new();
        for (worker_idx, env) in worker_envs.iter().take(num_workers).enumerate() {
            let queue = work_queue.clone();
            let preamble_files = model_preamble_files.clone();
            let tracker_clone = tracker.clone();
            let progress = progress.clone();
            let all_results_shared = all_results_shared.clone();
            let rt_handle = shared_rt_handle.clone();
            let env = env.clone();
            let slots = worker_slots.clone();
            let test_dir = test_dir.clone();

            // The stack a served request has: on the default one, a recursion in
            // a spec aborted the whole run before the call-depth limit was met.
            let thread = std::thread::Builder::new()
                .stack_size(solilang::serve::server_constants::worker_stack_bytes());
            let run_files = move || {
                // Under `soli dap` (one worker), this is the thread the
                // debugger stops.
                if solilang::debug::session::attached() {
                    solilang::debug::set_thread_listener(solilang::debug::DEBUGGEE, true);
                }
                if let Some(handle) = rt_handle {
                    solilang::serve::set_tokio_handle(handle);
                }
                solilang::interpreter::builtins::model::db_config::set_database_override(
                    env.database.clone(),
                );
                solilang::db::tenancy::set_test_worker(&env.database);
                if let Some(port) = env.port {
                    solilang::interpreter::builtins::test_server::set_thread_test_server_port(port);
                }
                loop {
                    if solilang::interpreter::builtins::test_progress::fail_fast_tripped() {
                        break;
                    }
                    let file = {
                        let mut q = queue.lock().unwrap();
                        match q.pop() {
                            Some(f) => f,
                            None => break,
                        }
                    };
                    // Mark this worker as running `file`, named by its path
                    // under the tested directory (see `spec_label`).
                    let display_name = spec_label(&file, &test_dir);
                    {
                        let mut slot = slots[worker_idx].lock().unwrap();
                        slot.current_file = Some(display_name);
                        slot.started_at = Some(web_time::Instant::now());
                    }
                    solilang::debug::heap::start_window();
                    solilang::interpreter::builtins::request_helpers::take_large_responses();
                    let start = web_time::Instant::now();
                    let result = fs::read_to_string(&file).map_err(|e| e.to_string());

                    let mut printed = String::new();
                    let (passed, error, assertions) = match result {
                        Ok(source) => {
                            // Every spec gets the app's models, services and
                            // helpers. A file whose name merely contained
                            // "integration" used to be skipped — a leftover from
                            // when that name decided whether the test server
                            // ran — so `integrations_spec.sl` failed on
                            // "Undefined variable 'User'".
                            let preamble_slice: &[(PathBuf, String)] = &preamble_files;
                            if let Some(ref tracker) = tracker_clone {
                                let tracker_guard = tracker.lock().unwrap();
                                tracker_guard.start_test(file.to_string_lossy().as_ref());
                            }
                            let tracker_for_run = tracker_clone.clone();
                            // Per-thread stdout capture — fd-level redirection
                            // (e.g. `gag::BufferRedirect`) deadlocks under
                            // `--jobs > 1` because every worker fights over
                            // the same process stdout fd and the OS pipe
                            // backing the redirect fills.
                            let print_guard =
                                solilang::interpreter::builtins::StdoutCaptureGuard::start();
                            // `--profile`: this worker's samples belong to
                            // this spec file until the next one.
                            solilang::debug::profiler::set_thread_entry(Some(
                                file.to_string_lossy().as_ref(),
                            ));
                            let panic_result =
                                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                    solilang::run_with_path_and_coverage(
                                        &source,
                                        Some(&file),
                                        false,
                                        tracker_for_run.as_ref(),
                                        Some(&file),
                                        preamble_slice,
                                    )
                                }));
                            printed = String::from_utf8_lossy(&print_guard.finish()).into_owned();
                            // `--profile`: charge what is left to this file,
                            // drop any frame a panic left open, and stop
                            // charging until the next file starts (the wait
                            // between files is not this file's time).
                            if solilang::debug::profiler::is_running() {
                                solilang::debug::profiler::set_thread_entry(None);
                                solilang::debug::return_to(0);
                                solilang::debug::profiler::detach_thread();
                            }
                            if let Some(ref tracker) = tracker_clone {
                                let mut tracker_guard = tracker.lock().unwrap();
                                tracker_guard.end_test();
                            }
                            match panic_result {
                                Ok((count, Ok(()))) => (true, String::new(), count),
                                Ok((count, Err(e))) => (false, e.to_string(), count),
                                Err(_) => (
                                    false,
                                    "Test panicked (may require async runtime)".to_string(),
                                    0,
                                ),
                            }
                        }
                        Err(e) => (false, e, 0),
                    };

                    let duration = start.elapsed();

                    {
                        let mut p = progress.lock().unwrap();
                        if passed {
                            p.passed += 1;
                        } else {
                            p.failed += 1;
                        }
                        p.total_assertions += assertions;
                    }

                    {
                        let mut slot = slots[worker_idx].lock().unwrap();
                        slot.current_file = None;
                        slot.started_at = None;
                        slot.files_done += 1;
                        if !passed {
                            slot.files_failed += 1;
                        }
                        slot.last_status = if passed { '✓' } else { '✗' };
                    }

                    let memory = FileMemory {
                        peak: solilang::debug::heap::window_peak(),
                        large_responses:
                            solilang::interpreter::builtins::request_helpers::take_large_responses(),
                    };
                    if truncate_each_file {
                        empty_worker_database(&env.database);
                        for tenant in
                            tenant_databases_on_server(std::slice::from_ref(&env.database))
                        {
                            empty_worker_database(&tenant);
                        }
                    }

                    // Drawn on this thread while the file ran (#694).
                    let frames = solilang::take_test_failure_frames();
                    all_results_shared.lock().unwrap().push((
                        file, passed, error, duration, assertions, frames, printed, memory,
                    ));
                }

                // This worker is done: shut its browser down here rather than
                // leaving it to thread teardown, so the browsers are gone
                // before the suite prints its summary instead of during it.
                solilang::interpreter::builtins::browser::close_browser();
            };
            handles.push(
                thread
                    .spawn_scoped(s, run_files)
                    .expect("Failed to spawn a test worker"),
            );
        }

        for handle in handles {
            handle.join().unwrap();
        }
    });
    let suite_duration = suite_start.elapsed();

    stop_animation.store(true, Ordering::Relaxed);
    if let Some(handle) = anim_handle {
        handle.join().unwrap();
    }

    let (passed, failed, total_assertions_val) = {
        let p = progress.lock().unwrap();
        (p.passed, p.failed, p.total_assertions)
    };
    // The last frame uses the per-file sum, not the live counter: a file that
    // panics has its thread-local count discarded, and the bar must not end on
    // a number the summary below then contradicts. The test tally has no such
    // second source — these counters are the only place it exists.
    let live = solilang::interpreter::builtins::test_progress::snapshot();
    let final_state = ProgressState {
        passed,
        failed,
        total_assertions: total_assertions_val,
        tests_passed: live.tests_passed,
        tests_failed: live.tests_failed,
    };
    let final_icon = if failed > 0 { '✗' } else { '✓' };
    if animate {
        // Final repaint over the animator's last frame. We rewind by the
        // exact line count the animator stored before exiting so the grid
        // doesn't double-print.
        let final_slots: Vec<WorkerSlot> = worker_slots
            .iter()
            .map(|m| m.lock().unwrap().clone())
            .collect();
        let rewind = last_lines_drawn.load(Ordering::Relaxed);
        redraw_grid(&final_slots, &final_state, total_files, final_icon, rewind);
    } else {
        // Non-TTY: just print the bar inline so logs stay readable.
        eprint!(
            "{}\x1b[K",
            // Nothing is redrawn in a log, so nothing needs to fit a width:
            // ask for the full bar and every count.
            render_progress_bar(
                &final_state,
                total_files,
                &final_icon.to_string(),
                usize::MAX,
            )
        );
    }
    eprintln!();

    let mut all_results: Vec<TestResult> = match Arc::try_unwrap(all_results_shared) {
        Ok(mutex) => mutex.into_inner().unwrap(),
        Err(arc) => arc.lock().unwrap().clone(),
    };
    all_results.sort_by(|a, b| a.0.cmp(&b.0));
    if let Err(e) = solilang::performance::finish() {
        eprintln!("Performance report failed. {e}");
        solilang::debug::session::exit(1);
    }

    println!();
    println!();

    // Pre-compute display path for every result so we know the longest name
    // and can align the duration/assertion columns across rows, even when
    // some filenames are longer than the default 40-char padding.
    let display_rows: Vec<String> = all_results
        .iter()
        .map(|(path, _, _, _, _, _, _, _)| {
            let file_name = path.file_name().unwrap_or_default().to_string_lossy();
            match relative_parent(path, &test_dir) {
                Some(parent) => format!("{}/{}", parent, file_name),
                None => file_name.to_string(),
            }
        })
        .collect();
    let name_width = display_rows
        .iter()
        .map(|s| s.chars().count())
        .max()
        .unwrap_or(40)
        .max(40);

    let mut current_dir: Option<PathBuf> = None;
    for ((path, passed_test, error, duration, assertions, frames, printed, memory), display_path) in
        all_results.iter().zip(display_rows.iter())
    {
        let parent = path.parent().unwrap_or(path).to_path_buf();

        if current_dir.as_ref().map(|d| d != &parent).unwrap_or(true) {
            if current_dir.is_some() {
                println!();
            }
            current_dir = Some(parent.clone());
            if let Some(parent_str) = relative_parent(path, &test_dir) {
                println!("{}", parent_str);
            }
        }

        let pad = name_width.saturating_sub(display_path.chars().count());
        let duration_str = format_duration(*duration);
        if *passed_test {
            println!(
                "  {}{} {:>8} {:>6} ✓",
                display_path,
                " ".repeat(pad),
                duration_str,
                assertions
            );
            print_captured_output(printed);
            print_large_responses(&memory.large_responses);
        } else {
            println!(
                "  {}{} {:>8} {:>6} ✗",
                display_path,
                " ".repeat(pad),
                duration_str,
                assertions
            );
            print_captured_output(printed);
            print_large_responses(&memory.large_responses);

            let error_msg = error.trim();
            if error_msg.starts_with("Runtime error:") {
                let body = error_msg.strip_prefix("Runtime error:").unwrap().trim();
                if body.starts_with("Test failed:") {
                    let test_info = body.strip_prefix("Test failed:").unwrap().trim();
                    println!("  ┌─ ✗ {}", test_info);
                    print_failure_frame(frames, test_info, "  │ ");
                    println!("  └─");
                } else if body.contains("tests failed:") {
                    let parts: Vec<&str> = body.splitn(2, "tests failed:").collect();
                    let count = parts[0].trim();
                    let failures = parts[1].trim();
                    println!(
                        "  ┌─ {} test failure{}",
                        count,
                        if count == "1" { "" } else { "s" }
                    );
                    for line in failures.lines() {
                        let line = line.trim();
                        if line.starts_with("- ") {
                            if let Some(rest) = line.strip_prefix("- ") {
                                if let Some(at_pos) = rest.find(": ") {
                                    let test_name = &rest[..at_pos];
                                    let error_detail = &rest[at_pos + 2..];
                                    println!("  │");
                                    println!("  │  ✗ {}", test_name);
                                    println!("  │     → {}", error_detail);
                                    print_failure_frame(frames, rest, "  │     ");
                                } else {
                                    println!("  │  • {}", rest);
                                }
                            }
                        } else {
                            println!("  │ {}", line);
                        }
                    }
                    println!("  └─");
                } else {
                    println!("  ┌─ {}", body);
                    println!("  └─");
                }
            } else {
                let first_line = error_msg.lines().next().unwrap_or(error_msg);
                println!("  ┌─ ✗ {}", first_line);
                for line in error_msg.lines().skip(1) {
                    println!("  │ {}", line);
                }
                println!("  └─");
            }
            println!();
        }
        std::io::stdout().flush().unwrap();
    }

    println!();
    println!("{}", if failed > 0 { "❌ " } else { "✓ " });
    println!(
        "  {} {} passed, {} failed ({} total)",
        passed,
        plural(passed, "file", "files"),
        failed,
        passed + failed
    );
    let mut verified_coverage = None;
    let tests_run = live.tests_run();
    let pending = if live.tests_pending > 0 {
        format!(", {} pending", live.tests_pending)
    } else {
        String::new()
    };
    if live.tests_failed > 0 {
        println!(
            "  {} {}, {} failed{}",
            tests_run,
            plural(tests_run, "test", "tests"),
            live.tests_failed,
            pending
        );
    } else {
        println!(
            "  {} {}{}",
            tests_run,
            plural(tests_run, "test", "tests"),
            pending
        );
    }
    println!("  {} assertions", total_assertions_val);
    print_not_run_reasons();
    let vm_refusals = solilang::interpreter::builtins::test_progress::vm_refusals();
    if vm_refusals > 0 {
        println!(
            "  {} {} the VM refuses (a server runs that code on the tree-walker)",
            vm_refusals,
            plural(vm_refusals, "block", "blocks")
        );
    }
    let empty_tests = solilang::interpreter::builtins::test_progress::empty_tests();
    if empty_tests > 0 {
        println!(
            "  {} {} made no assertions (--require-assertions fails them)",
            empty_tests,
            plural(empty_tests, "test", "tests")
        );
    }
    println!("  Time: {}", format_duration(suite_duration));
    let memories: Vec<&FileMemory> = all_results.iter().map(|result| &result.7).collect();
    print_memory_summary(&memories, &display_rows);
    if let Some(err) = EMPTYING_FAILED.get() {
        println!(
            "  ⚠ SOLI_TEST_TRUNCATE_EACH_FILE: emptying a worker database failed, \
             later files may have seen earlier rows — {}",
            err
        );
    }

    write_test_reports(&app_dir);
    let mut coverage_failed = false;

    if enable_coverage {
        // Fetch coverage from the subprocess test server (controllers,
        // middleware, helpers, routes all execute there — not in this
        // process — so their hits are only visible to the subprocess's
        // global tracker). Merge those hits into the parent tracker so
        // they show up in the combined report. Do this BEFORE killing the
        // child via ChildGuard::drop.
        // Routes the app declares and how often the e2e specs reached each,
        // summed over every worker's test server.
        let mut route_table: Vec<(String, String)> = Vec::new();
        let mut route_hits: std::collections::HashMap<String, u64> =
            std::collections::HashMap::new();
        if needs_test_server {
            if let Some(ref tracker_rc) = tracker {
                for env in &worker_envs {
                    let Some(port) = env.port else { continue };
                    let url = format!("http://127.0.0.1:{}/__coverage__", port);
                    // SEC-080: present the per-process token the runner
                    // handed each child via SOLI_COVERAGE_TOKEN. Without
                    // it the server returns 403, by design — scrapers
                    // outside this process must not be able to read the
                    // coverage dump even if `SOLI_COVERAGE_ENABLED` is set.
                    let mut req = solilang::interpreter::builtins::http_class::ureq_agent()
                        .get(&url)
                        .timeout(Duration::from_secs(5));
                    if let Some(ref token) = coverage_token {
                        req = req.set("X-Coverage-Token", token);
                    }
                    // Every failure below loses one worker's entire server-side
                    // coverage — every controller, view helper and middleware it
                    // ran. Silently, the report just comes out lower, which reads
                    // as "these lines were never executed" and sends you looking
                    // for a test that already exists. Say so instead.
                    let dump = req
                        .call()
                        .map_err(|e| format!("the test server did not answer: {}", e))
                        .and_then(|resp| {
                            resp.into_string()
                                .map_err(|e| format!("unreadable response: {}", e))
                        })
                        .and_then(|text| {
                            serde_json::from_str::<serde_json::Value>(&text)
                                .map_err(|e| format!("malformed JSON: {}", e))
                        })
                        .and_then(|json| {
                            let files = json
                                .get("files")
                                .and_then(|v| v.as_array())
                                .cloned()
                                .ok_or_else(|| "no \"files\" in the dump".to_string())?;
                            merge_route_coverage(
                                json.get("routes"),
                                &mut route_table,
                                &mut route_hits,
                            );
                            Ok(files)
                        });
                    let files = match dump {
                        Ok(files) => files,
                        Err(reason) => {
                            eprintln!(
                                "\x1b[33mWarning:\x1b[0m could not collect server-side coverage \
                                 from the test server on port {} — {}.\n         \
                                 Controller, helper and middleware lines exercised by that \
                                 worker are missing from the report below.",
                                port, reason
                            );
                            continue;
                        }
                    };
                    let files = &files;
                    let mut guard = tracker_rc.lock().unwrap();
                    for f in files {
                        let path = match f.get("path").and_then(|v| v.as_str()) {
                            Some(p) => PathBuf::from(p),
                            None => continue,
                        };
                        if let Some(hits) = f.get("hits").and_then(|v| v.as_array()) {
                            for pair in hits {
                                if let Some(arr) = pair.as_array() {
                                    let line =
                                        arr.first().and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                                    let count = arr.get(1).and_then(|v| v.as_u64()).unwrap_or(0);
                                    for _ in 0..count {
                                        guard.record_line_hit_to_global(&path, line);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        print_route_coverage(&route_table, &route_hits, show_uncovered);
        if let Some(ref tracker_rc) = tracker {
            let coverage = tracker_rc.lock().unwrap().get_aggregated_coverage();

            let coverage_root = fs::canonicalize(&app_dir).unwrap_or_else(|_| app_dir.clone());
            let app_coverage = AggregatedCoverage {
                file_coverages: coverage
                    .file_coverages
                    .iter()
                    .filter(|(path, _)| {
                        let s = path.to_string_lossy();
                        // Hide synthetic preamble files (e.g. "<test-helpers>")
                        // and any file inside the tests directory, regardless of
                        // whether the path is absolute or relative.
                        // The tracker may have made a synthetic path absolute,
                        // so look at its last component too.
                        let synthetic = s.starts_with('<')
                            || path
                                .file_name()
                                .is_some_and(|name| name.to_string_lossy().starts_with('<'));
                        let relative = path
                            .strip_prefix(&coverage_root)
                            .or_else(|_| path.strip_prefix(&app_dir))
                            .unwrap_or(path);
                        !synthetic && !relative.starts_with("tests")
                    })
                    // A file that says `# coverage: off` (the EUI catalogue
                    // `soli new --eui` writes) is code the app carries, not
                    // code it is measured on.
                    .filter(|(path, _)| {
                        !fs::read_to_string(path)
                            .or_else(|_| fs::read_to_string(app_dir.join(path)))
                            .is_ok_and(|source| solilang::coverage::opts_out_of_coverage(&source))
                    })
                    .map(|(path, cov)| (path.clone(), cov.clone()))
                    .collect(),
                test_count: tests_run,
                passed_count: live.tests_passed,
                failed_count: live.tests_failed,
                pending_count: live.tests_pending,
            };

            if app_coverage.file_coverages.is_empty() && coverage.total_lines() == 0 {
                println!("\nCoverage: N/A (no source files found in app/, config/, lib/)");
            } else {
                verified_coverage = Some(app_coverage.total_line_coverage_percent());
                let config = CoverageConfig {
                    enabled: true,
                    output_dir: PathBuf::from("coverage"),
                    formats: output_formats.clone(),
                    threshold: coverage_min,
                    exclude_patterns: Vec::new(),
                    exclude_lines: Vec::new(),
                    show_uncovered,
                    per_test: false,
                    root_dir: Some(app_dir.clone()),
                };
                let reporter = CoverageReporter::new(config);
                // The console reporter prints the verdict. Defer the exit until
                // worker databases and child servers have been cleaned up.
                coverage_failed = coverage_min
                    .is_some_and(|min| app_coverage.total_line_coverage_percent() < min);
                if let Err(e) = reporter.generate_reports(&app_coverage) {
                    coverage_failed = true;
                    eprintln!("\n❌ Coverage report not written: {e}");
                } else {
                    for fmt in &output_formats {
                        match fmt {
                            OutputFormat::Html => {
                                println!("  HTML coverage report: coverage/index.html");
                            }
                            OutputFormat::Json => {
                                println!("  JSON coverage report: coverage/coverage.json");
                            }
                            OutputFormat::Xml => {
                                println!("  Cobertura XML report: coverage/cobertura.xml");
                            }
                            OutputFormat::Console => {}
                        }
                    }
                }
            }
        }
    }

    if enable_coverage {
        clear_global_coverage_tracker();
    }

    // Keep the worker DBs and truncate them. Dropping them made every run
    // rebuild the schema from nothing: SoliDB creates and drops column
    // families one at a time (~175ms each), so an app with a few dozen
    // collections paid ~16s of migrations per run for a 0.7s spec. A kept
    // base DB keeps its `_migrations` rows, and the next run applies only
    // the pending migrations. Stranded databases of wider `--jobs` runs are
    // still swept at start-up. `SOLI_TEST_DROP_DB=1` drops them instead, for
    // a machine where the leftover empty databases matter more than the loop.
    if std::env::var("SOLI_TEST_DROP_DB").as_deref() == Ok("1") {
        database_errors.extend(drop_test_databases(&worker_databases));
    } else {
        database_errors.extend(truncate_test_databases(&worker_databases));
    }
    drop_tenant_test_databases(&worker_databases);

    println!();

    drop(test_server_children);

    // `--profile`: written before the exit below, which skips everything after.
    super::finish_profile();

    let mut gate_failed = failed > 0 || coverage_failed;
    // Where a database is required (CI), one that cannot be reset is a failure:
    // the specs ran on rows they did not write, or on none.
    if solilang::platform::test_skip::is_required("solidb") {
        for error in &database_errors {
            eprintln!("❌ {error}");
        }
        gate_failed |= !database_errors.is_empty();
    }
    if let Some(max) = max_pending.filter(|max| live.tests_pending > *max) {
        eprintln!(
            "❌ {} {} did not run; --max-pending allows {}.",
            live.tests_pending,
            plural(live.tests_pending, "test", "tests"),
            max
        );
        gate_failed = true;
    }
    if tests_run == 0 && failed == 0 {
        if strict {
            eprintln!("❌ No test ran (--strict).");
            gate_failed = true;
        } else {
            eprintln!("⚠ No test ran (--strict fails this).");
        }
    }
    if needs_test_server {
        for log in (0..num_workers).map(test_server_log) {
            if gate_failed {
                println!("Test server log: {log}");
            } else if let Err(error) = fs::remove_file(&log) {
                eprintln!("⚠ could not remove {log}: {error}");
            }
        }
    }
    // The parent verifier reads counters directly, never a spec's printed output.
    if std::env::var("SOLI_VERIFY_RUN").as_deref() == Ok("1") {
        let mut summary = serde_json::json!({"tests":tests_run,"pending":live.tests_pending,
            "assertions":total_assertions_val,"empty":empty_tests,"failed":failed,
            "browser_skipped":browser_specs_skipped,"db_errors":database_errors.len(),"coverage":verified_coverage});
        if ci_junit {
            summary["cases"] =
                serde_json::Value::Array(solilang::interpreter::builtins::test_report::ci_cases());
        }
        if std::fs::File::create_new(".soli-verify-summary")
            .and_then(|file| serde_json::to_writer(file, &summary).map_err(std::io::Error::other))
            .is_err()
        {
            solilang::debug::session::exit(2);
        }
    }
    if gate_failed {
        solilang::debug::session::exit(1);
    }
}

/// `--reporter=…`: write what the run met, and say where.
fn write_test_reports(app_dir: &Path) {
    use solilang::interpreter::builtins::test_report;
    let Some((formats, dir)) = test_report::requested() else {
        return;
    };
    let toml = fs::read_to_string(app_dir.join("soli.toml"))
        .ok()
        .and_then(|text| text.parse::<toml::Value>().ok());
    let ref_url = toml
        .as_ref()
        .and_then(|toml| toml.get("test")?.get("ref_url")?.as_str())
        .map(str::to_string);
    let title = toml
        .as_ref()
        .and_then(|toml| {
            let title = toml.get("test").and_then(|test| test.get("report_title"));
            title.or_else(|| toml.get("package")?.get("name"))?.as_str()
        })
        .map(str::to_string)
        .or_else(|| {
            app_dir
                .canonicalize()
                .ok()?
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
        })
        .unwrap_or_else(|| "Application".to_string());
    let options = test_report::ReportOptions {
        formats,
        dir: dir.unwrap_or_else(|| app_dir.join("tmp/test-report")),
        ref_url,
        title,
    };
    match test_report::write_reports(&options) {
        Ok(paths) => {
            for path in paths {
                println!("  Report: {}", test_report::display_file(&path));
            }
        }
        Err(error) => eprintln!("⚠ Report not written: {error}"),
    }
}

/// `[test] strict` in the project's `soli.toml`, then `SOLI_TEST_STRICT=1`.
fn strict_by_default(app_dir: &Path) -> bool {
    let configured = fs::read_to_string(app_dir.join("soli.toml"))
        .ok()
        .and_then(|text| text.parse::<toml::Value>().ok())
        .and_then(|toml| toml.get("test")?.get("strict")?.as_bool());
    configured.unwrap_or_else(|| {
        matches!(
            std::env::var("SOLI_TEST_STRICT").as_deref(),
            Ok("1" | "true" | "yes")
        )
    })
}

/// Where the test server of worker `index` writes. Named after this process:
/// two suites running at once wrote to the same file, and the log one of them
/// reported could be the other's.
fn test_server_log(index: usize) -> String {
    std::env::temp_dir()
        .join(format!(
            "soli_test_server_{}_w{}.log",
            std::process::id(),
            index
        ))
        .to_string_lossy()
        .into_owned()
}

/// The end of a test server's log: why it did not start.
fn print_server_log_tail(path: &str) {
    const LINES: usize = 20;
    let Ok(log) = fs::read_to_string(path) else {
        return;
    };
    let lines: Vec<&str> = log.lines().filter(|l| !l.trim().is_empty()).collect();
    if lines.is_empty() {
        return;
    }
    eprintln!("The end of its log ({path}):");
    for line in &lines[lines.len().saturating_sub(LINES)..] {
        eprintln!("  │ {line}");
    }
}

/// Why tests did not run, under the count: a skip nobody reads is a test
/// nobody runs.
fn print_not_run_reasons() {
    const SHOWN: usize = 10;
    let reasons = solilang::interpreter::builtins::test_progress::not_run_reasons();
    for (reason, count) in reasons.iter().take(SHOWN) {
        let line = reason.lines().next().unwrap_or_default();
        let shown: String = line.chars().take(100).collect();
        let cut = if shown.len() < line.len() { "…" } else { "" };
        println!("  {:>6} {}{}", count, shown, cut);
    }
    if reasons.len() > SHOWN {
        println!("         and {} other reasons", reasons.len() - SHOWN);
    }
}

fn base_test_database() -> String {
    std::env::var("SOLIDB_DATABASE").unwrap_or_else(|_| "default".to_string())
}

/// Returns one DB name per worker, derived from `SOLIDB_DATABASE`. With a
/// single worker the base name is used as-is; with multiple workers each
/// worker gets `{stem}_w{i}{suffix}` so the `_test` / `_spec` marker stays
/// at the end. App code commonly gates test-only behaviour on
/// `SOLIDB_DATABASE.ends_with("_test")`; the previous `{base}_w{i}` shape
/// (e.g. `tasks_test_w1`) silently masked the suffix on workers 1+ and
/// produced wildly different timings between `--jobs 1` and parallel runs.
fn worker_database_names(num_workers: usize, base_database_name: &str) -> Vec<String> {
    let base = if base_database_name.ends_with("_spec") || base_database_name.ends_with("_test") {
        base_database_name.to_string()
    } else {
        format!("{}_spec", base_database_name)
    };
    if num_workers <= 1 {
        return vec![base];
    }
    let suffix = if base.ends_with("_test") {
        "_test"
    } else {
        "_spec"
    };
    let stem = &base[..base.len() - suffix.len()];
    let mut names = vec![base.clone()];
    names.extend((1..num_workers).map(|i| format!("{}_w{}{}", stem, i, suffix)));
    names
}

/// `SOLI_TEST_SOLIDB_HOST` sends a machine's test runs to their own SoliDB,
/// whatever `.env.test` says. `.env.test` is committed and names the SoliDB CI
/// starts (`localhost:6745`); on a workstation that port is usually the dev
/// instance, shared with every `soli serve --dev` — and a suite that creates,
/// truncates and drops databases there runs at its pace, not the test's
/// (measured: 50 creates, 545 ms on a busy dev instance, 20 ms on a fresh one).
/// Set in the shell, never in a file: CI does not set it and keeps `.env.test`.
fn apply_test_solidb_host_override() {
    if let Ok(host) = std::env::var("SOLI_TEST_SOLIDB_HOST") {
        let host = host.trim();
        if !host.is_empty() {
            // SAFETY: single-threaded here — called right after
            // `load_env_files`, before any worker or server is spawned.
            unsafe { std::env::set_var("SOLIDB_HOST", host) };
        }
    }
}

/// The collection the migration runner records applied versions in. A reset
/// never truncates it: those rows are what lets a kept base database apply
/// only its pending migrations instead of replaying all of them.
const MIGRATIONS_COLLECTION: &str = "_migrations";

/// Bring the base test database up to the app's schema by applying its
/// pending migrations.
///
/// The base DB's collections are the template every sibling worker DB is
/// created from. Without migrations a collection existed only once a spec
/// had written to it, and a query that read a collection nothing had written
/// yet (an activity feed over ten collections) answered *CollectionNotFound*.
/// Running `db/migrations` here builds the schema production has.
///
/// The database is kept between runs and its `_migrations` rows survive the
/// reset, so a fresh database replays every migration once and later runs
/// apply only the new ones — usually none, for the cost of one query.
///
/// Rows a migration seeds are truncated afterwards — the baseline is "every
/// collection, no rows". `Ok(None)`: nothing was applied (no migrations, or
/// none pending). `Ok(Some(message))`: migrations ran and the summary to print.
fn migrate_base_database(
    app_dir: &Path,
    host: &str,
    auth_header: &Option<String>,
    database: &str,
) -> Result<Option<String>, String> {
    let migrations_dir = app_dir.join("db/migrations");
    let has_migrations = std::fs::read_dir(&migrations_dir)
        .map(|entries| {
            entries
                .flatten()
                .any(|entry| entry.path().extension().is_some_and(|ext| ext == "sl"))
        })
        .unwrap_or(false);
    if !has_migrations {
        return Ok(None);
    }

    let mut config = solilang::migration::DbConfig::new(host, database);
    if let (Ok(user), Ok(pass)) = (
        std::env::var("SOLIDB_USERNAME"),
        std::env::var("SOLIDB_PASSWORD"),
    ) {
        config = config.with_auth(&user, &pass);
    }
    let started = web_time::Instant::now();
    let runner = solilang::migration::MigrationRunner::new(config, app_dir).quiet(true);
    let result = runner.migrate_up()?;
    if result.applied.is_empty() {
        return Ok(None);
    }

    let collections = list_collections(host, auth_header, database)
        .ok()
        .flatten()
        .unwrap_or_default();
    let rows: Vec<(String, String)> = collections
        .into_iter()
        .filter(|(name, _)| name != MIGRATIONS_COLLECTION)
        .collect();
    let errors = truncate_collections(host, auth_header, database, &rows);
    if let Some(first) = errors.first() {
        eprintln!("  ⚠ {} — {} (seeded rows may remain)", database, first);
    }
    Ok(Some(format!(
        "{} ({}ms, {} collection(s))",
        result.message,
        started.elapsed().as_millis(),
        rows.len()
    )))
}

/// Apply the base database's pending migrations, rebuilding it once when
/// they fail on a database kept from an earlier run.
///
/// A kept database can disagree with its migrations: one an older runner
/// left without its `_migrations` rows replays every migration against the
/// collections already there, and an edited migration may no longer apply
/// over what its first version built. Dropping it and migrating from nothing
/// is what every run used to do, so the fallback costs a single slow run.
/// A failure on a database that was just created is reported and the run
/// goes on: the lazy path still creates collections on first write.
fn migrate_test_base_database(
    app_dir: &Path,
    host: &str,
    auth_header: &Option<String>,
    database: &str,
    freshly_created: bool,
) {
    let report = |outcome: Result<Option<String>, String>| match outcome {
        Ok(Some(summary)) => println!("  ✓ {} migrated: {}", database, summary),
        Ok(None) => {}
        Err(err) => eprintln!(
            "  ⚠ {} — migrations failed, collections will be created on first write: {}",
            database, err
        ),
    };

    match migrate_base_database(app_dir, host, auth_header, database) {
        Err(err) if !freshly_created => {
            println!(
                "  ⚠ {} — migrations failed on the kept database, rebuilding it: {}",
                database, err
            );
            let rebuilt = drop_database(host, auth_header, database)
                .and_then(|()| prepare_test_database(host, auth_header, database, &[]));
            match rebuilt {
                Ok(_) => report(migrate_base_database(app_dir, host, auth_header, database)),
                Err(err) => eprintln!("  ✗ {} — rebuild failed: {}", database, err),
            }
        }
        outcome => report(outcome),
    }
}

fn test_db_host() -> String {
    std::env::var("SOLIDB_HOST").unwrap_or_else(|_| "http://localhost:6745".to_string())
}

fn test_db_auth_header() -> Option<String> {
    match (
        std::env::var("SOLIDB_USERNAME"),
        std::env::var("SOLIDB_PASSWORD"),
    ) {
        (Ok(user), Ok(pass)) => {
            use base64::Engine;
            let encoded =
                base64::engine::general_purpose::STANDARD.encode(format!("{}:{}", user, pass));
            Some(format!("Basic {}", encoded))
        }
        _ => None,
    }
}

/// Returns what went wrong, one line per database: specs against one that was
/// not reset read another run's rows.
fn ensure_test_databases(db_names: &[String], app_dir: &Path) -> Vec<String> {
    let mut errors: Vec<String> = Vec::new();
    let databases: Vec<&String> = db_names.iter().filter(|name| *name != "default").collect();
    if databases.is_empty() {
        return errors;
    }

    let host = test_db_host();
    println!(
        "Resetting {} test database(s) on {}...",
        databases.len(),
        host
    );
    let auth_header = test_db_auth_header();

    // Reset the base worker DB first: its collection list becomes the
    // template for newly-created sibling worker DBs. Pre-creating the
    // collections here — before any spec runs — matters because SoliDB
    // serializes collection creation engine-wide (~180ms each, an OPTIONS
    // file rewrite per RocksDB column family op). Left to the lazy
    // auto-create path, a first `--jobs 16` run creates hundreds of
    // collections in the middle of requests and random specs blow past
    // the 10s HTTP timeouts.
    let base_database = databases[0];
    let base_started = web_time::Instant::now();
    let base_outcome = prepare_test_database(&host, &auth_header, base_database, &[]);
    print_reset_outcome(base_database, base_started.elapsed(), &base_outcome);
    errors.extend(reset_error(base_database, &base_outcome));
    if let Ok((detail, _)) = &base_outcome {
        let freshly_created = detail == "created" || detail.starts_with("recreated");
        migrate_test_base_database(app_dir, &host, &auth_header, base_database, freshly_created);
    }

    let template_collections: Vec<(String, String)> =
        list_collections(&host, &auth_header, base_database)
            .ok()
            .flatten()
            .unwrap_or_default();

    // Remaining worker DBs in parallel — independent operations on
    // distinct names, no shared state. The reset guarantees a row-free
    // baseline because `before_each` only clears collections the test
    // file knows about; without it, rows written by past runs (or by a
    // freshly added test) would leak across runs and cause
    // non-deterministic failures.
    let mut pending_creates: Vec<(String, Vec<(String, String)>)> = Vec::new();
    if databases.len() > 1 {
        std::thread::scope(|s| {
            let handles: Vec<_> = databases[1..]
                .iter()
                .map(|database| {
                    let host = &host;
                    let auth_header = &auth_header;
                    let template_collections = &template_collections;
                    s.spawn(move || {
                        let started = web_time::Instant::now();
                        let outcome = prepare_test_database(
                            host,
                            auth_header,
                            database,
                            template_collections,
                        );
                        (*database, started.elapsed(), outcome)
                    })
                })
                .collect();

            for handle in handles {
                let (database, elapsed, outcome) = handle.join().unwrap();
                print_reset_outcome(database, elapsed, &outcome);
                errors.extend(reset_error(database, &outcome));
                if let Ok((_, missing)) = outcome {
                    if !missing.is_empty() {
                        pending_creates.push((database.clone(), missing));
                    }
                }
            }
        });
    }

    // Create missing collections through ONE sequential queue. SoliDB
    // serializes column-family creation engine-wide (each is an OPTIONS
    // file rewrite, ~200ms+), so parallel creates only pile requests up
    // behind the lock until they time out client-side. Sequential is the
    // same total server time without the queueing failures. This is a
    // one-time cost per new worker DB; later runs truncate instead.
    let total_creates: usize = pending_creates.iter().map(|(_, names)| names.len()).sum();
    if total_creates > 0 {
        println!(
            "Creating {} missing collection(s) (one-time setup for new worker DBs)...",
            total_creates
        );
        let create_started = web_time::Instant::now();
        let mut created = 0usize;
        for (database, names) in &pending_creates {
            for (name, collection_type) in names {
                match create_collection(&host, &auth_header, database, name, collection_type) {
                    Ok(()) => created += 1,
                    // Not fatal: the lazy auto-create path covers any
                    // collection we fail to pre-create here.
                    Err(err) => println!("  ⚠ {}/{}: {}", database, name, err),
                }
            }
        }
        println!(
            "  ✓ {}/{} collection(s) created ({}ms)",
            created,
            total_creates,
            create_started.elapsed().as_millis()
        );
    }
    // Counters first: declaring one creates its unique index, which the index
    // copy then finds by name and leaves alone. The other way round, the copy
    // would create that index bare and the declaration would collide with it.
    copy_template_counters(
        &host,
        &auth_header,
        base_database,
        &databases[1..],
        &template_collections,
    );
    copy_template_indexes(
        &host,
        &auth_header,
        base_database,
        &databases[1..],
        &template_collections,
    );
    println!();
    errors
}

/// Give every sibling worker DB the counter fields the base DB has.
///
/// A migration's `db.create_counter` runs on the base DB alone, like its
/// indexes. Without this, a collection numbered by SoliDB in the base DB was a
/// plain collection on the other workers: an insert took no number there, and
/// a spec reading the number failed or passed depending on which worker ran
/// it. A counter a worker already has (409) is left as it is, so a DB kept from
/// an earlier run converges the same way a new one does. A server older
/// than SoliDB 2.12 has no counters route: the listing fails and nothing is
/// copied.
fn copy_template_counters(
    host: &str,
    auth_header: &Option<String>,
    base_database: &str,
    workers: &[&String],
    template_collections: &[(String, String)],
) {
    if workers.is_empty() {
        return;
    }
    let template: Vec<(&str, Vec<serde_json::Value>)> = template_collections
        .iter()
        .filter_map(|(name, _)| {
            let counters = list_counters(host, auth_header, base_database, name).ok()?;
            (!counters.is_empty()).then_some((name.as_str(), counters))
        })
        .collect();
    if template.is_empty() {
        return;
    }

    let started = web_time::Instant::now();
    let mut created = 0usize;
    let mut errors: Vec<String> = Vec::new();
    for worker in workers {
        for (collection, counters) in &template {
            for counter in counters {
                let field = counter["field"].as_str().unwrap_or("?");
                match create_counter(host, auth_header, worker, collection, counter) {
                    Ok(true) => created += 1,
                    Ok(false) => {}
                    Err(err) => {
                        errors.push(format!("{}/{}.{}: {}", worker, collection, field, err))
                    }
                }
            }
        }
    }
    if created > 0 {
        println!(
            "  ✓ {} counter(s) copied from {} to {} worker DB(s) ({}ms)",
            created,
            base_database,
            workers.len(),
            started.elapsed().as_millis()
        );
    }
    // Not fatal: a spec that needs a missing counter fails on its own.
    for err in errors.iter().take(3) {
        println!("  ⚠ {}", err);
    }
    if errors.len() > 3 {
        println!("  ⚠ … and {} more counter error(s)", errors.len() - 3);
    }
}

/// The counter fields of one collection, as SoliDB lists them (`field`,
/// `start`, `reset`, `prefix`, … and `state`).
fn list_counters(
    host: &str,
    auth_header: &Option<String>,
    database: &str,
    collection: &str,
) -> Result<Vec<serde_json::Value>, String> {
    let agent = solilang::interpreter::builtins::http_class::ureq_agent();
    let url = format!(
        "{}/_api/database/{}/collection/{}/counters",
        host, database, collection
    );
    let mut req = agent.get(&url);
    if let Some(auth) = auth_header {
        req = req.set("Authorization", auth);
    }
    let body = req
        .call()
        .map_err(|err| format!("list counters failed: {}", err))?
        .into_string()
        .map_err(|err| format!("list counters failed: {}", err))?;
    let json: serde_json::Value =
        serde_json::from_str(&body).map_err(|err| format!("list counters failed: {}", err))?;
    Ok(json["counters"].as_array().cloned().unwrap_or_default())
}

/// The declaration that recreates a listed counter elsewhere: its options,
/// starting where the base DB's counter stands (`state.next`, else `start`).
/// `node` is left out — it names a node of the base DB's cluster — and so are
/// the read-only `index` and `state`, and every option the listing gives as
/// null.
fn counter_declaration(counter: &serde_json::Value) -> serde_json::Value {
    let mut payload = serde_json::Map::new();
    for key in [
        "field", "reset", "timezone", "prefix", "suffix", "padding", "durable",
    ] {
        if let Some(value) = counter.get(key).filter(|value| !value.is_null()) {
            payload.insert(key.to_string(), value.clone());
        }
    }
    let start = counter["state"]["next"]
        .as_u64()
        .or_else(|| counter["start"].as_u64());
    if let Some(start) = start {
        payload.insert("start".to_string(), serde_json::json!(start));
    }
    serde_json::Value::Object(payload)
}

/// Declare one listed counter on another database. `Ok(false)` when the
/// worker already has it (409).
fn create_counter(
    host: &str,
    auth_header: &Option<String>,
    database: &str,
    collection: &str,
    counter: &serde_json::Value,
) -> Result<bool, String> {
    let agent = solilang::interpreter::builtins::http_class::ureq_agent();
    let url = format!(
        "{}/_api/database/{}/collection/{}/counters",
        host, database, collection
    );
    let mut req = agent.post(&url).set("Content-Type", "application/json");
    if let Some(auth) = auth_header {
        req = req.set("Authorization", auth);
    }
    match req.send_string(&counter_declaration(counter).to_string()) {
        Ok(_) => Ok(true),
        Err(ureq::Error::Status(409, _)) => Ok(false),
        Err(err) => Err(format!("create counter failed: {}", err)),
    }
}

/// Give every sibling worker DB the indexes the base DB has.
///
/// Worker DBs are built from the base DB's collection list alone, so the
/// indexes its migrations create — unique ones included — existed only in the
/// base DB: a spec inserting a duplicate value failed on worker 0 and passed
/// on the others, and which one ran it changed with the file count. An index
/// a worker already has, by name, is left as it is, so a DB kept from
/// an earlier run converges the same way a new one does.
fn copy_template_indexes(
    host: &str,
    auth_header: &Option<String>,
    base_database: &str,
    workers: &[&String],
    template_collections: &[(String, String)],
) {
    if workers.is_empty() {
        return;
    }
    let template: Vec<(&str, Vec<serde_json::Value>)> = template_collections
        .iter()
        .filter_map(|(name, _)| {
            let indexes = list_indexes(host, auth_header, base_database, name).ok()?;
            (!indexes.is_empty()).then_some((name.as_str(), indexes))
        })
        .collect();
    if template.is_empty() {
        return;
    }

    let started = web_time::Instant::now();
    let mut created = 0usize;
    let mut errors: Vec<String> = Vec::new();
    for worker in workers {
        for (collection, indexes) in &template {
            let existing: std::collections::HashSet<String> =
                list_indexes(host, auth_header, worker, collection)
                    .unwrap_or_default()
                    .iter()
                    .filter_map(|index| index["name"].as_str().map(str::to_string))
                    .collect();
            for index in indexes {
                let Some(name) = index["name"].as_str() else {
                    continue;
                };
                if existing.contains(name) {
                    continue;
                }
                match create_index(host, auth_header, worker, collection, index) {
                    Ok(()) => created += 1,
                    Err(err) => errors.push(format!("{}/{}.{}: {}", worker, collection, name, err)),
                }
            }
        }
    }
    if created > 0 {
        println!(
            "  ✓ {} index(es) copied from {} to {} worker DB(s) ({}ms)",
            created,
            base_database,
            workers.len(),
            started.elapsed().as_millis()
        );
    }
    // Not fatal: a spec that needs a missing index fails on its own, and
    // the others still run.
    for err in errors.iter().take(3) {
        println!("  ⚠ {}", err);
    }
    if errors.len() > 3 {
        println!("  ⚠ … and {} more index error(s)", errors.len() - 3);
    }
}

/// The indexes of one collection, as SoliDB lists them (`name`, `fields`,
/// `index_type`, `unique`, …). Vector indexes live on another route and are
/// not included.
fn list_indexes(
    host: &str,
    auth_header: &Option<String>,
    database: &str,
    collection: &str,
) -> Result<Vec<serde_json::Value>, String> {
    let agent = solilang::interpreter::builtins::http_class::ureq_agent();
    let url = format!("{}/_api/database/{}/index/{}", host, database, collection);
    let mut req = agent.get(&url);
    if let Some(auth) = auth_header {
        req = req.set("Authorization", auth);
    }
    let body = req
        .call()
        .map_err(|err| format!("list indexes failed: {}", err))?
        .into_string()
        .map_err(|err| format!("list indexes failed: {}", err))?;
    let json: serde_json::Value =
        serde_json::from_str(&body).map_err(|err| format!("list indexes failed: {}", err))?;
    Ok(json["indexes"].as_array().cloned().unwrap_or_default())
}

/// Recreate one listed index on another database. The listing reports the
/// type as `index_type` ("Hash", "Persistent", …); the create route takes it
/// lowercased as `type`. 409 (already exists) counts as success.
fn create_index(
    host: &str,
    auth_header: &Option<String>,
    database: &str,
    collection: &str,
    index: &serde_json::Value,
) -> Result<(), String> {
    let index_type = index["index_type"]
        .as_str()
        .or_else(|| index["type"].as_str())
        .unwrap_or("hash")
        .to_ascii_lowercase();
    let payload = serde_json::json!({
        "name": index["name"],
        "type": index_type,
        "fields": index["fields"],
        "unique": index["unique"].as_bool().unwrap_or(false),
    });
    let agent = solilang::interpreter::builtins::http_class::ureq_agent();
    let url = format!("{}/_api/database/{}/index/{}", host, database, collection);
    let mut req = agent.post(&url).set("Content-Type", "application/json");
    if let Some(auth) = auth_header {
        req = req.set("Authorization", auth);
    }
    match req.send_string(&payload.to_string()) {
        Ok(_) | Err(ureq::Error::Status(409, _)) => Ok(()),
        Err(err) => Err(format!("create index failed: {}", err)),
    }
}

/// A 401 with no configured credentials is the normal state for a project that
/// doesn't use SoliDB (a pure-language suite), not a failure — the setup path
/// already reports it as a skip, and the teardown must agree rather than end
/// every such run with a warning.
fn is_missing_credentials(err: &str) -> bool {
    err.contains("status code 401") && std::env::var("SOLIDB_USERNAME").is_err()
}

/// Outcome of preparing one worker DB: human-readable detail plus the
/// `(name, type)` collections still to create through the sequential queue.
type PrepareOutcome = Result<(String, Vec<(String, String)>), String>;

/// The failure of a reset. Missing credentials are none: a project that does
/// not use SoliDB has none to give.
fn reset_error(database: &str, outcome: &PrepareOutcome) -> Option<String> {
    match outcome {
        Err(err) if !is_missing_credentials(err) => {
            Some(format!("{database} was not reset: {err}"))
        }
        _ => None,
    }
}

fn print_reset_outcome(database: &str, elapsed: std::time::Duration, outcome: &PrepareOutcome) {
    match outcome {
        Ok((detail, missing)) if missing.is_empty() => {
            println!("  ✓ {} {} ({}ms)", database, detail, elapsed.as_millis())
        }
        Ok((detail, missing)) => println!(
            "  ✓ {} {} ({}ms, {} collection(s) to create)",
            database,
            detail,
            elapsed.as_millis(),
            missing.len()
        ),
        // 401 without configured credentials is the normal state for
        // projects that don't use SoliDB (e.g. pure-language suites) —
        // note it dimly instead of flagging a failure.
        Err(err) if is_missing_credentials(err) => {
            println!(
                "  - {} skipped (SoliDB credentials not configured)",
                database
            )
        }
        Err(err) => println!(
            "  ✗ {} — {} (tests against this DB may fail)",
            database, err
        ),
    }
}

/// Reset one worker database to an empty baseline.
///
/// Truncating every collection (a RocksDB range tombstone, ~1-25ms each,
/// issued in parallel) is dramatically cheaper than dropping the database:
/// SoliDB drops the underlying column families one at a time with a manifest
/// fsync each (~175ms per collection — 7+ seconds on a 41-collection app
/// DB). So when the database already exists we truncate its collections and
/// only create the database when it's missing. Collections left behind by
/// removed tests survive as empty shells, which is harmless — the baseline
/// we need is "no rows", not "no collections". Set `SOLI_TEST_FRESH_DB=1`
/// to force the old drop+recreate when a schema-level reset is wanted
/// (e.g. after reworking migrations or indexes).
///
/// `_migrations` keeps its rows: they tell the next `migrate_up` which
/// versions this database already has.
///
/// The suite keeps its worker DBs on the way out ([`truncate_test_databases`]),
/// so the "already exists" branch below is the usual one; it creates only
/// on the first run, or after `SOLI_TEST_DROP_DB=1`.
fn prepare_test_database(
    host: &str,
    auth_header: &Option<String>,
    database: &str,
    template_collections: &[(String, String)],
) -> PrepareOutcome {
    let agent = solilang::interpreter::builtins::http_class::ureq_agent();
    let with_auth = |mut req: ureq::Request| {
        if let Some(auth) = auth_header {
            req = req.set("Authorization", auth);
        }
        req
    };

    if std::env::var("SOLI_TEST_FRESH_DB").as_deref() == Ok("1") {
        // Drop errors are expected (404 when the DB doesn't exist yet) —
        // only the create result matters.
        let drop_url = format!("{}/_api/database/{}", host, database);
        let _ = with_auth(agent.delete(&drop_url)).call();
        create_test_database(host, &with_auth, database)?;
        return Ok((
            "recreated (SOLI_TEST_FRESH_DB)".to_string(),
            template_collections.to_vec(),
        ));
    }

    let Some(existing) = list_collections(host, auth_header, database)? else {
        // First run: the database doesn't exist yet. The template
        // collections get created afterwards through the sequential
        // create queue, so they don't get auto-created one by one in
        // the middle of specs.
        create_test_database(host, &with_auth, database)?;
        return Ok(("created".to_string(), template_collections.to_vec()));
    };

    // A collection whose type diverges from the base DB's (e.g. a "blob"
    // collection that was pre-created as plain "document" by an older
    // runner) can't be repaired by truncate — drop it and queue a
    // correctly-typed recreate.
    let template_types: std::collections::HashMap<&str, &str> = template_collections
        .iter()
        .map(|(name, collection_type)| (name.as_str(), collection_type.as_str()))
        .collect();
    let (mismatched, keep): (Vec<_>, Vec<_>) = existing.iter().partition(|(name, actual_type)| {
        template_types
            .get(name.as_str())
            .is_some_and(|expected| *expected != actual_type.as_str())
    });

    for (name, _) in &mismatched {
        let delete_url = format!("{}/_api/database/{}/collection/{}", host, database, name);
        with_auth(agent.delete(&delete_url))
            .call()
            .map_err(|err| format!("drop mistyped {} failed: {}", name, err))?;
    }

    let keep_collections: Vec<(String, String)> = keep
        .iter()
        .filter(|(name, _)| name != MIGRATIONS_COLLECTION)
        .map(|collection| (*collection).clone())
        .collect();
    let truncate_errors = truncate_collections(host, auth_header, database, &keep_collections);

    if let Some(first_error) = truncate_errors.first() {
        return Err(format!(
            "{} ({} of {} truncates failed)",
            first_error,
            truncate_errors.len(),
            keep_collections.len()
        ));
    }

    // Converge on the base DB's schema: a worker DB that predates a newly
    // added model would otherwise auto-create the collection mid-spec.
    let existing_names: std::collections::HashSet<&str> =
        keep.iter().map(|(name, _)| name.as_str()).collect();
    let missing: Vec<(String, String)> = template_collections
        .iter()
        .filter(|(name, _)| !existing_names.contains(name.as_str()))
        .cloned()
        .collect();

    let mut detail = if keep_collections.is_empty() {
        "already empty".to_string()
    } else {
        format!("truncated {} collection(s)", keep_collections.len())
    };
    if !mismatched.is_empty() {
        detail.push_str(&format!(", dropped {} mistyped", mismatched.len()));
    }
    Ok((detail, missing))
}

/// Truncate the given collections of one database in parallel. A truncate is
/// a cheap RocksDB range tombstone (~1-25ms each), so issuing them
/// concurrently keeps the wall time at roughly the slowest single collection.
/// Returns the per-collection error strings (empty on full success).
fn truncate_collections(
    host: &str,
    auth_header: &Option<String>,
    database: &str,
    collections: &[(String, String)],
) -> Vec<String> {
    let agent = solilang::interpreter::builtins::http_class::ureq_agent();
    let with_auth = |mut req: ureq::Request| {
        if let Some(auth) = auth_header {
            req = req.set("Authorization", auth);
        }
        req
    };
    std::thread::scope(|s| {
        let handles: Vec<_> = collections
            .iter()
            .map(|(collection, _)| {
                let with_auth = &with_auth;
                s.spawn(move || {
                    let truncate_url = format!(
                        "{}/_api/database/{}/collection/{}/truncate",
                        host, database, collection
                    );
                    with_auth(agent.put(&truncate_url))
                        .call()
                        .map(|_| ())
                        .map_err(|err| format!("truncate {} failed: {}", collection, err))
                })
            })
            .collect();
        handles
            .into_iter()
            .filter_map(|handle| handle.join().unwrap().err())
            .collect()
    })
}

/// Drop each worker DB once the suite finishes (`SOLI_TEST_DROP_DB=1`), so a
/// machine running many projects doesn't accumulate one empty `*_spec`
/// database per worker per app. The drops are issued in parallel; the server
/// still serialises them, so the tail grows with the number of worker DBs and
/// with each one's collection count — and the next run replays every
/// migration. The default is [`truncate_test_databases`].
fn drop_test_databases(db_names: &[String]) -> Vec<String> {
    // `worker_database_names` only ever produces `_test` / `_spec` names, but
    // this is an irreversible delete against whatever `SOLIDB_HOST` points at
    // — so the suffix is re-checked here rather than trusted.
    let databases: Vec<&String> = db_names
        .iter()
        .filter(|name| *name != "default" && (name.ends_with("_test") || name.ends_with("_spec")))
        .collect();
    if databases.is_empty() {
        return Vec::new();
    }
    let host = test_db_host();
    let auth_header = test_db_auth_header();
    let started = web_time::Instant::now();

    let mut errors: Vec<String> = std::thread::scope(|s| {
        let handles: Vec<_> = databases
            .iter()
            .map(|database| {
                let host = &host;
                let auth_header = &auth_header;
                s.spawn(move || drop_database(host, auth_header, database).err())
            })
            .collect();
        handles
            .into_iter()
            .filter_map(|handle| handle.join().unwrap())
            .collect()
    });

    if errors.iter().all(|err| is_missing_credentials(err)) && !errors.is_empty() {
        println!("  - post-suite drop skipped (SoliDB credentials not configured)");
    } else if let Some(first_error) = errors.iter().find(|err| !is_missing_credentials(err)) {
        // Non-fatal: the next run's `ensure_test_databases` recreates whatever
        // survived, and a leftover DB costs nothing but disk.
        println!(
            "⚠ post-suite drop had {} error(s); first: {}",
            errors
                .iter()
                .filter(|err| !is_missing_credentials(err))
                .count(),
            first_error
        );
    } else {
        println!(
            "Dropped {} test database(s) ({}ms)",
            databases.len(),
            started.elapsed().as_millis()
        );
    }
    errors.retain(|err| !is_missing_credentials(err));
    errors
}

/// This app's worker databases that no run will reuse, out of `all` — every
/// database the server holds — given the `current` run's names.
///
/// Only `{stem}_w{N}{suffix}` names built from *this* run's own base are
/// candidates, so a sweep can never reach another application's data however
/// the server is shared. The base database itself is never a candidate:
/// `ensure_test_databases` resets it, and it is the one name a developer may
/// deliberately have pointed something else at.
fn orphaned_worker_databases(all: &[String], current: &[String]) -> Vec<String> {
    let Some(base) = current.first() else {
        return Vec::new();
    };
    let suffix = if base.ends_with("_test") {
        "_test"
    } else if base.ends_with("_spec") {
        "_spec"
    } else {
        return Vec::new();
    };
    let prefix = format!("{}_w", &base[..base.len() - suffix.len()]);
    all.iter()
        .filter(|name| {
            // Long enough to hold a worker number between the two ends.
            name.len() > prefix.len() + suffix.len()
                && name.starts_with(&prefix)
                && name.ends_with(suffix)
                && name[prefix.len()..name.len() - suffix.len()]
                    .chars()
                    .all(|c| c.is_ascii_digit())
                && !current.iter().any(|in_use| in_use == *name)
        })
        .cloned()
        .collect()
}

/// Every database the server holds, or `None` when it cannot be asked — no
/// server, no credentials, an answer that will not parse. A sweep that
/// cannot see the list simply does not happen: it is a tidy-up, never a
/// precondition for running the suite.
fn list_databases(host: &str, auth_header: &Option<String>) -> Option<Vec<String>> {
    let agent = solilang::interpreter::builtins::http_class::ureq_agent();
    let mut req = agent.get(&format!("{}/_api/databases", host));
    if let Some(auth) = auth_header {
        req = req.set("Authorization", auth);
    }
    let body: serde_json::Value = req.call().ok()?.into_json().ok()?;
    Some(
        body.get("databases")?
            .as_array()?
            .iter()
            .filter_map(|name| name.as_str().map(str::to_owned))
            .collect(),
    )
}

/// The tenant databases of this app's test runs, out of `all`: the names
/// [`solilang::db::tenancy::test_database`] makes under this run's workers, or
/// under those of a run that had more of them. Nothing else can have such a
/// name — this feeds an irreversible delete.
fn tenant_test_databases(all: &[String], workers: &[String]) -> Vec<String> {
    use solilang::db::tenancy::TEST_MARKER;
    let owners: Vec<String> = all
        .iter()
        .filter_map(|name| name.split_once(TEST_MARKER))
        .map(|(owner, _)| owner.to_string())
        .collect();
    let stranded = orphaned_worker_databases(&owners, workers);
    all.iter()
        .filter(|name| {
            name.split_once(TEST_MARKER).is_some_and(|(owner, rest)| {
                !rest.is_empty()
                    && (owner.ends_with("_test") || owner.ends_with("_spec"))
                    && (workers.iter().any(|w| w == owner) || stranded.iter().any(|w| w == owner))
            })
        })
        .cloned()
        .collect()
}

/// [`tenant_test_databases`], of the ones the server holds. An application with
/// no SoliDB database per tenant has none, and the server is not asked.
fn tenant_databases_on_server(workers: &[String]) -> Vec<String> {
    use solilang::db::{tenancy, Adapter};
    let templates = solilang::db::registry()
        .connections
        .values()
        .any(|spec| spec.adapter == Adapter::Solidb && tenancy::is_template(spec));
    if !templates {
        return Vec::new();
    }
    let all = list_databases(&test_db_host(), &test_db_auth_header()).unwrap_or_default();
    tenant_test_databases(&all, workers)
}

/// Drop the tenant databases of this app's test runs.
fn drop_tenant_test_databases(workers: &[String]) {
    let tenants = tenant_databases_on_server(workers);
    let host = test_db_host();
    let auth_header = test_db_auth_header();
    let errors: Vec<String> = tenants
        .iter()
        .filter_map(|database| drop_database(&host, &auth_header, database).err())
        .collect();
    if let Some(first) = errors.iter().find(|err| !is_missing_credentials(err)) {
        println!(
            "⚠ tenant database drop had {} error(s); first: {}",
            errors.len(),
            first
        );
    } else if !tenants.is_empty() && errors.is_empty() {
        println!("Dropped {} tenant test database(s)", tenants.len());
    }
}

/// Drop this app's stranded worker databases from earlier runs.
///
/// The post-suite drop only knows the databases of the run it is ending, so
/// it cannot collect what an interrupted run left behind, nor the extra
/// workers of a run made with a wider `--jobs`. Left alone they accumulate:
/// one SoliDB dev instance reached 117 abandoned databases and 7.8 GB,
/// holding every SST file open and burning half a core on compaction that
/// never caught up. Sweeping at the *start* of a run rather than the end is
/// what makes the cleanup survive a `Ctrl-C`, a timeout, or a panic.
fn sweep_orphaned_worker_databases(current: &[String]) {
    let host = test_db_host();
    let auth_header = test_db_auth_header();
    let Some(all) = list_databases(&host, &auth_header) else {
        return;
    };
    let orphans = orphaned_worker_databases(&all, current);
    if orphans.is_empty() {
        return;
    }
    let started = web_time::Instant::now();
    let errors: Vec<String> = orphans
        .iter()
        .filter_map(|database| drop_database(&host, &auth_header, database).err())
        .collect();
    if errors.is_empty() {
        println!(
            "Swept {} stranded worker database(s) from an earlier run ({}ms)",
            orphans.len(),
            started.elapsed().as_millis()
        );
    } else if let Some(first) = errors.iter().find(|err| !is_missing_credentials(err)) {
        println!("⚠ sweep had {} error(s); first: {}", errors.len(), first);
    }
}

fn drop_database(host: &str, auth_header: &Option<String>, database: &str) -> Result<(), String> {
    let agent = solilang::interpreter::builtins::http_class::ureq_agent();
    let url = format!("{}/_api/database/{}", host, database);
    let mut req = agent.delete(&url);
    if let Some(auth) = auth_header {
        req = req.set("Authorization", auth);
    }
    match req.call() {
        Ok(_) | Err(ureq::Error::Status(404, _)) => Ok(()),
        Err(err) => Err(format!("{}: drop failed: {}", database, err)),
    }
}

/// Truncate every collection in each worker DB once the suite finishes,
/// leaving them row-free for the next run and for any manual DB inspection
/// in between. Unlike a drop (~500ms/DB serialised on the server), truncate
/// is a cheap parallel range tombstone, so the post-suite tail stays small.
fn truncate_test_databases(db_names: &[String]) -> Vec<String> {
    let databases: Vec<&String> = db_names.iter().filter(|name| *name != "default").collect();
    if databases.is_empty() {
        return Vec::new();
    }
    let host = test_db_host();
    let auth_header = test_db_auth_header();
    let started = web_time::Instant::now();

    let mut errors: Vec<String> = std::thread::scope(|s| {
        let handles: Vec<_> = databases
            .iter()
            .map(|database| {
                let host = &host;
                let auth_header = &auth_header;
                s.spawn(move || {
                    // A missing DB (None) or a list error means nothing to
                    // truncate — surface only real list errors.
                    match list_collections(host, auth_header, database) {
                        Ok(Some(collections)) => {
                            let collections: Vec<(String, String)> = collections
                                .into_iter()
                                .filter(|(name, _)| name != MIGRATIONS_COLLECTION)
                                .collect();
                            truncate_collections(host, auth_header, database, &collections)
                        }
                        Ok(None) => Vec::new(),
                        Err(err) => vec![format!("{}: {}", database, err)],
                    }
                })
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|handle| handle.join().unwrap())
            .collect()
    });

    if errors.iter().all(|err| is_missing_credentials(err)) && !errors.is_empty() {
        println!("  - post-suite truncate skipped (SoliDB credentials not configured)");
    } else if let Some(first_error) = errors.iter().find(|err| !is_missing_credentials(err)) {
        // Non-fatal: the next run's `ensure_test_databases` resets anyway.
        println!(
            "⚠ post-suite truncate had {} error(s); first: {}",
            errors
                .iter()
                .filter(|err| !is_missing_credentials(err))
                .count(),
            first_error
        );
    } else {
        println!(
            "Truncated {} test database(s) ({}ms)",
            databases.len(),
            started.elapsed().as_millis()
        );
    }
    errors.retain(|err| !is_missing_credentials(err));
    errors
}

/// List a database's collections as `(name, type)` pairs — type is
/// "document", "edge", or "blob" and MUST survive into pre-created
/// worker-DB collections (a blob upload against a "document"-typed
/// collection is a 400). `Ok(None)` means the database doesn't exist.
fn list_collections(
    host: &str,
    auth_header: &Option<String>,
    database: &str,
) -> Result<Option<Vec<(String, String)>>, String> {
    let agent = solilang::interpreter::builtins::http_class::ureq_agent();
    let list_url = format!("{}/_api/database/{}/collection", host, database);
    let mut req = agent.get(&list_url);
    if let Some(auth) = auth_header {
        req = req.set("Authorization", auth);
    }
    let response = match req.call() {
        Ok(response) => response,
        Err(ureq::Error::Status(404, _)) => return Ok(None),
        Err(err) => return Err(format!("list collections failed: {}", err)),
    };
    let body = response
        .into_string()
        .map_err(|err| format!("list collections failed: {}", err))?;
    let json: serde_json::Value =
        serde_json::from_str(&body).map_err(|err| format!("list collections failed: {}", err))?;
    Ok(Some(
        json["collections"]
            .as_array()
            .map(|entries| {
                entries
                    .iter()
                    .filter_map(|entry| {
                        let name = entry["name"].as_str()?.to_string();
                        let collection_type =
                            entry["type"].as_str().unwrap_or("document").to_string();
                        Some((name, collection_type))
                    })
                    .collect()
            })
            .unwrap_or_default(),
    ))
}

/// Create one collection with an explicit type. 409 (already exists)
/// counts as success.
fn create_collection(
    host: &str,
    auth_header: &Option<String>,
    database: &str,
    collection: &str,
    collection_type: &str,
) -> Result<(), String> {
    let agent = solilang::interpreter::builtins::http_class::ureq_agent();
    let create_url = format!("{}/_api/database/{}/collection", host, database);
    let payload = format!(
        r#"{{"name":"{}","type":"{}"}}"#,
        collection, collection_type
    );
    let mut req = agent
        .post(&create_url)
        .set("Content-Type", "application/json");
    if let Some(auth) = auth_header.as_ref() {
        req = req.set("Authorization", auth);
    }
    match req.send_string(&payload) {
        Ok(_) | Err(ureq::Error::Status(409, _)) => Ok(()),
        Err(err) => Err(format!("create failed: {}", err)),
    }
}

fn create_test_database(
    host: &str,
    with_auth: &dyn Fn(ureq::Request) -> ureq::Request,
    database: &str,
) -> Result<(), String> {
    let agent = solilang::interpreter::builtins::http_class::ureq_agent();
    let create_url = format!("{}/_api/database", host);
    let payload = format!(r#"{{"name":"{}"}}"#, database);
    with_auth(
        agent
            .post(&create_url)
            .set("Content-Type", "application/json"),
    )
    .send_string(&payload)
    .map_err(|err| format!("create failed: {}", err))?;
    Ok(())
}

/// What `soli test` runs with no path: `tests/`, and the specs that live in
/// the slices of `app/features/` beside the code they test. `tests/` alone
/// when neither exists, so the error names the usual folder.
fn default_test_paths(root: &Path) -> Vec<PathBuf> {
    let tests = root.join("tests");
    let features = root.join("app").join("features");
    let mut paths = Vec::new();
    if tests.exists() || !features.is_dir() {
        paths.push(tests);
    }
    if features.is_dir() {
        paths.push(features);
    }
    paths
}

/// Whether a file found under a directory `soli test` was given is a spec.
/// Under `tests/` every `.sl` is one; under the application's `app/`
/// (`soli test app/features`) only a `*_spec.sl` is — the models, handlers
/// and jobs beside it are what it tests.
fn is_spec_file(file: &Path, app_dir: &Path) -> bool {
    let app = app_dir.join("app");
    let inside_app = file.starts_with(&app)
        || file
            .canonicalize()
            .ok()
            .zip(app.canonicalize().ok())
            .is_some_and(|(file, app)| file.starts_with(app));
    !inside_app
        || file
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.ends_with("_spec.sl"))
}

pub fn collect_test_files(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();

    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file() && path.extension().map(|e| e == "sl").unwrap_or(false) {
                files.push(path);
            } else if path.is_dir() {
                let dir_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
                if dir_name.starts_with('.') || dir_name.starts_with('_') {
                    continue;
                }
                files.extend(collect_test_files(&path));
            }
        }
    }

    files
}

// Preserve the first spelling for reports, using the resolved path for identity.
fn deduplicate_test_files(files: &mut Vec<PathBuf>) {
    let mut seen = std::collections::HashSet::new();
    files.retain(|p| seen.insert(p.canonicalize().unwrap_or_else(|_| p.clone())));
}

/// Whether a spec drives a browser, and so needs `--browser`.
///
/// The marker is a `browser` directory anywhere in the path, which covers both
/// `tests/browser/nav_spec.sl` and the fixture-app shape
/// `tests-e2e/browser/specs/nav_spec.sl`. A directory rather than a filename
/// suffix because browser specs come with fixtures and helpers that want to
/// live beside them.
pub fn is_browser_spec(path: &Path) -> bool {
    path.components()
        .any(|component| component.as_os_str() == "browser")
}

/// Check a browser is installed, with a message that says what to do if not.
fn check_browser_available() -> Result<(), String> {
    if solilang::interpreter::builtins::browser::uses_playwright() {
        return Ok(());
    }
    if solilang::platform::browser::find_chrome().is_some() {
        return Ok(());
    }
    if let Some(configured) = solilang::platform::browser::chrome_path_override() {
        return Err(format!(
            "Error: {} points at '{}', which is not an executable file.",
            solilang::platform::browser::CHROME_PATH_ENV,
            configured
        ));
    }
    Err(format!(
        "Error: --browser needs Chrome or Chromium, and none was found.\n\
         Looked for: {}\n\
         Install one, or set {} to a browser somewhere else.",
        solilang::platform::browser::CHROMIUM_BINARIES.join(", "),
        solilang::platform::browser::CHROME_PATH_ENV,
    ))
}

/// Like `collect_test_files`, but also picks up `.slv` view templates. Used by
/// `soli lint` so that directory linting covers views, not just `.sl` sources.
pub fn collect_lint_files(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();

    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file() {
                let lintable = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|ext| ext == "sl" || ext == "slv")
                    .unwrap_or(false);
                if lintable {
                    files.push(path);
                }
            } else if path.is_dir() {
                let dir_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
                if dir_name.starts_with('.') || dir_name.starts_with('_') {
                    continue;
                }
                files.extend(collect_lint_files(&path));
            }
        }
    }

    files
}

fn register_app_source_lines(tracker: &mut CoverageTracker, app_dir: &Path) {
    let source_dirs = [
        app_dir.join("app"),
        app_dir.join("config"),
        app_dir.join("lib"),
    ];

    for source_dir in &source_dirs {
        if source_dir.is_dir() {
            collect_and_register_sources(tracker, source_dir);
        }
    }
}

/// The spec client's request functions. Served code has globals of the same
/// names (the route DSL), so `test_dsl_globals`, which lists only what the
/// test environment adds, does not name them.
const SPEC_REQUEST_VERBS: [&str; 8] = [
    "get", "post", "put", "patch", "delete", "head", "options", "request",
];

/// Whether `source` declares a top-level `def` named after a function of the
/// test DSL (`get`, `delete`, `assigns`…), which it would replace in a spec.
/// Shadowing a runtime builtin is left alone: the server loads the file over
/// the same builtins, and the EUI catalogue does it on purpose. Unparseable
/// source counts as yes: it is left for the run to report, not preloaded.
fn redefines_builtin(source: &str) -> bool {
    let Ok(tokens) = solilang::lexer::Scanner::new(source).scan_tokens() else {
        return true;
    };
    let Ok(program) = solilang::parser::Parser::new(tokens).parse() else {
        return true;
    };
    program.statements.iter().any(|stmt| {
        matches!(&stmt.kind, solilang::ast::StmtKind::Function(decl)
            if SPEC_REQUEST_VERBS.contains(&decl.name.as_str())
                || solilang::types::runtime_globals::test_dsl_globals().contains(&decl.name))
    })
}

fn collect_and_register_sources(tracker: &mut CoverageTracker, dir: &Path) {
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                collect_and_register_sources(tracker, &path);
            } else if path.extension().map(|e| e == "sl").unwrap_or(false) {
                if let Ok(source) = fs::read_to_string(&path) {
                    tracker.register_executable_lines_from_source(&path, &source);
                }
            }
        }
    }
}

/// What memory a spec file cost the runner.
#[derive(Clone, Default)]
struct FileMemory {
    /// The most its worker held above where it stood when the file started:
    /// the app code loaded for it, its records, the response bodies it read.
    peak: u64,
    /// The test-client responses above `LARGE_RESPONSE_BYTES` it received.
    large_responses: Vec<String>,
}

/// A spec file whose peak reaches this is listed under the suite's summary.
/// A file of an app of 100k lines peaks near 100 MB (the app is loaded anew
/// for every file), so this flags the outliers only.
const HEAVY_FILE_BYTES: u64 = 256 * 1024 * 1024;

/// The large responses a spec file received, under its row.
fn print_large_responses(notes: &[String]) {
    for note in notes {
        println!("  │ ⚠ {}", note);
    }
}

/// The runner's peak memory, and the spec files that cost it the most when
/// any reached [`HEAVY_FILE_BYTES`].
fn print_memory_summary(memories: &[&FileMemory], display_rows: &[String]) {
    let peak = peak_rss_bytes();
    if let Some(peak) = peak {
        println!(
            "  Memory: {} peak (runner)",
            solilang::debug::heap::format_bytes(peak)
        );
    }
    let mut heavy: Vec<(u64, &String)> = memories
        .iter()
        .zip(display_rows)
        .map(|(memory, name)| (memory.peak, name))
        .filter(|(peak, _)| *peak >= HEAVY_FILE_BYTES)
        .collect();
    if heavy.is_empty() {
        return;
    }
    heavy.sort_by_key(|(peak, _)| std::cmp::Reverse(*peak));
    let width = heavy
        .iter()
        .take(5)
        .map(|(_, name)| name.chars().count())
        .max()
        .unwrap_or(0);
    println!("  Heaviest spec files (memory held at most while each ran):");
    for (peak, name) in heavy.iter().take(5) {
        println!(
            "    {}{}  {:>8}",
            name,
            " ".repeat(width.saturating_sub(name.chars().count())),
            solilang::debug::heap::format_bytes(*peak)
        );
    }
    if heavy.len() > 5 {
        println!(
            "    … and {} more above {}",
            heavy.len() - 5,
            solilang::debug::heap::format_bytes(HEAVY_FILE_BYTES)
        );
    }
}

/// The most memory this process has held at once, from the kernel.
#[cfg(unix)]
fn peak_rss_bytes() -> Option<u64> {
    // SAFETY: `getrusage` fills the struct it is handed and keeps no pointer.
    let usage = unsafe {
        let mut usage: libc::rusage = std::mem::zeroed();
        if libc::getrusage(libc::RUSAGE_SELF, &mut usage) != 0 {
            return None;
        }
        usage
    };
    let max_rss = u64::try_from(usage.ru_maxrss).ok()?;
    // Kilobytes on Linux, bytes on macOS.
    if cfg!(target_os = "macos") {
        Some(max_rss)
    } else {
        Some(max_rss * 1024)
    }
}

#[cfg(not(unix))]
fn peak_rss_bytes() -> Option<u64> {
    None
}

/// The first failure to empty a worker database between files, reported once
/// under the summary rather than in the middle of the live display.
static EMPTYING_FAILED: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Empty the collections of `database` that hold rows
/// (`SOLI_TEST_TRUNCATE_EACH_FILE=1`), keeping `_migrations`. Only the
/// collections with rows are truncated: a file touches a few of an app's
/// dozens, and the listing already counts each one's rows.
fn empty_worker_database(database: &str) {
    if database == "default" {
        return;
    }
    let host = test_db_host();
    let auth_header = test_db_auth_header();
    let collections = match list_collections_with_rows(&host, &auth_header, database) {
        Ok(collections) => collections,
        Err(err) => {
            let _ = EMPTYING_FAILED.set(err);
            return;
        }
    };
    if collections.is_empty() {
        return;
    }
    let errors = truncate_collections(&host, &auth_header, database, &collections);
    if let Some(first) = errors.into_iter().next() {
        let _ = EMPTYING_FAILED.set(first);
    }
}

/// The collections of `database` that hold at least one row, `_migrations`
/// excepted, as `truncate_collections` takes them.
fn list_collections_with_rows(
    host: &str,
    auth_header: &Option<String>,
    database: &str,
) -> Result<Vec<(String, String)>, String> {
    let agent = solilang::interpreter::builtins::http_class::ureq_agent();
    let mut req = agent.get(&format!("{}/_api/database/{}/collection", host, database));
    if let Some(auth) = auth_header {
        req = req.set("Authorization", auth);
    }
    let body = req
        .call()
        .map_err(|err| format!("{}: list collections failed: {}", database, err))?
        .into_string()
        .map_err(|err| format!("{}: list collections failed: {}", database, err))?;
    let json: serde_json::Value = serde_json::from_str(&body)
        .map_err(|err| format!("{}: list collections failed: {}", database, err))?;
    Ok(collections_with_rows(&json))
}

/// The non-empty collections of a collection listing, `_migrations` excepted.
/// A collection whose listing carries no count is kept: emptying it costs
/// little, leaving rows behind is what this mode exists to prevent.
fn collections_with_rows(listing: &serde_json::Value) -> Vec<(String, String)> {
    listing["collections"]
        .as_array()
        .map(|entries| {
            entries
                .iter()
                .filter(|entry| entry["count"].as_u64().is_none_or(|count| count > 0))
                .filter_map(|entry| {
                    let name = entry["name"].as_str()?;
                    (name != MIGRATIONS_COLLECTION).then(|| {
                        let kind = entry["type"].as_str().unwrap_or("document");
                        (name.to_string(), kind.to_string())
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// What a spec file printed, under its row in the report, one `│ ` per line
/// so it reads as belonging to that file.
fn print_captured_output(printed: &str) {
    let printed = printed.trim_end();
    if printed.is_empty() {
        return;
    }
    for line in printed.lines() {
        println!("  │ {}", line);
    }
}

/// The code frame of the failing test `failure` (`"<test name>: <error>"`)
/// names, indented under its box line — nothing when the test's error had no
/// location to draw (#694).
fn print_failure_frame(frames: &[(String, String)], failure: &str, indent: &str) {
    let frame = frames
        .iter()
        .filter(|(name, _)| {
            failure
                .strip_prefix(name.as_str())
                .is_some_and(|rest| rest.starts_with(": "))
        })
        .max_by_key(|(name, _)| name.len());
    if let Some((_, frame)) = frame {
        for line in frame.trim_end().lines() {
            println!("{indent}{line}");
        }
    }
}

/// Fold one test server's `"routes"` dump (`{"all": [[label, handler], …],
/// "hits": {label: n}}`) into the run's: every server holds the same table.
fn merge_route_coverage(
    dump: Option<&serde_json::Value>,
    table: &mut Vec<(String, String)>,
    hits: &mut std::collections::HashMap<String, u64>,
) {
    let Some(dump) = dump else {
        return;
    };
    if table.is_empty() {
        if let Some(all) = dump.get("all").and_then(|v| v.as_array()) {
            for entry in all {
                let label = entry.get(0).and_then(|v| v.as_str());
                let handler = entry.get(1).and_then(|v| v.as_str());
                if let (Some(label), Some(handler)) = (label, handler) {
                    table.push((label.to_string(), handler.to_string()));
                }
            }
        }
    }
    if let Some(counts) = dump.get("hits").and_then(|v| v.as_object()) {
        for (label, count) in counts {
            *hits.entry(label.clone()).or_insert(0) += count.as_u64().unwrap_or(0);
        }
    }
}

/// The share of the app's routes the e2e specs reached, and the ones they
/// did not (the first ten, every one with `--show-uncovered`).
fn print_route_coverage(
    table: &[(String, String)],
    hits: &std::collections::HashMap<String, u64>,
    show_all: bool,
) {
    if table.is_empty() {
        return;
    }
    let missed: Vec<&(String, String)> = table
        .iter()
        .filter(|(label, _)| hits.get(label).copied().unwrap_or(0) == 0)
        .collect();
    let covered = table.len() - missed.len();
    println!(
        "\nRoute coverage: {:.1}% ({}/{} routes reached by e2e specs)",
        route_coverage_percent(covered, table.len()),
        covered,
        table.len()
    );
    if missed.is_empty() {
        return;
    }
    let width = missed
        .iter()
        .map(|(label, _)| label.len())
        .max()
        .unwrap_or(0);
    let shown = if show_all {
        missed.len()
    } else {
        missed.len().min(10)
    };
    println!("  Not reached:");
    for (label, handler) in &missed[..shown] {
        println!("    {label:<width$}  {handler}");
    }
    if shown < missed.len() {
        println!(
            "    … and {} more (--show-uncovered lists them all)",
            missed.len() - shown
        );
    }
}

fn route_coverage_percent(covered: usize, total: usize) -> f64 {
    if total == 0 {
        return 100.0;
    }
    covered as f64 * 100.0 / total as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emptying_between_files_truncates_only_the_collections_with_rows() {
        let listing = serde_json::json!({ "collections": [
            { "name": "users", "count": 3, "type": "document" },
            { "name": "posts", "count": 0, "type": "document" },
            { "name": "files", "count": 1, "type": "blob" },
            { "name": "_migrations", "count": 12, "type": "document" },
            { "name": "uncounted", "type": "edge" },
        ]});
        assert_eq!(
            collections_with_rows(&listing),
            vec![
                ("users".to_string(), "document".to_string()),
                ("files".to_string(), "blob".to_string()),
                ("uncounted".to_string(), "edge".to_string()),
            ]
        );
        assert!(collections_with_rows(&serde_json::json!({})).is_empty());
    }

    #[test]
    fn a_controller_that_shadows_the_spec_dsl_is_not_preloaded() {
        assert!(redefines_builtin("def delete(req)\n  req\nend\n"));
        assert!(redefines_builtin("def get(req)\n  req\nend\n"));
        assert!(!redefines_builtin(
            "def counter(event_data)\n  event_data\nend\n"
        ));
        assert!(!redefines_builtin(
            "class PostsController < Controller\n  def delete\n  end\nend\n"
        ));
    }

    #[test]
    fn seconds_keep_their_leading_zero_hundredths() {
        // 1.05s printed as "1.5s": the hundredths were not zero-padded.
        assert_eq!(format_duration(Duration::from_millis(1050)), "1.05s");
        assert_eq!(format_duration(Duration::from_millis(2500)), "2.50s");
        assert_eq!(format_duration(Duration::from_micros(999)), "999µs");
        assert_eq!(format_duration(Duration::from_micros(1_499)), "1ms");
    }

    /// Visible width of a rendered row: the ANSI SGR sequences it is built
    /// from occupy no cells.
    fn visible_width(s: &str) -> usize {
        let mut n = 0;
        let mut chars = s.chars();
        while let Some(c) = chars.next() {
            if c == '\x1b' {
                for e in chars.by_ref() {
                    if e == 'm' {
                        break;
                    }
                }
            } else {
                n += 1;
            }
        }
        n
    }

    fn slot_running(id: usize, file: &str, done: usize) -> WorkerSlot {
        let mut slot = WorkerSlot::new(id);
        slot.current_file = Some(file.to_string());
        slot.started_at = Some(web_time::Instant::now());
        slot.files_done = done;
        slot
    }

    /// A row that reaches the last column makes an auto-margin terminal wrap
    /// it, and a wrapped row throws off the `\x1b[{n}F` rewind in
    /// `redraw_grid` — the grid then stacks a fresh copy of itself on every
    /// tick instead of repainting in place. So: every row, every width, at
    /// least one spare column.
    #[test]
    fn worker_rows_never_reach_the_last_column() {
        let long = "dossiers_individuels_admin_integration";
        for width in 20..200usize {
            for done in [0usize, 9, 1234] {
                let row = render_worker_row(&slot_running(0, long, done), 40, 6, width, '⠧', false);
                assert!(
                    visible_width(&row) < width,
                    "worker row is {} cells wide at term_width {}",
                    visible_width(&row),
                    width
                );
            }
        }
    }

    /// A worker row names the spec by its folder, so two parts of a split
    /// spec — or two same-stem specs in different folders — can be told apart.
    #[test]
    fn spec_label_keeps_the_folder_under_the_tested_directory() {
        let tests = Path::new("tests");
        assert_eq!(
            spec_label(Path::new("tests/controllers/api/api_debit_spec.sl"), tests),
            "controllers/api/api_debit_spec"
        );
        assert_eq!(
            spec_label(Path::new("tests/unit_spec.sl"), tests),
            "unit_spec"
        );
        assert_eq!(
            spec_label(Path::new("tests/models/user_test.sl"), tests),
            "models/user"
        );
    }

    /// `Path::parent` of a bare filename is `Some("")`: the report must not
    /// turn that into a folder called "" and print `/file_spec.sl`.
    #[test]
    fn relative_parent_is_none_at_the_top_of_the_tested_directory() {
        let dir = Path::new("tests/system/architecture");
        assert_eq!(
            relative_parent(
                Path::new("tests/system/architecture/architecture_forme_spec.sl"),
                dir
            ),
            None
        );
        assert_eq!(
            relative_parent(Path::new("tests/system/architecture/deep/x_spec.sl"), dir),
            Some("deep".to_string())
        );
    }

    /// Squeezed, a row drops leading folders, never the filename.
    #[test]
    fn a_narrow_worker_row_keeps_the_end_of_the_path() {
        let path = "controllers/referentiel_import/referentiel_import_depart_spec";
        let row = render_worker_row(&slot_running(0, path, 0), 40, 6, 40, '⠧', false);
        assert!(row.contains("…"), "expected a truncated path in {row:?}");
        assert!(
            row.contains("depart_spec"),
            "the filename was cut from {row:?}"
        );
        assert_eq!(truncate_chars_left("abcdef", 4), "…def");
        assert_eq!(truncate_chars_left("abc", 4), "abc");
    }

    #[test]
    fn aggregate_bar_never_reaches_the_last_column() {
        let state = ProgressState {
            passed: 12,
            failed: 3,
            total_assertions: 4096,
            tests_passed: 812,
            tests_failed: 7,
        };
        for width in 20..200usize {
            let bar = render_progress_bar(&state, 40, "⠧", width);
            assert!(
                visible_width(&bar) < width,
                "aggregate bar is {} cells wide at term_width {}",
                visible_width(&bar),
                width
            );
        }
    }

    /// The point of the layout: the filename gets the cells the bar and the
    /// counts do not need, and never falls to a stub while the row still has
    /// room. The old layout pinned the bar at 14 cells and left the name with
    /// its 4-char floor on any terminal under 37 columns.
    #[test]
    fn narrow_terminals_spend_their_cells_on_the_filename() {
        let long = "dossiers_individuels_admin_integration";
        // How many characters of the name survived truncation — its end, now
        // that a squeezed row keeps the filename rather than the folders.
        let name_at = |width: usize| {
            let row = render_worker_row(&slot_running(0, long, 9), 40, 6, width, '⠧', false);
            let plain: String = {
                let mut out = String::new();
                let mut chars = row.chars();
                while let Some(c) = chars.next() {
                    if c == '\x1b' {
                        for e in chars.by_ref() {
                            if e == 'm' {
                                break;
                            }
                        }
                    } else {
                        out.push(c);
                    }
                }
                out
            };
            (0..=long.chars().count())
                .rev()
                .find(|n| {
                    let prefix: String = long.chars().take(*n).collect();
                    let suffix: String = long.chars().skip(long.chars().count() - *n).collect();
                    plain.contains(&prefix) || plain.contains(&suffix)
                })
                .unwrap_or(0)
        };
        // Was 4 (the floor) on every terminal under 37 columns.
        assert!(
            name_at(37) >= 18,
            "a 37-column row should show ~20 chars of the name, showed {}",
            name_at(37)
        );
        assert!(name_at(60) >= 26, "showed {}", name_at(60));
        // Wide enough for all 38 characters, so none of it is cut.
        assert_eq!(name_at(100), long.chars().count());
    }

    /// Lay out an application: a manifest, `app/`, `config/`, and specs at
    /// `tests/` and `tests/browser/`.
    fn app_tree() -> tempfile::TempDir {
        let dir = tempfile::TempDir::new().unwrap();
        let root = dir.path();
        std::fs::write(root.join("soli.toml"), "[package]\n").unwrap();
        std::fs::create_dir_all(root.join("app/controllers")).unwrap();
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::create_dir_all(root.join("tests/browser")).unwrap();
        std::fs::write(root.join("tests/browser/home_spec.sl"), "").unwrap();
        std::fs::write(root.join("tests/unit_spec.sl"), "").unwrap();
        dir
    }

    #[test]
    fn overlapping_test_targets_preserve_the_first_path() -> std::io::Result<()> {
        let path = std::env::current_dir()?;
        let relative = std::path::PathBuf::from("./Cargo.toml");
        let mut files = vec![relative.clone(), path.join("Cargo.toml")];
        super::deduplicate_test_files(&mut files);
        assert_eq!(files, vec![relative]);
        Ok(())
    }

    /// The regression. `is_browser_spec` recognises a browser spec by a path
    /// component named `browser`, so they have to live in `tests/browser/` —
    /// and counting one parent off that directory landed on `tests`, where
    /// there is no `.env.test` and never was.
    #[test]
    fn resolve_app_dir_finds_the_root_from_a_nested_spec_dir() {
        let dir = app_tree();
        let root = dir.path();
        assert_eq!(resolve_app_dir(&root.join("tests/browser"), false), root);
        assert_eq!(
            resolve_app_dir(&root.join("tests/browser/home_spec.sl"), true),
            root
        );
    }

    /// A spec in a slice of `app/features/` belongs to the app above `app/`,
    /// marker or not.
    #[test]
    fn resolve_app_dir_finds_the_root_above_a_slice() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        std::fs::create_dir_all(root.join("app/features/billing/pay"))?;
        assert_eq!(resolve_app_dir(&root.join("app/features"), false), root);
        assert_eq!(
            resolve_app_dir(&root.join("app/features/billing/pay/pay_spec.sl"), true),
            root
        );
        Ok(())
    }

    /// The layouts that already worked keep working, now for a better reason.
    #[test]
    fn resolve_app_dir_finds_the_root_from_the_usual_layouts() {
        let dir = app_tree();
        let root = dir.path();
        assert_eq!(resolve_app_dir(root, false), root);
        assert_eq!(resolve_app_dir(&root.join("tests"), false), root);
        assert_eq!(
            resolve_app_dir(&root.join("tests/unit_spec.sl"), true),
            root
        );
    }

    /// An application without a manifest is still an application.
    #[test]
    fn resolve_app_dir_accepts_app_beside_config_without_a_manifest() {
        let dir = app_tree();
        let root = dir.path();
        std::fs::remove_file(root.join("soli.toml")).unwrap();
        assert_eq!(resolve_app_dir(&root.join("tests/browser"), false), root);
    }

    /// `tests/` on its own is not a root, or the walk would stop one short of
    /// the thing it is looking for.
    #[test]
    fn a_tests_directory_is_not_an_app_root() {
        let dir = app_tree();
        assert!(!is_app_root(&dir.path().join("tests")));
        assert!(!is_app_root(&dir.path().join("tests/browser")));
        assert!(is_app_root(dir.path()));
    }

    /// No marker anywhere above: the old level counting still answers, which
    /// is what the four cases below depend on.
    #[test]
    fn resolve_app_dir_falls_back_when_no_marker_is_found() {
        let dir = tempfile::TempDir::new().unwrap();
        let specs = dir.path().join("tests");
        std::fs::create_dir_all(&specs).unwrap();
        std::fs::write(specs.join("foo.sl"), "").unwrap();
        assert_eq!(resolve_app_dir(&specs.join("foo.sl"), true), dir.path());
        assert_eq!(resolve_app_dir(&specs, false), dir.path());
    }

    #[test]
    fn resolve_app_dir_bare_filename() {
        // `foo.sl` — no parent components, falls through to ".".
        assert_eq!(
            resolve_app_dir(Path::new("foo.sl"), true),
            PathBuf::from(".")
        );
    }

    #[test]
    fn resolve_app_dir_relative_spec_in_tests_dir() {
        // The bug case: `tests/foo.sl` — `parent().and_then(parent)` yields
        // `Some("")` (empty path), not `None`. Pre-fix this short-circuited
        // `unwrap_or_else` and `app_dir` was the empty path.
        assert_eq!(
            resolve_app_dir(Path::new("tests/foo.sl"), true),
            PathBuf::from(".")
        );
    }

    #[test]
    fn resolve_app_dir_dot_prefixed_relative_spec() {
        // `./tests/foo.sl` — parent chain produces `Some(".")`, kept as-is.
        assert_eq!(
            resolve_app_dir(Path::new("./tests/foo.sl"), true),
            PathBuf::from(".")
        );
    }

    #[test]
    fn resolve_app_dir_absolute_spec() {
        // `/path/to/tests/foo.sl` — parent chain produces `/path/to`.
        assert_eq!(
            resolve_app_dir(Path::new("/path/to/tests/foo.sl"), true),
            PathBuf::from("/path/to")
        );
    }

    #[test]
    fn resolve_app_dir_directory_arg() {
        // Directory case: `tests/` — one level up should resolve to ".".
        assert_eq!(
            resolve_app_dir(Path::new("tests"), false),
            PathBuf::from(".")
        );
    }

    #[test]
    fn worker_database_names_single_bare_default() {
        assert_eq!(worker_database_names(1, "default"), vec!["default_spec"]);
    }

    /// The sweep issues irreversible drops, so what it will and will not
    /// name is pinned here rather than left to the filter's shape.
    #[test]
    fn the_sweep_only_claims_this_apps_stranded_workers() {
        let all = vec![
            // This app, a run of 4 workers; this run uses 2.
            "myapp_test".to_string(),
            "myapp_w1_test".to_string(),
            "myapp_w2_test".to_string(),
            "myapp_w3_test".to_string(),
            // Another application's worker databases.
            "other_test".to_string(),
            "other_w1_test".to_string(),
            // Real data, one of which merely starts the same way.
            "myapp".to_string(),
            "myapp_production".to_string(),
            "spirit".to_string(),
        ];
        let current = vec!["myapp_test".to_string(), "myapp_w1_test".to_string()];
        let mut orphans = orphaned_worker_databases(&all, &current);
        orphans.sort();
        assert_eq!(orphans, vec!["myapp_w2_test", "myapp_w3_test"]);
    }

    #[test]
    fn the_sweep_never_claims_the_base_or_a_lookalike() {
        let current = vec!["myapp_test".to_string()];
        let all = vec![
            // The base itself: reset, never dropped.
            "myapp_test".to_string(),
            // `_w` with no number, and a number that is not one.
            "myapp_w_test".to_string(),
            "myapp_wx_test".to_string(),
            "myapp_w1x_test".to_string(),
            // The right shape, the wrong suffix.
            "myapp_w1_spec".to_string(),
            "myapp_w1".to_string(),
            // A different application whose name extends this one.
            "myapp_extra_w1_test".to_string(),
        ];
        assert!(
            orphaned_worker_databases(&all, &current).is_empty(),
            "{:?}",
            orphaned_worker_databases(&all, &current)
        );
    }

    #[test]
    fn the_sweep_does_nothing_without_a_suffixed_base() {
        // `worker_database_names` always produces a suffix, but the sweep is
        // handed its output and must not act on anything else.
        let all = vec!["myapp_w1_test".to_string()];
        assert!(orphaned_worker_databases(&all, &["myapp".to_string()]).is_empty());
        assert!(orphaned_worker_databases(&all, &[]).is_empty());
    }

    #[test]
    fn tenant_test_databases_are_only_the_marked_ones_of_this_apps_workers() {
        let all: Vec<String> = [
            "app_test__tenant__site__acme",
            "app_w1_test__tenant__site__acme",
            // A run that had more workers.
            "app_w7_test__tenant__site__acme",
            // Real data and other applications, some of which start the same way.
            "app_test",
            "app_test_backup",
            "app_test_site_acme",
            "app_site_acme",
            "app__tenant__site__acme",
            "app_test_app__tenant__site__acme",
            "app_wx_test__tenant__site__acme",
            "other_test__tenant__site__acme",
            "app_test__tenant__",
        ]
        .map(str::to_string)
        .to_vec();
        let workers = ["app_test", "app_w1_test"].map(str::to_string);
        assert_eq!(tenant_test_databases(&all, &workers), all[..3]);
        // A worker name without the test suffix never qualifies.
        assert!(tenant_test_databases(&all, &["app".to_string()]).is_empty());
        assert!(tenant_test_databases(&all, &[]).is_empty());
    }

    #[test]
    fn worker_database_names_single_explicit_test_suffix() {
        assert_eq!(worker_database_names(1, "myapp_test"), vec!["myapp_test"]);
    }

    #[test]
    fn worker_database_names_multiple_default_base() {
        assert_eq!(
            worker_database_names(3, "default"),
            vec!["default_spec", "default_w1_spec", "default_w2_spec"]
        );
    }

    #[test]
    fn worker_database_names_multiple_test_base_preserves_suffix() {
        let names = worker_database_names(3, "myapp_test");
        assert_eq!(names, vec!["myapp_test", "myapp_w1_test", "myapp_w2_test"]);
        for n in &names {
            assert!(
                n.ends_with("_test"),
                "{} should end with _test so app-level test gates work",
                n
            );
        }
    }

    #[test]
    fn worker_database_names_existing_spec_base() {
        assert_eq!(worker_database_names(1, "foo_spec"), vec!["foo_spec"]);
    }

    #[test]
    fn worker_database_names_existing_test_base() {
        assert_eq!(worker_database_names(1, "foo_test"), vec!["foo_test"]);
    }

    #[test]
    fn worker_database_names_explicit_spec_no_double_suffix() {
        assert_eq!(
            worker_database_names(3, "foo_spec"),
            vec!["foo_spec", "foo_w1_spec", "foo_w2_spec"]
        );
    }

    #[test]
    fn a_counter_is_declared_again_from_where_it_stands() {
        let listed = serde_json::json!({
            "field": "number", "start": 1, "reset": "year", "timezone": "Europe/Paris",
            "prefix": "FA-{YYYY}-", "suffix": "", "padding": 4, "durable": true,
            "node": null, "index": "counter_number",
            "state": { "epoch": 1794837472772u64, "date": null, "next": 42 }
        });
        assert_eq!(
            counter_declaration(&listed),
            serde_json::json!({
                "field": "number", "reset": "year", "timezone": "Europe/Paris",
                "prefix": "FA-{YYYY}-", "suffix": "", "padding": 4, "durable": true,
                "start": 42
            })
        );
    }

    #[test]
    fn a_counter_without_state_keeps_its_start_and_drops_null_options() {
        let listed = serde_json::json!({ "field": "seq", "start": 7, "reset": null, "node": null });
        assert_eq!(
            counter_declaration(&listed),
            serde_json::json!({ "field": "seq", "start": 7 })
        );
    }
}

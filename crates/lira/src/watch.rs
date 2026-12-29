//! Polling file watcher for `lira watch`.
//!
//! Monitors `.li` and `.liui` source files with zero external dependencies and
//! re-runs `check`, `run`, or `test` whenever files are added, modified, or
//! removed.

use std::collections::BTreeMap;
use std::fs;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Default polling interval in milliseconds.
pub const DEFAULT_POLL_INTERVAL_MS: u64 = 300;

/// Minimum allowed polling interval in milliseconds.
pub const MIN_POLL_INTERVAL_MS: u64 = 50;

const IGNORED_DIRS: &[&str] = &["target", ".git", "node_modules"];
const MAX_CHANGED_FILES_DISPLAY: usize = 3;

/// Action executed on each watch cycle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchMode {
    /// Type-check a `.li`/`.liui` file or all `.li`/`.liui` files in a directory.
    Check(PathBuf),
    /// Compile and execute a `.li` file on the VM.
    Run(PathBuf),
    /// Discover and run Lira tests using `lira test`.
    Test {
        paths: Vec<PathBuf>,
        filter: Option<String>,
    },
}

/// Parsed configuration for `lira watch`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchConfig {
    pub mode: WatchMode,
    pub interval: Duration,
    pub once: bool,
    pub clear_screen: bool,
}

/// Snapshot of watched `.li` and `.liui` files keyed by path with
/// `(modified_time, byte_len)` stamps.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileSnapshot {
    entries: BTreeMap<PathBuf, (SystemTime, u64)>,
}

impl FileSnapshot {
    /// Capture a sorted snapshot of all watched `.li` and `.liui` files for
    /// `config`, skipping `target`, `.git`, and `node_modules`.
    pub fn capture(config: &WatchConfig) -> Self {
        let mut entries = BTreeMap::new();
        match &config.mode {
            WatchMode::Check(path) | WatchMode::Run(path) => {
                collect_watched_root(path, &mut entries);
            }
            WatchMode::Test { paths, .. } => {
                if paths.is_empty() {
                    walk_watched_dir(Path::new("."), &mut entries);
                } else {
                    for path in paths {
                        collect_watched_root(path, &mut entries);
                    }
                }
            }
        }
        Self { entries }
    }

    /// Number of files currently tracked by this snapshot.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the snapshot tracks zero files.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Return all paths that were added, modified, or removed between `prev` and
/// `curr`, sorted deterministically.
pub fn detect_changes(prev: &FileSnapshot, curr: &FileSnapshot) -> Vec<PathBuf> {
    let mut changed = Vec::new();
    for (path, stamp) in &curr.entries {
        if prev.entries.get(path) != Some(stamp) {
            changed.push(path.clone());
        }
    }
    for path in prev.entries.keys() {
        if !curr.entries.contains_key(path) {
            changed.push(path.clone());
        }
    }
    changed.sort();
    changed
}

/// Entry point for `lira watch`.
pub fn watch_command(args: &[String]) -> Result<i32, String> {
    let Some(config) = parse_watch_args(args)? else {
        print_watch_usage();
        return Ok(0);
    };

    let mut prev = FileSnapshot::capture(&config);
    let initial_code = run_cycle(&config, None);
    if config.once {
        return Ok(initial_code);
    }

    if prev.is_empty() {
        println!(
            "[watch] Waiting for .li/.liui files (interval {}ms, Ctrl-C to stop)...",
            config.interval.as_millis()
        );
    } else {
        println!(
            "[watch] Watching {} file(s) (interval {}ms, Ctrl-C to stop)...",
            prev.len(),
            config.interval.as_millis()
        );
    }

    loop {
        let (next_snapshot, changed) = wait_for_change(&config, &prev);
        prev = next_snapshot;
        let _ = run_cycle(&config, Some(&changed));
    }
}

/// Print CLI usage help for `lira watch`.
pub fn print_watch_usage() {
    println!(
        r#"Usage:
    lira watch <file.li|file.liui|dir> [OPTIONS]
    lira watch check <path> [OPTIONS]
    lira watch run <file.li> [OPTIONS]
    lira watch test [paths...] [--filter <pattern>] [OPTIONS]

Watch Lira source files and re-run check, run, or test on changes.

MODES:
    <file.li|file.liui>    Default to `check` for a single source file
    <dir>                  Default to `test` for a directory
    check <path>           Type-check a file or directory on each change
    run <file.li>          Compile and execute a .li file on each change
    test [paths...]        Discover and run Lira tests on each change

OPTIONS:
    --interval <ms>        Polling interval in milliseconds (default: 300, min: 50)
    --once                 Run the initial cycle once and exit with its status code
    --no-clear             Do not clear the terminal between runs
    --filter <pattern>     Run only tests whose name contains <pattern> (`test` mode)
    -h, --help             Show this help message"#
    );
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExplicitMode {
    Check,
    Run,
    Test,
}

/// Parse arguments passed after `lira watch`.
///
/// Returns `Ok(None)` when `-h`/`--help` is requested.
pub fn parse_watch_args(args: &[String]) -> Result<Option<WatchConfig>, String> {
    let mut explicit_mode: Option<ExplicitMode> = None;
    let mut positionals: Vec<PathBuf> = Vec::new();
    let mut interval_ms = DEFAULT_POLL_INTERVAL_MS;
    let mut once = false;
    let mut clear_screen = true;
    let mut filter: Option<String> = None;
    let mut positional_only = false;

    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if positional_only {
            positionals.push(PathBuf::from(arg));
            continue;
        }

        match arg.as_str() {
            "--" => positional_only = true,
            "-h" | "--help" => return Ok(None),
            "--once" => once = true,
            "--no-clear" => clear_screen = false,
            "--interval" => {
                let raw = iter.next().ok_or_else(|| {
                    "Error: --interval requires a millisecond value\nRun `lira watch --help` for usage."
                        .to_string()
                })?;
                interval_ms = parse_interval_ms(raw)?;
            }
            other if other.starts_with("--interval=") => {
                let raw = &other["--interval=".len()..];
                interval_ms = parse_interval_ms(raw)?;
            }
            "--filter" => {
                let value = iter.next().ok_or_else(|| {
                    "Error: --filter requires a pattern argument\nRun `lira watch --help` for usage."
                        .to_string()
                })?;
                filter = Some(value.clone());
            }
            other if other.starts_with("--filter=") => {
                let value = &other["--filter=".len()..];
                filter = Some(value.to_string());
            }
            other if other.starts_with('-') => {
                return Err(format!(
                    "Error: unknown option for `lira watch`: {other}\nRun `lira watch --help` for usage."
                ));
            }
            token if explicit_mode.is_none() && positionals.is_empty() => match token {
                "check" => explicit_mode = Some(ExplicitMode::Check),
                "run" => explicit_mode = Some(ExplicitMode::Run),
                "test" => explicit_mode = Some(ExplicitMode::Test),
                path => positionals.push(PathBuf::from(path)),
            },
            path => positionals.push(PathBuf::from(path)),
        }
    }

    let mode = resolve_watch_mode(explicit_mode, positionals, filter)?;

    Ok(Some(WatchConfig {
        mode,
        interval: Duration::from_millis(interval_ms),
        once,
        clear_screen,
    }))
}

fn parse_interval_ms(raw: &str) -> Result<u64, String> {
    let parsed: u64 = raw.parse().map_err(|_| {
        format!(
            "Error: invalid --interval value '{raw}': expected an integer in milliseconds (>= {MIN_POLL_INTERVAL_MS})"
        )
    })?;
    if parsed < MIN_POLL_INTERVAL_MS {
        return Err(format!(
            "Error: --interval must be at least {MIN_POLL_INTERVAL_MS}ms (got {parsed}ms)"
        ));
    }
    Ok(parsed)
}

fn resolve_watch_mode(
    explicit_mode: Option<ExplicitMode>,
    positionals: Vec<PathBuf>,
    filter: Option<String>,
) -> Result<WatchMode, String> {
    match explicit_mode {
        Some(ExplicitMode::Check) => {
            if filter.is_some() {
                return Err("Error: --filter is only supported with `lira watch test`".to_string());
            }
            let path = take_single_path(positionals, "check")?;
            validate_check_path(&path)?;
            Ok(WatchMode::Check(path))
        }
        Some(ExplicitMode::Run) => {
            if filter.is_some() {
                return Err("Error: --filter is only supported with `lira watch test`".to_string());
            }
            let path = take_single_path(positionals, "run")?;
            validate_run_path(&path)?;
            Ok(WatchMode::Run(path))
        }
        Some(ExplicitMode::Test) => {
            for path in &positionals {
                validate_test_path(path)?;
            }
            Ok(WatchMode::Test {
                paths: positionals,
                filter,
            })
        }
        None => {
            if positionals.is_empty() {
                return Err(
                    "Error: missing watch target\nUsage: lira watch <file.li|file.liui|dir> [OPTIONS]"
                        .to_string(),
                );
            }
            let first = &positionals[0];
            let metadata = fs::metadata(first)
                .map_err(|_| format!("Error: watch path not found: {}", first.display()))?;
            if metadata.is_dir() {
                for path in &positionals[1..] {
                    validate_test_path(path)?;
                }
                Ok(WatchMode::Test {
                    paths: positionals,
                    filter,
                })
            } else if metadata.is_file() {
                if filter.is_some() {
                    return Err(
                        "Error: --filter is only supported with `lira watch test`".to_string()
                    );
                }
                if positionals.len() > 1 {
                    return Err(format!(
                        "Error: expected a single file for implicit `lira watch` check, got {} paths (use `lira watch test` for multiple test paths)",
                        positionals.len()
                    ));
                }
                let path = positionals.into_iter().next().expect("checked non-empty");
                validate_check_path(&path)?;
                Ok(WatchMode::Check(path))
            } else {
                Err(format!(
                    "Error: unsupported watch path type: {}",
                    first.display()
                ))
            }
        }
    }
}

fn take_single_path(positionals: Vec<PathBuf>, mode: &str) -> Result<PathBuf, String> {
    match positionals.len() {
        0 => Err(format!(
            "Error: `lira watch {mode}` requires a path argument\nRun `lira watch --help` for usage."
        )),
        1 => Ok(positionals.into_iter().next().expect("len == 1")),
        count => Err(format!(
            "Error: `lira watch {mode}` accepts a single path, got {count}"
        )),
    }
}

fn validate_check_path(path: &Path) -> Result<(), String> {
    let metadata = fs::metadata(path)
        .map_err(|_| format!("Error: watch path not found: {}", path.display()))?;
    if metadata.is_dir() {
        return Ok(());
    }
    if metadata.is_file() && is_watched_file(path) {
        return Ok(());
    }
    Err(format!(
        "Error: expected a .li or .liui file or directory: {}",
        path.display()
    ))
}

fn validate_run_path(path: &Path) -> Result<(), String> {
    let metadata = fs::metadata(path)
        .map_err(|_| format!("Error: watch path not found: {}", path.display()))?;
    if metadata.is_dir() {
        return Err(format!(
            "Error: `lira watch run` expects a .li file, got directory: {}",
            path.display()
        ));
    }
    if metadata.is_file() && path.extension().and_then(|e| e.to_str()) == Some("li") {
        return Ok(());
    }
    Err(format!(
        "Error: `lira watch run` expects a .li file: {}",
        path.display()
    ))
}

fn validate_test_path(path: &Path) -> Result<(), String> {
    let metadata = fs::metadata(path)
        .map_err(|_| format!("Error: watch path not found: {}", path.display()))?;
    if metadata.is_dir() {
        return Ok(());
    }
    if metadata.is_file() && path.extension().and_then(|e| e.to_str()) == Some("li") {
        return Ok(());
    }
    Err(format!(
        "Error: expected a .li test file or directory: {}",
        path.display()
    ))
}

fn is_watched_file(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|ext| ext.to_str()),
        Some("li" | "liui")
    )
}

fn watch_dir_for_file(file: &Path) -> &Path {
    match file.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    }
}

fn collect_watched_root(path: &Path, entries: &mut BTreeMap<PathBuf, (SystemTime, u64)>) {
    match fs::metadata(path) {
        Ok(meta) if meta.is_dir() => walk_watched_dir(path, entries),
        Ok(meta) if meta.is_file() => {
            record_file(path, &meta, entries);
            walk_watched_dir(watch_dir_for_file(path), entries);
        }
        _ => {
            // Target may be momentarily absent during an atomic editor save;
            // keep watching its parent directory so the next poll picks it up.
            walk_watched_dir(watch_dir_for_file(path), entries);
        }
    }
}

fn walk_watched_dir(dir: &Path, entries: &mut BTreeMap<PathBuf, (SystemTime, u64)>) {
    let Ok(read_dir) = fs::read_dir(dir) else {
        return;
    };

    let mut dir_entries: Vec<_> = read_dir.filter_map(Result::ok).collect();
    dir_entries.sort_by_key(|entry| entry.file_name());

    for entry in dir_entries {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };

        if file_type.is_dir() {
            if !IGNORED_DIRS.contains(&name_str) {
                walk_watched_dir(&entry.path(), entries);
            }
        } else if file_type.is_file() {
            let path = entry.path();
            if is_watched_file(&path) {
                if let Ok(meta) = entry.metadata() {
                    record_file(&path, &meta, entries);
                }
            }
        }
    }
}

fn normalize_snapshot_path(path: &Path) -> PathBuf {
    let mut current = path;
    while let Ok(stripped) = current.strip_prefix(".") {
        if stripped.as_os_str().is_empty() {
            break;
        }
        current = stripped;
    }
    current.to_path_buf()
}

fn record_file(
    path: &Path,
    meta: &fs::Metadata,
    entries: &mut BTreeMap<PathBuf, (SystemTime, u64)>,
) {
    if !is_watched_file(path) || !meta.is_file() {
        return;
    }
    let mtime = meta.modified().unwrap_or(UNIX_EPOCH);
    entries.insert(normalize_snapshot_path(path), (mtime, meta.len()));
}

fn wait_for_change(config: &WatchConfig, prev: &FileSnapshot) -> (FileSnapshot, Vec<PathBuf>) {
    loop {
        thread::sleep(config.interval);
        let curr = FileSnapshot::capture(config);
        let changed = detect_changes(prev, &curr);
        if !changed.is_empty() {
            return (curr, changed);
        }
    }
}

fn run_cycle(config: &WatchConfig, changed: Option<&[PathBuf]>) -> i32 {
    if config.clear_screen && !config.once && std::io::stdout().is_terminal() {
        print!("\x1b[2J\x1b[H");
    }

    if let Some(paths) = changed {
        println!("[watch] Change detected: {}", format_changed_paths(paths));
    }

    let start = Instant::now();
    let exit_code = match &config.mode {
        WatchMode::Check(path) => run_check_action(path),
        WatchMode::Run(path) => run_execute_action(path),
        WatchMode::Test { paths, filter } => run_test_action(paths, filter.as_deref()),
    };

    let elapsed = format_duration(start.elapsed());
    if exit_code == 0 {
        println!("[watch] OK ({elapsed})");
    } else {
        println!("[watch] FAILED ({elapsed})");
    }

    exit_code
}

fn run_check_action(path: &Path) -> i32 {
    let is_dir = fs::metadata(path).map(|m| m.is_dir()).unwrap_or(false);
    if is_dir {
        let mut entries = BTreeMap::new();
        walk_watched_dir(path, &mut entries);
        let mut failed = 0usize;
        let total = entries.len();
        for file in entries.keys() {
            if let Err(err) = check_single_file(file) {
                eprintln!("{err}");
                failed += 1;
            }
        }
        if failed == 0 {
            println!(
                "No errors found in {} ({total} file(s) checked)",
                path.display()
            );
            0
        } else {
            eprintln!("{failed} of {total} file(s) failed type checking");
            1
        }
    } else {
        match check_single_file(path) {
            Ok(()) => {
                println!("No errors found in {}", path.display());
                0
            }
            Err(err) => {
                eprintln!("{err}");
                1
            }
        }
    }
}

fn check_single_file(path: &Path) -> Result<(), String> {
    let path_str = path.to_string_lossy();
    if path.extension().and_then(|e| e.to_str()) == Some("liui") {
        let source =
            fs::read_to_string(path).map_err(|err| format!("Failed to read {path_str}: {err}"))?;
        let lowered =
            lira_ui::compile_file_to_lira(&path_str, &source, &lira_ui::LowerOptions::default())
                .map_err(|err| format!("{path_str}:{err}"))?;
        lirac::check_with_imports(&path_str, &lowered)
    } else {
        lirac::check_file(&path_str)
    }
}

fn run_execute_action(path: &Path) -> i32 {
    let path_str = path.to_string_lossy();
    let source = match fs::read_to_string(path) {
        Ok(source) => source,
        Err(err) => {
            eprintln!("Failed to read {path_str}: {err}");
            return 1;
        }
    };
    let bytecode = match lirac::compile_with_imports(&path_str, &source) {
        Ok(bytecode) => bytecode,
        Err(err) => {
            eprintln!("{err}");
            return 1;
        }
    };
    match liravm::run(&bytecode) {
        Ok(exit_code) => exit_code,
        Err(err) => {
            eprintln!("{err}");
            1
        }
    }
}

fn run_test_action(paths: &[PathBuf], filter: Option<&str>) -> i32 {
    let mut test_args: Vec<String> = paths
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    if let Some(pattern) = filter {
        test_args.push("--filter".to_string());
        test_args.push(pattern.to_string());
    }
    match crate::test_runner::run_command(&test_args) {
        Ok(exit_code) => exit_code,
        Err(err) => {
            eprintln!("{err}");
            1
        }
    }
}

fn format_changed_paths(paths: &[PathBuf]) -> String {
    let shown: Vec<String> = paths
        .iter()
        .take(MAX_CHANGED_FILES_DISPLAY)
        .map(|p| p.display().to_string())
        .collect();
    if paths.len() > MAX_CHANGED_FILES_DISPLAY {
        format!(
            "{} (+{} more)",
            shown.join(", "),
            paths.len() - MAX_CHANGED_FILES_DISPLAY
        )
    } else {
        shown.join(", ")
    }
}

fn format_duration(elapsed: Duration) -> String {
    let millis = elapsed.as_millis();
    if millis < 1_000 {
        format!("{millis}ms")
    } else {
        format!("{:.2}s", elapsed.as_secs_f64())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let id = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
            let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .parent()
                .expect("crates dir")
                .parent()
                .expect("repo root")
                .to_path_buf();
            let path = repo_root.join("target").join(format!(
                "tmp_lira_watch_unit_{label}_{}_{id}",
                std::process::id()
            ));
            fs::create_dir_all(&path).expect("create temp watch dir");
            Self { path }
        }

        fn path(&self) -> &Path {
            &self.path
        }

        fn write(&self, relative: &str, content: &str) -> PathBuf {
            let full = self.path.join(relative);
            if let Some(parent) = full.parent() {
                fs::create_dir_all(parent).expect("create parent dirs");
            }
            fs::write(&full, content).expect("write fixture");
            full
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_string()).collect()
    }

    #[test]
    fn parse_args_handles_implicit_explicit_flags_and_help() {
        let dir = TempDir::new("parse_ok");
        let li_file = dir.write("app.li", "let x = 1\n");
        let liui_file = dir.write("view.liui", "Window { title: \"Hi\" }\n");

        // Help returns None.
        assert_eq!(parse_watch_args(&s(&["--help"])).expect("help"), None);
        assert_eq!(parse_watch_args(&s(&["-h"])).expect("short help"), None);

        // Implicit file -> Check mode.
        let implicit_file = parse_watch_args(&s(&[li_file.to_str().unwrap(), "--once"]))
            .expect("implicit file")
            .expect("config");
        assert_eq!(implicit_file.mode, WatchMode::Check(li_file.clone()));
        assert_eq!(
            implicit_file.interval,
            Duration::from_millis(DEFAULT_POLL_INTERVAL_MS)
        );
        assert!(implicit_file.once);
        assert!(implicit_file.clear_screen);

        // Implicit .liui file -> Check mode.
        let implicit_liui = parse_watch_args(&s(&[liui_file.to_str().unwrap(), "--no-clear"]))
            .expect("implicit liui")
            .expect("config");
        assert_eq!(implicit_liui.mode, WatchMode::Check(liui_file.clone()));
        assert!(!implicit_liui.clear_screen);

        // Implicit directory -> Test mode.
        let implicit_dir = parse_watch_args(&s(&[
            dir.path().to_str().unwrap(),
            "--filter",
            "math",
            "--interval=75",
        ]))
        .expect("implicit dir")
        .expect("config");
        assert_eq!(
            implicit_dir.mode,
            WatchMode::Test {
                paths: vec![dir.path().to_path_buf()],
                filter: Some("math".to_string()),
            }
        );
        assert_eq!(implicit_dir.interval, Duration::from_millis(75));

        // Explicit check, run, test with flags before and after subcommand.
        let explicit_run = parse_watch_args(&s(&[
            "--interval",
            "50",
            "--once",
            "run",
            li_file.to_str().unwrap(),
        ]))
        .expect("explicit run")
        .expect("config");
        assert_eq!(explicit_run.mode, WatchMode::Run(li_file.clone()));
        assert_eq!(explicit_run.interval, Duration::from_millis(50));
        assert!(explicit_run.once);

        let explicit_test = parse_watch_args(&s(&["test", "--filter=smoke", "--once"]))
            .expect("explicit test")
            .expect("config");
        assert_eq!(
            explicit_test.mode,
            WatchMode::Test {
                paths: vec![],
                filter: Some("smoke".to_string()),
            }
        );
    }

    #[test]
    fn parse_args_rejects_invalid_intervals_paths_and_flags() {
        let dir = TempDir::new("parse_err");
        let li_file = dir.write("app.li", "let x = 1\n");
        let liui_file = dir.write("app.liui", "Window { title: \"Hi\" }\n");
        let txt_file = dir.write("notes.txt", "plain text\n");

        // Missing target.
        assert!(parse_watch_args(&s(&[])).is_err());
        assert!(parse_watch_args(&s(&["check"])).is_err());
        assert!(parse_watch_args(&s(&["run"])).is_err());

        // Interval below minimum or non-numeric.
        let too_small =
            parse_watch_args(&s(&["test", "--interval", "49"])).expect_err("must reject < 50ms");
        assert!(too_small.contains("50ms"), "{too_small}");
        assert!(parse_watch_args(&s(&["test", "--interval=nope"])).is_err());
        assert!(parse_watch_args(&s(&["test", "--interval"])).is_err());

        // Unknown flags and invalid --filter usage.
        assert!(parse_watch_args(&s(&["test", "--bogus"])).is_err());
        assert!(parse_watch_args(&s(&["test", "--filter"])).is_err());
        assert!(
            parse_watch_args(&s(&["check", li_file.to_str().unwrap(), "--filter", "x"])).is_err()
        );
        assert!(
            parse_watch_args(&s(&["run", li_file.to_str().unwrap(), "--filter", "x"])).is_err()
        );

        // Wrong file extensions / directories for run / missing paths.
        assert!(parse_watch_args(&s(&["run", dir.path().to_str().unwrap()])).is_err());
        assert!(parse_watch_args(&s(&["run", liui_file.to_str().unwrap()])).is_err());
        assert!(parse_watch_args(&s(&["check", txt_file.to_str().unwrap()])).is_err());
        assert!(parse_watch_args(&s(&[txt_file.to_str().unwrap()])).is_err());
        assert!(parse_watch_args(&s(&["check", "/nonexistent/lira_missing.li"])).is_err());
    }

    #[test]
    fn snapshot_tracks_li_and_liui_skips_ignored_dirs_and_detects_all_change_kinds() {
        let dir = TempDir::new("snapshot");
        let main_li = dir.write("main.li", "let a = 1\n");
        let view_liui = dir.write("components/view.liui", "Window { title: \"A\" }\n");
        let _ignored_txt = dir.write("README.md", "# docs\n");
        let _target = dir.write("target/generated.li", "let x = 1\n");
        let _git = dir.write(".git/hook.li", "let x = 1\n");
        let _node = dir.write("node_modules/pkg.li", "let x = 1\n");

        let config = WatchConfig {
            mode: WatchMode::Check(main_li.clone()),
            interval: Duration::from_millis(50),
            once: true,
            clear_screen: false,
        };

        let snap1 = FileSnapshot::capture(&config);
        assert_eq!(snap1.len(), 2, "expected main.li + view.liui: {snap1:?}");
        assert!(snap1.entries.contains_key(&main_li));
        assert!(snap1.entries.contains_key(&view_liui));
        assert!(detect_changes(&snap1, &snap1).is_empty());

        // Add a new sibling file.
        let added = dir.write("helper.li", "fn helper() -> int { 1 }\n");
        let snap2 = FileSnapshot::capture(&config);
        assert_eq!(detect_changes(&snap1, &snap2), vec![added.clone()]);

        // Modify an existing file (different byte length guarantees stamp change
        // even within the same filesystem mtime tick).
        dir.write("main.li", "let a = 1\nlet b = 2\n");
        let snap3 = FileSnapshot::capture(&config);
        assert_eq!(detect_changes(&snap2, &snap3), vec![main_li.clone()]);

        // Remove a file.
        fs::remove_file(&view_liui).expect("remove view.liui");
        let snap4 = FileSnapshot::capture(&config);
        assert_eq!(detect_changes(&snap3, &snap4), vec![view_liui]);
    }

    #[test]
    fn watch_once_check_passes_and_fails_for_li_and_liui() {
        let dir = TempDir::new("once_check");
        let good_li = dir.write("good.li", "let count = 42\nprintln(count)\n");
        let bad_li = dir.write("bad.li", "let x: int = \"oops\"\n");
        let good_liui = dir.write(
            "good.liui",
            r#"
Window {
    title: "Watch Demo"
    width: 320
    height: 200
    Label { text: "Hello" }
}
"#,
        );
        let bad_liui = dir.write("bad.liui", "Window { title: \n");

        assert_eq!(
            watch_command(&s(&["check", good_li.to_str().unwrap(), "--once"])).expect("good .li"),
            0
        );
        assert_eq!(
            watch_command(&s(&["check", bad_li.to_str().unwrap(), "--once"])).expect("bad .li"),
            1
        );
        assert_eq!(
            watch_command(&s(&[good_liui.to_str().unwrap(), "--once"])).expect("good .liui"),
            0
        );
        assert_eq!(
            watch_command(&s(&[bad_liui.to_str().unwrap(), "--once"])).expect("bad .liui"),
            1
        );
    }

    #[test]
    fn watch_once_run_and_test_return_expected_exit_codes() {
        let dir = TempDir::new("once_run_test");
        let ok_script = dir.write("ok.li", "let sum = 2 + 3\nassert(sum == 5)\n");
        let err_script = dir.write("err.li", "let bad = unknown_name\n");

        assert_eq!(
            watch_command(&s(&["run", ok_script.to_str().unwrap(), "--once"])).expect("run ok"),
            0
        );
        assert_eq!(
            watch_command(&s(&["run", err_script.to_str().unwrap(), "--once"])).expect("run err"),
            1
        );

        let suite = TempDir::new("once_suite");
        suite.write(
            "math_test.li",
            r#"
fn test_pass() {
    assert(2 + 2 == 4)
}

fn test_fail() {
    assert(2 + 2 == 5)
}
"#,
        );

        // Full directory watch defaults to test mode and fails because test_fail fails.
        assert_eq!(
            watch_command(&s(&[suite.path().to_str().unwrap(), "--once"])).expect("test fail"),
            1
        );
        // Filtering to the passing case succeeds with exit 0.
        assert_eq!(
            watch_command(&s(&[
                "test",
                suite.path().to_str().unwrap(),
                "--filter",
                "test_pass",
                "--once",
            ]))
            .expect("filtered test pass"),
            0
        );
    }

    #[test]
    fn normalize_snapshot_path_strips_leading_dot_slash() {
        assert_eq!(
            normalize_snapshot_path(Path::new("./app.li")),
            PathBuf::from("app.li")
        );
        assert_eq!(
            normalize_snapshot_path(Path::new("././sub/app.li")),
            PathBuf::from("sub/app.li")
        );
        assert_eq!(
            normalize_snapshot_path(Path::new("app.li")),
            PathBuf::from("app.li")
        );
        assert_eq!(
            normalize_snapshot_path(Path::new("/abs/app.li")),
            PathBuf::from("/abs/app.li")
        );
    }

    #[test]
    fn wait_for_change_wakes_on_file_modification() {
        let dir = TempDir::new("poll_wake");
        let file = dir.write("app.li", "let v = 1\n");
        let config = WatchConfig {
            mode: WatchMode::Check(file.clone()),
            interval: Duration::from_millis(50),
            once: false,
            clear_screen: false,
        };
        let initial = FileSnapshot::capture(&config);

        let file_to_edit = file.clone();
        let editor = thread::spawn(move || {
            thread::sleep(Duration::from_millis(80));
            fs::write(&file_to_edit, "let v = 12345\n").expect("update watched file");
        });

        let (updated, changed) = wait_for_change(&config, &initial);
        editor.join().expect("editor thread");

        assert_eq!(changed, vec![file]);
        assert!(detect_changes(&updated, &updated).is_empty());
    }
}

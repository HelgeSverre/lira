//! Integration tests for `lira watch` (discovery, change detection, and
//! one-shot check/run/test execution).
//!
//! Includes `watch.rs` and `test_runner.rs` directly so the watch module is
//! fully verified independently of `main.rs` dispatch wiring.

#[path = "../src/test_runner.rs"]
mod test_runner;

#[path = "../src/watch.rs"]
mod watch;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

static NEXT_TEMP_DIR: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let id = NEXT_TEMP_DIR.fetch_add(1, Ordering::Relaxed);
        let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("crates dir")
            .parent()
            .expect("repo root")
            .to_path_buf();
        let path = repo_root.join("target").join(format!(
            "tmp_lira_cli_watch_{label}_{}_{id}",
            std::process::id()
        ));
        fs::create_dir_all(&path).expect("create temp integration dir");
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

fn args(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_string()).collect()
}

#[test]
fn watch_check_tracks_local_imports_and_detects_dependency_edits() {
    let dir = TempDir::new("local_import");
    let helper = dir.write(
        "helper.li",
        r#"
pub fn double(n: int) -> int {
    return n * 2
}
"#,
    );
    let main = dir.write(
        "main.li",
        r#"
import helper.{double}
let result: int = double(21)
println(result)
"#,
    );

    let config = watch::parse_watch_args(&args(&["check", main.to_str().unwrap(), "--once"]))
        .expect("parse watch check")
        .expect("config");

    let before = watch::FileSnapshot::capture(&config);
    assert_eq!(before.len(), 2);
    assert_eq!(
        watch::watch_command(&args(&["check", main.to_str().unwrap(), "--once"]))
            .expect("initial check passes"),
        0
    );

    // Edit the imported dependency to introduce a type mismatch: snapshot must
    // detect the sibling edit and the next cycle must fail.
    dir.write(
        "helper.li",
        r#"
pub fn double(n: int) -> string {
    return "broken"
}
"#,
    );
    let after = watch::FileSnapshot::capture(&config);
    assert_eq!(watch::detect_changes(&before, &after), vec![helper]);
    assert_eq!(
        watch::watch_command(&args(&["check", main.to_str().unwrap(), "--once"]))
            .expect("broken import fails check"),
        1
    );
}

#[test]
fn watch_check_directory_checks_all_li_and_liui_files_and_skips_ignored_dirs() {
    let dir = TempDir::new("check_dir");
    dir.write("a.li", "let a: int = 1\n");
    dir.write("nested/sub.li", "let b: int = 2\n");
    dir.write(
        "card.liui",
        r#"
Window {
    title: "Card"
    width: 240
    height: 120
    Label { text: "OK" }
}
"#,
    );
    // Broken file inside ignored directory must not fail the watch check.
    dir.write("target/broken.li", "let bad: int = \"nope\"\n");
    dir.write(".git/broken.li", "let bad: int = \"nope\"\n");
    dir.write("node_modules/broken.li", "let bad: int = \"nope\"\n");

    let code = watch::watch_command(&args(&[
        "check",
        dir.path().to_str().unwrap(),
        "--once",
        "--no-clear",
    ]))
    .expect("directory check");
    assert_eq!(code, 0);

    // Adding a broken .li file in the watched directory fails the next cycle.
    dir.write("sub/broken.li", "let wrong: int = true\n");
    let fail_code = watch::watch_command(&args(&["check", dir.path().to_str().unwrap(), "--once"]))
        .expect("directory check with error");
    assert_eq!(fail_code, 1);
}

#[test]
fn watch_check_multifile_liui_imports_succeeds_and_detects_component_changes() {
    let dir = TempDir::new("liui_imports");
    let badge = dir.write(
        "components/badge.liui",
        r#"
component Badge {
    props {
        text: string
    }

    Label {
        text: ${props.text}
    }
}
"#,
    );
    let app = dir.write(
        "app.liui",
        r#"
import components.badge.{Badge}

Window {
    title: "Watch UI"
    width: 300
    height: 180

    VBox {
        Badge {
            text: "Live"
        }
    }
}
"#,
    );

    let config = watch::parse_watch_args(&args(&[app.to_str().unwrap(), "--once"]))
        .expect("parse liui watch")
        .expect("config");
    let snap1 = watch::FileSnapshot::capture(&config);
    assert_eq!(snap1.len(), 2);

    assert_eq!(
        watch::watch_command(&args(&[app.to_str().unwrap(), "--once"]))
            .expect("valid multifile liui"),
        0
    );

    // Editing the imported .liui component is detected by the snapshot.
    dir.write(
        "components/badge.liui",
        r#"
component Badge {
    props {
        text: string
    }

    Label {
        text: "Updated"
    }
}
"#,
    );
    let snap2 = watch::FileSnapshot::capture(&config);
    assert_eq!(watch::detect_changes(&snap1, &snap2), vec![badge]);
}

#[test]
fn watch_run_executes_valid_program_and_reports_compile_or_runtime_errors() {
    let dir = TempDir::new("run_mode");
    let ok = dir.write("compute.li", "let total = 20 + 22\nassert(total == 42)\n");
    let compile_err = dir.write("typo.li", "let count = 1\nprintln(conut)\n");
    let runtime_err = dir.write("panic.li", "assert(false)\n");

    assert_eq!(
        watch::watch_command(&args(&[
            "run",
            ok.to_str().unwrap(),
            "--once",
            "--interval",
            "100",
        ]))
        .expect("run ok"),
        0
    );
    assert_eq!(
        watch::watch_command(&args(&["run", compile_err.to_str().unwrap(), "--once"]))
            .expect("run compile error"),
        1
    );
    assert_eq!(
        watch::watch_command(&args(&["run", runtime_err.to_str().unwrap(), "--once"]))
            .expect("run runtime error"),
        1
    );
}

#[test]
fn watch_test_tracks_non_test_helpers_and_respects_filter() {
    let dir = TempDir::new("test_mode");
    let helper = dir.write(
        "math_lib.li",
        r#"
pub fn add(a: int, b: int) -> int {
    return a + b
}
"#,
    );
    let test_file = dir.write(
        "math_test.li",
        r#"
import math_lib.{add}

fn test_add_positive() {
    assert(add(2, 3) == 5)
}

fn test_add_zero() {
    assert(add(0, 7) == 7)
}
"#,
    );

    let config = watch::parse_watch_args(&args(&[
        "test",
        test_file.to_str().unwrap(),
        "--filter",
        "positive",
        "--interval=50",
        "--once",
    ]))
    .expect("parse watch test")
    .expect("config");
    assert_eq!(config.interval, Duration::from_millis(50));

    let snap1 = watch::FileSnapshot::capture(&config);
    assert_eq!(snap1.len(), 2, "must watch both test file and helper");

    assert_eq!(
        watch::watch_command(&args(&[
            "test",
            dir.path().to_str().unwrap(),
            "--filter",
            "positive",
            "--once",
        ]))
        .expect("passing filtered watch test"),
        0
    );

    // Breaking the imported helper is detected by the snapshot and fails tests.
    dir.write(
        "math_lib.li",
        r#"
pub fn add(a: int, b: int) -> int {
    return a - b
}
"#,
    );
    let snap2 = watch::FileSnapshot::capture(&config);
    assert_eq!(watch::detect_changes(&snap1, &snap2), vec![helper]);
    assert_eq!(
        watch::watch_command(&args(&[dir.path().to_str().unwrap(), "--once"]))
            .expect("broken helper fails watch test"),
        1
    );
}

#[test]
fn watch_help_and_error_paths_behave_cleanly() {
    watch::print_watch_usage();
    assert_eq!(watch::watch_command(&args(&["--help"])).expect("help"), 0);
    assert!(watch::watch_command(&args(&[])).is_err());
    assert!(watch::watch_command(&args(&["--interval", "10", "test"])).is_err());
    assert!(watch::watch_command(&args(&["check", "/no/such/file.li"])).is_err());
}

#[test]
fn cli_binary_dispatches_lira_watch_end_to_end() {
    let lira_bin = env!("CARGO_BIN_EXE_lira");
    let dir = TempDir::new("cli_binary_watch");
    let ok_file = dir.write("ok.li", "let total: int = 21 + 21\nprintln(total)\n");
    let bad_file = dir.write("bad.li", "let count = 1\nprintln(coutn)\n");

    let run_out = std::process::Command::new(lira_bin)
        .args([
            "watch",
            "run",
            ok_file.to_str().unwrap(),
            "--once",
            "--no-clear",
        ])
        .output()
        .expect("run lira watch run");
    assert!(
        run_out.status.success(),
        "lira watch run failed: {}",
        String::from_utf8_lossy(&run_out.stderr)
    );
    let stdout = String::from_utf8_lossy(&run_out.stdout);
    assert!(
        stdout.contains("42"),
        "expected program output 42, got: {stdout}"
    );

    let bad_out = std::process::Command::new(lira_bin)
        .args([
            "watch",
            "check",
            bad_file.to_str().unwrap(),
            "--once",
            "--no-clear",
        ])
        .output()
        .expect("run lira watch check on bad file");
    assert!(
        !bad_out.status.success(),
        "lira watch check on invalid file should exit non-zero"
    );
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&bad_out.stdout),
        String::from_utf8_lossy(&bad_out.stderr)
    );
    assert!(
        combined.contains("did you mean 'count'?"),
        "expected did-you-mean diagnostic in CLI output, got:\n{combined}"
    );
}

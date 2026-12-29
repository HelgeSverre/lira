//! CLI integration tests for `lira fmt`.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_TEMP_DIR: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let id = NEXT_TEMP_DIR.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("lira-cli-fmt-{label}-{}-{id}", std::process::id()));
        fs::create_dir_all(&path).expect("create isolated cli fmt test directory");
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
        fs::write(&full, content).expect("write test fixture");
        full
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn run_lira_fmt(cwd: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_lira"))
        .current_dir(cwd)
        .arg("fmt")
        .args(args)
        .output()
        .expect("execute lira fmt")
}

fn run_lira_fmt_with_stdin(cwd: &Path, args: &[&str], stdin_data: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_lira"))
        .current_dir(cwd)
        .arg("fmt")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn lira fmt");

    child
        .stdin
        .as_mut()
        .expect("stdin pipe")
        .write_all(stdin_data.as_bytes())
        .expect("write stdin");

    child.wait_with_output().expect("wait for lira fmt")
}

#[test]
fn formats_directory_recursively_skips_ignored_dirs_and_only_rewrites_changed() {
    let dir = TempDir::new("recursive");
    let messy_li = dir.write("src/app.li", "fn add(a:int,b:int)->int{\nreturn a+b\n}\n");
    let clean_li = dir.write("src/clean.li", "fn ok() -> int {\n    return 1\n}\n");
    let messy_liui = dir.write(
        "ui/view.liui",
        "Window {\ntitle:\"Hi\"\nVBox {\nLabel { text:${\"a\"+\"b\"} }\n}\n}\n",
    );
    // Ignored directories must never be visited or touched even if broken.
    let ignored_target = dir.write("target/bad.li", "fn broken( {");
    let ignored_git = dir.write(".git/bad.li", "fn broken( {");
    let ignored_node = dir.write("node_modules/bad.liui", "Window { title: }");

    // 1. `--check` detects the two unformatted files and exits 1 without modifying them.
    let check_before = run_lira_fmt(dir.path(), &["--check"]);
    let check_stdout = String::from_utf8_lossy(&check_before.stdout);
    let check_stderr = String::from_utf8_lossy(&check_before.stderr);
    assert_eq!(
        check_before.status.code(),
        Some(1),
        "expected exit 1 on unformatted files\nstdout:\n{check_stdout}\nstderr:\n{check_stderr}"
    );
    assert!(check_stdout.contains("src/app.li"), "{check_stdout}");
    assert!(check_stdout.contains("ui/view.liui"), "{check_stdout}");
    assert!(!check_stdout.contains("src/clean.li"), "{check_stdout}");
    assert_eq!(
        fs::read_to_string(&messy_li).unwrap(),
        "fn add(a:int,b:int)->int{\nreturn a+b\n}\n"
    );

    // 2. Default mode rewrites only the 2 changed files and reports summary.
    let fmt_out = run_lira_fmt(dir.path(), &[]);
    let fmt_stdout = String::from_utf8_lossy(&fmt_out.stdout);
    let fmt_stderr = String::from_utf8_lossy(&fmt_out.stderr);
    assert!(
        fmt_out.status.success(),
        "expected exit 0\nstdout:\n{fmt_stdout}\nstderr:\n{fmt_stderr}"
    );
    assert!(fmt_stdout.contains("Formatted src/app.li"), "{fmt_stdout}");
    assert!(
        fmt_stdout.contains("Formatted ui/view.liui"),
        "{fmt_stdout}"
    );
    assert!(
        !fmt_stdout.contains("Formatted src/clean.li"),
        "{fmt_stdout}"
    );
    assert!(
        fmt_stdout.contains("Formatted 2 of 3 file(s)"),
        "{fmt_stdout}"
    );

    assert_eq!(
        fs::read_to_string(&messy_li).unwrap(),
        "fn add(a: int, b: int) -> int {\n    return a + b\n}\n"
    );
    assert_eq!(
        fs::read_to_string(&clean_li).unwrap(),
        "fn ok() -> int {\n    return 1\n}\n"
    );
    assert_eq!(
        fs::read_to_string(&messy_liui).unwrap(),
        "Window {\n    title: \"Hi\"\n    VBox {\n        Label { text: ${\"a\" + \"b\"} }\n    }\n}\n"
    );
    // Ignored directories untouched.
    assert_eq!(fs::read_to_string(&ignored_target).unwrap(), "fn broken( {");
    assert_eq!(fs::read_to_string(&ignored_git).unwrap(), "fn broken( {");
    assert_eq!(
        fs::read_to_string(&ignored_node).unwrap(),
        "Window { title: }"
    );

    // 3. Re-running `--check` now succeeds with exit 0 and empty output.
    let check_after = run_lira_fmt(dir.path(), &["--check"]);
    assert!(
        check_after.status.success(),
        "expected exit 0 after formatting: {}",
        String::from_utf8_lossy(&check_after.stdout)
    );
    assert!(check_after.stdout.is_empty());

    // 4. Re-running default mode reports all files already formatted.
    let fmt_again = run_lira_fmt(dir.path(), &[]);
    let again_stdout = String::from_utf8_lossy(&fmt_again.stdout);
    assert!(fmt_again.status.success());
    assert!(
        again_stdout.contains("All 3 file(s) already formatted"),
        "{again_stdout}"
    );
}

#[test]
fn supports_stdout_flag_for_single_file_without_modifying_file() {
    let dir = TempDir::new("stdout");
    let orig = "let x=1+2\n";
    let file = dir.write("sample.li", orig);

    let output = run_lira_fmt(dir.path(), &[file.to_str().unwrap(), "--stdout"]);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout), "let x = 1 + 2\n");
    assert_eq!(fs::read_to_string(&file).unwrap(), orig);
}

#[test]
fn supports_stdin_formatting_and_check_for_li_and_liui() {
    let dir = TempDir::new("stdin");

    let li_out = run_lira_fmt_with_stdin(dir.path(), &["-"], "fn f(x:int)->int{\nreturn x*2\n}\n");
    assert!(
        li_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&li_out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&li_out.stdout),
        "fn f(x: int) -> int {\n    return x * 2\n}\n"
    );

    let liui_out =
        run_lira_fmt_with_stdin(dir.path(), &["-", "--liui"], "Window {\ntitle:\"App\"\n}\n");
    assert!(
        liui_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&liui_out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&liui_out.stdout),
        "Window {\n    title: \"App\"\n}\n"
    );

    let check_dirty = run_lira_fmt_with_stdin(dir.path(), &["-", "--check"], "let x=1\n");
    assert_eq!(check_dirty.status.code(), Some(1));
    assert_eq!(String::from_utf8_lossy(&check_dirty.stdout), "<stdin>\n");

    let check_clean = run_lira_fmt_with_stdin(dir.path(), &["-", "--check"], "let x = 1\n");
    assert!(check_clean.status.success());
}

#[test]
fn refuses_invalid_syntax_without_modifying_file_and_rejects_bad_cli_usage() {
    let dir = TempDir::new("errors");
    let broken_src = "fn broken( {\n";
    let broken = dir.write("broken.li", broken_src);

    let out = run_lira_fmt(dir.path(), &[broken.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("parse error"), "{stderr}");
    // Original file must remain untouched!
    assert_eq!(fs::read_to_string(&broken).unwrap(), broken_src);

    // Missing path
    let missing = run_lira_fmt(dir.path(), &["nonexistent.li"]);
    assert_eq!(missing.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&missing.stderr).contains("path not found"));

    // Unsupported extension
    let txt = dir.write("notes.txt", "hello");
    let bad_ext = run_lira_fmt(dir.path(), &[txt.to_str().unwrap()]);
    assert_eq!(bad_ext.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&bad_ext.stderr).contains("expected a .li or .liui"));

    // Conflicting flags
    let conflict = run_lira_fmt(dir.path(), &["--check", "--stdout"]);
    assert_eq!(conflict.status.code(), Some(1));

    // --stdout on directory must fail
    let stdout_dir = run_lira_fmt(dir.path(), &[dir.path().to_str().unwrap(), "--stdout"]);
    assert_eq!(stdout_dir.status.code(), Some(1));

    // --help exits 0
    let help = run_lira_fmt(dir.path(), &["--help"]);
    assert!(help.status.success());
    let help_stdout = String::from_utf8_lossy(&help.stdout);
    assert!(help_stdout.contains("--check") && help_stdout.contains("--stdout"));
}

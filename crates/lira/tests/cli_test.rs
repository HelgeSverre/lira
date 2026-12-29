//! CLI integration tests for `lira test`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_TEMP_DIR: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let id = NEXT_TEMP_DIR.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("lira-cli-test-{label}-{}-{id}", std::process::id()));
        fs::create_dir_all(&path).expect("create isolated cli test directory");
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

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("resolve repository root")
}

fn run_lira_test(cwd: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_lira"))
        .current_dir(cwd)
        .arg("test")
        .args(args)
        .output()
        .expect("execute lira test")
}

#[test]
fn discovers_test_files_recursively_and_ignores_non_tests_and_ignored_dirs() {
    let dir = TempDir::new("discover");
    dir.write("alpha_test.li", "assert(1 + 1 == 2)\n");
    dir.write("nested/test_beta.li", "assert(2 * 3 == 6)\n");
    // Non-test .li files must be ignored during directory discovery.
    dir.write("helper.li", "let broken: int = \"not an int\"\n");
    dir.write("test.li", "let broken: int = \"not an int\"\n");
    // Ignored directories must never be walked.
    dir.write("target/ignored_test.li", "assert(false)\n");
    dir.write(".git/test_ignored.li", "assert(false)\n");
    dir.write("node_modules/ignored_test.li", "assert(false)\n");

    let output = run_lira_test(dir.path(), &[]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(
        output.status.success(),
        "expected exit 0\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(stdout.contains("PASS alpha_test.li"), "{stdout}");
    assert!(stdout.contains("PASS nested/test_beta.li"), "{stdout}");
    assert!(!stdout.contains("helper.li"), "{stdout}");
    assert!(!stdout.contains("ignored_test.li"), "{stdout}");
    assert!(!stdout.contains("test_ignored.li"), "{stdout}");
    assert!(
        stdout.contains("test result: ok. 2 passed; 0 failed; 0 skipped;"),
        "{stdout}"
    );
}

#[test]
fn runs_individual_test_functions_and_supports_filter() {
    let dir = TempDir::new("fn_tests");
    let file = dir.write(
        "math_test.li",
        r#"
fn add(a: int, b: int) -> int { a + b }

fn test_addition() {
    assert(add(2, 3) == 5)
}

fn test_failing_assertion() {
    println("about to fail")
    assert(add(2, 2) == 5)
}

fn test_multiplication() {
    assert(3 * 4 == 12)
}

// Helper taking an argument must not be discovered as a zero-arg test.
fn test_helper(n: int) -> int { n + 1 }
"#,
    );

    // Run full file: 2 pass, 1 fail, exit 1.
    let all = run_lira_test(dir.path(), &[file.to_str().unwrap()]);
    let stdout = String::from_utf8_lossy(&all.stdout);
    assert_eq!(all.status.code(), Some(1), "expected exit 1\n{stdout}");
    assert!(stdout.contains("PASS "), "{stdout}");
    assert!(stdout.contains("::test_addition"), "{stdout}");
    assert!(stdout.contains("::test_multiplication"), "{stdout}");
    assert!(stdout.contains("FAIL "), "{stdout}");
    assert!(stdout.contains("::test_failing_assertion"), "{stdout}");
    assert!(stdout.contains("assertion failed"), "{stdout}");
    assert!(stdout.contains("about to fail"), "{stdout}");
    assert!(!stdout.contains("test_helper"), "{stdout}");
    assert!(
        stdout.contains("test result: FAILED. 2 passed; 1 failed; 0 skipped;"),
        "{stdout}"
    );

    // Filter to only passing subset: 1 pass, 0 fail, exit 0.
    let filtered = run_lira_test(dir.path(), &["math_test.li", "--filter", "multiplication"]);
    let filtered_stdout = String::from_utf8_lossy(&filtered.stdout);
    assert!(
        filtered.status.success(),
        "expected filtered run to pass\n{filtered_stdout}"
    );
    assert!(
        filtered_stdout.contains("PASS math_test.li::test_multiplication"),
        "{filtered_stdout}"
    );
    assert!(
        !filtered_stdout.contains("test_addition"),
        "{filtered_stdout}"
    );
    assert!(
        !filtered_stdout.contains("test_failing_assertion"),
        "{filtered_stdout}"
    );
    assert!(
        filtered_stdout.contains("test result: ok. 1 passed; 0 failed; 0 skipped;"),
        "{filtered_stdout}"
    );
}

#[test]
fn detects_std_test_pass_and_fail_markers() {
    let dir = TempDir::new("std_test");
    let passing = dir.write(
        "pass_test.li",
        r#"
import std.test

test("addition", assert_eq(2 + 2, 4))
test("strings", assert_eq_str("lira", "lira"))
"#,
    );
    let failing = dir.write(
        "fail_test.li",
        r#"
import std.test

test("ok case", assert_eq(1, 1))
test("broken case", assert_eq(2 + 2, 5))
"#,
    );

    // Run from repo root so `import std.test` resolves `stdlib/test.li`.
    let pass_out = run_lira_test(&repo_root(), &[passing.to_str().unwrap()]);
    let pass_stdout = String::from_utf8_lossy(&pass_out.stdout);
    let pass_stderr = String::from_utf8_lossy(&pass_out.stderr);
    assert!(
        pass_out.status.success(),
        "expected std.test passing file to succeed\nstdout:\n{pass_stdout}\nstderr:\n{pass_stderr}"
    );
    assert!(
        pass_stdout.contains("test result: ok. 1 passed; 0 failed; 0 skipped;"),
        "{pass_stdout}"
    );

    let fail_out = run_lira_test(&repo_root(), &[failing.to_str().unwrap()]);
    let fail_stdout = String::from_utf8_lossy(&fail_out.stdout);
    assert_eq!(
        fail_out.status.code(),
        Some(1),
        "expected [FAIL] marker to fail run\n{fail_stdout}"
    );
    assert!(fail_stdout.contains("FAIL "), "{fail_stdout}");
    assert!(fail_stdout.contains("[FAIL] broken case"), "{fail_stdout}");
    assert!(fail_stdout.contains("Expected: 5, Got: 4"), "{fail_stdout}");
    assert!(
        fail_stdout.contains("test result: FAILED. 0 passed; 1 failed; 0 skipped;"),
        "{fail_stdout}"
    );
}

#[test]
fn honors_expect_expect_contains_expect_error_and_skip_directives() {
    let dir = TempDir::new("directives");
    dir.write(
        "a_expect_pass_test.li",
        r#"
// @expect: hello
// @expect: 42
// @expect-contains: 42
println("hello")
println(42)
"#,
    );
    dir.write(
        "b_expect_error_pass_test.li",
        r#"
// @expect-error
let bad: int = "wrong type"
"#,
    );
    dir.write(
        "c_skip_test.li",
        r#"
// @skip
assert(false)
"#,
    );

    let pass_out = run_lira_test(dir.path(), &[]);
    let pass_stdout = String::from_utf8_lossy(&pass_out.stdout);
    assert!(
        pass_out.status.success(),
        "expected directive suite to pass\n{pass_stdout}"
    );
    assert!(
        pass_stdout.contains("PASS a_expect_pass_test.li"),
        "{pass_stdout}"
    );
    assert!(
        pass_stdout.contains("PASS b_expect_error_pass_test.li"),
        "{pass_stdout}"
    );
    assert!(pass_stdout.contains("SKIP c_skip_test.li"), "{pass_stdout}");
    assert!(
        pass_stdout.contains("test result: ok. 2 passed; 0 failed; 1 skipped;"),
        "{pass_stdout}"
    );

    // Negative: @expect mismatch and @expect-error that unexpectedly succeeds must both fail.
    let mismatch = dir.write(
        "d_mismatch_test.li",
        r#"
// @expect: expected line
println("different line")
"#,
    );
    let unexpected_ok = dir.write(
        "e_unexpected_ok_test.li",
        r#"
// @expect-error
let valid: int = 123
println(valid)
"#,
    );

    let fail_out = run_lira_test(
        dir.path(),
        &[mismatch.to_str().unwrap(), unexpected_ok.to_str().unwrap()],
    );
    let fail_stdout = String::from_utf8_lossy(&fail_out.stdout);
    assert_eq!(fail_out.status.code(), Some(1), "{fail_stdout}");
    assert!(fail_stdout.contains("line 0 mismatch"), "{fail_stdout}");
    assert!(fail_stdout.contains("expected error"), "{fail_stdout}");
    assert!(
        fail_stdout.contains("test result: FAILED. 0 passed; 2 failed; 0 skipped;"),
        "{fail_stdout}"
    );
}

#[test]
fn compile_error_reports_failure_and_exits_nonzero() {
    let dir = TempDir::new("compile_err");
    dir.write("broken_test.li", "let x: int = true\n");

    let output = run_lira_test(dir.path(), &[]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(1), "{stdout}");
    assert!(stdout.contains("FAIL broken_test.li"), "{stdout}");
    assert!(stdout.contains("compile error"), "{stdout}");
    assert!(
        stdout.contains("test result: FAILED. 0 passed; 1 failed; 0 skipped;"),
        "{stdout}"
    );
}

#[test]
fn missing_explicit_path_and_invalid_flags_exit_nonzero() {
    let dir = TempDir::new("cli_errors");

    let missing = run_lira_test(dir.path(), &["does_not_exist_test.li"]);
    let missing_stderr = String::from_utf8_lossy(&missing.stderr);
    assert_eq!(missing.status.code(), Some(1));
    assert!(
        missing_stderr.contains("test path not found")
            && missing_stderr.contains("does_not_exist_test.li"),
        "unexpected stderr: {missing_stderr}"
    );

    let missing_filter = run_lira_test(dir.path(), &["--filter"]);
    let filter_stderr = String::from_utf8_lossy(&missing_filter.stderr);
    assert_eq!(missing_filter.status.code(), Some(1));
    assert!(
        filter_stderr.contains("--filter"),
        "unexpected stderr: {filter_stderr}"
    );

    let non_lira = dir.write("notes.txt", "not lira");
    let non_lira_out = run_lira_test(dir.path(), &[non_lira.to_str().unwrap()]);
    let non_lira_stderr = String::from_utf8_lossy(&non_lira_out.stderr);
    assert_eq!(non_lira_out.status.code(), Some(1));
    assert!(
        non_lira_stderr.contains("expected a .li test file"),
        "unexpected stderr: {non_lira_stderr}"
    );

    let help = run_lira_test(dir.path(), &["--help"]);
    let help_stdout = String::from_utf8_lossy(&help.stdout);
    assert!(help.status.success(), "{help_stdout}");
    assert!(help_stdout.contains("--filter"), "{help_stdout}");
}

#[test]
fn function_tests_detect_bool_false_return_and_std_test_fail_marker() {
    let dir = TempDir::new("fn_std_test");
    let file = dir.write(
        "suite_test.li",
        r#"
import std.test

fn test_bool_pass() -> bool {
    return assert_eq(3 + 4, 7)
}

fn test_bool_fail() -> bool {
    return assert_eq(3 + 4, 8)
}

fn test_marker_fail() {
    test("nested check", assert_eq_str("a", "b"))
}
"#,
    );

    let output = run_lira_test(&repo_root(), &[file.to_str().unwrap()]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(1), "{stdout}");
    assert!(stdout.contains("PASS "), "{stdout}");
    assert!(stdout.contains("::test_bool_pass"), "{stdout}");
    assert!(stdout.contains("::test_bool_fail"), "{stdout}");
    assert!(stdout.contains("test function returned false"), "{stdout}");
    assert!(stdout.contains("Expected: 8, Got: 7"), "{stdout}");
    assert!(stdout.contains("::test_marker_fail"), "{stdout}");
    assert!(stdout.contains("[FAIL] nested check"), "{stdout}");
    assert!(
        stdout.contains("test result: FAILED. 1 passed; 2 failed; 0 skipped;"),
        "{stdout}"
    );

    // Filter matching zero cases succeeds with 0/0/0.
    let empty = run_lira_test(
        &repo_root(),
        &[file.to_str().unwrap(), "--filter", "no_such_case"],
    );
    let empty_stdout = String::from_utf8_lossy(&empty.stdout);
    assert!(empty.status.success(), "{empty_stdout}");
    assert!(
        empty_stdout.contains("test result: ok. 0 passed; 0 failed; 0 skipped;"),
        "{empty_stdout}"
    );
}

#[test]
fn cli_ui_check_compile_disasm_supports_multifile_liui_imports() {
    let dir = TempDir::new("multifile_liui");
    dir.write(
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
import components.badge.{Badge as StatusBadge}

Window {
    title: "Multi-file App"
    width: 320
    height: 200

    VBox {
        StatusBadge {
            text: "Ready"
        }
    }
}
"#,
    );
    let lic = dir.path().join("app.lic");

    let ui_out = Command::new(env!("CARGO_BIN_EXE_lira"))
        .current_dir(&repo_root())
        .args(["ui", app.to_str().unwrap()])
        .output()
        .expect("run lira ui");
    assert!(
        ui_out.status.success(),
        "lira ui failed: {}",
        String::from_utf8_lossy(&ui_out.stderr)
    );
    let lowered = String::from_utf8_lossy(&ui_out.stdout);
    assert!(lowered.contains("Multi-file App"), "{lowered}");
    assert!(lowered.contains("Ready"), "{lowered}");

    let check_out = Command::new(env!("CARGO_BIN_EXE_lira"))
        .current_dir(&repo_root())
        .args(["check", app.to_str().unwrap()])
        .output()
        .expect("run lira check");
    assert!(
        check_out.status.success(),
        "lira check failed: {}",
        String::from_utf8_lossy(&check_out.stderr)
    );

    let compile_out = Command::new(env!("CARGO_BIN_EXE_lira"))
        .current_dir(&repo_root())
        .args([
            "compile",
            app.to_str().unwrap(),
            "-o",
            lic.to_str().unwrap(),
        ])
        .output()
        .expect("run lira compile");
    assert!(
        compile_out.status.success(),
        "lira compile failed: {}",
        String::from_utf8_lossy(&compile_out.stderr)
    );

    let disasm_out = Command::new(env!("CARGO_BIN_EXE_lira"))
        .current_dir(&repo_root())
        .args(["disasm", lic.to_str().unwrap()])
        .output()
        .expect("run lira disasm");
    assert!(
        disasm_out.status.success(),
        "lira disasm failed: {}",
        String::from_utf8_lossy(&disasm_out.stderr)
    );
    let disasm = String::from_utf8_lossy(&disasm_out.stdout);
    assert!(disasm.contains("Version:        3 (current)"), "{disasm}");
    assert!(disasm.contains("CallHost const:"), "{disasm}");
}

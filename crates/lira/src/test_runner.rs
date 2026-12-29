//! First-class `lira test` CLI test runner.
//!
//! Discovers Lira test files (`*_test.li` / `test_*.li` or explicitly passed
//! `.li` files), supports directive-based tests (`// @skip`, `// @expect:`,
//! `// @expect-contains:`, `// @expect-error`, `// @expect-compile-error`,
//! `// @expect-runtime-error`), `std.test` `[FAIL]` output markers, and
//! function-level discovery of top-level zero-argument `fn test_*()` cases via
//! the VM callback API.

use lirac::ast::StatementKind;
use liravm::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const IGNORED_DIRS: &[&str] = &["target", ".git", "node_modules"];

#[derive(Debug, Default, PartialEq, Eq)]
struct TestArgs {
    paths: Vec<PathBuf>,
    filter: Option<String>,
    show_help: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum ErrorExpectation {
    #[default]
    None,
    Any,
    Compile,
    Runtime,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct FileDirectives {
    expect_lines: Vec<String>,
    expect_contains: Vec<String>,
    expect_error: ErrorExpectation,
    skip: bool,
}

impl FileDirectives {
    fn has_output_expectations(&self) -> bool {
        !self.expect_lines.is_empty() || !self.expect_contains.is_empty()
    }
}

#[derive(Debug)]
enum CaseOutcome {
    Pass,
    Fail { reason: String, output: String },
    Skip,
}

#[derive(Debug, Default)]
struct RunSummary {
    passed: usize,
    failed: usize,
    skipped: usize,
}

/// Entry point for `lira test [paths...] [--filter <pattern>]`.
pub fn run_command(args: &[String]) -> Result<i32, String> {
    let parsed = parse_args(args)?;
    if parsed.show_help {
        print_test_usage();
        return Ok(0);
    }

    let files = discover_test_files(&parsed.paths)?;
    let filter = parsed.filter.as_deref();
    let suite_start = Instant::now();
    let mut summary = RunSummary::default();

    for file in &files {
        run_test_file(file, filter, &mut summary);
    }

    let total = summary.passed + summary.failed + summary.skipped;
    if total > 0 {
        println!();
    }

    let status = if summary.failed == 0 { "ok" } else { "FAILED" };
    println!(
        "test result: {status}. {} passed; {} failed; {} skipped; finished in {}",
        summary.passed,
        summary.failed,
        summary.skipped,
        format_duration(suite_start.elapsed())
    );

    Ok(if summary.failed == 0 { 0 } else { 1 })
}

fn print_test_usage() {
    println!(
        r#"Usage: lira test [paths...] [--filter <pattern>]

Discover and run Lira tests.

ARGUMENTS:
    [paths...]             Test files (.li) or directories to search recursively
                           (defaults to current directory, matching *_test.li and test_*.li)

OPTIONS:
    --filter <pattern>     Run only tests whose name contains <pattern>
    -h, --help             Show this help message"#
    );
}

fn parse_args(args: &[String]) -> Result<TestArgs, String> {
    let mut parsed = TestArgs::default();
    let mut iter = args.iter();
    let mut positional_only = false;

    while let Some(arg) = iter.next() {
        if positional_only {
            parsed.paths.push(PathBuf::from(arg));
            continue;
        }

        match arg.as_str() {
            "--" => positional_only = true,
            "-h" | "--help" => {
                parsed.show_help = true;
                return Ok(parsed);
            }
            "--filter" => {
                let value = iter.next().ok_or_else(|| {
                    "Error: --filter requires a pattern argument\nUsage: lira test [paths...] [--filter <pattern>]".to_string()
                })?;
                parsed.filter = Some(value.clone());
            }
            other if other.starts_with("--filter=") => {
                let value = &other["--filter=".len()..];
                parsed.filter = Some(value.to_string());
            }
            other if other.starts_with('-') => {
                return Err(format!(
                    "Error: unknown option for `lira test`: {other}\nUsage: lira test [paths...] [--filter <pattern>]"
                ));
            }
            path => parsed.paths.push(PathBuf::from(path)),
        }
    }

    Ok(parsed)
}

fn is_test_file_name(file_name: &str) -> bool {
    file_name.ends_with(".li")
        && (file_name.ends_with("_test.li") || file_name.starts_with("test_"))
}

fn discover_test_files(paths: &[PathBuf]) -> Result<Vec<PathBuf>, String> {
    let mut discovered = Vec::new();

    if paths.is_empty() {
        walk_test_dir(Path::new("."), &mut discovered)?;
    } else {
        for path in paths {
            let metadata = fs::metadata(path)
                .map_err(|_| format!("Error: test path not found: {}", path.display()))?;
            if metadata.is_dir() {
                walk_test_dir(path, &mut discovered)?;
            } else if metadata.is_file() {
                if path.extension().and_then(|ext| ext.to_str()) != Some("li") {
                    return Err(format!(
                        "Error: expected a .li test file or directory: {}",
                        path.display()
                    ));
                }
                discovered.push(path.clone());
            } else {
                return Err(format!(
                    "Error: unsupported test path type: {}",
                    path.display()
                ));
            }
        }
    }

    discovered.sort();
    discovered.dedup();
    Ok(discovered)
}

fn walk_test_dir(dir: &Path, discovered: &mut Vec<PathBuf>) -> Result<(), String> {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .map_err(|err| format!("Failed to read directory {}: {err}", dir.display()))?
        .collect::<Result<_, _>>()
        .map_err(|err| format!("Failed to read entry in {}: {err}", dir.display()))?;

    entries.sort_by_key(|entry| entry.file_name());

    for entry in entries {
        let file_type = entry
            .file_type()
            .map_err(|err| format!("Failed to inspect {}: {err}", entry.path().display()))?;
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };

        if file_type.is_dir() {
            if !IGNORED_DIRS.contains(&name_str) {
                walk_test_dir(&entry.path(), discovered)?;
            }
        } else if file_type.is_file() && is_test_file_name(name_str) {
            discovered.push(entry.path());
        }
    }

    Ok(())
}

fn parse_directives(source: &str) -> FileDirectives {
    let mut directives = FileDirectives::default();

    for line in source.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("// @expect-compile-error") {
            directives.expect_error = ErrorExpectation::Compile;
        } else if trimmed.starts_with("// @expect-runtime-error") {
            directives.expect_error = ErrorExpectation::Runtime;
        } else if let Some(rest) = trimmed.strip_prefix("// @expect:") {
            directives.expect_lines.push(rest.trim().to_string());
        } else if let Some(rest) = trimmed.strip_prefix("// @expect-contains:") {
            directives.expect_contains.push(rest.trim().to_string());
        } else if trimmed.starts_with("// @expect-error") {
            directives.expect_error = ErrorExpectation::Any;
        } else if trimmed.starts_with("// @skip") {
            directives.skip = true;
        }
    }

    directives
}

fn discover_test_functions(source: &str) -> Option<Vec<String>> {
    let program = lirac::parse_source(source).ok()?;
    let names = program
        .statements
        .into_iter()
        .filter_map(|stmt| match stmt.kind {
            StatementKind::FnDecl {
                name,
                type_params,
                params,
                ..
            } if name.starts_with("test_") && params.is_empty() && type_params.is_empty() => {
                Some(name)
            }
            _ => None,
        })
        .collect();
    Some(names)
}

fn matches_filter(filter: Option<&str>, case_name: &str) -> bool {
    filter.is_none_or(|pattern| case_name.contains(pattern))
}

fn format_display_path(path: &Path) -> String {
    let raw = path.to_string_lossy();
    raw.strip_prefix("./").unwrap_or(&raw).to_string()
}

fn format_duration(elapsed: Duration) -> String {
    let millis = elapsed.as_millis();
    if millis < 1_000 {
        format!("{millis}ms")
    } else {
        format!("{:.2}s", elapsed.as_secs_f64())
    }
}

fn has_std_test_failure(output: &str) -> bool {
    output
        .lines()
        .any(|line| line.trim_start().starts_with("[FAIL]"))
}

fn record_case(name: &str, outcome: CaseOutcome, elapsed: Duration, summary: &mut RunSummary) {
    match outcome {
        CaseOutcome::Pass => {
            summary.passed += 1;
            println!("  PASS {name} ({})", format_duration(elapsed));
        }
        CaseOutcome::Skip => {
            summary.skipped += 1;
            println!("  SKIP {name}");
        }
        CaseOutcome::Fail { reason, output } => {
            summary.failed += 1;
            println!("  FAIL {name} ({})", format_duration(elapsed));
            for line in reason.lines() {
                println!("      {line}");
            }
            if !output.is_empty() {
                println!("      output:");
                for line in output.lines() {
                    println!("        {line}");
                }
            }
        }
    }
}

fn run_test_file(path: &Path, filter: Option<&str>, summary: &mut RunSummary) {
    let display_path = format_display_path(path);
    let path_str = path.to_string_lossy();

    let source = match fs::read_to_string(path) {
        Ok(source) => source,
        Err(err) => {
            if matches_filter(filter, &display_path) {
                record_case(
                    &display_path,
                    CaseOutcome::Fail {
                        reason: format!("failed to read test file: {err}"),
                        output: String::new(),
                    },
                    Duration::ZERO,
                    summary,
                );
            }
            return;
        }
    };

    let directives = parse_directives(&source);
    let discovered_fns = if !directives.has_output_expectations()
        && directives.expect_error == ErrorExpectation::None
    {
        discover_test_functions(&source).unwrap_or_default()
    } else {
        Vec::new()
    };

    if directives.skip {
        let should_report_skip = matches_filter(filter, &display_path)
            || discovered_fns
                .iter()
                .any(|fn_name| matches_filter(filter, &format!("{display_path}::{fn_name}")));
        if should_report_skip {
            record_case(&display_path, CaseOutcome::Skip, Duration::ZERO, summary);
        }
        return;
    }

    if !discovered_fns.is_empty() {
        run_function_tests(
            &path_str,
            &display_path,
            &source,
            &discovered_fns,
            filter,
            summary,
        );
    } else if matches_filter(filter, &display_path) {
        run_script_test(&path_str, &display_path, &source, &directives, summary);
    }
}

fn run_function_tests(
    path_str: &str,
    display_path: &str,
    source: &str,
    test_fns: &[String],
    filter: Option<&str>,
    summary: &mut RunSummary,
) {
    let matching_fns: Vec<&str> = test_fns
        .iter()
        .map(String::as_str)
        .filter(|fn_name| matches_filter(filter, &format!("{display_path}::{fn_name}")))
        .collect();

    if matching_fns.is_empty() {
        return;
    }

    let setup_start = Instant::now();
    let bytecode = match lirac::compile_with_imports(path_str, source) {
        Ok(bytecode) => bytecode,
        Err(err) => {
            record_case(
                display_path,
                CaseOutcome::Fail {
                    reason: format!("compile error: {err}"),
                    output: String::new(),
                },
                setup_start.elapsed(),
                summary,
            );
            return;
        }
    };

    let program = match liravm::bytecode::load(&bytecode) {
        Ok(program) => program,
        Err(err) => {
            record_case(
                display_path,
                CaseOutcome::Fail {
                    reason: format!("failed to load bytecode: {err}"),
                    output: String::new(),
                },
                setup_start.elapsed(),
                summary,
            );
            return;
        }
    };

    let mut vm = liravm::VM::new(program);
    vm.set_fiber_mode(true);
    vm.set_capture_output(true);

    match vm.run() {
        Ok(0) => {
            let init_output = vm.get_output_string();
            if has_std_test_failure(&init_output) {
                record_case(
                    display_path,
                    CaseOutcome::Fail {
                        reason: "top-level initialization reported test failure ([FAIL])"
                            .to_string(),
                        output: init_output,
                    },
                    setup_start.elapsed(),
                    summary,
                );
                return;
            }
        }
        Ok(exit_code) => {
            record_case(
                display_path,
                CaseOutcome::Fail {
                    reason: format!("top-level initialization exited with status {exit_code}"),
                    output: vm.get_output_string(),
                },
                setup_start.elapsed(),
                summary,
            );
            return;
        }
        Err(err) => {
            record_case(
                display_path,
                CaseOutcome::Fail {
                    reason: format!("top-level initialization failed: {err}"),
                    output: vm.get_output_string(),
                },
                setup_start.elapsed(),
                summary,
            );
            return;
        }
    }

    for fn_name in matching_fns {
        let case_name = format!("{display_path}::{fn_name}");
        let start = Instant::now();
        let output_offset = vm.get_output_string().len();

        let outcome = match vm.lookup_function(fn_name) {
            None => CaseOutcome::Fail {
                reason: format!("test function '{fn_name}' not found in compiled bytecode"),
                output: String::new(),
            },
            Some(func) => {
                let call_result = vm.call_value(func, &[]);
                let all_output = vm.get_output_string();
                let case_output = &all_output[output_offset..];
                match call_result {
                    Err(err) => CaseOutcome::Fail {
                        reason: err,
                        output: case_output.to_string(),
                    },
                    Ok(Value::Bool(false)) => CaseOutcome::Fail {
                        reason: "test function returned false".to_string(),
                        output: case_output.to_string(),
                    },
                    Ok(_) if has_std_test_failure(case_output) => CaseOutcome::Fail {
                        reason: "std.test reported failure ([FAIL])".to_string(),
                        output: case_output.to_string(),
                    },
                    Ok(_) => CaseOutcome::Pass,
                }
            }
        };

        record_case(&case_name, outcome, start.elapsed(), summary);
    }
}

fn run_script_test(
    path_str: &str,
    display_path: &str,
    source: &str,
    directives: &FileDirectives,
    summary: &mut RunSummary,
) {
    let start = Instant::now();

    let bytecode = match lirac::compile_with_imports(path_str, source) {
        Ok(bytecode) => bytecode,
        Err(compile_err) => {
            let outcome = match directives.expect_error {
                ErrorExpectation::Compile | ErrorExpectation::Any => CaseOutcome::Pass,
                ErrorExpectation::Runtime => CaseOutcome::Fail {
                    reason: format!("expected runtime error, got compile error: {compile_err}"),
                    output: String::new(),
                },
                ErrorExpectation::None => CaseOutcome::Fail {
                    reason: format!("compile error: {compile_err}"),
                    output: String::new(),
                },
            };
            record_case(display_path, outcome, start.elapsed(), summary);
            return;
        }
    };

    if directives.expect_error == ErrorExpectation::Compile {
        record_case(
            display_path,
            CaseOutcome::Fail {
                reason: "expected compiler error, but compilation succeeded".to_string(),
                output: String::new(),
            },
            start.elapsed(),
            summary,
        );
        return;
    }

    let program = match liravm::bytecode::load(&bytecode) {
        Ok(program) => program,
        Err(err) => {
            record_case(
                display_path,
                CaseOutcome::Fail {
                    reason: format!("failed to load bytecode: {err}"),
                    output: String::new(),
                },
                start.elapsed(),
                summary,
            );
            return;
        }
    };

    let mut vm = liravm::VM::new(program);
    vm.set_fiber_mode(true);
    vm.set_capture_output(true);

    let run_result = vm.run();
    let output_lines = vm.get_output().to_vec();
    let output_raw = vm.get_output_string();

    let outcome = match run_result {
        Err(runtime_err) => match directives.expect_error {
            ErrorExpectation::Runtime | ErrorExpectation::Any => CaseOutcome::Pass,
            ErrorExpectation::None => CaseOutcome::Fail {
                reason: runtime_err,
                output: output_raw,
            },
            ErrorExpectation::Compile => unreachable!("handled above"),
        },
        Ok(exit_code) if exit_code != 0 => match directives.expect_error {
            ErrorExpectation::Runtime | ErrorExpectation::Any => CaseOutcome::Pass,
            ErrorExpectation::None => CaseOutcome::Fail {
                reason: format!("program exited with status {exit_code}"),
                output: output_raw,
            },
            ErrorExpectation::Compile => unreachable!("handled above"),
        },
        Ok(_) => match directives.expect_error {
            ErrorExpectation::Any => CaseOutcome::Fail {
                reason: "expected error, but program succeeded".to_string(),
                output: output_raw,
            },
            ErrorExpectation::Runtime => CaseOutcome::Fail {
                reason: "expected runtime error, but program succeeded".to_string(),
                output: output_raw,
            },
            ErrorExpectation::Compile => unreachable!("handled above"),
            ErrorExpectation::None => {
                validate_script_output(directives, &output_lines, &output_raw)
            }
        },
    };

    record_case(display_path, outcome, start.elapsed(), summary);
}

fn validate_script_output(
    directives: &FileDirectives,
    output_lines: &[String],
    output_raw: &str,
) -> CaseOutcome {
    for (index, expected) in directives.expect_lines.iter().enumerate() {
        match output_lines.get(index) {
            None => {
                return CaseOutcome::Fail {
                    reason: format!(
                        "expected output line {index}: '{expected}', but only got {} line(s)",
                        output_lines.len()
                    ),
                    output: output_raw.to_string(),
                };
            }
            Some(actual) if actual != expected => {
                return CaseOutcome::Fail {
                    reason: format!("line {index} mismatch: expected '{expected}', got '{actual}'"),
                    output: output_raw.to_string(),
                };
            }
            Some(_) => {}
        }
    }

    let joined = output_lines.join("\n");
    for expected in &directives.expect_contains {
        if !joined.contains(expected) {
            return CaseOutcome::Fail {
                reason: format!("output did not contain '{expected}'"),
                output: output_raw.to_string(),
            };
        }
    }

    if has_std_test_failure(output_raw) {
        return CaseOutcome::Fail {
            reason: "std.test reported failure ([FAIL])".to_string(),
            output: output_raw.to_string(),
        };
    }

    CaseOutcome::Pass
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_args_supports_paths_filter_and_help() {
        let args = vec![
            "dir_a".to_string(),
            "--filter".to_string(),
            "math".to_string(),
            "file_test.li".to_string(),
        ];
        let parsed = parse_args(&args).expect("valid args");
        assert_eq!(
            parsed.paths,
            vec![PathBuf::from("dir_a"), PathBuf::from("file_test.li")]
        );
        assert_eq!(parsed.filter.as_deref(), Some("math"));
        assert!(!parsed.show_help);

        let eq_args = vec!["--filter=add".to_string()];
        let parsed_eq = parse_args(&eq_args).expect("valid --filter= syntax");
        assert_eq!(parsed_eq.filter.as_deref(), Some("add"));

        let help_args = vec!["--help".to_string()];
        assert!(parse_args(&help_args).expect("help").show_help);
    }

    #[test]
    fn parse_args_rejects_missing_filter_value_and_unknown_flags() {
        let missing = vec!["--filter".to_string()];
        let err = parse_args(&missing).expect_err("missing filter value must error");
        assert!(err.contains("--filter"), "{err}");

        let unknown = vec!["--bogus".to_string()];
        let err = parse_args(&unknown).expect_err("unknown flag must error");
        assert!(err.contains("--bogus"), "{err}");
    }

    #[test]
    fn is_test_file_name_matches_conventions_only() {
        assert!(is_test_file_name("math_test.li"));
        assert!(is_test_file_name("test_math.li"));
        assert!(is_test_file_name("test_.li"));
        assert!(is_test_file_name("_test.li"));

        assert!(!is_test_file_name("test.li"));
        assert!(!is_test_file_name("helper.li"));
        assert!(!is_test_file_name("math_test.rs"));
        assert!(!is_test_file_name("test_math.lic"));
    }

    #[test]
    fn parse_directives_handles_all_supported_markers() {
        let source = r#"
// @expect: hello
// @expect-contains: world
// @expect-compile-error
// @skip
"#;
        let directives = parse_directives(source);
        assert_eq!(directives.expect_lines, vec!["hello"]);
        assert_eq!(directives.expect_contains, vec!["world"]);
        assert_eq!(directives.expect_error, ErrorExpectation::Compile);
        assert!(directives.skip);
    }

    #[test]
    fn discover_test_functions_filters_to_top_level_zero_arg_non_generic() {
        let source = r#"
fn helper() {}
fn test_one() { assert(true) }
fn test_with_arg(x: int) { println(x) }
fn test_generic<T>() {}
fn test_two() { assert(1 == 1) }
"#;
        let fns = discover_test_functions(source).expect("parses");
        assert_eq!(fns, vec!["test_one", "test_two"]);
    }

    #[test]
    fn std_test_failure_marker_ignores_expected_fail_and_pass() {
        assert!(has_std_test_failure("  [FAIL] addition\n"));
        assert!(has_std_test_failure("[FAIL] bare\n"));
        assert!(!has_std_test_failure(
            "  [PASS] ok\n  [EXPECTED FAIL] known\n"
        ));
    }
}

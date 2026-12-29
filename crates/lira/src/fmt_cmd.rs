//! First-class `lira fmt` CLI code formatter for `.li` and `.liui` files.
//!
//! Usage:
//!   lira fmt [paths...] [--check] [--stdout] [--liui]
//!
//! - Discovers `.li` and `.liui` files recursively for directories (skipping
//!   `target`, `.git`, and `node_modules`).
//! - Reads from stdin when `-` is given.
//! - `--check` prints paths that differ from formatted output and exits with
//!   code `1` if any files need formatting or fail to parse (`0` if all clean).
//! - `--stdout` writes formatted output to stdout for a single file or `-`.
//! - Default mode rewrites only files whose contents actually changed.

use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

const IGNORED_DIRS: &[&str] = &["target", ".git", "node_modules"];

#[derive(Debug, Default, PartialEq, Eq)]
struct FmtArgs {
    paths: Vec<PathBuf>,
    read_stdin: bool,
    check: bool,
    stdout: bool,
    stdin_is_liui: bool,
    show_help: bool,
}

/// Entry point for `lira fmt [paths...] [--check] [--stdout]`.
pub fn run_command(args: &[String]) -> Result<i32, String> {
    let parsed = parse_args(args)?;
    if parsed.show_help {
        print_fmt_usage();
        return Ok(0);
    }

    if parsed.read_stdin {
        return run_stdin(&parsed);
    }

    if parsed.stdout {
        return run_single_file_stdout(&parsed.paths);
    }

    let files = discover_source_files(&parsed.paths)?;
    if files.is_empty() {
        if !parsed.check {
            println!("No .li or .liui files found");
        }
        return Ok(0);
    }

    let mut changed = 0usize;
    let mut errors = 0usize;

    for path in &files {
        let display = format_display_path(path);
        let source = match fs::read_to_string(path) {
            Ok(source) => source,
            Err(err) => {
                eprintln!("{display}: failed to read file: {err}");
                errors += 1;
                continue;
            }
        };

        let formatted = match format_for_path(path, &source) {
            Ok(formatted) => formatted,
            Err(err) => {
                eprintln!("{display}: {err}");
                errors += 1;
                continue;
            }
        };

        if formatted != source {
            changed += 1;
            if parsed.check {
                println!("{display}");
            } else if let Err(err) = fs::write(path, formatted) {
                eprintln!("{display}: failed to write file: {err}");
                errors += 1;
            } else {
                println!("Formatted {display}");
            }
        }
    }

    if parsed.check {
        return Ok(if changed == 0 && errors == 0 { 0 } else { 1 });
    }

    if errors > 0 {
        return Ok(1);
    }

    let total = files.len();
    if changed == 0 {
        println!("All {total} file(s) already formatted");
    } else {
        println!("Formatted {changed} of {total} file(s)");
    }

    Ok(0)
}

fn run_stdin(parsed: &FmtArgs) -> Result<i32, String> {
    let mut source = String::new();
    io::stdin()
        .read_to_string(&mut source)
        .map_err(|err| format!("Failed to read stdin: {err}"))?;

    let formatted = if parsed.stdin_is_liui {
        lira_fmt::format_liui(&source).map_err(|err| format!("<stdin>: {err}"))?
    } else {
        lira_fmt::format_lira(&source).map_err(|err| format!("<stdin>: {err}"))?
    };

    if parsed.check {
        if formatted != source {
            println!("<stdin>");
            return Ok(1);
        }
        return Ok(0);
    }

    print!("{formatted}");
    Ok(0)
}

fn run_single_file_stdout(paths: &[PathBuf]) -> Result<i32, String> {
    let [path] = paths else {
        return Err(
            "Error: --stdout requires exactly one file path or '-' (stdin)\nUsage: lira fmt <file.li|.liui|-> --stdout"
                .to_string(),
        );
    };

    let metadata =
        fs::metadata(path).map_err(|_| format!("Error: path not found: {}", path.display()))?;
    if !metadata.is_file() {
        return Err(format!(
            "Error: --stdout requires a single .li or .liui file, not a directory: {}",
            path.display()
        ));
    }
    if !is_formattable_file(path) {
        return Err(format!(
            "Error: expected a .li or .liui file: {}",
            path.display()
        ));
    }

    let display = format_display_path(path);
    let source =
        fs::read_to_string(path).map_err(|err| format!("Failed to read {display}: {err}"))?;
    let formatted = format_for_path(path, &source).map_err(|err| format!("{display}: {err}"))?;
    print!("{formatted}");
    Ok(0)
}

fn print_fmt_usage() {
    println!(
        r#"Usage: lira fmt [paths...] [--check] [--stdout]

Format Lira (.li) and Lira UI (.liui) source files.

ARGUMENTS:
    [paths...]             Files (.li, .liui), directories to format recursively
                           (defaults to current directory), or '-' to read stdin

OPTIONS:
    --check                Check formatting without writing files; exit 1 if any differ
    --stdout               Print formatted output to stdout (single file or '-')
    --liui                 Format stdin ('-') as a .liui file instead of .li
    -h, --help             Show this help message"#
    );
}

fn parse_args(args: &[String]) -> Result<FmtArgs, String> {
    let mut parsed = FmtArgs::default();
    let mut positional_only = false;

    for arg in args {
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
            "--check" => parsed.check = true,
            "--stdout" => parsed.stdout = true,
            "--liui" => parsed.stdin_is_liui = true,
            "-" => parsed.read_stdin = true,
            other if other.starts_with('-') => {
                return Err(format!(
                    "Error: unknown option for `lira fmt`: {other}\nUsage: lira fmt [paths...] [--check] [--stdout]"
                ));
            }
            path => parsed.paths.push(PathBuf::from(path)),
        }
    }

    if parsed.check && parsed.stdout {
        return Err("Error: --check and --stdout cannot be used together".to_string());
    }
    if parsed.read_stdin && !parsed.paths.is_empty() {
        return Err("Error: '-' (stdin) cannot be combined with file paths".to_string());
    }

    Ok(parsed)
}

fn is_formattable_file(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|ext| ext.to_str()),
        Some("li" | "liui")
    )
}

fn format_for_path(path: &Path, source: &str) -> Result<String, lira_fmt::FormatError> {
    match path.extension().and_then(|ext| ext.to_str()) {
        Some("liui") => lira_fmt::format_liui(source),
        _ => lira_fmt::format_lira(source),
    }
}

fn discover_source_files(paths: &[PathBuf]) -> Result<Vec<PathBuf>, String> {
    let mut discovered = Vec::new();

    if paths.is_empty() {
        walk_dir(Path::new("."), &mut discovered)?;
    } else {
        for path in paths {
            let metadata = fs::metadata(path)
                .map_err(|_| format!("Error: path not found: {}", path.display()))?;
            if metadata.is_dir() {
                walk_dir(path, &mut discovered)?;
            } else if metadata.is_file() {
                if !is_formattable_file(path) {
                    return Err(format!(
                        "Error: expected a .li or .liui file or directory: {}",
                        path.display()
                    ));
                }
                discovered.push(path.clone());
            } else {
                return Err(format!("Error: unsupported path type: {}", path.display()));
            }
        }
    }

    discovered.sort();
    discovered.dedup();
    Ok(discovered)
}

fn walk_dir(dir: &Path, discovered: &mut Vec<PathBuf>) -> Result<(), String> {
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
                walk_dir(&entry.path(), discovered)?;
            }
        } else if file_type.is_file() && is_formattable_file(&entry.path()) {
            discovered.push(entry.path());
        }
    }

    Ok(())
}

fn format_display_path(path: &Path) -> String {
    let raw = path.to_string_lossy();
    raw.strip_prefix("./").unwrap_or(&raw).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_args_handles_flags_stdin_and_paths() {
        let parsed = parse_args(&[
            "--check".to_string(),
            "examples/hello.li".to_string(),
            "examples/counter.liui".to_string(),
        ])
        .expect("valid args");
        assert!(parsed.check);
        assert!(!parsed.stdout);
        assert!(!parsed.read_stdin);
        assert_eq!(
            parsed.paths,
            vec![
                PathBuf::from("examples/hello.li"),
                PathBuf::from("examples/counter.liui")
            ]
        );

        let stdin_args = parse_args(&["-".to_string(), "--liui".to_string()]).expect("stdin");
        assert!(stdin_args.read_stdin);
        assert!(stdin_args.stdin_is_liui);
        assert!(stdin_args.paths.is_empty());

        let help = parse_args(&["--help".to_string()]).expect("help");
        assert!(help.show_help);
    }

    #[test]
    fn parse_args_rejects_conflicting_and_unknown_flags() {
        let both = parse_args(&["--check".to_string(), "--stdout".to_string()])
            .expect_err("mutually exclusive");
        assert!(
            both.contains("--check") && both.contains("--stdout"),
            "{both}"
        );

        let stdin_and_file = parse_args(&["-".to_string(), "a.li".to_string()])
            .expect_err("stdin + file must error");
        assert!(stdin_and_file.contains("stdin"), "{stdin_and_file}");

        let unknown = parse_args(&["--bogus".to_string()]).expect_err("unknown flag");
        assert!(unknown.contains("--bogus"), "{unknown}");
    }
}

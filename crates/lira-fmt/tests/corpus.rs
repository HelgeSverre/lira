//! Corpus-wide idempotence, parse preservation, comment preservation, and VM
//! execution equivalence tests for `lira-fmt`.

use std::fs;
use std::path::{Path, PathBuf};

use lira_fmt::{format_lira, format_liui};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("resolve repository root")
}

fn collect_files(dir: &Path, ext: &str, out: &mut Vec<PathBuf>) {
    if !dir.exists() {
        return;
    }
    let mut entries: Vec<_> = fs::read_dir(dir)
        .expect("read corpus directory")
        .collect::<Result<_, _>>()
        .expect("read directory entry");
    entries.sort_by_key(|e| e.file_name());

    for entry in entries {
        let path = entry.path();
        if path.is_dir() {
            collect_files(&path, ext, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some(ext) {
            out.push(path);
        }
    }
}

/// Extract every line comment (`//...`) and block comment (`/*...*/`) from
/// `source`, ignoring string/char literals, with trailing whitespace trimmed
/// (and internal line leading whitespace normalized for multi-line block
/// comments so re-indentation is not mistaken for content loss).
fn extract_comments(source: &str, nested_block_comments: bool) -> Vec<String> {
    let bytes = source.as_bytes();
    let mut i = 0;
    let mut comments = Vec::new();

    while i < bytes.len() {
        // Line comment
        if bytes[i..].starts_with(b"//") {
            let start = i;
            while i < bytes.len() && bytes[i] != b'\n' && bytes[i] != b'\r' {
                i += 1;
            }
            comments.push(source[start..i].trim_end_matches([' ', '\t']).to_string());
            continue;
        }
        // Block comment
        if bytes[i..].starts_with(b"/*") {
            let start = i;
            i += 2;
            let mut depth = 1usize;
            while i < bytes.len() && depth > 0 {
                if nested_block_comments && bytes[i..].starts_with(b"/*") {
                    i += 2;
                    depth += 1;
                } else if bytes[i..].starts_with(b"*/") {
                    i += 2;
                    depth -= 1;
                } else {
                    i += 1;
                }
            }
            let normalized: String = source[start..i]
                .split('\n')
                .map(|l| l.trim())
                .collect::<Vec<_>>()
                .join("\n");
            comments.push(normalized);
            continue;
        }
        // Triple-quoted string (.liui)
        if nested_block_comments && bytes[i..].starts_with(b"\"\"\"") {
            i += 3;
            while i < bytes.len() {
                if bytes[i..].starts_with(b"\"\"\"") {
                    i += 3;
                    break;
                }
                if bytes[i] == b'\\' {
                    i += 2;
                } else {
                    i += 1;
                }
            }
            continue;
        }
        // Double-quoted string (respecting `${...}` template interpolation with nested quotes)
        if bytes[i] == b'"' {
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' {
                    i += 2;
                } else if bytes[i] == b'"' {
                    i += 1;
                    break;
                } else if bytes[i..].starts_with(b"${") {
                    i += 2;
                    let mut depth = 1usize;
                    while i < bytes.len() && depth > 0 {
                        if bytes[i] == b'"' {
                            i += 1;
                            while i < bytes.len() {
                                if bytes[i] == b'\\' {
                                    i += 2;
                                } else if bytes[i] == b'"' {
                                    i += 1;
                                    break;
                                } else {
                                    i += 1;
                                }
                            }
                        } else if bytes[i] == b'{' {
                            depth += 1;
                            i += 1;
                        } else if bytes[i] == b'}' {
                            depth -= 1;
                            i += 1;
                        } else {
                            i += 1;
                        }
                    }
                } else {
                    i += 1;
                }
            }
            continue;
        }
        // Char literal
        if bytes[i] == b'\'' {
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' {
                    i += 2;
                } else if bytes[i] == b'\'' {
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
            continue;
        }

        i += 1;
    }

    comments
}

fn assert_clean_whitespace(path: &Path, formatted: &str) {
    if formatted.is_empty() {
        return;
    }
    assert!(
        formatted.ends_with('\n') && !formatted.ends_with("\n\n"),
        "{}: formatted output must end with a single newline",
        path.display()
    );
    assert!(
        !formatted.contains('\r'),
        "{}: formatted output must not contain CR",
        path.display()
    );
    for (idx, line) in formatted.lines().enumerate() {
        assert!(
            !line.ends_with(' ') && !line.ends_with('\t'),
            "{}:{}: trailing whitespace found: {line:?}",
            path.display(),
            idx + 1
        );
    }
    assert!(
        !formatted.contains("\n\n\n"),
        "{}: consecutive blank lines were not collapsed",
        path.display()
    );
}

#[test]
fn formats_every_valid_lira_corpus_file_idempotently_and_preserves_parse_and_comments() {
    let root = repo_root();
    let mut files = Vec::new();
    collect_files(&root.join("examples"), "li", &mut files);
    collect_files(&root.join("stdlib"), "li", &mut files);
    collect_files(
        &root.join("lira-playground/frontend/samples"),
        "li",
        &mut files,
    );

    assert!(
        files.len() >= 150,
        "expected a substantial .li corpus, found {}",
        files.len()
    );

    let mut formatted_count = 0usize;
    let mut invalid_originals = 0usize;

    for path in &files {
        let src = fs::read_to_string(path).expect("read .li corpus file");
        if lirac::parse_source(&src).is_err() {
            // Confirm formatter rejects unparseable files cleanly instead of mangling them.
            assert!(
                format_lira(&src).is_err(),
                "{}: unparseable file must return Err",
                path.display()
            );
            invalid_originals += 1;
            continue;
        }

        let formatted = format_lira(&src)
            .unwrap_or_else(|e| panic!("{}: first format failed: {e}", path.display()));
        assert_clean_whitespace(path, &formatted);

        // 1. Parse preservation
        lirac::parse_source(&formatted).unwrap_or_else(|e| {
            panic!(
                "{}: formatted output failed to parse: {e}\n--- formatted ---\n{formatted}",
                path.display()
            )
        });

        // 2. Idempotence
        let second = format_lira(&formatted)
            .unwrap_or_else(|e| panic!("{}: second format failed: {e}", path.display()));
        assert_eq!(
            second,
            formatted,
            "{}: formatting is not idempotent!",
            path.display()
        );

        // 3. Comment preservation (zero comments dropped or mangled)
        let orig_comments = extract_comments(&src, false);
        let fmt_comments = extract_comments(&formatted, false);
        assert_eq!(
            orig_comments,
            fmt_comments,
            "{}: comments changed during formatting",
            path.display()
        );

        formatted_count += 1;
    }

    assert!(
        formatted_count >= 150,
        "expected >= 150 valid .li corpus files formatted, got {formatted_count} (invalid: {invalid_originals})"
    );
}

#[test]
fn formats_every_liui_corpus_file_idempotently_and_preserves_parse_and_comments() {
    let root = repo_root();
    let mut files = Vec::new();
    collect_files(&root.join("examples"), "liui", &mut files);
    collect_files(
        &root.join("lira-playground/frontend/samples"),
        "liui",
        &mut files,
    );

    assert!(
        files.len() >= 3,
        "expected at least 3 .liui corpus files, found {}",
        files.len()
    );

    for path in &files {
        let src = fs::read_to_string(path).expect("read .liui corpus file");
        lira_ui::parse(&src)
            .unwrap_or_else(|e| panic!("{}: original .liui failed to parse: {e}", path.display()));

        let formatted = format_liui(&src)
            .unwrap_or_else(|e| panic!("{}: first format failed: {e}", path.display()));
        assert_clean_whitespace(path, &formatted);

        // 1. Parse preservation
        lira_ui::parse(&formatted).unwrap_or_else(|e| {
            panic!(
                "{}: formatted .liui failed to parse: {e}\n--- formatted ---\n{formatted}",
                path.display()
            )
        });

        // 2. Lowering preservation
        lira_ui::compile_to_lira(&formatted).unwrap_or_else(|e| {
            panic!(
                "{}: formatted .liui failed to lower to Lira: {e}",
                path.display()
            )
        });

        // 3. Idempotence
        let second = format_liui(&formatted)
            .unwrap_or_else(|e| panic!("{}: second format failed: {e}", path.display()));
        assert_eq!(
            second,
            formatted,
            "{}: .liui formatting is not idempotent!",
            path.display()
        );

        // 4. Comment preservation
        let orig_comments = extract_comments(&src, true);
        let fmt_comments = extract_comments(&formatted, true);
        assert_eq!(
            orig_comments,
            fmt_comments,
            "{}: .liui comments changed during formatting",
            path.display()
        );
    }
}

#[test]
fn formatted_examples_execute_with_identical_stdout_on_liravm() {
    let root = repo_root();
    let examples = [
        "examples/hello.li",
        "examples/lambda.li",
        "examples/string_interpolation.li",
        "examples/turbofish.li",
        "examples/match_binding.li",
        "examples/match_or.li",
        "examples/match_range.li",
        "examples/match_struct.li",
        "examples/unary_operators.li",
        "examples/optional_chaining.li",
        "examples/try_operator.li",
        "examples/operator_comprehensive.li",
        "examples/reactive_state.li",
        "examples/method_chaining.li",
        "examples/map_literals.li",
        "examples/select_basic.li",
        "examples/generic_methods.li",
        "examples/import_selective.li",
        "examples/control_flow.li",
    ];

    for rel in examples {
        let path = root.join(rel);
        let path_str = path.to_str().expect("utf8 path");
        let orig = fs::read_to_string(&path).expect("read example");

        let orig_bc = lirac::compile_with_imports(path_str, &orig)
            .unwrap_or_else(|e| panic!("{rel}: original compile failed: {e}"));
        let (orig_exit, orig_out) = liravm::run_with_capture(&orig_bc)
            .unwrap_or_else(|e| panic!("{rel}: original VM run failed: {e}"));

        let formatted = format_lira(&orig).unwrap_or_else(|e| panic!("{rel}: format failed: {e}"));
        let fmt_bc = lirac::compile_with_imports(path_str, &formatted)
            .unwrap_or_else(|e| panic!("{rel}: formatted compile failed: {e}\n{formatted}"));
        let (fmt_exit, fmt_out) = liravm::run_with_capture(&fmt_bc)
            .unwrap_or_else(|e| panic!("{rel}: formatted VM run failed: {e}"));

        assert_eq!(fmt_exit, orig_exit, "{rel}: exit code mismatch");
        assert_eq!(fmt_out, orig_out, "{rel}: stdout mismatch after formatting");
        assert!(
            !fmt_out.is_empty(),
            "{rel}: expected observable stdout from example"
        );
    }
}

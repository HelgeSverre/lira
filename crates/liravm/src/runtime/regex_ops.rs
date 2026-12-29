//! Bounded regular-expression operations (requires `feature = "std"`).

use regex::{Captures, Regex, RegexBuilder};

// Keep regex work bounded in both the VM and native runtimes. These limits
// prevent one call from consuming unaccounted compilation, iteration, or
// output memory; the native runtime mirrors these exact values.
const MAX_REGEX_PATTERN_BYTES: usize = 64 * 1024;
const MAX_REGEX_INPUT_BYTES: usize = 16 * 1024 * 1024;
const MAX_REGEX_RESULT_COUNT: usize = 100_000;
const MAX_REGEX_OUTPUT_BYTES: usize = 32 * 1024 * 1024;
const MAX_REGEX_COMPILED_BYTES: usize = 8 * 1024 * 1024;

fn build_regex(pattern: &str) -> Option<Regex> {
    if pattern.len() > MAX_REGEX_PATTERN_BYTES {
        return None;
    }
    RegexBuilder::new(pattern)
        .size_limit(MAX_REGEX_COMPILED_BYTES)
        .dfa_size_limit(MAX_REGEX_COMPILED_BYTES)
        .build()
        .ok()
}

fn valid_regex_input(pattern: &str, text: &str) -> bool {
    pattern.len() <= MAX_REGEX_PATTERN_BYTES && text.len() <= MAX_REGEX_INPUT_BYTES
}

fn push_regex_bounded(output: &mut String, value: &str) -> bool {
    let Some(next_len) = output.len().checked_add(value.len()) else {
        return false;
    };
    if next_len > MAX_REGEX_OUTPUT_BYTES {
        return false;
    }
    output.push_str(value);
    true
}

fn regex_capture_reference<'a>(captures: &'a Captures<'_>, reference: &str) -> Option<&'a str> {
    if let Ok(index) = reference.parse::<usize>() {
        return captures.get(index).map(|capture| capture.as_str());
    }
    captures.name(reference).map(|capture| capture.as_str())
}

/// Append a replacement with regex's `$name`, `${name}`, `$0`, and `$$`
/// interpolation semantics without giving the interpolator an unbounded
/// destination string.
fn push_regex_replacement(captures: &Captures<'_>, replacement: &str, output: &mut String) -> bool {
    let mut remaining = replacement;
    while !remaining.is_empty() {
        let Some(dollar) = remaining.find('$') else {
            return push_regex_bounded(output, remaining);
        };
        if !push_regex_bounded(output, &remaining[..dollar]) {
            return false;
        }
        remaining = &remaining[dollar..];
        if remaining.as_bytes().get(1) == Some(&b'$') {
            if !push_regex_bounded(output, "$") {
                return false;
            }
            remaining = &remaining[2..];
            continue;
        }

        let bytes = remaining.as_bytes();
        let (reference, end) = if bytes.get(1) == Some(&b'{') {
            let Some(close) = remaining[2..].find('}') else {
                if !push_regex_bounded(output, "$") {
                    return false;
                }
                remaining = &remaining[1..];
                continue;
            };
            let end = close + 3;
            (&remaining[2..end - 1], end)
        } else {
            let mut end = 1;
            while bytes
                .get(end)
                .is_some_and(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
            {
                end += 1;
            }
            if end == 1 {
                if !push_regex_bounded(output, "$") {
                    return false;
                }
                remaining = &remaining[1..];
                continue;
            }
            (&remaining[1..end], end)
        };
        if let Some(value) = regex_capture_reference(captures, reference) {
            if !push_regex_bounded(output, value) {
                return false;
            }
        }
        remaining = &remaining[end..];
    }
    true
}

fn bounded_regex_replace(
    regex: &Regex,
    text: &str,
    replacement: &str,
    all: bool,
) -> Option<String> {
    let mut output = String::new();
    let mut last_match = 0;
    for (match_count, captures) in regex.captures_iter(text).enumerate() {
        if match_count >= MAX_REGEX_RESULT_COUNT {
            return None;
        }
        let full_match = captures.get(0)?;
        if !push_regex_bounded(&mut output, &text[last_match..full_match.start()])
            || !push_regex_replacement(&captures, replacement, &mut output)
        {
            return None;
        }
        last_match = full_match.end();
        if !all {
            break;
        }
    }
    if !push_regex_bounded(&mut output, &text[last_match..]) {
        return None;
    }
    Some(output)
}

pub(crate) fn is_match(pattern: &str, text: &str) -> bool {
    valid_regex_input(pattern, text) && build_regex(pattern).is_some_and(|r| r.is_match(text))
}

pub(crate) fn find(pattern: &str, text: &str) -> String {
    if !valid_regex_input(pattern, text) {
        return String::new();
    }
    build_regex(pattern)
        .and_then(|regex| regex.find(text).map(|m| m.as_str().to_owned()))
        .unwrap_or_default()
}

pub(crate) fn find_all(pattern: &str, text: &str) -> Vec<String> {
    if !valid_regex_input(pattern, text) {
        return Vec::new();
    }
    let Some(regex) = build_regex(pattern) else {
        return Vec::new();
    };
    let count = regex
        .find_iter(text)
        .take(MAX_REGEX_RESULT_COUNT + 1)
        .count();
    if count > MAX_REGEX_RESULT_COUNT {
        return Vec::new();
    }
    regex
        .find_iter(text)
        .map(|m| m.as_str().to_owned())
        .collect()
}

pub(crate) fn replace(pattern: &str, text: &str, replacement: &str) -> String {
    if !valid_regex_input(pattern, text) || replacement.len() > MAX_REGEX_INPUT_BYTES {
        return text.to_owned();
    }
    build_regex(pattern)
        .and_then(|regex| bounded_regex_replace(&regex, text, replacement, false))
        .unwrap_or_else(|| text.to_owned())
}

pub(crate) fn replace_all(pattern: &str, text: &str, replacement: &str) -> String {
    if !valid_regex_input(pattern, text) || replacement.len() > MAX_REGEX_INPUT_BYTES {
        return text.to_owned();
    }
    build_regex(pattern)
        .and_then(|regex| bounded_regex_replace(&regex, text, replacement, true))
        .unwrap_or_else(|| text.to_owned())
}

pub(crate) fn split(pattern: &str, text: &str) -> Vec<String> {
    if !valid_regex_input(pattern, text) {
        return vec![text.to_owned()];
    }
    let Some(regex) = build_regex(pattern) else {
        return vec![text.to_owned()];
    };
    let count = regex.split(text).take(MAX_REGEX_RESULT_COUNT + 1).count();
    if count > MAX_REGEX_RESULT_COUNT {
        return vec![text.to_owned()];
    }
    regex.split(text).map(str::to_owned).collect()
}

pub(crate) fn captures(pattern: &str, text: &str) -> Vec<String> {
    if !valid_regex_input(pattern, text) {
        return Vec::new();
    }
    build_regex(pattern)
        .and_then(|regex| regex.captures(text))
        .map(|caps| {
            let mut total_bytes = 0usize;
            let mut values = Vec::new();
            for capture in caps.iter().flatten() {
                let Some(next_bytes) = total_bytes.checked_add(capture.as_str().len()) else {
                    return Vec::new();
                };
                if next_bytes > MAX_REGEX_OUTPUT_BYTES || values.len() == MAX_REGEX_RESULT_COUNT {
                    return Vec::new();
                }
                total_bytes = next_bytes;
                values.push(capture.as_str().to_owned());
            }
            values
        })
        .unwrap_or_default()
}

pub(crate) fn is_valid(pattern: &str) -> bool {
    build_regex(pattern).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::Runtime;

    #[test]
    fn ordinary_unicode_and_invalid_patterns_keep_existing_behavior() {
        let runtime = Runtime::new();
        assert!(runtime.regex_match(r"\p{Greek}+", "γειά"));
        assert_eq!(runtime.regex_find_all(r"[,;]", "a,b;c"), [",", ";"]);
        assert_eq!(runtime.regex_split(r"[,;]", "a,b;c"), ["a", "b", "c"]);
        assert_eq!(runtime.regex_captures(r"(a)(b)?", "a"), ["a", "a"]);
        assert_eq!(
            runtime.regex_replace_all(r"(?P<word>[a-z]+)-([0-9]+)", "abc-42", "${word}:$2"),
            "abc:42"
        );
        assert_eq!(
            runtime.regex_replace_all(r"[0-9]+", "a1b22", "[$0]/$$"),
            "a[1]/$b[22]/$"
        );
        assert!(!runtime.regex_is_valid("["));
        assert_eq!(runtime.regex_replace_all("[", "abc", "x"), "abc");
        assert_eq!(runtime.regex_split("[", "abc"), ["abc"]);
    }

    #[test]
    fn oversized_pattern_and_input_use_deterministic_fallbacks() {
        let runtime = Runtime::new();
        let pattern = "a".repeat(MAX_REGEX_PATTERN_BYTES + 1);
        let input = "a".repeat(MAX_REGEX_INPUT_BYTES + 1);
        assert!(!runtime.regex_is_valid(&pattern));
        assert!(!runtime.regex_match("a", &input));
        assert_eq!(runtime.regex_find("a", &input), "");
        assert!(runtime.regex_find_all("a", &input).is_empty());
        assert_eq!(runtime.regex_replace("a", &input, "x"), input);
        assert_eq!(runtime.regex_replace_all("a", &input, "x"), input);
        assert_eq!(runtime.regex_split("a", &input), [input.as_str()]);
        assert!(runtime.regex_captures("a", &input).is_empty());
    }

    #[test]
    fn result_count_and_output_limits_do_not_truncate() {
        let runtime = Runtime::new();
        let many = "a".repeat(MAX_REGEX_RESULT_COUNT + 1);
        assert!(runtime.regex_find_all("a", &many).is_empty());
        assert_eq!(runtime.regex_split("a", &many), [many.as_str()]);

        let input = "a".repeat(4 * 1024 * 1024);
        let replacement = "x".repeat(9);
        assert_eq!(runtime.regex_replace_all("a", &input, &replacement), input);
    }

    #[test]
    fn zero_width_matches_remain_bounded_and_preserve_unicode() {
        let runtime = Runtime::new();
        assert_eq!(runtime.regex_find_all("^|$", "é"), ["", ""]);
        assert_eq!(runtime.regex_split("^|$", "é"), ["", "é", ""]);
    }
}

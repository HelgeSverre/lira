//! Shared utilities for the Lira Language Server
//!
//! This module provides common functionality used across multiple LSP features:
//! - Word/identifier extraction at cursor positions
//! - String and comment detection
//! - Safe regex compilation with caching
//! - UTF-8 aware position handling

use once_cell::sync::Lazy;
use regex::Regex;
use std::collections::HashMap;
use std::sync::RwLock;

/// Cache for compiled regexes to avoid recompilation
static REGEX_CACHE: Lazy<RwLock<HashMap<String, Regex>>> =
    Lazy::new(|| RwLock::new(HashMap::new()));

/// Get or compile a regex pattern, with caching
pub fn get_regex(pattern: &str) -> Option<Regex> {
    // Try read lock first
    {
        let cache = REGEX_CACHE.read().ok()?;
        if let Some(re) = cache.get(pattern) {
            return Some(re.clone());
        }
    }

    // Compile and cache
    let re = Regex::new(pattern).ok()?;
    {
        if let Ok(mut cache) = REGEX_CACHE.write() {
            cache.insert(pattern.to_string(), re.clone());
        }
    }
    Some(re)
}

/// Information about a word at a position
#[derive(Debug, Clone, PartialEq)]
pub struct WordInfo {
    /// The word text
    pub text: String,
    /// Start column (0-indexed, in characters not bytes)
    pub start_col: usize,
    /// End column (0-indexed, in characters not bytes)
    pub end_col: usize,
}

/// Get the word (identifier) at the given column position in a line.
/// Handles UTF-8 correctly by working with character indices.
///
/// # Arguments
/// * `line` - The line of text
/// * `col` - The column position (0-indexed, in characters)
///
/// # Returns
/// `Some(WordInfo)` if an identifier is found at the position, `None` otherwise
pub fn get_word_at_position(line: &str, col: usize) -> Option<WordInfo> {
    let chars: Vec<char> = line.chars().collect();

    // Bounds check
    if col >= chars.len() {
        return None;
    }

    // Check if we're on an identifier character
    let ch = chars[col];
    if !is_identifier_char(ch) {
        return None;
    }

    // Find start of word (scan backwards)
    let mut start = col;
    while start > 0 && is_identifier_char(chars[start - 1]) {
        start -= 1;
    }

    // Find end of word (scan forwards)
    let mut end = col;
    while end < chars.len() && is_identifier_char(chars[end]) {
        end += 1;
    }

    // Empty word check
    if start == end {
        return None;
    }

    let text: String = chars[start..end].iter().collect();
    Some(WordInfo {
        text,
        start_col: start,
        end_col: end,
    })
}

/// Check if a character can be part of an identifier
#[inline]
pub fn is_identifier_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Context information for string/comment detection
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TextContext {
    /// Normal code
    Code,
    /// Inside a line comment (// ...)
    LineComment,
    /// Inside a block comment (/* ... */)
    BlockComment,
    /// Inside a double-quoted string ("...")
    String,
    /// Inside a character literal ('.')
    Char,
}

/// Return the largest valid UTF-8 char boundary in `s` that is `<= byte_offset`.
#[inline]
pub fn floor_char_boundary(s: &str, byte_offset: usize) -> usize {
    let mut idx = byte_offset.min(s.len());
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

/// Length of `line` in UTF-16 code units (LSP column units).
#[inline]
pub fn utf16_len(line: &str) -> usize {
    line.encode_utf16().count()
}

/// Convert an LSP UTF-16 column offset to a valid UTF-8 byte offset in `line`.
///
/// If `utf16_col` lands in the middle of a surrogate pair (e.g. inside an emoji),
/// this returns the start byte offset of that character so the returned index is
/// always a valid UTF-8 char boundary. If `utf16_col` is past the end of `line`,
/// returns `line.len()`.
pub fn utf16_col_to_byte_offset(line: &str, utf16_col: usize) -> usize {
    let mut utf16_acc = 0;
    for (byte_idx, ch) in line.char_indices() {
        let ch_utf16 = ch.len_utf16();
        if utf16_acc >= utf16_col || utf16_acc + ch_utf16 > utf16_col {
            return byte_idx;
        }
        utf16_acc += ch_utf16;
    }
    line.len()
}

/// Convert an LSP UTF-16 column offset to a Unicode scalar (`char`) index in `line`.
pub fn utf16_col_to_char_col(line: &str, utf16_col: usize) -> usize {
    let byte_offset = utf16_col_to_byte_offset(line, utf16_col);
    line[..byte_offset].chars().count()
}

/// Convert a UTF-8 byte offset in `line` to an LSP UTF-16 column offset.
#[allow(dead_code)]
pub fn byte_offset_to_utf16_col(line: &str, byte_offset: usize) -> usize {
    let safe = floor_char_boundary(line, byte_offset);
    line[..safe].encode_utf16().count()
}

/// Determine the text context at a specific position in a line.
/// This properly handles escape sequences and nested structures.
///
/// # Arguments
/// * `line` - The line of text
/// * `pos` - The byte position to check
///
/// # Returns
/// The `TextContext` at the given position
pub fn get_context_at_position(line: &str, pos: usize) -> TextContext {
    let safe_pos = floor_char_boundary(line, pos);
    let before = &line[..safe_pos];

    let mut context = TextContext::Code;
    let mut chars = before.chars().peekable();
    let mut escaped = false;
    let mut prev_was_star = false;

    while let Some(ch) = chars.next() {
        match context {
            TextContext::Code => {
                if ch == '/' {
                    if chars.peek() == Some(&'/') {
                        return TextContext::LineComment;
                    } else if chars.peek() == Some(&'*') {
                        chars.next();
                        context = TextContext::BlockComment;
                        prev_was_star = false;
                        continue;
                    }
                } else if ch == '"' {
                    context = TextContext::String;
                    escaped = false;
                } else if ch == '\'' {
                    context = TextContext::Char;
                    escaped = false;
                }
            }
            TextContext::String => {
                if escaped {
                    escaped = false;
                } else if ch == '\\' {
                    escaped = true;
                } else if ch == '"' {
                    context = TextContext::Code;
                }
            }
            TextContext::Char => {
                if escaped {
                    escaped = false;
                } else if ch == '\\' {
                    escaped = true;
                } else if ch == '\'' {
                    context = TextContext::Code;
                }
            }
            TextContext::BlockComment => {
                if prev_was_star && ch == '/' {
                    context = TextContext::Code;
                    prev_was_star = false;
                } else {
                    prev_was_star = ch == '*';
                }
            }
            TextContext::LineComment => {
                // Line comments extend to end of line
                return TextContext::LineComment;
            }
        }
    }

    context
}

/// Check if a position is inside a string or comment
pub fn is_in_string_or_comment(line: &str, pos: usize) -> bool {
    matches!(
        get_context_at_position(line, pos),
        TextContext::String
            | TextContext::Char
            | TextContext::LineComment
            | TextContext::BlockComment
    )
}

/// Convert a byte offset to a character column.
/// Handles UTF-8 correctly without panicking on mid-character offsets.
pub fn byte_offset_to_char_col(line: &str, byte_offset: usize) -> usize {
    let safe = floor_char_boundary(line, byte_offset);
    line[..safe].chars().count()
}

/// Lira keywords that cannot be used as identifiers
pub const KEYWORDS: &[&str] = &[
    "fn", "let", "var", "const", "if", "else", "while", "for", "loop", "match", "return", "break",
    "continue", "struct", "enum", "trait", "impl", "class", "type", "import", "use", "pub", "priv",
    "mut", "ref", "self", "Self", "true", "false", "null", "spawn", "select", "chan", "send",
    "recv", "try", "catch", "throw", "async", "await", "yield", "in", "as", "is",
];

/// Check if a string is a Lira keyword
pub fn is_keyword(s: &str) -> bool {
    KEYWORDS.contains(&s)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Word extraction tests
    #[test]
    fn test_get_word_at_position_simple() {
        let word = get_word_at_position("let foo = 5", 4).unwrap();
        assert_eq!(word.text, "foo");
        assert_eq!(word.start_col, 4);
        assert_eq!(word.end_col, 7);
    }

    #[test]
    fn test_get_word_at_position_start() {
        let word = get_word_at_position("hello world", 0).unwrap();
        assert_eq!(word.text, "hello");
    }

    #[test]
    fn test_get_word_at_position_end() {
        let word = get_word_at_position("hello world", 10).unwrap();
        assert_eq!(word.text, "world");
    }

    #[test]
    fn test_get_word_at_position_unicode() {
        // Test with unicode characters
        let word = get_word_at_position("let 变量 = 5", 4).unwrap();
        assert_eq!(word.text, "变量");
    }

    #[test]
    fn test_get_word_at_position_emoji_before() {
        // Emoji followed by identifier
        let word = get_word_at_position("let 🎉 foo = 5", 6).unwrap();
        assert_eq!(word.text, "foo");
    }

    #[test]
    fn test_get_word_at_position_on_space() {
        assert!(get_word_at_position("let foo = 5", 3).is_none());
    }

    #[test]
    fn test_get_word_at_position_on_operator() {
        assert!(get_word_at_position("a + b", 2).is_none());
    }

    #[test]
    fn test_get_word_at_position_empty() {
        assert!(get_word_at_position("", 0).is_none());
    }

    #[test]
    fn test_get_word_at_position_out_of_bounds() {
        assert!(get_word_at_position("hello", 10).is_none());
    }

    #[test]
    fn test_get_word_underscore() {
        let word = get_word_at_position("let _foo_bar = 5", 5).unwrap();
        assert_eq!(word.text, "_foo_bar");
    }

    // Context detection tests
    #[test]
    fn test_context_code() {
        assert_eq!(get_context_at_position("let x = 5", 4), TextContext::Code);
    }

    #[test]
    fn test_context_line_comment() {
        assert_eq!(
            get_context_at_position("let x = 5 // comment", 15),
            TextContext::LineComment
        );
    }

    #[test]
    fn test_context_string() {
        assert_eq!(
            get_context_at_position("let x = \"hello\"", 10),
            TextContext::String
        );
    }

    #[test]
    fn test_context_string_escaped_quote() {
        // Position inside string with escaped quote
        assert_eq!(
            get_context_at_position(r#"let x = "hello\"world""#, 15),
            TextContext::String
        );
    }

    #[test]
    fn test_context_after_string() {
        assert_eq!(
            get_context_at_position("let x = \"hi\" + y", 14),
            TextContext::Code
        );
    }

    #[test]
    fn test_context_char_literal() {
        assert_eq!(get_context_at_position("let x = 'a'", 9), TextContext::Char);
    }

    #[test]
    fn test_context_block_comment() {
        assert_eq!(
            get_context_at_position("let /* comment */ x", 8),
            TextContext::BlockComment
        );
    }

    #[test]
    fn test_context_after_block_comment() {
        assert_eq!(
            get_context_at_position("let /* comment */ x", 18),
            TextContext::Code
        );
    }

    #[test]
    fn test_is_in_string_or_comment() {
        assert!(!is_in_string_or_comment("let x = 5", 4));
        assert!(is_in_string_or_comment("let x = \"hello\"", 10));
        assert!(is_in_string_or_comment("// comment", 5));
    }

    // UTF-8 conversion tests
    #[test]
    fn test_byte_offset_to_char_col() {
        assert_eq!(byte_offset_to_char_col("日本語", 3), 1);
        assert_eq!(byte_offset_to_char_col("日本語", 6), 2);
        // Mid-character byte offsets must not panic
        assert_eq!(byte_offset_to_char_col("日本語", 1), 0);
        assert_eq!(byte_offset_to_char_col("日本語", 4), 1);
        assert_eq!(byte_offset_to_char_col("🎉a", 2), 0);
    }

    #[test]
    fn test_utf16_position_helpers_with_emoji_and_cjk() {
        let line = "let 🎉 = \"日本語\"";
        // "let " = 4 bytes, 4 UTF-16 units
        assert_eq!(utf16_col_to_byte_offset(line, 4), 4);
        // '🎉' = 4 UTF-8 bytes, 2 UTF-16 units (surrogate pair)
        // Mid-surrogate (col 5) safely floors to start of emoji (byte 4)
        assert_eq!(utf16_col_to_byte_offset(line, 5), 4);
        // After emoji (col 6) -> byte 8
        assert_eq!(utf16_col_to_byte_offset(line, 6), 8);
        assert_eq!(utf16_col_to_char_col(line, 6), 5);
        assert_eq!(byte_offset_to_utf16_col(line, 8), 6);
        // Past end clamps cleanly
        assert_eq!(utf16_col_to_byte_offset(line, 100), line.len());
    }

    #[test]
    fn test_context_string_escaped_backslash_before_closing_quote() {
        // `"path\\"` ends with an escaped backslash, so the closing quote DOES close the string.
        let line = r#"let p = "path\\" + x"#;
        let x_pos = line.find('x').unwrap();
        assert_eq!(get_context_at_position(line, x_pos), TextContext::Code);
    }

    #[test]
    fn test_context_mid_utf8_byte_offset_does_not_panic() {
        let line = "let s = \"🎉\" + x";
        // Byte 10 is inside the 4-byte emoji
        assert_eq!(get_context_at_position(line, 10), TextContext::String);
    }

    #[test]
    fn test_is_keyword() {
        assert!(is_keyword("fn"));
        assert!(is_keyword("let"));
        assert!(is_keyword("struct"));
        assert!(!is_keyword("foo"));
        assert!(!is_keyword("Function"));
    }

    // Regex cache tests
    #[test]
    fn test_get_regex_valid() {
        let re = get_regex(r"\w+").unwrap();
        assert!(re.is_match("hello"));
    }

    #[test]
    fn test_get_regex_invalid() {
        assert!(get_regex(r"[invalid").is_none());
    }

    #[test]
    fn test_get_regex_cached() {
        let re1 = get_regex(r"\d+").unwrap();
        let re2 = get_regex(r"\d+").unwrap();
        // Both should work (cached)
        assert!(re1.is_match("123"));
        assert!(re2.is_match("456"));
    }
}

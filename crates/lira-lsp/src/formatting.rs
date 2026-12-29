//! Document formatting support for `lira-lsp`.
//!
//! Formats both `.li` and `.liui` documents via `lira-fmt` and converts the
//! result into LSP full-document [`TextEdit`]s with UTF-16 accurate end
//! positions. Returns `None` when the buffer contains syntax errors (e.g.
//! mid-edit) so invalid code is never clobbered.

use lira_fmt::{format_lira_with_config, format_liui_with_config, FormatConfig};
use tower_lsp::lsp_types::{FormattingOptions, Position, Range, TextEdit, Url};

/// Format an entire document using the default [`FormatConfig`].
///
/// Dispatches to `lira_fmt::format_liui_with_config` for `.liui` URIs and
/// `lira_fmt::format_lira_with_config` for `.li` (and untitled) URIs.
///
/// Returns:
/// - `None` if the document has a syntax/parse error (no edits applied).
/// - `Some(vec![])` if the document is already canonically formatted.
/// - `Some(vec![edit])` with a single full-document replacement edit otherwise.
#[allow(dead_code)]
pub fn format_document(uri: &Url, content: &str) -> Option<Vec<TextEdit>> {
    format_document_with_config(uri, content, &FormatConfig::default())
}

/// Format an entire document honoring LSP [`FormattingOptions`] (`tab_size`).
pub fn format_document_with_options(
    uri: &Url,
    content: &str,
    options: &FormattingOptions,
) -> Option<Vec<TextEdit>> {
    let default = FormatConfig::default();
    let indent_width = if options.tab_size == 0 {
        default.indent_width
    } else {
        (options.tab_size as usize).clamp(1, 16)
    };
    let config = FormatConfig {
        indent_width,
        ..default
    };
    format_document_with_config(uri, content, &config)
}

fn format_document_with_config(
    uri: &Url,
    content: &str,
    config: &FormatConfig,
) -> Option<Vec<TextEdit>> {
    let formatted = if is_liui_uri(uri) {
        format_liui_with_config(content, config).ok()?
    } else {
        format_lira_with_config(content, config).ok()?
    };

    if formatted == content {
        return Some(Vec::new());
    }

    Some(vec![TextEdit {
        range: full_document_range(content),
        new_text: formatted,
    }])
}

fn is_liui_uri(uri: &Url) -> bool {
    uri.path().ends_with(".liui")
}

/// Compute the exact LSP UTF-16 [`Range`] covering the entirety of `content`,
/// properly accounting for trailing newlines, CRLF line endings, and non-BMP
/// Unicode scalar values (UTF-16 surrogate pairs).
fn full_document_range(content: &str) -> Range {
    let mut line: u32 = 0;
    let mut last_line_start: usize = 0;

    for (idx, ch) in content.char_indices() {
        if ch == '\n' {
            line += 1;
            last_line_start = idx + 1;
        }
    }

    let tail = content[last_line_start..]
        .strip_suffix('\r')
        .unwrap_or(&content[last_line_start..]);
    let character = tail.encode_utf16().count() as u32;

    Range {
        start: Position::new(0, 0),
        end: Position::new(line, character),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn formats_lira_document_into_full_range_text_edit() {
        let uri = Url::parse("file:///workspace/main.li").unwrap();
        let src = "fn main(){\nlet x=1+2\n}\n";
        let edits = format_document(&uri, src).expect("valid lira formats");
        assert_eq!(edits.len(), 1);
        assert_eq!(
            edits[0].range,
            Range::new(Position::new(0, 0), Position::new(3, 0))
        );
        assert_eq!(edits[0].new_text, "fn main() {\n    let x = 1 + 2\n}\n");
    }

    #[test]
    fn formats_liui_document_when_uri_ends_with_liui() {
        let uri = Url::parse("file:///workspace/counter.liui").unwrap();
        let src = "Window {\ntitle:\"Counter\"\n}";
        let edits = format_document(&uri, src).expect("valid liui formats");
        assert_eq!(edits.len(), 1);
        assert_eq!(
            edits[0].range,
            Range::new(Position::new(0, 0), Position::new(2, 1))
        );
        assert_eq!(edits[0].new_text, "Window {\n    title: \"Counter\"\n}\n");
    }

    #[test]
    fn already_formatted_document_returns_empty_edit_list() {
        let uri = Url::parse("file:///workspace/clean.li").unwrap();
        let src = "let x = 1 + 2\n";
        let edits = format_document(&uri, src).expect("valid lira");
        assert!(edits.is_empty());
    }

    #[test]
    fn invalid_syntax_returns_none() {
        let li_uri = Url::parse("file:///workspace/broken.li").unwrap();
        assert!(format_document(&li_uri, "fn broken( {").is_none());

        let liui_uri = Url::parse("file:///workspace/broken.liui").unwrap();
        assert!(format_document(&liui_uri, "Window { title: }").is_none());
    }

    #[test]
    fn full_document_range_handles_utf16_surrogates_and_crlf() {
        // Emoji 🎉 takes 2 UTF-16 code units.
        let src = "let s = \"🎉\"";
        assert_eq!(
            full_document_range(src),
            Range::new(Position::new(0, 0), Position::new(0, 12))
        );

        let crlf = "let a = 1\r\nlet b = 2\r\n";
        assert_eq!(
            full_document_range(crlf),
            Range::new(Position::new(0, 0), Position::new(2, 0))
        );
    }

    #[test]
    fn format_document_with_options_respects_tab_size() {
        let uri = Url::parse("file:///workspace/opts.li").unwrap();
        let options = FormattingOptions {
            tab_size: 2,
            insert_spaces: true,
            properties: HashMap::new(),
            trim_trailing_whitespace: None,
            insert_final_newline: None,
            trim_final_newlines: None,
        };
        let edits =
            format_document_with_options(&uri, "fn f() {\nreturn 1\n}\n", &options).expect("ok");
        assert_eq!(edits.len(), 1);
        assert_eq!(edits[0].new_text, "fn f() {\n  return 1\n}\n");
    }
}

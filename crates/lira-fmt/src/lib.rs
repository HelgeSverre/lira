//! First-class code formatter for Lira (`.li`) and Lira UI (`.liui`) source files.
//!
//! Validates input source with `lirac` (for `.li`) or `lira-ui` (for `.liui`)
//! before formatting so invalid syntax returns [`FormatError::ParseError`]
//! rather than mangling broken code. All comments (`//`, `///`, trailing inline
//! comments, and `/* ... */` block comments), doc comments, string literals,
//! template interpolations, and intentional blank-line groupings are preserved.
//!
//! Supports `#![no_std]` with `alloc` when compiled with `--no-default-features`.

#![cfg_attr(not(feature = "std"), no_std)]
#![forbid(unsafe_code)]

extern crate alloc;

pub mod format_li;
pub mod format_liui;
mod layout;
mod scanner;

use alloc::string::String;
use core::fmt;

/// Formatting configuration options.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FormatConfig {
    /// Number of spaces per indentation level (default: `4`).
    pub indent_width: usize,
    /// Target maximum line width in characters before wrapping long comma-separated
    /// lists (default: `100`).
    pub max_line_width: usize,
}

impl Default for FormatConfig {
    fn default() -> Self {
        Self {
            indent_width: 4,
            max_line_width: 100,
        }
    }
}

/// Source language handled by `lira-fmt`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Language {
    /// Lira source (`.li`).
    Lira,
    /// Declarative Lira UI source (`.liui`).
    Liui,
}

impl fmt::Display for Language {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Lira => f.write_str("Lira"),
            Self::Liui => f.write_str("Lira UI"),
        }
    }
}

/// Error returned when source cannot be formatted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FormatError {
    /// Source failed to lex or parse, so formatting was refused.
    ParseError {
        language: Language,
        message: String,
        line: Option<usize>,
        column: Option<usize>,
    },
    /// Internal scanner error encountered on source that passed parsing.
    ScanError { language: Language, message: String },
}

impl fmt::Display for FormatError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ParseError {
                language,
                message,
                line: Some(line),
                column: Some(column),
            } => write!(f, "{language} parse error at {line}:{column}: {message}"),
            Self::ParseError {
                language, message, ..
            } => write!(f, "{language} parse error: {message}"),
            Self::ScanError { language, message } => {
                write!(f, "{language} formatter scan error: {message}")
            }
        }
    }
}

impl core::error::Error for FormatError {}

/// Format Lira (`.li`) source code using the default [`FormatConfig`].
pub fn format_lira(source: &str) -> Result<String, FormatError> {
    format_lira_with_config(source, &FormatConfig::default())
}

/// Format Lira (`.li`) source code using a custom [`FormatConfig`].
pub fn format_lira_with_config(source: &str, config: &FormatConfig) -> Result<String, FormatError> {
    format_li::format(source, config)
}

/// Format Lira UI (`.liui`) source code using the default [`FormatConfig`].
pub fn format_liui(source: &str) -> Result<String, FormatError> {
    format_liui_with_config(source, &FormatConfig::default())
}

/// Format Lira UI (`.liui`) source code using a custom [`FormatConfig`].
pub fn format_liui_with_config(source: &str, config: &FormatConfig) -> Result<String, FormatError> {
    format_liui::format(source, config)
}

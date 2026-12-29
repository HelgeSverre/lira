//! Error types for `.liui` lexing and parsing.

use alloc::string::String;
use core::fmt;

use crate::ast::Span;

/// An error produced while lexing or parsing a `.liui` source file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiError {
    /// 1-based line number where the error occurred.
    pub line: usize,
    /// 1-based column number (in Unicode scalar values) where the error occurred.
    pub column: usize,
    /// Human-readable description of the syntax or lexical error.
    pub message: String,
}

impl UiError {
    /// Create a new error at the given source [`Span`].
    pub fn new(span: Span, message: impl Into<String>) -> Self {
        Self {
            line: span.line,
            column: span.column,
            message: message.into(),
        }
    }

    /// Create a new error at explicit 1-based line and column coordinates.
    pub fn at(line: usize, column: usize, message: impl Into<String>) -> Self {
        Self {
            line,
            column,
            message: message.into(),
        }
    }

    /// Return the error's source [`Span`].
    pub const fn span(&self) -> Span {
        Span {
            line: self.line,
            column: self.column,
        }
    }
}

impl fmt::Display for UiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}: {}", self.line, self.column, self.message)
    }
}

impl core::error::Error for UiError {}

/// Convenience result alias for `.liui` operations.
pub type UiResult<T> = Result<T, UiError>;

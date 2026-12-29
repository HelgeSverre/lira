//! Lossless lexical scanner for Lira (`.li`) and Lira UI (`.liui`) formatting.
//!
//! Unlike compiler lexers that discard comments and newlines, this scanner
//! emits every token, line comment, doc comment, block comment, and newline as
//! an [`Item`] referencing the original source slice.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

/// Language mode controlling minor lexical differences between `.li` and `.liui`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ScanMode {
    Lira,
    Liui,
}

/// Kind of lexical item produced by [`scan`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ItemKind {
    // Trivia
    Newline,
    LineComment,
    BlockComment,

    // Literals
    StringLit,
    MultilineStringLit,
    CharLit,
    Number,

    // Words (identifiers, keywords, bool/null literals)
    Ident,

    // Delimiters and punctuation
    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Comma,
    Colon,
    ColonColon,
    Semicolon,
    Dot,
    DotDot,
    DotDotEq,
    DotDotDot,
    At,
    Hash,
    Dollar,
    DollarLBrace,

    // Operators
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    StarStar,
    PlusPlus,
    MinusMinus,

    Eq,
    EqEq,
    Bang,
    BangEq,
    Lt,
    Le,
    Gt,
    Ge,

    Amp,
    AmpAmp,
    Pipe,
    PipePipe,
    Caret,
    Tilde,
    LtLt,
    GtGt,
    GtGtGt,

    PlusEq,
    MinusEq,
    StarEq,
    SlashEq,
    PercentEq,
    AmpEq,
    PipeEq,
    CaretEq,
    LtLtEq,
    GtGtEq,

    Question,
    QuestionDot,
    QuestionQuestion,
    Arrow,
    FatArrow,
    LtMinus,
    TwoWay,
}

impl ItemKind {
    pub(crate) const fn is_trivia(self) -> bool {
        matches!(self, Self::Newline | Self::LineComment | Self::BlockComment)
    }
}

/// A scanned token or trivia piece referencing the original source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Item<'a> {
    pub(crate) kind: ItemKind,
    pub(crate) text: &'a str,
    /// Leading horizontal column (in chars) on the original source line where
    /// this item started, used to preserve relative indentation inside
    /// multi-line block comments and triple-quoted strings.
    pub(crate) original_col: usize,
}

struct Scanner<'a> {
    source: &'a str,
    pos: usize,
    col: usize,
    mode: ScanMode,
}

impl<'a> Scanner<'a> {
    const fn new(source: &'a str, mode: ScanMode) -> Self {
        Self {
            source,
            pos: 0,
            col: 0,
            mode,
        }
    }

    fn remaining(&self) -> &'a str {
        &self.source[self.pos..]
    }

    fn is_eof(&self) -> bool {
        self.pos >= self.source.len()
    }

    fn peek(&self) -> Option<char> {
        self.remaining().chars().next()
    }

    fn peek_second(&self) -> Option<char> {
        let mut chars = self.remaining().chars();
        chars.next()?;
        chars.next()
    }

    fn starts_with(&self, prefix: &str) -> bool {
        self.remaining().starts_with(prefix)
    }

    fn advance(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += ch.len_utf8();
        if ch == '\n' {
            self.col = 0;
        } else if ch != '\r' {
            self.col += 1;
        }
        Some(ch)
    }

    fn advance_bytes(&mut self, n: usize) {
        for _ in 0..n {
            let _ = self.advance();
        }
    }

    fn scan_all(&mut self) -> Result<Vec<Item<'a>>, String> {
        let mut items = Vec::new();

        while !self.is_eof() {
            let Some(ch) = self.peek() else {
                break;
            };

            // Horizontal whitespace
            if ch == ' ' || ch == '\t' {
                self.advance();
                continue;
            }

            // Newlines (normalize \r\n and bare \r to Newline)
            if ch == '\n' {
                let start = self.pos;
                let col = self.col;
                self.advance();
                items.push(Item {
                    kind: ItemKind::Newline,
                    text: &self.source[start..self.pos],
                    original_col: col,
                });
                continue;
            }
            if ch == '\r' {
                let start = self.pos;
                let col = self.col;
                self.advance();
                if self.peek() == Some('\n') {
                    self.advance();
                }
                items.push(Item {
                    kind: ItemKind::Newline,
                    text: &self.source[start..self.pos],
                    original_col: col,
                });
                continue;
            }

            let start = self.pos;
            let start_col = self.col;

            // Comments
            if self.starts_with("//") {
                while let Some(c) = self.peek() {
                    if c == '\n' || c == '\r' {
                        break;
                    }
                    self.advance();
                }
                let text = self.source[start..self.pos].trim_end_matches([' ', '\t']);
                items.push(Item {
                    kind: ItemKind::LineComment,
                    text,
                    original_col: start_col,
                });
                continue;
            }
            if self.starts_with("/*") {
                self.scan_block_comment()?;
                items.push(Item {
                    kind: ItemKind::BlockComment,
                    text: &self.source[start..self.pos],
                    original_col: start_col,
                });
                continue;
            }

            // Strings (triple-quoted multiline strings in .liui, standard/template strings in both)
            if ch == '"' {
                if self.mode == ScanMode::Liui && self.starts_with("\"\"\"") {
                    self.scan_multiline_string()?;
                    items.push(Item {
                        kind: ItemKind::MultilineStringLit,
                        text: &self.source[start..self.pos],
                        original_col: start_col,
                    });
                } else {
                    self.scan_string()?;
                    items.push(Item {
                        kind: ItemKind::StringLit,
                        text: &self.source[start..self.pos],
                        original_col: start_col,
                    });
                }
                continue;
            }

            // Character literal
            if ch == '\'' {
                self.scan_char()?;
                items.push(Item {
                    kind: ItemKind::CharLit,
                    text: &self.source[start..self.pos],
                    original_col: start_col,
                });
                continue;
            }

            // Numbers
            if ch.is_ascii_digit() {
                self.scan_number();
                items.push(Item {
                    kind: ItemKind::Number,
                    text: &self.source[start..self.pos],
                    original_col: start_col,
                });
                continue;
            }

            // Identifiers and keywords
            if ch == '_' || ch.is_alphabetic() {
                self.advance();
                while let Some(c) = self.peek() {
                    if c == '_' || c.is_alphanumeric() {
                        self.advance();
                    } else {
                        break;
                    }
                }
                items.push(Item {
                    kind: ItemKind::Ident,
                    text: &self.source[start..self.pos],
                    original_col: start_col,
                });
                continue;
            }

            // Operators and punctuation (longest match first)
            let kind = self.scan_operator_or_punct()?;
            items.push(Item {
                kind,
                text: &self.source[start..self.pos],
                original_col: start_col,
            });
        }

        Ok(items)
    }

    fn scan_block_comment(&mut self) -> Result<(), String> {
        let nested = self.mode == ScanMode::Liui;
        self.advance_bytes(2); // "/*"
        let mut depth = 1usize;

        while !self.is_eof() {
            if nested && self.starts_with("/*") {
                self.advance_bytes(2);
                depth += 1;
            } else if self.starts_with("*/") {
                self.advance_bytes(2);
                depth -= 1;
                if depth == 0 {
                    return Ok(());
                }
            } else {
                self.advance();
            }
        }

        Err(String::from("Unterminated block comment"))
    }

    fn scan_multiline_string(&mut self) -> Result<(), String> {
        self.advance_bytes(3); // opening """
        while !self.is_eof() {
            if self.starts_with("\"\"\"") {
                self.advance_bytes(3);
                return Ok(());
            }
            if self.peek() == Some('\\') {
                self.advance();
                let _ = self.advance();
            } else {
                self.advance();
            }
        }
        Err(String::from("Unterminated multiline string literal"))
    }

    fn scan_string(&mut self) -> Result<(), String> {
        self.advance(); // opening '"'
        while let Some(ch) = self.peek() {
            match ch {
                '"' => {
                    self.advance();
                    return Ok(());
                }
                '\\' => {
                    self.advance();
                    if self.advance().is_none() {
                        return Err(String::from("Unterminated escape sequence in string"));
                    }
                }
                '$' if self.peek_second() == Some('{') => {
                    // Lira template string interpolation `${...}` with balanced
                    // braces and nested strings.
                    self.advance_bytes(2);
                    self.scan_template_interpolation()?;
                }
                '\n' => return Err(String::from("Unterminated string literal")),
                _ => {
                    self.advance();
                }
            }
        }
        Err(String::from("Unterminated string literal"))
    }

    fn scan_template_interpolation(&mut self) -> Result<(), String> {
        let mut brace_depth = 0usize;
        while let Some(ch) = self.peek() {
            match ch {
                '}' if brace_depth == 0 => {
                    self.advance();
                    return Ok(());
                }
                '{' => {
                    brace_depth += 1;
                    self.advance();
                }
                '}' => {
                    brace_depth -= 1;
                    self.advance();
                }
                '"' => {
                    self.advance();
                    while let Some(c) = self.peek() {
                        self.advance();
                        if c == '\\' {
                            let _ = self.advance();
                        } else if c == '"' {
                            break;
                        }
                    }
                }
                '\'' => {
                    self.scan_char()?;
                }
                '\n' => return Err(String::from("Unterminated string interpolation")),
                _ => {
                    self.advance();
                }
            }
        }
        Err(String::from("Unterminated string interpolation"))
    }

    fn scan_char(&mut self) -> Result<(), String> {
        self.advance(); // opening '\''
        match self.peek() {
            Some('\\') => {
                self.advance();
                if self.advance().is_none() {
                    return Err(String::from("Unterminated character escape"));
                }
                // Handle `\u{...}` if present in .liui expressions
                if self.peek() == Some('{') {
                    while let Some(c) = self.peek() {
                        self.advance();
                        if c == '}' {
                            break;
                        }
                    }
                }
            }
            Some(_) => {
                self.advance();
            }
            None => return Err(String::from("Unterminated character literal")),
        }
        if self.peek() == Some('\'') {
            self.advance();
            Ok(())
        } else {
            Err(String::from("Unterminated character literal"))
        }
    }

    fn scan_number(&mut self) {
        if self.starts_with("0x") || self.starts_with("0X") {
            self.advance_bytes(2);
            while let Some(c) = self.peek() {
                if c.is_ascii_hexdigit() || c == '_' {
                    self.advance();
                } else {
                    break;
                }
            }
            return;
        }
        if self.starts_with("0o") || self.starts_with("0O") {
            self.advance_bytes(2);
            while let Some(c) = self.peek() {
                if c.is_digit(8) || c == '_' {
                    self.advance();
                } else {
                    break;
                }
            }
            return;
        }
        if self.starts_with("0b") || self.starts_with("0B") {
            self.advance_bytes(2);
            while let Some(c) = self.peek() {
                if c == '0' || c == '1' || c == '_' {
                    self.advance();
                } else {
                    break;
                }
            }
            return;
        }

        while let Some(c) = self.peek() {
            if c.is_ascii_digit() || c == '_' {
                self.advance();
            } else {
                break;
            }
        }

        // Fractional part `.digits` (avoid consuming `..` or `.method`)
        if self.peek() == Some('.') && self.peek_second().is_some_and(|c| c.is_ascii_digit()) {
            self.advance();
            while let Some(c) = self.peek() {
                if c.is_ascii_digit() || c == '_' {
                    self.advance();
                } else {
                    break;
                }
            }
        }

        // Exponent `e[+-]?digits`
        if matches!(self.peek(), Some('e' | 'E')) {
            self.advance();
            if matches!(self.peek(), Some('+' | '-')) {
                self.advance();
            }
            while let Some(c) = self.peek() {
                if c.is_ascii_digit() || c == '_' {
                    self.advance();
                } else {
                    break;
                }
            }
        }
    }

    fn scan_operator_or_punct(&mut self) -> Result<ItemKind, String> {
        // 3-character operators
        if self.mode == ScanMode::Liui {
            if self.starts_with("<=>") {
                self.advance_bytes(3);
                return Ok(ItemKind::TwoWay);
            }
            if self.starts_with("...") {
                self.advance_bytes(3);
                return Ok(ItemKind::DotDotDot);
            }
        }
        if self.starts_with(">>>") {
            self.advance_bytes(3);
            return Ok(ItemKind::GtGtGt);
        }
        if self.starts_with("<<=") {
            self.advance_bytes(3);
            return Ok(ItemKind::LtLtEq);
        }
        if self.starts_with(">>=") {
            self.advance_bytes(3);
            return Ok(ItemKind::GtGtEq);
        }
        if self.starts_with("..=") {
            self.advance_bytes(3);
            return Ok(ItemKind::DotDotEq);
        }

        // 2-character operators
        if self.mode == ScanMode::Liui && self.starts_with("${") {
            self.advance_bytes(2);
            return Ok(ItemKind::DollarLBrace);
        }
        let two_char = [
            ("++", ItemKind::PlusPlus),
            ("--", ItemKind::MinusMinus),
            ("**", ItemKind::StarStar),
            ("+=", ItemKind::PlusEq),
            ("-=", ItemKind::MinusEq),
            ("*=", ItemKind::StarEq),
            ("/=", ItemKind::SlashEq),
            ("%=", ItemKind::PercentEq),
            ("&=", ItemKind::AmpEq),
            ("|=", ItemKind::PipeEq),
            ("^=", ItemKind::CaretEq),
            ("==", ItemKind::EqEq),
            ("!=", ItemKind::BangEq),
            ("<=", ItemKind::Le),
            (">=", ItemKind::Ge),
            ("&&", ItemKind::AmpAmp),
            ("||", ItemKind::PipePipe),
            ("<<", ItemKind::LtLt),
            (">>", ItemKind::GtGt),
            ("->", ItemKind::Arrow),
            ("=>", ItemKind::FatArrow),
            ("<-", ItemKind::LtMinus),
            ("..", ItemKind::DotDot),
            ("::", ItemKind::ColonColon),
            ("?.", ItemKind::QuestionDot),
            ("??", ItemKind::QuestionQuestion),
        ];
        for (pat, kind) in two_char {
            if self.starts_with(pat) {
                self.advance_bytes(2);
                return Ok(kind);
            }
        }

        // 1-character operators and delimiters
        let Some(ch) = self.advance() else {
            return Err(String::from("Unexpected end of input"));
        };
        let kind = match ch {
            '(' => ItemKind::LParen,
            ')' => ItemKind::RParen,
            '{' => ItemKind::LBrace,
            '}' => ItemKind::RBrace,
            '[' => ItemKind::LBracket,
            ']' => ItemKind::RBracket,
            ',' => ItemKind::Comma,
            ':' => ItemKind::Colon,
            ';' => ItemKind::Semicolon,
            '.' => ItemKind::Dot,
            '@' => ItemKind::At,
            '#' => ItemKind::Hash,
            '$' => ItemKind::Dollar,
            '+' => ItemKind::Plus,
            '-' => ItemKind::Minus,
            '*' => ItemKind::Star,
            '/' => ItemKind::Slash,
            '%' => ItemKind::Percent,
            '=' => ItemKind::Eq,
            '!' => ItemKind::Bang,
            '<' => ItemKind::Lt,
            '>' => ItemKind::Gt,
            '&' => ItemKind::Amp,
            '|' => ItemKind::Pipe,
            '^' => ItemKind::Caret,
            '~' => ItemKind::Tilde,
            '?' => ItemKind::Question,
            other => return Err(format!("Unexpected character '{other}'")),
        };
        Ok(kind)
    }
}

/// Losslessly scan `source` into tokens, comments, and newlines.
pub(crate) fn scan(source: &str, mode: ScanMode) -> Result<Vec<Item<'_>>, String> {
    Scanner::new(source, mode).scan_all()
}

//! Lexer for `.liui` declarative UI files.
//!
//! Tokenizes `.liui` structural syntax (keywords, directives, literals,
//! punctuation, and doc comments) and provides balanced, Lira-aware scanners
//! for embedded Lira expressions (`${...}`, `<=> ...`, `|| ...`, `|...| ...`,
//! `@if (...)`, `@for (...)`, `@when (...)`, component types, and code blocks).

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::ast::{RawExpr, Span};
use crate::error::{UiError, UiResult};

/// Maximum nesting depth allowed when scanning nested strings/interpolations
/// or delimiters so adversarial input cannot overflow the call stack.
const MAX_SCAN_DEPTH: usize = 128;

/// Reserved and contextual keywords in `.liui`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Keyword {
    Import,
    As,
    Script,
    Component,
    Props,
    State,
    Computed,
    Fn,
    Const,
    Export,
    True,
    False,
    Null,
    In,
    If,
    OnMount,
    OnUpdate,
    OnUnmount,
}

impl Keyword {
    /// Return the exact spelling of this keyword.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Import => "import",
            Self::As => "as",
            Self::Script => "script",
            Self::Component => "component",
            Self::Props => "props",
            Self::State => "state",
            Self::Computed => "computed",
            Self::Fn => "fn",
            Self::Const => "const",
            Self::Export => "export",
            Self::True => "true",
            Self::False => "false",
            Self::Null => "null",
            Self::In => "in",
            Self::If => "if",
            Self::OnMount => "onMount",
            Self::OnUpdate => "onUpdate",
            Self::OnUnmount => "onUnmount",
        }
    }

    /// Return `true` if this keyword may also appear as a property name,
    /// object key, or identifier segment in dotted paths (e.g., `state.count`,
    /// `props.title`, `component: ChartComponent { ... }`).
    pub const fn is_contextual_ident(self) -> bool {
        !matches!(self, Self::True | Self::False | Self::Null)
    }

    fn from_str(s: &str) -> Option<Self> {
        match s {
            "import" => Some(Self::Import),
            "as" => Some(Self::As),
            "script" => Some(Self::Script),
            "component" => Some(Self::Component),
            "props" => Some(Self::Props),
            "state" => Some(Self::State),
            "computed" => Some(Self::Computed),
            "fn" => Some(Self::Fn),
            "const" => Some(Self::Const),
            "export" => Some(Self::Export),
            "true" => Some(Self::True),
            "false" => Some(Self::False),
            "null" => Some(Self::Null),
            "in" => Some(Self::In),
            "if" => Some(Self::If),
            "onMount" => Some(Self::OnMount),
            "onUpdate" => Some(Self::OnUpdate),
            "onUnmount" => Some(Self::OnUnmount),
            _ => None,
        }
    }
}

/// Built-in `@` directives in `.liui`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DirectiveKind {
    If,
    Else,
    For,
    When,
    Slot,
    Fragment,
    Enter,
    Exit,
}

impl DirectiveKind {
    /// Return the directive spelling without the leading `@`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::If => "if",
            Self::Else => "else",
            Self::For => "for",
            Self::When => "when",
            Self::Slot => "slot",
            Self::Fragment => "fragment",
            Self::Enter => "enter",
            Self::Exit => "exit",
        }
    }

    fn from_str(s: &str) -> Option<Self> {
        match s {
            "if" => Some(Self::If),
            "else" => Some(Self::Else),
            "for" => Some(Self::For),
            "when" => Some(Self::When),
            "slot" => Some(Self::Slot),
            "fragment" => Some(Self::Fragment),
            "enter" => Some(Self::Enter),
            "exit" => Some(Self::Exit),
            _ => None,
        }
    }
}

/// Token kind produced by [`Lexer`].
#[derive(Debug, Clone, PartialEq)]
pub enum TokenKind {
    Ident(String),
    Keyword(Keyword),
    Directive(DirectiveKind),
    UnknownDirective(String),
    DocComment(String),
    String(String),
    Int(i64),
    /// Positive integer literal exceeding `i64::MAX` (valid when preceded by `-` for `i64::MIN`).
    BigInt(u64),
    Float(f64),
    LBrace,
    RBrace,
    LParen,
    RParen,
    LBracket,
    RBracket,
    Colon,
    Comma,
    Dot,
    DotDotDot,
    Semicolon,
    Eq,
    FatArrow,
    Arrow,
    TwoWay,
    Pipe,
    PipePipe,
    DollarLBrace,
    Question,
    Minus,
    Eof,
}

impl TokenKind {
    /// Human-readable description for diagnostics.
    pub fn describe(&self) -> String {
        match self {
            Self::Ident(name) => format!("identifier '{name}'"),
            Self::Keyword(kw) => format!("keyword '{}'", kw.as_str()),
            Self::Directive(dir) => format!("directive '@{}'", dir.as_str()),
            Self::UnknownDirective(name) => format!("directive '@{name}'"),
            Self::DocComment(_) => "doc comment".to_string(),
            Self::String(_) => "string literal".to_string(),
            Self::Int(_) | Self::BigInt(_) => "integer literal".to_string(),
            Self::Float(_) => "float literal".to_string(),
            Self::LBrace => "'{'".to_string(),
            Self::RBrace => "'}'".to_string(),
            Self::LParen => "'('".to_string(),
            Self::RParen => "')'".to_string(),
            Self::LBracket => "'['".to_string(),
            Self::RBracket => "']'".to_string(),
            Self::Colon => "':'".to_string(),
            Self::Comma => "','".to_string(),
            Self::Dot => "'.'".to_string(),
            Self::DotDotDot => "'...'".to_string(),
            Self::Semicolon => "';'".to_string(),
            Self::Eq => "'='".to_string(),
            Self::FatArrow => "'=>'".to_string(),
            Self::Arrow => "'->'".to_string(),
            Self::TwoWay => "'<=>'".to_string(),
            Self::Pipe => "'|'".to_string(),
            Self::PipePipe => "'||'".to_string(),
            Self::DollarLBrace => "'${'".to_string(),
            Self::Question => "'?'".to_string(),
            Self::Minus => "'-'".to_string(),
            Self::Eof => "end of file".to_string(),
        }
    }
}

/// A lexed token with its starting source [`Span`].
#[derive(Debug, Clone, PartialEq)]
pub struct Token {
    pub kind: TokenKind,
    pub span: Span,
}

impl Token {
    /// Construct a token at `span`.
    pub const fn new(kind: TokenKind, span: Span) -> Self {
        Self { kind, span }
    }
}

/// Snapshot of the lexer's position inside the source string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Cursor {
    pub(crate) pos: usize,
    pub(crate) line: usize,
    pub(crate) column: usize,
}

impl Cursor {
    pub(crate) const fn span(self) -> Span {
        Span {
            line: self.line,
            column: self.column,
        }
    }
}

/// Tokenize a `.liui` structural source snippet into a [`Vec<Token>`] ending
/// with [`TokenKind::Eof`].
///
/// For complete `.liui` files that contain embedded Lira expressions (such as
/// `${a + b}` or `|| state.count += 1`), use [`crate::parse`], which drives
/// [`Lexer`] in expression-scanning mode at grammar boundaries.
pub fn tokenize(source: &str) -> UiResult<Vec<Token>> {
    let mut lexer = Lexer::new(source);
    let mut tokens = Vec::new();
    loop {
        let token = lexer.next_token()?;
        let is_eof = matches!(token.kind, TokenKind::Eof);
        tokens.push(token);
        if is_eof {
            break;
        }
    }
    Ok(tokens)
}

/// Cursor-based `.liui` lexer supporting both structural tokenization and
/// balanced raw Lira expression capture.
pub struct Lexer<'a> {
    source: &'a str,
    cursor: Cursor,
}

impl<'a> Lexer<'a> {
    /// Create a new lexer positioned at line 1, column 1 of `source`.
    pub const fn new(source: &'a str) -> Self {
        Self {
            source,
            cursor: Cursor {
                pos: 0,
                line: 1,
                column: 1,
            },
        }
    }

    pub(crate) const fn cursor(&self) -> Cursor {
        self.cursor
    }

    pub(crate) fn restore(&mut self, cursor: Cursor) {
        self.cursor = cursor;
    }

    /// Return the current source [`Span`].
    pub const fn span(&self) -> Span {
        self.cursor.span()
    }

    fn remaining(&self) -> &'a str {
        &self.source[self.cursor.pos..]
    }

    fn is_eof(&self) -> bool {
        self.cursor.pos >= self.source.len()
    }

    fn peek_char(&self) -> Option<char> {
        self.remaining().chars().next()
    }

    fn starts_with(&self, prefix: &str) -> bool {
        self.remaining().starts_with(prefix)
    }

    fn advance_char(&mut self) -> Option<char> {
        let ch = self.peek_char()?;
        self.cursor.pos += ch.len_utf8();
        if ch == '\n' {
            self.cursor.line += 1;
            self.cursor.column = 1;
        } else if ch == '\r' && self.peek_char() == Some('\n') {
            // Pair `\r\n` counts as a single newline when `\n` is consumed.
        } else {
            self.cursor.column += 1;
        }
        Some(ch)
    }

    /// Skip whitespace and non-doc comments (`//`, `/* ... */`).
    ///
    /// Leaves `///` doc comments (not `////`) intact so [`Self::next_token`]
    /// can emit [`TokenKind::DocComment`].
    fn skip_whitespace_and_comments(&mut self, skip_doc_comments: bool) -> UiResult<()> {
        loop {
            while let Some(ch) = self.peek_char() {
                if ch.is_whitespace() {
                    self.advance_char();
                } else {
                    break;
                }
            }

            if self.starts_with("///") && !self.starts_with("////") {
                if skip_doc_comments {
                    self.skip_line_comment();
                    continue;
                }
                break;
            }

            if self.starts_with("//") {
                self.skip_line_comment();
                continue;
            }

            if self.starts_with("/*") {
                self.skip_block_comment()?;
                continue;
            }

            break;
        }
        Ok(())
    }

    fn skip_line_comment(&mut self) {
        while let Some(ch) = self.peek_char() {
            if ch == '\n' {
                break;
            }
            self.advance_char();
        }
    }

    /// Skip a block comment, supporting nesting (`/* /* */ */`).
    fn skip_block_comment(&mut self) -> UiResult<()> {
        let start = self.cursor.span();
        self.advance_char(); // '/'
        self.advance_char(); // '*'
        let mut depth = 1usize;

        while !self.is_eof() {
            if self.starts_with("/*") {
                self.advance_char();
                self.advance_char();
                depth += 1;
            } else if self.starts_with("*/") {
                self.advance_char();
                self.advance_char();
                depth -= 1;
                if depth == 0 {
                    return Ok(());
                }
            } else {
                self.advance_char();
            }
        }

        Err(UiError::new(start, "Unterminated block comment"))
    }

    /// Read the next structural `.liui` token.
    pub fn next_token(&mut self) -> UiResult<Token> {
        self.skip_whitespace_and_comments(false)?;
        let start = self.cursor.span();

        let Some(ch) = self.peek_char() else {
            return Ok(Token::new(TokenKind::Eof, start));
        };

        // Doc comment: `/// ...` (but not `////`)
        if self.starts_with("///") && !self.starts_with("////") {
            self.advance_char();
            self.advance_char();
            self.advance_char();
            let text_start = self.cursor.pos;
            while let Some(c) = self.peek_char() {
                if c == '\n' || c == '\r' {
                    break;
                }
                self.advance_char();
            }
            let raw = &self.source[text_start..self.cursor.pos];
            let trimmed = raw.strip_prefix(' ').unwrap_or(raw);
            return Ok(Token::new(
                TokenKind::DocComment(trimmed.to_string()),
                start,
            ));
        }

        // Directives: `@name`
        if ch == '@' {
            return self.scan_directive(start);
        }

        // Strings: `"..."` or `"""..."""`
        if ch == '"' {
            return self.scan_string_token(start);
        }

        // Numbers
        if ch.is_ascii_digit() {
            return self.scan_number(start);
        }

        // Identifiers and keywords
        if is_ident_start(ch) {
            return Ok(self.scan_ident_or_keyword(start));
        }

        // Multi-character and single-character punctuation/operators
        if self.starts_with("...") {
            self.advance_char();
            self.advance_char();
            self.advance_char();
            return Ok(Token::new(TokenKind::DotDotDot, start));
        }
        if self.starts_with("<=>") {
            self.advance_char();
            self.advance_char();
            self.advance_char();
            return Ok(Token::new(TokenKind::TwoWay, start));
        }
        if self.starts_with("=>") {
            self.advance_char();
            self.advance_char();
            return Ok(Token::new(TokenKind::FatArrow, start));
        }
        if self.starts_with("->") {
            self.advance_char();
            self.advance_char();
            return Ok(Token::new(TokenKind::Arrow, start));
        }
        if self.starts_with("||") {
            self.advance_char();
            self.advance_char();
            return Ok(Token::new(TokenKind::PipePipe, start));
        }
        if self.starts_with("${") {
            self.advance_char();
            self.advance_char();
            return Ok(Token::new(TokenKind::DollarLBrace, start));
        }

        self.advance_char();
        let kind = match ch {
            '{' => TokenKind::LBrace,
            '}' => TokenKind::RBrace,
            '(' => TokenKind::LParen,
            ')' => TokenKind::RParen,
            '[' => TokenKind::LBracket,
            ']' => TokenKind::RBracket,
            ':' => TokenKind::Colon,
            ',' => TokenKind::Comma,
            '.' => TokenKind::Dot,
            ';' => TokenKind::Semicolon,
            '=' => TokenKind::Eq,
            '|' => TokenKind::Pipe,
            '?' => TokenKind::Question,
            '-' => TokenKind::Minus,
            '$' => {
                return Err(UiError::new(
                    start,
                    "Unexpected '$' (expected '${' to start a binding expression)",
                ));
            }
            '<' => {
                return Err(UiError::new(
                    start,
                    "Unexpected '<' (expected '<=>' for two-way binding)",
                ));
            }
            other => {
                return Err(UiError::new(
                    start,
                    format!("Unexpected character '{other}'"),
                ));
            }
        };

        Ok(Token::new(kind, start))
    }

    /// Peek at the next token without advancing the lexer cursor.
    pub(crate) fn peek_token(&mut self) -> UiResult<Token> {
        let saved = self.cursor;
        let token = self.next_token();
        self.cursor = saved;
        token
    }

    fn scan_directive(&mut self, start: Span) -> UiResult<Token> {
        self.advance_char(); // '@'
        let name_start = self.cursor.pos;
        match self.peek_char() {
            Some(c) if is_ident_start(c) => {
                self.advance_char();
                while let Some(next) = self.peek_char() {
                    if is_ident_continue(next) {
                        self.advance_char();
                    } else {
                        break;
                    }
                }
            }
            _ => {
                return Err(UiError::new(start, "Expected directive name after '@'"));
            }
        }
        let name = &self.source[name_start..self.cursor.pos];
        let kind = match DirectiveKind::from_str(name) {
            Some(dir) => TokenKind::Directive(dir),
            None => TokenKind::UnknownDirective(name.to_string()),
        };
        Ok(Token::new(kind, start))
    }

    fn scan_ident_or_keyword(&mut self, start: Span) -> Token {
        let name_start = self.cursor.pos;
        self.advance_char();
        while let Some(c) = self.peek_char() {
            if is_ident_continue(c) {
                self.advance_char();
            } else {
                break;
            }
        }
        let text = &self.source[name_start..self.cursor.pos];
        let kind = match Keyword::from_str(text) {
            Some(kw) => TokenKind::Keyword(kw),
            None => TokenKind::Ident(text.to_string()),
        };
        Token::new(kind, start)
    }

    fn scan_string_token(&mut self, start: Span) -> UiResult<Token> {
        if self.starts_with("\"\"\"") {
            self.scan_multiline_string(start)
        } else {
            self.scan_single_line_string(start)
        }
    }

    fn scan_single_line_string(&mut self, start: Span) -> UiResult<Token> {
        self.advance_char(); // opening '"'
        let mut out = String::new();

        while let Some(ch) = self.peek_char() {
            match ch {
                '"' => {
                    self.advance_char();
                    return Ok(Token::new(TokenKind::String(out), start));
                }
                '\n' | '\r' => {
                    return Err(UiError::new(
                        start,
                        "Unterminated string literal (use triple quotes '\"\"\"' for multiline strings)",
                    ));
                }
                '\\' => {
                    let esc_span = self.cursor.span();
                    self.advance_char();
                    let decoded = self.scan_escape_sequence(esc_span)?;
                    out.push(decoded);
                }
                _ => {
                    self.advance_char();
                    out.push(ch);
                }
            }
        }

        Err(UiError::new(start, "Unterminated string literal"))
    }

    fn scan_multiline_string(&mut self, start: Span) -> UiResult<Token> {
        self.advance_char();
        self.advance_char();
        self.advance_char();
        let mut raw = String::new();

        while !self.is_eof() {
            if self.starts_with("\"\"\"") {
                self.advance_char();
                self.advance_char();
                self.advance_char();
                return Ok(Token::new(TokenKind::String(dedent_multiline(&raw)), start));
            }
            let Some(ch) = self.peek_char() else {
                break;
            };
            if ch == '\\' {
                let esc_span = self.cursor.span();
                self.advance_char();
                let decoded = self.scan_escape_sequence(esc_span)?;
                raw.push(decoded);
            } else {
                self.advance_char();
                raw.push(ch);
            }
        }

        Err(UiError::new(
            start,
            "Unterminated multiline string literal (expected closing '\"\"\"')",
        ))
    }

    fn scan_escape_sequence(&mut self, esc_span: Span) -> UiResult<char> {
        let Some(ch) = self.advance_char() else {
            return Err(UiError::new(esc_span, "Unterminated escape sequence"));
        };
        match ch {
            'n' => Ok('\n'),
            'r' => Ok('\r'),
            't' => Ok('\t'),
            '\\' => Ok('\\'),
            '"' => Ok('"'),
            '\'' => Ok('\''),
            '0' => Ok('\0'),
            '$' => Ok('$'),
            'u' => {
                if self.advance_char() != Some('{') {
                    return Err(UiError::new(
                        esc_span,
                        "Expected '{' after '\\u' in Unicode escape sequence",
                    ));
                }
                let mut hex = String::new();
                while let Some(c) = self.peek_char() {
                    if c == '}' {
                        break;
                    }
                    if c.is_ascii_hexdigit() && hex.len() < 6 {
                        self.advance_char();
                        hex.push(c);
                    } else {
                        return Err(UiError::new(
                            esc_span,
                            "Invalid Unicode escape sequence (expected 1-6 hex digits inside '\\u{...}')",
                        ));
                    }
                }
                if self.advance_char() != Some('}') || hex.is_empty() {
                    return Err(UiError::new(
                        esc_span,
                        "Unterminated or empty Unicode escape sequence",
                    ));
                }
                let code = u32::from_str_radix(&hex, 16)
                    .map_err(|_| UiError::new(esc_span, "Invalid Unicode escape value"))?;
                char::from_u32(code).ok_or_else(|| {
                    UiError::new(
                        esc_span,
                        format!("Invalid Unicode scalar value U+{code:04X}"),
                    )
                })
            }
            other => Err(UiError::new(
                esc_span,
                format!("Unknown escape sequence '\\{other}'"),
            )),
        }
    }

    fn scan_number(&mut self, start: Span) -> UiResult<Token> {
        let num_start = self.cursor.pos;

        // Radix-prefixed integers: 0x..., 0o..., 0b...
        if self.starts_with("0x") || self.starts_with("0X") {
            return self.scan_radix_int(start, 16, |c| c.is_ascii_hexdigit());
        }
        if self.starts_with("0o") || self.starts_with("0O") {
            return self.scan_radix_int(start, 8, |c| ('0'..='7').contains(&c));
        }
        if self.starts_with("0b") || self.starts_with("0B") {
            return self.scan_radix_int(start, 2, |c| c == '0' || c == '1');
        }

        while let Some(c) = self.peek_char() {
            if c.is_ascii_digit() || c == '_' {
                self.advance_char();
            } else {
                break;
            }
        }

        let mut is_float = false;

        // Fractional part: `.digits` (avoid consuming `..` or `.ident`)
        if self.peek_char() == Some('.') {
            let mut chars = self.remaining().chars();
            chars.next(); // '.'
            if chars.next().is_some_and(|c| c.is_ascii_digit()) {
                is_float = true;
                self.advance_char(); // '.'
                while let Some(c) = self.peek_char() {
                    if c.is_ascii_digit() || c == '_' {
                        self.advance_char();
                    } else {
                        break;
                    }
                }
            }
        }

        // Exponent part: `e[+-]?digits`
        if matches!(self.peek_char(), Some('e' | 'E')) {
            is_float = true;
            self.advance_char();
            if matches!(self.peek_char(), Some('+' | '-')) {
                self.advance_char();
            }
            let exp_digits_start = self.cursor.pos;
            while let Some(c) = self.peek_char() {
                if c.is_ascii_digit() || c == '_' {
                    self.advance_char();
                } else {
                    break;
                }
            }
            if !self.source[exp_digits_start..self.cursor.pos]
                .chars()
                .any(|c| c.is_ascii_digit())
            {
                return Err(UiError::new(
                    start,
                    "Invalid float literal: expected exponent digits",
                ));
            }
        }

        let raw = &self.source[num_start..self.cursor.pos];
        let clean: String = raw.chars().filter(|&c| c != '_').collect();

        if is_float {
            let val = clean
                .parse::<f64>()
                .map_err(|_| UiError::new(start, format!("Invalid float literal '{raw}'")))?;
            Ok(Token::new(TokenKind::Float(val), start))
        } else if let Ok(val) = clean.parse::<i64>() {
            Ok(Token::new(TokenKind::Int(val), start))
        } else if let Ok(mag) = clean.parse::<u64>() {
            Ok(Token::new(TokenKind::BigInt(mag), start))
        } else {
            Err(UiError::new(
                start,
                format!("Integer literal '{raw}' out of range"),
            ))
        }
    }

    fn scan_radix_int(
        &mut self,
        start: Span,
        radix: u32,
        is_digit: impl Fn(char) -> bool,
    ) -> UiResult<Token> {
        self.advance_char(); // '0'
        self.advance_char(); // 'x' / 'o' / 'b'
        let digits_start = self.cursor.pos;

        while let Some(c) = self.peek_char() {
            if is_digit(c) || c == '_' {
                self.advance_char();
            } else {
                break;
            }
        }

        let clean: String = self.source[digits_start..self.cursor.pos]
            .chars()
            .filter(|&c| c != '_')
            .collect();
        if clean.is_empty() {
            return Err(UiError::new(
                start,
                "Invalid integer literal: missing digits after base prefix",
            ));
        }

        if let Ok(val) = i64::from_str_radix(&clean, radix) {
            Ok(Token::new(TokenKind::Int(val), start))
        } else if let Ok(mag) = u64::from_str_radix(&clean, radix) {
            Ok(Token::new(TokenKind::BigInt(mag), start))
        } else {
            Err(UiError::new(start, "Integer literal out of range"))
        }
    }

    // -------------------------------------------------------------------------
    // Embedded Lira expression scanners (used by the parser)
    // -------------------------------------------------------------------------

    /// Trim outer whitespace from `source[start.pos..end_pos]` and return a
    /// [`RawExpr`] whose [`Span`] points to the first non-whitespace character.
    fn trim_raw_expr(&self, mut start: Cursor, end_pos: usize) -> RawExpr {
        while start.pos < end_pos {
            let Some(ch) = self.source[start.pos..end_pos].chars().next() else {
                break;
            };
            if !ch.is_whitespace() {
                break;
            }
            start.pos += ch.len_utf8();
            if ch == '\n' {
                start.line += 1;
                start.column = 1;
            } else if ch == '\r' && self.source[start.pos..end_pos].starts_with('\n') {
                // Paired CRLF
            } else {
                start.column += 1;
            }
        }
        let slice = self.source[start.pos..end_pos].trim_end();
        RawExpr::new(slice, start.span())
    }

    /// Scan a balanced Lira fragment up to a matching closing delimiter (`}` or
    /// `)`), consuming that closing delimiter.
    pub(crate) fn scan_balanced_until(
        &mut self,
        open_span: Span,
        close: char,
    ) -> UiResult<RawExpr> {
        let start = self.cursor;
        let mut paren_depth = 0usize;
        let mut bracket_depth = 0usize;
        let mut brace_depth = 0usize;

        while !self.is_eof() {
            if self.starts_with("//") {
                self.skip_line_comment();
                continue;
            }
            if self.starts_with("/*") {
                self.skip_block_comment()?;
                continue;
            }

            let Some(ch) = self.peek_char() else {
                break;
            };

            if ch == '"' {
                self.skip_lira_string(0)?;
                continue;
            }
            if ch == '\'' {
                self.skip_lira_char()?;
                continue;
            }

            if ch == close && paren_depth == 0 && bracket_depth == 0 && brace_depth == 0 {
                let end_pos = self.cursor.pos;
                self.advance_char();
                return Ok(self.trim_raw_expr(start, end_pos));
            }

            let ch_span = self.cursor.span();
            self.advance_char();
            match ch {
                '(' => paren_depth += 1,
                ')' => {
                    if paren_depth == 0 {
                        return Err(UiError::new(
                            ch_span,
                            format!("Unexpected ')' while waiting for '{close}'"),
                        ));
                    }
                    paren_depth -= 1;
                }
                '[' => bracket_depth += 1,
                ']' => {
                    if bracket_depth == 0 {
                        return Err(UiError::new(
                            ch_span,
                            format!("Unexpected ']' while waiting for '{close}'"),
                        ));
                    }
                    bracket_depth -= 1;
                }
                '{' => brace_depth += 1,
                '}' => {
                    if brace_depth == 0 {
                        return Err(UiError::new(
                            ch_span,
                            format!("Unexpected '}}' while waiting for '{close}'"),
                        ));
                    }
                    brace_depth -= 1;
                }
                _ => {}
            }
        }

        Err(UiError::new(
            open_span,
            format!("Unterminated delimited expression: expected '{close}'"),
        ))
    }

    /// Scan a balanced `{ ... }` block (including the outer braces).
    pub(crate) fn scan_balanced_block(&mut self) -> UiResult<RawExpr> {
        self.skip_whitespace_and_comments(true)?;
        let start = self.cursor;
        if self.peek_char() != Some('{') {
            return Err(UiError::new(start.span(), "Expected '{' to start block"));
        }
        self.advance_char(); // '{'
        let _ = self.scan_balanced_until(start.span(), '}')?;
        let text = &self.source[start.pos..self.cursor.pos];
        Ok(RawExpr::new(text, start.span()))
    }

    /// Skip whitespace/comments, then scan a Lira pipe lambda starting at the
    /// next `|` or `||`.
    pub(crate) fn scan_lambda_at_next_token(&mut self) -> UiResult<RawExpr> {
        self.skip_whitespace_and_comments(true)?;
        let start = self.cursor;
        self.scan_lambda_raw(start)
    }

    /// Scan a Lira pipe lambda starting at `start` (which points at `||` or `|`).
    ///
    /// The caller passes `start` pointing at the opening `|` (before any token
    /// was consumed for it) and restores the cursor there, or lets this method
    /// start directly at `start`.
    pub(crate) fn scan_lambda_raw(&mut self, start: Cursor) -> UiResult<RawExpr> {
        self.cursor = start;

        if self.starts_with("||") {
            self.advance_char();
            self.advance_char();
        } else if self.peek_char() == Some('|') {
            self.advance_char(); // opening '|'
            let mut paren_depth = 0usize;
            let mut bracket_depth = 0usize;
            let mut angle_depth = 0usize;
            let mut closed = false;

            while let Some(ch) = self.peek_char() {
                match ch {
                    '|' if paren_depth == 0 && bracket_depth == 0 && angle_depth == 0 => {
                        self.advance_char();
                        closed = true;
                        break;
                    }
                    '\n' | '\r' | '{' | '}' => {
                        return Err(UiError::new(
                            start.span(),
                            "Unterminated lambda parameter list: expected '|'",
                        ));
                    }
                    '(' => {
                        paren_depth += 1;
                        self.advance_char();
                    }
                    ')' => {
                        paren_depth = paren_depth.saturating_sub(1);
                        self.advance_char();
                    }
                    '[' => {
                        bracket_depth += 1;
                        self.advance_char();
                    }
                    ']' => {
                        bracket_depth = bracket_depth.saturating_sub(1);
                        self.advance_char();
                    }
                    '<' => {
                        angle_depth += 1;
                        self.advance_char();
                    }
                    '>' => {
                        angle_depth = angle_depth.saturating_sub(1);
                        self.advance_char();
                    }
                    _ => {
                        self.advance_char();
                    }
                }
            }

            if !closed {
                return Err(UiError::new(
                    start.span(),
                    "Unterminated lambda parameter list: expected '|'",
                ));
            }
        } else {
            return Err(UiError::new(
                start.span(),
                "Expected '|' or '||' to start lambda expression",
            ));
        }

        // Skip horizontal whitespace (and inline block comments) between params and body.
        self.skip_inline_spaces_and_block_comments()?;

        let body_start = self.cursor;
        if self.peek_char() == Some('{') {
            // Block body: `{ ... }`
            let open_span = self.cursor.span();
            self.advance_char();
            let _ = self.scan_balanced_until(open_span, '}')?;
            let text = self.source[start.pos..self.cursor.pos].trim_end();
            return Ok(RawExpr::new(text, start.span()));
        }

        // Expression body: scan until depth-0 `,`, `}`, `]`, `)`, newline, or `//`.
        let end_pos = self.scan_depth_zero_expr(false)?;
        if self.source[body_start.pos..end_pos].trim().is_empty() {
            return Err(UiError::new(
                body_start.span(),
                "Expected lambda body expression",
            ));
        }
        let text = self.source[start.pos..end_pos].trim_end();
        Ok(RawExpr::new(text, start.span()))
    }

    /// Scan the target expression of a `<=>` two-way binding up to a depth-0
    /// single `|` (binding modifier separator), `,`, `}`, `]`, `)`, newline, or `//`.
    pub(crate) fn scan_two_way_target(&mut self, arrow_span: Span) -> UiResult<RawExpr> {
        self.skip_inline_spaces_and_block_comments()?;
        let start = self.cursor;
        let end_pos = self.scan_depth_zero_expr(true)?;
        let raw = self.trim_raw_expr(start, end_pos);
        if raw.source.is_empty() {
            return Err(UiError::new(
                arrow_span,
                "Expected target expression after '<=>'",
            ));
        }
        Ok(raw)
    }

    /// Scan comma-separated raw Lira arguments inside `(...)` after a binding
    /// modifier name, consuming the closing `)`.
    pub(crate) fn scan_modifier_args(&mut self, open_span: Span) -> UiResult<Vec<RawExpr>> {
        let mut args = Vec::new();
        let mut paren_depth = 0usize;
        let mut bracket_depth = 0usize;
        let mut brace_depth = 0usize;
        let mut arg_start = self.cursor;

        while !self.is_eof() {
            if self.starts_with("//") {
                self.skip_line_comment();
                continue;
            }
            if self.starts_with("/*") {
                self.skip_block_comment()?;
                continue;
            }
            let Some(ch) = self.peek_char() else {
                break;
            };
            if ch == '"' {
                self.skip_lira_string(0)?;
                continue;
            }
            if ch == '\'' {
                self.skip_lira_char()?;
                continue;
            }

            if paren_depth == 0 && bracket_depth == 0 && brace_depth == 0 {
                if ch == ',' {
                    let arg = self.trim_raw_expr(arg_start, self.cursor.pos);
                    if arg.source.is_empty() {
                        return Err(UiError::new(
                            self.cursor.span(),
                            "Expected argument expression before ',' in binding modifier",
                        ));
                    }
                    args.push(arg);
                    self.advance_char();
                    arg_start = self.cursor;
                    continue;
                }
                if ch == ')' {
                    let arg = self.trim_raw_expr(arg_start, self.cursor.pos);
                    if !arg.source.is_empty() {
                        args.push(arg);
                    }
                    self.advance_char();
                    return Ok(args);
                }
            }

            self.advance_char();
            match ch {
                '(' => paren_depth += 1,
                ')' => paren_depth = paren_depth.saturating_sub(1),
                '[' => bracket_depth += 1,
                ']' => bracket_depth = bracket_depth.saturating_sub(1),
                '{' => brace_depth += 1,
                '}' => brace_depth = brace_depth.saturating_sub(1),
                _ => {}
            }
        }

        Err(UiError::new(
            open_span,
            "Unterminated argument list in binding modifier: expected ')'",
        ))
    }

    /// Scan a Lira type expression (e.g. `string?`, `[Item]`, `List<CartItem>`,
    /// `fn(T, int) -> Element`, `(int, int)`).
    pub(crate) fn scan_type_expr(&mut self) -> UiResult<RawExpr> {
        self.skip_whitespace_and_comments(true)?;
        let start = self.cursor;
        self.scan_type_expr_inner(0)?;
        let end_pos = self.cursor.pos;
        let raw = self.trim_raw_expr(start, end_pos);
        if raw.source.is_empty() {
            return Err(UiError::new(start.span(), "Expected type expression"));
        }
        Ok(raw)
    }

    fn scan_type_expr_inner(&mut self, depth: usize) -> UiResult<()> {
        if depth > MAX_SCAN_DEPTH {
            return Err(UiError::new(
                self.cursor.span(),
                "Maximum type nesting depth exceeded",
            ));
        }
        self.skip_inline_spaces_and_block_comments()?;
        let start_span = self.cursor.span();

        let Some(ch) = self.peek_char() else {
            return Err(UiError::new(start_span, "Expected type expression"));
        };

        if ch == '[' {
            self.advance_char();
            self.scan_balanced_until_char(start_span, '[', ']')?;
        } else if ch == '(' {
            self.advance_char();
            self.scan_balanced_until_char(start_span, '(', ')')?;
        } else if is_ident_start(ch) {
            let ident_start = self.cursor.pos;
            self.advance_char();
            while let Some(c) = self.peek_char() {
                if is_ident_continue(c) {
                    self.advance_char();
                } else {
                    break;
                }
            }
            let ident = &self.source[ident_start..self.cursor.pos];

            if ident == "fn" {
                let saved = self.cursor;
                self.skip_inline_spaces_and_block_comments()?;
                if self.peek_char() == Some('(') {
                    let lparen_span = self.cursor.span();
                    self.advance_char();
                    self.scan_balanced_until_char(lparen_span, '(', ')')?;
                    let before_arrow = self.cursor;
                    self.skip_inline_spaces_and_block_comments()?;
                    if self.starts_with("->") {
                        self.advance_char();
                        self.advance_char();
                        self.scan_type_expr_inner(depth + 1)?;
                    } else {
                        self.cursor = before_arrow;
                    }
                } else {
                    self.cursor = saved;
                }
            } else {
                // Path segments: `module::Type`
                while self.starts_with("::") {
                    self.advance_char();
                    self.advance_char();
                    match self.peek_char() {
                        Some(c) if is_ident_start(c) => {
                            self.advance_char();
                            while let Some(n) = self.peek_char() {
                                if is_ident_continue(n) {
                                    self.advance_char();
                                } else {
                                    break;
                                }
                            }
                        }
                        _ => {
                            return Err(UiError::new(
                                self.cursor.span(),
                                "Expected type name after '::'",
                            ));
                        }
                    }
                }

                // Generic type arguments: `List<CartItem>`, `Map<string, List<int>>`
                if self.peek_char() == Some('<') {
                    let lt_span = self.cursor.span();
                    self.advance_char();
                    self.scan_balanced_angle_brackets(lt_span)?;
                }
            }
        } else {
            return Err(UiError::new(
                start_span,
                format!("Expected type expression, found '{ch}'"),
            ));
        }

        // Optional nullable suffix `?`
        while self.peek_char() == Some('?') {
            self.advance_char();
        }
        Ok(())
    }

    fn scan_balanced_until_char(
        &mut self,
        open_span: Span,
        open: char,
        close: char,
    ) -> UiResult<()> {
        let mut depth = 1usize;
        while let Some(ch) = self.peek_char() {
            if self.starts_with("//") {
                self.skip_line_comment();
                continue;
            }
            if self.starts_with("/*") {
                self.skip_block_comment()?;
                continue;
            }
            self.advance_char();
            if ch == open {
                depth += 1;
            } else if ch == close {
                depth -= 1;
                if depth == 0 {
                    return Ok(());
                }
            }
        }
        Err(UiError::new(
            open_span,
            format!("Unterminated type expression: expected '{close}'"),
        ))
    }

    fn scan_balanced_angle_brackets(&mut self, open_span: Span) -> UiResult<()> {
        let mut depth = 1usize;
        while let Some(ch) = self.peek_char() {
            if ch == '\n' || ch == '\r' || ch == '{' || ch == '}' {
                return Err(UiError::new(
                    open_span,
                    "Unterminated generic type arguments: expected '>'",
                ));
            }
            self.advance_char();
            if ch == '<' {
                depth += 1;
            } else if ch == '>' {
                depth -= 1;
                if depth == 0 {
                    return Ok(());
                }
            }
        }
        Err(UiError::new(
            open_span,
            "Unterminated generic type arguments: expected '>'",
        ))
    }

    /// Scan an initializer or computed expression after `=` inside `props`,
    /// `state`, or `computed`. Supports both `{ ... }` block expressions and
    /// single-line expressions.
    pub(crate) fn scan_initializer_expr(&mut self, eq_span: Span) -> UiResult<RawExpr> {
        self.skip_inline_spaces_and_block_comments()?;
        let start = self.cursor;
        if self.peek_char() == Some('{') {
            return self.scan_balanced_block();
        }
        let end_pos = self.scan_depth_zero_expr(false)?;
        let raw = self.trim_raw_expr(start, end_pos);
        if raw.source.is_empty() {
            return Err(UiError::new(eq_span, "Expected expression after '='"));
        }
        Ok(raw)
    }

    /// Scan a `@when` arm header: `<pattern> [if <guard>] =>`, consuming `=>`.
    pub(crate) fn scan_when_arm_header(&mut self) -> UiResult<(RawExpr, Option<RawExpr>, Span)> {
        self.skip_whitespace_and_comments(true)?;
        let arm_start = self.cursor;
        let mut paren_depth = 0usize;
        let mut bracket_depth = 0usize;
        let mut brace_depth = 0usize;
        let mut guard_split: Option<(usize, Cursor)> = None;
        let mut prev_was_ident = false;

        while !self.is_eof() {
            if self.starts_with("//") {
                self.skip_line_comment();
                prev_was_ident = false;
                continue;
            }
            if self.starts_with("/*") {
                self.skip_block_comment()?;
                prev_was_ident = false;
                continue;
            }

            let Some(ch) = self.peek_char() else {
                break;
            };

            if ch == '"' {
                self.skip_lira_string(0)?;
                prev_was_ident = false;
                continue;
            }
            if ch == '\'' {
                self.skip_lira_char()?;
                prev_was_ident = false;
                continue;
            }

            if paren_depth == 0 && bracket_depth == 0 && brace_depth == 0 {
                if self.starts_with("=>") {
                    let arrow_pos = self.cursor.pos;
                    self.advance_char();
                    self.advance_char();

                    return match guard_split {
                        Some((before_if, after_if)) => {
                            let pattern = self.trim_raw_expr(arm_start, before_if);
                            let guard = self.trim_raw_expr(after_if, arrow_pos);
                            if pattern.source.is_empty() {
                                return Err(UiError::new(
                                    arm_start.span(),
                                    "Expected pattern before 'if' guard in '@when' arm",
                                ));
                            }
                            if guard.source.is_empty() {
                                return Err(UiError::new(
                                    after_if.span(),
                                    "Expected guard condition after 'if' in '@when' arm",
                                ));
                            }
                            Ok((pattern, Some(guard), arm_start.span()))
                        }
                        None => {
                            let pattern = self.trim_raw_expr(arm_start, arrow_pos);
                            if pattern.source.is_empty() {
                                return Err(UiError::new(
                                    arm_start.span(),
                                    "Expected pattern before '=>' in '@when' arm",
                                ));
                            }
                            Ok((pattern, None, arm_start.span()))
                        }
                    };
                }

                if ch == '}' {
                    return Err(UiError::new(
                        self.cursor.span(),
                        "Expected '=>' in '@when' arm before '}'",
                    ));
                }

                if guard_split.is_none() && !prev_was_ident && self.starts_with("if") {
                    let after_two = self.remaining()[2..].chars().next();
                    if !after_two.is_some_and(is_ident_continue) {
                        let before_if = self.cursor.pos;
                        self.advance_char(); // 'i'
                        self.advance_char(); // 'f'
                        guard_split = Some((before_if, self.cursor));
                        prev_was_ident = false;
                        continue;
                    }
                }
            }

            self.advance_char();
            match ch {
                '(' => paren_depth += 1,
                ')' => paren_depth = paren_depth.saturating_sub(1),
                '[' => bracket_depth += 1,
                ']' => bracket_depth = bracket_depth.saturating_sub(1),
                '{' => brace_depth += 1,
                '}' => brace_depth = brace_depth.saturating_sub(1),
                _ => {}
            }
            prev_was_ident = is_ident_continue(ch);
        }

        Err(UiError::new(
            arm_start.span(),
            "Unterminated '@when' arm: expected '=>'",
        ))
    }

    /// Scan an expression at delimiter depth 0 until a terminator token:
    /// `,`, `;`, `}`, `]`, `)`, newline, `//`, EOF, and optionally single `|`
    /// (not `||`) when `stop_at_pipe` is `true`.
    fn scan_depth_zero_expr(&mut self, stop_at_pipe: bool) -> UiResult<usize> {
        let mut paren_depth = 0usize;
        let mut bracket_depth = 0usize;
        let mut brace_depth = 0usize;

        while !self.is_eof() {
            if self.starts_with("//") {
                if paren_depth == 0 && bracket_depth == 0 && brace_depth == 0 {
                    return Ok(self.cursor.pos);
                }
                self.skip_line_comment();
                continue;
            }
            if self.starts_with("/*") {
                self.skip_block_comment()?;
                continue;
            }

            let Some(ch) = self.peek_char() else {
                break;
            };

            if ch == '"' {
                self.skip_lira_string(0)?;
                continue;
            }
            if ch == '\'' {
                self.skip_lira_char()?;
                continue;
            }

            if paren_depth == 0 && bracket_depth == 0 && brace_depth == 0 {
                if matches!(ch, ',' | ';' | '}' | ']' | ')' | '\n' | '\r') {
                    return Ok(self.cursor.pos);
                }
                if stop_at_pipe && ch == '|' && !self.starts_with("||") {
                    return Ok(self.cursor.pos);
                }
            }

            let ch_span = self.cursor.span();
            self.advance_char();
            match ch {
                '(' => paren_depth += 1,
                ')' => {
                    if paren_depth == 0 {
                        return Err(UiError::new(
                            ch_span,
                            "Unexpected ')' inside embedded expression",
                        ));
                    }
                    paren_depth -= 1;
                }
                '[' => bracket_depth += 1,
                ']' => {
                    if bracket_depth == 0 {
                        return Err(UiError::new(
                            ch_span,
                            "Unexpected ']' inside embedded expression",
                        ));
                    }
                    bracket_depth -= 1;
                }
                '{' => brace_depth += 1,
                '}' => {
                    if brace_depth == 0 {
                        return Err(UiError::new(
                            ch_span,
                            "Unexpected '}' inside embedded expression",
                        ));
                    }
                    brace_depth -= 1;
                }
                _ => {}
            }
        }

        if paren_depth > 0 || bracket_depth > 0 || brace_depth > 0 {
            return Err(UiError::new(
                self.cursor.span(),
                "Unterminated delimiter inside embedded expression",
            ));
        }

        Ok(self.cursor.pos)
    }

    fn skip_inline_spaces_and_block_comments(&mut self) -> UiResult<()> {
        loop {
            while let Some(ch) = self.peek_char() {
                if ch == ' ' || ch == '\t' {
                    self.advance_char();
                } else {
                    break;
                }
            }
            if self.starts_with("/*") {
                self.skip_block_comment()?;
                continue;
            }
            break;
        }
        Ok(())
    }

    /// Skip a Lira string literal (including triple-quoted strings and nested
    /// `${...}` template interpolations).
    fn skip_lira_string(&mut self, depth: usize) -> UiResult<()> {
        if depth > MAX_SCAN_DEPTH {
            return Err(UiError::new(
                self.cursor.span(),
                "Maximum interpolation nesting depth exceeded",
            ));
        }

        let start = self.cursor.span();
        if self.starts_with("\"\"\"") {
            self.advance_char();
            self.advance_char();
            self.advance_char();
            while !self.is_eof() {
                if self.starts_with("\"\"\"") {
                    self.advance_char();
                    self.advance_char();
                    self.advance_char();
                    return Ok(());
                }
                if self.peek_char() == Some('\\') {
                    self.advance_char();
                    self.advance_char();
                } else {
                    self.advance_char();
                }
            }
            return Err(UiError::new(
                start,
                "Unterminated multiline string literal in expression",
            ));
        }

        self.advance_char(); // opening '"'
        while let Some(ch) = self.peek_char() {
            match ch {
                '"' => {
                    self.advance_char();
                    return Ok(());
                }
                '\\' => {
                    self.advance_char();
                    self.advance_char();
                }
                '$' if self.starts_with("${") => {
                    let interp_span = self.cursor.span();
                    self.advance_char(); // '$'
                    self.advance_char(); // '{'
                    self.skip_balanced_lira_braces(interp_span, depth + 1)?;
                }
                _ => {
                    self.advance_char();
                }
            }
        }

        Err(UiError::new(
            start,
            "Unterminated string literal in expression",
        ))
    }

    fn skip_balanced_lira_braces(&mut self, open_span: Span, depth: usize) -> UiResult<()> {
        if depth > MAX_SCAN_DEPTH {
            return Err(UiError::new(
                open_span,
                "Maximum interpolation nesting depth exceeded",
            ));
        }

        let mut brace_depth = 1usize;
        while !self.is_eof() {
            if self.starts_with("//") {
                self.skip_line_comment();
                continue;
            }
            if self.starts_with("/*") {
                self.skip_block_comment()?;
                continue;
            }
            let Some(ch) = self.peek_char() else {
                break;
            };
            if ch == '"' {
                self.skip_lira_string(depth)?;
                continue;
            }
            if ch == '\'' {
                self.skip_lira_char()?;
                continue;
            }
            self.advance_char();
            if ch == '{' {
                brace_depth += 1;
            } else if ch == '}' {
                brace_depth -= 1;
                if brace_depth == 0 {
                    return Ok(());
                }
            }
        }

        Err(UiError::new(
            open_span,
            "Unterminated '${...}' interpolation inside string literal",
        ))
    }

    fn skip_lira_char(&mut self) -> UiResult<()> {
        let start = self.cursor.span();
        self.advance_char(); // opening '\''
        match self.peek_char() {
            Some('\\') => {
                self.advance_char();
                if self.advance_char() == Some('u') && self.peek_char() == Some('{') {
                    self.advance_char();
                    while let Some(c) = self.peek_char() {
                        self.advance_char();
                        if c == '}' {
                            break;
                        }
                    }
                }
            }
            Some('\n' | '\r' | '\'') | None => {
                return Err(UiError::new(start, "Invalid or unterminated char literal"));
            }
            Some(_) => {
                self.advance_char();
            }
        }
        if self.advance_char() != Some('\'') {
            return Err(UiError::new(start, "Unterminated char literal"));
        }
        Ok(())
    }
}

fn is_ident_start(ch: char) -> bool {
    ch == '_' || ch.is_alphabetic()
}

fn is_ident_continue(ch: char) -> bool {
    ch == '_' || ch.is_alphanumeric()
}

/// Strip leading newline and common leading whitespace from triple-quoted
/// multiline string content.
fn dedent_multiline(raw: &str) -> String {
    let content = raw
        .strip_prefix("\r\n")
        .or_else(|| raw.strip_prefix('\n'))
        .unwrap_or(raw);

    let mut lines: Vec<&str> = content
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect();

    if lines.len() > 1
        && lines
            .last()
            .is_some_and(|l| l.chars().all(|c| c == ' ' || c == '\t'))
    {
        lines.pop();
    }

    let min_indent = lines
        .iter()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.bytes().take_while(|&b| b == b' ' || b == b'\t').count())
        .min()
        .unwrap_or(0);

    let mut out = String::new();
    for (idx, line) in lines.iter().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        if line.len() >= min_indent
            && line.as_bytes()[..min_indent]
                .iter()
                .all(|&b| b == b' ' || b == b'\t')
        {
            out.push_str(&line[min_indent..]);
        } else {
            out.push_str(line.trim_start_matches([' ', '\t']));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    #[test]
    fn lexes_structural_tokens_and_spans() {
        let src = "import ui_kit.{Button as PrimaryButton}\nWindow {\n    title: \"Hi\"\n}";
        let tokens = tokenize(src).expect("should tokenize");
        let kinds: Vec<_> = tokens.iter().map(|t| &t.kind).collect();
        assert_eq!(
            kinds,
            vec![
                &TokenKind::Keyword(Keyword::Import),
                &TokenKind::Ident("ui_kit".to_string()),
                &TokenKind::Dot,
                &TokenKind::LBrace,
                &TokenKind::Ident("Button".to_string()),
                &TokenKind::Keyword(Keyword::As),
                &TokenKind::Ident("PrimaryButton".to_string()),
                &TokenKind::RBrace,
                &TokenKind::Ident("Window".to_string()),
                &TokenKind::LBrace,
                &TokenKind::Ident("title".to_string()),
                &TokenKind::Colon,
                &TokenKind::String("Hi".to_string()),
                &TokenKind::RBrace,
                &TokenKind::Eof,
            ]
        );
        assert_eq!(tokens[0].span, Span::new(1, 1));
        assert_eq!(tokens[8].span, Span::new(2, 1));
        assert_eq!(tokens[10].span, Span::new(3, 5));
    }

    #[test]
    fn lexes_directives_operators_and_numbers() {
        let src = "@if @else @for @when @slot @fragment @enter @exit ... <=> => -> || | ${ 42 0xff 2.75 1e-2";
        let tokens = tokenize(src).expect("should tokenize");
        let kinds: Vec<_> = tokens.iter().map(|t| &t.kind).collect();
        assert_eq!(
            kinds,
            vec![
                &TokenKind::Directive(DirectiveKind::If),
                &TokenKind::Directive(DirectiveKind::Else),
                &TokenKind::Directive(DirectiveKind::For),
                &TokenKind::Directive(DirectiveKind::When),
                &TokenKind::Directive(DirectiveKind::Slot),
                &TokenKind::Directive(DirectiveKind::Fragment),
                &TokenKind::Directive(DirectiveKind::Enter),
                &TokenKind::Directive(DirectiveKind::Exit),
                &TokenKind::DotDotDot,
                &TokenKind::TwoWay,
                &TokenKind::FatArrow,
                &TokenKind::Arrow,
                &TokenKind::PipePipe,
                &TokenKind::Pipe,
                &TokenKind::DollarLBrace,
                &TokenKind::Int(42),
                &TokenKind::Int(255),
                &TokenKind::Float(2.75),
                &TokenKind::Float(0.01),
                &TokenKind::Eof,
            ]
        );
    }

    #[test]
    fn lexes_nested_block_comments_and_doc_comments() {
        let src = "/* outer /* inner */ still outer */\n//// ignored\n/// First line\n/// Second line\ncomponent A {}";
        let tokens = tokenize(src).expect("should tokenize");
        assert_eq!(
            tokens[0],
            Token::new(
                TokenKind::DocComment("First line".to_string()),
                Span::new(3, 1)
            )
        );
        assert_eq!(
            tokens[1],
            Token::new(
                TokenKind::DocComment("Second line".to_string()),
                Span::new(4, 1)
            )
        );
        assert_eq!(tokens[2].kind, TokenKind::Keyword(Keyword::Component));
    }

    #[test]
    fn dedents_multiline_triple_quoted_strings() {
        let src =
            "Label {\n    content: \"\"\"\n        Line one\n\n        Line two\n    \"\"\"\n}";
        let tokens = tokenize(src).expect("should tokenize");
        let string_tok = tokens
            .iter()
            .find_map(|t| match &t.kind {
                TokenKind::String(s) => Some(s.as_str()),
                _ => None,
            })
            .expect("missing string token");
        assert_eq!(string_tok, "Line one\n\nLine two");
    }

    #[test]
    fn reports_lexical_errors_with_accurate_spans() {
        let err = tokenize("Window {\n    \"unterminated\n}").unwrap_err();
        assert_eq!(err.span(), Span::new(2, 5));
        assert!(err.message.contains("Unterminated string"));

        let err = tokenize("Window {\n    /* open /* nested */\n}").unwrap_err();
        assert_eq!(err.span(), Span::new(2, 5));
        assert!(err.message.contains("Unterminated block comment"));

        let err = tokenize("Window {\n    @\n}").unwrap_err();
        assert_eq!(err.span(), Span::new(2, 5));
        assert!(err.message.contains("directive name"));

        let err = tokenize("Window {\n    $bad\n}").unwrap_err();
        assert_eq!(err.span(), Span::new(2, 5));
        assert!(err.message.contains("${"));
    }
}

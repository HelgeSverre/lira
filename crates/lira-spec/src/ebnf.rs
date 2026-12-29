//! EBNF Grammar Extraction from Specification
//!
//! Parses EBNF grammar rules from the formal specification markdown.

use regex::Regex;
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use thiserror::Error;

/// Errors that can occur during EBNF extraction
#[derive(Error, Debug)]
pub enum EbnfError {
    #[error("Failed to read specification file: {0}")]
    IoError(#[from] std::io::Error),

    #[error("Failed to parse EBNF: {0}")]
    ParseError(String),

    #[error("Invalid production rule: {0}")]
    InvalidProduction(String),
}

/// A symbol in an EBNF grammar
#[derive(Debug, Clone, PartialEq)]
pub enum Symbol {
    /// Non-terminal symbol (references another production)
    NonTerminal(String),
    /// Terminal symbol (literal string)
    Terminal(String),
    /// Sequence of symbols
    Sequence(Vec<Symbol>),
    /// Choice between alternatives
    Choice(Vec<Symbol>),
    /// Optional (zero or one)
    Optional(Box<Symbol>),
    /// Repetition (zero or more)
    Repetition(Box<Symbol>),
    /// One or more repetition
    OneOrMore(Box<Symbol>),
    /// Grouping
    Group(Box<Symbol>),
    /// Exception (set difference)
    Exception(Box<Symbol>, Box<Symbol>),
}

/// A single EBNF production rule
#[derive(Debug, Clone)]
pub struct Production {
    /// Name of the production (left-hand side)
    pub name: String,
    /// Definition (right-hand side)
    pub definition: Symbol,
    /// Source location in spec (line number)
    pub line: usize,
    /// Section in the specification
    pub section: String,
}

/// Complete EBNF grammar extracted from specification
#[derive(Debug, Clone)]
pub struct EbnfGrammar {
    /// All production rules
    pub productions: HashMap<String, Production>,
    /// Order of productions (for stable iteration)
    pub order: Vec<String>,
    /// Keywords extracted from keyword productions
    pub keywords: Vec<String>,
    /// Operators extracted from operator productions
    pub operators: Vec<String>,
}

impl EbnfGrammar {
    /// Extract EBNF grammar from specification file
    pub fn from_spec<P: AsRef<Path>>(path: P) -> Result<Self, EbnfError> {
        let content = fs::read_to_string(path)?;
        Self::parse(&content)
    }

    /// Parse EBNF grammar from specification content
    pub fn parse(content: &str) -> Result<Self, EbnfError> {
        let mut productions = HashMap::new();
        let mut order = Vec::new();
        let mut keywords = Vec::new();
        let mut operators = Vec::new();
        let mut current_section = String::new();

        let section_re =
            Regex::new(r"^##+\s+(.+)$").map_err(|e| EbnfError::ParseError(e.to_string()))?;
        let new_prod_re =
            Regex::new(r"^\w+\s*=").map_err(|e| EbnfError::ParseError(e.to_string()))?;
        let production_re = Regex::new(r"^(\w+)\s*=\s*(.+?)\s*;?\s*$")
            .map_err(|e| EbnfError::ParseError(e.to_string()))?;

        let mut in_ebnf_block = false;
        let mut block_saw_content = false;
        let mut skip_block = false;
        let mut pending = String::new();
        let mut pending_line = 0usize;

        let flush_pending = |pending: &mut String,
                             pending_line: usize,
                             current_section: &str,
                             productions: &mut HashMap<String, Production>,
                             order: &mut Vec<String>,
                             keywords: &mut Vec<String>,
                             operators: &mut Vec<String>|
         -> Result<(), EbnfError> {
            let stmt = pending.trim();
            if stmt.is_empty() {
                pending.clear();
                return Ok(());
            }

            if let Some(caps) = production_re.captures(stmt) {
                if let (Some(name_m), Some(def_m)) = (caps.get(1), caps.get(2)) {
                    let name = name_m.as_str().to_string();
                    let definition_str = def_m.as_str();
                    let definition = Self::parse_definition(definition_str)?;

                    if name.ends_with("_keyword") || name == "keyword" {
                        Self::extract_terminals(&definition, keywords);
                    }
                    if name.ends_with("_op") || name == "operator" {
                        Self::extract_terminals(&definition, operators);
                    }

                    let production = Production {
                        name: name.clone(),
                        definition,
                        line: pending_line,
                        section: current_section.to_string(),
                    };

                    if !productions.contains_key(&name) {
                        order.push(name.clone());
                    }
                    productions.insert(name, production);
                }
            }

            pending.clear();
            Ok(())
        };

        for (line_idx, line) in content.lines().enumerate() {
            let trimmed = line.trim();

            if !in_ebnf_block {
                if let Some(caps) = section_re.captures(trimmed) {
                    if let Some(m) = caps.get(1) {
                        current_section = m.as_str().trim().to_string();
                    }
                } else if trimmed == "```ebnf" {
                    in_ebnf_block = true;
                    block_saw_content = false;
                    skip_block = false;
                    pending.clear();
                }
                continue;
            }

            if trimmed.starts_with("```") {
                if !skip_block {
                    flush_pending(
                        &mut pending,
                        pending_line,
                        &current_section,
                        &mut productions,
                        &mut order,
                        &mut keywords,
                        &mut operators,
                    )?;
                }
                in_ebnf_block = false;
                pending.clear();
                continue;
            }

            if trimmed.is_empty() {
                continue;
            }

            // Skip the EBNF metalanguage definition block in Section 1 (Notation).
            if !block_saw_content {
                block_saw_content = true;
                if trimmed == "(* EBNF Notation *)" {
                    skip_block = true;
                    continue;
                }
            }

            if skip_block || trimmed.starts_with("(*") {
                continue;
            }

            // If a new production starts while an unterminated one is buffered,
            // flush the previous production first.
            if !pending.is_empty() && new_prod_re.is_match(trimmed) {
                flush_pending(
                    &mut pending,
                    pending_line,
                    &current_section,
                    &mut productions,
                    &mut order,
                    &mut keywords,
                    &mut operators,
                )?;
            }

            if pending.is_empty() {
                pending_line = line_idx + 1;
            } else {
                pending.push(' ');
            }
            pending.push_str(trimmed);

            if trimmed.ends_with(';') {
                flush_pending(
                    &mut pending,
                    pending_line,
                    &current_section,
                    &mut productions,
                    &mut order,
                    &mut keywords,
                    &mut operators,
                )?;
            }
        }

        Ok(EbnfGrammar {
            productions,
            order,
            keywords,
            operators,
        })
    }

    /// Parse a production definition into a Symbol tree
    fn parse_definition(def: &str) -> Result<Symbol, EbnfError> {
        let def = def.trim();

        // Handle choice (|) at top level (respecting quotes and grouping)
        let alternatives: Vec<&str> = Self::split_at_top_level(def, '|');
        if alternatives.len() > 1 {
            let symbols: Result<Vec<Symbol>, _> = alternatives
                .into_iter()
                .map(|alt| Self::parse_definition(alt.trim()))
                .collect();
            return Ok(Symbol::Choice(symbols?));
        }

        // Handle sequence (space-separated)
        let parts = Self::split_sequence(def);
        if parts.len() > 1 {
            let symbols: Result<Vec<Symbol>, _> = parts
                .into_iter()
                .map(|p| Self::parse_definition(p.trim()))
                .collect();
            return Ok(Symbol::Sequence(symbols?));
        }

        // Handle single element
        let def = def.trim();

        // Optional: [ ... ]
        if def.starts_with('[') && def.ends_with(']') {
            let inner = &def[1..def.len() - 1];
            return Ok(Symbol::Optional(Box::new(Self::parse_definition(inner)?)));
        }

        // Repetition: { ... }
        if def.starts_with('{') && def.ends_with('}') {
            let inner = &def[1..def.len() - 1];
            return Ok(Symbol::Repetition(Box::new(Self::parse_definition(inner)?)));
        }

        // Grouping: ( ... )
        if def.starts_with('(') && def.ends_with(')') {
            let inner = &def[1..def.len() - 1];
            return Ok(Symbol::Group(Box::new(Self::parse_definition(inner)?)));
        }

        // Terminal: "..." or '...'
        if (def.starts_with('"') && def.ends_with('"'))
            || (def.starts_with('\'') && def.ends_with('\''))
        {
            let inner = &def[1..def.len() - 1];
            return Ok(Symbol::Terminal(inner.to_string()));
        }

        // Non-terminal: identifier
        if def.chars().all(|c| c.is_alphanumeric() || c == '_') {
            return Ok(Symbol::NonTerminal(def.to_string()));
        }

        // Fallback: treat as terminal
        Ok(Symbol::Terminal(def.to_string()))
    }

    /// Split at top-level occurrences of a character
    fn split_at_top_level(s: &str, delim: char) -> Vec<&str> {
        let mut parts = Vec::new();
        let mut start = 0;
        let mut depth = 0usize;
        let mut in_single = false;
        let mut in_double = false;
        let mut escaped = false;

        for (i, c) in s.char_indices() {
            if escaped {
                escaped = false;
                continue;
            }
            if c == '\\' && (in_single || in_double) {
                escaped = true;
                continue;
            }
            match c {
                '\'' if !in_double => in_single = !in_single,
                '"' if !in_single => in_double = !in_double,
                '(' | '[' | '{' if !in_single && !in_double => depth += 1,
                ')' | ']' | '}' if !in_single && !in_double => depth = depth.saturating_sub(1),
                c if c == delim && depth == 0 && !in_single && !in_double => {
                    parts.push(&s[start..i]);
                    start = i + c.len_utf8();
                }
                _ => {}
            }
        }
        parts.push(&s[start..]);
        parts
    }

    /// Split a sequence (space-separated, respecting grouping)
    fn split_sequence(s: &str) -> Vec<&str> {
        let mut parts = Vec::new();
        let mut start = 0;
        let mut depth = 0usize;
        let mut in_single = false;
        let mut in_double = false;
        let mut escaped = false;
        let mut last_was_space = true;

        for (i, c) in s.char_indices() {
            if escaped {
                escaped = false;
                last_was_space = false;
                continue;
            }
            if c == '\\' && (in_single || in_double) {
                escaped = true;
                last_was_space = false;
                continue;
            }
            match c {
                '\'' if !in_double => in_single = !in_single,
                '"' if !in_single => in_double = !in_double,
                '(' | '[' | '{' if !in_single && !in_double => depth += 1,
                ')' | ']' | '}' if !in_single && !in_double => depth = depth.saturating_sub(1),
                ' ' | '\t' if depth == 0 && !in_single && !in_double => {
                    if !last_was_space && start < i {
                        parts.push(&s[start..i]);
                    }
                    start = i + 1;
                    last_was_space = true;
                    continue;
                }
                ',' if depth == 0 && !in_single && !in_double => {
                    // Skip commas in sequences
                    if !last_was_space && start < i {
                        parts.push(&s[start..i]);
                    }
                    start = i + 1;
                    last_was_space = true;
                    continue;
                }
                _ => {}
            }
            last_was_space = false;
        }

        if start < s.len() {
            let remaining = s[start..].trim();
            if !remaining.is_empty() {
                parts.push(remaining);
            }
        }

        parts
    }

    /// Extract terminal symbols from a definition
    fn extract_terminals(symbol: &Symbol, terminals: &mut Vec<String>) {
        match symbol {
            Symbol::Terminal(t) => {
                if !terminals.contains(t) {
                    terminals.push(t.clone());
                }
            }
            Symbol::Sequence(syms) | Symbol::Choice(syms) => {
                for s in syms {
                    Self::extract_terminals(s, terminals);
                }
            }
            Symbol::Optional(s)
            | Symbol::Repetition(s)
            | Symbol::OneOrMore(s)
            | Symbol::Group(s) => {
                Self::extract_terminals(s, terminals);
            }
            Symbol::Exception(a, _) => {
                Self::extract_terminals(a, terminals);
            }
            Symbol::NonTerminal(_) => {}
        }
    }

    /// Get a production by name
    pub fn get(&self, name: &str) -> Option<&Production> {
        self.productions.get(name)
    }

    /// Iterate over all productions in definition order
    pub fn iter(&self) -> impl Iterator<Item = &Production> {
        self.order
            .iter()
            .filter_map(|name| self.productions.get(name))
    }

    /// Count of productions
    pub fn len(&self) -> usize {
        self.productions.len()
    }

    /// Check if grammar is empty
    pub fn is_empty(&self) -> bool {
        self.productions.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_terminal() {
        let def = EbnfGrammar::parse_definition("\"let\"").unwrap();
        assert_eq!(def, Symbol::Terminal("let".to_string()));
    }

    #[test]
    fn test_parse_non_terminal() {
        let def = EbnfGrammar::parse_definition("expression").unwrap();
        assert_eq!(def, Symbol::NonTerminal("expression".to_string()));
    }

    #[test]
    fn test_parse_optional() {
        let def = EbnfGrammar::parse_definition("[ expression ]").unwrap();
        assert!(matches!(def, Symbol::Optional(_)));
    }

    #[test]
    fn test_parse_choice() {
        let def = EbnfGrammar::parse_definition("\"let\" | \"var\"").unwrap();
        assert!(matches!(def, Symbol::Choice(_)));
    }

    #[test]
    fn test_parse_sequence() {
        let def = EbnfGrammar::parse_definition("\"let\" identifier").unwrap();
        assert!(matches!(def, Symbol::Sequence(_)));
    }

    #[test]
    fn test_parse_multiline_production_and_sections() {
        let spec = r#"
## 1. Notation

```ebnf
(* EBNF Notation *)
definition = symbol , "=" , expression , ";" ;
```

## 2.5 Keywords

```ebnf
declaration_keyword = "let" | "extern"
                    | "enum" | "pub" ;
```

## 2.7 Operators

```ebnf
bitwise_op = "&" | "|" | "^" ;
assignment_op = "=" | "+="
              | "|=" | "&=" ;
```
"#;
        let grammar = EbnfGrammar::parse(spec).unwrap();

        // Meta-notation block is skipped
        assert!(!grammar.productions.contains_key("definition"));

        // Multi-line keyword production preserves continuation lines
        for kw in ["let", "extern", "enum", "pub"] {
            assert!(
                grammar.keywords.iter().any(|k| k == kw),
                "missing keyword '{}'",
                kw
            );
        }

        // Quoted pipe operators and continuation lines are parsed properly
        for op in ["&", "|", "^", "=", "+=", "|=", "&="] {
            assert!(
                grammar.operators.iter().any(|o| o == op),
                "missing operator '{}'",
                op
            );
        }

        // Section headers are tracked accurately per production
        assert_eq!(
            grammar.get("declaration_keyword").unwrap().section,
            "2.5 Keywords"
        );
        assert_eq!(grammar.get("bitwise_op").unwrap().section, "2.7 Operators");
    }
}

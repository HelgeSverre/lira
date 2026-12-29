//! Tree-sitter Grammar Comparison
//!
//! Compares the formal EBNF specification against the tree-sitter grammar
//! to ensure they remain in sync.

use crate::ebnf::EbnfGrammar;
use regex::Regex;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use thiserror::Error;

/// Errors that can occur during tree-sitter grammar parsing
#[derive(Error, Debug)]
pub enum TreeSitterError {
    #[error("Failed to read grammar file: {0}")]
    IoError(#[from] std::io::Error),

    #[error("Failed to parse grammar: {0}")]
    ParseError(String),
}

/// A rule extracted from tree-sitter grammar.js
#[derive(Debug, Clone)]
pub struct TreeSitterRule {
    /// Rule name
    pub name: String,
    /// Whether it's a hidden rule (starts with _)
    pub is_hidden: bool,
    /// Rule definition (as raw string for now)
    pub definition: String,
    /// Keywords found in the rule
    pub keywords: Vec<String>,
    /// Operators found in the rule
    pub operators: Vec<String>,
    /// References to other rules
    pub references: Vec<String>,
}

/// Tree-sitter grammar extracted from grammar.js
#[derive(Debug, Clone)]
pub struct TreeSitterGrammar {
    /// All rules
    pub rules: HashMap<String, TreeSitterRule>,
    /// Order of rules (for stable iteration)
    pub order: Vec<String>,
    /// Precedence constants
    pub precedences: HashMap<String, i32>,
    /// Conflicts defined
    pub conflicts: Vec<Vec<String>>,
    /// Keywords extracted
    pub keywords: HashSet<String>,
    /// Operators extracted
    pub operators: HashSet<String>,
}

impl TreeSitterGrammar {
    /// Parse tree-sitter grammar from grammar.js file
    pub fn from_file<P: AsRef<Path>>(path: P) -> Result<Self, TreeSitterError> {
        let content = fs::read_to_string(path)?;
        Self::parse(&content)
    }

    /// Parse tree-sitter grammar from content
    pub fn parse(content: &str) -> Result<Self, TreeSitterError> {
        let mut rules = HashMap::new();
        let mut order = Vec::new();
        let mut precedences = HashMap::new();
        let mut conflicts = Vec::new();
        let mut keywords = HashSet::new();
        let mut operators = HashSet::new();

        // Extract PREC constants
        if let Some(prec_block) = Self::extract_block(content, "const PREC = {", "}") {
            if let Ok(prec_re) = Regex::new(r"(\w+):\s*(\d+)") {
                for caps in prec_re.captures_iter(&prec_block) {
                    if let (Some(name_m), Some(val_m)) = (caps.get(1), caps.get(2)) {
                        let name = name_m.as_str().to_string();
                        let value: i32 = val_m.as_str().parse().unwrap_or(0);
                        precedences.insert(name, value);
                    }
                }
            }
        }

        // Extract conflicts
        if let Some(conflicts_block) = Self::extract_block(content, "conflicts: $ => [", "]") {
            if let Ok(conflict_re) = Regex::new(r"\[([^\]]+)\]") {
                for caps in conflict_re.captures_iter(&conflicts_block) {
                    if let Some(inner) = caps.get(1) {
                        let items: Vec<String> = inner
                            .as_str()
                            .split(',')
                            .map(|s| s.trim().trim_start_matches("$.").to_string())
                            .filter(|s| !s.is_empty())
                            .collect();
                        if !items.is_empty() {
                            conflicts.push(items);
                        }
                    }
                }
            }
        }

        // Extract rules from rules: { ... }
        if let Some(rules_block) = Self::extract_rules_block(content) {
            let rule_re = Regex::new(r"(?m)^\s*(\w+):\s*\$\s*=>")
                .map_err(|e| TreeSitterError::ParseError(e.to_string()))?;
            let ref_re = Regex::new(r"\$\.(_?\w+)")
                .map_err(|e| TreeSitterError::ParseError(e.to_string()))?;
            for caps in rule_re.captures_iter(&rules_block) {
                let Some(name_m) = caps.get(1) else {
                    continue;
                };
                let Some(full_m) = caps.get(0) else {
                    continue;
                };
                let name = name_m.as_str().to_string();

                // Find the definition - look for the next rule or end
                let def_start = full_m.end();
                let def_end = Self::find_rule_end(&rules_block[def_start..]);
                let definition = rules_block[def_start..def_start + def_end]
                    .trim()
                    .to_string();

                let (rule_keywords, rule_operators) = Self::extract_rule_literals(&definition);

                let references: Vec<String> = ref_re
                    .captures_iter(&definition)
                    .filter_map(|c| c.get(1).map(|m| m.as_str().to_string()))
                    .collect();

                for kw in &rule_keywords {
                    keywords.insert(kw.clone());
                }
                for op in &rule_operators {
                    operators.insert(op.clone());
                }

                let is_hidden = name.starts_with('_');

                let rule = TreeSitterRule {
                    name: name.clone(),
                    is_hidden,
                    definition,
                    keywords: rule_keywords,
                    operators: rule_operators,
                    references,
                };

                if !rules.contains_key(&name) {
                    order.push(name.clone());
                }
                rules.insert(name, rule);
            }
        }

        Ok(TreeSitterGrammar {
            rules,
            order,
            precedences,
            conflicts,
            keywords,
            operators,
        })
    }

    /// Extract a block between start and end markers
    fn extract_block(content: &str, start: &str, _end: &str) -> Option<String> {
        let start_idx = content.find(start)?;
        let search_start = start_idx + start.len();
        let mut depth = 1;
        let mut end_idx = search_start;

        for (i, c) in content[search_start..].char_indices() {
            match c {
                '{' | '[' | '(' => depth += 1,
                '}' | ']' | ')' => {
                    depth -= 1;
                    if depth == 0 {
                        end_idx = search_start + i;
                        break;
                    }
                }
                _ => {}
            }
        }

        Some(content[search_start..end_idx].to_string())
    }

    /// Skip a JS quoted string starting at `start` (pointing at opening quote `quote`),
    /// returning the byte index right after the closing quote and the unescaped contents.
    fn scan_js_string(bytes: &[u8], start: usize, quote: u8) -> (usize, String) {
        let mut i = start + 1;
        let mut value = Vec::new();
        while i < bytes.len() {
            let b = bytes[i];
            if b == b'\\' && i + 1 < bytes.len() {
                value.push(bytes[i + 1]);
                i += 2;
                continue;
            }
            if b == quote {
                return (i + 1, String::from_utf8_lossy(&value).into_owned());
            }
            value.push(b);
            i += 1;
        }
        (bytes.len(), String::from_utf8_lossy(&value).into_owned())
    }

    /// Skip a JS regex literal starting at `start` (pointing at opening `/`),
    /// respecting escapes and `[...]` character classes, returning the index after closing `/flags`.
    fn skip_js_regex(bytes: &[u8], start: usize) -> usize {
        let mut i = start + 1;
        let mut in_class = false;
        while i < bytes.len() {
            match bytes[i] {
                b'\\' if i + 1 < bytes.len() => i += 2,
                b'[' => {
                    in_class = true;
                    i += 1;
                }
                b']' if in_class => {
                    in_class = false;
                    i += 1;
                }
                b'/' if !in_class => {
                    i += 1;
                    while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
                        i += 1;
                    }
                    return i;
                }
                b'\n' => return i,
                _ => i += 1,
            }
        }
        bytes.len()
    }

    /// Skip a JS line or block comment starting at `start`, returning the next index if skipped.
    fn skip_js_comment(bytes: &[u8], start: usize) -> Option<usize> {
        if start + 1 >= bytes.len() || bytes[start] != b'/' {
            return None;
        }
        match bytes[start + 1] {
            b'/' => {
                let mut i = start + 2;
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
                Some(i)
            }
            b'*' => {
                let mut i = start + 2;
                while i + 1 < bytes.len() {
                    if bytes[i] == b'*' && bytes[i + 1] == b'/' {
                        return Some(i + 2);
                    }
                    i += 1;
                }
                Some(bytes.len())
            }
            _ => None,
        }
    }

    /// Extract keyword and operator string literals from a tree-sitter rule definition.
    ///
    /// Ignores comments, regex literals, AST field names in `field('name', ...)`,
    /// and bare wildcard `'_'` delimiters.
    fn extract_rule_literals(definition: &str) -> (Vec<String>, Vec<String>) {
        let bytes = definition.as_bytes();
        let mut keywords = Vec::new();
        let mut operators = Vec::new();
        let mut i = 0;

        while i < bytes.len() {
            if let Some(next) = Self::skip_js_comment(bytes, i) {
                i = next;
                continue;
            }

            let b = bytes[i];
            if b == b'/' {
                i = Self::skip_js_regex(bytes, i);
                continue;
            }

            // Skip field('name', ...) first argument so AST field names are not
            // misclassified as language keywords.
            if b.is_ascii_alphabetic() || b == b'_' {
                let ident_start = i;
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                let ident = &definition[ident_start..i];
                if ident == "field" {
                    let mut j = i;
                    while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    if j < bytes.len() && bytes[j] == b'(' {
                        j += 1;
                        while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                            j += 1;
                        }
                        if j < bytes.len() && (bytes[j] == b'\'' || bytes[j] == b'"') {
                            let (after_field_name, _) = Self::scan_js_string(bytes, j, bytes[j]);
                            i = after_field_name;
                        }
                    }
                }
                continue;
            }

            if b == b'\'' || b == b'"' {
                let (next, lit) = Self::scan_js_string(bytes, i, b);
                i = next;

                // Tree-sitter grammar keywords are identifier-shaped literals
                // starting with an ASCII letter (excluding bare `_` wildcard).
                if lit
                    .bytes()
                    .next()
                    .is_some_and(|first| first.is_ascii_alphabetic())
                    && lit
                        .bytes()
                        .all(|ch| ch.is_ascii_alphanumeric() || ch == b'_')
                {
                    keywords.push(lit);
                } else if !lit.is_empty()
                    && lit.chars().all(|ch| "+-*/%&|^~!<>=.,:;?@#".contains(ch))
                {
                    operators.push(lit);
                }
                continue;
            }

            i += 1;
        }

        (keywords, operators)
    }

    /// Extract the rules block from grammar.js
    fn extract_rules_block(content: &str) -> Option<String> {
        let start = content.find("rules: {")?;
        let search_start = start + "rules: {".len();
        let bytes = content.as_bytes();
        let mut depth = 1usize;
        let mut i = search_start;

        while i < bytes.len() {
            if let Some(next) = Self::skip_js_comment(bytes, i) {
                i = next;
                continue;
            }
            match bytes[i] {
                b'\'' | b'"' => {
                    let (next, _) = Self::scan_js_string(bytes, i, bytes[i]);
                    i = next;
                }
                b'/' => {
                    i = Self::skip_js_regex(bytes, i);
                }
                b'{' => {
                    depth += 1;
                    i += 1;
                }
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(content[search_start..i].to_string());
                    }
                    i += 1;
                }
                _ => i += 1,
            }
        }

        Some(content[search_start..].to_string())
    }

    /// Find where a rule definition ends
    fn find_rule_end(content: &str) -> usize {
        let bytes = content.as_bytes();
        let mut depth = 0usize;
        let mut i = 0;

        while i < bytes.len() {
            if let Some(next) = Self::skip_js_comment(bytes, i) {
                i = next;
                continue;
            }
            match bytes[i] {
                b'\'' | b'"' => {
                    let (next, _) = Self::scan_js_string(bytes, i, bytes[i]);
                    i = next;
                }
                b'/' => {
                    i = Self::skip_js_regex(bytes, i);
                }
                b'(' | b'[' | b'{' => {
                    depth += 1;
                    i += 1;
                }
                b')' | b']' | b'}' => {
                    if depth == 0 {
                        return i;
                    }
                    depth -= 1;
                    i += 1;
                }
                b',' if depth == 0 => return i,
                _ => i += 1,
            }
        }

        content.len()
    }

    /// Get a rule by name
    pub fn get(&self, name: &str) -> Option<&TreeSitterRule> {
        self.rules.get(name)
    }

    /// Iterate over all rules in definition order
    pub fn iter(&self) -> impl Iterator<Item = &TreeSitterRule> {
        self.order.iter().filter_map(|name| self.rules.get(name))
    }

    /// Count of rules
    pub fn len(&self) -> usize {
        self.rules.len()
    }

    /// Check if grammar is empty
    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }
}

/// Result of comparing EBNF and tree-sitter grammars
#[derive(Debug)]
pub struct GrammarComparison {
    /// Productions in EBNF but not in tree-sitter
    pub missing_in_treesitter: Vec<String>,
    /// Rules in tree-sitter but not in EBNF
    pub missing_in_ebnf: Vec<String>,
    /// Rules present in both (matched)
    pub matched: Vec<String>,
    /// Keywords in EBNF but not in tree-sitter
    pub missing_keywords_in_ts: Vec<String>,
    /// Keywords in tree-sitter but not in EBNF
    pub missing_keywords_in_ebnf: Vec<String>,
    /// Operators in EBNF but not in tree-sitter
    pub missing_operators_in_ts: Vec<String>,
    /// Operators in tree-sitter but not in EBNF
    pub missing_operators_in_ebnf: Vec<String>,
}

impl GrammarComparison {
    /// Check if grammars are in sync
    pub fn is_in_sync(&self) -> bool {
        self.missing_in_treesitter.is_empty()
            && self.missing_in_ebnf.is_empty()
            && self.missing_keywords_in_ts.is_empty()
            && self.missing_keywords_in_ebnf.is_empty()
    }

    /// Get sync percentage (matched / total unique rules)
    pub fn sync_percentage(&self) -> f64 {
        let total =
            self.matched.len() + self.missing_in_treesitter.len() + self.missing_in_ebnf.len();
        if total == 0 {
            100.0
        } else {
            (self.matched.len() as f64 / total as f64) * 100.0
        }
    }
}

/// Compare EBNF grammar with tree-sitter grammar
pub fn compare_grammars(ebnf: &EbnfGrammar, ts: &TreeSitterGrammar) -> GrammarComparison {
    let ebnf_names: HashSet<_> = ebnf.productions.keys().cloned().collect();
    let ts_names: HashSet<_> = ts
        .rules
        .keys()
        .filter(|n| !n.starts_with('_')) // Exclude hidden rules
        .cloned()
        .collect();

    // Normalize names for comparison (snake_case vs camelCase, etc.)
    let normalize = |s: &str| s.to_lowercase().replace('-', "_");

    let ebnf_normalized: HashMap<String, String> = ebnf_names
        .iter()
        .map(|n| (normalize(n), n.clone()))
        .collect();

    let ts_normalized: HashMap<String, String> =
        ts_names.iter().map(|n| (normalize(n), n.clone())).collect();

    let mut missing_in_treesitter = Vec::new();
    let mut missing_in_ebnf = Vec::new();
    let mut matched = Vec::new();

    // Find EBNF productions missing in tree-sitter
    for (norm, orig) in &ebnf_normalized {
        if ts_normalized.contains_key(norm) {
            matched.push(orig.clone());
        } else {
            missing_in_treesitter.push(orig.clone());
        }
    }

    // Find tree-sitter rules missing in EBNF
    for (norm, orig) in &ts_normalized {
        if !ebnf_normalized.contains_key(norm) {
            missing_in_ebnf.push(orig.clone());
        }
    }

    // Compare keywords
    let ebnf_keywords: HashSet<_> = ebnf.keywords.iter().cloned().collect();
    let ts_keywords: HashSet<_> = ts.keywords.iter().cloned().collect();

    let missing_keywords_in_ts: Vec<_> = ebnf_keywords.difference(&ts_keywords).cloned().collect();
    let missing_keywords_in_ebnf: Vec<_> =
        ts_keywords.difference(&ebnf_keywords).cloned().collect();

    // Compare operators
    let ebnf_operators: HashSet<_> = ebnf.operators.iter().cloned().collect();
    let ts_operators: HashSet<_> = ts.operators.iter().cloned().collect();

    let missing_operators_in_ts: Vec<_> =
        ebnf_operators.difference(&ts_operators).cloned().collect();
    let missing_operators_in_ebnf: Vec<_> =
        ts_operators.difference(&ebnf_operators).cloned().collect();

    // Sort for consistent output
    let mut result = GrammarComparison {
        missing_in_treesitter,
        missing_in_ebnf,
        matched,
        missing_keywords_in_ts,
        missing_keywords_in_ebnf,
        missing_operators_in_ts,
        missing_operators_in_ebnf,
    };

    result.missing_in_treesitter.sort();
    result.missing_in_ebnf.sort();
    result.matched.sort();
    result.missing_keywords_in_ts.sort();
    result.missing_keywords_in_ebnf.sort();
    result.missing_operators_in_ts.sort();
    result.missing_operators_in_ebnf.sort();

    result
}

/// Generate a comparison report
pub fn generate_report(comparison: &GrammarComparison) -> String {
    let mut report = String::new();

    report.push_str(&format!(
        "Grammar Comparison Report\n{}\n\n",
        "=".repeat(60)
    ));

    report.push_str(&format!(
        "Sync Status: {:.1}% ({} matched, {} total unique rules)\n\n",
        comparison.sync_percentage(),
        comparison.matched.len(),
        comparison.matched.len()
            + comparison.missing_in_treesitter.len()
            + comparison.missing_in_ebnf.len()
    ));

    if !comparison.missing_in_treesitter.is_empty() {
        report.push_str(&format!(
            "Productions in EBNF but missing in tree-sitter ({}):\n",
            comparison.missing_in_treesitter.len()
        ));
        for name in &comparison.missing_in_treesitter {
            report.push_str(&format!("  - {}\n", name));
        }
        report.push('\n');
    }

    if !comparison.missing_in_ebnf.is_empty() {
        report.push_str(&format!(
            "Rules in tree-sitter but missing in EBNF ({}):\n",
            comparison.missing_in_ebnf.len()
        ));
        for name in &comparison.missing_in_ebnf {
            report.push_str(&format!("  - {}\n", name));
        }
        report.push('\n');
    }

    if !comparison.missing_keywords_in_ts.is_empty() {
        report.push_str(&format!(
            "Keywords in EBNF but missing in tree-sitter ({}):\n",
            comparison.missing_keywords_in_ts.len()
        ));
        for kw in &comparison.missing_keywords_in_ts {
            report.push_str(&format!("  - {}\n", kw));
        }
        report.push('\n');
    }

    if !comparison.missing_keywords_in_ebnf.is_empty() {
        report.push_str(&format!(
            "Keywords in tree-sitter but missing in EBNF ({}):\n",
            comparison.missing_keywords_in_ebnf.len()
        ));
        for kw in &comparison.missing_keywords_in_ebnf {
            report.push_str(&format!("  - {}\n", kw));
        }
        report.push('\n');
    }

    if comparison.is_in_sync() {
        report.push_str("Grammars are in sync!\n");
    }

    report
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_grammar() {
        let content = r#"
const PREC = {
  ADD: 1,
  MUL: 2,
};

module.exports = grammar({
  name: 'test',
  rules: {
    source_file: $ => repeat($._item),
    _item: $ => choice($.decl, $.stmt),
    decl: $ => seq('let', $.identifier),
    identifier: $ => /[a-z]+/,
  },
});
"#;
        let grammar = TreeSitterGrammar::parse(content).unwrap();
        assert_eq!(grammar.rules.len(), 4);
        assert!(grammar.rules.contains_key("source_file"));
        assert!(grammar.rules.contains_key("_item"));
        assert!(grammar.rules.get("_item").unwrap().is_hidden);
        assert_eq!(grammar.precedences.get("ADD"), Some(&1));
        assert_eq!(grammar.precedences.get("MUL"), Some(&2));
    }

    #[test]
    fn test_extract_keywords() {
        let content = r#"
module.exports = grammar({
  name: 'test',
  rules: {
    stmt: $ => choice('let', 'var', 'const'),
  },
});
"#;
        let grammar = TreeSitterGrammar::parse(content).unwrap();
        assert!(grammar.keywords.contains("let"));
        assert!(grammar.keywords.contains("var"));
        assert!(grammar.keywords.contains("const"));
    }

    #[test]
    fn test_field_names_not_extracted_as_keywords() {
        let content = r#"
module.exports = grammar({
  name: 'test',
  rules: {
    // 'comment_word' should never be treated as a keyword
    extern_function_declaration: $ => seq(
      optional($.visibility),
      'extern',
      optional(field('symbol', $.string_literal)),
      'fn',
      field('name', $.identifier),
      field('parameters', $.parameters),
      optional(seq('->', field('return_type', $._type))),
      optional(';'),
    ),
    wildcard_pattern: $ => '_',
    char_literal: $ => seq("'", choice(/[^'\\]/, $.escape_sequence), "'"),
    boolean_literal: $ => choice('true', 'false'),
  },
});
"#;
        let grammar = TreeSitterGrammar::parse(content).unwrap();

        // Real keywords are extracted (including after char_literal with "'")
        assert!(grammar.keywords.contains("extern"));
        assert!(grammar.keywords.contains("fn"));
        assert!(grammar.keywords.contains("true"));
        assert!(grammar.keywords.contains("false"));

        // AST field names, comments, and wildcard `_` are NOT extracted as keywords
        for non_keyword in [
            "symbol",
            "name",
            "parameters",
            "return_type",
            "comment_word",
            "_",
        ] {
            assert!(
                !grammar.keywords.contains(non_keyword),
                "unexpectedly extracted '{}' as a keyword",
                non_keyword
            );
        }

        // All four rules parsed cleanly despite "'" inside char_literal
        assert_eq!(grammar.rules.len(), 4);
        assert!(grammar.rules.contains_key("extern_function_declaration"));
        assert!(grammar.rules.contains_key("boolean_literal"));
    }

    #[test]
    fn test_compare_grammars() {
        use std::collections::HashMap;

        let mut ebnf_prods = HashMap::new();
        ebnf_prods.insert(
            "expression".to_string(),
            crate::ebnf::Production {
                name: "expression".to_string(),
                definition: crate::ebnf::Symbol::Terminal("x".to_string()),
                line: 0,
                section: String::new(),
            },
        );
        ebnf_prods.insert(
            "statement".to_string(),
            crate::ebnf::Production {
                name: "statement".to_string(),
                definition: crate::ebnf::Symbol::Terminal("s".to_string()),
                line: 0,
                section: String::new(),
            },
        );

        let ebnf = EbnfGrammar {
            productions: ebnf_prods,
            order: vec!["expression".to_string(), "statement".to_string()],
            keywords: vec!["let".to_string()],
            operators: vec!["+".to_string()],
        };

        let mut ts_rules = HashMap::new();
        ts_rules.insert(
            "expression".to_string(),
            TreeSitterRule {
                name: "expression".to_string(),
                is_hidden: false,
                definition: String::new(),
                keywords: vec![],
                operators: vec![],
                references: vec![],
            },
        );
        ts_rules.insert(
            "block".to_string(),
            TreeSitterRule {
                name: "block".to_string(),
                is_hidden: false,
                definition: String::new(),
                keywords: vec![],
                operators: vec![],
                references: vec![],
            },
        );

        let ts = TreeSitterGrammar {
            rules: ts_rules,
            order: vec!["expression".to_string(), "block".to_string()],
            precedences: HashMap::new(),
            conflicts: vec![],
            keywords: HashSet::from(["let".to_string(), "var".to_string()]),
            operators: HashSet::from(["+".to_string()]),
        };

        let comparison = compare_grammars(&ebnf, &ts);
        assert!(comparison
            .missing_in_treesitter
            .contains(&"statement".to_string()));
        assert!(comparison.missing_in_ebnf.contains(&"block".to_string()));
        assert!(comparison.matched.contains(&"expression".to_string()));
    }
}

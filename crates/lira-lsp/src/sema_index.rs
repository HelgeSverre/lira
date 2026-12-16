//! Cursor-to-AST-node resolution for sema-powered LSP features.
//!
//! AST spans in Lira are **start-only points** (a `line`/`column`), and every
//! infix/postfix expression inherits its leftmost child's span. A naive
//! "largest span <= cursor" scan therefore cannot distinguish a `FieldAccess`
//! node from the `object` it shares a span with. Instead we descend the tree
//! structurally: children are visited first (deepest wins), and a node's extent
//! is computed from its own start span plus its children's extents and the
//! source text for leaf tokens.

use crate::ast_visitor::{walk_expression, walk_statement, AstVisitor};
use lirac::ast::{Expression, ExpressionKind, PatternKind, Program, Statement, StatementKind};

/// A 1-indexed source position, matching the convention of AST spans.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cursor {
    pub line: usize,
    pub column: usize,
}

impl Cursor {
    /// Convert a 0-indexed LSP position into a 1-indexed cursor.
    pub fn from_lsp(line: u32, character: u32) -> Self {
        Self {
            line: line as usize + 1,
            column: character as usize + 1,
        }
    }
}

/// A point in the source, used as an extent boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Point {
    line: usize,
    column: usize,
}

impl Point {
    fn from_cursor(c: Cursor) -> Self {
        Self {
            line: c.line,
            column: c.column,
        }
    }
}

/// The half-open `[start, end)` extent of an expression in the source.
#[derive(Debug, Clone, Copy)]
struct Extent {
    start: Point,
    end: Point,
}

impl Extent {
    fn contains(&self, p: Point) -> bool {
        p >= self.start && p < self.end
    }
}

/// A variable binding introduced by a `let`/`var` declaration, resolved at the
/// cursor. `name` is the bound identifier; `init` is the initializer expression
/// whose inferred type is the binding's type (for simple, non-destructuring
/// bindings).
pub struct BindingAtCursor<'a> {
    pub name: String,
    pub init: Option<&'a Expression>,
}

/// If the cursor sits on a simple variable binding in a `let`/`var`
/// declaration, return it. This complements [`expr_at`], which only resolves
/// *uses* of identifiers, not their declarations.
pub fn binding_at<'a>(
    program: &'a Program,
    source: &str,
    cursor: Cursor,
) -> Option<BindingAtCursor<'a>> {
    let lines: Vec<&str> = source.lines().collect();
    let word = word_at(&lines, cursor)?;
    let mut finder = BindingFinder {
        cursor,
        word: &word,
        found: None,
    };
    finder.visit_program(program);
    finder.found
}

struct BindingFinder<'ast, 'w> {
    cursor: Cursor,
    word: &'w str,
    found: Option<BindingAtCursor<'ast>>,
}

impl<'ast> AstVisitor<'ast> for BindingFinder<'ast, '_> {
    fn visit_statement(&mut self, stmt: &'ast Statement) {
        if self.found.is_some() {
            return;
        }
        if let StatementKind::VarDecl {
            pattern,
            initializer,
            ..
        } = &stmt.kind
        {
            if let PatternKind::Variable(name) = &pattern.kind {
                if name == self.word && self.cursor.line == pattern.span.line {
                    self.found = Some(BindingAtCursor {
                        name: name.clone(),
                        init: initializer.as_ref(),
                    });
                    return;
                }
            }
        }
        walk_statement(self, stmt);
    }

    fn visit_expression(&mut self, _expr: &'ast Expression) {
        // Bindings live in statements/blocks; skip descending into expressions.
    }
}

/// The identifier word at a 1-indexed cursor, if any.
fn word_at(lines: &[&str], cursor: Cursor) -> Option<String> {
    if cursor.line == 0 || cursor.line > lines.len() {
        return None;
    }
    crate::utils::get_word_at_position(lines[cursor.line - 1], cursor.column.saturating_sub(1))
        .map(|w| w.text)
}

/// Find the innermost [`Expression`] whose extent contains the cursor.
pub fn expr_at<'a>(program: &'a Program, source: &str, cursor: Cursor) -> Option<&'a Expression> {
    let lines: Vec<&str> = source.lines().collect();
    let target = Point::from_cursor(cursor);
    let mut finder = ExprFinder {
        lines: &lines,
        target,
        found: None,
    };
    finder.visit_program(program);
    finder.found
}

struct ExprFinder<'ast, 'src> {
    lines: &'src [&'src str],
    target: Point,
    found: Option<&'ast Expression>,
}

impl<'ast> AstVisitor<'ast> for ExprFinder<'ast, '_> {
    fn visit_statement(&mut self, stmt: &'ast Statement) {
        if self.found.is_some() {
            return;
        }
        walk_statement(self, stmt);
    }

    /// Recurse into an expression. Children are visited first so the deepest
    /// containing node wins; if no child contains the cursor but the
    /// expression's own extent does, the expression itself is recorded.
    fn visit_expression(&mut self, expr: &'ast Expression) {
        if self.found.is_some() {
            return;
        }
        match &expr.kind {
            ExpressionKind::FieldAccess { object, .. }
            | ExpressionKind::OptionalAccess { object, .. } => {
                // The object shares this node's start span; only descend into it when
                // the cursor falls within the object's own (narrower) extent so that
                // the field portion resolves to the FieldAccess node itself.
                if expr_extent(object, self.lines).contains(self.target) {
                    self.visit_expression(object);
                }
            }
            _ => walk_expression(self, expr),
        }
        if self.found.is_none() && expr_extent(expr, self.lines).contains(self.target) {
            self.found = Some(expr);
        }
    }
}

/// Compute the half-open extent of an expression.
///
/// Start is the node's own span; end is the maximum of the start advanced past
/// the leaf token text and every child's extent end. This makes parent nodes
/// strictly enclose their children even though only start points are stored.
fn expr_extent(expr: &Expression, lines: &[&str]) -> Extent {
    let start = Point {
        line: expr.span.line,
        column: expr.span.column,
    };
    let mut collector = ExtentCollector {
        lines,
        end: leaf_end(expr, lines, start),
    };
    collector.visit_expression(expr);
    Extent {
        start,
        end: collector.end,
    }
}

struct ExtentCollector<'src> {
    lines: &'src [&'src str],
    end: Point,
}

impl<'ast> AstVisitor<'ast> for ExtentCollector<'_> {
    fn visit_expression(&mut self, expr: &'ast Expression) {
        let start = Point {
            line: expr.span.line,
            column: expr.span.column,
        };
        let leaf = leaf_end(expr, self.lines, start);
        if leaf > self.end {
            self.end = leaf;
        }
        if let ExpressionKind::FieldAccess { object, field }
        | ExpressionKind::OptionalAccess { object, field } = &expr.kind
        {
            // Extend past `.field`. The object's end + 1 (dot) gives the field
            // start; advance by the field name length.
            let obj_end = expr_extent(object, self.lines).end;
            let field_end = Point {
                line: obj_end.line,
                column: obj_end.column + 1 + field.chars().count(),
            };
            if field_end > self.end {
                self.end = field_end;
            }
            return;
        }
        walk_expression(self, expr);
    }
}

/// Compute the end point of a leaf token (identifier / literal / keyword-ish
/// expression) by reading the source text at the node's start span.
fn leaf_end(expr: &Expression, lines: &[&str], start: Point) -> Point {
    let len = match &expr.kind {
        ExpressionKind::Identifier(name) => name.chars().count(),
        ExpressionKind::IntLiteral(v) => v.to_string().chars().count(),
        ExpressionKind::FloatLiteral(v) => v.to_string().chars().count(),
        ExpressionKind::BoolLiteral(v) => {
            if *v {
                4
            } else {
                5
            }
        }
        ExpressionKind::StringLiteral(s) => s.chars().count() + 2, // quotes
        ExpressionKind::CharLiteral(_) => 3,                       // 'x'
        ExpressionKind::Null => 4,
        ExpressionKind::EnumVariant {
            enum_name,
            variant_name,
        } => enum_name.chars().count() + 2 + variant_name.chars().count(),
        ExpressionKind::Path { segments } => {
            let seg: usize = segments.iter().map(|s| s.chars().count()).sum();
            seg + 2 * segments.len().saturating_sub(1)
        }
        // For non-leaf nodes use the word under the start position, if any, as a
        // minimal extent; children will extend `end` further.
        _ => word_len_at(lines, start),
    };
    Point {
        line: start.line,
        column: start.column + len.max(1),
    }
}

/// Length of the identifier word at a 1-indexed source point, or 1 if none.
fn word_len_at(lines: &[&str], p: Point) -> usize {
    if p.line == 0 || p.line > lines.len() {
        return 1;
    }
    let chars: Vec<char> = lines[p.line - 1].chars().collect();
    let col0 = p.column.saturating_sub(1);
    if col0 >= chars.len() {
        return 1;
    }
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    if !is_word(chars[col0]) {
        return 1;
    }
    let mut end = col0;
    while end < chars.len() && is_word(chars[end]) {
        end += 1;
    }
    end - col0
}

/// The 0-indexed LSP range of an expression's extent, for hover highlighting.
pub fn expr_range(expr: &Expression, source: &str) -> tower_lsp::lsp_types::Range {
    use tower_lsp::lsp_types::{Position, Range};
    let lines: Vec<&str> = source.lines().collect();
    let extent = expr_extent(expr, &lines);
    Range {
        start: Position {
            line: extent.start.line.saturating_sub(1) as u32,
            character: extent.start.column.saturating_sub(1) as u32,
        },
        end: Position {
            line: extent.end.line.saturating_sub(1) as u32,
            character: extent.end.column.saturating_sub(1) as u32,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lirac::ast::ExpressionKind;

    fn parse(source: &str) -> Program {
        lirac::parse_source(source).expect("parses")
    }

    fn at<'a>(program: &'a Program, source: &str, line: usize, col: usize) -> &'a Expression {
        expr_at(program, source, Cursor { line, column: col }).expect("an expression at cursor")
    }

    #[test]
    fn field_access_disambiguation() {
        // `let z = p.x` — column 9 is `p`, column 11 is `x`.
        let src = "struct P { x: int }\nlet p = P { x: 1 }\nlet z = p.x";
        let program = parse(src);

        let on_p = at(&program, src, 3, 9);
        assert!(matches!(&on_p.kind, ExpressionKind::Identifier(n) if n == "p"));

        let on_x = at(&program, src, 3, 11);
        match &on_x.kind {
            ExpressionKind::FieldAccess { field, .. } => assert_eq!(field, "x"),
            other => panic!("expected FieldAccess, got {:?}", other),
        }
    }

    #[test]
    fn binary_literal_and_whole() {
        // `let x = 1 + 2`
        let src = "let x = 1 + 2";
        let program = parse(src);

        let on_one = at(&program, src, 1, 9);
        assert!(matches!(&on_one.kind, ExpressionKind::IntLiteral(1)));

        // On the `+` operator (col 11) the only containing extent is the Binary.
        let on_plus = at(&program, src, 1, 11);
        assert!(matches!(&on_plus.kind, ExpressionKind::Binary { .. }));
    }

    #[test]
    fn call_argument_and_callee() {
        let src = "fn foo(bar: int) -> int { bar }\nlet r = foo(1)";
        let program = parse(src);

        // `foo` callee on line 2 col 9.
        let on_callee = at(&program, src, 2, 9);
        assert!(matches!(&on_callee.kind, ExpressionKind::Identifier(n) if n == "foo"));
    }

    #[test]
    fn whitespace_yields_none() {
        let src = "let x = 1 + 2";
        let program = parse(src);
        // Way past end of line.
        assert!(expr_at(
            &program,
            src,
            Cursor {
                line: 1,
                column: 80
            }
        )
        .is_none());
        // Past last line.
        assert!(expr_at(
            &program,
            src,
            Cursor {
                line: 50,
                column: 1
            }
        )
        .is_none());
    }

    #[test]
    fn nested_field_access() {
        // `a.b.c` — cursor on `b` is the inner FieldAccess(a.b), on `c` the outer.
        let src =
            "struct A { b: B }\nstruct B { c: int }\nlet a = A { b: B { c: 1 } }\nlet r = a.b.c";
        let program = parse(src);

        // line 4: `let r = a.b.c`  a@9 .@10 b@11 .@12 c@13
        let on_b = at(&program, src, 4, 11);
        match &on_b.kind {
            ExpressionKind::FieldAccess { object, field } => {
                assert_eq!(field, "b");
                assert!(matches!(&object.kind, ExpressionKind::Identifier(n) if n == "a"));
            }
            other => panic!("expected inner FieldAccess(a.b), got {:?}", other),
        }

        let on_c = at(&program, src, 4, 13);
        match &on_c.kind {
            ExpressionKind::FieldAccess { field, .. } => assert_eq!(field, "c"),
            other => panic!("expected outer FieldAccess(_.c), got {:?}", other),
        }
    }
}

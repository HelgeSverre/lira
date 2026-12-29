//! Lira (`.li`) source code formatter.

use alloc::string::{String, ToString};

use crate::layout::format_items;
use crate::scanner::{scan, ScanMode};
use crate::{FormatConfig, FormatError, Language};

/// Parse-validate and format Lira (`.li`) source code.
pub(crate) fn format(source: &str, config: &FormatConfig) -> Result<String, FormatError> {
    // Validate syntax first so malformed source is rejected instead of mangled.
    if let Err(err) = lirac::parse_source(source) {
        let (line, column, message) = split_lirac_error(&err);
        return Err(FormatError::ParseError {
            language: Language::Lira,
            message,
            line,
            column,
        });
    }

    let items = scan(source, ScanMode::Lira).map_err(|message| FormatError::ScanError {
        language: Language::Lira,
        message,
    })?;

    Ok(format_items(&items, ScanMode::Lira, config))
}

fn split_lirac_error(err: &str) -> (Option<usize>, Option<usize>, String) {
    let mut parts = err.splitn(3, ':');
    if let (Some(line_str), Some(col_str), Some(rest)) = (parts.next(), parts.next(), parts.next())
    {
        if let (Ok(line), Ok(col)) = (line_str.trim().parse(), col_str.trim().parse()) {
            return (Some(line), Some(col), rest.trim().to_string());
        }
    }
    (None, None, err.to_string())
}

#[cfg(test)]
mod tests {
    use crate::{format_lira, format_lira_with_config, FormatConfig, FormatError, Language};

    #[test]
    fn formats_basic_functions_expressions_and_indentation() {
        let input = "fn add(a:int,b:int)->int{\nlet sum=a+b\nreturn sum\n}\n";
        let expected = "\
fn add(a: int, b: int) -> int {
    let sum = a + b
    return sum
}
";
        let out = format_lira(input).expect("formats valid Lira");
        assert_eq!(out, expected);
        assert_eq!(format_lira(&out).expect("idempotent"), expected);
    }

    #[test]
    fn preserves_comments_doc_comments_and_inline_comments() {
        let input = "\
/// Adds two numbers.
// Helper note
fn add(a:int, b:int) -> int {
    let x = a + /* mid */ b   // trailing note
    /*
     * multi-line
     * block comment
     */
    return x
}
";
        let expected = "\
/// Adds two numbers.
// Helper note
fn add(a: int, b: int) -> int {
    let x = a + /* mid */ b // trailing note
    /*
     * multi-line
     * block comment
     */
    return x
}
";
        let out = format_lira(input).expect("formats");
        assert_eq!(out, expected);
        assert_eq!(format_lira(&out).expect("idempotent"), expected);
    }

    #[test]
    fn cuddles_else_without_losing_intervening_comments() {
        let cuddled = "\
fn f(x: int) -> int {
    if x > 0 {
        return 1
    }
    else {
        return 0
    }
}
";
        let expected_cuddled = "\
fn f(x: int) -> int {
    if x > 0 {
        return 1
    } else {
        return 0
    }
}
";
        assert_eq!(format_lira(cuddled).expect("formats"), expected_cuddled);

        let with_comment = "\
fn f(x: int) -> int {
    if x > 0 {
        return 1
    }
    // Keep this comment in place!
    else {
        return 0
    }
}
";
        let out = format_lira(with_comment).expect("formats");
        assert!(out.contains("// Keep this comment in place!"), "{out}");
        assert_eq!(format_lira(&out).expect("idempotent"), out);
    }

    #[test]
    fn formats_generics_turbofish_lambdas_ranges_attributes_and_unary_ops() {
        let input = "\
@host(\"gui.set_text\")
pub extern fn set_text(id:int,text:string)

@reactive
class State {
pub var count:int
}

fn identity<T>(x:T)->T {
    return x
}

fn main() {
    let a = identity::<int>(5)
    let neg = -a + -1
    let inv = ~neg
    let flag = !false
    let rng = 0..10
    let inc = 1..=5
    let dbl = |x:int| x*2
    let zero = || 42
    let opt: int? = null
    let val = opt ?? 0
    let arr = [1,2,3]
    let elem = arr[0]
    let color = Color::Red
    println(\"val=${a + 1}\")
}
";
        let out = format_lira(input).expect("formats");
        assert!(out.contains("@host(\"gui.set_text\")"), "{out}");
        assert!(out.contains("@reactive"), "{out}");
        assert!(out.contains("fn identity<T>(x: T) -> T {"), "{out}");
        assert!(out.contains("let a = identity::<int>(5)"), "{out}");
        assert!(out.contains("let neg = -a + -1"), "{out}");
        assert!(out.contains("let inv = ~neg"), "{out}");
        assert!(out.contains("let flag = !false"), "{out}");
        assert!(out.contains("let rng = 0..10"), "{out}");
        assert!(out.contains("let inc = 1..=5"), "{out}");
        assert!(out.contains("let dbl = |x: int| x * 2"), "{out}");
        assert!(out.contains("let zero = || 42"), "{out}");
        assert!(out.contains("let opt: int? = null"), "{out}");
        assert!(out.contains("let val = opt ?? 0"), "{out}");
        assert!(out.contains("let arr = [1, 2, 3]"), "{out}");
        assert!(out.contains("let elem = arr[0]"), "{out}");
        assert!(out.contains("let color = Color::Red"), "{out}");
        assert!(out.contains("println(\"val=${a + 1}\")"), "{out}");
        assert_eq!(format_lira(&out).expect("idempotent"), out);
    }

    #[test]
    fn collapses_excess_blank_lines_and_normalizes_crlf() {
        let input = "\r\n\r\nlet a = 1   \r\n\r\n\r\n\r\nlet b = 2\t\r\n\r\n";
        let expected = "let a = 1\n\nlet b = 2\n";
        let out = format_lira(input).expect("formats");
        assert_eq!(out, expected);
        assert_eq!(format_lira(&out).expect("idempotent"), expected);
    }

    #[test]
    fn respects_custom_indent_width_and_line_wrapping() {
        let config = FormatConfig {
            indent_width: 2,
            max_line_width: 40,
        };
        let input =
            "fn compute(alpha: int, beta: int, gamma: int, delta: int) -> int {\nreturn alpha + beta + gamma + delta\n}\n";
        let out = format_lira_with_config(input, &config).expect("formats");
        let expected = "\
fn compute(
  alpha: int,
  beta: int,
  gamma: int,
  delta: int
) -> int {
  return alpha + beta + gamma + delta
}
";
        assert_eq!(out, expected);
        assert_eq!(
            format_lira_with_config(&out, &config).expect("idempotent"),
            expected
        );

        // Chained overlong calls on one line wrap to an idempotent fixed point in a single pass.
        let chained = "let total = alpha(one, two, three) + beta(four, five, six, seven)\n";
        let first = format_lira_with_config(chained, &config).expect("formats chained");
        let second = format_lira_with_config(&first, &config).expect("idempotent chained");
        assert_eq!(
            first, second,
            "chained wrapping must be idempotent:\n{first}"
        );
    }

    #[test]
    fn preserves_token_boundaries_for_nested_generics_and_unary_minus_chains() {
        let valid = "\
fn f(x: Map<string, List<int> >) -> bool {
    let a = - -1
    let b = a < 10 && a > -5
    let c = check(a < 10, a > -5)
    return b && c
}
";
        let out = format_lira(valid).expect("formats");
        assert!(out.contains("Map<string, List<int> >"), "{out}");
        assert!(out.contains("let a = - -1"), "{out}");
        assert!(out.contains("a < 10 && a > -5"), "{out}");
        assert!(out.contains("check(a < 10, a > -5)"), "{out}");
        assert!(
            lirac::parse_source(&out).is_ok(),
            "must still parse:\n{out}"
        );
        assert_eq!(format_lira(&out).expect("idempotent"), out);
    }

    #[test]
    fn distinguishes_pattern_at_binding_from_attributes() {
        let input = "\
@reactive
class Foo {
    pub var x: int
}

fn describe(n: int) -> int {
    return match n {
        x@42 => x * 2,
        y @ 1..=10 => y,
        _ => 0
    }
}
";
        let out = format_lira(input).expect("formats");
        assert!(out.contains("@reactive\nclass Foo"), "{out}");
        assert!(out.contains("x @ 42 => x * 2,"), "{out}");
        assert!(out.contains("y @ 1..=10 => y,"), "{out}");
        assert_eq!(format_lira(&out).expect("idempotent"), out);
    }

    #[test]
    fn rejects_invalid_syntax_with_parse_error() {
        let err = format_lira("fn broken( {").expect_err("invalid syntax must error");
        assert!(matches!(
            err,
            FormatError::ParseError {
                language: Language::Lira,
                ..
            }
        ));
    }

    #[test]
    fn empty_or_whitespace_source_formats_to_empty_string() {
        assert_eq!(format_lira("").expect("empty"), "");
        assert_eq!(format_lira("   \n\t\n").expect("whitespace"), "");
    }
}

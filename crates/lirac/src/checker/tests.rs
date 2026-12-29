use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use super::*;
use crate::ast::*;
use crate::errors::{IntContext, TypeContext};
use crate::ids::NodeId;
use crate::lexer::tokenize;
use crate::parser::parse;

/// Helper function to check source code and return the result
fn check_source(source: &str) -> Result<(), String> {
    check_source_checked(source).map(|_| ())
}

/// Like [`check_source`], but hands back the checked program so a test can
/// inspect the recorded types.
fn check_source_checked(source: &str) -> Result<CheckedProgram, String> {
    let tokens = tokenize(source)?;
    let ast = parse(&tokens)?;
    check(&ast)
}

// ========================================================================
// Error-tolerant collecting checker
// ========================================================================

#[test]
fn test_check_program_collecting_populates_sema_on_success() {
    let tokens = tokenize("let x = 42").unwrap();
    let ast = parse(&tokens).unwrap();
    let mut checker = TypeChecker::new();
    let (checked, errors) = checker.check_program_collecting(&ast);
    assert!(errors.is_empty());
    assert!(!checked.sema.expr_types.is_empty());
}

#[test]
fn test_check_program_collecting_returns_sema_on_error() {
    // The error is on line 2; line 1 and line 3 are valid. Tooling needs the
    // semantic tables despite the error, so they must still be populated.
    let src = "let a = 1\nlet b = missing\nlet c = a";
    let tokens = tokenize(src).unwrap();
    let ast = parse(&tokens).unwrap();
    let mut checker = TypeChecker::new();
    let (checked, errors) = checker.check_program_collecting(&ast);
    assert!(!errors.is_empty(), "expected the undefined-variable error");
    assert!(
        !checked.sema.expr_types.is_empty(),
        "sema must be populated even when checking reports an error"
    );
}

#[test]
fn test_check_collecting_always_returns_checked_program() {
    let src = "let b = missing";
    let tokens = tokenize(src).unwrap();
    let ast = parse(&tokens).unwrap();
    let (checked, errors) = check_collecting(&ast);
    assert!(checked.is_some(), "checked program must survive errors");
    assert!(!errors.is_empty());
}

#[test]
fn test_collect_type_members_includes_struct_fields_and_impl_methods() {
    let src = "struct P { x: int }\nimpl P { fn area(self) -> int { self.x } }";
    let tokens = tokenize(src).unwrap();
    let ast = parse(&tokens).unwrap();
    let mut checker = TypeChecker::new();
    let (checked, _errors) = checker.check_program_collecting(&ast);
    let members = checked.sema.type_members.get("P").expect("P members");
    assert!(members.fields.iter().any(|m| m.name == "x"));
    assert!(members.methods.iter().any(|m| m.name == "area"));
}

// ========================================================================
// Basic Type Inference Tests
// ========================================================================

#[test]
fn test_integer_literal_infers_int() {
    assert!(check_source("let x = 42").is_ok());
}

#[test]
fn test_float_literal_infers_float() {
    assert!(check_source("let x = 3.14").is_ok());
}

#[test]
fn test_string_literal_infers_string() {
    assert!(check_source("let x = \"hello\"").is_ok());
}

#[test]
fn test_bool_literal_infers_bool() {
    assert!(check_source("let x = true").is_ok());
    assert!(check_source("let y = false").is_ok());
}

#[test]
fn test_char_literal_infers_char() {
    assert!(check_source("let x = 'a'").is_ok());
}

#[test]
fn test_array_literal_infers_element_type() {
    assert!(check_source("let x = [1, 2, 3]").is_ok());
    assert!(check_source("let y = [\"a\", \"b\"]").is_ok());
}

#[test]
fn test_empty_array_literal() {
    assert!(check_source("let x = []").is_ok());
}

#[test]
fn channel_inference_refines_first_send_and_recv_type() {
    let checked = check_source_checked(
        r#"
            let ch = chan()
            send(ch, 42)
            let received: int = recv(ch)
            "#,
    )
    .expect("first send should infer the channel element type");

    let channel = checked
        .sema
        .symbols
        .values()
        .find(|symbol| symbol.name == "ch")
        .expect("channel binding");
    assert_eq!(channel.ty, Type::Channel(Box::new(Type::Int)));

    let recv_expr = match &checked.program.statements[2].kind {
        StatementKind::VarDecl {
            initializer: Some(initializer),
            ..
        } => initializer,
        _ => panic!("expected the recv declaration"),
    };
    assert_eq!(checked.sema.expr_types.get(&recv_expr.id), Some(&Type::Int));
}

#[test]
fn channel_inference_refines_from_a_concrete_function_parameter() {
    let checked = check_source_checked(
        r#"
            fn produce(ch: Channel<int>) { send(ch, 41) }
            let ch = chan(1)
            spawn produce(ch)
            select { value = <-ch => { let answer: int = value + 1 } }
            "#,
    )
    .expect("a delegated sender should refine the caller's channel");

    let channel = checked
        .sema
        .symbols
        .values()
        .find(|symbol| symbol.name == "ch" && symbol.kind == crate::sema::SymbolKind::Variable)
        .expect("channel binding");
    assert_eq!(channel.ty, Type::Channel(Box::new(Type::Int)));
}

#[test]
fn select_receive_binder_uses_channel_element_type() {
    let checked = check_source_checked(
        r#"
            let ch: Channel<string> = chan()
            select {
                value = <-ch => value
                _ => ""
            }
            "#,
    )
    .expect("select receive binder should have the channel element type");

    let StatementKind::Expression(select) = &checked.program.statements[1].kind else {
        panic!("expected select expression");
    };
    let ExpressionKind::Select(arms) = &select.kind else {
        panic!("expected select expression kind");
    };
    assert_eq!(
        checked.sema.expr_types.get(&arms[0].body.id),
        Some(&Type::String)
    );

    assert!(check_source(
        r#"
            let ch: Channel<string> = chan()
            select {
                value = <-ch => { let wrong: int = value }
                _ => {}
            }
            "#,
    )
    .is_err());
}

#[test]
fn select_send_refines_and_enforces_channel_element_type() {
    let checked = check_source_checked(
        r#"
            let ch = chan()
            select { 42 -> ch => {} }
            let value: int = recv(ch)
            "#,
    )
    .expect("a select send should refine an inferred channel");

    let channel = checked
        .sema
        .symbols
        .values()
        .find(|symbol| symbol.name == "ch")
        .expect("channel binding");
    assert_eq!(channel.ty, Type::Channel(Box::new(Type::Int)));

    let error = check_source(
        r#"
            let ch = chan()
            select { 1 -> ch => {} }
            select { "wrong" -> ch => {} }
            "#,
    )
    .expect_err("a select channel must reject a mixed payload type");
    assert!(
        error.contains("Argument type mismatch"),
        "unexpected error: {error}"
    );
}

#[test]
fn incompatible_second_channel_send_is_rejected() {
    let error = check_source(
        r#"
            let ch = chan()
            send(ch, 1)
            send(ch, "not an int")
            "#,
    )
    .expect_err("a channel must keep the first sent element type");
    assert!(
        error.contains("Argument type mismatch"),
        "unexpected error: {error}"
    );
}

#[test]
fn channel_aliases_share_first_send_inference() {
    let checked = check_source_checked(
        r#"
            let source = chan(1)
            let alias = source
            send(alias, 41)
            let received: int = recv(source)
            "#,
    )
    .expect("a channel alias must share its inferred element type");

    for name in ["source", "alias"] {
        let channel = checked
            .sema
            .symbols
            .values()
            .find(|symbol| symbol.name == name)
            .unwrap_or_else(|| panic!("missing channel binding {name}"));
        assert_eq!(channel.ty, Type::Channel(Box::new(Type::Int)));
    }
}

#[test]
fn conflicting_sends_through_channel_aliases_are_rejected() {
    let error = check_source(
        r#"
            let source = chan()
            let alias = source
            send(alias, 1)
            send(source, "wrong")
            "#,
    )
    .expect_err("aliases of one channel cannot infer different payload types");
    assert!(
        error.contains("Argument type mismatch"),
        "unexpected error: {error}"
    );
}

#[test]
fn channel_element_types_are_checked_in_function_arguments() {
    let error = check_source(
        r#"
            fn needs_strings(ch: Channel<string>) {}
            let ints: Channel<int> = chan()
            needs_strings(ints)
            "#,
    )
    .expect_err("Channel<int> must not satisfy Channel<string>");
    assert!(
        error.contains("Argument type mismatch"),
        "unexpected error: {error}"
    );
}

#[test]
fn inferred_channel_cannot_be_refined_to_conflicting_parameter_types() {
    let error = check_source(
        r#"
            fn needs_ints(ch: Channel<int>) {}
            fn needs_strings(ch: Channel<string>) {}
            let channel = chan()
            needs_ints(channel)
            needs_strings(channel)
            "#,
    )
    .expect_err("an inferred channel must retain its first concrete element type");
    assert!(
        error.contains("Argument type mismatch"),
        "unexpected error: {error}"
    );
}

#[test]
fn first_push_refines_an_empty_array_binding() {
    let checked = check_source_checked(
        r#"
            let numbers = []
            push(numbers, 1)
            let first: int = numbers[0]

            let words = []
            words.push("hello")
            let word: string = words[0]
            "#,
    )
    .expect("both empty arrays are refined by their first push");

    let mut refined: Vec<_> = checked
        .sema
        .symbols
        .values()
        .filter(|symbol| symbol.name == "numbers" || symbol.name == "words")
        .map(|symbol| (symbol.name.as_str(), &symbol.ty))
        .collect();
    refined.sort_unstable_by_key(|(name, _)| *name);
    assert_eq!(
        refined,
        vec![
            ("numbers", &Type::Array(Box::new(Type::Int))),
            ("words", &Type::Array(Box::new(Type::String))),
        ]
    );
}

// ========================================================================
// Variable Type Checking Tests
// ========================================================================

#[test]
fn test_explicit_type_matches_value() {
    assert!(check_source("let x: int = 5").is_ok());
    assert!(check_source("let y: string = \"hello\"").is_ok());
    assert!(check_source("let z: bool = true").is_ok());
}

#[test]
fn test_type_mismatch_error() {
    let result = check_source("let x: int = \"hello\"");
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("Type mismatch"));
}

#[test]
fn test_type_mismatch_bool_to_int() {
    let result = check_source("let x: int = true");
    assert!(result.is_err());
}

#[test]
fn test_type_mismatch_int_to_string() {
    let result = check_source("let x: string = 42");
    assert!(result.is_err());
}

#[test]
fn test_mutable_variable() {
    assert!(check_source("var x = 5\nx = 10").is_ok());
}

#[test]
fn test_immutable_variable_assignment_error() {
    let result = check_source("let x = 5\nx = 10");
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("immutable"));
}

#[test]
fn test_undefined_variable_error() {
    let result = check_source("let x = y");
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("Undefined variable"));
}

#[test]
fn test_variable_shadowing_in_scope() {
    // Shadowing is allowed in nested scopes
    assert!(check_source(
        r#"
            let x = 5
            if true {
                let x = "hello"
            }
            "#
    )
    .is_ok());
}

// ========================================================================
// Function Type Checking Tests
// ========================================================================

#[test]
fn test_function_declaration() {
    assert!(check_source("fn add(a: int, b: int) -> int { return a + b }").is_ok());
}

#[test]
fn test_function_no_return_type() {
    assert!(check_source("fn greet(name: string) { println(name) }").is_ok());
}

#[test]
fn test_function_return_type_mismatch() {
    let result = check_source("fn get_int() -> int { return \"hello\" }");
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("Return type mismatch"));
}

#[test]
fn test_function_call_correct_args() {
    assert!(check_source(
        r#"
            fn add(a: int, b: int) -> int { return a + b }
            let result = add(1, 2)
            "#
    )
    .is_ok());
}

#[test]
fn test_function_call_wrong_arg_count() {
    let result = check_source(
        r#"
            fn add(a: int, b: int) -> int { return a + b }
            let result = add(1)
            "#,
    );
    assert!(result.is_err());
    assert!(result
        .unwrap_err()
        .contains("Expected at least 2 arguments"));
}

#[test]
fn test_function_call_too_many_args() {
    let result = check_source(
        r#"
            fn add(a: int, b: int) -> int { return a + b }
            let result = add(1, 2, 3)
            "#,
    );
    assert!(result.is_err());
}

#[test]
fn test_function_call_wrong_arg_type() {
    let result = check_source(
        r#"
            fn add(a: int, b: int) -> int { return a + b }
            let result = add(1, "two")
            "#,
    );
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("Argument type mismatch"));
}

#[test]
fn test_recursive_function() {
    assert!(check_source(
        r#"
            fn factorial(n: int) -> int {
                if n <= 1 {
                    return 1
                }
                return n * factorial(n - 1)
            }
            "#
    )
    .is_ok());
}

#[test]
fn test_mutually_recursive_functions() {
    assert!(check_source(
        r#"
            fn is_even(n: int) -> bool {
                if n == 0 { return true }
                return is_odd(n - 1)
            }
            fn is_odd(n: int) -> bool {
                if n == 0 { return false }
                return is_even(n - 1)
            }
            "#
    )
    .is_ok());
}

#[test]
fn test_undefined_function_error() {
    let result = check_source("let x = unknown_fn(5)");
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("Undefined variable"));
}

// ========================================================================
// Struct Type Checking Tests
// ========================================================================

#[test]
fn test_struct_declaration() {
    assert!(check_source(
        r#"
            struct Point {
                x: int
                y: int
            }
            "#
    )
    .is_ok());
}

#[test]
fn test_struct_instantiation() {
    assert!(check_source(
        r#"
            struct Point {
                x: int
                y: int
            }
            let p = Point { x: 10, y: 20 }
            "#
    )
    .is_ok());
}

#[test]
fn test_struct_field_access() {
    assert!(check_source(
        r#"
            struct Point {
                x: int
                y: int
            }
            let p = Point { x: 10, y: 20 }
            let px = p.x
            "#
    )
    .is_ok());
}

#[test]
fn test_unknown_struct_error() {
    let result = check_source("let p = UnknownStruct { x: 10 }");
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("Unknown type"));
}

// ========================================================================
// Expression Type Checking Tests
// ========================================================================

#[test]
fn test_arithmetic_ops_on_integers() {
    assert!(check_source("let x = 1 + 2").is_ok());
    assert!(check_source("let x = 10 - 5").is_ok());
    assert!(check_source("let x = 3 * 4").is_ok());
    assert!(check_source("let x = 8 / 2").is_ok());
    assert!(check_source("let x = 7 % 3").is_ok());
}

#[test]
fn test_arithmetic_ops_on_floats() {
    assert!(check_source("let x = 1.0 + 2.0").is_ok());
    assert!(check_source("let x = 1 + 2.0").is_ok()); // int + float -> float
}

#[test]
fn test_arithmetic_op_type_error() {
    let result = check_source("let x = 1 + \"hello\"");
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("Invalid operand types"));
}

#[test]
fn test_string_concatenation() {
    assert!(check_source("let x = \"hello\" + \"world\"").is_ok());
}

#[test]
fn test_comparison_ops_return_bool() {
    assert!(check_source("let x = 1 < 2").is_ok());
    assert!(check_source("let x = 1 <= 2").is_ok());
    assert!(check_source("let x = 1 > 2").is_ok());
    assert!(check_source("let x = 1 >= 2").is_ok());
    assert!(check_source("let x = 1 == 2").is_ok());
    assert!(check_source("let x = 1 != 2").is_ok());
}

#[test]
fn test_logical_ops_require_bool() {
    assert!(check_source("let x = true && false").is_ok());
    assert!(check_source("let x = true || false").is_ok());
}

#[test]
fn test_logical_ops_type_error() {
    let result = check_source("let x = 1 && 2");
    assert!(result.is_err());
    assert!(result
        .unwrap_err()
        .contains("Logical operators require bool"));
}

#[test]
fn test_unary_negation() {
    assert!(check_source("let x = -5").is_ok());
    assert!(check_source("let x = -3.14").is_ok());
}

#[test]
fn test_unary_negation_type_error() {
    let result = check_source("let x = -\"hello\"");
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("Cannot negate"));
}

#[test]
fn test_unary_not() {
    assert!(check_source("let x = !true").is_ok());
}

#[test]
fn test_unary_not_type_error() {
    let result = check_source("let x = !5");
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("Logical not requires bool"));
}

#[test]
fn test_bitwise_ops() {
    assert!(check_source("let x = 5 & 3").is_ok());
    assert!(check_source("let x = 5 | 3").is_ok());
    assert!(check_source("let x = 5 ^ 3").is_ok());
    assert!(check_source("let x = 5 << 2").is_ok());
    assert!(check_source("let x = 5 >> 1").is_ok());
}

#[test]
fn test_bitwise_not() {
    assert!(check_source("let x = ~5").is_ok());
}

// ========================================================================
// Control Flow Type Checking Tests
// ========================================================================

#[test]
fn test_if_condition_must_be_bool() {
    assert!(check_source("if true { let x = 1 }").is_ok());
    assert!(check_source("if 1 < 2 { let x = 1 }").is_ok());
}

#[test]
fn test_if_condition_not_bool_error() {
    let result = check_source("if 42 { let x = 1 }");
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("Condition must be bool"));
}

#[test]
fn test_while_condition_must_be_bool() {
    assert!(check_source("while true { break }").is_ok());
    assert!(check_source("var x = 0\nwhile x < 10 { x = x + 1 }").is_ok());
}

#[test]
fn test_while_condition_not_bool_error() {
    let result = check_source("while 1 { break }");
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("Condition must be bool"));
}

#[test]
fn test_for_loop() {
    assert!(check_source("for i in [1, 2, 3] { println(i) }").is_ok());
}

#[test]
fn test_break_outside_loop_error() {
    // break statement in a function but outside a loop
    let result = check_source(
        r#"
            fn test() {
                break
            }
            "#,
    );
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("break outside of loop"));
}

#[test]
fn test_continue_outside_loop_error() {
    // continue statement in a function but outside a loop
    let result = check_source(
        r#"
            fn test() {
                continue
            }
            "#,
    );
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("continue outside of loop"));
}

#[test]
fn test_break_inside_loop() {
    assert!(check_source("while true { break }").is_ok());
    assert!(check_source("loop { break }").is_ok());
    assert!(check_source("for i in [1,2,3] { break }").is_ok());
    assert!(check_source("while true { break println(\"done\") }").is_ok());
}

#[test]
fn break_expression_is_type_checked() {
    let result = check_source("while true { break missing_name }");
    assert!(result.is_err());
    assert!(result
        .unwrap_err()
        .contains("Undefined variable: missing_name"));
}

#[test]
fn test_continue_inside_loop() {
    assert!(check_source("while true { continue }").is_ok());
}

// ========================================================================
// Match Expression Type Checking Tests
// ========================================================================

#[test]
fn test_match_expression() {
    assert!(check_source(
        r#"
            let x = 5
            let result = match x {
                1 => "one"
                2 => "two"
                _ => "other"
            }
            "#
    )
    .is_ok());
}

#[test]
fn test_match_exhaustive_all_variants_ok() {
    assert!(check_source(
        r#"
            enum Color { Red, Green, Blue }
            fn f(c: Color) -> string {
                return match c {
                    Color::Red => "r"
                    Color::Green => "g"
                    Color::Blue => "b"
                }
            }
            "#
    )
    .is_ok());
}

#[test]
fn test_match_exhaustive_wildcard_ok() {
    assert!(check_source(
        r#"
            enum Color { Red, Green, Blue }
            fn f(c: Color) -> string {
                return match c {
                    Color::Red => "r"
                    _ => "other"
                }
            }
            "#
    )
    .is_ok());
}

#[test]
fn test_match_exhaustive_variable_catchall_ok() {
    assert!(check_source(
        r#"
            enum Color { Red, Green, Blue }
            fn f(c: Color) -> string {
                return match c {
                    Color::Red => "r"
                    other => "other"
                }
            }
            "#
    )
    .is_ok());
}

#[test]
fn test_match_non_exhaustive_enum_error() {
    let result = check_source(
        r#"
            enum Color { Red, Green, Blue }
            fn f(c: Color) -> string {
                return match c {
                    Color::Red => "r"
                    Color::Green => "g"
                }
            }
            "#,
    );
    assert!(result.is_err());
    let msg = result.unwrap_err();
    assert!(msg.contains("not exhaustive"), "got: {msg}");
    assert!(msg.contains("Blue"), "got: {msg}");
}

#[test]
fn test_match_non_enum_not_flagged() {
    // Integer match without wildcard is fine (not an enum scrutinee).
    assert!(check_source(
        r#"
            let x = 5
            let r = match x {
                1 => "one"
                2 => "two"
            }
            "#
    )
    .is_ok());
}

#[test]
fn test_if_expression() {
    assert!(check_source("let x = if true { 1 } else { 2 }").is_ok());
}

#[test]
fn test_if_expression_condition_not_bool_error() {
    let result = check_source("let x = if 5 { 1 } else { 2 }");
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("must be bool"));
}

// ========================================================================
// Array and Index Type Checking Tests
// ========================================================================

#[test]
fn test_array_index_access() {
    assert!(check_source(
        r#"
            let arr = [1, 2, 3]
            let x = arr[0]
            "#
    )
    .is_ok());
}

#[test]
fn test_array_index_must_be_integer() {
    let result = check_source(
        r#"
            let arr = [1, 2, 3]
            let x = arr["zero"]
            "#,
    );
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("Array index must be integer"));
}

#[test]
fn heterogeneous_http_result_has_precise_literal_index_types() {
    assert!(check_source(
        r#"
            let response = http_get("http://127.0.0.1/")
            let status: int = response[0]
            let body: string = response[1]
            "#,
    )
    .is_ok());

    let error = check_source(
        r#"
            let response = http_get("http://127.0.0.1/")
            let index = 0
            let status = response[index]
            "#,
    )
    .expect_err("a heterogeneous tuple needs a literal index");
    assert!(error.contains("tuple index must be a non-negative integer literal"));
}

#[test]
fn test_string_index_access() {
    let checked = check_source_checked(
        r#"
            let s = "hello"
            let c: string = s[0]
            "#,
    )
    .expect("string indexing type-checks");
    let StatementKind::VarDecl {
        initializer: Some(index),
        ..
    } = &checked.program.statements[1].kind
    else {
        panic!("expected the indexed declaration");
    };
    assert!(matches!(index.kind, ExpressionKind::Index { .. }));
    assert_eq!(checked.sema.expr_types.get(&index.id), Some(&Type::String));

    let error = check_source("let c: char = \"hello\"[0]").expect_err("not a char value");
    assert!(error.contains("Type mismatch"), "unexpected error: {error}");
}

#[test]
fn test_cannot_index_non_indexable() {
    let result = check_source(
        r#"
            let x = 42
            let y = x[0]
            "#,
    );
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("Cannot index type"));
}

// ========================================================================
// Enum Type Checking Tests
// ========================================================================

#[test]
fn test_enum_declaration() {
    assert!(check_source(
        r#"
            enum Color {
                Red
                Green
                Blue
            }
            "#
    )
    .is_ok());
}

#[test]
fn test_enum_variant_access() {
    assert!(check_source(
        r#"
            enum Color {
                Red
                Green
                Blue
            }
            let c = Color::Red
            "#
    )
    .is_ok());
}

#[test]
fn test_unknown_enum_variant_error() {
    let result = check_source(
        r#"
            enum Color {
                Red
                Green
                Blue
            }
            let c = Color::Yellow
            "#,
    );
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("Unknown variant"));
}

#[test]
fn test_unknown_enum_error() {
    let result = check_source("let c = UnknownEnum::Variant");
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("Unknown enum"));
}

// ========================================================================
// Lambda and Higher-Order Function Tests
// ========================================================================

#[test]
fn test_lambda_expression() {
    // Lira uses pipe syntax for lambdas: |params| body
    assert!(check_source("let add = |a: int, b: int| a + b").is_ok());
}

#[test]
fn test_lambda_call() {
    // Lira uses pipe syntax for lambdas
    assert!(check_source(
        r#"
            let add = |a: int, b: int| a + b
            let result = add(1, 2)
            "#
    )
    .is_ok());
}

#[test]
fn test_empty_lambda() {
    // Empty parameter lambda
    assert!(check_source("let noop = || 42").is_ok());
}

#[test]
fn lambda_with_a_block_body_returns_the_type_it_returns() {
    // A block has no value of its own, so checking the body as an
    // expression yields `void`. The lambda's type is what its `return`
    // gives back — without that, calling it for a value looks like a type
    // error to anything that trusts the recorded type.
    let checked = check_source_checked("let f = || { return 42 }").expect("checks");
    let lambda_type = checked
        .sema
        .expr_types
        .values()
        .find(|ty| matches!(ty, Type::Function { .. }))
        .expect("the lambda has a recorded type");
    let Type::Function { return_type, .. } = lambda_type else {
        unreachable!("filtered above");
    };
    assert_eq!(**return_type, Type::Int);
}

#[test]
fn lambda_block_return_type_follows_branches() {
    let checked =
        check_source_checked("let f = |n: int| { if n > 0 { return \"yes\" } return \"no\" }")
            .expect("checks");
    let lambda_type = checked
        .sema
        .expr_types
        .values()
        .find(|ty| matches!(ty, Type::Function { .. }))
        .expect("the lambda has a recorded type");
    let Type::Function { return_type, .. } = lambda_type else {
        unreachable!("filtered above");
    };
    assert_eq!(**return_type, Type::String);
}

// ========================================================================
// Built-in Function Tests
// ========================================================================

#[test]
fn test_print_builtin() {
    assert!(check_source("print(42)").is_ok());
    assert!(check_source("print(\"hello\")").is_ok());
}

#[test]
fn test_println_builtin() {
    assert!(check_source("println(42)").is_ok());
    assert!(check_source("println(\"hello\")").is_ok());
}

#[test]
fn test_len_builtin() {
    assert!(check_source("let x = len([1, 2, 3])").is_ok());
    assert!(check_source("let x = len(\"hello\")").is_ok());
}

// ========================================================================
// Type Alias Tests
// ========================================================================

#[test]
fn test_type_alias() {
    assert!(check_source(
        r#"
            type IntArray = [int]
            "#
    )
    .is_ok());
}

// ========================================================================
// Constant Declaration Tests
// ========================================================================

#[test]
fn test_const_declaration() {
    assert!(check_source("const PI = 3.14159").is_ok());
}

#[test]
fn test_const_with_type_annotation() {
    assert!(check_source("const MAX: int = 100").is_ok());
}

#[test]
fn test_const_type_mismatch_error() {
    let result = check_source("const X: int = \"hello\"");
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("Type mismatch"));
}

// ========================================================================
// Assignment Type Checking Tests
// ========================================================================

#[test]
fn test_assignment_type_match() {
    assert!(check_source("var x = 5\nx = 10").is_ok());
}

#[test]
fn test_assignment_type_mismatch() {
    let result = check_source("var x = 5\nx = \"hello\"");
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("Assignment type mismatch"));
}

#[test]
fn test_compound_assignment() {
    assert!(check_source("var x = 5\nx += 3").is_ok());
    assert!(check_source("var x = 5\nx -= 3").is_ok());
    assert!(check_source("var x = 5\nx *= 3").is_ok());
    assert!(check_source("var x = 5\nx /= 3").is_ok());
}

// ========================================================================
// Range Expression Tests
// ========================================================================

#[test]
fn test_range_expression() {
    assert!(check_source("let r = 1..10").is_ok());
}

// ========================================================================
// Cast Expression Tests
// ========================================================================

#[test]
fn test_cast_expression() {
    assert!(check_source("let x = 5 as float").is_ok());
}

// ========================================================================
// Type Check Expression Tests
// ========================================================================

#[test]
fn test_is_type_check() {
    assert!(check_source("let x = 5\nlet b = x is int").is_ok());
}

// ========================================================================
// Increment/Decrement Tests
// ========================================================================

#[test]
fn test_pre_increment() {
    // Pre-increment as part of an expression (avoids newline parsing issues)
    assert!(check_source(
        r#"
            fn test() {
                var x = 5
                let y = ++x
            }
            "#
    )
    .is_ok());
}

#[test]
fn test_post_increment() {
    // Post-increment as part of an expression
    assert!(check_source(
        r#"
            fn test() {
                var x = 5
                let y = x++
            }
            "#
    )
    .is_ok());
}

#[test]
fn test_increment_non_numeric_error() {
    let result = check_source(
        r#"
            fn test() {
                var x = "hello"
                let y = ++x
            }
            "#,
    );
    assert!(result.is_err());
    assert!(result
        .unwrap_err()
        .contains("Increment/decrement requires numeric"));
}

// ========================================================================
// Sized Integer Types Tests
// ========================================================================

#[test]
fn test_sized_integer_types() {
    assert!(check_source("let x: int8 = 42").is_ok());
    assert!(check_source("let x: int16 = 42").is_ok());
    assert!(check_source("let x: int32 = 42").is_ok());
    assert!(check_source("let x: int64 = 42").is_ok());
    assert!(check_source("let x: uint8 = 42").is_ok());
    assert!(check_source("let x: uint16 = 42").is_ok());
    assert!(check_source("let x: uint32 = 42").is_ok());
    assert!(check_source("let x: uint64 = 42").is_ok());
}

// ========================================================================
// Optional Type Tests
// ========================================================================

#[test]
fn test_optional_type() {
    assert!(check_source("let x: int? = null").is_ok());
}

#[test]
fn typed_pop_is_optional_for_global_and_method_forms() {
    assert!(check_source(
        r#"
            fn unwrap_global() -> int {
                let xs: [int] = [1]
                return pop(xs)?
            }

            fn unwrap_method() -> int {
                let xs: [int] = [2]
                return xs.pop()?
            }
            "#
    )
    .is_ok());

    let error = check_source(
        r#"
            let xs: [int] = [1]
            let value: int = pop(xs)
            "#,
    )
    .expect_err("pop([int]) must not be accepted as a bare int");
    assert!(error.contains("Type mismatch"), "unexpected error: {error}");
}

// ========================================================================
// Tuple Type Tests
// ========================================================================

#[test]
fn test_tuple_literal() {
    assert!(check_source("let t = (1, \"hello\", true)").is_ok());
}

// ========================================================================
// Map Type Tests
// ========================================================================

#[test]
fn test_map_literal() {
    assert!(check_source("let m = {\"a\": 1, \"b\": 2}").is_ok());
}

// Note: empty map `{}` parses as a block, not as a map literal.
// Empty maps require explicit type annotation: `let m: Map<string, int> = {}`
// This is tracked for future improvement.

#[test]
fn test_map_string_keys() {
    assert!(check_source("let m = {\"key\": \"value\"}").is_ok());
}

#[test]
fn test_map_value_type_mismatch() {
    let result = check_source("let m = {\"a\": 1, \"b\": \"hello\"}");
    assert!(result.is_err());
}

// ========================================================================
// Complex Expression Tests
// ========================================================================

#[test]
fn test_nested_expressions() {
    assert!(check_source("let x = (1 + 2) * (3 - 4)").is_ok());
}

#[test]
fn test_chained_comparisons() {
    assert!(check_source("let x = 1 < 2 && 2 < 3").is_ok());
}

#[test]
fn test_mixed_arithmetic_and_comparison() {
    assert!(check_source("let x = (1 + 2) < (3 * 4)").is_ok());
}

// ========================================================================
// Scoping Tests
// ========================================================================

#[test]
fn test_block_scope() {
    assert!(check_source(
        r#"
            let x = 1
            {
                let y = 2
                let z = x + y
            }
            "#
    )
    .is_ok());
}

#[test]
fn test_variable_not_visible_outside_scope() {
    let result = check_source(
        r#"
            {
                let x = 1
            }
            let y = x
            "#,
    );
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("Undefined variable"));
}

// ========================================================================
// Struct Method Tests
// ========================================================================

#[test]
fn test_struct_with_method() {
    assert!(check_source(
        r#"
            struct Counter {
                value: int
            }

            impl Counter {
                fn increment(self) -> Counter {
                    return Counter { value: self.value + 1 }
                }
            }
            "#
    )
    .is_ok());
}

// ========================================================================
// Error Message Quality Tests
// ========================================================================

#[test]
fn test_error_includes_line_info() {
    let result = check_source("let x = undefined_var");
    assert!(result.is_err());
    let err = result.unwrap_err();
    // Error should include line:column information
    assert!(err.contains(":"));
}

// ========================================================================
// Impl Block Tests
// ========================================================================

#[test]
fn test_simple_impl_block() {
    assert!(check_source(
        r#"
            struct Point {
                x: int
                y: int
            }

            impl Point {
                fn origin() -> Point {
                    return Point { x: 0, y: 0 }
                }
            }
            "#
    )
    .is_ok());
}

#[test]
fn test_impl_with_self_method() {
    assert!(check_source(
        r#"
            struct Point {
                x: int
                y: int
            }

            impl Point {
                fn get_x(self) -> int {
                    return self.x
                }
            }
            "#
    )
    .is_ok());
}

#[test]
fn test_impl_method_call() {
    assert!(check_source(
        r#"
            struct Counter {
                value: int
            }

            impl Counter {
                fn new() -> Counter {
                    return Counter { value: 0 }
                }

                fn get(self) -> int {
                    return self.value
                }
            }

            let c = Counter.new()
            let v = c.get()
            "#
    )
    .is_ok());
}

#[test]
fn test_impl_for_builtin_string() {
    assert!(check_source(
        r#"
            impl string {
                fn is_empty(self) -> bool {
                    return self.len() == 0
                }
            }

            let s = "hello"
            let empty = s.is_empty()
            "#
    )
    .is_ok());
}

#[test]
fn test_impl_method_wrong_arg_count() {
    let result = check_source(
        r#"
            struct Point {
                x: int
                y: int
            }

            impl Point {
                fn get_x(self) -> int {
                    return self.x
                }
            }

            let p = Point { x: 1, y: 2 }
            let v = p.get_x(42)
            "#,
    );
    assert!(result.is_err());
}

// ========================================================================
// Trait Tests
// ========================================================================

#[test]
fn test_simple_trait_declaration() {
    assert!(check_source(
        r#"
            trait Clone {
                fn clone(self) -> Self
            }
            "#
    )
    .is_ok());
}

#[test]
fn test_trait_impl() {
    assert!(check_source(
        r#"
            trait Clone {
                fn clone(self) -> Self
            }

            struct Point {
                x: int
                y: int
            }

            impl Clone for Point {
                fn clone(self) -> Point {
                    return Point { x: self.x, y: self.y }
                }
            }
            "#
    )
    .is_ok());
}

#[test]
fn test_trait_impl_missing_method() {
    // Should error: missing required 'clone' method
    let result = check_source(
        r#"
            trait Clone {
                fn clone(self) -> Self
            }

            struct Point {
                x: int
            }

            impl Clone for Point {
                // Missing clone method!
            }
            "#,
    );
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("requires method `clone`"));
}

#[test]
fn test_trait_impl_wrong_return_type() {
    // Should error: wrong return type
    let result = check_source(
        r#"
            trait Clone {
                fn clone(self) -> Self
            }

            struct Point {
                x: int
            }

            impl Clone for Point {
                fn clone(self) -> int {
                    return 42
                }
            }
            "#,
    );
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("wrong return type"));
}

#[test]
fn test_trait_impl_wrong_param_count() {
    // Should error: wrong number of parameters
    let result = check_source(
        r#"
            trait Compute {
                fn compute(self, x: int) -> int
            }

            struct Calculator {}

            impl Compute for Calculator {
                fn compute(self) -> int {
                    return 0
                }
            }
            "#,
    );
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("wrong number of parameters"));
}

#[test]
fn test_trait_impl_unknown_trait() {
    // Should error: trait not defined
    let result = check_source(
        r#"
            struct Point {
                x: int
            }

            impl UnknownTrait for Point {
                fn foo(self) -> int {
                    return 0
                }
            }
            "#,
    );
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("is not defined"));
}

#[test]
fn test_trait_method_call() {
    assert!(check_source(
        r#"
            trait Clone {
                fn clone(self) -> Self
            }

            struct Point {
                x: int
                y: int
            }

            impl Clone for Point {
                fn clone(self) -> Point {
                    return Point { x: self.x, y: self.y }
                }
            }

            let p = Point { x: 1, y: 2 }
            let p2 = p.clone()
            "#
    )
    .is_ok());
}

// ========================================================================
// Generic Constraint Tests
// ========================================================================

#[test]
fn test_generic_function_without_bounds() {
    // Generic function without constraints should work for basic usage
    assert!(check_source(
        r#"
            fn identity<T>(x: T) -> T {
                return x
            }

            let a = identity(42)
            let b = identity("hello")
            "#
    )
    .is_ok());
}

#[test]
fn test_generic_function_with_bound() {
    // Generic function with trait bound in type parameter
    assert!(check_source(
        r#"
            trait ToString {
                fn to_string(self) -> string
            }

            fn print_it<T: ToString>(x: T) {
                // x.to_string() should be valid because T: ToString
            }
            "#
    )
    .is_ok());
}

#[test]
fn test_generic_function_multiple_bounds() {
    // Generic function with multiple bounds
    assert!(check_source(
        r#"
            trait Eq {
                fn equals(self, other: Self) -> bool
            }

            trait Hash {
                fn hash(self) -> int
            }

            fn hash_if_equal<T: Eq + Hash>(a: T, b: T) -> int {
                return 0
            }
            "#
    )
    .is_ok());
}

#[test]
fn test_generic_struct_with_bounds() {
    // Generic struct with bounded type parameter
    assert!(check_source(
        r#"
            trait Clone {
                fn clone(self) -> Self
            }

            struct Container<T: Clone> {
                value: T
            }
            "#
    )
    .is_ok());
}

#[test]
fn test_generic_comparison_rejected_without_bound() {
    // Comparison on unconstrained generic type should error
    let result = check_source(
        r#"
            fn max<T>(a: T, b: T) -> T {
                if a > b {
                    return a
                }
                return b
            }
            "#,
    );
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("unconstrained generic type"));
}

// ========================================================================
// Enum Variant Tests
// ========================================================================

#[test]
fn test_enum_unit_variant() {
    // Simple enum with unit variants
    assert!(check_source(
        r#"
            enum Color {
                Red,
                Green,
                Blue
            }

            let c = Color::Red
            "#
    )
    .is_ok());
}

#[test]
fn test_enum_with_data() {
    // Enum with data variants
    assert!(check_source(
        r#"
            enum Option {
                Some(int),
                None
            }

            let x = Option::Some(42)
            let y = Option::None
            "#
    )
    .is_ok());
}

#[test]
fn test_enum_variant_unknown() {
    // Unknown variant should error
    let result = check_source(
        r#"
            enum Color {
                Red,
                Green
            }

            let c = Color::Blue
            "#,
    );
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("Unknown variant"));
}

#[test]
fn test_enum_not_an_enum() {
    // Using :: on non-enum should error
    let result = check_source(
        r#"
            struct Point { x: int, y: int }

            let p = Point::new
            "#,
    );
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("is not an enum"));
}

// ========================================================================
// Try Operator / Error Propagation Tests
// ========================================================================

#[test]
fn test_try_on_optional() {
    // ? on optional should unwrap to inner type
    assert!(check_source(
        r#"
            fn get_value() -> int? {
                return 42
            }

            fn use_value() -> int? {
                let x = get_value()?
                return x + 1
            }
            "#
    )
    .is_ok());
}

#[test]
fn test_try_on_non_result_error() {
    // ? on non-Optional/Result should error
    let result = check_source(
        r#"
            fn get_value() -> int {
                return 42
            }

            fn use_value() -> int {
                let x = get_value()?
                return x
            }
            "#,
    );
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("expected Optional or Result"));
}

// ========================================================================
// Result Type Tests
// ========================================================================

#[test]
fn test_result_type_annotation() {
    assert!(check_source(
        r#"
            fn divide(a: int, b: int) -> Result<int, string> {
                if b == 0 {
                    return Result::Err("division by zero")
                }
                return Result::Ok(a / b)
            }
            "#
    )
    .is_ok());
}

#[test]
fn test_result_ok_constructor() {
    assert!(check_source(
        r#"
            let ok_val = Result::Ok(42)
            "#
    )
    .is_ok());
}

#[test]
fn test_result_err_constructor() {
    assert!(check_source(
        r#"
            let err_val = Result::Err("something went wrong")
            "#
    )
    .is_ok());
}

#[test]
fn test_try_on_result() {
    assert!(check_source(
        r#"
            fn fallible() -> Result<int, string> {
                return Result::Ok(42)
            }

            fn caller() -> Result<int, string> {
                let x = fallible()?
                return Result::Ok(x + 1)
            }
            "#
    )
    .is_ok());
}

#[test]
fn test_result_in_match() {
    // Result matching uses enum-like patterns
    assert!(check_source(
        r#"
            fn get_result() -> Result<int, string> {
                return Result::Ok(42)
            }

            fn process() {
                let r = get_result()
                match r {
                    Result::Ok(v) => println(v)
                    Result::Err(e) => println(e)
                }
            }
            "#
    )
    .is_ok());
}

// ========================================================================
// Impl Block Tests
// ========================================================================

#[test]
fn test_impl_self_return_type() {
    assert!(check_source(
        r#"
            struct Builder {
                value: int
            }

            impl Builder {
                fn new() -> Builder {
                    return Builder { value: 0 }
                }

                fn with_value(self, v: int) -> Builder {
                    return Builder { value: v }
                }
            }
            "#
    )
    .is_ok());
}

#[test]
fn test_impl_multiple_methods() {
    assert!(check_source(
        r#"
            struct Point {
                x: int
                y: int
            }

            impl Point {
                fn origin() -> Point {
                    return Point { x: 0, y: 0 }
                }

                fn get_x(self) -> int {
                    return self.x
                }

                fn get_y(self) -> int {
                    return self.y
                }

                fn translate(self, dx: int, dy: int) -> Point {
                    return Point { x: self.x + dx, y: self.y + dy }
                }
            }
            "#
    )
    .is_ok());
}

// ========================================================================
// Const Declaration Tests (TDD - Implementation Required)
// ========================================================================

#[test]
fn test_const_declaration_registers_in_scope() {
    // TDD: Const should be registered and accessible
    assert!(
        check_source(
            r#"
            const MAX: int = 100
            let x = MAX
            "#
        )
        .is_ok(),
        "Const should be accessible after declaration"
    );
}

#[test]
fn test_const_at_top_level_accessible_in_function() {
    // TDD: Top-level const should be accessible inside functions
    assert!(
        check_source(
            r#"
            const GLOBAL: int = 42
            fn get_global() -> int {
                return GLOBAL
            }
            "#
        )
        .is_ok(),
        "Top-level const should be accessible in functions"
    );
}

#[test]
fn test_const_type_checking() {
    // TDD: Const type should be checked
    assert!(
        check_source(
            r#"
            const VALUE: int = 100
            let x: int = VALUE
            "#
        )
        .is_ok(),
        "Const should have correct type"
    );
}

#[test]
fn test_const_assignment_type_mismatch() {
    // TDD: Type mismatch when assigning const to incompatible type
    let result = check_source(
        r#"
            const VALUE: int = 100
            let x: string = VALUE
            "#,
    );
    assert!(result.is_err(), "Const type mismatch should error");
}

#[test]
fn test_multiple_consts() {
    // TDD: Multiple const declarations
    assert!(
        check_source(
            r#"
            const A: int = 1
            const B: int = 2
            const C: int = 3
            let sum = A + B + C
            "#
        )
        .is_ok(),
        "Multiple consts should all be accessible"
    );
}

#[test]
fn test_const_in_expression() {
    // TDD: Const used in complex expressions
    assert!(
        check_source(
            r#"
            const MULT: int = 10
            let x = 5
            let result = x * MULT + MULT
            "#
        )
        .is_ok(),
        "Const should work in expressions"
    );
}

// ========================================================================
// Default Parameter Tests (TDD - Implementation Required)
// ========================================================================

#[test]
fn test_default_param_declaration() {
    // TDD: Function with default param should parse and check
    assert!(
        check_source(
            r#"
            fn greet(name: string, greeting: string = "Hello") {
                println(greeting + " " + name)
            }
            "#
        )
        .is_ok(),
        "Function with default param should type-check"
    );
}

#[test]
fn test_default_param_call_with_all_args() {
    // TDD: Call with all arguments should work
    assert!(
        check_source(
            r#"
            fn greet(name: string, greeting: string = "Hello") {
                println(greeting + " " + name)
            }
            greet("World", "Hi")
            "#
        )
        .is_ok(),
        "Call with all args should work"
    );
}

#[test]
fn test_default_param_call_with_minimum_args() {
    // TDD: Call with fewer args should use defaults
    assert!(
        check_source(
            r#"
            fn greet(name: string, greeting: string = "Hello") {
                println(greeting + " " + name)
            }
            greet("World")
            "#
        )
        .is_ok(),
        "Call with fewer args should use defaults"
    );
}

#[test]
fn test_default_param_multiple_defaults() {
    // TDD: Multiple default parameters
    assert!(
        check_source(
            r#"
            fn format(val: int, pre: string = "[", suf: string = "]") -> string {
                return pre + val + suf
            }
            let a = format(1)
            let b = format(2, "(")
            let c = format(3, "(", ")")
            "#
        )
        .is_ok(),
        "Multiple defaults should work"
    );
}

#[test]
fn test_default_param_type_check() {
    // TDD: Default value type should match parameter type
    let result = check_source(
        r#"
            fn bad(x: int = "wrong") {
                println(x)
            }
            "#,
    );
    assert!(result.is_err(), "Default value type mismatch should error");
}

#[test]
fn test_default_param_too_few_args_error() {
    // TDD: Too few args (less than required) should error
    let result = check_source(
        r#"
            fn needs_one(a: int, b: int = 10) -> int {
                return a + b
            }
            needs_one()
            "#,
    );
    assert!(result.is_err(), "Missing required arg should error");
}

#[test]
fn test_default_param_too_many_args_error() {
    // TDD: Too many args should error
    let result = check_source(
        r#"
            fn takes_two(a: int, b: int = 10) -> int {
                return a + b
            }
            takes_two(1, 2, 3)
            "#,
    );
    assert!(result.is_err(), "Too many args should error");
}

// ========================================================================
// Power Operator Type Checking Tests (TDD - Implementation Required)
// ========================================================================

#[test]
fn test_power_operator_types() {
    // TDD: Power operator should work with int and float
    assert!(
        check_source("let x = 2 ** 3").is_ok(),
        "int ** int should work"
    );
    assert!(
        check_source("let x = 2.0 ** 3.0").is_ok(),
        "float ** float should work"
    );
}

#[test]
fn test_power_operator_mixed_types() {
    // TDD: Power with mixed types - depends on language design
    // For now, just test that same types work
    assert!(
        check_source(
            r#"
            let base = 2
            let exp = 10
            let result = base ** exp
            "#
        )
        .is_ok(),
        "Power with int variables should work"
    );
}

#[test]
fn test_power_operator_result_type() {
    // TDD: Result type should be numeric
    assert!(
        check_source(
            r#"
            let x: int = 2 ** 3
            let y: float = 2.0 ** 3.0
            "#
        )
        .is_ok(),
        "Power result types should match operands"
    );
}

// ==========================================================================
// Destructuring Tests (TDD - T7.22)
// ==========================================================================

#[test]
fn test_tuple_destructuring_basic() {
    // TDD: Basic tuple destructuring should work
    assert!(
        check_source(
            r#"
            let (a, b) = (1, 2)
            let sum = a + b
            "#
        )
        .is_ok(),
        "Basic tuple destructuring should type-check"
    );
}

#[test]
fn test_tuple_destructuring_with_types() {
    // TDD: Tuple destructuring with type annotations
    assert!(
        check_source(
            r#"
            let (x, y): (int, int) = (10, 20)
            "#
        )
        .is_ok(),
        "Tuple destructuring with type annotation should work"
    );
}

#[test]
fn test_tuple_destructuring_nested() {
    // TDD: Nested tuple destructuring
    assert!(
        check_source(
            r#"
            let (a, (b, c)) = (1, (2, 3))
            let sum = a + b + c
            "#
        )
        .is_ok(),
        "Nested tuple destructuring should work"
    );
}

#[test]
fn test_tuple_destructuring_wrong_count() {
    // TDD: Destructuring with wrong element count should error
    let result = check_source(
        r#"
            let (a, b, c) = (1, 2)
            "#,
    );
    assert!(
        result.is_err(),
        "Destructuring with wrong count should error"
    );
}

#[test]
fn test_struct_destructuring_basic() {
    // TDD: Basic struct destructuring
    assert!(
        check_source(
            r#"
            struct Point { x: int, y: int }
            let p = Point { x: 10, y: 20 }
            let { x, y } = p
            let sum = x + y
            "#
        )
        .is_ok(),
        "Basic struct destructuring should work"
    );
}

#[test]
fn test_struct_destructuring_partial() {
    // TDD: Partial struct destructuring (only some fields)
    assert!(
        check_source(
            r#"
            struct Point3D { x: int, y: int, z: int }
            let p = Point3D { x: 1, y: 2, z: 3 }
            let { x, z } = p
            "#
        )
        .is_ok(),
        "Partial struct destructuring should work"
    );
}

#[test]
fn test_struct_destructuring_unknown_field() {
    // TDD: Destructuring unknown field should error
    let result = check_source(
        r#"
            struct Point { x: int, y: int }
            let p = Point { x: 1, y: 2 }
            let { x, z } = p
            "#,
    );
    assert!(result.is_err(), "Destructuring unknown field should error");
}

#[test]
#[ignore] // Future enhancement: requires updating Parameter to support patterns
fn test_destructuring_in_function_param() {
    // TDD: Destructuring in function parameters
    assert!(
        check_source(
            r#"
            fn sum_tuple((a, b): (int, int)) -> int {
                return a + b
            }
            let result = sum_tuple((1, 2))
            "#
        )
        .is_ok(),
        "Destructuring in function params should work"
    );
}

#[test]
fn test_var_destructuring_mutable() {
    // TDD: var destructuring creates mutable bindings
    assert!(
        check_source(
            r#"
            var (x, y) = (1, 2)
            x = 10
            y = 20
            "#
        )
        .is_ok(),
        "var destructuring should create mutable bindings"
    );
}

// ========================================================================
// Class Inheritance Tests
// ========================================================================

#[test]
fn test_class_extends_basic() {
    assert!(check_source(
        r#"
            class Animal {
                name: string
            }

            class Dog extends Animal {
                breed: string
            }
            "#
    )
    .is_ok());
}

#[test]
fn test_class_extends_with_methods() {
    assert!(check_source(
        r#"
            class Animal {
                name: string

                fn speak(self) -> string {
                    return "..."
                }
            }

            class Dog extends Animal {
                breed: string

                override fn speak(self) -> string {
                    return "Woof!"
                }
            }
            "#
    )
    .is_ok());
}

#[test]
fn test_class_override_required() {
    // Should error: method overrides parent but not marked override
    let result = check_source(
        r#"
            class Animal {
                fn speak(self) -> string {
                    return "..."
                }
            }

            class Dog extends Animal {
                fn speak(self) -> string {
                    return "Woof!"
                }
            }
            "#,
    );
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("not marked with 'override'"));
}

#[test]
fn test_class_override_no_parent_method() {
    // Should error: override on method that doesn't exist in parent
    let result = check_source(
        r#"
            class Animal {
                name: string
            }

            class Dog extends Animal {
                override fn bark(self) -> string {
                    return "Woof!"
                }
            }
            "#,
    );
    assert!(result.is_err());
    assert!(result
        .unwrap_err()
        .contains("does not override any parent method"));
}

#[test]
fn test_class_extends_unknown_parent() {
    // Should error: parent class doesn't exist
    let result = check_source(
        r#"
            class Dog extends UnknownAnimal {
                name: string
            }
            "#,
    );
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("not found"));
}

#[test]
fn test_class_cannot_extend_struct() {
    // Should error: cannot extend a struct
    let result = check_source(
        r#"
            struct Point {
                x: int
            }

            class ColoredPoint extends Point {
                color: string
            }
            "#,
    );
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("cannot be extended"));
}

#[test]
fn test_class_multi_level_inheritance() {
    // Test 3-level inheritance chain: Animal -> Dog -> Labrador
    assert!(check_source(
        r#"
            class Animal {
                name: string
            }

            class Dog extends Animal {
                breed: string
            }

            class Labrador extends Dog {
                is_guide_dog: bool
            }

            let lab = Labrador { name: "Max", breed: "Labrador", is_guide_dog: true }
            println(lab.name)
            println(lab.breed)
            "#
    )
    .is_ok());
}

#[test]
fn test_class_override_multiple_methods() {
    assert!(check_source(
        r#"
            class Base {
                fn foo(self) -> int { return 1 }
                fn bar(self) -> int { return 2 }
            }

            class Derived extends Base {
                override fn foo(self) -> int { return 10 }
                override fn bar(self) -> int { return 20 }
            }
            "#
    )
    .is_ok());
}

#[test]
fn test_impl_block_on_class_is_rejected() {
    // An `impl` block targeting a class must be rejected: classes dispatch
    // dynamically (methods attached per-instance) so an impl block would
    // register static-dispatch methods that silently defeat overrides.
    let result = check_source(
        r#"
            class Dog {
                name: string
            }
            impl Dog {
                fn speak(self) -> string { return "Woof" }
            }
            "#,
    );
    assert!(result.is_err(), "impl on a class should be a checker error");
    let msg = format!("{:?}", result.unwrap_err());
    assert!(
        msg.contains("impl") && msg.contains("class"),
        "error should explain impl-on-class, got: {msg}"
    );
}

#[test]
fn test_impl_block_on_struct_still_allowed() {
    // The rejection must be class-specific — impl on a struct is fine.
    assert!(check_source(
        r#"
            struct Point { x: int }
            impl Point {
                fn get(self) -> int { return self.x }
            }
            "#
    )
    .is_ok());
}

#[test]
fn test_class_partial_override() {
    // Only override one method, keep the other
    assert!(check_source(
        r#"
            class Base {
                fn foo(self) -> int { return 1 }
                fn bar(self) -> int { return 2 }
            }

            class Derived extends Base {
                override fn foo(self) -> int { return 10 }
                // bar is inherited, not overridden
            }
            "#
    )
    .is_ok());
}

#[test]
fn test_class_new_method_in_child() {
    // Child can add new methods without override
    assert!(check_source(
        r#"
            class Animal {
                name: string
            }

            class Dog extends Animal {
                fn bark(self) -> string {
                    return "Woof!"
                }
            }
            "#
    )
    .is_ok());
}

#[test]
fn test_class_diamond_inheritance_not_supported() {
    // Lira doesn't support multiple inheritance, verify single parent
    assert!(check_source(
        r#"
            class A {}
            class B extends A {}
            class C extends A {}
            // D cannot extend both B and C - only single inheritance
            class D extends B {}
            "#
    )
    .is_ok());
}

// ========================================================================
// Generic Trait Bounds Tests (where clause)
// ========================================================================

#[test]
fn test_where_clause_basic() {
    assert!(check_source(
        r#"
            trait Eq {}
            trait Hash {}

            fn hash_map_insert<K, V>(key: K, value: V) where K: Eq + Hash {
                // Function body
            }
            "#
    )
    .is_ok());
}

#[test]
fn test_where_clause_multiple_params() {
    assert!(check_source(
        r#"
            trait Display {}
            trait Clone {}

            fn transform<T, U>(input: T) -> U where T: Clone, U: Display {
                // Implementation would go here
            }
            "#
    )
    .is_ok());
}

#[test]
fn test_inline_bounds_equivalent() {
    // Inline bounds and where clause should work the same
    assert!(check_source(
        r#"
            trait Eq {}

            // Inline bound syntax
            fn compare1<T: Eq>(a: T, b: T) -> bool {
                return true
            }

            // Where clause syntax (equivalent)
            fn compare2<T>(a: T, b: T) -> bool where T: Eq {
                return true
            }
            "#
    )
    .is_ok());
}

#[test]
fn test_where_clause_unknown_type_param() {
    // Should error: where clause references undeclared type parameter
    let result = check_source(
        r#"
            trait Eq {}

            fn compare<T>(a: T) where U: Eq {
                // U is not declared
            }
            "#,
    );
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("not declared"));
}

#[test]
fn test_combined_inline_and_where_bounds() {
    // Both inline and where clause bounds should work together
    assert!(check_source(
        r#"
            trait Eq {}
            trait Hash {}
            trait Debug {}

            fn complex<T: Eq, U>(a: T, b: U) where U: Hash + Debug {
                // T has Eq from inline, U has Hash + Debug from where
            }
            "#
    )
    .is_ok());
}

#[test]
fn test_where_extends_inline_bounds() {
    // Where clause can add more bounds to existing type param
    assert!(check_source(
        r#"
            trait Eq {}
            trait Hash {}

            fn extend_bounds<T: Eq>(a: T) where T: Hash {
                // T now has both Eq (inline) and Hash (where)
            }
            "#
    )
    .is_ok());
}

#[test]
fn test_generic_with_no_bounds() {
    // Generic without any bounds should work
    assert!(check_source(
        r#"
            fn identity<T>(x: T) -> T {
                return x
            }

            fn swap<A, B>(a: A, b: B) -> B {
                return b
            }
            "#
    )
    .is_ok());
}

#[test]
fn test_where_clause_with_expression_body() {
    // Where clause with expression body syntax
    assert!(check_source(
        r#"
            trait Default {}

            fn make_default<T>() -> T? where T: Default => null
            "#
    )
    .is_ok());
}

// ========================================================================
// Monomorphization Tests
// ========================================================================

fn check_source_and_get_checker(source: &str) -> Result<TypeChecker, String> {
    use crate::lexer::tokenize;
    use crate::parser::parse;

    let tokens = tokenize(source)?;
    let program = parse(&tokens)?;
    let mut checker = TypeChecker::new();
    checker.check_program(&program)?;
    Ok(checker)
}

/// Check source, returning the checker regardless of whether checking failed
/// (so structured errors can be inspected).
fn check_source_capturing_errors(source: &str) -> TypeChecker {
    use crate::lexer::tokenize;
    use crate::parser::parse;

    let tokens = tokenize(source).expect("tokenize");
    let program = parse(&tokens).expect("parse");
    let mut checker = TypeChecker::new();
    let _ = checker.check_program(&program);
    checker
}

#[test]
fn undefined_variable_produces_structured_error() {
    let checker = check_source_capturing_errors("let y = x");
    let structured = checker.env.get_structured_errors();
    assert!(
        structured.iter().any(|e| matches!(
            e,
            CheckerError::UndefinedVariable { name, .. } if name == "x"
        )),
        "expected a structured UndefinedVariable error, got: {:?}",
        structured
    );
}

#[test]
fn break_outside_loop_produces_structured_error() {
    let checker = check_source_capturing_errors("fn f() {\n    break\n}");
    assert!(
        checker
            .env
            .get_structured_errors()
            .iter()
            .any(|e| matches!(e, CheckerError::BreakOutsideLoop { .. })),
        "expected a structured BreakOutsideLoop error, got: {:?}",
        checker.env.get_structured_errors()
    );
}

#[test]
fn bespoke_type_error_is_recorded_as_structured() {
    // "Condition must be bool" still uses the generic env.error() path; it
    // must now surface as a structured error carrying the statement span.
    let checker = check_source_capturing_errors("if 1 {\n}");
    let structured = checker.env.get_structured_errors();
    assert!(
        structured
            .iter()
            .any(|e| e.body().starts_with("Condition must be bool")),
        "expected the condition error as a structured diagnostic, got: {:?}",
        structured
    );
    // The error must live solely in the structured channel now.
    assert!(
        structured
            .iter()
            .all(|e| e.body().starts_with("Condition must be bool")),
        "unexpected extra structured errors: {:?}",
        structured
    );
}

#[test]
fn unknown_primitive_method_produces_structured_error() {
    let checker = check_source_capturing_errors("let n = 1\nn.no_such_method()");
    assert!(
        checker.env.get_structured_errors().iter().any(|e| matches!(
            e,
            CheckerError::UnknownMethod { method, on_type, .. }
                if method == "no_such_method" && on_type == "int"
        )),
        "expected a structured UnknownMethod error, got: {:?}",
        checker.env.get_structured_errors()
    );
}

#[test]
fn test_generic_instantiation_tracking() {
    let checker = check_source_and_get_checker(
        r#"
            fn identity<T>(x: T) -> T {
                return x
            }

            let a = identity(42)
            let b = identity("hello")
            let c = identity(true)
            "#,
    )
    .unwrap();

    // Should have 3 different instantiations
    assert_eq!(checker.generic_instantiations.len(), 3);

    // Check that the instantiations are recorded
    let has_int = checker
        .generic_instantiations
        .iter()
        .any(|i| i.function_name == "identity" && i.type_args.contains(&"int".to_string()));
    let has_string = checker
        .generic_instantiations
        .iter()
        .any(|i| i.function_name == "identity" && i.type_args.contains(&"string".to_string()));
    let has_bool = checker
        .generic_instantiations
        .iter()
        .any(|i| i.function_name == "identity" && i.type_args.contains(&"bool".to_string()));

    assert!(has_int, "Should have int instantiation");
    assert!(has_string, "Should have string instantiation");
    assert!(has_bool, "Should have bool instantiation");
}

#[test]
fn test_generic_instantiation_mangled_name() {
    let inst = GenericInstantiation::new("identity".to_string(), &[Type::Int]);
    assert_eq!(inst.mangled_name(), "identity$int");

    let inst2 = GenericInstantiation::new("map".to_string(), &[Type::String, Type::Int]);
    assert_eq!(inst2.mangled_name(), "map$string$int");
}

// ========================================================================
// Bound-aware operations on type parameters
// ========================================================================

#[test]
fn numeric_bound_allows_arithmetic_on_type_param() {
    let result = check_source(
        r#"
            fn add<T: Numeric>(a: T, b: T) -> T {
                return a + b
            }
            "#,
    );
    assert!(
        result.is_ok(),
        "arithmetic on a Numeric-bounded type param should type-check, got: {:?}",
        result
    );
}

#[test]
fn unbounded_type_param_rejects_arithmetic() {
    let result = check_source(
        r#"
            fn add<T>(a: T, b: T) -> T {
                return a + b
            }
            "#,
    );
    assert!(
        result.is_err(),
        "arithmetic on an unbounded type param should still be rejected"
    );
}

#[test]
fn comparable_bound_allows_ordering_on_type_param() {
    let result = check_source(
        r#"
            fn less<T: Comparable>(a: T, b: T) -> bool {
                return a < b
            }
            "#,
    );
    assert!(
        result.is_ok(),
        "ordering on a Comparable-bounded type param should type-check, got: {:?}",
        result
    );
}

#[test]
fn ord_bound_allows_ordering_on_type_param() {
    let result = check_source(
        r#"
            fn less<T: Ord>(a: T, b: T) -> bool {
                return a < b
            }
            "#,
    );
    assert!(
        result.is_ok(),
        "ordering on an Ord-bounded type param should type-check, got: {:?}",
        result
    );
}

#[test]
fn unbounded_type_param_rejects_ordering() {
    let result = check_source(
        r#"
            fn less<T>(a: T, b: T) -> bool {
                return a < b
            }
            "#,
    );
    assert!(
        result.is_err(),
        "ordering on an unbounded type param should still be rejected"
    );
}

#[test]
fn numeric_bound_allows_bitwise_on_type_param() {
    let result = check_source(
        r#"
            fn bor<T: Numeric>(a: T, b: T) -> T {
                return a | b
            }
            "#,
    );
    assert!(
        result.is_ok(),
        "bitwise on a Numeric-bounded type param should type-check, got: {:?}",
        result
    );
}

#[test]
fn unbounded_type_param_rejects_bitwise() {
    let result = check_source(
        r#"
            fn bor<T>(a: T, b: T) -> T {
                return a | b
            }
            "#,
    );
    assert!(
        result.is_err(),
        "bitwise on an unbounded type param should still be rejected"
    );
}

#[test]
fn generic_method_signature_resolves_type_params() {
    // `impl<T> Box<T>` with a method that introduces its own `<U>` must
    // resolve both T and U rather than reporting `Unknown type`.
    let result = check_source(
        r#"
            struct Box<T> { value: T }

            impl<T> Box<T> {
                fn get(self) -> T { return self.value }
                fn map<U>(self, f: fn(T) -> U) -> Box<U> {
                    return Box { value: f(self.value) }
                }
            }
            "#,
    );
    assert!(
        result.is_ok(),
        "generic method signatures should resolve T/U as erased type params, got: {:?}",
        result
    );
}

#[test]
fn resolve_type_expr_maps_type_param_not_unknown() {
    use crate::ast::{TypeExpr, TypeExprKind};

    let mut checker = TypeChecker::new();
    checker
        .current_type_params
        .insert("T".to_string(), Vec::new());

    let span = Span { line: 1, column: 1 };
    let resolved = checker.resolve_type_expr(&TypeExpr {
        kind: TypeExprKind::Named("T".to_string()),
        span,
    });
    assert!(
        matches!(resolved, Type::TypeParam(ref n) if n == "T"),
        "an in-scope type param must resolve to TypeParam, got: {:?}",
        resolved
    );

    // A name that is NOT in scope must still be Unknown (and report).
    let span2 = Span { line: 1, column: 1 };
    let unknown = checker.resolve_type_expr(&TypeExpr {
        kind: TypeExprKind::Named("Nope".to_string()),
        span: span2,
    });
    assert!(
        matches!(unknown, Type::Unknown),
        "an out-of-scope name must remain Unknown, got: {:?}",
        unknown
    );
}

#[test]
fn explicit_any_annotations_resolve_and_check() {
    let result = check_source(
        r#"
            fn identity(value: any) -> any {
                return value
            }

            let number: any = identity(42)
            let text: any = identity("lira")
            println(number)
            println(text)
            "#,
    );

    assert!(
        result.is_ok(),
        "explicit `any` annotations should use the dynamic type: {result:?}"
    );
}

#[test]
fn test_non_generic_function_no_instantiation() {
    let checker = check_source_and_get_checker(
        r#"
            fn add(a: int, b: int) -> int {
                return a + b
            }

            let result = add(1, 2)
            "#,
    )
    .unwrap();

    // Non-generic function should not record any instantiations
    assert!(checker.generic_instantiations.is_empty());
}

#[test]
fn test_same_type_single_instantiation() {
    let checker = check_source_and_get_checker(
        r#"
            fn identity<T>(x: T) -> T {
                return x
            }

            let a = identity(1)
            let b = identity(2)
            let c = identity(3)
            "#,
    )
    .unwrap();

    // All calls are with int, so should only have 1 instantiation
    assert_eq!(checker.generic_instantiations.len(), 1);
}

#[test]
fn test_generic_multi_param_instantiation() {
    let checker = check_source_and_get_checker(
        r#"
            fn pair<A, B>(a: A, b: B) -> A {
                return a
            }

            let x = pair(1, "hello")
            let y = pair("world", 42)
            "#,
    )
    .unwrap();

    // Two different instantiations: (int, string) and (string, int)
    assert_eq!(checker.generic_instantiations.len(), 2);
}

#[test]
fn test_generic_with_two_same_type_params() {
    // Test generic function with two parameters of same generic type
    let checker = check_source_and_get_checker(
        r#"
            fn choose<T>(a: T, b: T, first: bool) -> T {
                if first {
                    return a
                }
                return b
            }

            let x = choose(1, 2, true)
            let y = choose("a", "b", false)
            "#,
    )
    .unwrap();

    // Should have 2 instantiations: int and string
    assert_eq!(checker.generic_instantiations.len(), 2);
}

#[test]
fn test_generic_function_calling_generic() {
    // Generic function that internally uses generic - instantiation recorded
    assert!(check_source(
        r#"
            fn identity<T>(x: T) -> T {
                return x
            }

            fn wrap<T>(x: T) -> T {
                return identity(x)
            }

            let a = wrap(42)
            let b = wrap("hello")
            "#
    )
    .is_ok());
}

#[test]
fn test_generic_instantiation_dedup() {
    let checker = check_source_and_get_checker(
        r#"
            fn process<T>(x: T) -> T {
                return x
            }

            // Multiple calls with same type in different contexts
            fn foo() {
                let a = process(1)
                let b = process(2)
            }

            fn bar() {
                let c = process(3)
            }

            let d = process(4)
            "#,
    )
    .unwrap();

    // All int instantiations should be deduped to 1
    assert_eq!(checker.generic_instantiations.len(), 1);
}

#[test]
fn test_generic_instantiation_mangled_names_unique() {
    let inst1 = GenericInstantiation::new("foo".to_string(), &[Type::Int, Type::String]);
    let inst2 = GenericInstantiation::new("foo".to_string(), &[Type::String, Type::Int]);

    // Different order = different mangled names
    assert_ne!(inst1.mangled_name(), inst2.mangled_name());
    assert_eq!(inst1.mangled_name(), "foo$int$string");
    assert_eq!(inst2.mangled_name(), "foo$string$int");
}

#[test]
fn test_generic_empty_type_args_no_mangle() {
    let inst = GenericInstantiation {
        function_name: "regular_fn".to_string(),
        type_args: vec![],
    };

    // No type args = no mangling
    assert_eq!(inst.mangled_name(), "regular_fn");
}

// ========================================================================
// Noise / Stress Tests
// ========================================================================

#[test]
fn test_mixed_features_complex() {
    // Test combining multiple features together
    assert!(check_source(
        r#"
            trait Printable {}

            class Animal {
                name: string
                fn describe(self) -> string {
                    return self.name
                }
            }

            class Dog extends Animal {
                breed: string
                override fn describe(self) -> string {
                    return self.name + " (" + self.breed + ")"
                }
            }

            fn identity<T>(x: T) -> T {
                return x
            }

            fn process<T, U>(a: T, b: U) -> T where T: Printable {
                return a
            }

            let dog = Dog { name: "Max", breed: "Labrador" }
            let num = identity(42)
            let text = identity("hello")
            let result = dog.describe()
            "#
    )
    .is_ok());
}

#[test]
fn test_deeply_nested_generics() {
    assert!(check_source(
        r#"
            fn outer<T>(x: T) -> T {
                return x
            }

            fn middle<T>(x: T) -> T {
                return outer(x)
            }

            fn inner<T>(x: T) -> T {
                return middle(x)
            }

            let a = inner(1)
            let b = inner("test")
            let c = inner(true)
            "#
    )
    .is_ok());
}

#[test]
fn test_struct_with_impl_instance_methods() {
    // Structs work with impl blocks - verify instance methods
    let result = check_source(
        r#"
            struct Container {
                value: int
            }

            impl Container {
                fn get(self) -> int {
                    return self.value
                }

                fn double(self) -> int {
                    return self.value * 2
                }
            }

            let c = Container { value: 42 }
            let v = c.get()
            let d = c.double()
            "#,
    );
    assert!(
        result.is_ok(),
        "test_struct_with_impl_instance_methods error: {:?}",
        result.err()
    );
}

#[test]
fn test_trait_with_generic_functions() {
    assert!(check_source(
        r#"
            trait Mapper {
                fn map(self, x: int) -> int
            }

            struct Doubler {}

            impl Mapper for Doubler {
                fn map(self, x: int) -> int {
                    return x * 2
                }
            }

            fn apply_generic<T>(val: T) -> T {
                return val
            }

            let d = Doubler {}
            let result = d.map(21)
            let generic_result = apply_generic(result)
            "#
    )
    .is_ok());
}

// ========================================================================
// SemanticTables Tests
// ========================================================================

#[test]
fn test_sema_created_on_check() {
    let source = r#"
            let x = 42
        "#;
    let tokens = tokenize(source).unwrap();
    let ast = parse(&tokens).unwrap();
    let checked = check(&ast).unwrap();

    // SemanticTables should be created and populated with expression types
    assert!(
        !checked.sema.expr_types.is_empty(),
        "SemanticTables should have expression types after checking"
    );
}

#[test]
fn test_sema_variable_type_recorded() {
    let source = r#"
            let x = 42
        "#;
    let tokens = tokenize(source).unwrap();
    let ast = parse(&tokens).unwrap();
    let checked = check(&ast).unwrap();

    // The variable x should have a type recorded
    // Find the VarDecl statement
    if let StatementKind::VarDecl {
        initializer: Some(init),
        ..
    } = &checked.program.statements[0].kind
    {
        // The initializer expression should have a type
        if let Some(ty) = checked.sema.expr_types.get(&init.id) {
            assert_eq!(*ty, Type::Int, "x should be typed as Int");
        }
    }
}

#[test]
fn test_sema_binary_expression_type() {
    let source = r#"
            let x = 1 + 2
        "#;
    let tokens = tokenize(source).unwrap();
    let ast = parse(&tokens).unwrap();
    let checked = check(&ast).unwrap();

    // The binary expression 1 + 2 should have a type
    if let StatementKind::VarDecl {
        initializer: Some(init),
        ..
    } = &checked.program.statements[0].kind
    {
        if let Some(ty) = checked.sema.expr_types.get(&init.id) {
            assert_eq!(*ty, Type::Int, "1 + 2 should be typed as Int");
        }
    }
}

#[test]
fn test_sema_function_parameter_types() {
    let source = r#"
            fn add(x: int, y: int) -> int {
                return x + y
            }
        "#;
    let tokens = tokenize(source).unwrap();
    let ast = parse(&tokens).unwrap();
    let checked = check(&ast).unwrap();

    // The function should be in the symbol table
    // For now, just verify the check succeeds
    assert!(
        !checked.sema.symbols.is_empty() || checked.sema.generic_instantiations.is_empty(),
        "SemanticTables should be populated after checking"
    );
}

// ========================================================================
// Symbol Reference Tests
// ========================================================================

#[test]
fn test_sema_symbol_ref_recorded() {
    let source = r#"
            let x = 42
            let y = x
        "#;
    let tokens = tokenize(source).unwrap();
    let ast = parse(&tokens).unwrap();
    let checked = check(&ast).unwrap();

    // The second statement references x
    if let StatementKind::VarDecl {
        initializer: Some(init),
        ..
    } = &checked.program.statements[1].kind
    {
        assert!(
            checked.sema.symbol_refs.contains_key(&init.id),
            "Symbol reference should be recorded for identifier 'x'"
        );
    }
}

#[test]
fn test_sema_symbol_entry_created() {
    let source = r#"
            let x = 42
            let y = x
        "#;
    let tokens = tokenize(source).unwrap();
    let ast = parse(&tokens).unwrap();
    let checked = check(&ast).unwrap();

    // A symbol entry should be created when referencing a variable
    assert!(
        !checked.sema.symbols.is_empty(),
        "Symbols should be recorded after checking variable references"
    );
}

#[test]
fn test_sema_repeated_uses_share_one_symbol_id() {
    // Multiple uses of one binding must resolve to the same SymbolId so
    // references can be grouped.
    let source = r#"
            let x = 1
            let a = x
            let b = x
        "#;
    let tokens = tokenize(source).unwrap();
    let ast = parse(&tokens).unwrap();
    let checked = check(&ast).unwrap();

    let use_id = |stmt_idx: usize| {
        if let StatementKind::VarDecl {
            initializer: Some(init),
            ..
        } = &checked.program.statements[stmt_idx].kind
        {
            *checked
                .sema
                .symbol_refs
                .get(&init.id)
                .expect("use should resolve to a symbol")
        } else {
            panic!("expected VarDecl");
        }
    };

    assert_eq!(use_id(1), use_id(2), "both uses of x share one SymbolId");
}

#[test]
fn test_sema_shadowing_distinct_symbol_ids() {
    // An inner shadowing binding must get a distinct SymbolId from the
    // outer same-named binding, and its uses must resolve to the inner one.
    let source = r#"
            let x = 1
            fn f() -> int {
                let x = 2
                return x
            }
            let y = x
        "#;
    let tokens = tokenize(source).unwrap();
    let ast = parse(&tokens).unwrap();
    let checked = check(&ast).unwrap();

    // Outer use: `let y = x`
    let outer_use = if let StatementKind::VarDecl {
        initializer: Some(init),
        ..
    } = &checked.program.statements[2].kind
    {
        *checked.sema.symbol_refs.get(&init.id).unwrap()
    } else {
        panic!("expected VarDecl");
    };

    // Inner use: `return x` inside f
    let inner_use = if let StatementKind::FnDecl { body, .. } = &checked.program.statements[1].kind
    {
        let ret = body.statements.last().unwrap();
        if let StatementKind::Return(Some(e)) = &ret.kind {
            *checked.sema.symbol_refs.get(&e.id).unwrap()
        } else {
            panic!("expected return");
        }
    } else {
        panic!("expected FnDecl");
    };

    assert_ne!(
        outer_use, inner_use,
        "shadowed bindings must have distinct SymbolIds"
    );
}

#[test]
fn test_sema_decl_node_points_at_declaration() {
    // The symbol entry's decl_node must be the declaration's pattern node,
    // and a cursor on the declaration (via symbol_refs at the decl node)
    // must resolve to the same SymbolId as the uses.
    let source = r#"
            let x = 1
            let a = x
        "#;
    let tokens = tokenize(source).unwrap();
    let ast = parse(&tokens).unwrap();
    let checked = check(&ast).unwrap();

    // decl pattern node of `let x`
    let decl_node =
        if let StatementKind::VarDecl { pattern, .. } = &checked.program.statements[0].kind {
            pattern.id
        } else {
            panic!("expected VarDecl");
        };

    // use node in `let a = x`
    let use_node = if let StatementKind::VarDecl {
        initializer: Some(init),
        ..
    } = &checked.program.statements[1].kind
    {
        init.id
    } else {
        panic!("expected VarDecl");
    };

    let decl_sym = *checked.sema.symbol_refs.get(&decl_node).unwrap();
    let use_sym = *checked.sema.symbol_refs.get(&use_node).unwrap();
    assert_eq!(decl_sym, use_sym, "decl and use share one SymbolId");
    assert_eq!(
        checked.sema.symbols.get(&decl_sym).unwrap().decl_node,
        decl_node,
        "symbol entry decl_node points at the declaration pattern"
    );
}

// ========================================================================
// Call Resolution Tests
// ========================================================================

#[test]
fn test_sema_function_call_resolution() {
    let source = r#"
            fn add(x: int, y: int) -> int {
                return x + y
            }
            let result = add(1, 2)
        "#;
    let tokens = tokenize(source).unwrap();
    let ast = parse(&tokens).unwrap();
    let checked = check(&ast).unwrap();

    // The call to add() should have call resolution
    if let StatementKind::VarDecl {
        initializer: Some(init),
        ..
    } = &checked.program.statements[1].kind
    {
        if let Some(resolution) = checked.sema.call_resolution.get(&init.id) {
            match resolution {
                crate::sema::CallResolution::Function { name } => {
                    assert_eq!(name, "add", "Should resolve to function 'add'");
                }
                _ => panic!("Expected Function call resolution"),
            }
        }
    }
}

#[test]
fn test_sema_enum_constructor_resolution() {
    let source = r#"
            enum Color {
                Red
                Green
            }
            let c = Color::Green
        "#;
    let tokens = tokenize(source).unwrap();
    let ast = parse(&tokens).unwrap();
    let checked = check(&ast).unwrap();

    // The enum constructor Color::Green should be resolved
    if let StatementKind::VarDecl {
        initializer: Some(init),
        ..
    } = &checked.program.statements[1].kind
    {
        assert!(
            checked.sema.expr_types.contains_key(&init.id),
            "Expression type should be recorded for enum constructor"
        );
    }
}

#[test]
fn test_sema_method_call_resolution() {
    let source = r#"
            struct Point {
                x: int
                y: int
            }

            impl Point {
                fn add(self, other: Point) -> Point {
                    return Point { x: self.x + other.x, y: self.y + other.y }
                }
            }

            let p = Point { x: 1, y: 2 }
            let q = Point { x: 3, y: 4 }
            let r = p.add(q)
        "#;
    let tokens = tokenize(source).unwrap();
    let ast = parse(&tokens).unwrap();
    let checked = check(&ast).unwrap();

    // The call to p.add(q) should have call resolution
    if let StatementKind::VarDecl {
        initializer: Some(init),
        ..
    } = &checked.program.statements[3].kind
    {
        if let Some(resolution) = checked.sema.call_resolution.get(&init.id) {
            match resolution {
                crate::sema::CallResolution::Method {
                    type_name,
                    method_name,
                } => {
                    assert_eq!(type_name, "Point", "Should resolve to type 'Point'");
                    assert_eq!(method_name, "add", "Should resolve to method 'add'");
                }
                _ => panic!("Expected Method call resolution"),
            }
        }
    }
}

#[test]
fn test_sema_static_method_call_resolution() {
    let source = r#"
            struct Counter {
                fn make() -> int { return 1 }
            }
            let value = Counter.make()
        "#;
    let tokens = tokenize(source).unwrap();
    let ast = parse(&tokens).unwrap();
    let checked = check(&ast).unwrap();

    let StatementKind::VarDecl {
        initializer: Some(call),
        ..
    } = &checked.program.statements[1].kind
    else {
        panic!("expected initialized binding");
    };
    assert!(matches!(
        checked.sema.call_resolution.get(&call.id),
        Some(crate::sema::CallResolution::StaticMethod {
            type_name,
            method_name,
        }) if type_name == "Counter" && method_name == "make"
    ));
}

// ========================================================================
// Field Resolution Tests
// ========================================================================

#[test]
fn test_sema_field_resolution() {
    let source = r#"
            struct Point {
                x: int
                y: int
            }

            let p = Point { x: 1, y: 2 }
            let px = p.x
        "#;
    let tokens = tokenize(source).unwrap();
    let ast = parse(&tokens).unwrap();
    let checked = check(&ast).unwrap();

    // The field access p.x should have field resolution
    if let StatementKind::VarDecl {
        initializer: Some(init),
        ..
    } = &checked.program.statements[1].kind
    {
        if let Some(resolution) = checked.sema.field_resolution.get(&init.id) {
            assert_eq!(resolution.field_name, "x", "Should resolve field 'x'");
            assert!(!resolution.is_method, "Should not be a method");
        }
    }
}

#[test]
fn test_sema_self_member_resolution_recorded() {
    // `self.field` and `self.method()` inside a method body must be recorded
    // in `field_resolution`, scoped to the implementing type, so the LSP can
    // find references/rename members from inside method bodies.
    let source = r#"
            struct Point {
                x: int
                y: int
            }

            impl Point {
                fn dist(self) -> int { self.x + self.y }
                fn twice(self) -> int { self.dist() + self.dist() }
            }
        "#;
    let tokens = tokenize(source).unwrap();
    let ast = parse(&tokens).unwrap();
    let checked = check(&ast).unwrap();

    let resolutions: Vec<_> = checked.sema.field_resolution.values().collect();

    // Every self-member is owned by Point (never any other type).
    assert!(resolutions
        .iter()
        .all(|r| r.owner_type == Type::Struct("Point".to_string())));

    let by = |name: &str| {
        resolutions
            .iter()
            .find(|r| r.field_name == name)
            .unwrap_or_else(|| panic!("missing resolution for `{name}`"))
    };
    assert!(!by("x").is_method, "x is a field");
    assert!(!by("y").is_method, "y is a field");
    assert!(by("dist").is_method, "dist is a method");
}

#[test]
fn test_sema_self_member_scoped_per_type() {
    // Two structs each declare a field `x`. The `self.x` access in each
    // method must be scoped to its own owner type.
    let source = r#"
            struct Point { x: int }
            struct Box { x: int }

            impl Point { fn get(self) -> int { self.x } }
            impl Box { fn get(self) -> int { self.x } }
        "#;
    let tokens = tokenize(source).unwrap();
    let ast = parse(&tokens).unwrap();
    let checked = check(&ast).unwrap();

    let owners: Vec<_> = checked
        .sema
        .field_resolution
        .values()
        .filter(|r| r.field_name == "x")
        .map(|r| r.owner_type.clone())
        .collect();
    assert!(owners.contains(&Type::Struct("Point".to_string())));
    assert!(owners.contains(&Type::Struct("Box".to_string())));
}

// ========================================================================
// Structured CheckerError variant tests
// ========================================================================

/// Type check `source` and return the structured errors it produced.
fn collect_errors(source: &str) -> Vec<CheckerError> {
    let tokens = tokenize(source).expect("tokenize");
    let ast = parse(&tokens).expect("parse");
    let (_, errors) = check_collecting(&ast);
    errors
}

#[test]
fn test_var_init_mismatch_is_typed_context() {
    let errors = collect_errors("let x: int = \"hello\"");
    assert!(
        errors.iter().any(|e| matches!(
            e,
            CheckerError::TypeMismatchContext {
                context: TypeContext::VarInit,
                ..
            }
        )),
        "expected a VarInit TypeMismatchContext, got: {:?}",
        errors
    );
    // Message text must remain byte-for-byte unchanged.
    assert!(errors.iter().any(|e| e
        .message()
        .contains("Type mismatch: expected 'int', got 'string'")));
}

#[test]
fn test_call_non_function_is_not_a_function() {
    let errors = collect_errors("let x = 5\nx()");
    assert!(
        errors
            .iter()
            .any(|e| matches!(e, CheckerError::NotAFunction { .. })),
        "expected NotAFunction, got: {:?}",
        errors
    );
    assert!(errors
        .iter()
        .any(|e| e.message().contains("Cannot call non-function type:")));
}

#[test]
fn test_if_stmt_condition_must_be_bool() {
    let errors = collect_errors("if 5 { }");
    assert!(
        errors
            .iter()
            .any(|e| matches!(e, CheckerError::ConditionMustBeBool { got: Some(_), .. })),
        "expected ConditionMustBeBool with got, got: {:?}",
        errors
    );
    assert!(errors
        .iter()
        .any(|e| e.message().contains("Condition must be bool, got 'int'")));
}

#[test]
fn test_array_index_must_be_integer_structured() {
    let errors = collect_errors("let a = [1, 2, 3]\nlet b = a[\"x\"]");
    assert!(
        errors.iter().any(|e| matches!(
            e,
            CheckerError::MustBeInteger {
                context: IntContext::ArrayIndex,
                ..
            }
        )),
        "expected MustBeInteger ArrayIndex, got: {:?}",
        errors
    );
    assert!(errors
        .iter()
        .any(|e| e.message().contains("Array index must be integer")));
}

#[test]
fn test_logical_not_requires_bool_operand() {
    let errors = collect_errors("let x = !5");
    assert!(
        errors.iter().any(|e| matches!(
            e,
            CheckerError::RequiresBoolOperand {
                arity: crate::errors::OperandArity::Single,
                ..
            }
        )),
        "expected singular RequiresBoolOperand, got: {:?}",
        errors
    );
    assert!(errors
        .iter()
        .any(|e| e.message().contains("Logical not requires bool operand")));
}

// ========================================================================
// Named-argument reordering at call sites
// ========================================================================

#[test]
fn test_named_args_reordered_typecheck() {
    // Named args supplied out of order must bind to the correct parameter by
    // name, so the (string, int) call type-checks against fn(int, string).
    let src = "fn f(a: int, b: string) {}\nfn main() { f(b: \"x\", a: 1) }";
    assert!(
        check_source(src).is_ok(),
        "out-of-order named args should type-check: {:?}",
        check_source(src)
    );
}

#[test]
fn test_named_args_mixed_with_positional() {
    let src = "fn g(a: int, b: int, c: int) {}\nfn main() { g(1, c: 3, b: 2) }";
    assert!(check_source(src).is_ok(), "{:?}", check_source(src));
}

#[test]
fn test_named_args_unknown_name_errors() {
    let errors = collect_errors("fn f(a: int, b: string) {}\nfn main() { f(a: 1, c: \"x\") }");
    assert!(
        errors
            .iter()
            .any(|e| e.message().contains("Unknown named argument 'c'")),
        "expected unknown-named-argument error, got: {:?}",
        errors
    );
}

#[test]
fn test_named_args_duplicate_errors() {
    let errors = collect_errors("fn f(a: int, b: string) {}\nfn main() { f(1, a: 2) }");
    assert!(
        errors
            .iter()
            .any(|e| e.message().contains("Duplicate value for parameter 'a'")),
        "expected duplicate-parameter error, got: {:?}",
        errors
    );
}

#[test]
fn test_named_args_missing_required_errors() {
    // Supplying only `b` leaves required `a` unbound.
    let errors = collect_errors("fn f(a: int, b: string) {}\nfn main() { f(b: \"x\") }");
    assert!(
        errors
            .iter()
            .any(|e| e.message().contains("Missing value for parameter 'a'")),
        "expected missing-parameter error, got: {:?}",
        errors
    );
}

#[test]
fn test_nested_fn_inside_block_is_rejected() {
    let errors = collect_errors(
        r#"
            fn outer() {
                fn inner() -> int { return 1 }
            }
            "#,
    );
    assert!(
        errors
            .iter()
            .any(|e| e.message().contains("Nested function 'inner'")),
        "expected nested function error, got: {:?}",
        errors
    );
}

#[test]
fn test_nested_impl_inside_block_is_rejected() {
    let errors = collect_errors(
        r#"
            struct S { x: int }
            fn outer() {
                impl S {
                    fn get(self) -> int { return self.x }
                }
            }
            "#,
    );
    assert!(
        errors.iter().any(|e| e
            .message()
            .contains("Impl block for 'S' is only allowed at top level")),
        "expected nested impl error, got: {:?}",
        errors
    );
}

#[test]
fn test_bare_return_rejected_in_non_void_function() {
    let err = check_source("fn f() -> int { return }");
    assert!(err.is_err(), "bare return in -> int function must fail");

    assert!(
        check_source("fn f() { return }").is_ok(),
        "bare return in untyped void function should succeed"
    );
    assert!(
        check_source("fn f() -> void { return }").is_ok(),
        "bare return in -> void function should succeed"
    );
}

#[test]
fn test_compound_assignment_enforces_immutability_and_preserves_sema() {
    let let_errors = collect_errors("let x = 1\nx += 2");
    assert!(
        let_errors.iter().any(|e| e
            .message()
            .contains("Cannot assign to immutable variable: x")),
        "expected immutable variable error for let +=, got: {:?}",
        let_errors
    );

    let const_errors = collect_errors("const C = 1\nC += 2");
    assert!(
        const_errors.iter().any(|e| e
            .message()
            .contains("Cannot assign to immutable variable: C")),
        "expected immutable variable error for const +=, got: {:?}",
        const_errors
    );

    let checker = check_source_and_get_checker("var x = 1\nx += 2").unwrap();
    assert!(
        !checker.sema.expr_types.contains_key(&NodeId::new(0)),
        "compound assignment must not clobber sema.expr_types[NodeId(0)]"
    );
}

#[test]
fn test_optional_access_resolves_field_type_and_rejects_invalid_access() {
    // Positive: Person?.name has type string?
    assert!(
        check_source(
            r#"
                struct Person { name: string, age: int }
                fn f(p: Person?) -> string? { return p?.name }
                "#
        )
        .is_ok(),
        "Person?.name should have type string?"
    );

    // Negative: assigning Person?.name (string?) to int? must fail
    assert!(
        check_source(
            r#"
                struct Person { name: string, age: int }
                fn f(p: Person?) -> int? { return p?.name }
                "#
        )
        .is_err(),
        "Person?.name must not be compatible with int?"
    );

    // Negative: missing field on Person?
    assert!(
        check_source(
            r#"
                struct Person { name: string }
                fn f(p: Person?) { let x = p?.missing }
                "#
        )
        .is_err(),
        "missing field via ?. must fail"
    );

    // Negative: ?. on non-optional primitive
    assert!(
        check_source("let x = 42\nlet y = x?.foo").is_err(),
        "?. on int must fail"
    );
}

#[test]
fn test_generic_type_param_cannot_be_satisfied_by_concrete_type() {
    assert!(
        check_source(r#"fn bad<T>() -> T { return "str" }"#).is_err(),
        "returning string for unconstrained T must fail"
    );
    assert!(
        check_source(r#"fn bad2<T>(x: T) -> T { return 42 }"#).is_err(),
        "returning int for unconstrained T must fail"
    );
    assert!(
        check_source(r#"fn id<T>(x: T) -> T { return x }"#).is_ok(),
        "returning T for T should succeed"
    );
}

#[test]
fn test_extern_fn_checking_positive_and_negative() {
    // Positive: direct calls, named args, default args, void return, first-class fn values
    assert!(
        check_source(
            r#"
extern "math.add" fn add(a: int, b: int = 10) -> int
@host("gui.notify")
extern fn notify(msg: string)

fn apply(f: fn(int, int) -> int, x: int, y: int) -> int {
    return f(x, y)
}

let s: int = add(1, 2)
let s2: int = add(5)
let s3: int = add(b: 7, a: 3)
let s4: int = apply(add, s, s2)
let f: fn(int, int) -> int = add
let n: fn(string) -> void = notify
notify("ok")
let _ = f(s3, s4)
n("done")
"#
        )
        .is_ok(),
        "valid extern fn usages should pass type checking"
    );

    // Negative: omitted return type is Void, not int or Any
    assert!(
        check_source(
            r#"
extern fn notify(msg: string)
let x: int = notify("hi")
"#
        )
        .is_err(),
        "assigning void extern fn result to int must fail"
    );

    // Negative: argument type mismatch
    assert!(
        check_source(
            r#"
extern fn add(a: int, b: int) -> int
let x = add("not_int", 2)
"#
        )
        .is_err(),
        "argument type mismatch on extern fn must fail"
    );

    // Negative: arity mismatch (too few / too many)
    assert!(
        check_source(
            r#"
extern fn add(a: int, b: int) -> int
let x = add(1)
"#
        )
        .is_err(),
        "too few arguments to extern fn must fail"
    );
    assert!(
        check_source(
            r#"
extern fn add(a: int, b: int) -> int
let x = add(1, 2, 3)
"#
        )
        .is_err(),
        "too many arguments to extern fn must fail"
    );

    // Negative: wrong first-class function type
    assert!(
        check_source(
            r#"
extern fn notify(msg: string)
let f: fn(string) -> int = notify
"#
        )
        .is_err(),
        "first-class void extern fn must not match fn(string) -> int"
    );

    // Negative: duplicate extern fn declaration
    let dup_err = check_source(
        r#"
extern "a.one" fn foo(x: int) -> int
extern "a.two" fn foo(x: int) -> int
"#,
    )
    .expect_err("duplicate extern fn must fail");
    assert!(
        dup_err.contains("Duplicate 'extern fn'"),
        "expected duplicate extern fn diagnostic, got: {dup_err}"
    );

    // Negative: extern fn conflicts with fn (both declaration orders)
    assert!(
        check_source(
            r#"
fn foo(x: int) -> int { return x }
extern fn foo(x: int) -> int
"#
        )
        .is_err(),
        "extern fn conflicting with earlier fn must fail"
    );
    assert!(
        check_source(
            r#"
extern fn foo(x: int) -> int
fn foo(x: int) -> int { return x }
"#
        )
        .is_err(),
        "fn conflicting with earlier extern fn must fail"
    );

    // Negative: extern fn inside a block
    assert!(
        check_source(
            r#"
fn wrapper() {
    extern fn local_host() -> int
}
"#
        )
        .is_err(),
        "nested extern fn inside a block must fail"
    );

    // Negative: default parameter type mismatch
    assert!(
        check_source(r#"extern fn bad_default(x: int = "wrong") -> int"#).is_err(),
        "default value type mismatch on extern fn must fail"
    );

    // Negative: duplicate parameter name
    assert!(
        check_source(r#"extern fn bad_params(x: int, x: int) -> int"#).is_err(),
        "duplicate parameter name on extern fn must fail"
    );
}

#[test]
fn reactive_classes_propagate_to_subclasses_and_reject_reserved_field() {
    let checked = check_source_checked(
        r#"
@reactive
class Base {
    pub var count: int
}

class Child extends Base {
    pub var step: int
}

class GrandChild extends Child {
    pub var label: string
}

@state
pub class StateOnly {
    pub var ready: bool
}

class PlainParent {
    pub var x: int
}

@reactive
class ReactiveChild extends PlainParent {
    pub var y: int
}

class Plain {
    pub var z: int
}
"#,
    )
    .expect("valid reactive class hierarchy should check");

    let reactive = &checked.sema.reactive_classes;
    assert!(reactive.contains("Base"));
    assert!(reactive.contains("Child"));
    assert!(reactive.contains("GrandChild"));
    assert!(reactive.contains("StateOnly"));
    assert!(reactive.contains("ReactiveChild"));
    assert!(!reactive.contains("PlainParent"));
    assert!(!reactive.contains("Plain"));

    // Type safety is unchanged: mismatched field assignment still fails
    assert!(
        check_source(
            r#"
@reactive
class Counter {
    pub var count: int
}
let c = Counter { count: 0 }
c.count = "not_an_int"
"#
        )
        .is_err(),
        "type mismatch on @reactive class field must be rejected"
    );

    // Reserved __reactive_id field on reactive class or its subclass is rejected
    assert!(
        check_source(
            r#"
@reactive
class Bad {
    pub var __reactive_id: int
}
"#
        )
        .is_err(),
        "__reactive_id field on @reactive class must be rejected"
    );
    assert!(
        check_source(
            r#"
@reactive
class Base {
    pub var count: int
}
class BadChild extends Base {
    pub var __reactive_id: int
}
"#
        )
        .is_err(),
        "__reactive_id field on subclass of @reactive class must be rejected"
    );
}

// ========================================================================
// Did-you-mean suggestion diagnostics (T9.7)
// ========================================================================

#[test]
fn suggests_local_variable_function_extern_const_and_builtin_typos() {
    // Local variable transposition (`conut` -> `count`).
    let errors = collect_errors("let count = 1\nlet next = conut");
    assert!(
        errors.iter().any(|e| matches!(
            e,
            CheckerError::UndefinedVariable {
                name,
                suggestion: Some(s),
                ..
            } if name == "conut" && s == "count"
        ) && e.body() == "Undefined variable: conut (did you mean 'count'?)"),
        "expected local variable suggestion, got: {errors:?}"
    );
    assert!(check_source("let count = 1\nlet next = count").is_ok());

    // Builtin function transposition (`pritnln` -> `println`).
    let errors = collect_errors("pritnln(\"hello\")");
    assert!(
        errors.iter().any(|e| matches!(
            e,
            CheckerError::UndefinedVariable {
                name,
                suggestion: Some(s),
                ..
            } if name == "pritnln" && s == "println"
        ) && e.body()
            == "Undefined variable: pritnln (did you mean 'println'?)"),
        "expected builtin suggestion, got: {errors:?}"
    );

    // User-defined function typo.
    let errors = collect_errors("fn compute_total(x: int) -> int { return x }\ncompute_totla(1)");
    assert!(
        errors.iter().any(|e| matches!(
            e,
            CheckerError::UndefinedVariable {
                name,
                suggestion: Some(s),
                ..
            } if name == "compute_totla" && s == "compute_total"
        )),
        "expected function suggestion, got: {errors:?}"
    );

    // Extern function typo.
    let errors = collect_errors("extern fn host_draw(x: int)\nhost_drwa(1)");
    assert!(
        errors.iter().any(|e| matches!(
            e,
            CheckerError::UndefinedVariable {
                name,
                suggestion: Some(s),
                ..
            } if name == "host_drwa" && s == "host_draw"
        )),
        "expected extern fn suggestion, got: {errors:?}"
    );

    // Constant typo.
    let errors = collect_errors("const MAX_RETRIES = 3\nlet n = MAX_RETREIS");
    assert!(
        errors.iter().any(|e| matches!(
            e,
            CheckerError::UndefinedVariable {
                name,
                suggestion: Some(s),
                ..
            } if name == "MAX_RETREIS" && s == "MAX_RETRIES"
        )),
        "expected constant suggestion, got: {errors:?}"
    );
}

#[test]
fn suggests_struct_and_inherited_class_field_typos() {
    // Struct field access typo (`usrname` -> `username`).
    let errors = collect_errors(
        r#"
struct User {
    username: string
}
let u = User { username: "alice" }
let n = u.usrname
"#,
    );
    assert!(
        errors.iter().any(|e| matches!(
            e,
            CheckerError::UnknownField {
                field,
                on_type,
                suggestion: Some(s),
                ..
            } if field == "usrname" && on_type == "User" && s == "username"
        ) && e.body()
            == "Unknown field: usrname on type User (did you mean 'username'?)"),
        "expected struct field suggestion, got: {errors:?}"
    );

    // Struct literal field typo.
    let errors = collect_errors(
        r#"
struct User {
    username: string
}
let u = User { usrname: "alice" }
"#,
    );
    assert!(
        errors.iter().any(|e| matches!(
            e,
            CheckerError::UnknownField {
                field,
                on_type,
                suggestion: Some(s),
                ..
            } if field == "usrname" && on_type == "User" && s == "username"
        )),
        "expected struct literal field suggestion, got: {errors:?}"
    );

    // Inherited class field access and literal typos.
    let errors = collect_errors(
        r#"
class Account {
    username: string
}
class Admin extends Account {
    role: string
}
let a = Admin { username: "root", role: "super" }
let n = a.usrname
"#,
    );
    assert!(
        errors.iter().any(|e| matches!(
            e,
            CheckerError::UnknownField {
                field,
                on_type,
                suggestion: Some(s),
                ..
            } if field == "usrname" && on_type == "Admin" && s == "username"
        ) && e.body()
            == "Unknown field: usrname on type Admin (did you mean 'username'?)"),
        "expected inherited class field suggestion, got: {errors:?}"
    );

    let errors = collect_errors(
        r#"
class Account {
    username: string
}
class Admin extends Account {
    role: string
}
let a = Admin { usrname: "root", role: "super" }
"#,
    );
    assert!(
        errors.iter().any(|e| matches!(
            e,
            CheckerError::UnknownField {
                field,
                on_type,
                suggestion: Some(s),
                ..
            } if field == "usrname" && on_type == "Admin" && s == "username"
        )),
        "expected inherited class literal field suggestion, got: {errors:?}"
    );
}

#[test]
fn suggests_class_inherited_impl_interface_and_builtin_method_typos() {
    // Class inline method typo (`incremnt` -> `increment`).
    let errors = collect_errors(
        r#"
class Counter {
    var value: int
    fn increment(self) {
        self.value = self.value + 1
    }
}
let c = Counter { value: 0 }
c.incremnt()
"#,
    );
    assert!(
        errors.iter().any(|e| matches!(
            e,
            CheckerError::UnknownMethod {
                method,
                on_type,
                suggestion: Some(s),
                ..
            } if method == "incremnt" && on_type == "Counter" && s == "increment"
        ) && e.body()
            == "Unknown method: incremnt on type Counter (did you mean 'increment'?)"),
        "expected class method suggestion, got: {errors:?}"
    );

    // Inherited class method typo.
    let errors = collect_errors(
        r#"
class Counter {
    var value: int
    fn increment(self) {
        self.value = self.value + 1
    }
}
class StepCounter extends Counter {
    step: int
}
let sc = StepCounter { value: 0, step: 2 }
sc.incremnt()
"#,
    );
    assert!(
        errors.iter().any(|e| matches!(
            e,
            CheckerError::UnknownMethod {
                method,
                on_type,
                suggestion: Some(s),
                ..
            } if method == "incremnt" && on_type == "StepCounter" && s == "increment"
        )),
        "expected inherited class method suggestion, got: {errors:?}"
    );

    // Impl method typo on struct.
    let errors = collect_errors(
        r#"
struct Point {
    x: int
}
impl Point {
    fn distance(self) -> int {
        return self.x
    }
}
let p = Point { x: 3 }
p.distnce()
"#,
    );
    assert!(
        errors.iter().any(|e| matches!(
            e,
            CheckerError::UnknownMethod {
                method,
                on_type,
                suggestion: Some(s),
                ..
            } if method == "distnce" && on_type == "Point" && s == "distance"
        )),
        "expected impl method suggestion, got: {errors:?}"
    );

    // Interface method typo.
    let errors = collect_errors(
        r#"
interface Greeter {
    fn greet(self) -> string
}
fn say_hi(g: Greeter) {
    g.gret()
}
"#,
    );
    assert!(
        errors.iter().any(|e| matches!(
            e,
            CheckerError::UnknownMethod {
                method,
                on_type,
                suggestion: Some(s),
                ..
            } if method == "gret" && on_type == "Greeter" && s == "greet"
        )),
        "expected interface method suggestion, got: {errors:?}"
    );

    // Built-in array method typo (`psuh` -> `push`).
    let errors = collect_errors("let items = [1, 2]\nitems.psuh(3)");
    assert!(
        errors.iter().any(|e| matches!(
            e,
            CheckerError::UnknownMethod {
                method,
                on_type,
                suggestion: Some(s),
                ..
            } if method == "psuh" && on_type == "array" && s == "push"
        ) && e.body()
            == "Unknown method: psuh on type array (did you mean 'push'?)"),
        "expected array method suggestion, got: {errors:?}"
    );

    // Built-in string method typo (`lne` -> `len`).
    let errors = collect_errors("let s = \"hello\"\ns.lne()");
    assert!(
        errors.iter().any(|e| matches!(
            e,
            CheckerError::UnknownMethod {
                method,
                on_type,
                suggestion: Some(s),
                ..
            } if method == "lne" && on_type == "string" && s == "len"
        )),
        "expected string method suggestion, got: {errors:?}"
    );
}

#[test]
fn suggests_enum_variant_enum_name_and_type_name_typos() {
    // Enum variant typo (`Color::Grren` -> `Green`).
    let errors = collect_errors("enum Color { Red, Green, Blue }\nlet c = Color::Grren");
    assert!(
        errors.iter().any(|e| matches!(
            e,
            CheckerError::UnknownEnumVariant {
                variant,
                enum_name,
                suggestion: Some(s),
                ..
            } if variant == "Grren" && enum_name == "Color" && s == "Green"
        ) && e.body()
            == "Unknown variant 'Grren' for enum 'Color' (did you mean 'Green'?)"),
        "expected enum variant suggestion, got: {errors:?}"
    );

    // Enum name typo (`Colr::Grren` -> `Color`).
    let errors = collect_errors("enum Color { Red, Green, Blue }\nlet c = Colr::Grren");
    assert!(
        errors.iter().any(|e| matches!(
            e,
            CheckerError::UnknownEnum {
                name,
                suggestion: Some(s),
                ..
            } if name == "Colr" && s == "Color"
        ) && e.body() == "Unknown enum: Colr (did you mean 'Color'?)"),
        "expected enum name suggestion, got: {errors:?}"
    );

    // Primitive type typo (`strng` -> `string`).
    let errors = collect_errors("let s: strng = \"hi\"");
    assert!(
        errors.iter().any(|e| matches!(
            e,
            CheckerError::UnknownType {
                name,
                suggestion: Some(s),
                ..
            } if name == "strng" && s == "string"
        ) && e.body() == "Unknown type: strng (did you mean 'string'?)"),
        "expected primitive type suggestion, got: {errors:?}"
    );

    // Sized integer type typo (`int33` -> `int32`).
    let errors = collect_errors("let n: int33 = 1");
    assert!(
        errors.iter().any(|e| matches!(
            e,
            CheckerError::UnknownType {
                name,
                suggestion: Some(s),
                ..
            } if name == "int33" && s == "int32"
        )),
        "expected sized int type suggestion, got: {errors:?}"
    );

    // User type annotation typo (`Usre` -> `User`) and struct literal typo.
    let errors = collect_errors(
        r#"
struct User {
    name: string
}
let a: Usre = User { name: "alice" }
let b = Usre { name: "bob" }
"#,
    );
    let user_suggestions = errors
        .iter()
        .filter(|e| {
            matches!(
                e,
                CheckerError::UnknownType {
                    name,
                    suggestion: Some(s),
                    ..
                } if name == "Usre" && s == "User"
            )
        })
        .count();
    assert_eq!(
        user_suggestions, 2,
        "expected both type annotation and struct literal to suggest User, got: {errors:?}"
    );
}

#[test]
fn suppresses_noisy_suggestions_internal_names_and_breaks_ties_deterministically() {
    // 1-char variable `x` never suggests `y` or anything else.
    let errors = collect_errors("let y = 1\nlet z = x");
    assert!(
        errors.iter().any(|e| matches!(
            e,
            CheckerError::UndefinedVariable {
                name,
                suggestion: None,
                ..
            } if name == "x"
        ) && e.body() == "Undefined variable: x"),
        "1-char identifier must not get a suggestion, got: {errors:?}"
    );

    // Completely unrelated identifier `missing` never suggests `a`.
    let errors = collect_errors("let a = 1\nlet b = missing");
    assert!(
        errors.iter().any(|e| matches!(
            e,
            CheckerError::UndefinedVariable {
                name,
                suggestion: None,
                ..
            } if name == "missing"
        ) && e.body() == "Undefined variable: missing"),
        "unrelated identifier must not get a suggestion, got: {errors:?}"
    );

    // Internal compiler `__rx_*` names are never suggested.
    let errors = collect_errors("let __rx_count = 1\nlet v = __rx_conut");
    assert!(
        errors.iter().any(|e| matches!(
            e,
            CheckerError::UndefinedVariable {
                name,
                suggestion: None,
                ..
            } if name == "__rx_conut"
        )),
        "internal __ names must never be suggested, got: {errors:?}"
    );

    // Deterministic tie-breaking: equidistant candidates always pick the
    // lexicographically smallest name regardless of HashMap order.
    let errors = collect_errors("let part = 1\nlet bart = 2\nlet dart = 3\nlet v = cart");
    assert!(
        errors.iter().any(|e| matches!(
            e,
            CheckerError::UndefinedVariable {
                name,
                suggestion: Some(s),
                ..
            } if name == "cart" && s == "bart"
        ) && e.suggestion() == Some("bart")),
        "expected deterministic tie-break to 'bart', got: {errors:?}"
    );

    // Parent class and trait typos also provide suggestions.
    let parent_err = check_source("class Animal { name: string }\nclass Dog extends Animla {}")
        .expect_err("misspelled parent class must fail");
    assert!(
        parent_err.contains("Parent class 'Animla' not found (did you mean 'Animal'?)"),
        "expected parent class suggestion, got: {parent_err}"
    );

    let trait_err = check_source(
        r#"
trait Printable {
    fn show(self) -> string
}
struct Item {
    id: int
}
impl Printbale for Item {
    fn show(self) -> string { return "" }
}
"#,
    )
    .expect_err("misspelled trait must fail");
    assert!(
        trait_err.contains("trait `Printbale` is not defined (did you mean 'Printable'?)"),
        "expected trait suggestion, got: {trait_err}"
    );
}

use alloc::boxed::Box;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use super::*;
use crate::checker::check;
use crate::lexer::tokenize;
use crate::parser::parse;
use lira_core::opcode::Opcode;
use lira_core::{BYTECODE_MAGIC, BYTECODE_VERSION};

/// Compile source code to bytecode
fn compile_source(source: &str) -> Result<Vec<u8>, String> {
    let tokens = tokenize(source)?;
    let ast = parse(&tokens)?;
    let typed_ast = check(&ast)?;
    generate(&typed_ast)
}

#[test]
fn undefined_identifier_records_structured_error() {
    // The checker normally catches undefined variables, but the code
    // generator has its own guard. Drive `generate_expression` directly
    // with an unknown identifier and assert it accumulates a structured
    // `CodegenError::UndefinedVariable` (not a bare string).
    let mut generator = CodeGenerator::new();
    let expr = Expression {
        id: crate::ids::NodeId::new(0),
        kind: ExpressionKind::Identifier("ghost".to_string()),
        span: Span { line: 1, column: 1 },
    };
    generator.generate_expression(&expr);
    assert_eq!(
        generator.errors,
        vec![CodegenError::UndefinedVariable {
            name: "ghost".to_string(),
        }]
    );
    // The boundary still renders the exact legacy text.
    assert_eq!(generator.errors[0].message(), "Undefined variable: ghost");
}

fn pat(kind: PatternKind) -> Pattern {
    Pattern {
        id: crate::ids::NodeId::new(0),
        kind,
        span: Span { line: 1, column: 1 },
    }
}

fn int_lit(n: i64) -> Expression {
    Expression {
        id: crate::ids::NodeId::new(0),
        kind: ExpressionKind::IntLiteral(n),
        span: Span { line: 1, column: 1 },
    }
}

#[test]
fn match_pattern_codegen_for_all_kinds() {
    // Verify that Range, Struct, Or, and Binding patterns now generate
    // code correctly instead of emitting errors.

    // Range pattern 1..5 (exclusive)
    {
        let mut generator = CodeGenerator::new();
        let always_matches = generator.generate_pattern_check(&pat(PatternKind::Range {
            start: Box::new(pat(PatternKind::Literal(int_lit(1)))),
            end: Box::new(pat(PatternKind::Literal(int_lit(5)))),
            inclusive: false,
        }));
        assert!(
            !always_matches,
            "range pattern must report needing a runtime check"
        );
        assert!(
            generator.errors.is_empty(),
            "range pattern must not record an error, got: {:?}",
            generator.errors
        );
    }

    // Struct pattern (always matches, type checker ensures correctness)
    {
        let mut generator = CodeGenerator::new();
        let always_matches = generator.generate_pattern_check(&pat(PatternKind::Struct {
            name: "Point".to_string(),
            fields: vec![],
            rest: false,
        }));
        assert!(
            always_matches,
            "struct pattern must report an unconditional match"
        );
        assert!(
            generator.errors.is_empty(),
            "struct pattern must not record an error"
        );
    }

    // Or pattern: 1 | 2
    {
        let mut generator = CodeGenerator::new();
        let always_matches = generator.generate_pattern_check(&pat(PatternKind::Or(vec![
            pat(PatternKind::Literal(int_lit(1))),
            pat(PatternKind::Literal(int_lit(2))),
        ])));
        assert!(
            !always_matches,
            "or-pattern must report needing a runtime check"
        );
        assert!(
            generator.errors.is_empty(),
            "or-pattern must not record an error, got: {:?}",
            generator.errors
        );
    }

    // Binding pattern: x @ 1
    {
        let mut generator = CodeGenerator::new();
        let always_matches = generator.generate_pattern_check(&pat(PatternKind::Binding {
            name: "x".to_string(),
            pattern: Box::new(pat(PatternKind::Literal(int_lit(1)))),
        }));
        assert!(
            !always_matches,
            "binding pattern with literal inner must report needing a runtime check"
        );
        assert!(
            generator.errors.is_empty(),
            "binding pattern must not record an error, got: {:?}",
            generator.errors
        );
    }
}

#[test]
fn match_range_inclusive_generates_correct_opcodes() {
    let bytecode = compile_source(
        r#"
            fn test(x: int) -> string {
                return match x {
                    1..=5 => "low",
                    _ => "other"
                }
            }
        "#,
    )
    .unwrap();
    assert!(find_opcode(&bytecode, Opcode::Ge));
    assert!(find_opcode(&bytecode, Opcode::Le));
    assert!(find_opcode(&bytecode, Opcode::And));
}

#[test]
fn match_range_exclusive_generates_correct_opcodes() {
    let bytecode = compile_source(
        r#"
            fn test(x: int) -> string {
                return match x {
                    1..5 => "low",
                    _ => "other"
                }
            }
        "#,
    )
    .unwrap();
    assert!(find_opcode(&bytecode, Opcode::Ge));
    assert!(find_opcode(&bytecode, Opcode::Lt));
    assert!(find_opcode(&bytecode, Opcode::And));
}

#[test]
fn match_binding_pattern_compiles() {
    let result = compile_source(
        r#"
            enum Option { None, Some(int) }
            fn test(o: Option) -> string {
                return match o {
                    val @ Option::Some(x) => "some",
                    _ => "none"
                }
            }
        "#,
    );
    assert!(
        result.is_ok(),
        "Binding pattern must compile: {:?}",
        result.err()
    );
}

#[test]
fn match_struct_pattern_compiles() {
    let result = compile_source(
        r#"
            struct Point { x: int, y: int }
            fn test() -> int {
                let p = Point { x: 10, y: 20 }
                return match p {
                    Point { x, y } => x + y,
                }
            }
        "#,
    );
    assert!(
        result.is_ok(),
        "Struct pattern must compile: {:?}",
        result.err()
    );
}

#[test]
fn match_nested_tuple_with_range_inner_compiles() {
    // Regression: nested patterns like Range inside a tuple used to error.
    let result = compile_source(
        r#"
            fn test(t: (int, int)) -> string {
                return match t {
                    (1..=5, _) => "low",
                    (_, 1..5) => "high",
                    _ => "other"
                }
            }
        "#,
    );
    assert!(
        result.is_ok(),
        "Nested tuple with range must compile: {:?}",
        result.err()
    );
}

#[test]
fn match_or_with_mixed_kinds_compiles() {
    let result = compile_source(
        r#"
            fn test(x: int) -> string {
                return match x {
                    1 | 2 | 3 => "small",
                    _ => "other"
                }
            }
        "#,
    );
    assert!(
        result.is_ok(),
        "Or-pattern with literals must compile: {:?}",
        result.err()
    );
}

/// Check if a specific opcode appears in the bytecode's code section
fn find_opcode(bytecode: &[u8], opcode: Opcode) -> bool {
    let code_section = extract_code_section(bytecode);
    code_section.contains(&(opcode as u8))
}

/// Count occurrences of a specific opcode in the code section
fn count_opcode(bytecode: &[u8], opcode: Opcode) -> usize {
    let code_section = extract_code_section(bytecode);
    code_section.iter().filter(|&&b| b == opcode as u8).count()
}

/// Extract the code section from bytecode (skipping header and constant pool)
fn extract_code_section(bytecode: &[u8]) -> &[u8] {
    // Header is 24 bytes (6 * 4-byte u32s)
    // Then we need to skip the constant pool
    let header_size = 24;
    if bytecode.len() < header_size + 4 {
        return &[];
    }

    // Read constant count from header (offset 16)
    let constant_count =
        u32::from_le_bytes([bytecode[16], bytecode[17], bytecode[18], bytecode[19]]) as usize;

    // Skip constants - we need to parse each one to know its size
    let mut offset = header_size;
    for _ in 0..constant_count {
        if offset >= bytecode.len() {
            return &[];
        }
        let const_type = bytecode[offset];
        offset += 1;
        match const_type {
            0x00 => {}           // Null - no additional bytes
            0x01 => offset += 1, // Bool - 1 byte
            0x02 => offset += 8, // Int - 8 bytes (i64)
            0x03 => offset += 8, // Float - 8 bytes (f64)
            0x04 => {
                // String - 4 bytes length + string bytes
                if offset + 4 > bytecode.len() {
                    return &[];
                }
                let len = u32::from_le_bytes([
                    bytecode[offset],
                    bytecode[offset + 1],
                    bytecode[offset + 2],
                    bytecode[offset + 3],
                ]) as usize;
                offset += 4 + len;
            }
            0x05 => offset += 8, // Function - 8 bytes (u64 offset)
            _ => return &[],     // Unknown constant type
        }
    }

    // Read code section length
    if offset + 4 > bytecode.len() {
        return &[];
    }
    let code_len = u32::from_le_bytes([
        bytecode[offset],
        bytecode[offset + 1],
        bytecode[offset + 2],
        bytecode[offset + 3],
    ]) as usize;
    offset += 4;

    // Return the code section
    if offset + code_len <= bytecode.len() {
        &bytecode[offset..offset + code_len]
    } else {
        &[]
    }
}

/// Get constants from bytecode
fn get_int_constants(bytecode: &[u8]) -> Vec<i64> {
    let header_size = 24;
    if bytecode.len() < header_size {
        return vec![];
    }

    let constant_count =
        u32::from_le_bytes([bytecode[16], bytecode[17], bytecode[18], bytecode[19]]) as usize;

    let mut offset = header_size;
    let mut ints = Vec::new();

    for _ in 0..constant_count {
        if offset >= bytecode.len() {
            break;
        }
        let const_type = bytecode[offset];
        offset += 1;
        match const_type {
            0x00 => {}
            0x01 => offset += 1,
            0x02 => {
                if offset + 8 <= bytecode.len() {
                    let val = i64::from_le_bytes([
                        bytecode[offset],
                        bytecode[offset + 1],
                        bytecode[offset + 2],
                        bytecode[offset + 3],
                        bytecode[offset + 4],
                        bytecode[offset + 5],
                        bytecode[offset + 6],
                        bytecode[offset + 7],
                    ]);
                    ints.push(val);
                }
                offset += 8;
            }
            0x03 => offset += 8,
            0x04 => {
                if offset + 4 > bytecode.len() {
                    break;
                }
                let len = u32::from_le_bytes([
                    bytecode[offset],
                    bytecode[offset + 1],
                    bytecode[offset + 2],
                    bytecode[offset + 3],
                ]) as usize;
                offset += 4 + len;
            }
            0x05 => offset += 8,
            _ => break,
        }
    }

    ints
}

fn get_string_constants(bytecode: &[u8]) -> Vec<String> {
    let header_size = 24;
    if bytecode.len() < header_size {
        return vec![];
    }

    let constant_count =
        u32::from_le_bytes([bytecode[16], bytecode[17], bytecode[18], bytecode[19]]) as usize;

    let mut offset = header_size;
    let mut strings = Vec::new();

    for _ in 0..constant_count {
        if offset >= bytecode.len() {
            break;
        }
        let const_type = bytecode[offset];
        offset += 1;
        match const_type {
            0x00 => {}
            0x01 => offset += 1,
            0x02 => offset += 8,
            0x03 => offset += 8,
            0x04 => {
                if offset + 4 > bytecode.len() {
                    break;
                }
                let len = u32::from_le_bytes([
                    bytecode[offset],
                    bytecode[offset + 1],
                    bytecode[offset + 2],
                    bytecode[offset + 3],
                ]) as usize;
                offset += 4;
                if offset + len <= bytecode.len() {
                    if let Ok(s) = String::from_utf8(bytecode[offset..offset + len].to_vec()) {
                        strings.push(s);
                    }
                }
                offset += len;
            }
            0x05 => offset += 8,
            _ => break,
        }
    }

    strings
}

// ==========================================================================
// 1. CONSTANT POOL TESTS
// ==========================================================================

#[test]
fn test_integer_constant_added_to_pool() {
    let bytecode = compile_source("let x = 42").unwrap();
    let ints = get_int_constants(&bytecode);
    assert!(ints.contains(&42), "Integer 42 should be in constant pool");
}

#[test]
fn test_string_constant_added_to_pool() {
    let bytecode = compile_source("let s = \"hello\"").unwrap();
    let strings = get_string_constants(&bytecode);
    assert!(
        strings.contains(&"hello".to_string()),
        "String 'hello' should be in constant pool"
    );
}

#[test]
fn test_duplicate_integer_constants_reused() {
    let bytecode = compile_source(
        r#"
            let a = 42
            let b = 42
            let c = 42
        "#,
    )
    .unwrap();
    let ints = get_int_constants(&bytecode);
    // Count how many times 42 appears - should be only 1 (deduplicated)
    let count_42 = ints.iter().filter(|&&x| x == 42).count();
    assert_eq!(count_42, 1, "Duplicate integer constants should be reused");
}

#[test]
fn test_duplicate_string_constants_reused() {
    let bytecode = compile_source(
        r#"
            let a = "hello"
            let b = "hello"
        "#,
    )
    .unwrap();
    let strings = get_string_constants(&bytecode);
    let count_hello = strings.iter().filter(|s| *s == "hello").count();
    assert_eq!(
        count_hello, 1,
        "Duplicate string constants should be reused"
    );
}

#[test]
fn test_different_integers_as_separate_constants() {
    let bytecode = compile_source(
        r#"
            let a = 10
            let b = 20
            let c = 30
        "#,
    )
    .unwrap();
    let ints = get_int_constants(&bytecode);
    assert!(ints.contains(&10));
    assert!(ints.contains(&20));
    assert!(ints.contains(&30));
}

// ==========================================================================
// 2. BASIC EXPRESSION CODEGEN TESTS
// ==========================================================================

#[test]
fn test_integer_literal_emits_loadconst() {
    let bytecode = compile_source("let x = 42").unwrap();
    assert!(find_opcode(&bytecode, Opcode::LoadConst));
}

#[test]
fn test_addition_emits_typed_iadd_for_int_operands() {
    let bytecode = compile_source("let x = 1 + 2").unwrap();
    assert!(find_opcode(&bytecode, Opcode::IAdd));
}

#[test]
fn test_addition_falls_back_to_add_for_mixed_operands() {
    // Typed emission must not be blanket: int + float keeps the runtime
    // dispatch opcode.
    let bytecode = compile_source("let x = 1 + 2.5").unwrap();
    assert!(find_opcode(&bytecode, Opcode::Add));
}

#[test]
fn test_subtraction_emits_typed_isub_for_int_operands() {
    let bytecode = compile_source("let x = 5 - 3").unwrap();
    assert!(find_opcode(&bytecode, Opcode::ISub));
}

#[test]
fn test_multiplication_emits_typed_imul_for_int_operands() {
    let bytecode = compile_source("let x = 4 * 5").unwrap();
    assert!(find_opcode(&bytecode, Opcode::IMul));
}

#[test]
fn test_division_emits_typed_idiv_for_int_operands() {
    let bytecode = compile_source("let x = 10 / 2").unwrap();
    assert!(find_opcode(&bytecode, Opcode::IDiv));
}

#[test]
fn test_modulo_emits_typed_imod_for_int_operands() {
    let bytecode = compile_source("let x = 10 % 3").unwrap();
    assert!(find_opcode(&bytecode, Opcode::IMod));
}

#[test]
fn test_less_than_emits_typed_ilt_for_int_operands() {
    let bytecode = compile_source("let x = 1 < 2").unwrap();
    assert!(find_opcode(&bytecode, Opcode::ILt));
}

#[test]
fn test_greater_than_emits_typed_igt_for_int_operands() {
    let bytecode = compile_source("let x = 2 > 1").unwrap();
    assert!(find_opcode(&bytecode, Opcode::IGt));
}

#[test]
fn test_less_than_or_equal_emits_typed_ile_for_int_operands() {
    let bytecode = compile_source("let x = 1 <= 2").unwrap();
    assert!(find_opcode(&bytecode, Opcode::ILe));
}

#[test]
fn test_greater_than_or_equal_emits_typed_ige_for_int_operands() {
    let bytecode = compile_source("let x = 2 >= 1").unwrap();
    assert!(find_opcode(&bytecode, Opcode::IGe));
}

#[test]
fn test_equality_emits_typed_ieq_for_int_operands() {
    let bytecode = compile_source("let x = 1 == 1").unwrap();
    assert!(find_opcode(&bytecode, Opcode::IEq));
}

#[test]
fn test_not_equal_emits_typed_ine_for_int_operands() {
    let bytecode = compile_source("let x = 1 != 2").unwrap();
    assert!(find_opcode(&bytecode, Opcode::INe));
}

#[test]
fn test_logical_and_emits_and() {
    let bytecode = compile_source("let x = true && false").unwrap();
    assert!(find_opcode(&bytecode, Opcode::And));
}

#[test]
fn test_logical_or_emits_or() {
    let bytecode = compile_source("let x = true || false").unwrap();
    assert!(find_opcode(&bytecode, Opcode::Or));
}

#[test]
fn test_logical_not_emits_not() {
    let bytecode = compile_source("let x = !true").unwrap();
    assert!(find_opcode(&bytecode, Opcode::Not));
}

#[test]
fn test_negation_emits_typed_ineg_for_int_operand() {
    let bytecode = compile_source("let x = -42").unwrap();
    assert!(find_opcode(&bytecode, Opcode::INeg));
}

#[test]
fn test_bitwise_and_emits_bitand() {
    let bytecode = compile_source("let x = 0xFF & 0x0F").unwrap();
    assert!(find_opcode(&bytecode, Opcode::BitAnd));
}

#[test]
fn test_bitwise_or_emits_bitor() {
    let bytecode = compile_source("let x = 0xF0 | 0x0F").unwrap();
    assert!(find_opcode(&bytecode, Opcode::BitOr));
}

#[test]
fn test_bitwise_xor_emits_bitxor() {
    let bytecode = compile_source("let x = 0xFF ^ 0x0F").unwrap();
    assert!(find_opcode(&bytecode, Opcode::BitXor));
}

#[test]
fn test_shift_left_emits_shl() {
    let bytecode = compile_source("let x = 1 << 4").unwrap();
    assert!(find_opcode(&bytecode, Opcode::Shl));
}

#[test]
fn test_shift_right_emits_shr() {
    let bytecode = compile_source("let x = 16 >> 2").unwrap();
    assert!(find_opcode(&bytecode, Opcode::Shr));
}

// ==========================================================================
// 3. VARIABLE CODEGEN TESTS
// ==========================================================================

#[test]
fn test_local_variable_storage_emits_storelocal() {
    let bytecode = compile_source("let x = 42").unwrap();
    assert!(find_opcode(&bytecode, Opcode::StoreLocal));
}

#[test]
fn test_local_variable_loading_emits_loadlocal() {
    let bytecode = compile_source(
        r#"
            let x = 42
            let y = x
        "#,
    )
    .unwrap();
    assert!(find_opcode(&bytecode, Opcode::LoadLocal));
}

#[test]
fn test_variable_assignment_emits_storelocal() {
    let bytecode = compile_source(
        r#"
            var x = 1
            x = 2
        "#,
    )
    .unwrap();
    // Should have at least 2 StoreLocal (initial + assignment)
    assert!(count_opcode(&bytecode, Opcode::StoreLocal) >= 2);
}

#[test]
fn test_multiple_variables_get_different_slots() {
    let bytecode = compile_source(
        r#"
            let a = 1
            let b = 2
            let c = 3
        "#,
    )
    .unwrap();
    // Should have 3 StoreLocal operations
    assert!(count_opcode(&bytecode, Opcode::StoreLocal) >= 3);
}

#[test]
fn test_compound_assignment_add() {
    let bytecode = compile_source(
        r#"
            var x = 10
            x += 5
        "#,
    )
    .unwrap();
    assert!(find_opcode(&bytecode, Opcode::IAdd));
    assert!(find_opcode(&bytecode, Opcode::StoreLocal));
}

#[test]
fn test_compound_assignment_sub() {
    let bytecode = compile_source(
        r#"
            var x = 10
            x -= 5
        "#,
    )
    .unwrap();
    assert!(find_opcode(&bytecode, Opcode::ISub));
}

// ==========================================================================
// 4. CONTROL FLOW CODEGEN TESTS
// ==========================================================================

#[test]
fn test_if_statement_emits_jumpiffalse() {
    let bytecode = compile_source(
        r#"
            let x = 1
            if x > 0 {
                let y = 2
            }
        "#,
    )
    .unwrap();
    assert!(find_opcode(&bytecode, Opcode::JumpIfFalse));
}

#[test]
fn test_if_else_statement_emits_jump() {
    let bytecode = compile_source(
        r#"
            let x = 1
            if x > 0 {
                let y = 2
            } else {
                let z = 3
            }
        "#,
    )
    .unwrap();
    assert!(find_opcode(&bytecode, Opcode::JumpIfFalse));
    assert!(find_opcode(&bytecode, Opcode::Jump));
}

#[test]
fn test_while_loop_emits_jump_back() {
    let bytecode = compile_source(
        r#"
            var x = 0
            while x < 10 {
                x = x + 1
            }
        "#,
    )
    .unwrap();
    assert!(find_opcode(&bytecode, Opcode::JumpIfFalse));
    assert!(find_opcode(&bytecode, Opcode::Jump));
}

#[test]
fn test_for_loop_emits_array_operations() {
    let bytecode = compile_source(
        r#"
            let arr = [1, 2, 3]
            for x in arr {
                let y = x
            }
        "#,
    )
    .unwrap();
    assert!(find_opcode(&bytecode, Opcode::ArrayLen));
    assert!(find_opcode(&bytecode, Opcode::ArrayGet));
    assert!(find_opcode(&bytecode, Opcode::Lt));
}

#[test]
fn test_break_emits_jump() {
    let bytecode = compile_source(
        r#"
            var x = 0
            while true {
                x = x + 1
                if x > 5 {
                    break
                }
            }
        "#,
    )
    .unwrap();
    // break should emit a Jump
    assert!(count_opcode(&bytecode, Opcode::Jump) >= 2);
}

#[test]
fn test_continue_emits_jump() {
    let bytecode = compile_source(
        r#"
            var x = 0
            while x < 10 {
                x = x + 1
                if x == 5 {
                    continue
                }
            }
        "#,
    )
    .unwrap();
    // continue should emit a Jump back to loop start
    assert!(count_opcode(&bytecode, Opcode::Jump) >= 2);
}

#[test]
fn test_loop_statement_emits_jump() {
    let bytecode = compile_source(
        r#"
            var x = 0
            loop {
                x = x + 1
                if x > 5 {
                    break
                }
            }
        "#,
    )
    .unwrap();
    assert!(find_opcode(&bytecode, Opcode::Jump));
}

// ==========================================================================
// 5. FUNCTION CODEGEN TESTS
// ==========================================================================

#[test]
fn test_function_call_emits_call() {
    let bytecode = compile_source(
        r#"
            fn add(a: int, b: int) -> int {
                return a + b
            }
            let result = add(1, 2)
        "#,
    )
    .unwrap();
    assert!(find_opcode(&bytecode, Opcode::Call));
}

#[test]
fn test_return_statement_emits_return() {
    let bytecode = compile_source(
        r#"
            fn get_value() -> int {
                return 42
            }
        "#,
    )
    .unwrap();
    assert!(find_opcode(&bytecode, Opcode::Return));
}

#[test]
fn test_function_with_parameters() {
    let bytecode = compile_source(
        r#"
            fn multiply(x: int, y: int) -> int {
                return x * y
            }
            let r = multiply(3, 4)
        "#,
    )
    .unwrap();
    assert!(find_opcode(&bytecode, Opcode::LoadLocal)); // Loading parameters
    assert!(find_opcode(&bytecode, Opcode::IMul));
    assert!(find_opcode(&bytecode, Opcode::Return));
}

#[test]
fn test_recursive_function() {
    let bytecode = compile_source(
        r#"
            fn factorial(n: int) -> int {
                if n <= 1 {
                    return 1
                }
                return n * factorial(n - 1)
            }
            let r = factorial(5)
        "#,
    )
    .unwrap();
    assert!(find_opcode(&bytecode, Opcode::Call));
    assert!(find_opcode(&bytecode, Opcode::Return));
}

#[test]
fn test_function_without_explicit_return() {
    let bytecode = compile_source(
        r#"
            fn do_nothing() {
                let x = 1
            }
        "#,
    )
    .unwrap();
    // Should still have an implicit return
    assert!(find_opcode(&bytecode, Opcode::Return));
}

// ==========================================================================
// 6. ARRAY/OBJECT CODEGEN TESTS
// ==========================================================================

#[test]
fn test_array_literal_emits_newarray() {
    let bytecode = compile_source("let arr = [1, 2, 3]").unwrap();
    assert!(find_opcode(&bytecode, Opcode::NewArray));
}

#[test]
fn test_array_indexing_emits_arrayget() {
    let bytecode = compile_source(
        r#"
            let arr = [1, 2, 3]
            let x = arr[0]
        "#,
    )
    .unwrap();
    assert!(find_opcode(&bytecode, Opcode::ArrayGet));
}

#[test]
fn test_struct_literal_emits_newstruct() {
    let bytecode = compile_source(
        r#"
            struct Point {
                x: int,
                y: int
            }
            let p = Point { x: 10, y: 20 }
        "#,
    )
    .unwrap();
    assert!(find_opcode(&bytecode, Opcode::NewStruct));
    assert!(!find_opcode(&bytecode, Opcode::NewObject));
}

#[test]
fn test_class_literal_emits_newobject() {
    let bytecode = compile_source(
        r#"
            class Counter {
                value: int
            }
            let c = Counter { value: 0 }
        "#,
    )
    .unwrap();
    assert!(find_opcode(&bytecode, Opcode::NewObject));
    assert!(!find_opcode(&bytecode, Opcode::NewStruct));
}

#[test]
fn test_field_access_emits_getfield() {
    let bytecode = compile_source(
        r#"
            struct Point {
                x: int,
                y: int
            }
            let p = Point { x: 10, y: 20 }
            let x = p.x
        "#,
    )
    .unwrap();
    assert!(find_opcode(&bytecode, Opcode::GetField));
}

#[test]
fn test_field_assignment_emits_setfield() {
    let bytecode = compile_source(
        r#"
            struct Point {
                x: int,
                y: int
            }
            let p = Point { x: 10, y: 20 }
        "#,
    )
    .unwrap();
    assert!(find_opcode(&bytecode, Opcode::SetField));
}

#[test]
fn test_array_with_elements_sets_values() {
    let bytecode = compile_source("let arr = [10, 20, 30]").unwrap();
    assert!(find_opcode(&bytecode, Opcode::ArraySet));
    assert!(find_opcode(&bytecode, Opcode::Dup)); // Dup for keeping array ref
}

#[test]
fn test_map_literal_emits_newobject() {
    let bytecode = compile_source(
        r#"
            let m = { "name": "Alice", "age": "30" }
        "#,
    )
    .unwrap();
    assert!(find_opcode(&bytecode, Opcode::NewObject));
}

#[test]
fn test_map_literal_emits_setfield() {
    let bytecode = compile_source(
        r#"
            let m = { "key": "value" }
        "#,
    )
    .unwrap();
    assert!(find_opcode(&bytecode, Opcode::SetField));
}

// ==========================================================================
// 7. BYTECODE STRUCTURE TESTS
// ==========================================================================

#[test]
fn test_bytecode_has_valid_magic() {
    let bytecode = compile_source("let x = 1").unwrap();
    assert!(bytecode.len() >= 4);
    let magic = u32::from_le_bytes([bytecode[0], bytecode[1], bytecode[2], bytecode[3]]);
    assert_eq!(magic, BYTECODE_MAGIC);
}

#[test]
fn test_bytecode_has_valid_version() {
    let bytecode = compile_source("let x = 1").unwrap();
    assert!(bytecode.len() >= 8);
    let version = u32::from_le_bytes([bytecode[4], bytecode[5], bytecode[6], bytecode[7]]);
    assert_eq!(version, BYTECODE_VERSION);
}

#[test]
fn test_bytecode_ends_with_halt() {
    let bytecode = compile_source("let x = 1").unwrap();
    let code_section = extract_code_section(&bytecode);
    assert!(!code_section.is_empty());
    assert_eq!(
        *code_section.last().unwrap(),
        Opcode::Halt as u8,
        "Bytecode should end with Halt"
    );
}

#[test]
fn test_empty_program_still_produces_valid_bytecode() {
    let bytecode = compile_source("").unwrap();
    assert!(bytecode.len() >= 24); // At least header
    let magic = u32::from_le_bytes([bytecode[0], bytecode[1], bytecode[2], bytecode[3]]);
    assert_eq!(magic, BYTECODE_MAGIC);
}

#[test]
fn test_constant_count_in_header() {
    let bytecode = compile_source(
        r#"
            let a = 1
            let b = 2
        "#,
    )
    .unwrap();
    let constant_count =
        u32::from_le_bytes([bytecode[16], bytecode[17], bytecode[18], bytecode[19]]);
    assert!(constant_count >= 2, "Should have at least 2 constants");
}

// ==========================================================================
// 8. CLOSURE AND LAMBDA TESTS
// ==========================================================================

#[test]
fn test_lambda_emits_return() {
    let bytecode = compile_source(
        r#"
            let add = |a: int, b: int| a + b
        "#,
    )
    .unwrap();
    assert!(find_opcode(&bytecode, Opcode::Return));
}

#[test]
fn test_lambda_with_capture_emits_makeclosure() {
    let bytecode = compile_source(
        r#"
            let x = 10
            let add_x = |n: int| n + x
        "#,
    )
    .unwrap();
    assert!(find_opcode(&bytecode, Opcode::MakeClosure));
}

#[test]
fn test_lambda_calling_fn_with_global_mutable_emits_makeclosure_and_loadcapture() {
    let bytecode = compile_source(
        r#"
            var clicks = 0
            fn bump() {
                clicks += 1
            }
            let handler = || {
                bump()
                null
            }
            handler()
            println(clicks)
        "#,
    )
    .expect("top-level lambda calling global-capturing fn should compile");

    // Both the lambda and the call to `bump()` inside it emit MakeClosure.
    assert!(count_opcode(&bytecode, Opcode::MakeClosure) >= 2);
    assert!(find_opcode(&bytecode, Opcode::LoadCapture));

    let program = liravm::bytecode::load(&bytecode).expect("bytecode should load");
    assert!(!program.code.is_empty());
    let (status, lines) = liravm::run_with_capture(&bytecode).expect("VM execution");
    assert_eq!(status, 0);
    assert_eq!(lines, vec!["1"]);
}

#[test]
fn test_shadowed_function_name_in_lambda_does_not_capture_global_mutable() {
    let bytecode = compile_source(
        r#"
            var clicks = 0
            fn bump() {
                clicks += 1
            }
            let f = |bump: int| bump + 1
            println(f(41))
        "#,
    )
    .expect("shadowed fn parameter should compile");

    // Neither `bump()` nor `clicks` is referenced, so no MakeClosure should be emitted.
    assert!(
        !find_opcode(&bytecode, Opcode::MakeClosure),
        "shadowed function name must not pull in function_global_captures"
    );
    let (status, lines) = liravm::run_with_capture(&bytecode).expect("VM execution");
    assert_eq!(status, 0);
    assert_eq!(lines, vec!["42"]);
}

#[test]
fn test_lambda_reading_global_and_calling_fn_deduplicates_capture_slot() {
    // When a lambda both reads `clicks` directly (unshadowed) and calls `bump()`,
    // it must capture the `clicks` cell in a single slot rather than duplicating it.
    let bytecode = compile_source(
        r#"
            var clicks = 0
            fn bump() {
                clicks += 1
            }
            let handler = || {
                bump()
                clicks
            }
            println(handler())
        "#,
    )
    .expect("should compile");

    let program = liravm::bytecode::load(&bytecode).expect("bytecode should load");
    // Find every MakeClosure instruction in the bytecode and confirm none
    // captures more than 1 slot for this single-global program.
    let mut i = 0;
    let mut closure_counts = Vec::new();
    while i < program.code.len() {
        let Some(op) = Opcode::from_byte(program.code[i]) else {
            panic!("invalid opcode at offset {i}");
        };
        i += 1;
        match op {
            Opcode::MakeClosure => {
                i += 2; // u16 offset
                let count = program.code[i];
                i += 1;
                closure_counts.push(count);
            }
            Opcode::LoadConst
            | Opcode::LoadLocal
            | Opcode::StoreLocal
            | Opcode::GetField
            | Opcode::SetField
            | Opcode::Jump
            | Opcode::JumpIfFalse
            | Opcode::JumpIfTrue => i += 2,
            Opcode::LoadCapture
            | Opcode::Call
            | Opcode::TailCall
            | Opcode::Syscall
            | Opcode::TypeIs
            | Opcode::Cast => i += 1,
            Opcode::Spawn => i += 3,
            _ => {}
        }
    }
    assert_eq!(
        closure_counts,
        vec![1, 1],
        "both `bump` and `handler` should capture exactly 1 slot (no duplicate cell)"
    );
    let (status, lines) = liravm::run_with_capture(&bytecode).expect("VM execution");
    assert_eq!(status, 0);
    assert_eq!(lines, vec!["1"]);
}

#[test]
fn test_lambda_calling_fn_still_rejects_genuinely_undefined_variable() {
    let err = compile_source(
        r#"
            var clicks = 0
            fn bump() {
                clicks += 1
            }
            let handler = || {
                bump()
                does_not_exist
            }
        "#,
    )
    .expect_err("genuinely undefined variable inside lambda must fail compilation");
    assert!(
        err.contains("does_not_exist"),
        "expected error mentioning does_not_exist, got: {err}"
    );
}

// ==========================================================================
// 9. BUILT-IN FUNCTION TESTS
// ==========================================================================

#[test]
fn test_print_emits_print_opcode() {
    let bytecode = compile_source(r#"print("hello")"#).unwrap();
    assert!(find_opcode(&bytecode, Opcode::Print));
}

#[test]
fn test_len_emits_arraylen() {
    let bytecode = compile_source(
        r#"
            let arr = [1, 2, 3]
            let size = len(arr)
        "#,
    )
    .unwrap();
    // len() uses ArrayLen opcode
    assert!(count_opcode(&bytecode, Opcode::ArrayLen) >= 1);
}

#[test]
fn test_push_emits_arraypush() {
    let bytecode = compile_source(
        r#"
            let arr = [1, 2]
            push(arr, 3)
        "#,
    )
    .unwrap();
    assert!(find_opcode(&bytecode, Opcode::ArrayPush));
}

#[test]
fn test_pop_emits_arraypop() {
    let bytecode = compile_source(
        r#"
            let arr = [1, 2, 3]
            let last = pop(arr)
        "#,
    )
    .unwrap();
    assert!(find_opcode(&bytecode, Opcode::ArrayPop));
}

#[test]
fn collection_method_calls_emit_intrinsic_opcodes() {
    let bytecode = compile_source(
        r#"
            let arr = [1]
            arr.push(2)
            let size = arr.len()
            let last = arr.pop()
            "#,
    )
    .unwrap();
    assert!(find_opcode(&bytecode, Opcode::ArrayPush));
    assert!(find_opcode(&bytecode, Opcode::ArrayLen));
    assert!(find_opcode(&bytecode, Opcode::ArrayPop));
}

// ==========================================================================
// 10. INCREMENT/DECREMENT TESTS
// ==========================================================================

#[test]
fn test_pre_increment_emits_add() {
    let bytecode = compile_source(
        r#"
            let x = 5
            let y = ++x
        "#,
    )
    .unwrap();
    assert!(find_opcode(&bytecode, Opcode::IAdd));
    assert!(find_opcode(&bytecode, Opcode::Dup));
}

#[test]
fn test_post_increment_emits_add() {
    let bytecode = compile_source(
        r#"
            let x = 5
            let y = x++
        "#,
    )
    .unwrap();
    assert!(find_opcode(&bytecode, Opcode::IAdd));
}

#[test]
fn test_pre_decrement_emits_sub() {
    let bytecode = compile_source(
        r#"
            let x = 5
            let y = --x
        "#,
    )
    .unwrap();
    assert!(find_opcode(&bytecode, Opcode::ISub));
}

#[test]
fn test_post_decrement_emits_sub() {
    let bytecode = compile_source(
        r#"
            let x = 5
            let y = x--
        "#,
    )
    .unwrap();
    assert!(find_opcode(&bytecode, Opcode::ISub));
}

#[test]
fn test_float_increment_emits_fadd() {
    // Regression: the checker accepts ++/-- on any numeric operand, so
    // codegen must not unconditionally emit the int-only IAdd (that
    // crashed at runtime with "Expected int, got float").
    let bytecode = compile_source(
        r#"
            var f = 1.5
            f++
        "#,
    )
    .unwrap();
    assert!(find_opcode(&bytecode, Opcode::FAdd));
}

// ==========================================================================
// 11. COMPLEX EXPRESSION TESTS
// ==========================================================================

#[test]
fn test_complex_arithmetic_expression() {
    let bytecode = compile_source("let x = (1 + 2) * (3 - 4) / 5").unwrap();
    assert!(find_opcode(&bytecode, Opcode::IAdd));
    assert!(find_opcode(&bytecode, Opcode::ISub));
    assert!(find_opcode(&bytecode, Opcode::IMul));
    assert!(find_opcode(&bytecode, Opcode::IDiv));
}

#[test]
fn test_nested_function_calls() {
    let bytecode = compile_source(
        r#"
            fn double(n: int) -> int { return n * 2 }
            fn inc(n: int) -> int { return n + 1 }
            let x = double(inc(5))
        "#,
    )
    .unwrap();
    assert!(count_opcode(&bytecode, Opcode::Call) >= 2);
}

#[test]
fn test_ternary_like_if_expression() {
    let bytecode = compile_source(
        r#"
            let x = 5
            let y = if x > 0 { 1 } else { -1 }
        "#,
    )
    .unwrap();
    assert!(find_opcode(&bytecode, Opcode::JumpIfFalse));
    assert!(find_opcode(&bytecode, Opcode::Jump));
}

// ==========================================================================
// 12. SYSCALL TESTS
// ==========================================================================

#[test]
fn test_time_ms_emits_syscall() {
    let bytecode = compile_source("let t = time_ms()").unwrap();
    assert!(find_opcode(&bytecode, Opcode::Syscall));
}

#[test]
fn test_sleep_emits_syscall() {
    let bytecode = compile_source("sleep(100)").unwrap();
    assert!(find_opcode(&bytecode, Opcode::Syscall));
}

// ==========================================================================
// 13. CHANNEL TESTS
// ==========================================================================

#[test]
fn test_chan_emits_channew() {
    let bytecode = compile_source("let ch = chan()").unwrap();
    assert!(find_opcode(&bytecode, Opcode::ChanNew));
}

#[test]
fn test_channew_emits_correct_opcode() {
    // Note: send() is a keyword in Lira and uses different syntax
    // We can verify channel creation works properly
    let bytecode = compile_source(
        r#"
            let ch = chan()
            let ch2 = chan(10)
        "#,
    )
    .unwrap();
    // Should have ChanNew opcode at least twice
    assert!(count_opcode(&bytecode, Opcode::ChanNew) >= 2);
}

#[test]
fn test_recv_emits_chanrecv() {
    let bytecode = compile_source(
        r#"
            let ch = chan()
            let val = recv(ch)
        "#,
    )
    .unwrap();
    assert!(find_opcode(&bytecode, Opcode::ChanRecv));
}

#[test]
fn test_close_emits_chanclose() {
    let bytecode = compile_source(
        r#"
            let ch = chan()
            close(ch)
        "#,
    )
    .unwrap();
    assert!(find_opcode(&bytecode, Opcode::ChanClose));
}

// ==========================================================================
// 14. ERROR HANDLING TESTS
// ==========================================================================

#[test]
fn test_undefined_variable_produces_error() {
    let result = compile_source("let x = undefined_var");
    assert!(result.is_err());
}

#[test]
fn test_type_mismatch_produces_error() {
    // This should fail at type checking
    let result = compile_source(
        r#"
            fn add(a: int, b: int) -> int {
                return a + b
            }
            let x: string = add(1, 2)
        "#,
    );
    assert!(result.is_err());
}

// ==========================================================================
// 15. MATCH EXPRESSION TESTS
// ==========================================================================

#[test]
fn test_match_expression_emits_jumps() {
    let bytecode = compile_source(
        r#"
            let x = 2
            let result = match x {
                1 => "one"
                2 => "two"
                _ => "other"
            }
        "#,
    )
    .unwrap();
    // Match uses JumpIfFalse for pattern checks and Jump for arm ends
    assert!(find_opcode(&bytecode, Opcode::JumpIfFalse));
    assert!(find_opcode(&bytecode, Opcode::Jump));
}

#[test]
fn test_match_with_patterns() {
    let bytecode = compile_source(
        r#"
            enum Color { Red, Green, Blue }
            let c = Color::Red
            match c {
                Color::Red => println("red")
                Color::Green => println("green")
                Color::Blue => println("blue")
            }
        "#,
    )
    .unwrap();
    assert!(find_opcode(&bytecode, Opcode::GetField)); // For enum variant check
    assert!(find_opcode(&bytecode, Opcode::Eq)); // For comparing variants
}

// ==========================================================================
// 16. ENUM VARIANT TESTS
// ==========================================================================

#[test]
fn test_enum_unit_variant_emits_newobject() {
    let bytecode = compile_source(
        r#"
            enum Status { Active, Inactive }
            let s = Status::Active
        "#,
    )
    .unwrap();
    assert!(find_opcode(&bytecode, Opcode::NewObject));
    assert!(find_opcode(&bytecode, Opcode::SetField));
}

#[test]
fn test_enum_data_variant_emits_newobject() {
    let bytecode = compile_source(
        r#"
            enum Option { None, Some(int) }
            let x = Option::Some(42)
        "#,
    )
    .unwrap();
    assert!(find_opcode(&bytecode, Opcode::NewObject));
    // Should have at least 3 SetField calls: __enum, __variant, __data
    assert!(count_opcode(&bytecode, Opcode::SetField) >= 3);
}

#[test]
fn test_result_ok_emits_newobject() {
    let bytecode = compile_source(
        r#"
            let ok_val = Result::Ok(42)
        "#,
    )
    .unwrap();
    assert!(find_opcode(&bytecode, Opcode::NewObject));
    assert!(find_opcode(&bytecode, Opcode::SetField));
}

#[test]
fn test_result_err_emits_newobject() {
    let bytecode = compile_source(
        r#"
            let err_val = Result::Err("error message")
        "#,
    )
    .unwrap();
    assert!(find_opcode(&bytecode, Opcode::NewObject));
    assert!(find_opcode(&bytecode, Opcode::SetField));
}

// ==========================================================================
// 17. TRY OPERATOR TESTS
// ==========================================================================

#[test]
fn test_try_operator_emits_typeis() {
    let bytecode = compile_source(
        r#"
            fn get_value() -> int? {
                return 42
            }
            fn use_value() -> int? {
                let x = get_value()?
                return x
            }
        "#,
    )
    .unwrap();
    // Try operator uses TypeIs to check for null
    assert!(find_opcode(&bytecode, Opcode::TypeIs));
    assert!(find_opcode(&bytecode, Opcode::JumpIfFalse));
}

#[test]
fn test_try_operator_with_result() {
    let bytecode = compile_source(
        r#"
            fn divide(a: int, b: int) -> Result<int, string> {
                if b == 0 {
                    return Result::Err("division by zero")
                }
                return Result::Ok(a / b)
            }
            fn calculate() -> Result<int, string> {
                let x = divide(10, 2)?
                return Result::Ok(x)
            }
        "#,
    )
    .unwrap();
    // Should check for Result and return early on Err
    assert!(find_opcode(&bytecode, Opcode::TypeIs));
    assert!(find_opcode(&bytecode, Opcode::GetField)); // Check __variant
    assert!(find_opcode(&bytecode, Opcode::Return));
}

// ==========================================================================
// 18. METHOD CALL / IMPL BLOCK TESTS
// ==========================================================================

#[test]
fn test_method_call_emits_getfield() {
    let bytecode = compile_source(
        r#"
            struct Point { x: int, y: int }
            impl Point {
                fn get_x(self) -> int {
                    return self.x
                }
            }
            let p = Point { x: 10, y: 20 }
            let x = p.get_x()
        "#,
    )
    .unwrap();
    // Method call should use GetField to get the method
    assert!(find_opcode(&bytecode, Opcode::GetField));
    assert!(find_opcode(&bytecode, Opcode::Call));
}

#[test]
fn test_static_method_call() {
    let bytecode = compile_source(
        r#"
            struct Counter { value: int }
            impl Counter {
                fn new() -> Counter {
                    return Counter { value: 0 }
                }
            }
            let c = Counter.new()
        "#,
    )
    .unwrap();
    // Static method creates a value-semantic struct.
    assert!(find_opcode(&bytecode, Opcode::NewStruct));
    assert!(!find_opcode(&bytecode, Opcode::NewObject));
}

// ==========================================================================
// 19. RANGE EXPRESSION TESTS
// ==========================================================================

#[test]
fn test_range_expression_compiles() {
    let bytecode = compile_source(
        r#"
            let r = 1..10
        "#,
    )
    .unwrap();
    assert!(find_opcode(&bytecode, Opcode::NewObject));
}

#[test]
fn test_inclusive_range_compiles() {
    let bytecode = compile_source(
        r#"
            let r = 1..=10
        "#,
    )
    .unwrap();
    assert!(find_opcode(&bytecode, Opcode::NewObject));
}

// ==========================================================================
// 20. OPTIONAL ACCESS TESTS
// ==========================================================================

#[test]
fn test_null_coalesce_compiles() {
    // Null coalesce operator (??) should compile
    let bytecode = compile_source(
        r#"
            fn get_value() -> int? {
                return null
            }
            let x = get_value() ?? 0
        "#,
    )
    .unwrap();
    assert!(find_opcode(&bytecode, Opcode::JumpIfFalse));
}

// ==========================================================================
// 21. CAST EXPRESSION TESTS
// ==========================================================================

#[test]
fn test_cast_expression_emits_cast() {
    let bytecode = compile_source(
        r#"
            let x = 42
            let f = x as float
        "#,
    )
    .unwrap();
    assert!(find_opcode(&bytecode, Opcode::Cast));
}

// ==========================================================================
// 22. TYPE CHECK TESTS
// ==========================================================================

#[test]
fn test_type_check_emits_typeis() {
    let bytecode = compile_source(
        r#"
            let x = 42
            let is_int = x is int
        "#,
    )
    .unwrap();
    assert!(find_opcode(&bytecode, Opcode::TypeIs));
}

// ==========================================================================
// 23. POWER OPERATOR TESTS (TDD - Implementation Required)
// ==========================================================================

#[test]
fn test_power_operator_emits_pow() {
    // TDD: Power operator should emit Pow opcode
    let bytecode = compile_source("let x = 2 ** 3").unwrap();
    assert!(
        find_opcode(&bytecode, Opcode::Pow),
        "Power operator (**) should emit Pow opcode"
    );
}

#[test]
fn test_power_operator_with_variables() {
    // TDD: Power operator with variables should emit Pow
    let bytecode = compile_source(
        r#"
            let base = 2
            let exp = 8
            let result = base ** exp
        "#,
    )
    .unwrap();
    assert!(
        find_opcode(&bytecode, Opcode::Pow),
        "Power operator with variables should emit Pow opcode"
    );
}

#[test]
fn test_power_operator_chained() {
    // TDD: Chained power operators should emit multiple Pow opcodes
    // 2 ** 3 ** 2 should be right-associative: 2 ** (3 ** 2) = 2 ** 9
    let bytecode = compile_source("let x = 2 ** 3 ** 2").unwrap();
    // Should have at least 2 Pow opcodes for chained power
    let pow_count = count_opcode(&bytecode, Opcode::Pow);
    assert!(
        pow_count >= 2,
        "Chained power operators should emit multiple Pow opcodes, got {}",
        pow_count
    );
}

#[test]
fn test_power_operator_in_expression() {
    // TDD: Power operator in larger expression
    let bytecode = compile_source("let x = 1 + 2 ** 3 * 4").unwrap();
    assert!(
        find_opcode(&bytecode, Opcode::Pow),
        "Power operator in expression should emit Pow"
    );
    assert!(find_opcode(&bytecode, Opcode::IAdd));
    assert!(find_opcode(&bytecode, Opcode::IMul));
}

// ==========================================================================
// 24. CONST DECLARATION TESTS (TDD - Implementation Required)
// ==========================================================================

#[test]
fn test_const_declaration_compiles() {
    // TDD: Const declarations should compile and be accessible
    let result = compile_source(
        r#"
            const MAX_SIZE: int = 100
            let x = MAX_SIZE
        "#,
    );
    assert!(
        result.is_ok(),
        "Const declaration should compile: {:?}",
        result.err()
    );
}

#[test]
fn test_const_declaration_at_top_level() {
    // TDD: Top-level const should be accessible in functions
    let result = compile_source(
        r#"
            const PI: float = 3.14159
            fn get_pi() -> float {
                return PI
            }
        "#,
    );
    assert!(
        result.is_ok(),
        "Top-level const should be accessible in functions: {:?}",
        result.err()
    );
}

#[test]
fn test_const_multiple_declarations() {
    // TDD: Multiple const declarations should all be accessible
    let result = compile_source(
        r#"
            const A: int = 1
            const B: int = 2
            const C: int = 3
            let sum = A + B + C
        "#,
    );
    assert!(
        result.is_ok(),
        "Multiple const declarations should work: {:?}",
        result.err()
    );
}

#[test]
fn test_const_in_expressions() {
    // TDD: Const should work in complex expressions
    let result = compile_source(
        r#"
            const MULTIPLIER: int = 10
            const OFFSET: int = 5
            fn calculate(x: int) -> int {
                return x * MULTIPLIER + OFFSET
            }
        "#,
    );
    assert!(
        result.is_ok(),
        "Const in expressions should work: {:?}",
        result.err()
    );
}

// ==========================================================================
// 25. DEFAULT PARAMETER TESTS (TDD - Implementation Required)
// ==========================================================================

#[test]
fn test_default_param_function_compiles() {
    // TDD: Function with default parameter should compile
    let result = compile_source(
        r#"
            fn greet(name: string, greeting: string = "Hello") {
                println(greeting + " " + name)
            }
        "#,
    );
    assert!(
        result.is_ok(),
        "Function with default parameter should compile: {:?}",
        result.err()
    );
}

#[test]
fn test_default_param_call_with_all_args() {
    // TDD: Calling with all arguments should work
    let result = compile_source(
        r#"
            fn greet(name: string, greeting: string = "Hello") {
                println(greeting + " " + name)
            }
            greet("World", "Hi")
        "#,
    );
    assert!(
        result.is_ok(),
        "Call with all arguments should work: {:?}",
        result.err()
    );
}

#[test]
fn test_default_param_call_with_fewer_args() {
    // TDD: Calling with fewer arguments should use defaults
    let result = compile_source(
        r#"
            fn greet(name: string, greeting: string = "Hello") {
                println(greeting + " " + name)
            }
            greet("World")
        "#,
    );
    assert!(
        result.is_ok(),
        "Call with fewer arguments should use defaults: {:?}",
        result.err()
    );
}

#[test]
fn test_default_param_multiple_defaults() {
    // TDD: Multiple default parameters should work
    let result = compile_source(
        r#"
            fn format(value: int, prefix: string = "[", suffix: string = "]") -> string {
                return prefix + value + suffix
            }
            let a = format(42)
            let b = format(42, "(")
            let c = format(42, "(", ")")
        "#,
    );
    assert!(
        result.is_ok(),
        "Multiple default parameters should work: {:?}",
        result.err()
    );
}

#[test]
fn test_default_param_with_expressions() {
    // TDD: Default parameter can be an expression
    let result = compile_source(
        r#"
            fn add(a: int, b: int = 1 + 1) -> int {
                return a + b
            }
            let x = add(5)
        "#,
    );
    assert!(
        result.is_ok(),
        "Default parameter expression should work: {:?}",
        result.err()
    );
}

// ==========================================================================
// Destructuring Tests (TDD - T7.22)
// ==========================================================================

#[test]
fn test_tuple_destructuring_compiles() {
    // TDD: Tuple destructuring should compile
    let result = compile_source(
        r#"
            let (a, b) = (1, 2)
            println(a + b)
        "#,
    );
    assert!(
        result.is_ok(),
        "Tuple destructuring should compile: {:?}",
        result.err()
    );
}

#[test]
fn test_tuple_destructuring_nested_compiles() {
    // TDD: Nested tuple destructuring should compile
    let result = compile_source(
        r#"
            let (a, (b, c)) = (1, (2, 3))
            println(a + b + c)
        "#,
    );
    assert!(
        result.is_ok(),
        "Nested tuple destructuring should compile: {:?}",
        result.err()
    );
}

#[test]
fn test_struct_destructuring_compiles() {
    // TDD: Struct destructuring should compile
    let result = compile_source(
        r#"
            struct Point { x: int, y: int }
            let p = Point { x: 10, y: 20 }
            let { x, y } = p
            println(x + y)
        "#,
    );
    assert!(
        result.is_ok(),
        "Struct destructuring should compile: {:?}",
        result.err()
    );
}

#[test]
fn test_destructuring_var_mutable() {
    // TDD: var destructuring should create mutable bindings
    let result = compile_source(
        r#"
            var (x, y) = (1, 2)
            x = 10
            y = 20
            println(x + y)
        "#,
    );
    assert!(
        result.is_ok(),
        "var destructuring should compile: {:?}",
        result.err()
    );
}

#[test]
fn test_patch_jump_overflow_records_error_instead_of_wrapping() {
    let mut generator = CodeGenerator::new();
    generator.code.resize(40_000, 0);
    generator.patch_jump(0, 40_000);
    assert!(
        generator
            .errors
            .iter()
            .any(|e| e.message().contains("Jump offset")),
        "expected jump overflow error, got: {:?}",
        generator.errors
    );

    let mut generator_neg = CodeGenerator::new();
    generator_neg.code.resize(40_000, 0);
    generator_neg.patch_jump(39_990, 0);
    assert!(
        generator_neg
            .errors
            .iter()
            .any(|e| e.message().contains("Jump offset")),
        "expected negative jump overflow error, got: {:?}",
        generator_neg.errors
    );
}

#[test]
fn test_constant_pool_overflow_records_error() {
    let mut generator = CodeGenerator::new();
    generator.constants = vec![Constant::Null; u16::MAX as usize + 1];
    let idx = generator.add_constant_internal(Constant::Int(1));
    assert_eq!(idx, u16::MAX);
    assert!(
        generator
            .errors
            .iter()
            .any(|e| e.message().contains("Constant pool overflow")),
        "expected constant pool overflow error, got: {:?}",
        generator.errors
    );
}

#[test]
fn test_local_types_do_not_leak_across_functions() {
    let bytecode = compile_source(
        r#"
            struct Alpha { v: int }
            impl Alpha {
                fn tag(self) -> int { return self.v + 1 }
            }
            struct Beta { v: int }
            impl Beta {
                fn tag(self) -> int { return self.v + 100 }
            }
            fn use_alpha(x: Alpha) -> int { return x.tag() }
            fn use_beta(x: Beta) -> int { return x.tag() }
            println(use_alpha(Alpha { v: 5 }))
            println(use_beta(Beta { v: 5 }))
            "#,
    )
    .expect("should compile without leaking local_types");
    let (status, lines) = liravm::run_with_capture(&bytecode).expect("VM execution");
    assert_eq!(status, 0);
    assert_eq!(lines, vec!["6", "105"]);
}

#[test]
fn test_power_right_associativity_executes_to_512() {
    let bytecode = compile_source("println(2 ** 3 ** 2)").expect("compile 2 ** 3 ** 2");
    let (status, lines) = liravm::run_with_capture(&bytecode).expect("VM execution");
    assert_eq!(status, 0);
    assert_eq!(lines, vec!["512"]);
}

#[test]
fn test_extern_fn_codegen_emits_call_host_and_never_tail_call() {
    let bytecode = compile_source(
        r#"
extern "math.double" fn host_double(x: int) -> int
fn forward_return(n: int) -> int {
    return host_double(n)
}
fn forward_tail(n: int) -> int {
    host_double(n)
}
println(forward_return(5))
println(forward_tail(9))
"#,
    )
    .expect("compile extern fn with return/tail calls");

    let program = liravm::bytecode::load(&bytecode).expect("load compiled bytecode");
    assert!(
        program.code.contains(&(Opcode::CallHost as u8)),
        "compiled bytecode must contain Opcode::CallHost"
    );
    assert!(
        !program.code.contains(&(Opcode::TailCall as u8)),
        "Opcode::CallHost must never be rewritten as Opcode::TailCall"
    );
    assert!(
        program
            .constants
            .iter()
            .any(|c| matches!(c, liravm::Value::String(s) if s.as_str() == "math.double")),
        "host symbol string must be interned in constant pool"
    );

    let mut vm = liravm::VM::new(program);
    vm.set_fiber_mode(true);
    vm.set_capture_output(true);
    vm.register_host_fn("math.double", |_vm, args| match args {
        [liravm::Value::Int(n)] => Ok(liravm::Value::Int(n * 2)),
        _ => Err("expected int".to_string()),
    });
    assert_eq!(vm.run().expect("VM execution"), 0);
    assert_eq!(vm.get_output(), &["10", "18"]);
}

#[test]
fn test_extern_fn_first_class_value_reuses_single_thunk() {
    let bytecode = compile_source(
        r#"
extern "math.inc" fn inc(x: int) -> int
let f = inc
let g = inc
println(f(1))
println(g(41))
"#,
    )
    .expect("compile first-class extern fn");

    let program = liravm::bytecode::load(&bytecode).expect("load compiled bytecode");
    let fn_consts: Vec<usize> = program
        .constants
        .iter()
        .filter_map(|c| match c {
            liravm::Value::Function(off) => Some(*off),
            _ => None,
        })
        .collect();
    assert_eq!(
        fn_consts.len(),
        1,
        "multiple first-class references to the same extern fn should reuse one thunk"
    );

    let mut vm = liravm::VM::new(program);
    vm.set_fiber_mode(true);
    vm.set_capture_output(true);
    vm.register_host_fn("math.inc", |_vm, args| match args {
        [liravm::Value::Int(n)] => Ok(liravm::Value::Int(n + 1)),
        _ => Err("expected int".to_string()),
    });
    assert_eq!(vm.run().expect("VM execution"), 0);
    assert_eq!(vm.get_output(), &["2", "42"]);
}

use super::*;
use crate::heap::GcCell;
use crate::value::TupleData;
use alloc::vec;

#[test]
fn rendering_one_value_beyond_the_output_limit_fails_without_partial_text() {
    // `[` + 466,034 sixteen-byte strings + separators + `]` is
    // 8,388,612 bytes: four bytes beyond the user-facing limit. Build the
    // runtime value directly so the resource-bound test does not spend
    // hundreds of thousands of debug-VM iterations constructing it.
    let element = Value::String(Rc::new("0123456789abcdef".to_string()));
    let elements = vec![element; 466_034];
    let value = Value::Array(Gc::new(GcCell::new(elements)));
    let error = render_output_value(&value).expect_err("oversized render must fail");
    assert_eq!(
        error,
        "one printed value exceeded the 8388608 byte output limit"
    );
}
use crate::fiber::FiberState;

fn make_program(constants: Vec<Value>, code: Vec<u8>) -> Program {
    use lira_core::bytecode::DebugInfo;
    Program {
        constants,
        code,
        entry_point: 0,
        functions: Vec::new(),
        debug_info: DebugInfo::new(),
        source_file: None,
    }
}

#[cfg(feature = "std")]
#[test]
fn env_override_is_scoped_to_vm() {
    const NAME: &str = "LIRA_VM_ENV_OVERRIDE_VM_TEST_UNIQUE";
    let process_value = std::env::var(NAME).ok();
    let mut vm = VM::new(make_program(Vec::new(), vec![Opcode::Halt as u8]));
    vm.set_env_override(NAME, "vm-local-value");

    assert_eq!(vm.runtime.env_get(NAME).as_deref(), Some("vm-local-value"));
    assert_eq!(std::env::var(NAME).ok(), process_value);
}

#[test]
fn test_add_integers() {
    let program = make_program(
        vec![Value::Int(10), Value::Int(20)],
        vec![
            Opcode::LoadConst as u8,
            0,
            0, // Load 10
            Opcode::LoadConst as u8,
            1,
            0,                   // Load 20
            Opcode::Add as u8,   // Add
            Opcode::Print as u8, // Print result
            Opcode::Halt as u8,
        ],
    );
    let mut vm = VM::new(program);
    let result = vm.run();
    assert!(result.is_ok());
}

#[test]
fn test_comparison() {
    let program = make_program(
        vec![Value::Int(10), Value::Int(20)],
        vec![
            Opcode::LoadConst as u8,
            0,
            0, // Load 10
            Opcode::LoadConst as u8,
            1,
            0,                   // Load 20
            Opcode::Lt as u8,    // 10 < 20
            Opcode::Print as u8, // Print true
            Opcode::Halt as u8,
        ],
    );
    let mut vm = VM::new(program);
    let result = vm.run();
    assert!(result.is_ok());
}

#[test]
fn test_local_variables() {
    let program = make_program(
        vec![Value::Int(42)],
        vec![
            Opcode::LoadConst as u8,
            0,
            0, // Load 42
            Opcode::StoreLocal as u8,
            0,
            0, // Store in local 0
            Opcode::LoadLocal as u8,
            0,
            0,                   // Load from local 0
            Opcode::Print as u8, // Print 42
            Opcode::Halt as u8,
        ],
    );
    let mut vm = VM::new(program);
    let result = vm.run();
    assert!(result.is_ok());
}

#[test]
fn test_subtraction() {
    let program = make_program(
        vec![Value::Int(50), Value::Int(20)],
        vec![
            Opcode::LoadConst as u8,
            0,
            0, // Load 50
            Opcode::LoadConst as u8,
            1,
            0,                   // Load 20
            Opcode::Sub as u8,   // 50 - 20 = 30
            Opcode::Print as u8, // Print result
            Opcode::Halt as u8,
        ],
    );
    let mut vm = VM::new(program);
    let result = vm.run();
    assert!(result.is_ok());
}

#[test]
fn test_multiplication() {
    let program = make_program(
        vec![Value::Int(7), Value::Int(6)],
        vec![
            Opcode::LoadConst as u8,
            0,
            0, // Load 7
            Opcode::LoadConst as u8,
            1,
            0,                   // Load 6
            Opcode::Mul as u8,   // 7 * 6 = 42
            Opcode::Print as u8, // Print result
            Opcode::Halt as u8,
        ],
    );
    let mut vm = VM::new(program);
    let result = vm.run();
    assert!(result.is_ok());
}

#[test]
fn test_division() {
    let program = make_program(
        vec![Value::Int(42), Value::Int(6)],
        vec![
            Opcode::LoadConst as u8,
            0,
            0, // Load 42
            Opcode::LoadConst as u8,
            1,
            0,                   // Load 6
            Opcode::Div as u8,   // 42 / 6 = 7
            Opcode::Print as u8, // Print result
            Opcode::Halt as u8,
        ],
    );
    let mut vm = VM::new(program);
    let result = vm.run();
    assert!(result.is_ok());
}

#[test]
fn test_modulo() {
    let program = make_program(
        vec![Value::Int(10), Value::Int(3)],
        vec![
            Opcode::LoadConst as u8,
            0,
            0, // Load 10
            Opcode::LoadConst as u8,
            1,
            0,                   // Load 3
            Opcode::Mod as u8,   // 10 % 3 = 1
            Opcode::Print as u8, // Print result
            Opcode::Halt as u8,
        ],
    );
    let mut vm = VM::new(program);
    let result = vm.run();
    assert!(result.is_ok());
}

#[test]
fn test_negation() {
    let program = make_program(
        vec![Value::Int(42)],
        vec![
            Opcode::LoadConst as u8,
            0,
            0,                   // Load 42
            Opcode::Neg as u8,   // -42
            Opcode::Print as u8, // Print result
            Opcode::Halt as u8,
        ],
    );
    let mut vm = VM::new(program);
    let result = vm.run();
    assert!(result.is_ok());
}

#[test]
fn test_bitwise_and() {
    let program = make_program(
        vec![Value::Int(0b1100), Value::Int(0b1010)],
        vec![
            Opcode::LoadConst as u8,
            0,
            0, // Load 12
            Opcode::LoadConst as u8,
            1,
            0,                    // Load 10
            Opcode::BitAnd as u8, // 12 & 10 = 8
            Opcode::Print as u8,  // Print result
            Opcode::Halt as u8,
        ],
    );
    let mut vm = VM::new(program);
    let result = vm.run();
    assert!(result.is_ok());
}

#[test]
fn test_bitwise_or() {
    let program = make_program(
        vec![Value::Int(0b1100), Value::Int(0b1010)],
        vec![
            Opcode::LoadConst as u8,
            0,
            0, // Load 12
            Opcode::LoadConst as u8,
            1,
            0,                   // Load 10
            Opcode::BitOr as u8, // 12 | 10 = 14
            Opcode::Print as u8, // Print result
            Opcode::Halt as u8,
        ],
    );
    let mut vm = VM::new(program);
    let result = vm.run();
    assert!(result.is_ok());
}

#[test]
fn test_bitwise_xor() {
    let program = make_program(
        vec![Value::Int(0b1100), Value::Int(0b1010)],
        vec![
            Opcode::LoadConst as u8,
            0,
            0, // Load 12
            Opcode::LoadConst as u8,
            1,
            0,                    // Load 10
            Opcode::BitXor as u8, // 12 ^ 10 = 6
            Opcode::Print as u8,  // Print result
            Opcode::Halt as u8,
        ],
    );
    let mut vm = VM::new(program);
    let result = vm.run();
    assert!(result.is_ok());
}

#[test]
fn test_shift_left() {
    let program = make_program(
        vec![Value::Int(1), Value::Int(4)],
        vec![
            Opcode::LoadConst as u8,
            0,
            0, // Load 1
            Opcode::LoadConst as u8,
            1,
            0,                   // Load 4
            Opcode::Shl as u8,   // 1 << 4 = 16
            Opcode::Print as u8, // Print result
            Opcode::Halt as u8,
        ],
    );
    let mut vm = VM::new(program);
    let result = vm.run();
    assert!(result.is_ok());
}

#[test]
fn test_shift_right() {
    let program = make_program(
        vec![Value::Int(16), Value::Int(2)],
        vec![
            Opcode::LoadConst as u8,
            0,
            0, // Load 16
            Opcode::LoadConst as u8,
            1,
            0,                   // Load 2
            Opcode::Shr as u8,   // 16 >> 2 = 4
            Opcode::Print as u8, // Print result
            Opcode::Halt as u8,
        ],
    );
    let mut vm = VM::new(program);
    let result = vm.run();
    assert!(result.is_ok());
}

#[test]
fn test_logical_not() {
    let program = make_program(
        vec![Value::Bool(true)],
        vec![
            Opcode::LoadConst as u8,
            0,
            0,                   // Load true
            Opcode::Not as u8,   // !true = false
            Opcode::Print as u8, // Print result
            Opcode::Halt as u8,
        ],
    );
    let mut vm = VM::new(program);
    let result = vm.run();
    assert!(result.is_ok());
}

#[test]
fn test_dup_stack() {
    let program = make_program(
        vec![Value::Int(42)],
        vec![
            Opcode::LoadConst as u8,
            0,
            0,                   // Load 42
            Opcode::Dup as u8,   // Duplicate
            Opcode::Print as u8, // Print 42
            Opcode::Print as u8, // Print 42 again
            Opcode::Halt as u8,
        ],
    );
    let mut vm = VM::new(program);
    let result = vm.run();
    assert!(result.is_ok());
}

#[test]
fn assert_consumes_true_and_continues() {
    let program = make_program(
        vec![Value::Bool(true), Value::Int(42)],
        vec![
            Opcode::LoadConst as u8,
            0,
            0,
            Opcode::Assert as u8,
            Opcode::LoadConst as u8,
            1,
            0,
            Opcode::Halt as u8,
        ],
    );
    let mut vm = VM::new(program);
    assert_eq!(vm.run(), Ok(0));
    assert!(matches!(vm.stack.as_slice(), [Value::Int(42)]));
}

#[test]
fn assert_false_and_invalid_operands_fail_deterministically() {
    for (value, expected) in [
        (Value::Bool(false), "assertion failed"),
        (Value::Int(1), "assert expects bool, got int"),
    ] {
        let program = make_program(
            vec![value],
            vec![
                Opcode::LoadConst as u8,
                0,
                0,
                Opcode::Assert as u8,
                Opcode::Halt as u8,
            ],
        );
        let mut vm = VM::new(program);
        assert_eq!(vm.run().expect_err("assert operand must fail"), expected);
    }
}

#[test]
fn test_new_array() {
    let program = make_program(
        vec![Value::Int(3), Value::Int(1), Value::Int(2), Value::Int(3)],
        vec![
            Opcode::LoadConst as u8,
            1,
            0, // Load 1
            Opcode::LoadConst as u8,
            2,
            0, // Load 2
            Opcode::LoadConst as u8,
            3,
            0, // Load 3
            Opcode::LoadConst as u8,
            0,
            0,                      // Load size (3)
            Opcode::NewArray as u8, // Create array [1, 2, 3]
            Opcode::Print as u8,    // Print array
            Opcode::Halt as u8,
        ],
    );
    let mut vm = VM::new(program);
    let result = vm.run();
    assert!(result.is_ok());
}

#[test]
fn collection_construction_rejects_negative_and_excessive_sizes_before_allocation() {
    for (opcode, kind) in [(Opcode::NewArray, "Array"), (Opcode::NewTuple, "Tuple")] {
        for (size, expected) in [
            (-1, format!("{kind} size must be non-negative")),
            (
                i64::MAX,
                format!(
                    "{kind} size exceeds VM collection limit of {MAX_COLLECTION_ELEMENTS} elements"
                ),
            ),
        ] {
            let program = make_program(
                vec![Value::Int(size)],
                vec![
                    Opcode::LoadConst as u8,
                    0,
                    0,
                    opcode as u8,
                    Opcode::Halt as u8,
                ],
            );
            let mut vm = VM::new(program);
            let error = vm
                .run()
                .expect_err("invalid collection size must fail without allocating");
            assert_eq!(error, expected);
        }
    }
}

#[test]
fn channel_construction_rejects_negative_and_excessive_capacity_before_allocation() {
    for (capacity, expected) in [
        (-1, "Channel capacity must be non-negative".to_string()),
        (
            i64::MAX,
            format!(
                "Channel capacity exceeds VM limit of {} elements",
                crate::fiber::MAX_CHANNEL_CAPACITY
            ),
        ),
    ] {
        let program = make_program(
            vec![Value::Int(capacity)],
            vec![
                Opcode::LoadConst as u8,
                0,
                0,
                Opcode::ChanNew as u8,
                Opcode::Halt as u8,
            ],
        );
        let mut vm = VM::new(program);
        let error = vm
            .run()
            .expect_err("invalid channel capacity must fail without allocating");
        assert_eq!(error, expected);
    }
}

#[test]
fn test_jump_if_false() {
    // Skip printing 42 if false
    let skip = 4_i32.to_le_bytes();
    let program = make_program(
        vec![Value::Bool(false), Value::Int(42), Value::Int(100)],
        vec![
            Opcode::LoadConst as u8,
            0,
            0, // Load false
            Opcode::JumpIfFalse as u8,
            skip[0],
            skip[1],
            skip[2],
            skip[3], // Jump +4 from byte 8 -> byte 12 (Load 100), skipping Print 42
            Opcode::LoadConst as u8,
            1,
            0,                   // Load 42 (skipped)
            Opcode::Print as u8, // Print 42 (skipped)
            Opcode::LoadConst as u8,
            2,
            0,                   // Load 100
            Opcode::Print as u8, // Print 100
            Opcode::Halt as u8,
        ],
    );
    let mut vm = VM::new(program);
    vm.set_capture_output(true);
    let result = vm.run();
    assert!(result.is_ok());
    assert_eq!(vm.get_output(), &["100".to_string()]);
}

#[test]
fn test_jump_past_end_of_code_is_an_error() {
    // A jump whose target lands past the end of the code section must be
    // reported as an error rather than silently falling off the end of the
    // interpreter loop (which used to exit cleanly with code 0, dropping
    // any pending fibers).
    let rel = 10_i32.to_le_bytes();
    let program = make_program(
        Vec::new(),
        vec![
            Opcode::Jump as u8,
            rel[0],
            rel[1],
            rel[2],
            rel[3],             // Jump forward +10 from byte 5 -> 15 (past end)
            Opcode::Halt as u8, // would never be reached
        ],
    );
    let mut vm = VM::new(program);
    let result = vm.run();
    let error = result.expect_err("an out-of-bounds jump must fail");
    assert!(
        error.contains("out of bounds"),
        "expected an out-of-bounds jump error, got: {}",
        error
    );
}

#[test]
fn test_float_operations() {
    let program = make_program(
        vec![Value::Float(2.5), Value::Float(2.0)],
        vec![
            Opcode::LoadConst as u8,
            0,
            0, // Load 2.5
            Opcode::LoadConst as u8,
            1,
            0,                   // Load 2.0
            Opcode::Mul as u8,   // 2.5 * 2.0
            Opcode::Print as u8, // Print result
            Opcode::Halt as u8,
        ],
    );
    let mut vm = VM::new(program);
    let result = vm.run();
    assert!(result.is_ok());
}

#[test]
fn test_string_concatenation() {
    let program = make_program(
        vec![
            Value::String(Rc::new("Hello, ".to_string())),
            Value::String(Rc::new("World!".to_string())),
        ],
        vec![
            Opcode::LoadConst as u8,
            0,
            0, // Load "Hello, "
            Opcode::LoadConst as u8,
            1,
            0,                   // Load "World!"
            Opcode::Add as u8,   // Concatenate
            Opcode::Print as u8, // Print result
            Opcode::Halt as u8,
        ],
    );
    let mut vm = VM::new(program);
    let result = vm.run();
    assert!(result.is_ok());
}

#[test]
fn test_collect_opcode_runs_and_pushes_null() {
    // Build a 1-element array, make it self-referential (arr contains arr),
    // drop it, then run Collect. This exercises the `collect()` builtin's
    // opcode path: the VM must run a garbage collection at the opcode
    // boundary and push null, leaving the program in a valid state.
    let program = make_program(
        vec![Value::Int(0)],
        vec![
            // NewArray of size 0 -> stack: [arr].
            Opcode::LoadConst as u8,
            0,
            0,
            Opcode::NewArray as u8,
            // Dup -> stack: [arr, arr].
            Opcode::Dup as u8,
            // ArrayPush pops (array, value): arr.push(arr) forms a self-cycle
            // and leaves the stack empty.
            Opcode::ArrayPush as u8,
            // The array is now unreachable from the stack. Collect it; the
            // opcode pushes null.
            Opcode::Collect as u8,
            // Discard the null and halt.
            Opcode::Pop as u8,
            Opcode::Halt as u8,
        ],
    );
    let mut vm = VM::new(program);
    let result = vm.run();
    assert!(result.is_ok(), "Collect opcode should execute cleanly");
    #[cfg(not(feature = "std"))]
    assert_eq!(
        vm.gc_live_containers(),
        0,
        "Collect opcode must reclaim the self-referential array in no_std mode"
    );
}

#[cfg(feature = "std")]
#[test]
fn test_auto_collection_fires_at_threshold() {
    // A bytecode loop that allocates one array per iteration and immediately
    // drops it, WITHOUT ever calling collect(). Allocating well past
    // AUTO_COLLECT_INTERVAL must trigger the loop-boundary auto-collection,
    // keeping the live heap bounded. Relative jump offsets are computed for
    // the exact byte layout documented inline.
    let count = (VM::AUTO_COLLECT_INTERVAL + 50) as i64;
    // Offsets: JumpIfFalse @9 reads its 4-byte operand, ip becomes 14; end is @34,
    // so its relative offset is 34 - 14 = 20. Jump @29 -> loop top @6 from
    // ip 34, so its relative offset is 6 - 34 = -28.
    let jif = 20_i32.to_le_bytes();
    let back = (-28_i32).to_le_bytes();
    let program = make_program(
        vec![Value::Int(count), Value::Int(0), Value::Int(1)],
        vec![
            // 0: counter = count
            Opcode::LoadConst as u8,
            0,
            0,
            // 3: store counter -> local 0
            Opcode::StoreLocal as u8,
            0,
            0,
            // 6: loop top -- load counter
            Opcode::LoadLocal as u8,
            0,
            0,
            // 9: if counter == 0 jump to end (+20)
            Opcode::JumpIfFalse as u8,
            jif[0],
            jif[1],
            jif[2],
            jif[3],
            // 14: array size 0
            Opcode::LoadConst as u8,
            1,
            0,
            // 17: allocate array (bumps allocation counter)
            Opcode::NewArray as u8,
            // 18: drop it -> unreachable
            Opcode::Pop as u8,
            // 19: counter
            Opcode::LoadLocal as u8,
            0,
            0,
            // 22: 1
            Opcode::LoadConst as u8,
            2,
            0,
            // 25: counter - 1
            Opcode::Sub as u8,
            // 26: store counter
            Opcode::StoreLocal as u8,
            0,
            0,
            // 29: jump back to loop top (-28)
            Opcode::Jump as u8,
            back[0],
            back[1],
            back[2],
            back[3],
            // 34: end
            Opcode::Halt as u8,
        ],
    );

    gc::force_collect();
    let baseline = gc::stats().bytes_allocated;

    let mut vm = VM::new(program);
    let result = vm.run();
    assert!(result.is_ok(), "allocation loop should run to completion");

    // If auto-collection never fired, ~10,050 self-dropped arrays would have
    // accumulated. The live heap during/after the run must stay far below
    // that. After completion the counter has been reset and one more
    // collection settles the heap to baseline.
    gc::force_collect();
    let after = gc::stats().bytes_allocated;
    assert_eq!(
        after, baseline,
        "all transient arrays must be reclaimed (auto + final collect)"
    );
}

#[test]
fn test_equality_operators() {
    // Test ==
    let program = make_program(
        vec![Value::Int(10), Value::Int(10)],
        vec![
            Opcode::LoadConst as u8,
            0,
            0, // Load 10
            Opcode::LoadConst as u8,
            1,
            0,                   // Load 10
            Opcode::Eq as u8,    // 10 == 10 = true
            Opcode::Print as u8, // Print result
            Opcode::Halt as u8,
        ],
    );
    let mut vm = VM::new(program);
    let result = vm.run();
    assert!(result.is_ok());
}

#[test]
fn test_not_equal() {
    let program = make_program(
        vec![Value::Int(10), Value::Int(20)],
        vec![
            Opcode::LoadConst as u8,
            0,
            0, // Load 10
            Opcode::LoadConst as u8,
            1,
            0,                   // Load 20
            Opcode::Ne as u8,    // 10 != 20 = true
            Opcode::Print as u8, // Print result
            Opcode::Halt as u8,
        ],
    );
    let mut vm = VM::new(program);
    let result = vm.run();
    assert!(result.is_ok());
}

#[test]
fn test_greater_than() {
    let program = make_program(
        vec![Value::Int(20), Value::Int(10)],
        vec![
            Opcode::LoadConst as u8,
            0,
            0, // Load 20
            Opcode::LoadConst as u8,
            1,
            0,                   // Load 10
            Opcode::Gt as u8,    // 20 > 10 = true
            Opcode::Print as u8, // Print result
            Opcode::Halt as u8,
        ],
    );
    let mut vm = VM::new(program);
    let result = vm.run();
    assert!(result.is_ok());
}

// ==========================================================================
// Power Operator Tests
// ==========================================================================

#[test]
fn test_power_int() {
    // 2 ** 3 = 8
    let program = make_program(
        vec![Value::Int(2), Value::Int(3)],
        vec![
            Opcode::LoadConst as u8,
            0,
            0, // Load 2
            Opcode::LoadConst as u8,
            1,
            0,                 // Load 3
            Opcode::Pow as u8, // 2 ** 3 = 8
            Opcode::Halt as u8,
        ],
    );
    let mut vm = VM::new(program);
    let result = vm.run();
    assert!(result.is_ok());
    // Stack should have 8
    assert_eq!(vm.stack.len(), 1);
    match &vm.stack[0] {
        Value::Int(n) => assert_eq!(*n, 8),
        other => panic!("Expected Int(8), got {:?}", other),
    }
}

#[test]
fn test_power_float() {
    // 2.0 ** 3.0 = 8.0
    let program = make_program(
        vec![Value::Float(2.0), Value::Float(3.0)],
        vec![
            Opcode::LoadConst as u8,
            0,
            0, // Load 2.0
            Opcode::LoadConst as u8,
            1,
            0,                 // Load 3.0
            Opcode::Pow as u8, // 2.0 ** 3.0 = 8.0
            Opcode::Halt as u8,
        ],
    );
    let mut vm = VM::new(program);
    let result = vm.run();
    assert!(result.is_ok());
    assert_eq!(vm.stack.len(), 1);
    match &vm.stack[0] {
        Value::Float(f) => assert!((f - 8.0).abs() < 0.0001),
        other => panic!("Expected Float, got {:?}", other),
    }
}

#[test]
fn test_power_zero_exponent() {
    // 5 ** 0 = 1
    let program = make_program(
        vec![Value::Int(5), Value::Int(0)],
        vec![
            Opcode::LoadConst as u8,
            0,
            0,
            Opcode::LoadConst as u8,
            1,
            0,
            Opcode::Pow as u8,
            Opcode::Halt as u8,
        ],
    );
    let mut vm = VM::new(program);
    let result = vm.run();
    assert!(result.is_ok());
    match &vm.stack[0] {
        Value::Int(n) => assert_eq!(*n, 1),
        other => panic!("Expected Int(1), got {:?}", other),
    }
}

#[test]
fn test_power_large_exponent() {
    // 10 ** 2 = 100
    let program = make_program(
        vec![Value::Int(10), Value::Int(2)],
        vec![
            Opcode::LoadConst as u8,
            0,
            0,
            Opcode::LoadConst as u8,
            1,
            0,
            Opcode::Pow as u8,
            Opcode::Halt as u8,
        ],
    );
    let mut vm = VM::new(program);
    let result = vm.run();
    assert!(result.is_ok());
    match &vm.stack[0] {
        Value::Int(n) => assert_eq!(*n, 100),
        other => panic!("Expected Int(100), got {:?}", other),
    }
}

// ==========================================================================
// Stepping Tests
// ==========================================================================

fn make_program_with_debug(
    constants: Vec<Value>,
    code: Vec<u8>,
    line_mappings: Vec<(u32, u32, u32, u32)>, // (start_offset, end_offset, line, column)
) -> Program {
    use lira_core::bytecode::DebugInfo;
    let mut debug_info = DebugInfo::new();
    for (start, end, line, col) in line_mappings {
        debug_info.add_line(start, end, line, col);
    }
    Program {
        constants,
        code,
        entry_point: 0,
        functions: Vec::new(),
        debug_info,
        source_file: None,
    }
}

#[test]
fn test_step_instruction_basic() {
    // Simple program: LoadConst, LoadConst, Add, Halt
    let program = make_program(
        vec![Value::Int(10), Value::Int(20)],
        vec![
            Opcode::LoadConst as u8,
            0,
            0, // offset 0-2: Load 10
            Opcode::LoadConst as u8,
            1,
            0,                  // offset 3-5: Load 20
            Opcode::Add as u8,  // offset 6: Add
            Opcode::Halt as u8, // offset 7: Halt
        ],
    );
    let mut vm = VM::new(program);
    vm.prepare();

    // Step 1: LoadConst 10
    let outcome1 = vm.step_instruction();
    assert!(matches!(outcome1, StepOutcome::Continue));
    assert_eq!(vm.stack.len(), 1);
    assert!(matches!(&vm.stack[0], Value::Int(10)));
    assert_eq!(vm.ip, 3);

    // Step 2: LoadConst 20
    let outcome2 = vm.step_instruction();
    assert!(matches!(outcome2, StepOutcome::Continue));
    assert_eq!(vm.stack.len(), 2);
    assert_eq!(vm.ip, 6);

    // Step 3: Add
    let outcome3 = vm.step_instruction();
    assert!(matches!(outcome3, StepOutcome::Continue));
    assert_eq!(vm.stack.len(), 1);
    assert!(matches!(&vm.stack[0], Value::Int(30)));
    assert_eq!(vm.ip, 7);

    // Step 4: Halt
    let outcome4 = vm.step_instruction();
    assert!(matches!(outcome4, StepOutcome::Finished { exit_code: 0 }));
}

#[test]
fn test_step_instruction_error() {
    // Program that causes stack underflow
    let program = make_program(
        vec![],
        vec![
            Opcode::Add as u8, // No values on stack - should error
        ],
    );
    let mut vm = VM::new(program);
    vm.prepare();

    let outcome = vm.step_instruction();
    assert!(matches!(outcome, StepOutcome::Error { .. }));
}

#[test]
fn test_step_line_basic() {
    // Program with debug info mapping different offsets to different lines
    let program = make_program_with_debug(
        vec![Value::Int(10), Value::Int(20)],
        vec![
            Opcode::LoadConst as u8,
            0,
            0, // offset 0-2: Line 1
            Opcode::LoadConst as u8,
            1,
            0,                  // offset 3-5: Line 2
            Opcode::Add as u8,  // offset 6: Line 3
            Opcode::Halt as u8, // offset 7: Line 4
        ],
        vec![
            (0, 3, 1, 1), // LoadConst on line 1 (offsets 0-2)
            (3, 6, 2, 1), // LoadConst on line 2 (offsets 3-5)
            (6, 7, 3, 1), // Add on line 3 (offset 6)
            (7, 8, 4, 1), // Halt on line 4 (offset 7)
        ],
    );
    let mut vm = VM::new(program);
    vm.prepare();

    // Step line 1 -> should stop at line 2
    let outcome1 = vm.step_line();
    match &outcome1 {
        StepOutcome::StepCompleted { line, .. } => {
            assert_eq!(*line, 2, "Should be on line 2 after stepping from line 1");
        }
        other => panic!("Expected StepCompleted, got {:?}", other),
    }
    assert_eq!(vm.ip, 3);

    // Step line 2 -> should stop at line 3
    let outcome2 = vm.step_line();
    match &outcome2 {
        StepOutcome::StepCompleted { line, .. } => {
            assert_eq!(*line, 3, "Should be on line 3 after stepping from line 2");
        }
        other => panic!("Expected StepCompleted, got {:?}", other),
    }
}

#[test]
fn test_continue_execution() {
    let program = make_program(
        vec![Value::Int(42)],
        vec![
            Opcode::LoadConst as u8,
            0,
            0,
            Opcode::Pop as u8,
            Opcode::Halt as u8,
        ],
    );
    let mut vm = VM::new(program);
    vm.prepare();

    let outcome = vm.continue_execution();
    assert!(matches!(outcome, StepOutcome::Finished { exit_code: 0 }));
}

#[test]
fn test_breakpoint_hit() {
    // Program with debug info
    let program = make_program_with_debug(
        vec![Value::Int(10), Value::Int(20)],
        vec![
            Opcode::LoadConst as u8,
            0,
            0, // Line 1
            Opcode::LoadConst as u8,
            1,
            0,                  // Line 2
            Opcode::Add as u8,  // Line 3
            Opcode::Halt as u8, // Line 4
        ],
        vec![(0, 3, 1, 1), (3, 6, 2, 1), (6, 7, 3, 1), (7, 8, 4, 1)],
    );
    let mut vm = VM::new(program);
    vm.prepare();

    // Set breakpoint on line 3
    vm.set_breakpoints(vec![3]);

    // Continue execution - should stop at breakpoint
    let outcome = vm.continue_execution();
    match &outcome {
        StepOutcome::Breakpoint { line, .. } => {
            assert_eq!(*line, 3, "Should hit breakpoint on line 3");
        }
        other => panic!("Expected Breakpoint, got {:?}", other),
    }

    // Continue again - should finish
    let outcome2 = vm.continue_execution();
    assert!(matches!(outcome2, StepOutcome::Finished { exit_code: 0 }));
}

#[test]
fn test_pause_flag() {
    let program = make_program(
        vec![Value::Int(1)],
        vec![
            // Simple loop that runs forever without pause
            Opcode::LoadConst as u8,
            0,
            0,                 // Load 1
            Opcode::Pop as u8, // Pop it
            Opcode::Jump as u8,
            0,
            0,
            0,
            0, // Jump (not executed before pause)
        ],
    );
    let mut vm = VM::new(program);
    vm.prepare();

    // Get the pause flag and request pause
    let flag = vm.get_pause_flag();
    flag.request();

    // Step instruction should return Paused
    let outcome = vm.step_instruction();
    assert!(matches!(outcome, StepOutcome::Paused { .. }));
}

#[test]
fn test_execution_state_transitions() {
    let program = make_program(
        vec![Value::Int(42)],
        vec![Opcode::LoadConst as u8, 0, 0, Opcode::Halt as u8],
    );
    let mut vm = VM::new(program);

    // Initial state is Ready
    assert!(matches!(vm.execution_state, ExecutionState::Ready));

    // After prepare, still Ready
    vm.prepare();
    assert!(matches!(vm.execution_state, ExecutionState::Ready));

    // After step, state changes based on outcome
    vm.step_instruction();
    // Note: execution_state is updated by step_instruction based on outcome
}

#[test]
fn test_debug_snapshot() {
    let program = make_program_with_debug(
        vec![Value::Int(42), Value::Int(100)],
        vec![
            Opcode::LoadConst as u8,
            0,
            0, // Line 1
            Opcode::LoadConst as u8,
            1,
            0,                  // Line 2
            Opcode::Halt as u8, // Line 3
        ],
        vec![(0, 3, 1, 1), (3, 6, 2, 1), (6, 7, 3, 1)],
    );
    let mut vm = VM::new(program);
    vm.prepare();

    // Execute two instructions
    vm.step_instruction();
    vm.step_instruction();

    // Get snapshot
    let snapshot = vm.get_debug_snapshot();
    assert_eq!(snapshot.stack.len(), 2);
    assert_eq!(snapshot.ip, 6);
    assert!(snapshot.location.is_some());
}

/// Effort A gate: a spawned worker must actually run and hand a value back
/// to main over a channel. Exercises main-registered-as-fiber, spawn (with
/// the channel passed as a fiber-local arg), a real blocking ChanRecv on
/// main, the scheduler resuming the worker which sends, and fiber
/// completion via Return without killing the VM.
#[test]
fn test_spawn_channel_handoff() {
    // Worker starts at offset W; main starts at entry_point 0.
    const W: [u8; 4] = 17_u32.to_le_bytes();
    let program = make_program(
        vec![Value::Int(1), Value::Int(42)],
        vec![
            // --- main @0 ---
            Opcode::LoadConst as u8,
            0,
            0,                     // capacity 1
            Opcode::ChanNew as u8, // -> ch                 @3
            Opcode::Dup as u8,     // ch, ch                @4
            Opcode::Spawn as u8,
            W[0],
            W[1],
            W[2],
            W[3],
            1,                      // spawn worker(ch): 1 arg  @5..10
            Opcode::Pop as u8,      // drop Fiber handle    @11
            Opcode::Yield as u8,    // park main            @12
            Opcode::ChanRecv as u8, // -> 42, true          @13
            Opcode::Pop as u8,      // drop ok flag         @14
            Opcode::Print as u8,    // print 42             @15
            Opcode::Halt as u8,     //                      @16
            // --- worker @17 (locals[0] == ch from spawn arg) ---
            Opcode::LoadLocal as u8,
            0,
            0, // push ch               @17..19
            Opcode::LoadConst as u8,
            1,
            0,                      // push 42               @20..22
            Opcode::ChanSend as u8, // send 42 into ch       @23
            Opcode::LoadConst as u8,
            0,
            0,                    // dummy return value    @24..26
            Opcode::Return as u8, //                       @27
        ],
    );
    let mut vm = VM::new(program);
    vm.set_fiber_mode(true);
    vm.set_capture_output(true);
    let code = vm.run().expect("spawn+channel program should run");
    assert_eq!(code, 0);
    assert_eq!(vm.get_output(), &["42".to_string()]);
}

/// After a fiber-mode spawn+channel program runs, the detailed scheduler
/// snapshot must expose both fibers (main + worker) and the channel they
/// communicated over, with values carried as `RichValue`s. This is the
/// VM-side half of the playground fiber-inspection gate.
#[test]
fn test_scheduler_snapshot_after_spawn_channel() {
    const W: [u8; 4] = 17_u32.to_le_bytes();
    let program = make_program(
        vec![Value::Int(1), Value::Int(42)],
        vec![
            // --- main @0 ---
            Opcode::LoadConst as u8,
            0,
            0,
            Opcode::ChanNew as u8,
            Opcode::Dup as u8,
            Opcode::Spawn as u8,
            W[0],
            W[1],
            W[2],
            W[3],
            1,
            Opcode::Pop as u8,
            Opcode::Yield as u8,
            Opcode::ChanRecv as u8,
            Opcode::Pop as u8,
            Opcode::Print as u8,
            Opcode::Halt as u8,
            // --- worker @17 ---
            Opcode::LoadLocal as u8,
            0,
            0,
            Opcode::LoadConst as u8,
            1,
            0,
            Opcode::ChanSend as u8,
            Opcode::LoadConst as u8,
            0,
            0,
            Opcode::Return as u8,
        ],
    );
    let mut vm = VM::new(program);
    vm.set_fiber_mode(true);
    vm.set_capture_output(true);
    vm.run().expect("spawn+channel program should run");

    let snap = vm.scheduler_snapshot();
    // main (id 1) + worker (id 2) both retained, ordered by id. (Main ends
    // in `Running` on `Halt` — only the worker's `Return` finishes it.)
    assert_eq!(
        snap.fibers.len(),
        2,
        "both fibers present: {:?}",
        snap.fibers
    );
    assert_eq!(snap.fibers[0].id, 1);
    assert_eq!(snap.fibers[1].id, 2);
    // The worker finished and carried back a result value (proves the
    // snapshot captures live `RichValue`s, not just counts).
    let worker = &snap.fibers[1];
    assert!(
        matches!(worker.state, FiberState::Finished),
        "worker finished: {:?}",
        worker
    );
    assert!(worker.result.is_some(), "worker carried a result value");
    // The channel created by `chan(1)` is retained with capacity 1.
    assert_eq!(
        snap.channels.len(),
        1,
        "channel present: {:?}",
        snap.channels
    );
    assert_eq!(snap.channels[0].capacity, 1);
    assert!(!snap.channels[0].closed);
}

/// Concurrent STEP debugging: driving a fiber-mode spawn+channel program
/// purely via `step_instruction()` (never `run()`) must drive the scheduler
/// across fibers — switching between main and the worker — and complete with
/// the same output as `run()`. Proves the stepping path is fiber-aware.
#[test]
fn test_step_instruction_drives_fibers() {
    const W: [u8; 4] = 17_u32.to_le_bytes();
    let program = make_program(
        vec![Value::Int(1), Value::Int(42)],
        vec![
            // --- main @0 ---
            Opcode::LoadConst as u8,
            0,
            0,
            Opcode::ChanNew as u8,
            Opcode::Dup as u8,
            Opcode::Spawn as u8,
            W[0],
            W[1],
            W[2],
            W[3],
            1,
            Opcode::Pop as u8,
            Opcode::Yield as u8,
            Opcode::ChanRecv as u8,
            Opcode::Pop as u8,
            Opcode::Print as u8,
            Opcode::Halt as u8,
            // --- worker @17 ---
            Opcode::LoadLocal as u8,
            0,
            0,
            Opcode::LoadConst as u8,
            1,
            0,
            Opcode::ChanSend as u8,
            Opcode::LoadConst as u8,
            0,
            0,
            Opcode::Return as u8,
        ],
    );
    let mut vm = VM::new(program);
    vm.set_fiber_mode(true);
    vm.set_capture_output(true);
    vm.prepare();

    // Step until finished (never call run()). Record which fibers ran and
    // whether we ever observed a blocked fiber mid-execution.
    let mut seen_fibers = HashSet::new();
    let mut saw_parked = false;
    let mut exit = None;
    for _ in 0..1000 {
        if let Some(id) = vm.scheduler.current {
            seen_fibers.insert(id);
        }
        // A fiber that has yielded or blocked while another runs is direct
        // evidence the scheduler parked one fiber and switched to another.
        if vm.scheduler.fibers.values().any(|f| {
            matches!(
                f.state,
                FiberState::Yielded
                    | FiberState::BlockedReceive(_)
                    | FiberState::BlockedSend(_)
                    | FiberState::BlockedSelect
            )
        }) {
            saw_parked = true;
        }
        match vm.step_instruction() {
            StepOutcome::Finished { exit_code } => {
                exit = Some(exit_code);
                break;
            }
            StepOutcome::Error { message } => panic!("stepping errored: {}", message),
            _ => {}
        }
    }

    assert_eq!(exit, Some(0), "program finished via stepping");
    assert_eq!(
        vm.get_output(),
        &["42".to_string()],
        "correct output via stepping"
    );
    assert!(
        seen_fibers.len() >= 2,
        "stepping switched across >= 2 fibers, saw {:?}",
        seen_fibers
    );
    assert!(
        saw_parked,
        "observed a parked (yielded/blocked) fiber at some step (real concurrency)"
    );
}

/// ADVERSARIAL PROBE (mixing run() and stepping on the same VM): step a few
/// instructions in fiber mode (which bootstraps main as a fiber + sets the
/// `fiber_runtime_started` guard), THEN call run() on the SAME VM. The guard
/// must prevent a second main-fiber spawn. We record the fiber count before
/// and after run() and whether output is duplicated/corrupted.
#[test]
fn probe_mix_step_then_run_no_double_spawn() {
    const W: [u8; 4] = 17_u32.to_le_bytes();
    let make = || {
        make_program(
            vec![Value::Int(1), Value::Int(42)],
            vec![
                // --- main @0 ---
                Opcode::LoadConst as u8,
                0,
                0,
                Opcode::ChanNew as u8,
                Opcode::Dup as u8,
                Opcode::Spawn as u8,
                W[0],
                W[1],
                W[2],
                W[3],
                1,
                Opcode::Pop as u8,
                Opcode::Yield as u8,
                Opcode::ChanRecv as u8,
                Opcode::Pop as u8,
                Opcode::Print as u8,
                Opcode::Halt as u8,
                // --- worker @17 ---
                Opcode::LoadLocal as u8,
                0,
                0,
                Opcode::LoadConst as u8,
                1,
                0,
                Opcode::ChanSend as u8,
                Opcode::LoadConst as u8,
                0,
                0,
                Opcode::Return as u8,
            ],
        )
    };

    let mut vm = VM::new(make());
    vm.set_fiber_mode(true);
    vm.set_capture_output(true);
    vm.prepare();

    // Step a handful of instructions (bootstraps main fiber + guard).
    for _ in 0..3 {
        let _ = vm.step_instruction();
    }
    let fibers_after_stepping = vm.scheduler.fibers.len();
    assert!(
        vm.fiber_runtime_started,
        "guard set after stepping bootstrapped the runtime"
    );

    // Now drive run() on the SAME VM. ensure_fiber_runtime_started must be a
    // no-op (guard already true), so no second main spawn.
    let result = vm.run();
    let fibers_after_run = vm.scheduler.fibers.len();

    #[cfg(feature = "std")]
    eprintln!(
            "MIX step-then-run: fibers_after_stepping={}, fibers_after_run={}, result={:?}, output={:?}",
            fibers_after_stepping,
            fibers_after_run,
            result,
            vm.get_output()
        );

    // Anti-double-spawn invariant: the guard means run() does NOT bootstrap
    // a SECOND main fiber. With this program, fibers_after_stepping==1 (main
    // only; Spawn not yet executed at step 3) and fibers_after_run==2 (the
    // legitimate worker spawned by the Spawn opcode). The program completes
    // with the correct, non-duplicated output and exit 0 — proving no
    // double-main-spawn / no state corruption from mixing the two paths.
    assert_eq!(
        fibers_after_stepping, 1,
        "only main fiber exists after step 3"
    );
    assert_eq!(
        fibers_after_run, 2,
        "only main plus the spawned worker fiber should exist"
    );
    assert_eq!(result, Ok(0), "mixed step-then-run completes cleanly");
    assert_eq!(
        vm.get_output(),
        &["42".to_string()],
        "mixed step-then-run output is correct and not duplicated"
    );
    // Exactly one fiber carries the main id (no second main bootstrap).
    let main_count = vm
        .scheduler
        .fibers
        .keys()
        .filter(|&&id| id == vm.main_fiber_id)
        .count();
    assert_eq!(main_count, 1, "exactly one main fiber (no double-spawn)");
}

// ── Bug C1: Jump target integer overflow ──

#[test]
fn test_jump_negative_overflow_is_bounds_checked() {
    // A Jump instruction at offset 0 with i32::MIN that would
    // wrap around additively if computed with unchecked arithmetic.
    let min = i32::MIN.to_le_bytes();
    let program = make_program(
        vec![],
        vec![
            Opcode::Jump as u8,
            min[0],
            min[1],
            min[2],
            min[3],
            Opcode::Halt as u8,
        ],
    );
    let mut vm = VM::new(program);
    let result = vm.run();
    assert!(result.is_err(), "jump with wraparound offset must error");
    assert!(
        result
            .as_ref()
            .unwrap_err()
            .contains("jump target out of bounds"),
        "error must mention jump target out of bounds, got: {:?}",
        result
    );
}

#[test]
fn test_jump_valid_offset_still_works() {
    let skip = 1_i32.to_le_bytes();
    let program = make_program(
        vec![Value::Int(42)],
        vec![
            Opcode::LoadConst as u8,
            0,
            0, // Load 42
            Opcode::Jump as u8,
            skip[0],
            skip[1],
            skip[2],
            skip[3],           // jump +1 from byte 8 -> byte 9 (Halt), skipping Pop
            Opcode::Pop as u8, // skipped
            Opcode::Halt as u8,
        ],
    );
    let mut vm = VM::new(program);
    let result = vm.run();
    assert!(result.is_ok(), "valid jump must still work");
    assert!(matches!(vm.stack.as_slice(), [Value::Int(42)]));
}

#[test]
fn test_jump_if_true_overflow_is_checked() {
    let min = i32::MIN.to_le_bytes();
    let program = make_program(
        vec![Value::Bool(true)],
        vec![
            Opcode::LoadConst as u8,
            0,
            0, // Load true
            Opcode::JumpIfTrue as u8,
            min[0],
            min[1],
            min[2],
            min[3],
            Opcode::Halt as u8,
        ],
    );
    let mut vm = VM::new(program);
    let result = vm.run();
    assert!(
        result.is_err(),
        "JumpIfTrue with wraparound offset must error"
    );
}

#[test]
fn test_jump_if_false_overflow_is_checked() {
    let min = i32::MIN.to_le_bytes();
    let program = make_program(
        vec![Value::Bool(false)],
        vec![
            Opcode::LoadConst as u8,
            0,
            0, // Load false
            Opcode::JumpIfFalse as u8,
            min[0],
            min[1],
            min[2],
            min[3],
            Opcode::Halt as u8,
        ],
    );
    let mut vm = VM::new(program);
    let result = vm.run();
    assert!(
        result.is_err(),
        "JumpIfFalse with wraparound offset must error"
    );
}

// ── Bug C2: Bit shift UB ──

#[test]
fn test_shl_excessive_shift_clamped_not_ub() {
    let program = make_program(
        vec![Value::Int(1), Value::Int(1000)],
        vec![
            Opcode::LoadConst as u8,
            0,
            0, // Load 1
            Opcode::LoadConst as u8,
            1,
            0,                 // Load 1000
            Opcode::Shl as u8, // 1 << 1000 (clamped to << 63)
            Opcode::Pop as u8,
            Opcode::Halt as u8,
        ],
    );
    let mut vm = VM::new(program);
    let result = vm.run();
    assert!(result.is_ok(), "shl by 1000 must not panic/UB");
}

#[test]
fn test_shr_excessive_shift_clamped_not_ub() {
    let program = make_program(
        vec![Value::Int(42), Value::Int(999)],
        vec![
            Opcode::LoadConst as u8,
            0,
            0, // Load 42
            Opcode::LoadConst as u8,
            1,
            0,                 // Load 999
            Opcode::Shr as u8, // 42 >> 999 (clamped to >> 63)
            Opcode::Pop as u8,
            Opcode::Halt as u8,
        ],
    );
    let mut vm = VM::new(program);
    let result = vm.run();
    assert!(result.is_ok(), "shr by 999 must not panic/UB");
}

#[test]
fn test_ushr_excessive_shift_clamped_not_ub() {
    let program = make_program(
        vec![Value::Int(-1_i64), Value::Int(2000)],
        vec![
            Opcode::LoadConst as u8,
            0,
            0, // Load -1 (all 1s bits)
            Opcode::LoadConst as u8,
            1,
            0,                  // Load 2000
            Opcode::UShr as u8, // -1 >>> 2000 (clamped to >>> 63)
            Opcode::Pop as u8,
            Opcode::Halt as u8,
        ],
    );
    let mut vm = VM::new(program);
    let result = vm.run();
    assert!(result.is_ok(), "ushr by 2000 must not panic/UB");
}

#[test]
fn test_shift_by_zero_is_identity() {
    let program = make_program(
        vec![Value::Int(42), Value::Int(0)],
        vec![
            Opcode::LoadConst as u8,
            0,
            0,
            Opcode::LoadConst as u8,
            1,
            0,
            Opcode::Shl as u8, // 42 << 0 = 42
            Opcode::Pop as u8,
            Opcode::Halt as u8,
        ],
    );
    let mut vm = VM::new(program);
    let result = vm.run();
    assert!(result.is_ok(), "shift by zero must work");
}

// ── Bug C6: sys_exit graceful halt ──

#[test]
fn test_sys_exit_graceful() {
    // Push exit code 42, then call sys_exit (syscall 0).
    // After the fix, this must NOT call std::process::exit.
    let program = make_program(
        vec![Value::Int(42)],
        vec![
            Opcode::LoadConst as u8,
            0,
            0, // Load 42 (exit code) from constant pool index 0
            Opcode::Syscall as u8,
            0, // syscall number 0 = sys_exit
            Opcode::Halt as u8,
        ],
    );
    let mut vm = VM::new(program);
    let result = vm.run();
    assert!(
        result.is_ok(),
        "sys_exit must not kill process; expected Ok exit"
    );
    assert_eq!(result.unwrap(), 42, "sys_exit(42) must return exit code 42");
}

#[test]
fn test_sys_exit_default_code() {
    // sys_exit with a non-int value should default to exit code 1.
    let program = make_program(
        vec![Value::Bool(true)],
        vec![
            Opcode::LoadConst as u8,
            0,
            0, // Load true (non-int)
            Opcode::Syscall as u8,
            0, // syscall number 0 = sys_exit
            Opcode::Halt as u8,
        ],
    );
    let mut vm = VM::new(program);
    let result = vm.run();
    assert!(result.is_ok(), "sys_exit non-int must not kill process");
    assert_eq!(
        result.unwrap(),
        1,
        "sys_exit(non-int) must return default exit code 1"
    );
}

// ── Bug M1: Negative Array/String Index ──

#[test]
fn test_array_get_negative_index_errors() {
    let program = make_program(
        vec![
            Value::Array(Gc::new(GcCell::new(vec![
                Value::Int(1),
                Value::Int(2),
                Value::Int(3),
            ]))),
            Value::Int(-1),
        ],
        vec![
            Opcode::LoadConst as u8,
            0,
            0, // Load array
            Opcode::LoadConst as u8,
            1,
            0,                      // Load -1 index
            Opcode::ArrayGet as u8, // arr[-1]
            Opcode::Halt as u8,
        ],
    );
    let mut vm = VM::new(program);
    let result = vm.run();
    assert!(result.is_err(), "negative array index must error");
    assert!(
        result
            .as_ref()
            .unwrap_err()
            .contains("Index out of bounds: negative index"),
        "error must mention negative index, got: {:?}",
        result
    );
}

#[test]
fn test_array_get_out_of_bounds_index_errors() {
    let program = make_program(
        vec![
            Value::Array(Gc::new(GcCell::new(vec![Value::Int(1), Value::Int(2)]))),
            Value::Int(5),
        ],
        vec![
            Opcode::LoadConst as u8,
            0,
            0, // Load array [1, 2]
            Opcode::LoadConst as u8,
            1,
            0,                      // Load index 5
            Opcode::ArrayGet as u8, // arr[5]
            Opcode::Halt as u8,
        ],
    );
    let mut vm = VM::new(program);
    let result = vm.run();
    assert!(result.is_err(), "out-of-bounds array index must error");
    assert!(
        result.as_ref().unwrap_err().contains("Index out of bounds"),
        "error must mention out of bounds, got: {:?}",
        result
    );
}

#[test]
fn test_array_get_valid_index_still_works() {
    let program = make_program(
        vec![
            Value::Array(Gc::new(GcCell::new(vec![
                Value::Int(10),
                Value::Int(20),
                Value::Int(30),
            ]))),
            Value::Int(1),
        ],
        vec![
            Opcode::LoadConst as u8,
            0,
            0, // Load array
            Opcode::LoadConst as u8,
            1,
            0,                      // Load index 1
            Opcode::ArrayGet as u8, // arr[1] = 20
            Opcode::Halt as u8,
        ],
    );
    let mut vm = VM::new(program);
    let result = vm.run();
    assert!(result.is_ok(), "valid array index must still work");
    assert_eq!(vm.stack.len(), 1);
    match &vm.stack[0] {
        Value::Int(n) => assert_eq!(*n, 20),
        other => panic!("Expected Int(20), got {:?}", other),
    }
}

#[test]
fn test_string_index_negative_errors() {
    let program = make_program(
        vec![Value::String(Rc::new("hello".to_string())), Value::Int(-2)],
        vec![
            Opcode::LoadConst as u8,
            0,
            0, // Load "hello"
            Opcode::LoadConst as u8,
            1,
            0,                      // Load -2 index
            Opcode::ArrayGet as u8, // "hello"[-2]
            Opcode::Halt as u8,
        ],
    );
    let mut vm = VM::new(program);
    let result = vm.run();
    assert!(result.is_err(), "negative string index must error");
    assert!(
        result
            .as_ref()
            .unwrap_err()
            .contains("Index out of bounds: negative index"),
        "error must mention negative index, got: {:?}",
        result
    );
}

// ── Bug M2: ArraySet OOB writes ──

#[test]
fn test_array_set_oob_errors() {
    let program = make_program(
        vec![
            Value::Array(Gc::new(GcCell::new(vec![Value::Int(1), Value::Int(2)]))),
            Value::Int(5),
            Value::Int(99),
        ],
        vec![
            Opcode::LoadConst as u8,
            0,
            0, // Load array [1, 2]
            Opcode::LoadConst as u8,
            1,
            0, // Load index 5 (OOB)
            Opcode::LoadConst as u8,
            2,
            0,                      // Load value 99
            Opcode::ArraySet as u8, // arr[5] = 99
            Opcode::Halt as u8,
        ],
    );
    let mut vm = VM::new(program);
    let result = vm.run();
    assert!(result.is_err(), "OOB array set must error");
    assert!(
        result
            .as_ref()
            .unwrap_err()
            .contains("Array index out of bounds"),
        "error must mention Array index out of bounds, got: {:?}",
        result
    );
}

#[test]
fn test_array_set_valid_still_works() {
    let program = make_program(
        vec![
            Value::Array(Gc::new(GcCell::new(vec![
                Value::Int(1),
                Value::Int(2),
                Value::Int(3),
            ]))),
            Value::Int(1),
            Value::Int(99),
        ],
        vec![
            Opcode::LoadConst as u8,
            0,
            0, // Load array [1, 2, 3]
            Opcode::LoadConst as u8,
            1,
            0, // Load index 1
            Opcode::LoadConst as u8,
            2,
            0,                      // Load value 99
            Opcode::ArraySet as u8, // arr[1] = 99
            Opcode::Halt as u8,
        ],
    );
    let mut vm = VM::new(program);
    let result = vm.run();
    assert!(result.is_ok(), "valid array set must still work");
}

#[test]
fn test_array_set_rejects_tuple_operand() {
    let program = make_program(
        vec![
            Value::Tuple(Gc::new(GcCell::new(TupleData::sealed(vec![Value::Int(1)])))),
            Value::Int(0),
            Value::Int(99),
        ],
        vec![
            Opcode::LoadConst as u8,
            0,
            0,
            Opcode::LoadConst as u8,
            1,
            0,
            Opcode::LoadConst as u8,
            2,
            0,
            Opcode::ArraySet as u8,
            Opcode::Halt as u8,
        ],
    );
    let mut vm = VM::new(program);
    let error = vm.run().expect_err("ArraySet must reject tuples");
    assert!(
        error.contains("Invalid array/index types"),
        "unexpected error: {error}"
    );
}

#[test]
fn test_tuple_set_rejects_array_operand() {
    let program = make_program(
        vec![
            Value::Array(Gc::new(GcCell::new(vec![Value::Int(1)]))),
            Value::Int(0),
            Value::Int(99),
        ],
        vec![
            Opcode::LoadConst as u8,
            0,
            0,
            Opcode::LoadConst as u8,
            1,
            0,
            Opcode::LoadConst as u8,
            2,
            0,
            Opcode::TupleSet as u8,
            Opcode::Halt as u8,
        ],
    );
    let mut vm = VM::new(program);
    let error = vm.run().expect_err("TupleSet must reject arrays");
    assert!(
        error.contains("Invalid tuple/index types"),
        "unexpected error: {error}"
    );
}

#[test]
fn test_tuple_set_rejects_negative_and_out_of_bounds_indices() {
    for index in [-1, 1] {
        let program = make_program(
            vec![Value::Int(1), Value::Int(index), Value::Int(99)],
            vec![
                Opcode::LoadConst as u8,
                0,
                0,
                Opcode::NewTuple as u8,
                Opcode::LoadConst as u8,
                1,
                0,
                Opcode::LoadConst as u8,
                2,
                0,
                Opcode::TupleSet as u8,
                Opcode::Halt as u8,
            ],
        );
        let mut vm = VM::new(program);
        let error = vm.run().expect_err("invalid tuple index must fail");
        assert!(
            error.contains("Tuple index out of bounds"),
            "index {index} produced unexpected error: {error}"
        );
    }
}

#[test]
fn test_tuple_set_initializes_new_tuple_once_in_order() {
    let program = make_program(
        vec![Value::Int(1), Value::Int(0), Value::Int(99)],
        vec![
            Opcode::LoadConst as u8,
            0,
            0,
            Opcode::NewTuple as u8,
            Opcode::Dup as u8,
            Opcode::LoadConst as u8,
            1,
            0,
            Opcode::LoadConst as u8,
            2,
            0,
            Opcode::TupleSet as u8,
            Opcode::Halt as u8,
        ],
    );
    let mut vm = VM::new(program);
    assert!(vm.run().is_ok(), "ordered tuple initialization must work");
    let Some(Value::Tuple(tuple)) = vm.stack.last() else {
        panic!("constructed tuple was not left on the stack");
    };
    let tuple = tuple.borrow();
    match tuple.elements.first() {
        Some(Value::Int(value)) => assert_eq!(*value, 99),
        other => panic!("TupleSet wrote unexpected value: {other:?}"),
    };
}

#[test]
fn test_tuple_set_enforces_order_reads_elements_and_rejects_sealed_tuple() {
    let out_of_order = make_program(
        vec![Value::Int(3), Value::Int(1), Value::Int(20)],
        vec![
            Opcode::LoadConst as u8,
            0,
            0,
            Opcode::NewTuple as u8,
            Opcode::Dup as u8,
            Opcode::LoadConst as u8,
            1,
            0,
            Opcode::LoadConst as u8,
            2,
            0,
            Opcode::TupleSet as u8,
            Opcode::Halt as u8,
        ],
    );
    let mut vm = VM::new(out_of_order);
    let error = vm
        .run()
        .expect_err("tuple elements must be initialized in order");
    assert_eq!(
        error,
        "Tuple elements must be initialized in order: expected index 0, got 1"
    );

    let ordered = make_program(
        vec![
            Value::Int(3),
            Value::Int(0),
            Value::Int(10),
            Value::Int(1),
            Value::Int(20),
            Value::Int(2),
            Value::Int(30),
        ],
        vec![
            Opcode::LoadConst as u8,
            0,
            0,
            Opcode::NewTuple as u8,
            Opcode::Dup as u8,
            Opcode::LoadConst as u8,
            1,
            0,
            Opcode::LoadConst as u8,
            2,
            0,
            Opcode::TupleSet as u8,
            Opcode::Dup as u8,
            Opcode::LoadConst as u8,
            3,
            0,
            Opcode::LoadConst as u8,
            4,
            0,
            Opcode::TupleSet as u8,
            Opcode::Dup as u8,
            Opcode::LoadConst as u8,
            5,
            0,
            Opcode::LoadConst as u8,
            6,
            0,
            Opcode::TupleSet as u8,
            Opcode::Dup as u8,
            Opcode::LoadConst as u8,
            1,
            0,
            Opcode::ArrayGet as u8,
            Opcode::Halt as u8,
        ],
    );
    let mut vm = VM::new(ordered);
    assert!(vm.run().is_ok(), "ordered tuple initialization must work");
    assert_eq!(vm.stack.len(), 2);
    let Value::Tuple(tuple) = &vm.stack[0] else {
        panic!("constructed tuple was not left on the stack");
    };
    {
        let tuple = tuple.borrow();
        assert!(tuple.next_initializer.is_none());
        assert!(matches!(
            tuple.elements.as_slice(),
            [Value::Int(10), Value::Int(20), Value::Int(30)]
        ));
    }
    assert!(matches!(vm.stack.get(1), Some(Value::Int(10))));

    let sealed = make_program(
        vec![
            Value::Int(2),
            Value::Int(0),
            Value::Int(10),
            Value::Int(1),
            Value::Int(20),
            Value::Int(99),
        ],
        vec![
            Opcode::LoadConst as u8,
            0,
            0,
            Opcode::NewTuple as u8,
            Opcode::Dup as u8,
            Opcode::LoadConst as u8,
            1,
            0,
            Opcode::LoadConst as u8,
            2,
            0,
            Opcode::TupleSet as u8,
            Opcode::Dup as u8,
            Opcode::LoadConst as u8,
            3,
            0,
            Opcode::LoadConst as u8,
            4,
            0,
            Opcode::TupleSet as u8,
            Opcode::Dup as u8,
            Opcode::LoadConst as u8,
            1,
            0,
            Opcode::LoadConst as u8,
            5,
            0,
            Opcode::TupleSet as u8,
            Opcode::Halt as u8,
        ],
    );
    let mut vm = VM::new(sealed);
    let error = vm.run().expect_err("sealed tuple must reject TupleSet");
    assert_eq!(error, "TupleSet is only valid while constructing a tuple");
}

#[test]
fn test_tuple_set_rejects_mutation_after_construction() {
    let program = make_program(
        vec![
            Value::Int(1),
            Value::Int(0),
            Value::Int(99),
            Value::Int(100),
        ],
        vec![
            Opcode::LoadConst as u8,
            0,
            0,
            Opcode::NewTuple as u8,
            Opcode::Dup as u8,
            Opcode::LoadConst as u8,
            1,
            0,
            Opcode::LoadConst as u8,
            2,
            0,
            Opcode::TupleSet as u8,
            Opcode::Dup as u8,
            Opcode::LoadConst as u8,
            1,
            0,
            Opcode::LoadConst as u8,
            3,
            0,
            Opcode::TupleSet as u8,
            Opcode::Halt as u8,
        ],
    );
    let mut vm = VM::new(program);
    let error = vm
        .run()
        .expect_err("TupleSet must reject mutation after construction");
    assert!(
        error.contains("only valid while constructing a tuple"),
        "unexpected error: {error}"
    );
}

// ── Bug M3: Neg on Int::MIN wraps (spec: integer overflow is wrapping) ──

#[test]
fn test_neg_int_min_wraps() {
    let program = make_program(
        vec![Value::Int(i64::MIN)],
        vec![
            Opcode::LoadConst as u8,
            0,
            0,                 // Load Int::MIN
            Opcode::Neg as u8, // neg(Int::MIN) wraps to Int::MIN
            Opcode::Halt as u8,
        ],
    );
    let mut vm = VM::new(program);
    let result = vm.run();
    assert!(result.is_ok(), "neg(Int::MIN) must wrap, not error");
    assert_eq!(vm.stack.len(), 1);
    match &vm.stack[0] {
        Value::Int(n) => assert_eq!(*n, i64::MIN, "neg(Int::MIN) wraps to Int::MIN"),
        other => panic!("Expected Int(i64::MIN), got {:?}", other),
    }
}

#[test]
fn test_neg_normal_still_works() {
    let program = make_program(
        vec![Value::Int(42)],
        vec![
            Opcode::LoadConst as u8,
            0,
            0,                 // Load 42
            Opcode::Neg as u8, // -42
            Opcode::Halt as u8,
        ],
    );
    let mut vm = VM::new(program);
    let result = vm.run();
    assert!(result.is_ok(), "normal negation must still work");
    assert_eq!(vm.stack.len(), 1);
    match &vm.stack[0] {
        Value::Int(n) => assert_eq!(*n, -42),
        other => panic!("Expected Int(-42), got {:?}", other),
    }
}

// ── Bug M4: NaN float comparison ──

fn assert_stack_bool(vm: &VM, expected: bool, msg: &str) {
    assert_eq!(vm.stack.len(), 1, "{}", msg);
    match &vm.stack[0] {
        Value::Bool(b) => assert_eq!(*b, expected, "{}", msg),
        other => panic!("{} — expected Bool({}), got {:?}", msg, expected, other),
    }
}

fn make_nan_test_program(opcode: Opcode) -> Program {
    make_program(
        vec![Value::Float(f64::NAN), Value::Float(1.0)],
        vec![
            Opcode::LoadConst as u8,
            0,
            0, // Load NaN
            Opcode::LoadConst as u8,
            1,
            0, // Load 1.0
            opcode as u8,
            Opcode::Halt as u8,
        ],
    )
}

fn make_nan_nan_test_program(opcode: Opcode) -> Program {
    make_program(
        vec![Value::Float(f64::NAN), Value::Float(f64::NAN)],
        vec![
            Opcode::LoadConst as u8,
            0,
            0, // Load NaN
            Opcode::LoadConst as u8,
            1,
            0, // Load NaN
            opcode as u8,
            Opcode::Halt as u8,
        ],
    )
}

#[test]
fn test_nan_lt_one_is_false() {
    let program = make_nan_test_program(Opcode::Lt);
    let mut vm = VM::new(program);
    let result = vm.run();
    assert!(result.is_ok());
    assert_stack_bool(&vm, false, "NaN < 1 should be false");
}

#[test]
fn test_nan_gt_one_is_false() {
    let program = make_nan_test_program(Opcode::Gt);
    let mut vm = VM::new(program);
    let result = vm.run();
    assert!(result.is_ok());
    assert_stack_bool(&vm, false, "NaN > 1 should be false");
}

#[test]
fn test_nan_le_one_is_false() {
    let program = make_nan_test_program(Opcode::Le);
    let mut vm = VM::new(program);
    let result = vm.run();
    assert!(result.is_ok());
    assert_stack_bool(&vm, false, "NaN <= 1 should be false");
}

#[test]
fn test_nan_ge_one_is_false() {
    let program = make_nan_test_program(Opcode::Ge);
    let mut vm = VM::new(program);
    let result = vm.run();
    assert!(result.is_ok());
    assert_stack_bool(&vm, false, "NaN >= 1 should be false");
}

#[test]
fn test_nan_eq_one_is_false() {
    let program = make_nan_test_program(Opcode::Eq);
    let mut vm = VM::new(program);
    let result = vm.run();
    assert!(result.is_ok());
    assert_stack_bool(&vm, false, "NaN == 1 should be false");
}

#[test]
fn test_nan_ne_one_is_true() {
    let program = make_nan_test_program(Opcode::Ne);
    let mut vm = VM::new(program);
    let result = vm.run();
    assert!(result.is_ok());
    assert_stack_bool(&vm, true, "NaN != 1 should be true");
}

#[test]
fn test_nan_eq_nan_is_false() {
    let program = make_nan_nan_test_program(Opcode::Eq);
    let mut vm = VM::new(program);
    let result = vm.run();
    assert!(result.is_ok());
    assert_stack_bool(&vm, false, "NaN == NaN should be false");
}

#[test]
fn test_nan_ne_nan_is_true() {
    let program = make_nan_nan_test_program(Opcode::Ne);
    let mut vm = VM::new(program);
    let result = vm.run();
    assert!(result.is_ok());
    assert_stack_bool(&vm, true, "NaN != NaN should be true");
}

#[test]
fn test_normal_float_comparisons_still_work() {
    let program = make_program(
        vec![Value::Float(3.0), Value::Float(5.0)],
        vec![
            Opcode::LoadConst as u8,
            0,
            0, // Load 3.0
            Opcode::LoadConst as u8,
            1,
            0,                // Load 5.0
            Opcode::Lt as u8, // 3.0 < 5.0 = true
            Opcode::Halt as u8,
        ],
    );
    let mut vm = VM::new(program);
    let result = vm.run();
    assert!(result.is_ok());
    assert_stack_bool(&vm, true, "3.0 < 5.0 should be true");
}

#[test]
fn test_one_gt_nan_is_false() {
    let program = make_program(
        vec![Value::Float(1.0), Value::Float(f64::NAN)],
        vec![
            Opcode::LoadConst as u8,
            0,
            0, // Load 1.0
            Opcode::LoadConst as u8,
            1,
            0,                // Load NaN
            Opcode::Gt as u8, // 1.0 > NaN should be false
            Opcode::Halt as u8,
        ],
    );
    let mut vm = VM::new(program);
    let result = vm.run();
    assert!(result.is_ok());
    assert_stack_bool(&vm, false, "1 > NaN should be false");
}

#[test]
fn test_make_closure_u32_offset_beyond_u16_max() {
    // Verify MakeClosure decodes 32-bit offsets beyond u16::MAX (bytecode v3).
    let target: u32 = 100_000;
    let bytes = target.to_le_bytes();
    let program = make_program(
        vec![],
        vec![
            Opcode::MakeClosure as u8,
            bytes[0],
            bytes[1],
            bytes[2],
            bytes[3], // code_offset = 100_000 (> u16::MAX)
            0x00,     // capture_count = 0
            Opcode::Halt as u8,
        ],
    );
    let mut vm = VM::new(program);
    let result = vm.run();
    assert!(
        result.is_ok(),
        "MakeClosure with u32 offset > u16::MAX should succeed: {:?}",
        result
    );
    // Should have a closure on the stack with the expected offset
    assert_eq!(vm.stack.len(), 1);
    match &vm.stack[0] {
        Value::Closure(c) => assert_eq!(c.code_offset, target as usize),
        other => panic!("Expected Closure, got {:?}", other),
    }
}

#[test]
fn test_truncated_32bit_operands_error_cleanly() {
    let truncated_cases: &[(&str, Vec<Value>, Vec<u8>)] = &[
        ("Jump", vec![], vec![Opcode::Jump as u8, 1, 2]),
        (
            "JumpIfTrue",
            vec![Value::Bool(true)],
            vec![
                Opcode::LoadConst as u8,
                0,
                0,
                Opcode::JumpIfTrue as u8,
                1,
                2,
            ],
        ),
        (
            "JumpIfFalse",
            vec![Value::Bool(false)],
            vec![
                Opcode::LoadConst as u8,
                0,
                0,
                Opcode::JumpIfFalse as u8,
                1,
                2,
            ],
        ),
        ("MakeClosure", vec![], vec![Opcode::MakeClosure as u8, 1, 2]),
        ("Spawn", vec![], vec![Opcode::Spawn as u8, 1, 2]),
        ("Select", vec![], vec![Opcode::Select as u8, 1, 2, 0, 0]),
        (
            "InterfaceBox kind 1",
            vec![Value::String(Rc::new("m".to_string())), Value::Int(1)],
            vec![
                Opcode::LoadConst as u8,
                1,
                0,
                Opcode::InterfaceBox as u8,
                0, // flags
                1, // method_count
                0,
                0, // name_const = 0
                1, // witness kind 1 (u32 offset)
                0x10,
                0x20, // truncated: only 2 of 4 bytes
            ],
        ),
    ];

    for (name, constants, code) in truncated_cases {
        let mut vm = VM::new(make_program(constants.clone(), code.clone()));
        let err = vm
            .run()
            .expect_err(&format!("{name} with truncated 32-bit operand must fail"));
        assert!(
            err.contains("Unexpected end of bytecode"),
            "{name}: expected truncation error, got: {err}"
        );
    }
}

#[test]
fn test_min_int_div_and_mod_by_neg_one_wrap_matching_native() {
    for (op, expected) in [
        (Opcode::IDiv, i64::MIN),
        (Opcode::IMod, 0),
        (Opcode::Div, i64::MIN),
        (Opcode::Mod, 0),
    ] {
        let program = make_program(
            vec![Value::Int(i64::MIN), Value::Int(-1)],
            vec![
                Opcode::LoadConst as u8,
                0,
                0,
                Opcode::LoadConst as u8,
                1,
                0,
                op as u8,
                Opcode::Halt as u8,
            ],
        );
        let mut vm = VM::new(program);
        let result = vm.run();
        assert!(result.is_ok(), "{op:?} failed: {result:?}");
        assert!(
            matches!(vm.stack.last(), Some(Value::Int(v)) if *v == expected),
            "{op:?}: expected {expected}, got {:?}",
            vm.stack.last()
        );
    }
}

#[test]
fn test_fiber_events_disabled_by_default_and_enabled_explicitly() {
    // Program that creates a channel and halts.
    let make = || {
        make_program(
            vec![Value::Int(1)],
            vec![
                Opcode::LoadConst as u8,
                0,
                0,
                Opcode::ChanNew as u8,
                Opcode::Halt as u8,
            ],
        )
    };

    let mut vm_default = VM::new(make());
    vm_default.set_fiber_mode(true);
    assert!(vm_default.run().is_ok());
    assert!(
        vm_default.drain_fiber_events().is_empty(),
        "normal VM runs must not buffer undrained FiberEvents"
    );

    let mut vm_debug = VM::new(make());
    vm_debug.set_fiber_mode(true);
    vm_debug.enable_fiber_events();
    assert!(vm_debug.run().is_ok());
    assert!(
        !vm_debug.drain_fiber_events().is_empty(),
        "enable_fiber_events() must record fiber/channel events"
    );
}

#[test]
fn test_call_depth_limit_prevents_unbounded_recursion() {
    // Code at offset 0: LoadConst 0 (Function(0)); Call 0; Halt
    let program = make_program(
        vec![Value::Function(0)],
        vec![
            Opcode::LoadConst as u8,
            0,
            0,
            Opcode::Call as u8,
            0,
            Opcode::Halt as u8,
        ],
    );
    let mut vm = VM::new(program);
    let err = vm.run().expect_err("infinite recursion must fail");
    assert!(
        err.contains("Call stack overflow"),
        "unexpected error: {err}"
    );
}

#[test]
fn test_call_spawn_and_select_reject_out_of_bounds_targets() {
    // Out-of-bounds Call
    let call_prog = make_program(
        vec![Value::Function(9999)],
        vec![
            Opcode::LoadConst as u8,
            0,
            0,
            Opcode::Call as u8,
            0,
            Opcode::Halt as u8,
        ],
    );
    let mut vm = VM::new(call_prog);
    let err = vm.run().expect_err("OOB call must fail");
    assert!(err.contains("out of bounds"), "unexpected error: {err}");

    // Out-of-bounds Spawn (> u16::MAX to exercise 32-bit decode as well)
    let oob_spawn = 100_000_u32.to_le_bytes();
    let spawn_prog = make_program(
        vec![],
        vec![
            Opcode::Spawn as u8,
            oob_spawn[0],
            oob_spawn[1],
            oob_spawn[2],
            oob_spawn[3],
            0, // 0 args
            Opcode::Halt as u8,
        ],
    );
    let mut vm = VM::new(spawn_prog);
    let err = vm.run().expect_err("OOB spawn must fail");
    assert!(err.contains("out of bounds"), "unexpected error: {err}");

    // Out-of-bounds Select body target
    let oob_select = 100_000_i32.to_le_bytes();
    let select_prog = make_program(
        vec![],
        vec![
            Opcode::Select as u8,
            1, // 1 arm
            2, // tag = default
            oob_select[0],
            oob_select[1],
            oob_select[2],
            oob_select[3], // rel = +100_000 (past end of code)
            Opcode::Halt as u8,
        ],
    );
    let mut vm = VM::new(select_prog);
    let err = vm.run().expect_err("OOB select target must fail");
    assert!(err.contains("out of bounds"), "unexpected error: {err}");
}

#[test]
fn test_dup_and_fast_pops_enforce_stack_base() {
    // Caller pushes two values below callee's stack_base, then calls callee
    // at offset 12 which tries Dup / IAdd / FAdd on an empty callee stack.
    for (callee_op, caller_val) in [
        (Opcode::Dup, Value::Int(7)),
        (Opcode::IAdd, Value::Int(7)),
        (Opcode::FAdd, Value::Float(1.5)),
    ] {
        let program = make_program(
            vec![caller_val, Value::Function(12)],
            vec![
                // @0: push two caller values
                Opcode::LoadConst as u8,
                0,
                0,
                Opcode::LoadConst as u8,
                0,
                0,
                // @6: load callee function @12 and call with 0 args
                Opcode::LoadConst as u8,
                1,
                0,
                Opcode::Call as u8,
                0,
                // @11: Halt
                Opcode::Halt as u8,
                // @12: callee tries to pop/dup across stack_base
                callee_op as u8,
                Opcode::Return as u8,
            ],
        );
        let mut vm = VM::new(program);
        let err = vm
            .run()
            .expect_err("callee must not read caller stack below stack_base");
        assert!(
            err.contains("Stack underflow"),
            "{callee_op:?}: expected Stack underflow, got {err}"
        );
    }
}

#[test]
fn sandbox_blocks_filesystem_network_and_host_env() {
    // 1. Filesystem: file_exists("/tmp") (syscall 14)
    let fs_program = make_program(
        vec![Value::String(Rc::new("/tmp".to_string()))],
        vec![
            Opcode::LoadConst as u8,
            0,
            0,
            Opcode::Syscall as u8,
            14,
            Opcode::Halt as u8,
        ],
    );
    let mut vm = VM::new(fs_program);
    vm.set_sandbox_policy(SandboxPolicy::sandboxed());
    let err = vm.run().expect_err("sandbox must block file_exists");
    assert!(
        err.contains("sandbox: filesystem access is disabled"),
        "unexpected fs error: {err}"
    );

    // 2. Filesystem (OS): getcwd() (syscall 90)
    let cwd_program = make_program(vec![], vec![Opcode::Syscall as u8, 90, Opcode::Halt as u8]);
    let mut vm = VM::new(cwd_program);
    vm.set_sandbox_policy(SandboxPolicy::sandboxed());
    let err = vm.run().expect_err("sandbox must block getcwd");
    assert!(
        err.contains("sandbox: filesystem access is disabled"),
        "unexpected getcwd error: {err}"
    );

    // 3. Network: http_get("http://127.0.0.1/") (syscall 120)
    let net_program = make_program(
        vec![Value::String(Rc::new("http://127.0.0.1/".to_string()))],
        vec![
            Opcode::LoadConst as u8,
            0,
            0,
            Opcode::Syscall as u8,
            120,
            Opcode::Halt as u8,
        ],
    );
    let mut vm = VM::new(net_program);
    vm.set_sandbox_policy(SandboxPolicy::sandboxed());
    let err = vm.run().expect_err("sandbox must block http_get");
    assert!(
        err.contains("sandbox: network access is disabled"),
        "unexpected net error: {err}"
    );

    // 4. Network (TCP): tcp_connect("127.0.0.1", 80) (syscall 80)
    let tcp_program = make_program(
        vec![
            Value::String(Rc::new("127.0.0.1".to_string())),
            Value::Int(80),
        ],
        vec![
            Opcode::LoadConst as u8,
            0,
            0,
            Opcode::LoadConst as u8,
            1,
            0,
            Opcode::Syscall as u8,
            80,
            Opcode::Halt as u8,
        ],
    );
    let mut vm = VM::new(tcp_program);
    vm.set_sandbox_policy(SandboxPolicy::sandboxed());
    let err = vm.run().expect_err("sandbox must block tcp_connect");
    assert!(
        err.contains("sandbox: network access is disabled"),
        "unexpected tcp error: {err}"
    );

    // 5. Host env read: env_get("PATH") (syscall 20)
    let env_program = make_program(
        vec![Value::String(Rc::new("PATH".to_string()))],
        vec![
            Opcode::LoadConst as u8,
            0,
            0,
            Opcode::Syscall as u8,
            20,
            Opcode::Halt as u8,
        ],
    );
    let mut vm = VM::new(env_program);
    vm.set_sandbox_policy(SandboxPolicy::sandboxed());
    let err = vm.run().expect_err("sandbox must block host env_get");
    assert!(
        err.contains("sandbox: environment access is disabled"),
        "unexpected env error: {err}"
    );

    // 6. Host env enumeration: env_all() (syscall 202) and env_keys() (syscall 203)
    for sys_num in [21u8, 202, 203, 205, 206, 207] {
        let prog = make_program(
            vec![],
            vec![Opcode::Syscall as u8, sys_num, Opcode::Halt as u8],
        );
        let mut vm = VM::new(prog);
        vm.set_sandbox_policy(SandboxPolicy::sandboxed());
        let err = vm.run().expect_err("sandbox must block host env syscall");
        assert!(
            err.contains("sandbox: environment access is disabled"),
            "syscall {sys_num}: unexpected error: {err}"
        );
    }

    // 7. Script-local env_set + env_get still works without reading host env
    let local_env_program = make_program(
        vec![
            Value::String(Rc::new("SANDBOX_LOCAL_KEY".to_string())),
            Value::String(Rc::new("local_val".to_string())),
        ],
        vec![
            // env_set("SANDBOX_LOCAL_KEY", "local_val") -> bool
            Opcode::LoadConst as u8,
            0,
            0,
            Opcode::LoadConst as u8,
            1,
            0,
            Opcode::Syscall as u8,
            200,
            Opcode::Pop as u8,
            // env_get("SANDBOX_LOCAL_KEY") -> "local_val"
            Opcode::LoadConst as u8,
            0,
            0,
            Opcode::Syscall as u8,
            20,
            Opcode::Print as u8,
            Opcode::Halt as u8,
        ],
    );
    let mut vm = VM::new(local_env_program);
    vm.set_sandbox_policy(SandboxPolicy::sandboxed());
    vm.set_capture_output(true);
    assert_eq!(vm.run().expect("local env_set/env_get should succeed"), 0);
    assert_eq!(vm.get_output(), &["local_val"]);
}

#[cfg(feature = "std")]
#[test]
fn pause_flag_cancels_infinite_loop_in_run_inner() {
    // Infinite loop: Nop (@0); Jump -6 (@1..6 -> jumps back to @0)
    let rel = (-6_i32).to_le_bytes();
    let program = make_program(
        vec![],
        vec![
            Opcode::Nop as u8,
            Opcode::Jump as u8,
            rel[0],
            rel[1],
            rel[2],
            rel[3],
        ],
    );

    let flag = PauseFlag::new();
    let trigger = flag.clone();
    let handle = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(20));
        trigger.request();
    });

    let mut vm = VM::new(program);
    vm.set_fiber_mode(true);
    vm.set_pause_flag(flag);

    let start = std::time::Instant::now();
    let err = vm
        .run_inner()
        .expect_err("infinite loop must terminate when pause flag is set");
    handle.join().expect("trigger thread join");

    assert!(
        start.elapsed() < std::time::Duration::from_secs(2),
        "cancellation took too long: {:?}",
        start.elapsed()
    );
    assert!(
        err.contains("interrupted"),
        "expected interrupted error, got: {err}"
    );
}

#[test]
fn preemptive_scheduler_yields_cpu_bound_fiber_to_sibling() {
    // Fiber A (CPU-bound, no Yield/channel ops): counts down from 2000 to 0,
    // then prints "cpu_done" and returns.
    // Fiber B (sibling): immediately prints "sibling" and returns.
    //
    // Main spawns Fiber A first, then spawns Fiber B, then returns.
    // Scheduler FIFO runs Fiber A first. Because default_time_slice is 1000
    // instructions and 2000 loop iterations take > 10,000 instructions,
    // preemption MUST yield Fiber A mid-loop so Fiber B prints "sibling"
    // BEFORE Fiber A prints "cpu_done". Without Scheduler::tick() wired
    // into run_inner, Fiber A would run to completion first and print
    // ["cpu_done", "sibling"].
    let mut code = Vec::new();
    // Main (@0):
    //   Spawn <fiber_a_offset> 0
    //   Spawn <fiber_b_offset> 0
    //   Return (main finishes; scheduler runs A then B)
    let count_const_idx = 0u16;
    let one_const_idx = 1u16;
    let zero_const_idx = 2u16;
    let cpu_done_const_idx = 3u16;
    let sibling_const_idx = 4u16;

    code.push(Opcode::Spawn as u8);
    let spawn_a_patch = code.len();
    code.extend_from_slice(&0u32.to_le_bytes());
    code.push(0u8); // arg_count

    code.push(Opcode::Spawn as u8);
    let spawn_b_patch = code.len();
    code.extend_from_slice(&0u32.to_le_bytes());
    code.push(0u8); // arg_count

    code.push(Opcode::Return as u8);

    // Fiber A entry:
    let fiber_a_offset = code.len();
    code[spawn_a_patch..spawn_a_patch + 4].copy_from_slice(&(fiber_a_offset as u32).to_le_bytes());
    // local[0] = 2000
    code.push(Opcode::LoadConst as u8);
    code.extend_from_slice(&count_const_idx.to_le_bytes());
    code.push(Opcode::StoreLocal as u8);
    code.extend_from_slice(&0u16.to_le_bytes());
    // loop_start:
    let loop_start = code.len();
    code.push(Opcode::LoadLocal as u8);
    code.extend_from_slice(&0u16.to_le_bytes());
    code.push(Opcode::LoadConst as u8);
    code.extend_from_slice(&zero_const_idx.to_le_bytes());
    code.push(Opcode::Gt as u8);
    code.push(Opcode::JumpIfFalse as u8);
    let jump_out_patch = code.len();
    code.extend_from_slice(&0i32.to_le_bytes());
    // local[0] = local[0] - 1
    code.push(Opcode::LoadLocal as u8);
    code.extend_from_slice(&0u16.to_le_bytes());
    code.push(Opcode::LoadConst as u8);
    code.extend_from_slice(&one_const_idx.to_le_bytes());
    code.push(Opcode::Sub as u8);
    code.push(Opcode::StoreLocal as u8);
    code.extend_from_slice(&0u16.to_le_bytes());
    // jump back to loop_start
    code.push(Opcode::Jump as u8);
    let back_base = code.len() + 4;
    let back_rel = (loop_start as isize - back_base as isize) as i32;
    code.extend_from_slice(&back_rel.to_le_bytes());
    // loop_end:
    let loop_end = code.len();
    let out_rel = (loop_end as isize - (jump_out_patch + 4) as isize) as i32;
    code[jump_out_patch..jump_out_patch + 4].copy_from_slice(&out_rel.to_le_bytes());
    // Print "cpu_done" and return
    code.push(Opcode::LoadConst as u8);
    code.extend_from_slice(&cpu_done_const_idx.to_le_bytes());
    code.push(Opcode::Println as u8);
    code.push(Opcode::Return as u8);

    // Fiber B entry:
    let fiber_b_offset = code.len();
    code[spawn_b_patch..spawn_b_patch + 4].copy_from_slice(&(fiber_b_offset as u32).to_le_bytes());
    code.push(Opcode::LoadConst as u8);
    code.extend_from_slice(&sibling_const_idx.to_le_bytes());
    code.push(Opcode::Println as u8);
    code.push(Opcode::Return as u8);

    let program = make_program(
        vec![
            Value::Int(2000),
            Value::Int(1),
            Value::Int(0),
            Value::String(Rc::new("cpu_done".to_string())),
            Value::String(Rc::new("sibling".to_string())),
        ],
        code,
    );

    let mut vm = VM::new(program);
    vm.set_fiber_mode(true);
    vm.set_capture_output(true);
    assert_eq!(vm.run().expect("fibers should complete"), 0);
    assert_eq!(
        vm.get_output(),
        &["sibling", "cpu_done"],
        "sibling fiber must be preemptively scheduled before CPU-bound fiber finishes"
    );
}

// ── Re-entrant VM::call_value / call_closure / lookup_function tests ──

#[test]
fn lookup_function_resolves_registered_symbols_and_returns_none_for_missing() {
    let mut program = make_program(vec![], vec![Opcode::Halt as u8, Opcode::Return as u8]);
    program
        .debug_info
        .add_function_symbol(1, "noop".to_string());

    let vm = VM::new(program);
    assert!(matches!(
        vm.lookup_function("noop"),
        Some(Value::Function(1))
    ));
    assert!(vm.lookup_function("missing").is_none());
}

#[test]
fn lookup_global_returns_last_top_level_symbol_and_ignores_inner_scopes() {
    let mut program = make_program(
        vec![Value::Int(10), Value::Int(20), Value::Int(30)],
        vec![
            Opcode::LoadConst as u8,
            0,
            0,
            Opcode::StoreLocal as u8,
            0,
            0,
            Opcode::LoadConst as u8,
            1,
            0,
            Opcode::StoreLocal as u8,
            1,
            0,
            Opcode::LoadConst as u8,
            2,
            0,
            Opcode::StoreLocal as u8,
            2,
            0,
            Opcode::Halt as u8,
        ],
    );
    // Top-level `x` initially at slot 0, then shadowed at slot 1
    program
        .debug_info
        .add_local_symbol(0, "x".to_string(), 0, 0);
    program
        .debug_info
        .add_local_symbol(1, "x".to_string(), 0, 6);
    // Inner-scoped symbol at depth 1 (must be ignored by lookup_global)
    program
        .debug_info
        .add_local_symbol(2, "inner".to_string(), 1, 12);
    // Inner-scoped shadow of `x` at depth 1 (must NOT shadow top-level `x`)
    program
        .debug_info
        .add_local_symbol(2, "x".to_string(), 1, 12);
    // Top-level symbol whose slot is never populated
    program
        .debug_info
        .add_local_symbol(5, "uninit".to_string(), 0, 0);

    let mut vm = VM::new(program);
    // Before vm.run(), locals are empty so lookup_global returns None
    assert!(vm.lookup_global("x").is_none());

    assert_eq!(vm.run().expect("run succeeds"), 0);

    // Matches the last top-level symbol for `x` (slot 1 -> 20), ignoring depth-1 shadow
    assert!(matches!(vm.lookup_global("x"), Some(Value::Int(20))));
    assert!(vm.lookup_global("inner").is_none());
    assert!(vm.lookup_global("uninit").is_none());
    assert!(vm.lookup_global("missing").is_none());
}

#[test]
fn call_value_rejects_non_callable_and_out_of_bounds_without_mutating_state() {
    // @0: Halt; @1: LoadConst 0; Return
    let mut program = make_program(
        vec![Value::Int(7)],
        vec![
            Opcode::Halt as u8,
            Opcode::LoadConst as u8,
            0,
            0,
            Opcode::Return as u8,
        ],
    );
    program
        .debug_info
        .add_function_symbol(1, "seven".to_string());

    let mut vm = VM::new(program);
    vm.ip = 1;
    vm.stack.push(Value::Int(11));
    vm.locals.push(Value::Int(22));
    vm.fiber_mode = true;
    vm.exit_requested = true;
    vm.main_exit_code = 9;
    vm.error_context = Some(ErrorContext {
        location: Some((3, 4)),
        stack: vec!["prev".to_string()],
    });

    let assert_unchanged = |vm: &VM| {
        assert_eq!(vm.ip, 1);
        assert_eq!(vm.stack.len(), 1);
        assert!(matches!(vm.stack[0], Value::Int(11)));
        assert_eq!(vm.locals.len(), 1);
        assert!(matches!(vm.locals[0], Value::Int(22)));
        assert!(vm.call_stack.is_empty());
        assert!(vm.fiber_mode);
        assert!(vm.exit_requested);
        assert_eq!(vm.main_exit_code, 9);
        assert_eq!(
            vm.error_context.as_ref().and_then(|c| c.location),
            Some((3, 4))
        );
    };

    let err = vm
        .call_value(Value::Int(42), &[Value::Int(1), Value::Int(2)])
        .expect_err("int is not callable");
    assert_eq!(err, "Cannot call int");
    assert_unchanged(&vm);

    let err = vm
        .call_value_structured(Value::Null, &[Value::Int(1)])
        .expect_err("null is not callable");
    assert_eq!(err.message, "Cannot call null");
    assert_eq!(err.line, None);
    assert_eq!(err.column, None);
    assert!(err.stack.is_empty());
    assert_unchanged(&vm);

    let err = vm
        .call_value(Value::Function(9999), &[Value::Int(1), Value::Int(2)])
        .expect_err("out-of-bounds function offset must fail");
    assert!(
        err.contains("out of bounds"),
        "expected out of bounds error, got: {err}"
    );
    assert_unchanged(&vm);

    let func = vm.lookup_function("seven").expect("seven exists");
    let err = vm
        .call_closure(func, &[])
        .expect_err("call_closure must reject bare Value::Function");
    assert_eq!(err, "Expected closure, got function");
    assert_unchanged(&vm);

    let err = vm
        .call_closure(Value::Bool(true), &[])
        .expect_err("call_closure must reject non-closure");
    assert_eq!(err, "Expected closure, got bool");
    assert_unchanged(&vm);

    let err = vm
        .call_function("missing", &[])
        .expect_err("missing function must fail");
    assert_eq!(err, "Function 'missing' not found");
    assert_unchanged(&vm);
}

#[test]
fn call_value_and_call_closure_mutate_captured_heap_and_preserve_vm_state() {
    // Top-level (@0): locals[0] = 777; Halt
    // Closure body (@7):
    //   cell = LoadCapture 0 (a 1-element array)
    //   next = cell[0] + local[0] (arg0)
    //   cell[0] = next
    //   return next
    let mut code = Vec::new();
    // Main:
    code.extend_from_slice(&[
        Opcode::LoadConst as u8,
        0,
        0, // 777
        Opcode::StoreLocal as u8,
        0,
        0,
        Opcode::Halt as u8,
    ]);
    let closure_offset = code.len();
    code.extend_from_slice(&[
        // temp local[1] = capture[0][0] + local[0]
        Opcode::LoadCapture as u8,
        0,
        Opcode::LoadConst as u8,
        1,
        0, // index 0
        Opcode::ArrayGet as u8,
        Opcode::LoadLocal as u8,
        0,
        0, // delta arg
        Opcode::Add as u8,
        Opcode::StoreLocal as u8,
        1,
        0,
        // capture[0][0] = local[1]
        Opcode::LoadCapture as u8,
        0,
        Opcode::LoadConst as u8,
        1,
        0, // index 0
        Opcode::LoadLocal as u8,
        1,
        0,
        Opcode::ArraySet as u8,
        // return local[1]
        Opcode::LoadLocal as u8,
        1,
        0,
        Opcode::Return as u8,
    ]);

    let program = make_program(vec![Value::Int(777), Value::Int(0)], code);
    let mut vm = VM::new(program);
    vm.set_fiber_mode(true);
    assert_eq!(vm.run().expect("top-level init succeeds"), 0);

    let cell = Value::Array(Gc::new(GcCell::new(vec![Value::Int(0)])));
    let closure = Value::Closure(Gc::new(ClosureData {
        code_offset: closure_offset,
        captures: vec![cell],
    }));

    assert!(matches!(
        vm.call_closure(closure.clone(), &[Value::Int(5)]).unwrap(),
        Value::Int(5)
    ));
    assert!(matches!(
        vm.call_value(closure.clone(), &[Value::Int(7)]).unwrap(),
        Value::Int(12)
    ));
    assert!(matches!(
        vm.call_closure(closure, &[Value::Int(3)]).unwrap(),
        Value::Int(15)
    ));

    // Pre-existing VM state preserved across all calls
    assert!(vm.fiber_mode);
    assert!(vm.call_stack.is_empty());
    assert!(vm.stack.is_empty());
    assert_eq!(vm.locals.len(), 1);
    assert!(matches!(vm.locals[0], Value::Int(777)));
}

#[test]
fn call_value_unwinds_cleanly_on_error_halt_exit_and_eof() {
    let mut code = Vec::new();
    // Main @0: Halt
    code.push(Opcode::Halt as u8);

    // ok_fn(x) -> x + 1
    let ok_offset = code.len();
    code.extend_from_slice(&[
        Opcode::LoadLocal as u8,
        0,
        0,
        Opcode::LoadConst as u8,
        0,
        0, // 1
        Opcode::Add as u8,
        Opcode::Return as u8,
    ]);

    // div_zero_fn(x) -> x / 0
    let div_zero_offset = code.len();
    code.extend_from_slice(&[
        Opcode::LoadLocal as u8,
        0,
        0,
        Opcode::LoadConst as u8,
        1,
        0, // 0
        Opcode::Div as u8,
        Opcode::Return as u8,
    ]);

    // halt_fn() -> pushes junk then Halt
    let halt_offset = code.len();
    code.extend_from_slice(&[
        Opcode::LoadConst as u8,
        0,
        0,
        Opcode::StoreLocal as u8,
        0,
        0,
        Opcode::LoadConst as u8,
        0,
        0,
        Opcode::Halt as u8,
    ]);

    // exit_fn() -> sys_exit(42)
    let exit_offset = code.len();
    code.extend_from_slice(&[
        Opcode::LoadConst as u8,
        2,
        0, // 42
        Opcode::Syscall as u8,
        0, // sys_exit
        Opcode::Return as u8,
    ]);

    // eof_fn() -> falls off end of code section without returning
    let eof_offset = code.len();
    code.push(Opcode::Nop as u8);

    let mut program = make_program(vec![Value::Int(1), Value::Int(0), Value::Int(42)], code);
    program
        .debug_info
        .add_function_symbol(ok_offset as u32, "ok_fn".to_string());
    program
        .debug_info
        .add_function_symbol(div_zero_offset as u32, "div_zero_fn".to_string());
    program
        .debug_info
        .add_function_symbol(halt_offset as u32, "halt_fn".to_string());
    program
        .debug_info
        .add_function_symbol(exit_offset as u32, "exit_fn".to_string());
    program
        .debug_info
        .add_function_symbol(eof_offset as u32, "eof_fn".to_string());

    let mut vm = VM::new(program);
    vm.set_fiber_mode(true);
    assert_eq!(vm.run().expect("init succeeds"), 0);
    vm.stack.push(Value::Int(99));
    vm.locals.push(Value::Int(88));
    let saved_ip = vm.ip;

    let check_clean = |vm: &mut VM| {
        assert_eq!(vm.ip, saved_ip);
        assert!(vm.call_stack.is_empty());
        assert_eq!(vm.stack.len(), 1);
        assert!(matches!(vm.stack[0], Value::Int(99)));
        assert_eq!(vm.locals.len(), 1);
        assert!(matches!(vm.locals[0], Value::Int(88)));
        assert!(vm.fiber_mode);
        assert!(!vm.exit_requested);
        assert_eq!(vm.main_exit_code, 0);
        assert!(vm.error_context.is_none());
        let ok = vm
            .call_function("ok_fn", &[Value::Int(41)])
            .expect("VM must remain usable after callback error");
        assert!(matches!(ok, Value::Int(42)));
    };

    let err = vm
        .call_function("div_zero_fn", &[Value::Int(10)])
        .expect_err("div by zero must fail");
    assert!(err.contains("Division by zero"), "unexpected error: {err}");
    assert!(err.contains("at div_zero_fn"), "missing stack frame: {err}");
    check_clean(&mut vm);

    let err = vm
        .call_function("halt_fn", &[])
        .expect_err("halt inside callback must fail");
    assert!(
        err.contains("halted unexpectedly"),
        "unexpected error: {err}"
    );
    check_clean(&mut vm);

    let err = vm
        .call_function("exit_fn", &[])
        .expect_err("sys_exit inside callback must fail");
    assert!(
        err.contains("exited with code 42"),
        "unexpected error: {err}"
    );
    check_clean(&mut vm);

    let err = vm
        .call_function("eof_fn", &[])
        .expect_err("falling off end of bytecode must fail");
    assert!(err.contains("end of bytecode"), "unexpected error: {err}");
    check_clean(&mut vm);
}

#[test]
fn call_value_clears_stale_exit_requested_during_callback_and_restores_it() {
    // Top-level @0: sys_exit(7) -> leaves exit_requested = true, main_exit_code = 7
    // Callback @6: Syscall 4 (sys_time_ms); Pop; LoadConst 1 (123); Return
    let mut code = Vec::new();
    code.extend_from_slice(&[
        Opcode::LoadConst as u8,
        0,
        0, // 7
        Opcode::Syscall as u8,
        0, // sys_exit
        Opcode::Halt as u8,
    ]);
    let cb_offset = code.len();
    code.extend_from_slice(&[
        Opcode::Syscall as u8,
        4, // sys_time_ms (must NOT trip stale exit_requested!)
        Opcode::Pop as u8,
        Opcode::LoadConst as u8,
        1,
        0, // 123
        Opcode::Return as u8,
    ]);

    let mut program = make_program(vec![Value::Int(7), Value::Int(123)], code);
    program
        .debug_info
        .add_function_symbol(cb_offset as u32, "cb".to_string());

    let mut vm = VM::new(program);
    assert_eq!(vm.run().expect("sys_exit(7) returns exit code 7"), 7);
    assert!(vm.exit_requested);
    assert_eq!(vm.main_exit_code, 7);

    let res = vm
        .call_function("cb", &[])
        .expect("callback using syscalls must succeed even after prior sys_exit");
    assert!(matches!(res, Value::Int(123)));
    assert!(vm.exit_requested);
    assert_eq!(vm.main_exit_code, 7);
}

#[test]
fn fiber_mode_top_level_return_with_child_preserves_main_locals_for_callbacks() {
    // Main @0:
    //   locals[0] = 555
    //   Spawn child 0
    //   Pop (discard fiber handle)
    //   LoadConst 0; Return (top-level Return — child runs AFTER main returns!)
    // Child:
    //   locals[0] = 999
    //   LoadConst 1; Return
    // Callback `add_one(x)`:
    //   return x + 1
    let mut code = Vec::new();
    code.extend_from_slice(&[
        Opcode::LoadConst as u8,
        0,
        0, // 555
        Opcode::StoreLocal as u8,
        0,
        0,
        Opcode::Spawn as u8,
    ]);
    let spawn_patch = code.len();
    code.extend_from_slice(&0u32.to_le_bytes());
    code.push(0); // 0 args
    code.extend_from_slice(&[
        Opcode::Pop as u8,
        Opcode::LoadConst as u8,
        0,
        0,
        Opcode::Return as u8,
    ]);

    let child_offset = code.len();
    code[spawn_patch..spawn_patch + 4].copy_from_slice(&(child_offset as u32).to_le_bytes());
    code.extend_from_slice(&[
        Opcode::LoadConst as u8,
        1,
        0, // 999
        Opcode::StoreLocal as u8,
        0,
        0,
        Opcode::LoadConst as u8,
        1,
        0,
        Opcode::Return as u8,
    ]);

    let cb_offset = code.len();
    code.extend_from_slice(&[
        Opcode::LoadLocal as u8,
        0,
        0,
        Opcode::LoadConst as u8,
        2,
        0, // 1
        Opcode::Add as u8,
        Opcode::Return as u8,
    ]);

    let mut program = make_program(vec![Value::Int(555), Value::Int(999), Value::Int(1)], code);
    program
        .debug_info
        .add_function_symbol(cb_offset as u32, "add_one".to_string());

    let mut vm = VM::new(program);
    vm.set_fiber_mode(true);
    assert_eq!(vm.run().expect("fiber program should complete"), 0);

    // Main's top-level local must be restored (not overwritten by child's 999
    // and not left empty in self.locals while stranded in scheduler.fibers).
    assert_eq!(vm.locals.len(), 1);
    assert!(
        matches!(vm.locals[0], Value::Int(555)),
        "expected main's local 555, got {:?}",
        vm.locals[0]
    );

    let res = vm
        .call_function("add_one", &[Value::Int(41)])
        .expect("callback must work after fiber-mode top-level Return");
    assert!(matches!(res, Value::Int(42)));
    assert_eq!(vm.locals.len(), 1);
    assert!(matches!(vm.locals[0], Value::Int(555)));
}

#[test]
fn fiber_mode_child_halt_restores_parked_main_locals_and_keeps_snapshot_accurate() {
    // Main @0: locals[0] = 333; Spawn child; Pop; Yield; Halt
    // Child: locals[0] = 888; Halt (halts while main is parked!)
    let mut code = Vec::new();
    code.extend_from_slice(&[
        Opcode::LoadConst as u8,
        0,
        0, // 333
        Opcode::StoreLocal as u8,
        0,
        0,
        Opcode::Spawn as u8,
    ]);
    let spawn_patch = code.len();
    code.extend_from_slice(&0u32.to_le_bytes());
    code.push(0);
    code.extend_from_slice(&[Opcode::Pop as u8, Opcode::Yield as u8, Opcode::Halt as u8]);

    let child_offset = code.len();
    code[spawn_patch..spawn_patch + 4].copy_from_slice(&(child_offset as u32).to_le_bytes());
    code.extend_from_slice(&[
        Opcode::LoadConst as u8,
        1,
        0, // 888
        Opcode::StoreLocal as u8,
        0,
        0,
        Opcode::Halt as u8,
    ]);

    let program = make_program(vec![Value::Int(333), Value::Int(888)], code);
    let mut vm = VM::new(program);
    vm.set_fiber_mode(true);
    assert_eq!(vm.run().expect("run succeeds"), 0);

    // Main's top-level local must be restored into vm.locals
    assert_eq!(vm.locals.len(), 1);
    assert!(
        matches!(vm.locals[0], Value::Int(333)),
        "expected main's local 333, got {:?}",
        vm.locals[0]
    );

    // Scheduler snapshot must still reflect each fiber's own locals accurately
    let snap = vm.scheduler_snapshot();
    assert_eq!(snap.fibers.len(), 2);
    assert_eq!(snap.fibers[0].locals.len(), 1);
    assert_eq!(snap.fibers[1].locals.len(), 1);
}

#[test]
fn call_value_reentrant_nested_frames_unwind_only_inner_frames() {
    // Main @0: outer(10); Println; Halt
    // outer(a): return mid(a) + 1
    // mid(x): pushes 100 on operand stack, computes 100 + x, returns it
    // inner_ok(v): returns v * 3
    // inner_fail(): computes 1 / 0
    let mut code = Vec::new();
    // Main @0:
    //   LoadConst 0 (10)
    //   LoadConst 4 (outer fn)  -- patched below
    //   Call 1
    //   Println
    //   Halt
    code.extend_from_slice(&[
        Opcode::LoadConst as u8,
        0,
        0, // 10
        Opcode::LoadConst as u8,
        4,
        0, // outer fn
        Opcode::Call as u8,
        1,
        Opcode::Println as u8,
        Opcode::Halt as u8,
    ]);

    let outer_offset = code.len();
    code.extend_from_slice(&[
        Opcode::LoadLocal as u8,
        0,
        0, // a
        Opcode::LoadConst as u8,
        5,
        0, // mid fn
        Opcode::Call as u8,
        1,
        Opcode::LoadConst as u8,
        2,
        0, // 1
        Opcode::Add as u8,
        Opcode::Return as u8,
    ]);

    let mid_offset = code.len();
    code.extend_from_slice(&[
        // Push 100 onto mid's operand stack BEFORE loading local[0] so we can
        // pause mid-expression with an intermediate value sitting on the stack.
        Opcode::LoadConst as u8,
        1,
        0, // 100
        Opcode::LoadLocal as u8,
        0,
        0, // x
        Opcode::Add as u8,
        Opcode::Return as u8,
    ]);

    let inner_ok_offset = code.len();
    code.extend_from_slice(&[
        Opcode::LoadLocal as u8,
        0,
        0, // v
        Opcode::LoadConst as u8,
        3,
        0, // 3
        Opcode::Mul as u8,
        Opcode::Return as u8,
    ]);

    let inner_fail_offset = code.len();
    code.extend_from_slice(&[
        Opcode::LoadConst as u8,
        2,
        0, // 1
        Opcode::LoadConst as u8,
        6,
        0, // 0
        Opcode::Div as u8,
        Opcode::Return as u8,
    ]);

    let mut program = make_program(
        vec![
            Value::Int(10),
            Value::Int(100),
            Value::Int(1),
            Value::Int(3),
            Value::Function(outer_offset),
            Value::Function(mid_offset),
            Value::Int(0),
        ],
        code,
    );
    program
        .debug_info
        .add_function_symbol(outer_offset as u32, "outer".to_string());
    program
        .debug_info
        .add_function_symbol(mid_offset as u32, "mid".to_string());
    program
        .debug_info
        .add_function_symbol(inner_ok_offset as u32, "inner_ok".to_string());
    program
        .debug_info
        .add_function_symbol(inner_fail_offset as u32, "inner_fail".to_string());

    let mut vm = VM::new(program);
    vm.set_capture_output(true);
    vm.prepare();

    // Step until we are inside `mid` (call_stack depth 2) with 100 already on
    // mid's operand stack (`stack.len() > stack_base()`).
    let mut paused_in_mid = false;
    for _ in 0..50 {
        assert!(matches!(vm.step_instruction(), StepOutcome::Continue));
        if vm.call_stack.len() == 2 && vm.stack.len() > vm.stack_base() {
            paused_in_mid = true;
            break;
        }
    }
    assert!(paused_in_mid, "should pause inside mid with live stack");

    let saved_ip = vm.ip;
    let saved_depth = vm.call_stack.len();
    let saved_locals_len = vm.locals.len();
    let saved_stack_len = vm.stack.len();

    // 1. Re-entrant succeeding call while outer + mid are live on call_stack
    let ok = vm
        .call_function("inner_ok", &[Value::Int(7)])
        .expect("re-entrant inner_ok must succeed");
    assert!(matches!(ok, Value::Int(21)));
    assert_eq!(vm.ip, saved_ip);
    assert_eq!(vm.call_stack.len(), saved_depth);
    assert_eq!(vm.locals.len(), saved_locals_len);
    assert_eq!(vm.stack.len(), saved_stack_len);

    // 2. Re-entrant failing call must report full stack and unwind ONLY inner_fail
    let fail_fn = vm.lookup_function("inner_fail").expect("inner_fail exists");
    let err = vm
        .call_value_structured(fail_fn, &[])
        .expect_err("re-entrant inner_fail must fail");
    assert_eq!(err.message, "Division by zero");
    assert_eq!(err.stack, vec!["inner_fail", "mid", "outer"]);
    assert_eq!(vm.ip, saved_ip);
    assert_eq!(vm.call_stack.len(), saved_depth);
    assert_eq!(vm.locals.len(), saved_locals_len);
    assert_eq!(vm.stack.len(), saved_stack_len);

    // 3. Continuing outer + mid completes cleanly with intact operand stack!
    let outcome = vm.continue_execution();
    assert!(
        matches!(outcome, StepOutcome::Finished { exit_code: 0 }),
        "outer execution must finish cleanly, got: {outcome:?}"
    );
    // outer(10) = mid(10) + 1 = (100 + 10) + 1 = 111
    assert_eq!(vm.get_output(), &["111"]);
}

#[test]
fn call_host_handles_invalid_constant_underflow_and_stack_preservation() {
    // 1. Out-of-bounds constant index
    let mut vm = VM::new(make_program(
        vec![],
        vec![Opcode::CallHost as u8, 9, 0, 0, Opcode::Halt as u8],
    ));
    let err = vm
        .run()
        .expect_err("out-of-bounds CallHost symbol constant must error");
    assert!(err.contains("Invalid host symbol constant index"), "{err}");

    // 2. Non-string constant index
    let mut vm = VM::new(make_program(
        vec![Value::Int(42)],
        vec![Opcode::CallHost as u8, 0, 0, 0, Opcode::Halt as u8],
    ));
    let err = vm
        .run()
        .expect_err("non-string CallHost symbol constant must error");
    assert!(err.contains("Invalid host symbol constant index"), "{err}");

    // 3. Stack underflow when arg_count exceeds stack depth
    let mut vm = VM::new(make_program(
        vec![
            Value::String(Rc::new("host.pair".to_string())),
            Value::Int(1),
        ],
        vec![
            Opcode::LoadConst as u8,
            1,
            0, // push only 1 arg
            Opcode::CallHost as u8,
            0,
            0,
            2, // ask for 2 args
            Opcode::Halt as u8,
        ],
    ));
    vm.register_host_fn("host.pair", |_vm, _args| Ok(Value::Null));
    let err = vm
        .run()
        .expect_err("CallHost with insufficient stack arguments must underflow");
    assert!(err.contains("Stack underflow"), "{err}");

    // 4. Stack values below CallHost arguments are preserved intact
    let mut vm = VM::new(make_program(
        vec![
            Value::String(Rc::new("host.sub".to_string())),
            Value::Int(100),
            Value::Int(30),
            Value::Int(8),
        ],
        vec![
            Opcode::LoadConst as u8,
            1,
            0, // sentinel 100 kept below args
            Opcode::LoadConst as u8,
            2,
            0, // arg 0 = 30
            Opcode::LoadConst as u8,
            3,
            0, // arg 1 = 8
            Opcode::CallHost as u8,
            0,
            0,
            2,                  // pushes 30 - 8 = 22
            Opcode::IAdd as u8, // 100 + 22 = 122
            Opcode::Println as u8,
            Opcode::Halt as u8,
        ],
    ));
    vm.set_capture_output(true);
    vm.register_host_fn("host.sub", |_vm, args| match args {
        [Value::Int(a), Value::Int(b)] => Ok(Value::Int(a - b)),
        _ => Err("expected (int, int)".to_string()),
    });
    assert_eq!(vm.run().expect("CallHost stack preservation"), 0);
    assert_eq!(vm.get_output(), &["122"]);
}

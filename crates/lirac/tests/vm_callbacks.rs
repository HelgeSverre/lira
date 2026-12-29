//! End-to-end integration tests for re-entrant host callback invocation on
//! `liravm::VM` (`lookup_function`, `call_value`, `call_closure`,
//! `call_function`, and `call_value_structured`) using real compiled `.li`
//! programs.

use liravm::{PauseFlag, StepOutcome, Value};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

fn compile_and_create_vm(source: &str) -> liravm::VM {
    let bytecode = lirac::compile(source).unwrap_or_else(|err| panic!("compile failed: {err}"));
    liravm::create_vm(&bytecode).unwrap_or_else(|err| panic!("load failed: {err}"))
}

#[test]
fn lookup_and_call_top_level_functions_with_zero_one_and_multiple_args() {
    let source = r#"
fn answer() -> int {
    return 42
}

fn square(x: int) -> int {
    return x * x
}

fn describe(label: string, n: int, flag: bool) -> string {
    if flag {
        return label + "=" + n + " (on)"
    }
    return label + "=" + n + " (off)"
}

fn log_message(msg: string) {
    println("cb: " + msg)
}
"#;

    let mut vm = compile_and_create_vm(source);
    vm.set_capture_output(true);
    assert_eq!(vm.run().expect("top-level init succeeds"), 0);

    // lookup_function resolves compiled top-level functions and returns None for unknown names
    let answer_fn = vm
        .lookup_function("answer")
        .expect("answer symbol should exist");
    assert!(matches!(answer_fn, Value::Function(_)));
    assert!(vm.lookup_function("nonexistent").is_none());

    // 0 args via call_value
    assert!(matches!(
        vm.call_value(answer_fn, &[]).expect("answer() succeeds"),
        Value::Int(42)
    ));

    // 1 arg via call_function
    assert!(matches!(
        vm.call_function("square", &[Value::Int(9)])
            .expect("square(9) succeeds"),
        Value::Int(81)
    ));

    // Multiple args with mixed types
    let desc = vm
        .call_function(
            "describe",
            &[
                Value::String(Rc::new("count".to_string())),
                Value::Int(7),
                Value::Bool(true),
            ],
        )
        .expect("describe() succeeds");
    match desc {
        Value::String(s) => assert_eq!(&*s, "count=7 (on)"),
        other => panic!("expected string, got {other:?}"),
    }

    // Void function returns Null and captures output
    let void_res = vm
        .call_function(
            "log_message",
            &[Value::String(Rc::new("hello".to_string()))],
        )
        .expect("log_message() succeeds");
    assert!(matches!(void_res, Value::Null));
    assert_eq!(vm.get_output(), &["cb: hello"]);

    // Missing function fails cleanly
    let err = vm
        .call_function("nonexistent", &[])
        .expect_err("missing function must error");
    assert_eq!(err, "Function 'nonexistent' not found");
}

#[test]
fn closure_callbacks_mutate_captured_heap_state_across_calls() {
    let source = r#"
class Counter {
    value: int
}

fn make_counter(start: int) -> fn(int) -> int {
    let c = Counter { value: start }
    return |delta: int| {
        c.value = c.value + delta
        c.value
    }
}

fn make_array_acc() -> fn(int) -> int {
    let box = [0]
    return |x: int| {
        box[0] = box[0] + x
        box[0]
    }
}
"#;

    let mut vm = compile_and_create_vm(source);
    assert_eq!(vm.run().expect("init succeeds"), 0);

    let counter_a = vm
        .call_function("make_counter", &[Value::Int(10)])
        .expect("make_counter(10) succeeds");
    assert!(matches!(counter_a, Value::Closure(_)));

    let counter_b = vm
        .call_function("make_counter", &[Value::Int(100)])
        .expect("make_counter(100) succeeds");
    assert!(matches!(counter_b, Value::Closure(_)));

    let acc = vm
        .call_function("make_array_acc", &[])
        .expect("make_array_acc() succeeds");
    assert!(matches!(acc, Value::Closure(_)));

    // Repeated call_closure and call_value invocations mutate captured class object
    assert!(matches!(
        vm.call_closure(counter_a.clone(), &[Value::Int(5)])
            .unwrap(),
        Value::Int(15)
    ));
    assert!(matches!(
        vm.call_value(counter_a.clone(), &[Value::Int(3)]).unwrap(),
        Value::Int(18)
    ));
    // Independent closure has independent captured Counter
    assert!(matches!(
        vm.call_closure(counter_b.clone(), &[Value::Int(1)])
            .unwrap(),
        Value::Int(101)
    ));
    assert!(matches!(
        vm.call_closure(counter_a, &[Value::Int(2)]).unwrap(),
        Value::Int(20)
    ));

    // Array-captured closure mutates captured array across repeated calls
    assert!(matches!(
        vm.call_closure(acc.clone(), &[Value::Int(4)]).unwrap(),
        Value::Int(4)
    ));
    assert!(matches!(
        vm.call_closure(acc, &[Value::Int(9)]).unwrap(),
        Value::Int(13)
    ));
}

#[test]
fn callbacks_work_identically_in_fiber_and_non_fiber_modes() {
    let shared_source = r#"
class State {
    hits: int
}

fn make_handler() -> fn(int) -> int {
    let st = State { hits: 0 }
    return |step: int| {
        st.hits = st.hits + step
        st.hits
    }
}

fn double(x: int) -> int {
    return x * 2
}

println("init-done")
"#;

    for fiber_mode in [false, true] {
        let mut vm = compile_and_create_vm(shared_source);
        vm.set_fiber_mode(fiber_mode);
        vm.set_capture_output(true);
        assert_eq!(vm.run().expect("init succeeds"), 0);
        assert_eq!(vm.get_output(), &["init-done"]);

        let handler = vm
            .call_function("make_handler", &[])
            .expect("make_handler succeeds");
        assert!(matches!(
            vm.call_closure(handler.clone(), &[Value::Int(2)]).unwrap(),
            Value::Int(2)
        ));
        assert!(matches!(
            vm.call_closure(handler, &[Value::Int(5)]).unwrap(),
            Value::Int(7)
        ));
        assert!(matches!(
            vm.call_function("double", &[Value::Int(21)]).unwrap(),
            Value::Int(42)
        ));
    }

    // Also verify a program that actively spawns fibers & communicates over
    // channels during top-level vm.run() supports callbacks afterward.
    let concurrent_source = r#"
class Boxed {
    total: int
}

fn worker(ch: Channel<int>) {
    send(ch, 30)
}

fn make_adder(base: int) -> fn(int) -> int {
    let b = Boxed { total: base }
    return |n: int| {
        b.total = b.total + n
        b.total
    }
}

fn main() {
    let ch = chan(1)
    spawn worker(ch)
    let received = recv(ch)
    println("received=" + received)
}
"#;

    let mut vm = compile_and_create_vm(concurrent_source);
    vm.set_fiber_mode(true);
    vm.set_capture_output(true);
    assert_eq!(vm.run().expect("concurrent init succeeds"), 0);
    assert_eq!(vm.get_output(), &["received=30"]);

    let adder = vm
        .call_function("make_adder", &[Value::Int(30)])
        .expect("make_adder succeeds after fiber run");
    assert!(matches!(
        vm.call_closure(adder.clone(), &[Value::Int(12)]).unwrap(),
        Value::Int(42)
    ));
    assert!(matches!(
        vm.call_closure(adder, &[Value::Int(8)]).unwrap(),
        Value::Int(50)
    ));
}

#[test]
fn tail_call_optimization_works_inside_call_value() {
    let source = r#"
fn sum_to(n: int, acc: int) -> int {
    if n <= 0 {
        return acc
    }
    return sum_to(n - 1, acc + n)
}
"#;

    let mut vm = compile_and_create_vm(source);
    assert_eq!(vm.run().expect("init succeeds"), 0);

    // 15_000 exceeds MAX_CALL_DEPTH (10_000), proving TailCall reuses the
    // callback's single CallFrame and returns cleanly.
    let res = vm
        .call_function("sum_to", &[Value::Int(15_000), Value::Int(0)])
        .expect("tail-recursive callback must succeed without overflowing");
    assert!(matches!(res, Value::Int(112_507_500)));
}

#[test]
fn runtime_errors_inside_callbacks_unwind_and_leave_vm_usable() {
    let source = r#"
class Counter {
    n: int
}

fn make_counter() -> fn() -> int {
    let c = Counter { n: 0 }
    return || {
        c.n = c.n + 1
        c.n
    }
}

fn div_zero() -> int {
    return 1 / 0
}

fn fail_assert() -> int {
    assert(false)
    return 1
}

fn explode(n: int) -> int {
    return 1 + explode(n + 1)
}

fn spin() -> int {
    while true {
    }
    return 0
}
"#;

    let mut vm = compile_and_create_vm(source);
    vm.set_fiber_mode(true);
    assert_eq!(vm.run().expect("init succeeds"), 0);

    let counter = vm
        .call_function("make_counter", &[])
        .expect("make_counter succeeds");

    let assert_next_count = |vm: &mut liravm::VM, expected: i64| {
        let val = vm
            .call_closure(counter.clone(), &[])
            .expect("live VM must remain usable after callback error");
        assert!(
            matches!(val, Value::Int(n) if n == expected),
            "expected counter {expected}, got {val:?}"
        );
    };

    assert_next_count(&mut vm, 1);

    // 1. Division by zero
    let err = vm
        .call_function("div_zero", &[])
        .expect_err("div_zero must fail");
    assert!(err.contains("Division by zero"), "unexpected error: {err}");
    assert_next_count(&mut vm, 2);

    // 2. Failed assert
    let err = vm
        .call_function("fail_assert", &[])
        .expect_err("fail_assert must fail");
    assert!(err.contains("assertion failed"), "unexpected error: {err}");
    assert_next_count(&mut vm, 3);

    // 3. Call stack overflow
    let err = vm
        .call_function("explode", &[Value::Int(0)])
        .expect_err("explode must overflow call stack");
    assert!(
        err.contains("Call stack overflow"),
        "unexpected error: {err}"
    );
    assert_next_count(&mut vm, 4);

    // 4. Cooperative stop_check cancellation on infinite loop
    let ticks = Arc::new(AtomicUsize::new(0));
    let stop_after = Arc::new(AtomicBool::new(false));
    let ticks_clone = ticks.clone();
    let stop_clone = stop_after.clone();
    vm.set_stop_check(move || {
        if stop_clone.load(Ordering::Relaxed) {
            return true;
        }
        ticks_clone.fetch_add(1, Ordering::Relaxed) >= 500
    });
    let err = vm
        .call_function("spin", &[])
        .expect_err("spin must be cancelled by stop_check");
    assert!(
        err.contains("Execution stopped by user"),
        "unexpected error: {err}"
    );
    vm.clear_stop_check();
    assert_next_count(&mut vm, 5);

    // 5. External PauseFlag cancellation from another thread
    let flag = PauseFlag::new();
    let trigger = flag.clone();
    vm.set_pause_flag(flag);
    let handle = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(20));
        trigger.request();
    });
    let err = vm
        .call_function("spin", &[])
        .expect_err("spin must be cancelled by pause_flag");
    handle.join().expect("trigger thread join");
    assert!(
        err.contains("Execution interrupted"),
        "unexpected error: {err}"
    );
    assert_next_count(&mut vm, 6);
}

#[test]
fn call_value_structured_reports_accurate_location_and_call_stack() {
    let source = "\
fn inner(x: int) -> int {
    return 100 / x
}

fn middle(x: int) -> int {
    return inner(x) + 1
}

fn outer(x: int) -> int {
    return middle(x) + 1
}
";

    let mut vm = compile_and_create_vm(source);
    assert_eq!(vm.run().expect("init succeeds"), 0);

    let outer = vm.lookup_function("outer").expect("outer exists");
    let err = vm
        .call_value_structured(outer.clone(), &[Value::Int(0)])
        .expect_err("outer(0) must fail with division by zero");

    assert_eq!(err.message, "Division by zero");
    assert_eq!(err.line, Some(2));
    assert!(
        err.column.is_some(),
        "expected source column, got {:?}",
        err.column
    );
    assert_eq!(err.stack, vec!["inner", "middle", "outer"]);

    // Verify call_value renders the same location + innermost-first stack
    let rendered = vm
        .call_value(outer, &[Value::Int(0)])
        .expect_err("call_value must also fail");
    let col = err.column.expect("column verified above");
    assert_eq!(
        rendered,
        format!("2:{col}: Division by zero\n  at inner\n  at middle\n  at outer")
    );

    // VM remains usable afterward
    let ok = vm
        .call_function("outer", &[Value::Int(10)])
        .expect("outer(10) must succeed after error");
    assert!(matches!(ok, Value::Int(12)));
}

#[test]
fn non_callable_and_non_closure_rejections_preserve_live_state() {
    let source = r#"
class State {
    v: int
}

fn make_inc() -> fn() -> int {
    let s = State { v: 0 }
    return || {
        s.v = s.v + 1
        s.v
    }
}

fn pure_fn() -> int {
    return 99
}
"#;

    let mut vm = compile_and_create_vm(source);
    assert_eq!(vm.run().expect("init succeeds"), 0);

    let inc = vm.call_function("make_inc", &[]).expect("make_inc");
    assert!(matches!(
        vm.call_closure(inc.clone(), &[]).unwrap(),
        Value::Int(1)
    ));

    // Reject non-callables on call_value and call_value_structured
    assert_eq!(
        vm.call_value(Value::Null, &[]).unwrap_err(),
        "Cannot call null"
    );
    assert_eq!(
        vm.call_value(Value::Int(42), &[Value::Int(1)]).unwrap_err(),
        "Cannot call int"
    );
    let structured_err = vm
        .call_value_structured(Value::String(Rc::new("nope".to_string())), &[])
        .unwrap_err();
    assert_eq!(structured_err.message, "Cannot call string");
    assert_eq!(structured_err.line, None);
    assert_eq!(structured_err.column, None);
    assert!(structured_err.stack.is_empty());

    // Reject Value::Function and scalar values on call_closure
    let pure = vm.lookup_function("pure_fn").expect("pure_fn exists");
    assert_eq!(
        vm.call_closure(pure, &[]).unwrap_err(),
        "Expected closure, got function"
    );
    assert_eq!(
        vm.call_closure(Value::Int(7), &[]).unwrap_err(),
        "Expected closure, got int"
    );

    // Live state unaffected
    assert!(matches!(vm.call_closure(inc, &[]).unwrap(), Value::Int(2)));
}

#[test]
fn reentrant_callback_invocation_from_mid_frame_preserves_outer_execution() {
    let source = r#"
fn helper(a: int) -> int {
    let doubled = a * 2
    let tripled = a * 3
    return doubled + tripled
}

fn outer(x: int) -> int {
    let base = x + 5
    return helper(base) + 1
}

fn reentrant_ok(v: int) -> int {
    return v * 2 + 2
}

fn reentrant_fail() -> int {
    return 1 / 0
}

fn main() {
    println(outer(10))
}
"#;

    let mut vm = compile_and_create_vm(source);
    vm.set_capture_output(true);
    vm.prepare();

    // Step until execution is actively inside `helper`, nested inside `outer`
    // and `main` (call stack: [main, outer, helper]).
    let mut paused_inside_helper = false;
    for _ in 0..200 {
        match vm.step_instruction() {
            StepOutcome::Continue => {
                let snap = vm.get_debug_snapshot();
                let names: Vec<&str> = snap
                    .call_stack
                    .iter()
                    .filter_map(|f| f.function_name.as_deref())
                    .collect();
                if names == ["main", "outer", "helper"] {
                    paused_inside_helper = true;
                    break;
                }
            }
            other => panic!("unexpected outcome while stepping into helper: {other:?}"),
        }
    }
    assert!(
        paused_inside_helper,
        "expected to pause inside main -> outer -> helper"
    );

    // 1. Re-entrant succeeding callback while main -> outer -> helper are live
    let ok = vm
        .call_function("reentrant_ok", &[Value::Int(20)])
        .expect("reentrant_ok must succeed");
    assert!(matches!(ok, Value::Int(42)));

    // 2. Re-entrant failing callback unwinds ONLY its own frame
    let fail_fn = vm
        .lookup_function("reentrant_fail")
        .expect("reentrant_fail exists");
    let err = vm
        .call_value_structured(fail_fn, &[])
        .expect_err("reentrant_fail must fail");
    assert_eq!(err.message, "Division by zero");
    assert!(err.line.is_some());
    assert_eq!(err.stack, vec!["reentrant_fail", "helper", "outer", "main"]);

    // Verify outer frames are still intact before resuming
    let snap = vm.get_debug_snapshot();
    let names: Vec<&str> = snap
        .call_stack
        .iter()
        .filter_map(|f| f.function_name.as_deref())
        .collect();
    assert_eq!(names, ["main", "outer", "helper"]);

    // 3. Resume outer execution and confirm exact result:
    //    outer(10) = helper(15) + 1 = (30 + 45) + 1 = 76
    let outcome = vm.continue_execution();
    assert!(
        matches!(outcome, StepOutcome::Finished { exit_code: 0 }),
        "outer execution must finish cleanly, got: {outcome:?}"
    );
    assert_eq!(vm.get_output(), &["76"]);
}

#[test]
fn lookup_global_retrieves_top_level_values_and_closures_after_run() {
    let source = r#"
class Counter {
    value: int
}

fn helper(fn_param: int) -> int {
    let fn_local = fn_param + 1
    return fn_local
}

let title = "HelgeOS"
let x = 77
let shadow_lambda = |x: int| x + 1

var hits = 0
let on_event = |delta: int| {
    let tmp = delta * 2
    hits = hits + tmp
    hits
}

let counter = Counter { value: 10 }
let bump = |n: int| {
    counter.value = counter.value + n
    counter.value
}

{
    let inner_only = 999
    let x = 12345
    assert(inner_only > 0)
    assert(x == 12345)
}

assert(helper(1) == 2)
assert(shadow_lambda(1) == 2)
"#;

    for fiber_mode in [false, true] {
        let mut vm = compile_and_create_vm(source);
        vm.set_fiber_mode(fiber_mode);

        // Before run(), top-level locals have not been initialized yet
        assert!(vm.lookup_global("title").is_none());
        assert!(vm.lookup_global("on_event").is_none());

        assert_eq!(vm.run().expect("top-level init succeeds"), 0);

        // Top-level scalar/string values
        match vm.lookup_global("title") {
            Some(Value::String(s)) => assert_eq!(&*s, "HelgeOS"),
            other => panic!("expected string 'HelgeOS', got {other:?}"),
        }
        // Must resolve top-level `x = 77`, NOT hijacked by lambda param `|x|` or inner block `let x`
        assert!(
            matches!(vm.lookup_global("x"), Some(Value::Int(77))),
            "expected top-level x=77, got {:?}",
            vm.lookup_global("x")
        );

        // Top-level closure capturing mutable top-level `var hits`
        let on_event = vm
            .lookup_global("on_event")
            .expect("on_event closure should be found");
        assert!(matches!(on_event, Value::Closure(_)));
        assert!(matches!(
            vm.call_closure(on_event.clone(), &[Value::Int(3)]).unwrap(),
            Value::Int(6)
        ));
        assert!(matches!(
            vm.call_closure(on_event, &[Value::Int(4)]).unwrap(),
            Value::Int(14)
        ));

        // Top-level closure mutating top-level heap object `counter`
        let bump = vm
            .lookup_global("bump")
            .expect("bump closure should be found");
        assert!(matches!(bump, Value::Closure(_)));
        assert!(matches!(
            vm.call_closure(bump.clone(), &[Value::Int(5)]).unwrap(),
            Value::Int(15)
        ));
        assert!(matches!(
            vm.call_closure(bump, &[Value::Int(10)]).unwrap(),
            Value::Int(25)
        ));
        match vm.lookup_global("counter") {
            Some(Value::Object(obj)) => {
                assert!(matches!(obj.borrow().get("value"), Some(Value::Int(25))));
            }
            other => panic!("expected counter object, got {other:?}"),
        }

        // Inner-block, function, lambda, and missing names must return None
        assert!(vm.lookup_global("inner_only").is_none());
        assert!(vm.lookup_global("fn_param").is_none());
        assert!(vm.lookup_global("fn_local").is_none());
        assert!(vm.lookup_global("delta").is_none());
        assert!(vm.lookup_global("tmp").is_none());
        assert!(vm.lookup_global("nonexistent").is_none());
    }
}

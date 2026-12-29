//! Source-to-bytecode-to-VM regressions for VM/native semantic parity.

fn run_source(name: &str, source: &str) -> Vec<String> {
    let bytecode =
        lirac::compile_with_imports(name, source).unwrap_or_else(|e| panic!("compile {name}: {e}"));
    let (code, output) =
        liravm::run_with_capture(&bytecode).unwrap_or_else(|e| panic!("run {name}: {e}"));
    assert_eq!(code, 0, "{name} exited with status {code}");
    output
}

fn run_error(name: &str, source: &str) -> (Vec<String>, liravm::RuntimeError) {
    let bytecode =
        lirac::compile_with_imports(name, source).unwrap_or_else(|e| panic!("compile {name}: {e}"));
    liravm::run_with_capture_structured(&bytecode).expect_err("source should fail in the VM")
}

#[test]
fn recv_returns_buffered_int_payload_only() {
    let output = run_source(
        "recv_buffered_int",
        r#"
let ch = chan(1)
send(ch, 42)
println(recv(ch))
"#,
    );
    assert_eq!(output, vec!["42"]);
}

#[test]
fn recv_returns_buffered_string_payload_only() {
    let output = run_source(
        "recv_buffered_string",
        r#"
let ch = chan(1)
send(ch, "payload")
println(recv(ch))
"#,
    );
    assert_eq!(output, vec!["payload"]);
}

#[test]
fn closed_receive_returns_null_for_string_channel() {
    let output = run_source(
        "recv_closed_string",
        r#"
let ch: Channel<string> = chan(1)
close(ch)
println(recv(ch))
"#,
    );
    assert_eq!(output, vec!["null"]);
}

#[test]
fn recv_expression_statement_does_not_leave_internal_ok_on_stack() {
    let output = run_source(
        "recv_expression_statement",
        r#"
let ch = chan(2)
send(ch, 1)
send(ch, 2)
recv(ch)
println(recv(ch))
"#,
    );
    assert_eq!(output, vec!["2"]);
}

#[test]
fn len_supports_maps_and_keeps_utf8_string_byte_length() {
    let output = run_source(
        "len_map_and_utf8",
        r#"
let values = {"b": 2, "a": 1}
println(len(values))
println(len("å"))
"#,
    );
    assert_eq!(output, vec!["2", "2"]);
}

#[test]
fn aggregate_rendering_bounds_array_and_map_cycles() {
    let output = run_source(
        "render_cycles",
        r#"
var array: [any] = [0]
push(array, array)
println(array)
println(array as string)
var map = json_parse("{\"z\":1,\"link\":null}")
map.link = map
println(map)
println(map as string)
"#,
    );
    assert_eq!(
        output,
        vec![
            "[0, [...]]",
            "[0, [...]]",
            "{link: {...}, z: 1}",
            "{link: {...}, z: 1}",
        ]
    );
}

#[test]
fn mutable_root_capture_reads_live_value_after_assignment() {
    let output = run_source(
        "mutable_root_capture",
        r#"
var n = 1
let f = || n
n = 2
println(f())
"#,
    );
    assert_eq!(output, vec!["2"]);
}

#[test]
fn local_capture_remains_value_snapshot() {
    let output = run_source(
        "local_capture_snapshot",
        r#"
fn make() {
    var n = 1
    let f = || n
    n = 2
    return f()
}
println(make())
"#,
    );
    assert_eq!(output, vec!["1"]);
}

#[test]
fn local_shadow_of_global_mutable_is_not_treated_as_a_cell() {
    let output = run_source(
        "global_shadow_capture",
        r#"
var n = 1
{
    let n = 3
    let f = || n
    println(n)
    println(f())
}
println(n)
"#,
    );
    assert_eq!(output, vec!["3", "3", "1"]);
}

#[test]
fn top_level_lambda_calling_fn_with_global_mutable_roundtrips_and_runs() {
    // Exact reproduction from GitHub Issue #8 plus bytecode load round-trip.
    let source = r#"
var clicks = 0

fn bump() {
    clicks += 1
}

let handler = || {
    bump()
    null
}

println(handler())
println(clicks)
handler()
println(clicks)
"#;
    let bytecode = lirac::compile(source).expect("Issue #8 reproduction should compile");
    let loaded = liravm::bytecode::load(&bytecode).expect("bytecode should load cleanly");
    assert!(!loaded.code.is_empty());
    let (code, output) = liravm::run_with_capture(&bytecode).expect("VM execution should succeed");
    assert_eq!(code, 0);
    assert_eq!(output, vec!["null", "1", "2"]);
}

#[test]
fn lambda_propagates_chained_and_mutually_recursive_global_captures() {
    let output = run_source(
        "lambda_chained_global_captures",
        r#"
var x = 0
var total = 0

fn a() {
    x += 1
}

fn b() {
    a()
    a()
}

fn even_step(n: int) {
    if n > 0 {
        total += 1
        odd_step(n - 1)
    }
}

fn odd_step(n: int) {
    if n > 0 {
        even_step(n - 1)
    }
}

let h = || {
    b()
    odd_step(5)
}
h()
println(x)
println(total)
"#,
    );
    assert_eq!(output, vec!["2", "2"]);
}

#[test]
fn nested_lambdas_propagate_global_captures_arbitrarily_deep() {
    let output = run_source(
        "nested_lambdas_global_captures",
        r#"
var clicks = 0

fn bump() {
    clicks += 1
}

let outer = || {
    let mid = || {
        let inner = || bump()
        inner()
    }
    mid()
}

outer()
outer()
println(clicks)
"#,
    );
    assert_eq!(output, vec!["2"]);
}

#[test]
fn lambda_referencing_global_capturing_fn_as_value_works() {
    let output = run_source(
        "lambda_fn_as_value_global_captures",
        r#"
var clicks = 0

fn bump() {
    clicks += 1
}

fn run_twice(f: fn() -> void) {
    f()
    f()
}

let get_bump = || bump
let f = get_bump()
f()
println(clicks)

let invoke = || run_twice(bump)
invoke()
println(clicks)
"#,
    );
    assert_eq!(output, vec!["1", "3"]);
}

#[test]
fn lambda_inside_top_level_fn_propagates_global_captures() {
    let output = run_source(
        "lambda_inside_fn_global_captures",
        r#"
var clicks = 0

fn bump() {
    clicks += 1
}

fn make_only_call() -> fn() -> void {
    return || bump()
}

fn make_call_and_read() -> fn() -> int {
    return || {
        bump()
        clicks
    }
}

let h1 = make_only_call()
h1()
println(clicks)

let h2 = make_call_and_read()
println(h2())
println(h2())
println(clicks)
"#,
    );
    assert_eq!(output, vec!["1", "2", "3", "3"]);
}

#[test]
fn spawn_forms_calling_global_capturing_fn_work_at_top_level_and_in_lambdas() {
    let output = run_source(
        "spawn_global_captures",
        r#"
var clicks = 0

fn bump_and_signal(done: Channel<int>) {
    clicks += 1
    send(done, clicks)
}

fn bump() {
    clicks += 1
}

let done = chan(4)

// Direct spawn call
spawn bump_and_signal(done)
println(recv(done))

// Spawn block expression
spawn { bump_and_signal(done) }
println(recv(done))

// Spawn inside a top-level lambda
let launcher = || {
    spawn bump_and_signal(done)
    spawn { bump_and_signal(done) }
}
launcher()
println(recv(done))
println(recv(done))

// Spawn with lambda operand compiles and executes cleanly
spawn || bump()
fiber_yield()
println(clicks)
"#,
    );
    assert_eq!(output, vec!["1", "2", "3", "4", "4"]);
}

#[test]
fn shadowing_global_mutable_name_keeps_bump_bound_to_real_global_cell() {
    let output = run_source(
        "shadow_global_mutable_name",
        r#"
var clicks = 0

fn bump() {
    clicks += 1
}

// 1. Lambda parameter shadows global mutable
let f_param = |clicks: int| {
    bump()
    clicks
}
println(f_param(10))
println(clicks)

// 2. Inner local inside lambda shadows global mutable
let f_local = || {
    let clicks = 20
    bump()
    clicks
}
println(f_local())
println(clicks)

// 3. Enclosing block in main_scope shadows global mutable while lambda reads local + calls bump
{
    let clicks = 30
    let f_block = || {
        bump()
        clicks
    }
    println(f_block())
}
println(clicks)

// 4. Top-level fn parameter shadows global mutable, both direct call and returned lambda
fn call_direct(clicks: int) -> int {
    bump()
    return clicks
}
println(call_direct(40))
println(clicks)

fn make_shadowing(clicks: int) -> fn() -> int {
    return || {
        bump()
        clicks
    }
}
let f_from_fn = make_shadowing(50)
println(f_from_fn())
println(clicks)

// 5. Outer lambda parameter shadows global mutable, inner lambda reads param + calls bump
let f_outer = |clicks: int| {
    let inner = || {
        bump()
        clicks
    }
    inner()
}
println(f_outer(60))
println(clicks)

// 6. Read real global before shadowing it in the same lambda, then call bump
let f_before_shadow = || {
    let before = clicks
    let clicks = 100
    bump()
    before + clicks
}
println(f_before_shadow())
println(clicks)
"#,
    );
    assert_eq!(
        output,
        vec!["10", "1", "20", "2", "30", "3", "40", "4", "50", "5", "60", "6", "106", "7"]
    );
}

#[test]
fn shadowing_function_name_does_not_capture_or_call_global_fn() {
    let output = run_source(
        "shadow_fn_name_in_lambda",
        r#"
var clicks = 0

fn bump() {
    clicks += 1
}

let f_param = |bump: int| bump + 1
println(f_param(41))

let f_local = || {
    let bump = 99
    bump
}
println(f_local())

fn run_callback(bump: fn() -> void) {
    let h = || bump()
    h()
}

run_callback(|| {
    println("other")
})
println(clicks)

run_callback(bump)
println(clicks)

let outer = |bump: int| {
    let mid = || {
        let inner = || bump + 2
        inner()
    }
    mid()
}
println(outer(5))
println(clicks)
"#,
    );
    assert_eq!(output, vec!["42", "99", "other", "0", "1", "7", "1"]);
}

#[test]
fn lambda_calling_fn_with_default_arg_referencing_global_capturing_fn() {
    let output = run_source(
        "lambda_default_arg_global_capture",
        r#"
var clicks = 0

fn next_click() -> int {
    clicks += 1
    return clicks
}

fn take(v: int = next_click()) -> int {
    return v
}

let handler = || take()
println(handler())
println(handler())
println(clicks)
"#,
    );
    assert_eq!(output, vec!["1", "2", "2"]);
}

#[test]
fn auto_invoked_main_calling_lambda_that_calls_global_capturing_fn() {
    let output = run_source(
        "auto_main_lambda_global_capture",
        r#"
var clicks = 0

fn bump() {
    clicks += 1
}

fn main() {
    let handler = || {
        bump()
        null
    }
    handler()
    handler()
    println(clicks)
}
"#,
    );
    assert_eq!(output, vec!["2"]);
}

#[test]
fn lambda_with_global_capture_still_rejects_undefined_variable() {
    let source = r#"
var clicks = 0
fn bump() {
    clicks += 1
}
let handler = || {
    bump()
    missing_var
}
"#;
    let error = lirac::compile(source).expect_err("undefined variable must still fail");
    assert!(
        error.contains("missing_var"),
        "expected diagnostic mentioning missing_var, got: {error}"
    );
}

#[test]
fn direct_child_runtime_error_propagates_with_child_context() {
    let source = r#"
fn worker() {
    let impossible = 1 / 0
    println(impossible)
}
fn main() {
    spawn worker()
    fiber_yield()
    println("root must not hide child failure")
}
"#;
    let (output, error) = run_error("child_runtime_error", source);
    assert!(
        output.is_empty(),
        "failed child must not produce output: {output:?}"
    );
    assert_eq!(error.message, "Division by zero");
    assert_eq!(error.line, Some(3));
    assert!(error.stack.iter().any(|name| name == "worker"));

    let bytecode = lirac::compile_with_imports("child_runtime_error_rendered", source)
        .expect("source should compile");
    let rendered = liravm::run_with_capture(&bytecode).expect_err("child failure should escape");
    assert_eq!(rendered, "3:5: Division by zero\n  at worker");
}

#[test]
fn blocked_sender_failure_after_close_propagates() {
    let (output, error) = run_error(
        "blocked_sender_after_close",
        r#"
fn worker(ch: Channel<int>) {
    send(ch, 1)
}
fn main() {
    let ch = chan()
    spawn worker(ch)
    fiber_yield()
    close(ch)
    println("root must not hide closed-send failure")
}
"#,
    );
    assert!(
        output.is_empty(),
        "failed child must not produce output: {output:?}"
    );
    assert_eq!(error.message, "send on closed channel");
    assert!(
        error.line.is_some(),
        "closed send should retain a source line"
    );
    assert!(error.stack.iter().any(|name| name == "worker"));
}

#[test]
fn first_failing_child_is_deterministic() {
    let (output, error) = run_error(
        "first_child_failure",
        r#"
fn first() {
    let impossible = 1 / 0
}
fn second() {
    let impossible = 1 % 0
}
fn main() {
    spawn first()
    spawn second()
    fiber_yield()
}
"#,
    );
    assert!(output.is_empty());
    assert_eq!(error.message, "Division by zero");
    assert!(error.stack.iter().any(|name| name == "first"));
    assert!(!error.stack.iter().any(|name| name == "second"));
}

#[test]
fn successful_child_does_not_change_normal_exit() {
    assert_eq!(
        run_source(
            "successful_child_exit",
            r#"
fn worker() {
    println("child ok")
}
fn main() {
    spawn worker()
    fiber_yield()
    println("root ok")
}
"#,
        ),
        vec!["child ok", "root ok"]
    );
}

#[test]
fn child_error_after_root_returns_is_not_lost() {
    let (output, error) = run_error(
        "late_child_runtime_error",
        r#"
fn worker() {
    fiber_yield()
    let impossible = 1 / 0
}
fn main() {
    spawn worker()
    println("root returned")
    fiber_yield()
    fiber_yield()
}
"#,
    );
    assert_eq!(output, vec!["root returned"]);
    assert_eq!(error.message, "Division by zero");
    assert!(error.stack.iter().any(|name| name == "worker"));
}

#[test]
fn debug_session_reports_child_failure_location() {
    let source = r#"
fn worker() {
    let impossible = 1 / 0
}
fn main() {
    spawn worker()
    fiber_yield()
}
"#;
    let bytecode =
        lirac::compile_with_imports("debug_child_failure", source).expect("source should compile");
    let session = liravm::DebugSession::new();
    session.set_fiber_mode(true);
    session
        .load(source, bytecode)
        .expect("debug session should load source");
    let event = session
        .run_to_completion()
        .expect("debug session should return an error event");
    match event {
        liravm::DebugEvent::Error { message, location } => {
            assert_eq!(message, "3:5: Division by zero\n  at worker");
            assert_eq!(location, Some((3, 5)));
        }
        other => panic!("expected child runtime error, got {other:?}"),
    }
}

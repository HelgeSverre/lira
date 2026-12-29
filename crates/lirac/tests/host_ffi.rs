//! End-to-end integration tests for extensible host FFI (`extern fn`, `@host`,
//! `Opcode::CallHost`, and `liravm::HostRegistry`).

use liravm::{HostRegistry, Value, VM};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

fn compile_and_prepare_vm(source: &str) -> VM {
    let bytecode = lirac::compile(source).expect("source should compile cleanly");
    let mut vm = liravm::create_vm(&bytecode).expect("bytecode should load cleanly");
    vm.set_fiber_mode(true);
    vm.set_capture_output(true);
    vm
}

#[test]
fn namespaced_host_functions_mutate_shared_host_state() {
    #[derive(Default)]
    struct GuiState {
        next_id: i64,
        titles: HashMap<i64, String>,
        texts: HashMap<i64, String>,
    }

    let source = r#"
extern "gui.create_window" fn create_window(title: string) -> int
@host("gui.set_text")
pub extern fn set_text(widget_id: int, text: string)
extern "math.custom_add" fn custom_add(a: int, b: int) -> int
extern fn host_ping() -> string

let w1 = create_window("Main")
let w2 = create_window("Inspector")
set_text(w1, "Count: " + custom_add(20, 22))
set_text(w2, host_ping())
println(w1)
println(w2)
"#;

    let state = Rc::new(RefCell::new(GuiState::default()));
    let mut vm = compile_and_prepare_vm(source);

    {
        let state = Rc::clone(&state);
        vm.register_host_fn("gui.create_window", move |_vm, args| match args {
            [Value::String(title)] => {
                let mut gui = state.borrow_mut();
                gui.next_id += 1;
                let id = gui.next_id;
                gui.titles.insert(id, (**title).clone());
                Ok(Value::Int(id))
            }
            _ => Err("gui.create_window expects (string)".to_string()),
        });
    }
    {
        let state = Rc::clone(&state);
        vm.register_host_fn("gui.set_text", move |_vm, args| match args {
            [Value::Int(id), Value::String(text)] => {
                state.borrow_mut().texts.insert(*id, (**text).clone());
                Ok(Value::Null)
            }
            _ => Err("gui.set_text expects (int, string)".to_string()),
        });
    }
    vm.register_host_fn("math.custom_add", |_vm, args| match args {
        [Value::Int(a), Value::Int(b)] => Ok(Value::Int(a + b)),
        _ => Err("math.custom_add expects (int, int)".to_string()),
    });
    vm.register_host_fn("host_ping", |_vm, args| {
        if !args.is_empty() {
            return Err("host_ping expects 0 arguments".to_string());
        }
        Ok(Value::String(Rc::new("pong".to_string())))
    });

    assert_eq!(vm.run().expect("VM should succeed"), 0);
    assert_eq!(vm.get_output(), &["1", "2"]);

    let gui = state.borrow();
    assert_eq!(gui.titles.get(&1).map(String::as_str), Some("Main"));
    assert_eq!(gui.titles.get(&2).map(String::as_str), Some("Inspector"));
    assert_eq!(gui.texts.get(&1).map(String::as_str), Some("Count: 42"));
    assert_eq!(gui.texts.get(&2).map(String::as_str), Some("pong"));
}

#[test]
fn first_class_extern_fn_higher_order_and_spawn() {
    let source = r#"
extern "math.scale" fn scale(x: int, factor: int) -> int
@host("log.record")
extern fn record(msg: string)

fn apply_twice(f: fn(int, int) -> int, v: int, factor: int) -> int {
    return f(f(v, factor), factor)
}

let f = scale
println(f(3, 4))
println(apply_twice(scale, 2, 3))

let fns = [scale]
println(fns[0](5, 6))

let ch = chan(1)
spawn record("from-fiber")
spawn {
    send(ch, scale(7, 8))
}
println(recv(ch))
"#;

    let log = Rc::new(RefCell::new(Vec::<String>::new()));
    let mut vm = compile_and_prepare_vm(source);

    vm.register_host_fn("math.scale", |_vm, args| match args {
        [Value::Int(x), Value::Int(factor)] => Ok(Value::Int(x * factor)),
        _ => Err("math.scale expects (int, int)".to_string()),
    });
    {
        let log = Rc::clone(&log);
        vm.register_host_fn("log.record", move |_vm, args| match args {
            [Value::String(msg)] => {
                log.borrow_mut().push((**msg).clone());
                Ok(Value::Null)
            }
            _ => Err("log.record expects (string)".to_string()),
        });
    }

    assert_eq!(vm.run().expect("VM should succeed"), 0);
    assert_eq!(vm.get_output(), &["12", "18", "30", "56"]);
    assert_eq!(*log.borrow(), vec!["from-fiber".to_string()]);
}

#[test]
fn named_and_default_arguments_on_extern_fn() {
    let source = r##"
extern "fmt.tag" fn format_tag(name: string, sep: string = ":", value: int = 0) -> string

println(format_tag("alpha"))
println(format_tag("beta", "="))
println(format_tag("gamma", " -> ", 99))
println(format_tag(value: 7, name: "delta"))
println(format_tag(sep: "#", value: 3, name: "epsilon"))
"##;

    let mut vm = compile_and_prepare_vm(source);
    vm.register_host_fn("fmt.tag", |_vm, args| match args {
        [Value::String(name), Value::String(sep), Value::Int(value)] => {
            Ok(Value::String(Rc::new(format!("{name}{sep}{value}"))))
        }
        _ => Err("fmt.tag expects (string, string, int)".to_string()),
    });

    assert_eq!(vm.run().expect("VM should succeed"), 0);
    assert_eq!(
        vm.get_output(),
        &["alpha:0", "beta=0", "gamma -> 99", "delta:7", "epsilon#3"]
    );
}

#[test]
fn local_variable_shadowing_extern_fn_calls_local() {
    let source = r#"
extern "host.compute" fn compute(x: int) -> int

fn test_shadow() -> int {
    let compute = |x: int| x + 100
    return compute(5)
}

println(compute(5))
println(test_shadow())
"#;

    let mut vm = compile_and_prepare_vm(source);
    vm.register_host_fn("host.compute", |_vm, args| match args {
        [Value::Int(x)] => Ok(Value::Int(x * 10)),
        _ => Err("expected int".to_string()),
    });

    assert_eq!(vm.run().expect("VM should succeed"), 0);
    assert_eq!(vm.get_output(), &["50", "105"]);
}

#[test]
fn forward_reference_and_return_position_extern_fn() {
    let source = r#"
fn via_return(x: int) -> int {
    return host_triple(x)
}

fn via_tail_expr(x: int) -> int {
    host_triple(x)
}

println(via_return(4))
println(via_tail_expr(7))

@host("math.triple")
extern fn host_triple(n: int) -> int
"#;

    let mut vm = compile_and_prepare_vm(source);
    vm.register_host_fn("math.triple", |_vm, args| match args {
        [Value::Int(n)] => Ok(Value::Int(n * 3)),
        _ => Err("expected int".to_string()),
    });

    assert_eq!(vm.run().expect("VM should succeed"), 0);
    assert_eq!(vm.get_output(), &["12", "21"]);
}

#[test]
fn unregistered_host_function_returns_clean_runtime_error_with_location() {
    let source = r#"
extern "gui.missing_fn" fn missing_fn(x: int) -> int

fn caller() -> int {
    return missing_fn(1)
}

println(caller())
"#;

    let mut vm = compile_and_prepare_vm(source);
    let err = vm
        .run()
        .expect_err("calling unregistered host function must return an error");
    assert!(
        err.contains("Unregistered host function: 'gui.missing_fn'"),
        "expected unregistered host function error, got: {err}"
    );
    assert!(
        err.contains("5:"),
        "expected line 5 source location in error, got: {err}"
    );
    assert!(
        err.contains("at caller"),
        "expected call stack frame in error, got: {err}"
    );
}

#[test]
fn host_function_returning_err_surfaces_runtime_error_with_location() {
    let source = r#"
extern "io.checked_div" fn checked_div(a: int, b: int) -> int

fn compute() -> int {
    return checked_div(10, 0)
}

println(compute())
"#;

    let mut vm = compile_and_prepare_vm(source);
    vm.register_host_fn("io.checked_div", |_vm, args| match args {
        [Value::Int(_), Value::Int(0)] => Err("host rejected division by zero".to_string()),
        [Value::Int(a), Value::Int(b)] => Ok(Value::Int(a / b)),
        _ => Err("expected (int, int)".to_string()),
    });

    let err = vm
        .run()
        .expect_err("host callback Err must propagate as runtime error");
    assert!(
        err.contains("host rejected division by zero"),
        "expected host error message, got: {err}"
    );
    assert!(
        err.contains("5:"),
        "expected line 5 source location, got: {err}"
    );
    assert!(
        err.contains("at compute"),
        "expected call stack frame in error, got: {err}"
    );
}

#[test]
fn host_registry_swap_and_unregister_take_effect() {
    let source = r#"
extern "cfg.version" fn version() -> int
println(version())
"#;
    let bytecode = lirac::compile(source).expect("compile");

    let mut registry = HostRegistry::new();
    registry.register("cfg.version", |_vm, _args| Ok(Value::Int(7)));

    let mut vm = liravm::create_vm(&bytecode).expect("load");
    vm.set_fiber_mode(true);
    vm.set_capture_output(true);
    vm.set_host_registry(registry);
    assert!(vm.has_host_fn("cfg.version"));
    assert_eq!(vm.run().expect("first run"), 0);
    assert_eq!(vm.get_output(), &["7"]);

    // Unregistering causes a fresh run to report the missing host symbol cleanly.
    assert!(vm.unregister_host_fn("cfg.version"));
    assert!(!vm.has_host_fn("cfg.version"));
    let err = vm.run().expect_err("unregistered host fn must fail");
    assert!(
        err.contains("Unregistered host function: 'cfg.version'"),
        "unexpected error: {err}"
    );
}

#[test]
fn host_callback_can_inspect_and_mutate_vm_host_registry_dynamically() {
    let source = r#"
extern "bootstrap.install" fn install_greeter()
extern "dyn.greet" fn dyn_greet(name: string) -> string

install_greeter()
println(dyn_greet("Lira"))
"#;

    let mut vm = compile_and_prepare_vm(source);
    vm.register_host_fn("bootstrap.install", |vm, _args| {
        vm.register_host_fn_shared("dyn.greet", |_vm, args| match args {
            [Value::String(name)] => Ok(Value::String(Rc::new(format!("Hello, {}!", name)))),
            _ => Err("expected string".to_string()),
        });
        Ok(Value::Null)
    });

    assert_eq!(vm.run().expect("VM should succeed"), 0);
    assert_eq!(vm.get_output(), &["Hello, Lira!"]);
}

#[test]
fn existing_syscall_builtins_work_alongside_call_host() {
    let source = r#"
extern "gui.format_badge" fn format_badge(label: string, score: float) -> string

let upper = str_to_upper("lira")
let root = sqrt(16.0)
println(format_badge(upper, root))
println(json_stringify([1, 2, 3]))
"#;

    let mut vm = compile_and_prepare_vm(source);
    vm.register_host_fn("gui.format_badge", |_vm, args| match args {
        [Value::String(label), Value::Float(score)] => {
            Ok(Value::String(Rc::new(format!("[{label}:{score:.0}]"))))
        }
        _ => Err("expected (string, float)".to_string()),
    });

    assert_eq!(vm.run().expect("VM should succeed"), 0);
    assert_eq!(vm.get_output(), &["[LIRA:4]", "[1,2,3]"]);
}

#[test]
fn compiled_bytecode_round_trips_through_loader_and_executes() {
    let source = r#"
@host("calc.fma")
pub extern fn fma(a: int, b: int, c: int = 1) -> int
println(fma(3, 4))
println(fma(3, 4, 5))
"#;

    let bytecode = lirac::compile(source).expect("compile");
    let program1 = liravm::bytecode::load(&bytecode).expect("load 1");
    let program2 = liravm::bytecode::load(&bytecode).expect("load 2");

    let run = |program| {
        let mut vm = VM::new(program);
        vm.set_fiber_mode(true);
        vm.set_capture_output(true);
        vm.register_host_fn("calc.fma", |_vm, args| match args {
            [Value::Int(a), Value::Int(b), Value::Int(c)] => Ok(Value::Int(a * b + c)),
            _ => Err("expected 3 ints".to_string()),
        });
        assert_eq!(vm.run().expect("run"), 0);
        vm.get_output().to_vec()
    };

    let out1 = run(program1);
    let out2 = run(program2);
    assert_eq!(out1, vec!["13", "17"]);
    assert_eq!(out1, out2);
}

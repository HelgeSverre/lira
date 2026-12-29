//! End-to-end integration tests for pluggable [`lirac::SourceLoader`],
//! [`lirac::MemorySourceLoader`], and zero-filesystem multi-module compilation
//! executed on [`liravm::VM::with_platform`] with [`liravm::NoopPlatform`] and
//! custom [`liravm::Platform`] implementations.
//!
//! These tests run under BOTH default (`feature = "std"`) and
//! `--no-default-features` (`#![no_std]` + `alloc`) builds of `lirac`.

use lirac::{
    analyze_with_loader, check_with_loader, compile_with_loader, MemorySourceLoader, SourceLoader,
};
use liravm::{create_vm_with_platform, NoopPlatform, Platform, Value, VM};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

/// Real `stdlib/reactive.li` embedded at compile time so the test performs zero
/// runtime filesystem I/O while exercising the full reactive standard library.
const STD_REACTIVE_SRC: &str = include_str!("../../../stdlib/reactive.li");

#[derive(Default)]
struct RecordedHostState {
    records: Vec<(String, i64)>,
    panels: Vec<(String, i64)>,
    scale_calls: usize,
}

fn attach_host_fns(vm: &mut VM, state: &Rc<RefCell<RecordedHostState>>) {
    {
        let state = Rc::clone(state);
        vm.register_host_fn("host.record", move |_vm, args| match args {
            [Value::String(tag), Value::Int(val)] => {
                state.borrow_mut().records.push(((**tag).clone(), *val));
                Ok(Value::Null)
            }
            _ => Err("host.record expects (string, int)".to_string()),
        });
    }
    {
        let state = Rc::clone(state);
        vm.register_host_fn("host.scale", move |_vm, args| match args {
            [Value::Int(n)] => {
                state.borrow_mut().scale_calls += 1;
                Ok(Value::Int(n * 10))
            }
            _ => Err("host.scale expects (int)".to_string()),
        });
    }
    {
        let state = Rc::clone(state);
        vm.register_host_fn("gui.render", move |_vm, args| match args {
            [Value::String(title), Value::Int(total)] => {
                state.borrow_mut().panels.push(((**title).clone(), *total));
                Ok(Value::Null)
            }
            _ => Err("gui.render expects (string, int)".to_string()),
        });
    }
}

#[test]
fn multi_module_reactive_and_extern_fn_runs_on_noop_platform() {
    let host_api_src = r#"
pub extern "host.record" fn record(tag: string, value: int)
@host("host.scale")
pub extern fn scale(n: int) -> int
"#;

    let model_mod_src = r#"
import host_api.{scale}

@reactive
pub class Counter {
    count: int
    step: int

    pub fn bump(self) {
        self.count = self.count + self.step
    }

    pub fn scaled(self) -> int {
        return scale(self.count)
    }
}

pub fn make_counter(initial: int, step: int) -> Counter {
    return Counter { count: initial, step: step }
}
"#;

    let gui_panel_src = r#"
pub extern "gui.render" fn render_panel(title: string, total: int)

pub fn mount_panel(title: string, total: int) {
    render_panel(title, total)
}
"#;

    let main_src = r#"
import std.reactive.{signal, computed, effect, batch}
import host_api.{record}
import model
import gui.panel

let counter = make_counter(1, 2)
let base = signal(10)
let bonus = signal(5)
let total = computed(|| base.get() + bonus.get())

var reactive_runs = 0
let c_eff = effect(|| {
    reactive_runs += 1
    let s = counter.scaled()
    record("counter", s)
})

var batch_runs = 0
let b_eff = effect(|| {
    batch_runs += 1
    mount_panel("Summary", total.get())
})

counter.bump()
batch(|| {
    base.set(20)
    bonus.set(15)
})

c_eff.dispose()
b_eff.dispose()

// Subsequent updates must not trigger disposed effects.
counter.bump()
base.set(100)

println("reactive_runs=" + reactive_runs)
println("batch_runs=" + batch_runs)
println("final_count=" + counter.count)
println("final_total=" + total.get())
"#;

    let loader = MemorySourceLoader::new()
        .with_file("stdlib/reactive.li", STD_REACTIVE_SRC)
        .with_file("app/host_api.li", host_api_src)
        .with_file("./app/model/mod.li", model_mod_src)
        .with_file("stdlib\\gui\\panel.li", gui_panel_src);

    let bytecode = compile_with_loader("app/main.li", main_src, "stdlib", Box::new(loader))
        .expect("multi-module program with std.reactive + extern fn should compile");

    // Execute twice from the compiled bytecode on fresh `NoopPlatform` VMs to
    // prove bytecode load round-trip and deterministic re-execution.
    for _ in 0..2 {
        let program = liravm::bytecode::load(&bytecode).expect("bytecode should load");
        assert!(!program.code.is_empty());

        let state = Rc::new(RefCell::new(RecordedHostState::default()));
        let mut vm = VM::with_platform(program, Box::new(NoopPlatform));
        vm.set_fiber_mode(true);
        vm.set_capture_output(true);
        attach_host_fns(&mut vm, &state);

        let exit_code = vm
            .run()
            .expect("VM execution on NoopPlatform should succeed");
        assert_eq!(exit_code, 0);
        assert_eq!(
            vm.get_output(),
            &[
                "reactive_runs=2",
                "batch_runs=2",
                "final_count=5",
                "final_total=115",
            ]
        );

        let host = state.borrow();
        assert_eq!(
            host.records,
            vec![("counter".to_string(), 10), ("counter".to_string(), 30)]
        );
        assert_eq!(
            host.panels,
            vec![("Summary".to_string(), 15), ("Summary".to_string(), 35)]
        );
        assert_eq!(host.scale_calls, 2);
    }
}

#[derive(Default)]
struct CustomPlatformState {
    stdout_lines: Vec<String>,
    now_ms: i64,
    env: BTreeMap<String, String>,
}

struct CustomPlatform {
    state: Rc<RefCell<CustomPlatformState>>,
}

impl Platform for CustomPlatform {
    fn print(&mut self, text: &str) {
        self.state.borrow_mut().stdout_lines.push(text.to_string());
    }

    fn println(&mut self, text: &str) {
        self.state.borrow_mut().stdout_lines.push(text.to_string());
    }

    fn current_time_millis(&self) -> i64 {
        self.state.borrow().now_ms
    }

    fn env_get(&self, name: &str) -> Option<String> {
        self.state.borrow().env.get(name).cloned()
    }
}

#[test]
fn custom_platform_receives_console_clock_and_env_from_memory_loaded_program() {
    let fmt_helper_src = r#"
pub fn format_banner(mode: string, ts: int) -> string {
    return mode + "@" + ts
}
"#;

    let main_src = r#"
import util.fmt.{format_banner}

let raw_mode = env_get("EMBED_MODE")
let mode = if raw_mode == null { "missing" } else { "" + raw_mode }
let raw_absent = env_get("ABSENT_KEY")
let absent = if raw_absent == null { "none" } else { "" + raw_absent }
let ts = time_ms()
println(format_banner(mode, ts))
println("absent=" + absent)
"#;

    let loader = MemorySourceLoader::new().with_file(".\\app\\util\\fmt.li", fmt_helper_src);
    let bytecode = compile_with_loader("app/main.li", main_src, "stdlib", Box::new(loader))
        .expect("normalized virtual path import should compile");

    let mut env = BTreeMap::new();
    env.insert("EMBED_MODE".to_string(), "nostd-kernel".to_string());
    let platform_state = Rc::new(RefCell::new(CustomPlatformState {
        stdout_lines: Vec::new(),
        now_ms: 1_700_000_000_123,
        env,
    }));

    let mut vm = create_vm_with_platform(
        &bytecode,
        Box::new(CustomPlatform {
            state: Rc::clone(&platform_state),
        }),
    )
    .expect("create_vm_with_platform should load bytecode");
    vm.set_fiber_mode(true);
    // Keep `capture_output` false so `println` routes directly to `CustomPlatform::println`.
    vm.set_capture_output(false);

    assert_eq!(vm.run().expect("VM execution should succeed"), 0);
    assert_eq!(
        platform_state.borrow().stdout_lines,
        vec!["nostd-kernel@1700000000123", "absent=none"]
    );
}

struct TracingSourceLoader {
    files: BTreeMap<String, String>,
    fail_on_read: Option<String>,
    queries: Rc<RefCell<Vec<String>>>,
}

impl SourceLoader for TracingSourceLoader {
    fn exists(&self, path: &str) -> bool {
        self.queries.borrow_mut().push(format!("exists:{path}"));
        self.files.contains_key(path)
    }

    fn read_to_string(&self, path: &str) -> Result<String, String> {
        self.queries.borrow_mut().push(format!("read:{path}"));
        if self.fail_on_read.as_deref() == Some(path) {
            return Err("simulated transport error".to_string());
        }
        self.files
            .get(path)
            .cloned()
            .ok_or_else(|| format!("missing virtual path: {path}"))
    }
}

#[test]
fn custom_source_loader_and_negative_import_cases() {
    let queries = Rc::new(RefCell::new(Vec::new()));
    let mut files = BTreeMap::new();
    files.insert(
        "src/dep.li".to_string(),
        "pub fn double(n: int) -> int { return n * 2 }\n".to_string(),
    );

    let loader = TracingSourceLoader {
        files: files.clone(),
        fail_on_read: None,
        queries: Rc::clone(&queries),
    };
    let bytecode = compile_with_loader(
        "src/main.li",
        "import dep.{double}\nprintln(double(21))\n",
        "stdlib",
        Box::new(loader),
    )
    .expect("custom SourceLoader should compile");

    let program = liravm::bytecode::load(&bytecode).expect("load bytecode");
    let mut vm = VM::with_platform(program, Box::new(NoopPlatform));
    vm.set_fiber_mode(true);
    vm.set_capture_output(true);
    assert_eq!(vm.run().expect("VM run"), 0);
    assert_eq!(vm.get_output(), &["42"]);
    assert!(queries.borrow().iter().any(|q| q == "exists:src/dep.li"));
    assert!(queries.borrow().iter().any(|q| q == "read:src/dep.li"));

    // Read failure propagates with module name and underlying loader error.
    let failing_loader = TracingSourceLoader {
        files,
        fail_on_read: Some("src/dep.li".to_string()),
        queries: Rc::new(RefCell::new(Vec::new())),
    };
    let read_err = compile_with_loader(
        "src/main.li",
        "import dep\n",
        "stdlib",
        Box::new(failing_loader),
    )
    .expect_err("read failure must propagate");
    assert!(
        read_err.contains("Failed to read module dep")
            && read_err.contains("simulated transport error"),
        "unexpected read error: {read_err}"
    );

    // Circular import fails cleanly.
    let cycle_loader = MemorySourceLoader::new()
        .with_file("a.li", "import b\nfn fa() -> int { return 1 }\n")
        .with_file("b.li", "import a\nfn fb() -> int { return 2 }\n");
    let cycle_err = compile_with_loader(
        "main.li",
        "import a\nprintln(fa())\n",
        "stdlib",
        Box::new(cycle_loader),
    )
    .expect_err("circular import must fail");
    assert!(
        cycle_err.contains("Circular import detected"),
        "unexpected cycle error: {cycle_err}"
    );

    // Missing module fails cleanly.
    let missing_err = compile_with_loader(
        "main.li",
        "import nonexistent\n",
        "stdlib",
        Box::new(MemorySourceLoader::new()),
    )
    .expect_err("missing module must fail");
    assert!(
        missing_err.contains("Module not found: nonexistent"),
        "unexpected missing module error: {missing_err}"
    );

    // Selective import must NOT expose unselected extern fn.
    let host_loader = MemorySourceLoader::new().with_file(
        "host_api.li",
        r#"
pub extern "host.a" fn host_a() -> int
pub extern "host.b" fn host_b() -> int
"#,
    );
    let unselected_err = compile_with_loader(
        "main.li",
        "import host_api.{host_a}\nprintln(host_b())\n",
        "stdlib",
        Box::new(host_loader),
    )
    .expect_err("unselected extern fn must fail compilation");
    assert!(
        unselected_err.contains("host_b"),
        "expected error mentioning host_b, got: {unselected_err}"
    );
}

#[test]
fn check_and_analyze_with_loader_report_diagnostics_with_spans() {
    let loader = MemorySourceLoader::new().with_file(
        "app/types.li",
        "pub struct Point { x: int, y: int }\npub fn origin() -> Point { return Point { x: 0, y: 0 } }\n",
    );

    let valid_src = "import types.{Point, origin}\nlet p: Point = origin()\nlet x = p.x\n";
    check_with_loader("app/main.li", valid_src, "stdlib", Box::new(loader.clone()))
        .expect("valid source passes check_with_loader");

    let analysis =
        analyze_with_loader("app/main.li", valid_src, "stdlib", Box::new(loader.clone()))
            .expect("valid source analyzes cleanly");
    assert!(analysis.diagnostics.is_empty());
    let point_members = analysis
        .sema
        .type_members
        .get("Point")
        .expect("imported Point struct must appear in sema.type_members");
    assert!(point_members.fields.iter().any(|f| f.name == "x"));
    assert!(point_members.fields.iter().any(|f| f.name == "y"));

    // Type mismatch on line 3 against imported symbol's return type.
    let mismatch_src = "import types.{Point, origin}\nlet ok = 1\nlet bad: string = origin().x\n";
    assert!(check_with_loader(
        "app/main.li",
        mismatch_src,
        "stdlib",
        Box::new(loader.clone())
    )
    .is_err());
    let err_analysis = analyze_with_loader("app/main.li", mismatch_src, "stdlib", Box::new(loader))
        .expect("type error returns Analysis with diagnostics");
    assert_eq!(err_analysis.diagnostics.len(), 1);
    assert_eq!(err_analysis.diagnostics[0].line, 3);
    assert!(
        err_analysis.diagnostics[0]
            .message
            .contains("Type mismatch"),
        "unexpected diagnostic: {:?}",
        err_analysis.diagnostics[0]
    );
    assert!(!err_analysis.sema.expr_types.is_empty());
}

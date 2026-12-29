//! End-to-end integration tests for `std.reactive` primitives and
//! `@reactive` / `@state` compiler-assisted class dirty tracking (Issue #6).

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        let path = repo_root.join("target").join(format!(
            "tmp_reactive_test_{}_{}_{}",
            label,
            std::process::id(),
            id
        ));
        std::fs::create_dir_all(&path).expect("create temp test dir");
        Self { path }
    }

    fn write(&self, name: &str, content: &str) -> PathBuf {
        let file_path = self.path.join(name);
        if let Some(parent) = file_path.parent() {
            std::fs::create_dir_all(parent).expect("create parent dir");
        }
        std::fs::write(&file_path, content).expect("write temp file");
        file_path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn compile_and_run_in_repo(source: &str) -> Vec<String> {
    // Compile as if located in the workspace root so `ModuleLoader` locates `stdlib/`.
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let virtual_file = repo_root.join("reactive_inline_test.li");
    let bytecode = lirac::compile_with_imports(virtual_file.to_str().unwrap(), source)
        .unwrap_or_else(|e| panic!("compilation failed:\n{e}\n--- source ---\n{source}"));
    let (status, lines) = liravm::run_with_capture(&bytecode)
        .unwrap_or_else(|e| panic!("VM execution failed: {e}\n--- source ---\n{source}"));
    assert_eq!(status, 0, "expected clean VM exit code");
    lines
}

fn compile_and_run_temp_file(file: &PathBuf) -> Vec<String> {
    let source = std::fs::read_to_string(file).expect("read temp source");
    // Ensure stdlib is discoverable from the temp dir by using current_dir fallback (`stdlib`).
    let bytecode = lirac::compile_with_imports(file.to_str().unwrap(), &source)
        .unwrap_or_else(|e| panic!("compilation failed for {}:\n{e}", file.display()));
    let (status, lines) = liravm::run_with_capture(&bytecode)
        .unwrap_or_else(|e| panic!("VM execution failed for {}: {e}", file.display()));
    assert_eq!(status, 0, "expected clean VM exit code");
    lines
}

#[test]
fn signal_get_peek_set_update_subscribe_and_types() {
    let lines = compile_and_run_in_repo(
        r#"
import std.reactive.{signal}

let n = signal(10)
let s = signal("hello")
let b = signal(true)
let arr = signal([1, 2])

var n_log: [int] = []
let sub = n.subscribe(|v: int| {
    n_log.push(v)
})

println("peek:" + n.peek())
n.set(10) // no-op: equal int
n.update(|v: int| v + 5)
n.set(20)
sub.dispose()
n.set(99) // disposed: not logged

var s_runs = 0
let s_sub = s.subscribe(|_v: string| {
    s_runs += 1
})
s.set("hello") // no-op: equal string
s.set("world")
s_sub.dispose()

var b_runs = 0
let b_sub = b.subscribe(|_v: bool| {
    b_runs += 1
})
b.set(true) // no-op: equal bool
b.set(false)
b_sub.dispose()

var arr_runs = 0
let arr_sub = arr.subscribe(|_v: [int]| {
    arr_runs += 1
})
arr.set([1, 2, 3])
arr_sub.dispose()

println("n_log:" + n_log.len() + ":" + n_log[0] + "," + n_log[1] + "," + n_log[2])
println("n_final:" + n.peek())
println("s:" + s.peek() + ",runs=" + s_runs)
println("b:" + b.peek() + ",runs=" + b_runs)
println("arr:" + arr.peek().len() + ",runs=" + arr_runs)
"#,
    );

    assert_eq!(
        lines,
        vec![
            "peek:10",
            "n_log:3:10,15,20",
            "n_final:99",
            "s:world,runs=2",
            "b:false,runs=2",
            "arr:3,runs=2",
        ]
    );
}

#[test]
fn computed_lazy_memoized_chained_diamond_and_dynamic_cleanup() {
    let lines = compile_and_run_in_repo(
        r#"
import std.reactive.{signal, computed, effect, batch}

let a = signal(3)
var b_evals = 0
var c_evals = 0
var d_evals = 0

let b = computed(|| {
    b_evals += 1
    return a.get() * 2
})
let c = computed(|| {
    c_evals += 1
    return b.get() + 10
})
let d = computed(|| {
    d_evals += 1
    return b.get() + c.get()
})

// Lazy before first get
println("before:" + b_evals + "," + c_evals + "," + d_evals + "," + d.is_dirty())

// First read computes chain once
println("first:" + d.get() + "," + d.is_dirty())
// Second read hits cache
println("cached:" + d.get() + ",evals=" + b_evals + "," + c_evals + "," + d_evals)

// Update marks dirty lazily without eagerly evaluating
a.set(5)
println("dirty_after_set:" + b.is_dirty() + "," + c.is_dirty() + "," + d.is_dirty() + ",evals=" + d_evals)
println("recomputed:" + d.peek() + ",evals=" + b_evals + "," + c_evals + "," + d_evals)

// Dynamic branch cleanup in Computed
let flag = signal(true)
let left = signal(100)
let right = signal(200)
var dyn_evals = 0
let chosen = computed(|| {
    dyn_evals += 1
    if flag.get() {
        return left.get()
    }
    return right.get()
})
println("dyn1:" + chosen.get() + ",evals=" + dyn_evals)
right.set(201) // untracked branch -> stays clean!
println("dyn_clean_after_right:" + chosen.is_dirty())
flag.set(false)
println("dyn2:" + chosen.get() + ",evals=" + dyn_evals)
left.set(101) // old branch detached -> stays clean!
println("dyn_clean_after_left:" + chosen.is_dirty())

// Dispose stops further invalidation
chosen.dispose()
right.set(999)
println("dyn_after_dispose:" + chosen.get() + ",evals=" + dyn_evals)

// Diamond deduplication in batch
let p = signal(1)
let q = signal(2)
let left_d = computed(|| p.get() + 10)
let right_d = computed(|| q.get() + 20)
var eff_runs = 0
var eff_sum = 0
let e = effect(|| {
    eff_runs += 1
    eff_sum = left_d.get() + right_d.get()
})
batch(|| {
    p.set(5)
    q.set(6)
})
println("batch_diamond:" + eff_sum + ",runs=" + eff_runs)
e.dispose()
"#,
    );

    assert_eq!(
        lines,
        vec![
            "before:0,0,0,true",
            "first:22,false",
            "cached:22,evals=1,1,1",
            "dirty_after_set:true,true,true,evals=1",
            "recomputed:30,evals=2,2,2",
            "dyn1:100,evals=1",
            "dyn_clean_after_right:false",
            "dyn2:201,evals=2",
            "dyn_clean_after_left:false",
            "dyn_after_dispose:201,evals=2",
            "batch_diamond:41,runs=2",
        ]
    );
}

#[test]
fn effect_lifecycle_untrack_and_reentrancy_cycle_guard() {
    let lines = compile_and_run_in_repo(
        r#"
import std.reactive.{signal, effect, untrack}

// 1. Dispose & is_active
let s = signal(1)
var runs = 0
let e = effect(|| {
    let _ = s.get()
    runs += 1
})
println("active_before:" + e.is_active())
s.set(2)
e.dispose()
println("active_after:" + e.is_active())
s.set(3)
println("runs_after_dispose:" + runs)

// 2. untrack suspends tracking and restores outer observer
let a = signal(10)
let b = signal(20)
let c = signal(30)
var u_runs = 0
var u_sum = 0
let ue = effect(|| {
    u_runs += 1
    let av = a.get()
    let bv = untrack(|| b.get())
    let cv = c.get()
    u_sum = av + bv + cv
})
b.set(200) // untracked -> no rerun
c.set(300) // tracked (restored after untrack!) -> reruns with new b=200
println("untrack:" + u_sum + ",runs=" + u_runs)
ue.dispose()

// 3. Converging self-write converges cleanly
let conv = signal(0)
let ce = effect(|| {
    let cur = conv.get()
    if cur < 4 {
        conv.set(cur + 1)
    }
})
println("converged:" + conv.peek())
ce.dispose()

// 4. Infinite self-triggering cycle is halted cleanly by bounded flush depth
let loop_sig = signal(0)
var loop_runs = 0
let le = effect(|| {
    loop_runs += 1
    loop_sig.set(loop_sig.get() + 1)
})
le.dispose()
println("self_cycle_bounded:" + (loop_runs > 1 && loop_runs <= 105))

// 5. Mutual ping-pong cycle is halted cleanly and leaves runtime usable
let p1 = signal(0)
let p2 = signal(0)
var ping_runs = 0
let e1 = effect(|| {
    ping_runs += 1
    p2.set(p1.get() + 1)
})
let e2 = effect(|| {
    p1.set(p2.get() + 1)
})
e1.dispose()
e2.dispose()
println("mutual_cycle_bounded:" + (ping_runs > 1 && ping_runs <= 110))

// Runtime remains healthy after cycle guard triggers
let healthy = signal(1)
var h_val = 0
let he = effect(|| {
    h_val = healthy.get()
})
healthy.set(42)
he.dispose()
println("healthy_after_guard:" + h_val)
"#,
    );

    assert_eq!(
        lines,
        vec![
            "active_before:true",
            "active_after:false",
            "runs_after_dispose:2",
            "untrack:510,runs=2",
            "converged:4",
            "self_cycle_bounded:true",
            "mutual_cycle_bounded:true",
            "healthy_after_guard:42",
        ]
    );
}

#[test]
fn batch_nested_and_diamond_deduplication() {
    let lines = compile_and_run_in_repo(
        r#"
import std.reactive.{signal, computed, effect, batch}

let x = signal(1)
let y = signal(10)
let sum = computed(|| x.get() + y.get())
let prod = computed(|| x.get() * y.get())

var runs = 0
var snapshots: [string] = []
let eff = effect(|| {
    runs += 1
    snapshots.push("" + sum.get() + ":" + prod.get())
})

batch(|| {
    x.set(2)
    batch(|| {
        y.set(20)
        x.set(3)
    })
    // Inner batch exited, outer batch still active: must not have flushed yet
    println("inside_outer:" + runs)
    y.set(30)
})

eff.dispose()
println("after_outer:" + runs + ":" + snapshots[0] + "|" + snapshots[1])
"#,
    );

    assert_eq!(lines, vec!["inside_outer:1", "after_outer:2:11:10|33:90"]);
}

#[test]
fn reactive_and_state_class_fine_grained_methods_and_inheritance() {
    let lines = compile_and_run_in_repo(
        r#"
import std.reactive.{effect}

@reactive
class CounterState {
    pub var count: int
    pub var other: int
    pub var tag: string

    pub fn increment(self) {
        self.count += 1
    }

    pub fn reset(self) {
        self.count = 0
    }
}

class WeightedCounter extends CounterState {
    pub var weight: int

    pub fn add_weighted(self) {
        self.count += self.weight
    }

    pub override fn increment(self) {
        super.increment()
        self.weight += 1
    }
}

@state
pub class FlagState {
    pub var active: bool
}

let state = WeightedCounter { count: 0, other: 100, tag: "a", weight: 2 }
let flag = FlagState { active: false }

var count_runs = 0
var last_count = -1
let e_count = effect(|| {
    count_runs += 1
    last_count = state.count
})

var weight_runs = 0
var last_weight = -1
let e_weight = effect(|| {
    weight_runs += 1
    last_weight = state.weight
})

var flag_runs = 0
let e_flag = effect(|| {
    let _ = flag.active
    flag_runs += 1
})

// Mutating unrelated field `other` and `tag` does NOT trigger count or weight effects
state.other = 200
state.tag = "b"
println("after_unrelated:" + count_runs + "," + weight_runs)

// Same-value writes do NOT trigger spurious reruns
state.count = 0
state.count += 0
println("after_noop:" + count_runs)

// Direct compound assignment triggers count effect only
state.count += 3
println("after_compound:" + last_count + ",c=" + count_runs + ",w=" + weight_runs)

// Inherited + overridden method with super.increment() updates both count and weight
state.increment()
println("after_override_inc:" + last_count + "," + last_weight + ",c=" + count_runs + ",w=" + weight_runs)

// Subclass method updates inherited field
state.add_weighted()
println("after_weighted:" + last_count + ",c=" + count_runs + ",w=" + weight_runs)

// @state class field mutation
flag.active = false // no-op
flag.active = true
println("flag_runs:" + flag_runs)

// Optional chaining on reactive class tracks when non-null
let maybe: CounterState? = state
var opt_runs = 0
let e_opt = effect(|| {
    let _ = maybe?.count
    opt_runs += 1
})
state.reset()
println("opt_runs:" + opt_runs + ",reset_count=" + last_count)

e_count.dispose()
e_weight.dispose()
e_flag.dispose()
e_opt.dispose()
"#,
    );

    assert_eq!(
        lines,
        vec![
            "after_unrelated:1,1",
            "after_noop:1",
            "after_compound:3,c=2,w=1",
            "after_override_inc:4,3,c=3,w=2",
            "after_weighted:7,c=4,w=2",
            "flag_runs:2",
            "opt_runs:2,reset_count=0",
        ]
    );
}

#[test]
fn reactive_receiver_is_evaluated_only_once() {
    let lines = compile_and_run_in_repo(
        r#"
import std.reactive.{effect}

@reactive
class BoxState {
    pub var count: int
}

var box = BoxState { count: 1 }
var get_calls = 0

fn get_state() -> BoxState {
    get_calls += 1
    return box
}

var seen = 0
let eff = effect(|| {
    seen = get_state().count
})
println("after_read_calls:" + get_calls + ",seen=" + seen)

get_state().count = 10
println("after_assign_calls:" + get_calls + ",seen=" + seen)

get_state().count += 5
println("after_compound_calls:" + get_calls + ",seen=" + seen)

eff.dispose()
"#,
    );

    // 1 call during initial effect read
    // +1 call for `get_state().count = 10`, +1 call during effect re-run = 3
    // +1 call for `get_state().count += 5`, +1 call during effect re-run = 5
    assert_eq!(
        lines,
        vec![
            "after_read_calls:1,seen=1",
            "after_assign_calls:3,seen=10",
            "after_compound_calls:5,seen=15",
        ]
    );
}

#[test]
fn cross_module_reactive_class_and_selective_imports() {
    let dir = TempDir::new("cross_module");
    // state.li defines a @reactive class WITHOUT importing std.reactive
    dir.write(
        "state.li",
        r#"
@reactive
pub class SharedCounter {
    pub var count: int
    pub var title: string

    pub fn bump(self) {
        self.count += 1
    }
}
"#,
    );
    // app.li imports state AND selectively imports only `effect` from std.reactive
    let app_effect = dir.write(
        "app_effect.li",
        r#"
import state
import std.reactive.{effect}

let s = SharedCounter { count: 0, title: "ok" }
var runs = 0
var latest = -1
let e = effect(|| {
    runs += 1
    latest = s.count
})
s.title = "ignored"
s.count += 2
s.bump()
e.dispose()
println("cross:" + latest + ",runs=" + runs)
"#,
    );
    assert_eq!(
        compile_and_run_temp_file(&app_effect),
        vec!["cross:3,runs=3"]
    );

    // Selective import of `batch` + `effect` works cleanly
    let app_batch = dir.write(
        "app_batch.li",
        r#"
import state
import std.reactive.{effect, batch}

let s = SharedCounter { count: 0, title: "init" }
var runs = 0
let e = effect(|| {
    runs += 1
    let _ = s.count + len(s.title)
})
batch(|| {
    s.count = 10
    s.title = "updated"
})
e.dispose()
println("batch:" + s.count + ",runs=" + runs)
"#,
    );
    assert_eq!(
        compile_and_run_temp_file(&app_batch),
        vec!["batch:10,runs=2"]
    );

    // Selective import of `signal` includes `Effect` support so `.subscribe()` works
    let app_signal = dir.write(
        "app_signal.li",
        r#"
import std.reactive.{signal}

let n = signal(5)
var last = 0
let sub = n.subscribe(|v: int| {
    last = v
})
n.set(12)
sub.dispose()
n.set(99)
println("sig_only:" + last)
"#,
    );
    assert_eq!(compile_and_run_temp_file(&app_signal), vec!["sig_only:12"]);

    // Selective import must NOT expose unselected public functions
    let app_unselected = dir.write(
        "app_unselected.li",
        r#"
import std.reactive.{effect}
let c = computed(|| 1)
"#,
    );
    let unselected_src = std::fs::read_to_string(&app_unselected).unwrap();
    assert!(
        lirac::compile_with_imports(app_unselected.to_str().unwrap(), &unselected_src).is_err(),
        "unselected `computed` must not be imported by `import std.reactive.{{effect}}`"
    );
}

#[test]
fn standalone_reactive_class_without_std_reactive_has_zero_overhead() {
    let source = r#"
@reactive
class Standalone {
    pub var count: int

    pub fn bump(self) {
        self.count += 1
    }
}

let s = Standalone { count: 10 }
s.bump()
s.count = s.count + 5
println(s.count)
"#;
    let bytecode = lirac::compile(source).expect("standalone @reactive class should compile");
    let program = liravm::bytecode::load(&bytecode).expect("load bytecode");
    for constant in &program.constants {
        if let liravm::Value::String(text) = constant {
            assert_ne!(
                text.as_str(),
                "__reactive_id",
                "standalone @reactive class without std.reactive must not emit __reactive_id"
            );
        }
    }
    let (status, lines) = liravm::run_with_capture(&bytecode).expect("VM execution");
    assert_eq!(status, 0);
    assert_eq!(lines, vec!["16"]);
}

#[test]
fn reactive_version_and_on_reactive_dirty_listeners() {
    let lines = compile_and_run_in_repo(
        r#"
import std.reactive.{signal, computed, reactive_version, on_reactive_dirty, off_reactive_dirty}

@reactive
class Model {
    pub var a: int
    pub var b: string
}

class Plain {
    pub var x: int
}

let m = Model { a: 1, b: "x" }
let p = Plain { x: 1 }
let sig = signal(10)
let doubled = computed(|| sig.get() * 2)

var events: [string] = []
let lid = on_reactive_dirty(|_id: int, field: string| {
    if field == "" {
        events.push("<signal>")
    } else {
        events.push(field)
    }
})

let v0 = reactive_version()
// Plain class mutation does NOT affect reactive_version or dirty listeners
p.x = 99
// Computed read does NOT affect reactive_version
let _ = doubled.get()
// No-op writes do NOT affect reactive_version
m.a = 1
sig.set(10)
let v_unchanged = reactive_version()

// Real mutations increment version and trigger dirty listener
m.a = 2
m.b = "y"
sig.set(20)
let v_after = reactive_version()

off_reactive_dirty(lid)
m.a = 3
let v_final = reactive_version()

println("unchanged:" + (v_unchanged - v0))
println("after:" + (v_after - v0))
println("final:" + (v_final - v0))
println("events:" + events.len() + ":" + events[0] + "," + events[1] + "," + events[2])
"#,
    );

    assert_eq!(
        lines,
        vec!["unchanged:0", "after:3", "final:4", "events:3:a,b,<signal>",]
    );
}

#[test]
fn reactive_bytecode_round_trip_load_and_execute() {
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let example = repo_root.join("examples").join("reactive_state.li");
    let source = std::fs::read_to_string(&example).expect("read reactive_state.li");
    let bytecode = lirac::compile_with_imports(example.to_str().unwrap(), &source)
        .expect("compile reactive_state.li");

    // Round-trip: load compiled bytecode and verify valid header/code/constants,
    // then execute twice to confirm deterministic semantics.
    let loaded = liravm::bytecode::load(&bytecode).expect("load compiled bytecode");
    assert!(!loaded.code.is_empty());
    assert!(!loaded.constants.is_empty());

    let (status1, lines1) = liravm::run_with_capture(&bytecode).expect("first VM run");
    let (status2, lines2) = liravm::run_with_capture(&bytecode).expect("second VM run");
    assert_eq!(status1, 0);
    assert_eq!(status2, 0);
    assert_eq!(lines1, lines2);
    assert_eq!(
        lines1,
        vec![
            "lazy_before:0,0,true",
            "diamond_init:27,runs=1,evals=1,1",
            "diamond_after:38,runs=2,evals=2,2",
            "noop_runs:2",
            "dynamic:R3,runs=3",
            "batch_untrack:30,runs=2",
            "reactive_class:count=7,runs=4,ver_delta=4",
            "dirty_count:4,label,count,count,ready",
        ]
    );
}

#[test]
fn negative_diagnostics_for_invalid_reactive_and_state_attributes() {
    let parse_cases: &[(&str, &str, &str)] = &[
        (
            r#"@reactive("arg") class Bad { count: int }"#,
            "1:1:",
            "does not accept arguments",
        ),
        (
            r#"@state("arg") class Bad { count: int }"#,
            "1:1:",
            "does not accept arguments",
        ),
        (
            r#"@reactive() class Bad { count: int }"#,
            "1:1:",
            "does not accept arguments",
        ),
        (
            "@reactive fn foo() {}",
            "1:1:",
            "can only be applied to class declarations",
        ),
        (
            "@state struct S { x: int }",
            "1:1:",
            "can only be applied to class declarations",
        ),
        (
            "@reactive enum E { A }",
            "1:1:",
            "can only be applied to class declarations",
        ),
        (
            "@reactive interface I { fn ping(self) }",
            "1:1:",
            "can only be applied to class declarations",
        ),
        (
            "@state trait T { fn ping(self) }",
            "1:1:",
            "can only be applied to class declarations",
        ),
        (
            "@reactive extern fn ext()",
            "1:1:",
            "can only be applied to class declarations",
        ),
        (
            "@reactive @reactive class Dup { count: int }",
            "1:11:",
            "Duplicate '@reactive'",
        ),
        (
            "@reactive @state class DupAlias { count: int }",
            "1:11:",
            "Duplicate '@state'",
        ),
        (
            "pub @reactive class BadOrder { count: int }",
            "1:5:",
            "Attributes must appear before 'pub'",
        ),
    ];

    for &(source, expected_span, expected_msg) in parse_cases {
        let err =
            lirac::compile(source).expect_err(&format!("expected compile error for `{source}`"));
        assert!(
            err.contains(expected_span) && err.contains(expected_msg),
            "source `{source}` gave unexpected error: {err} (expected `{expected_span}` and `{expected_msg}`)"
        );
    }

    // Reserved field name on a reactive class is rejected by the checker
    let reserved_err = lirac::compile(
        r#"
@reactive
class BadField {
    pub var __reactive_id: int
}
"#,
    )
    .expect_err("declaring __reactive_id on a @reactive class must fail");
    assert!(
        reserved_err.contains("__reactive_id") && reserved_err.contains("reserved"),
        "expected reserved __reactive_id diagnostic, got: {reserved_err}"
    );

    // Neighboring valid constructs are not spuriously rejected
    let valid = r#"
@reactive
pub class GoodReactive {
    pub var count: int
}

@state
class GoodState {
    pub var name: string
}

class PlainNeighbor {
    pub var value: int
}

struct PlainStruct {
    x: int
}

fn plain_fn(cb: fn()) {
    cb()
}
"#;
    lirac::check(valid)
        .expect("neighboring valid reactive and plain constructs must check cleanly");
}

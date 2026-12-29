//! End-to-end compiled `.li` cycle-collection tests covering `@reactive` state
//! <-> `Effect` closures, classes, closures, interfaces, JSON values, and
//! `VM::collect_garbage`.

#![cfg(feature = "std")]

use std::path::PathBuf;

fn compile_in_repo(source: &str) -> Vec<u8> {
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let virtual_file = repo_root.join("cycle_gc_e2e_inline.li");
    lirac::compile_with_imports(virtual_file.to_str().unwrap(), source)
        .unwrap_or_else(|e| panic!("compilation failed:\n{e}\n--- source ---\n{source}"))
}

#[test]
fn compiled_reactive_state_and_effect_cycles_survive_and_reclaim_on_collect() {
    let bytecode = compile_in_repo(
        r#"
import std.reactive.{effect}

@reactive
class Counter {
    pub var count: int
}

fn churn_undisposed_reactive(n: int) -> int {
    var acc = 0
    var i = 0
    while i < n {
        let state = Counter { count: i }
        let seen = [0]
        // Intentional undisposed effect creating a state <-> effect closure cycle.
        let _eff = effect(|| {
            seen[0] = state.count
        })
        state.count = i + 1
        acc += seen[0]
        if i % 25 == 0 {
            collect()
        }
        i += 1
    }
    collect()
    return acc
}

// Live reactive state must keep working across garbage collection passes.
let live = Counter { count: 10 }
var live_seen = 0
var live_runs = 0
let live_eff = effect(|| {
    live_runs += 1
    live_seen = live.count
})

let total = churn_undisposed_reactive(100)
live.count = 42
collect()
live.count = 99
live_eff.dispose()

println("total=" + total)
println("live=" + live_seen + ",runs=" + live_runs)
"#,
    );

    let mut vm = liravm::create_vm(&bytecode).expect("load bytecode");
    vm.set_fiber_mode(true);
    vm.set_capture_output(true);
    assert_eq!(vm.run().expect("run succeeds"), 0);
    vm.collect_garbage();

    // sum_{i=0..100} (i + 1) = 100 * 101 / 2 = 5050
    assert_eq!(vm.get_output(), &["total=5050", "live=99,runs=3"]);
}

#[test]
fn compiled_closure_interface_object_and_json_cycles_execute_and_collect() {
    let bytecode = compile_in_repo(
        r#"
interface Greeter {
    fn greet(self) -> int
}

class Node {
    pub var value: int
    pub var next: Node?

    pub fn greet(self) -> int {
        return self.value
    }
}

fn make_and_drop_cycles(seed: int) -> int {
    // 1. Self-referential object
    let node = Node { value: seed, next: null }
    node.next = node

    // 2. Closure <-> Array cycle
    var arr: [any] = [seed]
    let reader = || {
        return len(arr)
    }
    push(arr, reader)

    // 3. Interface wrapping object
    let g: Greeter = node
    let v = g.greet()

    // 4. JSON parsed object
    let parsed = json_parse("{\"k\": [1, 2, 3]}")
    let _s = json_stringify(parsed)

    return v + reader()
}

var sum = 0
var i = 0
while i < 200 {
    sum += make_and_drop_cycles(i)
    if i % 50 == 0 {
        collect()
    }
    i += 1
}
collect()
println("sum=" + sum)
"#,
    );

    let mut vm = liravm::create_vm(&bytecode).expect("load bytecode");
    vm.set_fiber_mode(true);
    vm.set_capture_output(true);
    assert_eq!(vm.run().expect("run succeeds"), 0);
    vm.collect_garbage();

    // Each iteration returns i + 2; sum_{i=0..200} (i + 2) = 199*200/2 + 400 = 20300
    assert_eq!(vm.get_output(), &["sum=20300"]);
}

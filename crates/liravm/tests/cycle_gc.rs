//! Integration tests for the VM cycle garbage collector, focusing on the
//! zero-`unsafe` `#![no_std]` + `alloc` trial-deletion collector (`--no-default-features`)
//! while also verifying behavioral parity under default (`feature = "std"`).

use lira_core::bytecode::DebugInfo;
use lira_core::opcode::Opcode;
use liravm::bytecode::Program;
use liravm::heap::{Gc, GcCell};
use liravm::{Value, VM};
use std::rc::Rc;

struct BytecodeBuilder {
    constants: Vec<Value>,
    code: Vec<u8>,
    debug_info: DebugInfo,
}

impl BytecodeBuilder {
    fn new() -> Self {
        Self {
            constants: Vec::new(),
            code: Vec::new(),
            debug_info: DebugInfo::new(),
        }
    }

    fn pos(&self) -> usize {
        self.code.len()
    }

    fn const_int(&mut self, n: i64) -> u16 {
        let idx = self.constants.len() as u16;
        self.constants.push(Value::Int(n));
        idx
    }

    fn const_str(&mut self, s: &str) -> u16 {
        let idx = self.constants.len() as u16;
        self.constants.push(Value::String(Rc::new(s.to_string())));
        idx
    }

    fn const_null(&mut self) -> u16 {
        let idx = self.constants.len() as u16;
        self.constants.push(Value::Null);
        idx
    }

    fn emit(&mut self, op: Opcode) {
        self.code.push(op as u8);
    }

    fn emit_u8(&mut self, v: u8) {
        self.code.push(v);
    }

    fn emit_u16(&mut self, v: u16) {
        self.code.extend_from_slice(&v.to_le_bytes());
    }

    fn emit_u32(&mut self, v: u32) {
        self.code.extend_from_slice(&v.to_le_bytes());
    }

    fn emit_load_const(&mut self, idx: u16) {
        self.emit(Opcode::LoadConst);
        self.emit_u16(idx);
    }

    fn emit_load_local(&mut self, slot: u16) {
        self.emit(Opcode::LoadLocal);
        self.emit_u16(slot);
    }

    fn emit_store_local(&mut self, slot: u16) {
        self.emit(Opcode::StoreLocal);
        self.emit_u16(slot);
    }

    fn emit_get_field(&mut self, field_const: u16) {
        self.emit(Opcode::GetField);
        self.emit_u16(field_const);
    }

    fn emit_set_field(&mut self, field_const: u16) {
        self.emit(Opcode::SetField);
        self.emit_u16(field_const);
    }

    fn emit_make_closure(&mut self, code_offset: u32, capture_count: u8) {
        self.emit(Opcode::MakeClosure);
        self.emit_u32(code_offset);
        self.emit_u8(capture_count);
    }

    fn emit_load_capture(&mut self, idx: u8) {
        self.emit(Opcode::LoadCapture);
        self.emit_u8(idx);
    }

    fn emit_call(&mut self, arg_count: u8) {
        self.emit(Opcode::Call);
        self.emit_u8(arg_count);
    }

    fn emit_call_host(&mut self, sym_const: u16, arg_count: u8) {
        self.emit(Opcode::CallHost);
        self.emit_u16(sym_const);
        self.emit_u8(arg_count);
    }

    fn emit_syscall(&mut self, num: u8) {
        self.emit(Opcode::Syscall);
        self.emit_u8(num);
    }

    fn emit_jump_placeholder(&mut self, op: Opcode) -> usize {
        self.emit(op);
        let patch_pos = self.code.len();
        self.code.extend_from_slice(&0i32.to_le_bytes());
        patch_pos
    }

    fn patch_jump(&mut self, patch_pos: usize, target: usize) {
        let rel = (target as i64) - ((patch_pos + 4) as i64);
        let bytes = i32::try_from(rel)
            .expect("jump offset fits in i32")
            .to_le_bytes();
        self.code[patch_pos..patch_pos + 4].copy_from_slice(&bytes);
    }

    fn add_global_symbol(&mut self, slot: u16, name: &str) {
        self.debug_info
            .add_local_symbol(slot, name.to_string(), 0, 0);
    }

    fn add_function_symbol(&mut self, offset: u32, name: &str) {
        self.debug_info
            .add_function_symbol(offset, name.to_string());
    }

    fn build(self) -> Program {
        Program {
            constants: self.constants,
            code: self.code,
            entry_point: 0,
            functions: Vec::new(),
            debug_info: self.debug_info,
            source_file: None,
        }
    }
}

/// 1. Self-referential `Object` cycle (`obj.self = obj`) is reclaimed to 0 live
///    containers on collection.
#[test]
fn self_referential_object_cycle_is_reclaimed() {
    let mut b = BytecodeBuilder::new();
    let k_self = b.const_str("self");

    // obj = {}; obj.self = obj; (stack left empty -> unreachable cycle)
    b.emit(Opcode::NewObject);
    b.emit(Opcode::Dup);
    b.emit_set_field(k_self);
    b.emit(Opcode::Halt);

    let mut vm = VM::new(b.build());
    assert_eq!(vm.run().expect("run succeeds"), 0);

    #[cfg(not(feature = "std"))]
    {
        // Before collection, plain Rc cannot free the self-cycle.
        assert_eq!(vm.gc_live_containers(), 1);
        let stats = vm.collect_garbage();
        assert_eq!(stats.tracked_before, 1);
        assert_eq!(stats.live_after, 0);
        assert_eq!(stats.cycles_broken, 1);
        assert_eq!(vm.gc_live_containers(), 0);
    }

    #[cfg(feature = "std")]
    {
        vm.collect_garbage();
    }
}

/// 1b. Self-referential `Object` cycle reclaimed directly inside bytecode via
///     `Opcode::Collect`.
#[test]
fn self_referential_object_reclaimed_by_collect_opcode() {
    let mut b = BytecodeBuilder::new();
    let k_self = b.const_str("self");

    b.emit(Opcode::NewObject);
    b.emit(Opcode::Dup);
    b.emit_set_field(k_self);
    b.emit(Opcode::Collect);
    b.emit(Opcode::Pop);
    b.emit(Opcode::Halt);

    let mut vm = VM::new(b.build());
    assert_eq!(vm.run().expect("run succeeds"), 0);

    #[cfg(not(feature = "std"))]
    assert_eq!(
        vm.gc_live_containers(),
        0,
        "Opcode::Collect must reclaim the self-referential object during execution"
    );
}

/// 2. Mutual 2-node and 3-node `Array` / `Object` / `Tuple` cycles
///    (`a -> b -> a` and `a -> b -> c -> a`) are reclaimed to 0 live containers.
#[test]
fn mutual_two_and_three_node_cycles_are_reclaimed() {
    let mut b = BytecodeBuilder::new();
    let c0 = b.const_int(0);
    let c1 = b.const_int(1);
    let k_next = b.const_str("next");
    let c_null = b.const_null();

    // 2-node mutual Array cycle: a = [], b = []; a.push(b); b.push(a)
    b.emit_load_const(c0);
    b.emit(Opcode::NewArray);
    b.emit_store_local(0); // local 0 = a
    b.emit_load_const(c0);
    b.emit(Opcode::NewArray);
    b.emit_store_local(1); // local 1 = b

    b.emit_load_local(0);
    b.emit_load_local(1);
    b.emit(Opcode::ArrayPush); // a.push(b)
    b.emit_load_local(1);
    b.emit_load_local(0);
    b.emit(Opcode::ArrayPush); // b.push(a)

    // 3-node mixed cycle: o1 (Object) -> arr (Array) -> tup (Tuple) -> o1
    b.emit(Opcode::NewObject);
    b.emit_store_local(2); // local 2 = o1
    b.emit_load_const(c0);
    b.emit(Opcode::NewArray);
    b.emit_store_local(3); // local 3 = arr
    b.emit_load_const(c1);
    b.emit(Opcode::NewTuple);
    b.emit_store_local(4); // local 4 = tup

    // tup[0] = o1
    b.emit_load_local(4);
    b.emit_load_const(c0);
    b.emit_load_local(2);
    b.emit(Opcode::TupleSet);
    // arr.push(tup)
    b.emit_load_local(3);
    b.emit_load_local(4);
    b.emit(Opcode::ArrayPush);
    // o1.next = arr
    b.emit_load_local(2);
    b.emit_load_local(3);
    b.emit_set_field(k_next);

    // Clear all 5 locals so both cycles become unreachable.
    for slot in 0..5u16 {
        b.emit_load_const(c_null);
        b.emit_store_local(slot);
    }
    b.emit(Opcode::Halt);

    let mut vm = VM::new(b.build());
    assert_eq!(vm.run().expect("run succeeds"), 0);

    #[cfg(not(feature = "std"))]
    {
        assert_eq!(vm.gc_live_containers(), 5);
        let stats = vm.collect_garbage();
        assert_eq!(stats.live_after, 0);
        assert_eq!(stats.cycles_broken, 5);
        assert_eq!(vm.gc_live_containers(), 0);
    }

    #[cfg(feature = "std")]
    {
        vm.collect_garbage();
    }
}

/// 3. Mixed `Closure <-> Array` cycle (`arr[0] = closure_capturing(arr)`) is
///    reclaimed to 0 live containers.
#[test]
fn closure_array_cycle_is_reclaimed() {
    let mut b = BytecodeBuilder::new();
    let c0 = b.const_int(0);
    let c1 = b.const_int(1);
    let c_null = b.const_null();

    let jump_main = b.emit_jump_placeholder(Opcode::Jump);

    // Closure body: returns captured array length
    let closure_offset = b.pos() as u32;
    b.emit_load_capture(0);
    b.emit(Opcode::ArrayLen);
    b.emit(Opcode::Return);

    let main_pos = b.pos();
    b.patch_jump(jump_main, main_pos);

    // local 0 = Array(1)
    b.emit_load_const(c1);
    b.emit(Opcode::NewArray);
    b.emit_store_local(0);

    // local 1 = closure capturing local 0
    b.emit_load_local(0);
    b.emit_make_closure(closure_offset, 1);
    b.emit_store_local(1);

    // arr[0] = closure  (cycle: arr -> closure -> arr)
    b.emit_load_local(0);
    b.emit_load_const(c0);
    b.emit_load_local(1);
    b.emit(Opcode::ArraySet);

    // Verify closure works while live
    b.emit_load_local(1);
    b.emit_call(0);
    b.emit(Opcode::Println);

    // Drop all VM references to both arr and closure
    b.emit_load_const(c_null);
    b.emit_store_local(0);
    b.emit_load_const(c_null);
    b.emit_store_local(1);
    b.emit(Opcode::Halt);

    let mut vm = VM::new(b.build());
    vm.set_capture_output(true);
    assert_eq!(vm.run().expect("run succeeds"), 0);
    assert_eq!(vm.get_output(), &["1"]);

    #[cfg(not(feature = "std"))]
    {
        assert_eq!(vm.gc_live_containers(), 2);
        let stats = vm.collect_garbage();
        assert_eq!(stats.live_after, 0);
        assert_eq!(stats.cycles_broken, 1);
        assert_eq!(vm.gc_live_containers(), 0);
    }

    #[cfg(feature = "std")]
    {
        vm.collect_garbage();
    }
}

/// 4. Mixed `Interface <-> Object` cycle (`obj.iface = interface_wrapping(obj)`,
///    including both receiver and closure method witness edges) is reclaimed to 0.
#[test]
fn interface_object_cycle_is_reclaimed() {
    let mut b = BytecodeBuilder::new();
    let k_iface = b.const_str("iface");
    let k_run = b.const_str("run");
    let c_null = b.const_null();

    let jump_main = b.emit_jump_placeholder(Opcode::Jump);

    // Method witness closure body: captures obj and returns 7
    let method_offset = b.pos() as u32;
    let c7 = b.const_int(7);
    b.emit_load_capture(0);
    b.emit(Opcode::Pop);
    b.emit_load_const(c7);
    b.emit(Opcode::Return);

    let main_pos = b.pos();
    b.patch_jump(jump_main, main_pos);

    // local 0 = obj = {}
    b.emit(Opcode::NewObject);
    b.emit_store_local(0);

    // obj.run = closure capturing obj
    b.emit_load_local(0);
    b.emit_load_local(0);
    b.emit_make_closure(method_offset, 1);
    b.emit_set_field(k_run);

    // iface = InterfaceBox(obj, methods: { run: kind 0 (from receiver field) })
    b.emit_load_local(0);
    b.emit(Opcode::InterfaceBox);
    b.emit_u8(0); // flags = 0 (no receiver copy)
    b.emit_u8(1); // method_count = 1
    b.emit_u16(k_run);
    b.emit_u8(0); // kind = 0 (witness from receiver field)
    b.emit_store_local(1);

    // obj.iface = iface  (obj -> iface -> {receiver: obj, run: closure -> obj})
    b.emit_load_local(0);
    b.emit_load_local(1);
    b.emit_set_field(k_iface);

    // Drop VM roots
    b.emit_load_const(c_null);
    b.emit_store_local(0);
    b.emit_load_const(c_null);
    b.emit_store_local(1);
    b.emit(Opcode::Halt);

    let mut vm = VM::new(b.build());
    assert_eq!(vm.run().expect("run succeeds"), 0);

    #[cfg(not(feature = "std"))]
    {
        // obj + closure + iface = 3 live containers before collection
        assert_eq!(vm.gc_live_containers(), 3);
        let stats = vm.collect_garbage();
        assert_eq!(stats.live_after, 0);
        assert_eq!(stats.cycles_broken, 1);
        assert_eq!(vm.gc_live_containers(), 0);
    }

    #[cfg(feature = "std")]
    {
        vm.collect_garbage();
    }
}

/// 5. External host root safety: host Rust code holds a `Value::Closure` (and a
///    `Value::Object`) involved in a cycle after the VM drops its own locals;
///    `collect()` MUST NOT clear or corrupt ANY node reachable from those
///    host-held roots, while reclaiming an unreachable sibling cycle. Invoking
///    the host-held closure via `VM::call_closure` after `collect()` succeeds.
#[test]
fn external_host_roots_survive_collection_and_remain_invocable() {
    let mut b = BytecodeBuilder::new();
    let c0 = b.const_int(0);
    let c1 = b.const_int(1);
    let c2 = b.const_int(2);
    let c41 = b.const_int(41);
    let c_null = b.const_null();
    let k_self = b.const_str("self");
    let k_val = b.const_str("val");
    let sym_capture = b.const_str("host.capture");

    let jump_main = b.emit_jump_placeholder(Opcode::Jump);

    // Closure body: reads cell[1], increments it by 1, writes it back, returns new value.
    // Captures: [0] = cell (an Array whose [0] is this closure and [1] is counter int).
    let closure_offset = b.pos() as u32;
    // val = cell[1] + 1
    b.emit_load_capture(0);
    b.emit_load_const(c1);
    b.emit(Opcode::ArrayGet);
    b.emit_load_const(c1);
    b.emit(Opcode::IAdd);
    b.emit_store_local(0); // local 0 = new_val
                           // cell[1] = new_val
    b.emit_load_capture(0);
    b.emit_load_const(c1);
    b.emit_load_local(0);
    b.emit(Opcode::ArraySet);
    // return new_val
    b.emit_load_local(0);
    b.emit(Opcode::Return);

    let main_pos = b.pos();
    b.patch_jump(jump_main, main_pos);

    // Build cyclic closure <-> cell: cell = [closure, 41]
    b.emit_load_const(c2);
    b.emit(Opcode::NewArray);
    b.emit_store_local(0); // local 0 = cell
    b.emit_load_local(0);
    b.emit_load_const(c1);
    b.emit_load_const(c41);
    b.emit(Opcode::ArraySet);
    b.emit_load_local(0);
    b.emit_make_closure(closure_offset, 1);
    b.emit_store_local(1); // local 1 = closure
    b.emit_load_local(0);
    b.emit_load_const(c0);
    b.emit_load_local(1);
    b.emit(Opcode::ArraySet);

    // Build host-held cyclic object: host_obj = { self: host_obj, val: 99 }
    let c99 = b.const_int(99);
    b.emit(Opcode::NewObject);
    b.emit_store_local(2);
    b.emit_load_local(2);
    b.emit_load_local(2);
    b.emit_set_field(k_self);
    b.emit_load_local(2);
    b.emit_load_const(c99);
    b.emit_set_field(k_val);

    // Hand BOTH closure and host_obj to Rust host code via CallHost
    b.emit_load_local(1);
    b.emit_load_local(2);
    b.emit_call_host(sym_capture, 2);
    b.emit(Opcode::Pop);

    // Drop ALL VM references to cell, closure, and host_obj
    for slot in 0..3u16 {
        b.emit_load_const(c_null);
        b.emit_store_local(slot);
    }

    // Also create an unreachable sibling self-cycle that MUST be reclaimed
    b.emit(Opcode::NewObject);
    b.emit(Opcode::Dup);
    b.emit_set_field(k_self);

    // Run Opcode::Collect right inside bytecode while host holds the roots!
    b.emit(Opcode::Collect);
    b.emit(Opcode::Pop);
    b.emit(Opcode::Halt);

    let host_closure: Rc<std::cell::RefCell<Option<Value>>> =
        Rc::new(std::cell::RefCell::new(None));
    let host_object: Rc<std::cell::RefCell<Option<Value>>> = Rc::new(std::cell::RefCell::new(None));
    let hc = Rc::clone(&host_closure);
    let ho = Rc::clone(&host_object);

    let mut vm = VM::new(b.build());
    vm.register_host_fn("host.capture", move |_vm, args| {
        *hc.borrow_mut() = Some(args[0].clone());
        *ho.borrow_mut() = Some(args[1].clone());
        Ok(Value::Null)
    });

    assert_eq!(vm.run().expect("run succeeds"), 0);

    // Trigger another explicit collection from host while holding the roots.
    let stats_while_held = vm.collect_garbage();
    #[cfg(not(feature = "std"))]
    {
        // Only the 3 host-reachable containers remain: cell, closure, host_obj.
        // The dead sibling was already reclaimed by Opcode::Collect.
        assert_eq!(stats_while_held.cycles_broken, 0);
        assert_eq!(stats_while_held.live_after, 3);
        assert_eq!(vm.gc_live_containers(), 3);
    }
    #[cfg(feature = "std")]
    let _ = stats_while_held;

    // Verify the host-held Object is completely intact (self-edge + val intact).
    {
        let obj_val = host_object.borrow().clone().expect("host object captured");
        let Value::Object(map) = obj_val else {
            panic!("expected Value::Object");
        };
        let fields = map.borrow();
        assert!(matches!(fields.get("val"), Some(Value::Int(99))));
        assert!(matches!(fields.get("self"), Some(Value::Object(_))));
    }

    // Verify the host-held Closure is completely intact AND invocable after GC!
    let closure_val = host_closure
        .borrow()
        .clone()
        .expect("host closure captured");
    let r1 = vm
        .call_closure(closure_val.clone(), &[])
        .expect("first invocation after collect succeeds");
    assert!(matches!(r1, Value::Int(42)), "expected 42, got {r1:?}");
    let r2 = vm
        .call_closure(closure_val, &[])
        .expect("second invocation after collect succeeds");
    assert!(matches!(r2, Value::Int(43)), "expected 43, got {r2:?}");

    // Now drop all external host roots (and unregister host callback holding closures).
    *host_closure.borrow_mut() = None;
    *host_object.borrow_mut() = None;
    vm.unregister_host_fn("host.capture");

    let stats_after_drop = vm.collect_garbage();
    #[cfg(not(feature = "std"))]
    {
        assert_eq!(stats_after_drop.live_after, 0);
        assert_eq!(stats_after_drop.cycles_broken, 2);
        assert_eq!(vm.gc_live_containers(), 0);
    }
    #[cfg(feature = "std")]
    let _ = stats_after_drop;
}

/// 6. Live VM root preservation across locals and parked fibers:
///    a parked child fiber holds a cyclic object in its local while the main
///    fiber creates an unreachable sibling cycle and calls `Opcode::Collect`.
///    The sibling is reclaimed while BOTH the main local cycle and the parked
///    fiber's cycle survive intact!
#[test]
fn live_vm_roots_in_locals_and_parked_fiber_survive_while_sibling_reclaimed() {
    let mut b = BytecodeBuilder::new();
    let c0 = b.const_int(0);
    let c1 = b.const_int(1);
    let c77 = b.const_int(77);
    let c88 = b.const_int(88);
    let k_self = b.const_str("self");
    let k_tag = b.const_str("tag");

    let jump_main = b.emit_jump_placeholder(Opcode::Jump);

    // Child fiber(ch): creates cyclic obj { self: obj, tag: 77 }, blocks on
    // ChanRecv(ch) so it is parked while main runs Opcode::Collect, then reads
    // obj.self.tag and prints it!
    let child_offset = b.pos() as u32;
    // local 0 = ch (arg 0)
    // local 1 = child_obj = { self: child_obj, tag: 77 }
    b.emit(Opcode::NewObject);
    b.emit_store_local(1);
    b.emit_load_local(1);
    b.emit_load_local(1);
    b.emit_set_field(k_self);
    b.emit_load_local(1);
    b.emit_load_const(c77);
    b.emit_set_field(k_tag);

    // Block on ch until main collects and signals us
    b.emit_load_local(0);
    b.emit(Opcode::ChanRecv);
    b.emit(Opcode::Pop); // ok
    b.emit(Opcode::Pop); // signal value

    // Read child_obj.self.tag and print it
    b.emit_load_local(1);
    b.emit_get_field(k_self);
    b.emit_get_field(k_tag);
    b.emit(Opcode::Println);
    b.emit(Opcode::Return);

    let main_pos = b.pos();
    b.patch_jump(jump_main, main_pos);

    // local 0 = ch = ChanNew(0)
    b.emit_load_const(c0);
    b.emit(Opcode::ChanNew);
    b.emit_store_local(0);

    // Spawn child(ch)
    b.emit_load_local(0);
    b.emit(Opcode::Spawn);
    b.emit_u32(child_offset);
    b.emit_u8(1);
    b.emit(Opcode::Pop);

    // Yield so child runs and parks on ChanRecv with its cyclic local
    b.emit(Opcode::Yield);

    // local 1 = live_main_obj = { self: live_main_obj, tag: 88 }
    b.emit(Opcode::NewObject);
    b.emit_store_local(1);
    b.emit_load_local(1);
    b.emit_load_local(1);
    b.emit_set_field(k_self);
    b.emit_load_local(1);
    b.emit_load_const(c88);
    b.emit_set_field(k_tag);

    // Unreachable sibling cycle (left off stack/locals)
    b.emit(Opcode::NewObject);
    b.emit(Opcode::Dup);
    b.emit_set_field(k_self);

    // Collect while child fiber is parked with its cyclic local AND main holds live_main_obj
    b.emit(Opcode::Collect);
    b.emit(Opcode::Pop);

    // Wake child fiber
    b.emit_load_local(0);
    b.emit_load_const(c1);
    b.emit(Opcode::ChanSend);

    // Verify main's live cyclic object survived intact
    b.emit_load_local(1);
    b.emit_get_field(k_self);
    b.emit_get_field(k_tag);
    b.emit(Opcode::Println);

    // Return so scheduler finishes child fiber
    b.emit_load_const(c0);
    b.emit(Opcode::Return);

    let mut vm = VM::new(b.build());
    vm.set_fiber_mode(true);
    vm.set_capture_output(true);
    assert_eq!(vm.run().expect("fiber run succeeds"), 0);

    let mut output = vm.get_output().to_vec();
    output.sort();
    assert_eq!(output, vec!["77", "88"]);

    #[cfg(not(feature = "std"))]
    {
        // Main's local 1 is still alive in main's restored locals, and child's
        // finished fiber frame cleared its locals only if dropped — verify
        // live count is at most 2 (definitely NOT 3, since dead sibling died).
        let live = vm.gc_live_containers();
        assert!(
            live <= 2,
            "unreachable sibling must have been reclaimed (live={live})"
        );
    }
}

/// 7. Auto-collection at `AUTO_COLLECT_INTERVAL`: a loop allocating >100,000
///    cyclic container pairs WITHOUT ever calling `Opcode::Collect` keeps the
///    live container count bounded rather than growing linearly.
#[test]
fn auto_collection_keeps_cyclic_loop_bounded() {
    // Each iteration allocates 2 arrays forming a mutual cycle (a -> b -> a).
    // 55,000 iterations = 110,000 allocations > AUTO_COLLECT_INTERVAL (100,000),
    // so auto-collection must fire at least once during the loop.
    let iters = (VM::AUTO_COLLECT_INTERVAL / 2 + 5_000) as i64;

    let mut b = BytecodeBuilder::new();
    let c_iters = b.const_int(iters);
    let c0 = b.const_int(0);
    let c1 = b.const_int(1);
    let c_null = b.const_null();

    // local 0 = counter = iters
    b.emit_load_const(c_iters);
    b.emit_store_local(0);

    let loop_top = b.pos();
    b.emit_load_local(0);
    let exit_jump = b.emit_jump_placeholder(Opcode::JumpIfFalse);

    // local 1 = [], local 2 = []; a.push(b); b.push(a)
    b.emit_load_const(c0);
    b.emit(Opcode::NewArray);
    b.emit_store_local(1);
    b.emit_load_const(c0);
    b.emit(Opcode::NewArray);
    b.emit_store_local(2);

    b.emit_load_local(1);
    b.emit_load_local(2);
    b.emit(Opcode::ArrayPush);
    b.emit_load_local(2);
    b.emit_load_local(1);
    b.emit(Opcode::ArrayPush);

    // counter -= 1
    b.emit_load_local(0);
    b.emit_load_const(c1);
    b.emit(Opcode::ISub);
    b.emit_store_local(0);

    let back_jump = b.emit_jump_placeholder(Opcode::Jump);
    b.patch_jump(back_jump, loop_top);

    let loop_end = b.pos();
    b.patch_jump(exit_jump, loop_end);

    // Drop the last iteration's locals so all pairs are unreachable at halt.
    b.emit_load_const(c_null);
    b.emit_store_local(1);
    b.emit_load_const(c_null);
    b.emit_store_local(2);
    b.emit(Opcode::Halt);

    let mut vm = VM::new(b.build());
    assert_eq!(vm.run().expect("auto-collect loop succeeds"), 0);

    #[cfg(not(feature = "std"))]
    {
        // Auto-collection fired at 100,000 allocations; at most the remaining
        // ~10,000 allocations since the auto-collect should still be live!
        let live_before_final = vm.gc_live_containers();
        assert!(
            live_before_final < 25_000,
            "auto-collection must keep live cyclic containers bounded, got {live_before_final}"
        );

        let stats = vm.collect_garbage();
        assert_eq!(stats.live_after, 0);
        assert_eq!(vm.gc_live_containers(), 0);
    }

    #[cfg(feature = "std")]
    {
        vm.collect_garbage();
    }
}

/// 8. Heap containers produced by `CopyValue`, `Syscall` (`json_parse`,
///    `str_split`), `CallHost`, and `VM::call_value` arguments are all tracked
///    and reclaimed when tied into cycles.
#[test]
fn copy_value_syscalls_call_host_and_call_value_cycles_are_reclaimed() {
    let mut b = BytecodeBuilder::new();
    let k_self = b.const_str("self");
    let k_inner = b.const_str("inner");
    let c_json = b.const_str(r#"{"nested": [1, 2], "child": {}}"#);
    let c_csv = b.const_str("alpha,beta");
    let c_comma = b.const_str(",");
    let c_null = b.const_null();
    let sym_make_obj = b.const_str("host.make_obj");

    let jump_main = b.emit_jump_placeholder(Opcode::Jump);

    // Helper function `tie_cycle(arr)`: pushes `arr` into itself and returns null.
    let tie_offset = b.pos() as u32;
    b.add_function_symbol(tie_offset, "tie_cycle");
    b.emit_load_local(0);
    b.emit_load_local(0);
    b.emit(Opcode::ArrayPush);
    b.emit_load_const(c_null);
    b.emit(Opcode::Return);

    let main_pos = b.pos();
    b.patch_jump(jump_main, main_pos);

    // (a) CopyValue on a Struct holding a nested Struct, then self-cycled
    b.emit(Opcode::NewStruct);
    b.emit_store_local(0);
    b.emit(Opcode::NewStruct);
    b.emit_store_local(1);
    b.emit_load_local(0);
    b.emit_load_local(1);
    b.emit_set_field(k_inner);
    // Copy local 0 -> brand-new copied Struct + nested Struct
    b.emit_load_local(0);
    b.emit(Opcode::CopyValue);
    b.emit_store_local(2);
    // Tie copied struct into a self-cycle: copied.self = copied
    b.emit_load_local(2);
    b.emit_load_local(2);
    b.emit_set_field(k_self);

    // (b) Syscall 50 (json_parse) -> tie parsed JSON object into a self-cycle
    b.emit_load_const(c_json);
    b.emit_syscall(50);
    b.emit(Opcode::Dup);
    b.emit_set_field(k_self);

    // (c) Syscall 36 (str_split) -> tie returned array into a self-cycle
    b.emit_load_const(c_csv);
    b.emit_load_const(c_comma);
    b.emit_syscall(36);
    b.emit(Opcode::Dup);
    b.emit(Opcode::ArrayPush);

    // (d) CallHost returning a host-allocated Object -> tie into a self-cycle
    b.emit_call_host(sym_make_obj, 0);
    b.emit(Opcode::Dup);
    b.emit_set_field(k_self);

    // Clear locals 0..3 so everything above becomes unreachable
    for slot in 0..3u16 {
        b.emit_load_const(c_null);
        b.emit_store_local(slot);
    }
    b.emit(Opcode::Halt);

    let mut vm = VM::new(b.build());
    vm.register_host_fn("host.make_obj", |_vm, _args| {
        Ok(Value::Object(Gc::new(GcCell::new(Default::default()))))
    });

    assert_eq!(vm.run().expect("run succeeds"), 0);

    // (e) Pass a fresh host-allocated Array into VM::call_function, which ties
    // it into a self-cycle (`arr.push(arr)`). Then drop host's handle.
    {
        let host_arr = Value::Array(Gc::new(GcCell::new(Vec::new())));
        let res = vm
            .call_function("tie_cycle", &[host_arr])
            .expect("tie_cycle succeeds");
        assert!(matches!(res, Value::Null));
    }

    #[cfg(not(feature = "std"))]
    {
        // Expect all 5 cyclic subgraphs to be alive before collection:
        // (a) copied struct + its nested inner struct = 2
        // (b) parsed json root + nested array + nested child object = 3
        // (c) str_split array = 1
        // (d) CallHost object = 1
        // (e) call_value arg array = 1
        // Total = 8 live containers!
        assert_eq!(vm.gc_live_containers(), 8);

        let stats = vm.collect_garbage();
        assert_eq!(stats.live_after, 0);
        // 5 non-empty cyclic roots cleared (nested inner struct & child json
        // object were empty leaves held by cyclic parents; nested json array
        // held [1, 2], so 6 non-empty unmarked containers total).
        assert!(stats.cycles_broken >= 5);
        assert_eq!(vm.gc_live_containers(), 0);
    }

    #[cfg(feature = "std")]
    {
        vm.collect_garbage();
    }
}

/// 9. Dropping a `VM` under `no_std` deterministically breaks and frees cycles
///    owned solely by the VM while keeping any cyclic value extracted by host
///    code completely intact.
#[cfg(not(feature = "std"))]
#[test]
fn vm_drop_reclaims_vm_only_cycles_and_preserves_host_escaped_values() {
    let mut b = BytecodeBuilder::new();
    let k_self = b.const_str("self");
    let k_id = b.const_str("id");
    let c1 = b.const_int(1);
    let c2 = b.const_int(2);

    b.add_global_symbol(0, "vm_only");
    b.add_global_symbol(1, "escaped");

    // local 0 = vm_only = { self: vm_only, id: 1 }
    b.emit(Opcode::NewObject);
    b.emit_store_local(0);
    b.emit_load_local(0);
    b.emit_load_local(0);
    b.emit_set_field(k_self);
    b.emit_load_local(0);
    b.emit_load_const(c1);
    b.emit_set_field(k_id);

    // local 1 = escaped = { self: escaped, id: 2 }
    b.emit(Opcode::NewObject);
    b.emit_store_local(1);
    b.emit_load_local(1);
    b.emit_load_local(1);
    b.emit_set_field(k_self);
    b.emit_load_local(1);
    b.emit_load_const(c2);
    b.emit_set_field(k_id);

    b.emit(Opcode::Halt);

    let mut vm = VM::new(b.build());
    assert_eq!(vm.run().expect("run succeeds"), 0);
    assert_eq!(vm.gc_live_containers(), 2);

    // Obtain a Weak spy on `vm_only` (without keeping a strong ref), and keep a
    // strong host root to `escaped`.
    let vm_only_weak = match vm.lookup_global("vm_only").expect("vm_only global") {
        Value::Object(rc) => Rc::downgrade(&rc),
        other => panic!("expected Object, got {other:?}"),
    };
    let escaped = vm.lookup_global("escaped").expect("escaped global");

    // Drop the VM without calling collect_garbage() manually.
    drop(vm);

    assert_eq!(
        vm_only_weak.strong_count(),
        0,
        "VM::drop must break and free cycles held solely by the VM"
    );

    // Escaped value must remain completely intact in host Rust code!
    let Value::Object(escaped_rc) = escaped else {
        panic!("expected Object");
    };
    {
        let fields = escaped_rc.borrow();
        assert!(matches!(fields.get("id"), Some(Value::Int(2))));
        assert!(matches!(fields.get("self"), Some(Value::Object(_))));
    }
    // Break the host-held cycle cleanly before returning from the test.
    escaped_rc.borrow_mut().clear();
}

/// 10. `@reactive`-style `state <-> Effect closure` graph: a state object
///     registers an effect closure in its subscriber list while the closure
///     captures both the state object and a boxed observer cell. Dropping both
///     without explicit disposal leaves a multi-container cycle that the `no_std`
///     collector reclaims to 0, while a live sibling reactive state remains
///     intact and invocable across collection.
#[test]
fn reactive_state_effect_closure_cycle_is_reclaimed() {
    let mut b = BytecodeBuilder::new();
    let c0 = b.const_int(0);
    let c1 = b.const_int(1);
    let c10 = b.const_int(10);
    let c20 = b.const_int(20);
    let c_null = b.const_null();
    let k_count = b.const_str("count");
    let k_subs = b.const_str("subs");

    let jump_main = b.emit_jump_placeholder(Opcode::Jump);

    // Effect closure body: captures [0] = state_obj, [1] = seen_cell ([int]).
    // Sets seen_cell[0] = state_obj.count and returns state_obj.count.
    let effect_offset = b.pos() as u32;
    b.emit_load_capture(1); // seen_cell
    b.emit_load_const(c0);
    b.emit_load_capture(0); // state_obj
    b.emit_get_field(k_count);
    b.emit(Opcode::ArraySet);
    b.emit_load_capture(1);
    b.emit_load_const(c0);
    b.emit(Opcode::ArrayGet);
    b.emit(Opcode::Return);

    let main_pos = b.pos();
    b.patch_jump(jump_main, main_pos);

    b.add_global_symbol(0, "live_state");
    b.add_global_symbol(1, "live_effect");

    // Helper closure-style sequence for LIVE reactive graph in locals 0..2:
    // live_state = { count: 10, subs: [] }
    b.emit(Opcode::NewObject);
    b.emit_store_local(0);
    b.emit_load_local(0);
    b.emit_load_const(c10);
    b.emit_set_field(k_count);
    b.emit_load_local(0);
    b.emit_load_const(c0);
    b.emit(Opcode::NewArray);
    b.emit_set_field(k_subs);
    // seen_cell = [0]
    b.emit_load_const(c1);
    b.emit(Opcode::NewArray);
    b.emit_store_local(2);
    // live_effect = closure(live_state, seen_cell)
    b.emit_load_local(0);
    b.emit_load_local(2);
    b.emit_make_closure(effect_offset, 2);
    b.emit_store_local(1);
    // live_state.subs.push(live_effect)
    b.emit_load_local(0);
    b.emit_get_field(k_subs);
    b.emit_load_local(1);
    b.emit(Opcode::ArrayPush);

    // Now build an UNDISPOSED transient reactive graph in locals 3..5 and drop it!
    // dead_state = { count: 20, subs: [dead_effect] }, dead_effect captures (dead_state, dead_seen)
    b.emit(Opcode::NewObject);
    b.emit_store_local(3);
    b.emit_load_local(3);
    b.emit_load_const(c20);
    b.emit_set_field(k_count);
    b.emit_load_local(3);
    b.emit_load_const(c0);
    b.emit(Opcode::NewArray);
    b.emit_set_field(k_subs);
    b.emit_load_const(c1);
    b.emit(Opcode::NewArray);
    b.emit_store_local(5);
    b.emit_load_local(3);
    b.emit_load_local(5);
    b.emit_make_closure(effect_offset, 2);
    b.emit_store_local(4);
    b.emit_load_local(3);
    b.emit_get_field(k_subs);
    b.emit_load_local(4);
    b.emit(Opcode::ArrayPush);

    // Run dead_effect once before dropping
    b.emit_load_local(4);
    b.emit_call(0);
    b.emit(Opcode::Println);

    // Drop transient locals 3, 4, 5 without disposing
    for slot in 3..6u16 {
        b.emit_load_const(c_null);
        b.emit_store_local(slot);
    }

    // Also drop local 2 (seen_cell) — still reachable ONLY through live_effect!
    b.emit_load_const(c_null);
    b.emit_store_local(2);

    b.emit(Opcode::Halt);

    let mut vm = VM::new(b.build());
    vm.set_capture_output(true);
    assert_eq!(vm.run().expect("run succeeds"), 0);
    assert_eq!(vm.get_output(), &["20"]);

    #[cfg(not(feature = "std"))]
    {
        // Before collection: 4 live containers (live_state, live_subs, live_seen, live_effect)
        // + 4 unreachable cyclic containers (dead_state, dead_subs, dead_seen, dead_effect) = 8.
        assert_eq!(vm.gc_live_containers(), 8);
    }

    let stats = vm.collect_garbage();

    #[cfg(not(feature = "std"))]
    {
        // All 4 unreachable reactive containers reclaimed; all 4 live ones intact!
        assert_eq!(stats.live_after, 4);
        assert!(stats.cycles_broken >= 2);
        assert_eq!(vm.gc_live_containers(), 4);
    }
    #[cfg(feature = "std")]
    let _ = stats;

    // Invoke live_effect after collection to prove live reactive graph is completely intact.
    let live_effect = vm.lookup_global("live_effect").expect("live_effect global");
    let res = vm
        .call_closure(live_effect, &[])
        .expect("live_effect remains invocable after GC");
    assert!(matches!(res, Value::Int(10)), "expected 10, got {res:?}");
}

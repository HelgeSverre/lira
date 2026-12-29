//! End-to-end integration tests for the full `.liui` reactive declarative UI
//! pipeline:
//!   `.liui` -> `lira_ui::compile_to_lira*` -> `lirac::compile_with_imports`
//!   -> `liravm::bytecode::load` / `liravm::create_vm` with a headless 38-function
//!   `gui.*` host registry -> `VM::call_value` event callbacks -> `@reactive`
//!   fine-grained UI updates.

mod common;

use common::{repo_root, HeadlessGuiHost, SimulatedEvent, TempDir};
use lira_ui::{compile_to_lira, compile_to_lira_with_options, LowerOptions, Span};
use liravm::VM;

// ============================================================================
// Compilation & Execution Helpers
// ============================================================================

fn compile_liui_app(name: &str, liui_source: &str, app_name: &str) -> (String, Vec<u8>) {
    let options = LowerOptions {
        entry_fn: "build_ui".to_string(),
        emit_main_app: Some(app_name.to_string()),
    };
    let lira_source = compile_to_lira_with_options(liui_source, &options)
        .unwrap_or_else(|e| panic!("failed to lower {name}: {e}"));
    let virtual_path = repo_root().join(name);
    let bytecode = lirac::compile_with_imports(virtual_path.to_str().unwrap(), &lira_source)
        .unwrap_or_else(|e| {
            panic!("lirac failed for {name}:\n{e}\n--- generated Lira ---\n{lira_source}")
        });
    (lira_source, bytecode)
}

fn run_liui_and_prepare_vm(name: &str, liui_source: &str) -> (VM, HeadlessGuiHost, String) {
    let (lira_source, bytecode) = compile_liui_app(name, liui_source, name);
    let host = HeadlessGuiHost::new();
    let mut vm = liravm::create_vm(&bytecode).expect("bytecode should load");
    vm.set_capture_output(true);
    host.register_on(&mut vm);
    let exit_code = vm
        .run()
        .unwrap_or_else(|e| panic!("VM execution failed for {name}: {e}\n{lira_source}"));
    assert_eq!(exit_code, 0, "expected clean VM exit for {name}");
    (vm, host, lira_source)
}

// ============================================================================
// Test 1: Counter App (including examples/counter.liui!)
// ============================================================================

#[test]
fn e2e_counter_example_reactive_clicks_and_if_banner() {
    let example_path = repo_root().join("examples/counter.liui");
    let liui_source = std::fs::read_to_string(&example_path).expect("read examples/counter.liui");

    let (mut vm, host, _lira) = run_liui_and_prepare_vm("examples_counter.liui", &liui_source);

    assert_eq!(host.window_title(1), "Lira Counter");
    assert_eq!(host.widget_str_prop("count_label", "text"), "Count: 0");
    assert_eq!(host.widget_str_prop("status_label", "text"), "At zero");
    assert_eq!(
        host.widget_style("count_label", "fontWeight").as_deref(),
        Some("bold")
    );
    assert!(host.widget_bool_prop("inc_btn", "primary"));

    // Click `+` twice, `-` once via VM::call_value.
    host.click(&mut vm, "inc_btn");
    assert_eq!(host.widget_str_prop("count_label", "text"), "Count: 1");
    assert_eq!(
        host.widget_str_prop("status_label", "text"),
        "Positive (+1)"
    );

    host.click(&mut vm, "inc_btn");
    assert_eq!(host.widget_str_prop("count_label", "text"), "Count: 2");
    assert_eq!(
        host.widget_str_prop("status_label", "text"),
        "Positive (+2)"
    );

    host.click(&mut vm, "dec_btn");
    assert_eq!(host.widget_str_prop("count_label", "text"), "Count: 1");
    assert_eq!(
        host.widget_str_prop("status_label", "text"),
        "Positive (+1)"
    );

    // Reset back to zero, then decrement below zero.
    host.click(&mut vm, "reset_btn");
    assert_eq!(host.widget_str_prop("count_label", "text"), "Count: 0");
    assert_eq!(host.widget_str_prop("status_label", "text"), "At zero");

    host.click(&mut vm, "dec_btn");
    assert_eq!(host.widget_str_prop("count_label", "text"), "Count: -1");
    assert_eq!(
        host.widget_str_prop("status_label", "text"),
        "Negative (-1)"
    );
}

// ============================================================================
// Test 2: Fine-Grained Reactivity Check
// ============================================================================

#[test]
fn e2e_fine_grained_reactivity_updates_only_affected_label() {
    let source = r#"
script {
    @reactive
    class PairState {
        pub var a: int
        pub var b: int
    }

    let state = PairState { a: 1, b: 100 }
}

Window {
    title: "Fine-Grained"

    VBox {
        Label {
            id: "label_a"
            text: ${"A=" + state.a}
        }
        Label {
            id: "label_b"
            text: ${"B=" + state.b}
        }
        Button {
            id: "bump_a"
            text: "Bump A"
            onClick: || state.a += 1
        }
        Button {
            id: "bump_b"
            text: "Bump B"
            onClick: || state.b += 10
        }
    }
}
"#;

    let (mut vm, host, _lira) = run_liui_and_prepare_vm("fine_grained.liui", source);

    let handle_a = host.widget_handle("label_a");
    let handle_b = host.widget_handle("label_b");

    assert_eq!(host.widget_str_prop("label_a", "text"), "A=1");
    assert_eq!(host.widget_str_prop("label_b", "text"), "B=100");
    assert_eq!(host.str_prop_write_count_by_handle(handle_a, "text"), 1);
    assert_eq!(host.str_prop_write_count_by_handle(handle_b, "text"), 1);

    // Mutate `state.a` three times: ONLY `label_a` updates; `label_b` stays at 1!
    host.click(&mut vm, "bump_a");
    host.click(&mut vm, "bump_a");
    host.click(&mut vm, "bump_a");

    assert_eq!(host.widget_str_prop("label_a", "text"), "A=4");
    assert_eq!(host.widget_str_prop("label_b", "text"), "B=100");
    assert_eq!(host.str_prop_write_count_by_handle(handle_a, "text"), 4);
    assert_eq!(
        host.str_prop_write_count_by_handle(handle_b, "text"),
        1,
        "mutating state.a must NOT re-write label_b"
    );

    // Now mutate `state.b`: ONLY `label_b` increments from 1 -> 2.
    host.click(&mut vm, "bump_b");
    assert_eq!(host.widget_str_prop("label_b", "text"), "B=110");
    assert_eq!(host.str_prop_write_count_by_handle(handle_a, "text"), 4);
    assert_eq!(host.str_prop_write_count_by_handle(handle_b, "text"), 2);
}

// ============================================================================
// Test 3: Two-Way Bindings (`<=>`) on TextField, Checkbox, and Slider
// ============================================================================

#[test]
fn e2e_two_way_bindings_sync_both_directions_with_modifiers() {
    let source = r#"
script {
    @reactive
    class FormState {
        pub var name: string
        pub var agreed: bool
        pub var volume: float
    }

    let state = FormState {
        name: "Initial",
        agreed: false,
        volume: 20.0
    }
}

Window {
    title: "Two-Way Form"

    VBox {
        TextField {
            id: "name_input"
            value: <=> state.name | trim
            placeholder: "Your name"
        }
        Label {
            id: "name_echo"
            text: ${"Hello, " + state.name}
        }
        Checkbox {
            id: "agree_box"
            label: "I agree"
            checked: <=> state.agreed
        }
        Label {
            id: "agree_echo"
            text: ${"Agreed: " + state.agreed}
        }
        Slider {
            id: "vol_slider"
            min: 0.0
            max: 100.0
            value: <=> state.volume | clamp(0.0, 100.0)
        }
        Label {
            id: "vol_echo"
            text: ${"Volume: " + state.volume}
        }
        Button {
            id: "reset_btn"
            text: "Reset"
            onClick: || {
                state.name = "Guest"
                state.agreed = false
                state.volume = 50.0
            }
        }
    }
}
"#;

    let (mut vm, host, _lira) = run_liui_and_prepare_vm("two_way.liui", source);

    // Initial state -> widgets sync.
    assert_eq!(host.widget_str_prop("name_input", "text"), "Initial");
    assert_eq!(host.widget_str_prop("name_echo", "text"), "Hello, Initial");
    assert!(!host.widget_bool_prop("agree_box", "checked"));
    assert_eq!(host.widget_str_prop("agree_echo", "text"), "Agreed: false");
    assert!((host.widget_float_prop("vol_slider", "value") - 20.0).abs() < 1e-9);
    assert_eq!(host.widget_str_prop("vol_echo", "text"), "Volume: 20");

    // Host widget events -> @reactive state -> sibling labels (testing `| trim` & `| clamp`).
    host.change_text(&mut vm, "name_input", "  Ada Lovelace  ");
    assert_eq!(
        host.widget_str_prop("name_echo", "text"),
        "Hello, Ada Lovelace"
    );
    // Trimmed value also synced cleanly back into the TextField.
    assert_eq!(host.widget_str_prop("name_input", "text"), "Ada Lovelace");

    host.toggle_checkbox(&mut vm, "agree_box", true);
    assert_eq!(host.widget_str_prop("agree_echo", "text"), "Agreed: true");

    host.slide(&mut vm, "vol_slider", 140.0);
    assert!((host.widget_float_prop("vol_slider", "value") - 100.0).abs() < 1e-9);
    assert_eq!(host.widget_str_prop("vol_echo", "text"), "Volume: 100");

    // Mutate Lira state via Button -> input widgets update back!
    host.click(&mut vm, "reset_btn");
    assert_eq!(host.widget_str_prop("name_input", "text"), "Guest");
    assert_eq!(host.widget_str_prop("name_echo", "text"), "Hello, Guest");
    assert!(!host.widget_bool_prop("agree_box", "checked"));
    assert_eq!(host.widget_str_prop("agree_echo", "text"), "Agreed: false");
    assert!((host.widget_float_prop("vol_slider", "value") - 50.0).abs() < 1e-9);
    assert_eq!(host.widget_str_prop("vol_echo", "text"), "Volume: 50");
}

// ============================================================================
// Test 4: Reactive `@if` / `@else if` / `@else` + Inner Effect Disposal
// ============================================================================

#[test]
fn e2e_reactive_if_else_if_else_and_disposes_inner_effects() {
    let source = r#"
script {
    @reactive
    class ViewState {
        pub var status: string
        pub var detail: string
    }

    let state = ViewState { status: "loading", detail: "v1" }
}

Window {
    title: "If Branches"

    VBox {
        id: "root"

        @if (state.status == "loading") {
            Label { id: "branch_lbl", text: "Loading..." }
        } @else if (state.status == "error") {
            Label { id: "branch_lbl", text: "Failed!" }
        } @else {
            VBox {
                id: "ready_box"
                Label { id: "ready_detail", text: ${"Ready: " + state.detail} }
            }
        }

        Button { id: "to_loading", text: "Loading", onClick: || state.status = "loading" }
        Button { id: "to_error", text: "Error", onClick: || state.status = "error" }
        Button { id: "to_ready", text: "Ready", onClick: || state.status = "ready" }
        Button { id: "bump_detail", text: "Bump", onClick: || state.detail = state.detail + "!" }
    }
}
"#;

    let (mut vm, host, _lira) = run_liui_and_prepare_vm("if_branches.liui", source);

    assert_eq!(host.mounted_texts_under("root"), vec!["Loading..."]);

    // Transition to error branch.
    host.click(&mut vm, "to_error");
    assert_eq!(host.mounted_texts_under("root"), vec!["Failed!"]);

    // Transition to ready branch with inner reactive binding.
    host.click(&mut vm, "to_ready");
    assert_eq!(host.mounted_texts_under("root"), vec!["Ready: v1"]);
    let ready_handle = host.widget_handle("ready_detail");
    assert_eq!(host.str_prop_write_count_by_handle(ready_handle, "text"), 1);

    // Mutate `state.detail`: inner effect updates WITHOUT remounting the `@if` branch!
    host.click(&mut vm, "bump_detail");
    assert_eq!(host.widget_handle("ready_detail"), ready_handle);
    assert_eq!(host.widget_str_prop("ready_detail", "text"), "Ready: v1!");
    assert_eq!(host.str_prop_write_count_by_handle(ready_handle, "text"), 2);

    // Leave ready branch back to loading: old inner effect MUST be disposed!
    host.click(&mut vm, "to_loading");
    assert_eq!(host.mounted_texts_under("root"), vec!["Loading..."]);

    // Mutating `state.detail` now must NOT touch the detached `ready_handle`!
    host.click(&mut vm, "bump_detail");
    host.click(&mut vm, "bump_detail");
    assert_eq!(
        host.str_prop_write_count_by_handle(ready_handle, "text"),
        2,
        "disposed inner effect inside @if must not continue updating detached widget"
    );
}

// ============================================================================
// Test 5: Reactive `@for (item, index in state.items)`
// ============================================================================

#[test]
fn e2e_reactive_for_directive_updates_rendered_list() {
    let source = r#"
script {
    @reactive
    class ListState {
        pub var items: [string]
    }

    let state = ListState { items: ["Alpha", "Beta"] }
}

Window {
    title: "For List"

    VBox {
        VBox {
            id: "list_host"
            @for (item, index in state.items) {
                Label {
                    key: ${index}
                    text: ${"${index + 1}. " + item}
                }
            }
        }

        Button {
            id: "add_gamma"
            text: "Add Gamma"
            onClick: || state.items = ["Alpha", "Beta", "Gamma"]
        }
        Button {
            id: "clear_list"
            text: "Clear"
            onClick: || {
                let empty: [string] = []
                state.items = empty
            }
        }
    }
}
"#;

    let (mut vm, host, _lira) = run_liui_and_prepare_vm("for_list.liui", source);

    assert_eq!(
        host.mounted_texts_under("list_host"),
        vec!["1. Alpha", "2. Beta"]
    );

    host.click(&mut vm, "add_gamma");
    assert_eq!(
        host.mounted_texts_under("list_host"),
        vec!["1. Alpha", "2. Beta", "3. Gamma"]
    );

    host.click(&mut vm, "clear_list");
    assert!(host.mounted_texts_under("list_host").is_empty());
}

// ============================================================================
// Test 6: Reactive `@when` with Literals, Guards, and Wildcard
// ============================================================================

#[test]
fn e2e_reactive_when_directive_switches_arms_and_guards() {
    let source = r#"
script {
    @reactive
    class Counter {
        pub var count: int
    }

    let state = Counter { count: 0 }
}

Window {
    title: "When Match"

    VBox {
        VBox {
            id: "when_host"
            @when (state.count) {
                0 => Label { text: "None" }
                1 => Label { text: "Single" }
                n if n < 10 => Label { text: ${"${n} items"} }
                _ => Label { text: "Many" }
            }
        }

        Button { id: "set_1", text: "1", onClick: || state.count = 1 }
        Button { id: "set_5", text: "5", onClick: || state.count = 5 }
        Button { id: "set_42", text: "42", onClick: || state.count = 42 }
        Button { id: "set_0", text: "0", onClick: || state.count = 0 }
    }
}
"#;

    let (mut vm, host, _lira) = run_liui_and_prepare_vm("when_match.liui", source);

    assert_eq!(host.mounted_texts_under("when_host"), vec!["None"]);

    host.click(&mut vm, "set_1");
    assert_eq!(host.mounted_texts_under("when_host"), vec!["Single"]);

    host.click(&mut vm, "set_5");
    assert_eq!(host.mounted_texts_under("when_host"), vec!["5 items"]);

    host.click(&mut vm, "set_42");
    assert_eq!(host.mounted_texts_under("when_host"), vec!["Many"]);

    host.click(&mut vm, "set_0");
    assert_eq!(host.mounted_texts_under("when_host"), vec!["None"]);
}

// ============================================================================
// Test 7: Reusable `component` with Isolated Per-Instance State, Computed,
//         Methods, `onMount`, and `@slot`
// ============================================================================

#[test]
fn e2e_reusable_component_isolates_per_instance_reactive_state() {
    let source = r#"
component CounterCard {
    props {
        title: string = "Card"
        prefix: string
        step: int = 1
    }

    state {
        count: int = 0
    }

    computed {
        doubled: int = state.count * 2
    }

    fn increment() {
        state.count += props.step
    }

    onMount {
        println("mounted:" + props.prefix + ":" + props.title)
    }

    Card {
        id: ${props.prefix + "_card"}
        title: ${props.title}

        VBox {
            Label {
                id: ${props.prefix + "_label"}
                text: ${props.title + ": " + state.count + " (x2=" + computed.doubled + ")"}
            }
            Button {
                id: ${props.prefix + "_inc"}
                text: "+"
                onClick: increment
            }
            @slot {
                Label { text: "Default footer" }
            }
        }
    }
}

Window {
    title: "Components"

    VBox {
        CounterCard {
            title: "First"
            prefix: "a"
            Label { text: "Custom A footer" }
        }

        CounterCard {
            title: "Second"
            prefix: "b"
            step: 5
        }
    }
}
"#;

    let (mut vm, host, _lira) = run_liui_and_prepare_vm("components.liui", source);

    // Verify `onMount` ran for both instances.
    assert_eq!(vm.get_output(), &["mounted:a:First", "mounted:b:Second"]);

    // Verify initial state + slot rendering (custom on A, fallback on B).
    assert_eq!(
        host.mounted_texts_under("a_card"),
        vec!["First: 0 (x2=0)", "Custom A footer"]
    );
    assert_eq!(
        host.mounted_texts_under("b_card"),
        vec!["Second: 0 (x2=0)", "Default footer"]
    );

    // Click instance A twice -> ONLY A updates (step=1).
    host.click(&mut vm, "a_inc");
    host.click(&mut vm, "a_inc");
    assert_eq!(host.widget_str_prop("a_label", "text"), "First: 2 (x2=4)");
    assert_eq!(host.widget_str_prop("b_label", "text"), "Second: 0 (x2=0)");

    // Click instance B once -> ONLY B updates (step=5).
    host.click(&mut vm, "b_inc");
    assert_eq!(host.widget_str_prop("a_label", "text"), "First: 2 (x2=4)");
    assert_eq!(host.widget_str_prop("b_label", "text"), "Second: 5 (x2=10)");
}

// ============================================================================
// Test 8: Cross-File `.liui` Importing an External `.li` State Module
// ============================================================================

#[test]
fn e2e_cross_file_liui_importing_external_reactive_lira_module() {
    let dir = TempDir::new("cross_file");
    dir.write(
        "counter_state.li",
        r#"
@reactive
pub class SharedCounter {
    pub var count: int

    pub fn inc(self) {
        self.count += 1
    }
}

pub var state = SharedCounter { count: 10 }
"#,
    );

    let liui_path = dir.write(
        "counter.liui",
        r#"
import counter_state

Window {
    title: "Cross-File Counter"

    VBox {
        Label {
            id: "count_label"
            text: ${"Shared: " + state.count}
        }
        Button {
            id: "inc_btn"
            text: "+1"
            onClick: || state.inc()
        }
    }
}
"#,
    );

    let liui_source = std::fs::read_to_string(&liui_path).expect("read temp .liui");
    let options = LowerOptions {
        entry_fn: "build_ui".to_string(),
        emit_main_app: Some("CrossFileApp".to_string()),
    };
    let lira_source =
        compile_to_lira_with_options(&liui_source, &options).expect("lower cross-file .liui");
    let bytecode = lirac::compile_with_imports(liui_path.to_str().unwrap(), &lira_source)
        .unwrap_or_else(|e| panic!("cross-file compile failed: {e}\n{lira_source}"));

    let host = HeadlessGuiHost::new();
    let mut vm = liravm::create_vm(&bytecode).expect("load cross-file bytecode");
    host.register_on(&mut vm);
    assert_eq!(vm.run().expect("run cross-file app"), 0);

    assert_eq!(host.widget_str_prop("count_label", "text"), "Shared: 10");
    host.click(&mut vm, "inc_btn");
    assert_eq!(host.widget_str_prop("count_label", "text"), "Shared: 11");
    host.click(&mut vm, "inc_btn");
    assert_eq!(host.widget_str_prop("count_label", "text"), "Shared: 12");
}

// ============================================================================
// Test 9: Bytecode Round-Trip + Re-Entrant `app.run()` Execution
// ============================================================================

#[test]
fn e2e_bytecode_round_trip_and_reentrant_app_run_callbacks() {
    let source = r#"
script {
    @reactive
    class Counter {
        pub var count: int
    }
    let state = Counter { count: 0 }
}

Window {
    title: ${"Count=" + state.count}
    width: 400
    height: 300
    onResize: |w, h| println("resized:" + w + "x" + h)
    onClose: || println("closed")

    VBox {
        Label { id: "lbl", text: ${"Value: " + state.count} }
        TextField {
            id: "input"
            onFocus: || println("focused")
            onBlur: || println("blurred")
            onSubmit: || println("submitted")
        }
        Button { id: "inc", text: "+", onClick: || state.count += 1 }
    }
}
"#;

    let (_lira_source, bytecode) = compile_liui_app("roundtrip.liui", source, "RoundTripApp");

    // Verify bytecode loads cleanly via `liravm::bytecode::load`.
    let loaded = liravm::bytecode::load(&bytecode).expect("bytecode::load should succeed");
    assert!(!loaded.code.is_empty());
    assert!(!loaded.constants.is_empty());

    // Run twice from the exact same bytecode bytes with re-entrant events in `app.run()`.
    for _ in 0..2 {
        let host = HeadlessGuiHost::new();
        host.enqueue(SimulatedEvent::Click {
            widget_id: "inc".to_string(),
        });
        host.enqueue(SimulatedEvent::FocusWidget {
            widget_id: "input".to_string(),
        });
        host.enqueue(SimulatedEvent::Submit {
            widget_id: "input".to_string(),
        });
        host.enqueue(SimulatedEvent::BlurWidget {
            widget_id: "input".to_string(),
        });
        host.enqueue(SimulatedEvent::ResizeWindow {
            win_id: 1,
            width: 640,
            height: 480,
        });
        host.enqueue(SimulatedEvent::Click {
            widget_id: "inc".to_string(),
        });
        host.enqueue(SimulatedEvent::CloseWindow { win_id: 1 });

        let mut vm = liravm::create_vm(&bytecode).expect("create_vm from bytecode");
        vm.set_capture_output(true);
        host.register_on(&mut vm);
        assert_eq!(vm.run().expect("round-trip run"), 0);

        assert_eq!(host.app_name(1), "RoundTripApp");
        assert_eq!(host.widget_str_prop("lbl", "text"), "Value: 2");
        assert_eq!(host.window_title(1), "Count=2");
        assert_eq!(
            vm.get_output(),
            &[
                "focused",
                "submitted",
                "blurred",
                "resized:640x480",
                "closed"
            ]
        );
    }
}

// ============================================================================
// Test 10: Negative Tests (lirac type errors, parse errors, codegen errors)
// ============================================================================

#[test]
fn e2e_negative_type_error_in_binding_rejected_by_lirac() {
    let source = r#"
VBox {
    Label {
        visible: ${"not a boolean"}
    }
}
"#;
    let lira = compile_to_lira(source).expect("lowering should succeed so lirac checks types");
    let virtual_path = repo_root().join("neg_type_error.liui");
    let err = lirac::check_with_imports(virtual_path.to_str().unwrap(), &lira)
        .expect_err("passing string to bool `visible` binding must fail lirac type check");
    assert!(
        err.contains("bool") || err.contains("mismatch") || err.contains("Type"),
        "expected type error diagnostic, got: {err}"
    );

    // Undefined field inside string binding must also be rejected by lirac.
    let undef_source = r#"
script {
    @reactive
    class S { pub var count: int }
    let state = S { count: 0 }
}
VBox {
    Label { text: ${state.nonexistent_field} }
}
"#;
    let undef_lira = compile_to_lira(undef_source).expect("lowering should succeed");
    let undef_err = lirac::check_with_imports(virtual_path.to_str().unwrap(), &undef_lira)
        .expect_err("undefined field in ${...} must be rejected by lirac");
    assert!(
        undef_err.contains("nonexistent_field") || undef_err.contains("field"),
        "expected undefined field diagnostic, got: {undef_err}"
    );
}

#[test]
fn e2e_negative_syntax_and_codegen_errors_report_accurate_spans() {
    // 1. Malformed `.liui` syntax rejected with exact span.
    let err = compile_to_lira("Window {\n    Label { text: }\n}\n").unwrap_err();
    assert_eq!(err.span(), Span::new(2, 19));

    // 2. Invalid `<=>` on unsupported widget (`Label.text`) reports exact property span.
    let err = compile_to_lira("VBox {\n    Label {\n        text: <=> state.name\n    }\n}\n")
        .unwrap_err();
    assert_eq!(err.span(), Span::new(3, 9));
    assert!(err.message.contains("Two-way binding"));

    // 3. Invalid `<=>` on unsupported property of TextField (`placeholder`).
    let err =
        compile_to_lira("VBox {\n    TextField {\n        placeholder: <=> state.hint\n    }\n}\n")
            .unwrap_err();
    assert_eq!(err.span(), Span::new(3, 9));
    assert!(err.message.contains("TextField.placeholder"));

    // 4. Unsupported widget name reports exact element span.
    let err = compile_to_lira("VBox {\n    BogusWidget {}\n}\n").unwrap_err();
    assert_eq!(err.span(), Span::new(2, 5));
    assert!(err.message.contains("BogusWidget"));

    // 5. Leaf widget with child elements reports child span.
    let err = compile_to_lira("VBox {\n    Label {\n        Button {}\n    }\n}\n").unwrap_err();
    assert_eq!(err.span(), Span::new(3, 9));
    assert!(err.message.contains("not a container"));

    // 6. Missing required component prop reports invocation span.
    let err = compile_to_lira(
        "component Badge {\n    props { label: string }\n    Label { text: ${props.label} }\n}\nVBox {\n    Badge {}\n}\n",
    )
    .unwrap_err();
    assert_eq!(err.span(), Span::new(6, 5));
    assert!(err.message.contains("Missing required prop 'label'"));
}

// ============================================================================
// Test 11: All 18 Built-in Widgets, Const Theme/Style, Reactive Styles,
//          Sibling `id` References, Non-Window Root, Reactive Props,
//          `onUnmount` Disposal inside Nested `@if`, and `.once` / `| lazy`
// ============================================================================

#[test]
fn e2e_all_18_widgets_const_styles_sibling_id_and_reactive_component_lifecycle() {
    let source = r##"
import gui.widgets.{Button as PrimaryButton}

script {
    @reactive
    class AppState {
        pub var showChild: bool
        pub var title: string
        pub var active: bool
        pub var saved: string
        pub var lazyVal: string
        pub var onceClicks: int
    }

    let state = AppState {
        showChild: true,
        title: "Alpha",
        active: false,
        saved: "",
        lazyVal: "",
        onceClicks: 0
    }
}

const theme = {
    accent: "#2563eb"
    pad: 12
}

const sharedStyle = {
    fontWeight: "bold"
}

component LiveBanner {
    props {
        heading: string
    }

    onMount {
        println("banner:mount:" + props.heading)
    }

    onUpdate(prev) {
        println("banner:update:" + prev.heading + "->" + props.heading)
    }

    onUnmount {
        println("banner:unmount")
    }

    Panel {
        id: "banner_panel"
        title: ${props.heading}
        Label {
            id: "banner_label"
            text: ${"Banner: " + props.heading}
        }
    }
}

VBox {
    id: "root_vbox"
    spacing: 8
    padding: theme.pad

    HBox {
        spacing: 4
        Label {
            id: "styled_lbl"
            text: "All Widgets"
            style: {
                ...sharedStyle
                color: ${if state.active { "#16a34a" } else { theme.accent }}
            }
        }
        Spacer { size: 16 }
        Divider { orientation: "vertical", thickness: 2 }
    }

    Grid {
        columns: 2
        rowGap: 6
        columnGap: 10
        Image { src: "logo.png", alt: "Logo", fit: "contain" }
        ProgressBar { value: 0.5, min: 0.0, max: 1.0, indeterminate: false }
    }

    ScrollView {
        direction: "vertical"
        Card {
            title: "Card Title"
            elevation: 2
            Overlay {
                alignment: "center"
                Modal {
                    open: false
                    title: "Dialog"
                    Fragment {
                        Label { text: "Inside modal" }
                    }
                }
            }
        }
    }

    TextField {
        id: "nameInput"
        placeholder: "Type here"
        readonly: false
    }
    Label {
        id: "saved_lbl"
        text: ${"Saved: " + state.saved}
    }
    PrimaryButton {
        id: "save_btn"
        text: "Save from sibling"
        onClick: || state.saved = nameInput.text()
    }

    TextField {
        id: "lazy_input"
        value: <=> state.lazyVal | lazy | trim
    }
    Label {
        id: "lazy_lbl"
        text: ${"Lazy: " + state.lazyVal}
    }

    Checkbox { id: "cb", label: "Check", checked: false }
    Slider { id: "sl", min: 0.0, max: 10.0, step: 1.0, value: 3.0 }

    Button {
        id: "once_btn"
        text: "Once"
        onClick.once: || state.onceClicks += 1
    }
    Label {
        id: "once_lbl"
        text: ${"Once=" + state.onceClicks}
    }

    Button { id: "toggle_active", text: "Toggle", onClick: || state.active = !state.active }
    Button { id: "rename_btn", text: "Rename", onClick: || state.title = "Beta" }
    Button { id: "hide_btn", text: "Hide", onClick: || state.showChild = false }

    @if (state.showChild) {
        LiveBanner { heading: ${state.title} }
    }
}
"##;

    let (mut vm, host, _lira) = run_liui_and_prepare_vm("all_18_widgets.liui", source);

    // Non-Window root `VBox` auto-mounted inside `Window` by `emit_main_app`.
    assert_eq!(
        host.widget_style("styled_lbl", "fontWeight").as_deref(),
        Some("bold")
    );
    assert_eq!(
        host.widget_style("styled_lbl", "color").as_deref(),
        Some("#2563eb")
    );
    host.click(&mut vm, "toggle_active");
    assert_eq!(
        host.widget_style("styled_lbl", "color").as_deref(),
        Some("#16a34a")
    );

    // Sibling `id` local binding (`nameInput.text()`) works in event handlers!
    host.change_text(&mut vm, "nameInput", "SiblingValue");
    host.click(&mut vm, "save_btn");
    assert_eq!(
        host.widget_str_prop("saved_lbl", "text"),
        "Saved: SiblingValue"
    );

    // `| lazy | trim` does NOT update state on `change`, only on `submit`/`blur`!
    host.change_text(&mut vm, "lazy_input", "  deferred  ");
    assert_eq!(host.widget_str_prop("lazy_lbl", "text"), "Lazy: ");
    host.dispatch(
        &mut vm,
        SimulatedEvent::Submit {
            widget_id: "lazy_input".to_string(),
        },
    )
    .expect("submit lazy input");
    assert_eq!(host.widget_str_prop("lazy_lbl", "text"), "Lazy: deferred");

    // `.once` event modifier fires exactly once even across multiple clicks!
    host.click(&mut vm, "once_btn");
    host.click(&mut vm, "once_btn");
    host.click(&mut vm, "once_btn");
    assert_eq!(host.widget_str_prop("once_lbl", "text"), "Once=1");

    // Reactive prop update triggers `onUpdate(prev)` and updates child component's Label!
    let banner_handle = host.widget_handle("banner_label");
    assert_eq!(
        host.widget_str_prop("banner_label", "text"),
        "Banner: Alpha"
    );
    host.click(&mut vm, "rename_btn");
    assert_eq!(host.widget_str_prop("banner_label", "text"), "Banner: Beta");

    // Hiding the `@if` branch runs `onUnmount` AND disposes child component effects!
    let writes_before_unmount = host.str_prop_write_count_by_handle(banner_handle, "text");
    host.click(&mut vm, "hide_btn");
    assert_eq!(
        vm.get_output(),
        &[
            "banner:mount:Alpha",
            "banner:update:Alpha->Beta",
            "banner:unmount",
        ]
    );
    // Further prop mutations after unmount do not write to the unmounted banner.
    host.click(&mut vm, "rename_btn");
    assert_eq!(
        host.str_prop_write_count_by_handle(banner_handle, "text"),
        writes_before_unmount
    );
}

//! End-to-end integration tests for multi-file `.liui` component imports and
//! pluggable [`UiSourceLoader`] (`MemoryUiSourceLoader` and `FsUiSourceLoader`).
//!
//! Every positive test compiles real multi-file `.liui` source through
//! `lira_ui` -> `lirac` -> `liravm` with the 38-function headless `gui.*` host
//! and asserts live widget properties, styles, slots, and reactive updates.

mod common;

#[cfg(feature = "std")]
use common::TempDir;
use common::{repo_root, HeadlessGuiHost};
#[cfg(feature = "std")]
use lira_ui::compile_file_to_lira;
use lira_ui::{
    compile_to_lira_with_loader, resolve_liui_with_loader, LowerOptions, MemoryUiSourceLoader,
    Span, UiSourceLoader,
};
use liravm::VM;

fn compile_and_run_memory(
    name: &str,
    entry_path: &str,
    entry_src: &str,
    loader: &dyn UiSourceLoader,
) -> (VM, HeadlessGuiHost, String, Vec<u8>) {
    let options = LowerOptions {
        entry_fn: "build_ui".to_string(),
        emit_main_app: Some(name.to_string()),
    };
    let lira_source = compile_to_lira_with_loader(entry_path, entry_src, loader, &options)
        .unwrap_or_else(|e| panic!("failed to lower {name}: {e}"));
    let virtual_lira_path = repo_root().join(format!("{name}.liui"));
    let bytecode = lirac::compile_with_imports(virtual_lira_path.to_str().unwrap(), &lira_source)
        .unwrap_or_else(|e| {
            panic!("lirac failed for {name}:\n{e}\n--- generated Lira ---\n{lira_source}")
        });

    let host = HeadlessGuiHost::new();
    let mut vm = liravm::create_vm(&bytecode).expect("bytecode should load");
    vm.set_capture_output(true);
    host.register_on(&mut vm);
    let exit_code = vm
        .run()
        .unwrap_or_else(|e| panic!("VM execution failed for {name}: {e}\n{lira_source}"));
    assert_eq!(exit_code, 0, "expected clean VM exit for {name}");
    (vm, host, lira_source, bytecode)
}

#[cfg(feature = "std")]
fn compile_and_run_fs(
    name: &str,
    entry_path: &std::path::Path,
) -> (VM, HeadlessGuiHost, String, Vec<u8>) {
    let entry_src = std::fs::read_to_string(entry_path).expect("read entry .liui");
    let options = LowerOptions {
        entry_fn: "build_ui".to_string(),
        emit_main_app: Some(name.to_string()),
    };
    let path_str = entry_path.to_str().expect("utf8 path");
    let lira_source = compile_file_to_lira(path_str, &entry_src, &options)
        .unwrap_or_else(|e| panic!("failed to lower {name}: {e}"));
    let bytecode = lirac::compile_with_imports(path_str, &lira_source).unwrap_or_else(|e| {
        panic!("lirac failed for {name}:\n{e}\n--- generated Lira ---\n{lira_source}")
    });

    let host = HeadlessGuiHost::new();
    let mut vm = liravm::create_vm(&bytecode).expect("bytecode should load");
    vm.set_capture_output(true);
    host.register_on(&mut vm);
    let exit_code = vm
        .run()
        .unwrap_or_else(|e| panic!("VM execution failed for {name}: {e}\n{lira_source}"));
    assert_eq!(exit_code, 0, "expected clean VM exit for {name}");
    (vm, host, lira_source, bytecode)
}

// ============================================================================
// Test 1: Component Library (MemoryUiSourceLoader + FsUiSourceLoader + Round-Trip)
// ============================================================================

#[test]
fn e2e_multifile_component_library_with_memory_loader_and_round_trip() {
    let card_src = r#"
component UserCard {
    props {
        cardId: string
        name: string
        role: string = "member"
    }

    state {
        expanded: bool = false
    }

    fn toggle() {
        state.expanded = !state.expanded
    }

    VBox {
        id: ${props.cardId}
        Label {
            id: ${props.cardId + "_title"}
            text: ${props.name + " (" + props.role + ")"}
        }
        Button {
            id: ${props.cardId + "_toggle"}
            text: ${if state.expanded { "Hide" } else { "Show" }}
            onClick: toggle
        }
        @if (state.expanded) {
            VBox {
                @slot {
                    Label { text: "No extra details" }
                }
            }
        }
    }
}
"#;

    let app_src = r#"
import components.card.{UserCard}

Window {
    title: "Directory"
    width: 500
    height: 400

    VBox {
        UserCard {
            cardId: "ada"
            name: "Ada Lovelace"
            role: "admin"

            Label { text: "Author of Note G" }
        }

        UserCard {
            cardId: "grace"
            name: "Grace Hopper"
        }
    }
}
"#;

    let loader = MemoryUiSourceLoader::new().with_file("components/card.liui", card_src);
    let (mut vm, host, _lira, bytecode) =
        compile_and_run_memory("ComponentLibraryMem", "app.liui", app_src, &loader);

    assert_eq!(host.window_title(1), "Directory");
    assert_eq!(
        host.widget_str_prop("ada_title", "text"),
        "Ada Lovelace (admin)"
    );
    assert_eq!(
        host.widget_str_prop("grace_title", "text"),
        "Grace Hopper (member)"
    );
    assert_eq!(host.widget_str_prop("ada_toggle", "text"), "Show");
    assert_eq!(
        host.mounted_texts_under("ada"),
        vec!["Ada Lovelace (admin)"]
    );

    // Expanding Ada's card mounts its slotted child without touching Grace's card.
    host.click(&mut vm, "ada_toggle");
    assert_eq!(host.widget_str_prop("ada_toggle", "text"), "Hide");
    assert_eq!(host.widget_str_prop("grace_toggle", "text"), "Show");
    assert_eq!(
        host.mounted_texts_under("ada"),
        vec!["Ada Lovelace (admin)", "Author of Note G"]
    );
    assert_eq!(
        host.mounted_texts_under("grace"),
        vec!["Grace Hopper (member)"]
    );

    // Expanding Grace's card mounts its default fallback slot content.
    host.click(&mut vm, "grace_toggle");
    assert_eq!(
        host.mounted_texts_under("grace"),
        vec!["Grace Hopper (member)", "No extra details"]
    );

    // Bytecode round-trip: re-load and execute the exact compiled bytes deterministically.
    let program = liravm::bytecode::load(&bytecode).expect("bytecode round-trip load");
    assert!(!program.code.is_empty());
    let host2 = HeadlessGuiHost::new();
    let mut vm2 = liravm::create_vm(&bytecode).expect("reload bytecode");
    host2.register_on(&mut vm2);
    assert_eq!(vm2.run().expect("re-execute bytecode"), 0);
    assert_eq!(
        host2.widget_str_prop("ada_title", "text"),
        "Ada Lovelace (admin)"
    );
    host2.click(&mut vm2, "ada_toggle");
    assert_eq!(
        host2.mounted_texts_under("ada"),
        vec!["Ada Lovelace (admin)", "Author of Note G"]
    );
}

#[cfg(feature = "std")]
#[test]
fn e2e_multifile_component_library_with_fs_loader() {
    let dir = TempDir::new("fs_component_lib");
    dir.write(
        "components/card.liui",
        r#"
component ProfileCard {
    props {
        name: string
    }
    VBox {
        Label { id: "fs_card_name", text: ${"User: " + props.name} }
    }
}
"#,
    );
    let app_path = dir.write(
        "app.liui",
        r#"
import components.card.{ProfileCard}

Window {
    title: "FS App"
    ProfileCard { name: "Linus" }
}
"#,
    );

    let (_vm, host, _lira, _bytecode) = compile_and_run_fs("FsComponentLib", &app_path);
    assert_eq!(host.window_title(1), "FS App");
    assert_eq!(host.widget_str_prop("fs_card_name", "text"), "User: Linus");
}

// ============================================================================
// Test 2: Aliased Component Imports, Built-in Wrapping & Collision Isolation
// ============================================================================

#[test]
fn e2e_aliased_component_imports_interactive_clicks_and_builtin_wrapping() {
    let buttons_src = r##"
import gui.widgets.{Button as NativeButton}

const buttonPad = 10

component IconBadge {
    props {
        symbol: string
        badgeId: string
    }
    Label {
        id: ${props.badgeId}
        text: ${"[" + props.symbol + "]"}
    }
}

component ActionButton {
    props {
        btnId: string
        badgeId: string
        label: string
        onPress: fn() -> void
    }
    HBox {
        padding: buttonPad
        IconBadge { badgeId: ${props.badgeId}, symbol: "+" }
        NativeButton {
            id: ${props.btnId}
            text: ${props.label}
            primary: true
            onClick: props.onPress
        }
    }
}

// Custom component intentionally named `Button` wrapping built-in `Button`.
component Button {
    props {
        btnId: string
        label: string
        onPress: fn() -> void
    }
    Button {
        id: ${props.btnId}
        text: ${"Wrapped: " + props.label}
        style: { backgroundColor: "#007AFF" }
        onClick: props.onPress
    }
}
"##;

    let alt_buttons_src = r#"
component ActionButton {
    props {
        btnId: string
        label: string
        onPress: fn() -> void
    }
    Button {
        id: ${props.btnId}
        text: ${"ALT: " + props.label}
        onClick: props.onPress
    }
}
"#;

    let app_src = r#"
import components.buttons.{ActionButton as PrimaryButton, Button as StyledButton}
import components.alt_buttons.{ActionButton as SecondaryButton}

script {
    @reactive
    class ClickCounts {
        pub var primary: int
        pub var secondary: int
        pub var wrapped: int
        pub var native: int
    }

    let counts = ClickCounts { primary: 0, secondary: 0, wrapped: 0, native: 0 }
}

// Same const name as private `buttonPad` inside `components/buttons.liui`.
const buttonPad = 4

Window {
    title: "Aliased Buttons"

    VBox {
        id: "root_box"
        padding: buttonPad

        Label {
            id: "summary"
            text: ${"p=" + counts.primary + " s=" + counts.secondary + " w=" + counts.wrapped + " n=" + counts.native}
        }

        PrimaryButton {
            btnId: "btn_primary"
            badgeId: "primary_icon"
            label: "Save"
            onPress: || counts.primary += 1
        }

        SecondaryButton {
            btnId: "btn_secondary"
            label: "Cancel"
            onPress: || counts.secondary += 1
        }

        StyledButton {
            btnId: "btn_wrapped"
            label: "Confirm"
            onPress: || counts.wrapped += 1
        }

        // Built-in Button still works alongside `StyledButton`.
        Button {
            id: "btn_native"
            text: "Native"
            onClick: || counts.native += 1
        }
    }
}
"#;

    let loader = MemoryUiSourceLoader::new()
        .with_file("components/buttons.liui", buttons_src)
        .with_file("components/alt_buttons.liui", alt_buttons_src);

    let (mut vm, host, _lira, _bc) =
        compile_and_run_memory("AliasedButtons", "app.liui", app_src, &loader);

    assert_eq!(host.widget_int_prop("root_box", "padding"), 4);
    assert_eq!(host.widget_str_prop("primary_icon", "text"), "[+]");
    assert_eq!(host.widget_str_prop("btn_primary", "text"), "Save");
    assert!(host.widget_bool_prop("btn_primary", "primary"));
    assert_eq!(host.widget_str_prop("btn_secondary", "text"), "ALT: Cancel");
    assert_eq!(
        host.widget_str_prop("btn_wrapped", "text"),
        "Wrapped: Confirm"
    );
    assert_eq!(
        host.widget_style("btn_wrapped", "backgroundColor")
            .as_deref(),
        Some("#007AFF")
    );
    assert_eq!(host.widget_str_prop("summary", "text"), "p=0 s=0 w=0 n=0");

    host.click(&mut vm, "btn_primary");
    host.click(&mut vm, "btn_primary");
    host.click(&mut vm, "btn_secondary");
    host.click(&mut vm, "btn_wrapped");
    host.click(&mut vm, "btn_native");
    assert_eq!(host.widget_str_prop("summary", "text"), "p=2 s=1 w=1 n=1");
}

// ============================================================================
// Test 3: Shared Const Theme, Nested Style Objects, Spreads & Const Aliases
// ============================================================================

#[test]
fn e2e_shared_theme_consts_style_objects_spreads_and_aliases() {
    let theme_src = r##"
export const appVersion = "2.5"

export const theme = {
    colors: {
        primary: "#007AFF"
        surface: "#F2F2F7"
        text: "#1C1C1E"
    }
    spacing: {
        md: 16
    }
    typography: {
        h1: {
            fontSize: 32
            fontWeight: "bold"
        }
    }
}

export const cardStyle = {
    borderRadius: 8
    padding: 12
}
"##;

    let banner_src = r#"
import theme.{theme, cardStyle}

component Banner {
    props {
        heading: string
    }
    VBox {
        id: "banner_box"
        padding: theme.spacing.md
        style: {
            ...cardStyle
            backgroundColor: theme.colors.primary
        }
        Label {
            id: "banner_heading"
            text: ${props.heading}
            style: theme.typography.h1
        }
    }
}
"#;

    let app_src = r#"
import theme.{theme as appTheme, appVersion as ver}
import components.banner.{Banner}

Window {
    title: "Themed App"

    VBox {
        id: "themed_root"
        padding: appTheme.spacing.md
        style: {
            backgroundColor: appTheme.colors.surface
        }

        Banner { heading: "Welcome" }

        Label {
            id: "ver_label"
            text: ${"v" + ver + " " + appTheme.colors.text}
            style: { color: appTheme.colors.text }
        }
    }
}
"#;

    let loader = MemoryUiSourceLoader::new()
        .with_file("theme.liui", theme_src)
        .with_file("components/banner.liui", banner_src);

    let (_vm, host, _lira, _bc) =
        compile_and_run_memory("SharedTheme", "app.liui", app_src, &loader);

    assert_eq!(host.widget_int_prop("themed_root", "padding"), 16);
    assert_eq!(
        host.widget_style("themed_root", "backgroundColor")
            .as_deref(),
        Some("#F2F2F7")
    );
    assert_eq!(host.widget_int_prop("banner_box", "padding"), 16);
    assert_eq!(
        host.widget_style("banner_box", "borderRadius").as_deref(),
        Some("8")
    );
    assert_eq!(
        host.widget_style("banner_box", "padding").as_deref(),
        Some("12")
    );
    assert_eq!(
        host.widget_style("banner_box", "backgroundColor")
            .as_deref(),
        Some("#007AFF")
    );
    assert_eq!(
        host.widget_style("banner_heading", "fontSize").as_deref(),
        Some("32")
    );
    assert_eq!(
        host.widget_style("banner_heading", "fontWeight").as_deref(),
        Some("bold")
    );
    assert_eq!(host.widget_str_prop("ver_label", "text"), "v2.5 #1C1C1E");
    assert_eq!(
        host.widget_style("ver_label", "color").as_deref(),
        Some("#1C1C1E")
    );
}

// ============================================================================
// Test 4: Transitive `.liui` Imports + `mod.liui` + Private Helper Isolation
// ============================================================================

#[test]
fn e2e_transitive_and_mod_liui_imports_without_namespace_leakage() {
    let badge_mod_src = r#"
component Dot {
    Label { id: "badge_dot", text: "BADGE-DOT" }
}

component StatusBadge {
    props {
        status: string
    }
    HBox {
        Dot {}
        Label { id: "badge_status", text: ${props.status} }
    }
}
"#;

    let home_page_src = r#"
import components.badge.{StatusBadge}

component HomePage {
    props {
        heading: string
    }
    VBox {
        Label { id: "home_heading", text: ${props.heading} }
        StatusBadge { status: "ONLINE" }
    }
}
"#;

    let app_src = r#"
import pages.home.{HomePage}

// Local `Dot` must NOT collide with `components/badge/mod.liui`'s private `Dot`.
component Dot {
    Label { id: "app_dot", text: "APP-DOT" }
}

Window {
    title: "Transitive"
    VBox {
        HomePage { heading: "Dashboard" }
        Dot {}
    }
}
"#;

    let loader = MemoryUiSourceLoader::new()
        .with_file("components/badge/mod.liui", badge_mod_src)
        .with_file("pages/home.liui", home_page_src);

    let (_vm, host, _lira, _bc) =
        compile_and_run_memory("TransitiveMod", "app.liui", app_src, &loader);

    assert_eq!(host.widget_str_prop("home_heading", "text"), "Dashboard");
    assert_eq!(host.widget_str_prop("badge_dot", "text"), "BADGE-DOT");
    assert_eq!(host.widget_str_prop("badge_status", "text"), "ONLINE");
    assert_eq!(host.widget_str_prop("app_dot", "text"), "APP-DOT");
}

// ============================================================================
// Test 5: Diamond Imports (Shared Component, Const, and Script Deduplication)
// ============================================================================

#[test]
fn e2e_diamond_imports_no_duplicates_and_independent_state() {
    let shared_src = r##"
script {
    fn wrap_tag(s: string) -> string {
        return "[" + s + "]"
    }
}

export const accent = "#5856D6"

component Pill {
    props {
        pillId: string
        name: string
    }
    state {
        clicks: int = 0
    }
    Button {
        id: ${props.pillId}
        text: ${wrap_tag(props.name) + " " + state.clicks}
        style: { backgroundColor: accent }
        onClick: || state.clicks += 1
    }
}
"##;

    let left_src = r#"
import shared.{Pill, accent}

component LeftPanel {
    VBox {
        Label { id: "left_color", text: ${accent} }
        Pill { pillId: "left_pill", name: "Left" }
    }
}
"#;

    let right_src = r#"
import shared.{Pill as RightPill, accent as rightAccent}

component RightPanel {
    VBox {
        Label { id: "right_color", text: ${rightAccent} }
        RightPill { pillId: "right_pill", name: "Right" }
    }
}
"#;

    let app_src = r#"
import panels.left.{LeftPanel}
import panels.right.{RightPanel}
import shared.{Pill as TopPill}

Window {
    title: "Diamond"
    VBox {
        TopPill { pillId: "top_pill", name: "Top" }
        LeftPanel {}
        RightPanel {}
    }
}
"#;

    let loader = MemoryUiSourceLoader::new()
        .with_file("shared.liui", shared_src)
        .with_file("panels/left.liui", left_src)
        .with_file("panels/right.liui", right_src);

    let merged = resolve_liui_with_loader("app.liui", app_src, &loader).expect("diamond resolve");
    assert_eq!(merged.scripts.len(), 1, "shared script must not duplicate");
    assert_eq!(merged.consts.len(), 1, "shared const must not duplicate");
    assert_eq!(
        merged.components.len(),
        3,
        "Pill + LeftPanel + RightPanel must each appear exactly once"
    );

    let (mut vm, host, _lira, _bc) =
        compile_and_run_memory("DiamondApp", "app.liui", app_src, &loader);

    assert_eq!(host.widget_str_prop("left_color", "text"), "#5856D6");
    assert_eq!(host.widget_str_prop("right_color", "text"), "#5856D6");
    assert_eq!(host.widget_str_prop("top_pill", "text"), "[Top] 0");
    assert_eq!(host.widget_str_prop("left_pill", "text"), "[Left] 0");
    assert_eq!(host.widget_str_prop("right_pill", "text"), "[Right] 0");
    assert_eq!(
        host.widget_style("right_pill", "backgroundColor")
            .as_deref(),
        Some("#5856D6")
    );

    host.click(&mut vm, "left_pill");
    host.click(&mut vm, "top_pill");
    host.click(&mut vm, "top_pill");

    assert_eq!(host.widget_str_prop("top_pill", "text"), "[Top] 2");
    assert_eq!(host.widget_str_prop("left_pill", "text"), "[Left] 1");
    assert_eq!(host.widget_str_prop("right_pill", "text"), "[Right] 0");
}

// ============================================================================
// Test 6: Mixed `.liui` Components + `.li` Reactive State + Subdir Rebasing
// ============================================================================

#[cfg(feature = "std")]
#[test]
fn e2e_mixed_liui_components_and_reactive_lira_state_with_subdir_rebasing() {
    let dir = TempDir::new("mixed_liui_and_li");

    dir.write(
        "state.li",
        r#"
@reactive
pub class CounterStore {
    pub var count: int

    pub fn inc(self) {
        self.count += 1
    }

    pub fn add(self, delta: int) {
        self.count += delta
    }
}

pub var store = CounterStore { count: 5 }
"#,
    );

    // Subdirectory `.li` helper imported with a relative path from `components/counter_card.liui`.
    dir.write(
        "components/format_helper.li",
        r#"
pub fn format_badge(n: int) -> string {
    return "Total=" + n
}
"#,
    );

    dir.write(
        "components/counter_card.liui",
        r#"
import state
import format_helper.{format_badge}

component CounterCard {
    props {
        step: int = 1
    }
    VBox {
        Label {
            id: "card_badge"
            text: ${format_badge(store.count)}
        }
        Button {
            id: "card_inc_btn"
            text: ${"+" + props.step}
            onClick: || store.add(props.step)
        }
    }
}
"#,
    );

    let app_path = dir.write(
        "app.liui",
        r#"
import state
import components.counter_card.{CounterCard}

Window {
    title: "Mixed Reactive"
    VBox {
        Label {
            id: "app_count"
            text: ${"App: " + store.count}
        }
        CounterCard { step: 3 }
        Button {
            id: "app_inc_btn"
            text: "+1"
            onClick: || store.inc()
        }
    }
}
"#,
    );

    let (mut vm, host, _lira, _bc) = compile_and_run_fs("MixedReactive", &app_path);

    assert_eq!(host.widget_str_prop("app_count", "text"), "App: 5");
    assert_eq!(host.widget_str_prop("card_badge", "text"), "Total=5");

    // Clicking inside the imported `.liui` component updates shared `@reactive` `.li` state
    // and reactively updates BOTH the component and the parent app view.
    host.click(&mut vm, "card_inc_btn");
    assert_eq!(host.widget_str_prop("app_count", "text"), "App: 8");
    assert_eq!(host.widget_str_prop("card_badge", "text"), "Total=8");

    host.click(&mut vm, "app_inc_btn");
    assert_eq!(host.widget_str_prop("app_count", "text"), "App: 9");
    assert_eq!(host.widget_str_prop("card_badge", "text"), "Total=9");
}

// ============================================================================
// Test 7: Whole-Module `.liui` Import + Ignored Library Preview `root`
// ============================================================================

#[test]
fn e2e_whole_module_import_ignores_imported_library_root() {
    let kit_src = r#"
export const kitName = "LiraKit"

component KitLabel {
    props {
        msg: string
    }
    Label {
        id: "kit_lbl"
        text: ${kitName + ": " + props.msg}
    }
}

// Standalone preview root in the library file must be ignored when imported.
Window {
    title: "Preview Window Should Be Ignored"
    KitLabel { msg: "Preview" }
}
"#;

    let app_src = r#"
import ui_kit

Window {
    title: "Production App"
    VBox {
        Label { id: "kit_ver", text: ${kitName} }
        KitLabel { msg: "Live" }
    }
}
"#;

    let loader = MemoryUiSourceLoader::new().with_file("ui_kit.liui", kit_src);
    let (_vm, host, _lira, _bc) =
        compile_and_run_memory("WholeModuleKit", "app.liui", app_src, &loader);

    assert_eq!(host.window_title(1), "Production App");
    assert_eq!(host.widget_str_prop("kit_ver", "text"), "LiraKit");
    assert_eq!(host.widget_str_prop("kit_lbl", "text"), "LiraKit: Live");
}

// ============================================================================
// Test 8: Negative Diagnostics & Exact Spans
// ============================================================================

#[test]
fn error_circular_liui_import_mutual_and_self_have_exact_spans() {
    // Mutual cycle: a.liui -> b.liui -> a.liui
    let loader = MemoryUiSourceLoader::new()
        .with_file("a.liui", "import b.{B}\ncomponent A { B {} }\n")
        .with_file(
            "b.liui",
            "// line 1\n// line 2\nimport a.{A}\ncomponent B { A {} }\n",
        );

    let err = resolve_liui_with_loader("a.liui", "import b.{B}\ncomponent A { B {} }\n", &loader)
        .unwrap_err();
    assert_eq!(err.span(), Span::new(3, 1));
    assert!(
        err.message.contains("Circular .liui import detected"),
        "unexpected error: {err}"
    );
    assert!(err.message.contains("a.liui -> b.liui -> a.liui"));

    // Self cycle: self_mod.liui -> self_mod.liui
    let self_src = "\nimport self_mod.{S}\ncomponent S { Label { text: \"x\" } }\n";
    let self_loader = MemoryUiSourceLoader::new().with_file("self_mod.liui", self_src);
    let self_err = resolve_liui_with_loader("self_mod.liui", self_src, &self_loader).unwrap_err();
    assert_eq!(self_err.span(), Span::new(2, 1));
    assert!(self_err.message.contains("Circular .liui import detected"));
    assert!(self_err.message.contains("self_mod.liui -> self_mod.liui"));
}

#[test]
fn error_missing_symbol_in_selective_liui_import_reports_item_span() {
    let loader = MemoryUiSourceLoader::new().with_file(
        "components/card.liui",
        "component UserCard { Label { text: \"ok\" } }\n",
    );

    let app_src =
        "// header\nimport components.card.{UserCard, GhostWidget}\nVBox { UserCard {} }\n";
    let err = compile_to_lira_with_loader("app.liui", app_src, &loader, &LowerOptions::default())
        .unwrap_err();
    assert_eq!(err.span(), Span::new(2, 35));
    assert_eq!(
        err.message,
        "Symbol 'GhostWidget' not found in .liui module 'components.card'"
    );
}

#[test]
fn error_parse_error_in_imported_liui_file_preserves_file_and_span() {
    let broken_src = "component Broken {\n    props {\n        label: string\n    Label { text: \"missing brace\" }\n}\n";
    let loader = MemoryUiSourceLoader::new().with_file("components/broken.liui", broken_src);
    let app_src = "import components.broken.{Broken}\nVBox { Broken { label: \"x\" } }\n";

    let err = compile_to_lira_with_loader("app.liui", app_src, &loader, &LowerOptions::default())
        .unwrap_err();
    assert_eq!(
        err.line, 4,
        "expected parse error on line 4 of broken.liui: {err}"
    );
    assert!(
        err.message.contains("components/broken.liui"),
        "expected imported path in error message: {err}"
    );
}

#[test]
fn error_duplicate_conflicting_imports_and_alias_isolation() {
    let loader = MemoryUiSourceLoader::new()
        .with_file("a.liui", "component Btn { Label { text: \"a\" } }\n")
        .with_file("b.liui", "component Btn { Label { text: \"b\" } }\n");

    // Conflicting imports binding the same local name `Btn`.
    let conflict_src = "import a.{Btn}\nimport b.{Btn}\nVBox { Btn {} }\n";
    let conflict_err = resolve_liui_with_loader("app.liui", conflict_src, &loader).unwrap_err();
    assert_eq!(conflict_err.span(), Span::new(2, 11));
    assert!(conflict_err
        .message
        .contains("Duplicate imported symbol 'Btn'"));

    // Local declaration colliding with imported symbol.
    let shadow_src =
        "import a.{Btn}\ncomponent Btn { Label { text: \"local\" } }\nVBox { Btn {} }\n";
    let shadow_err = resolve_liui_with_loader("app.liui", shadow_src, &loader).unwrap_err();
    assert_eq!(shadow_err.span(), Span::new(2, 1));
    assert!(shadow_err
        .message
        .contains("conflicts with imported symbol"));

    // Original un-aliased name must NOT remain bound after `as Alias`.
    let unaliased_src = "import a.{Btn as PrimaryBtn}\nVBox {\n    Btn {}\n}\n";
    let unaliased_err =
        compile_to_lira_with_loader("app.liui", unaliased_src, &loader, &LowerOptions::default())
            .unwrap_err();
    assert_eq!(unaliased_err.span(), Span::new(3, 5));
    assert!(unaliased_err.message.contains("Btn"));
}

#[test]
fn e2e_nested_entry_dir_const_defaults_spread_and_local_shadowing() {
    let loader = MemoryUiSourceLoader::new()
        .with_file(
            "/virtual/ui/theme.liui",
            r#"
export const defaultStep = 5
export const prefix = "VAL:"
export const btnSize = {
    width: 140
    height: 40
}
"#,
        )
        .with_file(
            "/virtual/ui/components/badge.liui",
            r#"
component MiniTag {
    props { text: string }
    Label { id: "mini_tag", text: ${props.text} }
}
"#,
        )
        .with_file(
            "/virtual/ui/components/stepper.liui",
            r#"
import theme.{defaultStep, prefix, btnSize}
import badge.{MiniTag}

component Stepper {
    props {
        step: int = defaultStep
    }
    state {
        count: int = defaultStep
        shadowCheck: string = ""
    }
    computed {
        display: string = prefix + state.count
    }
    fn bump() {
        let prefix = "LOCAL:"
        state.shadowCheck = prefix + props.step
        state.count += props.step
    }
    VBox {
        MiniTag { text: ${prefix + "ready"} }
        Label { id: "step_display", text: ${computed.display} }
        Label { id: "step_shadow", text: ${state.shadowCheck} }
        Button {
            ...btnSize
            id: "step_btn"
            text: "Bump"
            onClick: bump
        }
    }
}
"#,
        );

    let app_src = r#"
import components.stepper.{Stepper}

Window {
    title: "Nested Virtual"
    Stepper {}
}
"#;

    let (mut vm, host, _lira, _bc) =
        compile_and_run_memory("NestedVirtual", "/virtual/ui/app.liui", app_src, &loader);

    assert_eq!(host.widget_str_prop("mini_tag", "text"), "VAL:ready");
    assert_eq!(host.widget_str_prop("step_display", "text"), "VAL:5");
    assert_eq!(host.widget_int_prop("step_btn", "width"), 140);
    assert_eq!(host.widget_int_prop("step_btn", "height"), 40);

    host.click(&mut vm, "step_btn");
    assert_eq!(host.widget_str_prop("step_display", "text"), "VAL:10");
    assert_eq!(host.widget_str_prop("step_shadow", "text"), "LOCAL:5");
}

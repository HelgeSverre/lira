//! Code generator lowering declarative `.liui` ASTs into strictly-typed,
//! reactive Lira source code targeting `gui.core`, `gui.widgets`, and
//! `std.reactive`.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt::Write;

use crate::ast::{
    BindingModifier, ComponentDecl, ConstDecl, Element, ForDirective, FragmentDirective,
    IfDirective, ImportDecl, LifecycleKind, LiuiFile, Node, ObjectEntry, PropDecl, Property,
    PropertyKind, PropertyValue, SlotDirective, Span, SpreadExpr, WhenDirective,
};
use crate::error::{UiError, UiResult};
use crate::parser::parse;

/// Configuration options for lowering a `.liui` AST to Lira source code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LowerOptions {
    /// Name of the generated builder function when the file has a root element.
    /// Defaults to `"build_ui"`.
    pub entry_fn: String,
    /// When `Some(app_name)` and the file has a root element, emit a `fn main()`
    /// entrypoint that creates `App.new(app_name)`, builds and shows the window,
    /// and invokes `app.run()`.
    pub emit_main_app: Option<String>,
}

impl Default for LowerOptions {
    fn default() -> Self {
        Self {
            entry_fn: String::from("build_ui"),
            emit_main_app: None,
        }
    }
}

/// Lower a parsed [`LiuiFile`] AST to Lira source code using default options.
pub fn lower_to_lira(file: &LiuiFile) -> UiResult<String> {
    lower_to_lira_with_options(file, &LowerOptions::default())
}

/// Lower a parsed [`LiuiFile`] AST to Lira source code with explicit options.
pub fn lower_to_lira_with_options(file: &LiuiFile, options: &LowerOptions) -> UiResult<String> {
    if !is_valid_lira_ident(&options.entry_fn) || is_lira_keyword(&options.entry_fn) {
        return Err(UiError::at(
            1,
            1,
            format!(
                "Invalid entry function name '{}': expected a valid Lira identifier",
                options.entry_fn
            ),
        ));
    }

    let analysis = FileAnalysis::analyze(file)?;
    let mut codegen = Codegen::new(file, options, analysis);
    codegen.emit_file()
}

/// Parse a `.liui` source string and lower it to Lira source code using default options.
pub fn compile_to_lira(source: &str) -> UiResult<String> {
    let file = parse(source)?;
    lower_to_lira(&file)
}

/// Parse a `.liui` source string and lower it to Lira source code with explicit options.
pub fn compile_to_lira_with_options(source: &str, options: &LowerOptions) -> UiResult<String> {
    let file = parse(source)?;
    lower_to_lira_with_options(&file, options)
}

// =============================================================================
// Built-in Widget Metadata (exact match to stdlib/gui/widgets.li)
// =============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WidgetKind {
    VBox,
    HBox,
    Grid,
    ScrollView,
    Panel,
    Card,
    Spacer,
    Divider,
    Overlay,
    Modal,
    Fragment,
    Label,
    Image,
    ProgressBar,
    Button,
    TextField,
    Checkbox,
    Slider,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PropType {
    String,
    Int,
    Float,
    Bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PropTarget {
    Method { name: &'static str, ty: PropType },
    Generic { key: String, ty: PropType },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EventMethod {
    Direct(&'static str),
    GenericEvent(&'static str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct EventSpec {
    method: EventMethod,
    param_types: &'static [&'static str],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TwoWayKind {
    TextField,
    Checkbox,
    Slider,
}

impl WidgetKind {
    fn from_name(name: &str) -> Option<Self> {
        match name {
            "VBox" => Some(Self::VBox),
            "HBox" => Some(Self::HBox),
            "Grid" => Some(Self::Grid),
            "ScrollView" => Some(Self::ScrollView),
            "Panel" => Some(Self::Panel),
            "Card" => Some(Self::Card),
            "Spacer" => Some(Self::Spacer),
            "Divider" => Some(Self::Divider),
            "Overlay" => Some(Self::Overlay),
            "Modal" => Some(Self::Modal),
            "Fragment" => Some(Self::Fragment),
            "Label" => Some(Self::Label),
            "Image" => Some(Self::Image),
            "ProgressBar" => Some(Self::ProgressBar),
            "Button" => Some(Self::Button),
            "TextField" => Some(Self::TextField),
            "Checkbox" => Some(Self::Checkbox),
            "Slider" => Some(Self::Slider),
            _ => None,
        }
    }

    const fn display_name(self) -> &'static str {
        match self {
            Self::VBox => "VBox",
            Self::HBox => "HBox",
            Self::Grid => "Grid",
            Self::ScrollView => "ScrollView",
            Self::Panel => "Panel",
            Self::Card => "Card",
            Self::Spacer => "Spacer",
            Self::Divider => "Divider",
            Self::Overlay => "Overlay",
            Self::Modal => "Modal",
            Self::Fragment => "Fragment",
            Self::Label => "Label",
            Self::Image => "Image",
            Self::ProgressBar => "ProgressBar",
            Self::Button => "Button",
            Self::TextField => "TextField",
            Self::Checkbox => "Checkbox",
            Self::Slider => "Slider",
        }
    }

    const fn is_container(self) -> bool {
        matches!(
            self,
            Self::VBox
                | Self::HBox
                | Self::Grid
                | Self::ScrollView
                | Self::Panel
                | Self::Card
                | Self::Overlay
                | Self::Modal
                | Self::Fragment
        )
    }

    fn lookup_prop(self, prop: &str) -> Option<PropTarget> {
        // Common BaseWidget properties.
        match prop {
            "id" => {
                return Some(PropTarget::Method {
                    name: "set_id",
                    ty: PropType::String,
                })
            }
            "visible" => {
                return Some(PropTarget::Method {
                    name: "set_visible",
                    ty: PropType::Bool,
                })
            }
            "enabled" => {
                return Some(PropTarget::Method {
                    name: "set_enabled",
                    ty: PropType::Bool,
                })
            }
            "width" => {
                return Some(PropTarget::Method {
                    name: "set_width",
                    ty: PropType::Int,
                })
            }
            "height" => {
                return Some(PropTarget::Method {
                    name: "set_height",
                    ty: PropType::Int,
                })
            }
            "opacity" => {
                return Some(PropTarget::Method {
                    name: "set_opacity",
                    ty: PropType::Float,
                })
            }
            "key" => {
                return Some(PropTarget::Generic {
                    key: String::from("key"),
                    ty: PropType::String,
                })
            }
            _ => {}
        }

        // Common ContainerWidget properties.
        if self.is_container() && prop == "padding" {
            return Some(PropTarget::Method {
                name: "set_padding",
                ty: PropType::Int,
            });
        }

        // Widget-specific properties.
        match (self, prop) {
            (Self::VBox | Self::HBox, "spacing") => Some(PropTarget::Method {
                name: "set_spacing",
                ty: PropType::Int,
            }),
            (Self::VBox | Self::HBox, "align") => Some(PropTarget::Method {
                name: "set_align",
                ty: PropType::String,
            }),
            (Self::VBox | Self::HBox, "justify") => Some(PropTarget::Method {
                name: "set_justify",
                ty: PropType::String,
            }),
            (Self::Grid, "columns") => Some(PropTarget::Method {
                name: "set_columns",
                ty: PropType::Int,
            }),
            (Self::Grid, "rowGap" | "row_gap") => Some(PropTarget::Method {
                name: "set_row_gap",
                ty: PropType::Int,
            }),
            (Self::Grid, "columnGap" | "column_gap") => Some(PropTarget::Method {
                name: "set_column_gap",
                ty: PropType::Int,
            }),
            (Self::ScrollView, "direction") => Some(PropTarget::Method {
                name: "set_direction",
                ty: PropType::String,
            }),
            (Self::Panel | Self::Card | Self::Modal, "title") => Some(PropTarget::Method {
                name: "set_title",
                ty: PropType::String,
            }),
            (Self::Card, "elevation") => Some(PropTarget::Method {
                name: "set_elevation",
                ty: PropType::Int,
            }),
            (Self::Spacer, "size") => Some(PropTarget::Method {
                name: "set_size",
                ty: PropType::Int,
            }),
            (Self::Divider, "orientation") => Some(PropTarget::Method {
                name: "set_orientation",
                ty: PropType::String,
            }),
            (Self::Divider, "thickness") => Some(PropTarget::Method {
                name: "set_thickness",
                ty: PropType::Int,
            }),
            (Self::Overlay, "alignment") => Some(PropTarget::Method {
                name: "set_alignment",
                ty: PropType::String,
            }),
            (Self::Modal, "open") => Some(PropTarget::Method {
                name: "set_open",
                ty: PropType::Bool,
            }),
            (Self::Label, "text" | "content") => Some(PropTarget::Method {
                name: "set_text",
                ty: PropType::String,
            }),
            (Self::Label, "fontSize" | "font_size") => Some(PropTarget::Method {
                name: "set_font_size",
                ty: PropType::Int,
            }),
            (Self::Label, "color") => Some(PropTarget::Method {
                name: "set_color",
                ty: PropType::String,
            }),
            (Self::Image, "src" | "source") => Some(PropTarget::Method {
                name: "set_source",
                ty: PropType::String,
            }),
            (Self::Image, "alt") => Some(PropTarget::Method {
                name: "set_alt",
                ty: PropType::String,
            }),
            (Self::Image, "fit") => Some(PropTarget::Method {
                name: "set_fit",
                ty: PropType::String,
            }),
            (Self::ProgressBar, "value") => Some(PropTarget::Method {
                name: "set_value",
                ty: PropType::Float,
            }),
            (Self::ProgressBar, "min") => Some(PropTarget::Method {
                name: "set_min",
                ty: PropType::Float,
            }),
            (Self::ProgressBar, "max") => Some(PropTarget::Method {
                name: "set_max",
                ty: PropType::Float,
            }),
            (Self::ProgressBar, "indeterminate") => Some(PropTarget::Method {
                name: "set_indeterminate",
                ty: PropType::Bool,
            }),
            (Self::Button, "text" | "label") => Some(PropTarget::Method {
                name: "set_text",
                ty: PropType::String,
            }),
            (Self::Button, "variant") => Some(PropTarget::Method {
                name: "set_variant",
                ty: PropType::String,
            }),
            (Self::Button, "primary") => Some(PropTarget::Generic {
                key: String::from("primary"),
                ty: PropType::Bool,
            }),
            (Self::TextField, "text" | "value") => Some(PropTarget::Method {
                name: "set_text",
                ty: PropType::String,
            }),
            (Self::TextField, "placeholder") => Some(PropTarget::Method {
                name: "set_placeholder",
                ty: PropType::String,
            }),
            (Self::TextField, "readonly" | "readOnly") => Some(PropTarget::Method {
                name: "set_readonly",
                ty: PropType::Bool,
            }),
            (Self::Checkbox, "label" | "text") => Some(PropTarget::Method {
                name: "set_label",
                ty: PropType::String,
            }),
            (Self::Checkbox, "checked" | "value") => Some(PropTarget::Method {
                name: "set_checked",
                ty: PropType::Bool,
            }),
            (Self::Slider, "min") => Some(PropTarget::Method {
                name: "set_min",
                ty: PropType::Float,
            }),
            (Self::Slider, "max") => Some(PropTarget::Method {
                name: "set_max",
                ty: PropType::Float,
            }),
            (Self::Slider, "step") => Some(PropTarget::Method {
                name: "set_step",
                ty: PropType::Float,
            }),
            (Self::Slider, "value") => Some(PropTarget::Method {
                name: "set_value",
                ty: PropType::Float,
            }),
            _ => None,
        }
    }

    fn lookup_event(self, prop: &str) -> Option<EventSpec> {
        match (self, prop) {
            (Self::Button, "onClick") => Some(EventSpec {
                method: EventMethod::Direct("on_click"),
                param_types: &[],
            }),
            (Self::TextField, "onInput" | "onChange") => Some(EventSpec {
                method: EventMethod::Direct("on_change"),
                param_types: &["string"],
            }),
            (Self::TextField, "onSubmit") => Some(EventSpec {
                method: EventMethod::Direct("on_submit"),
                param_types: &[],
            }),
            (Self::Checkbox, "onChange") => Some(EventSpec {
                method: EventMethod::Direct("on_change"),
                param_types: &["bool"],
            }),
            (Self::Slider, "onChange" | "onInput") => Some(EventSpec {
                method: EventMethod::Direct("on_change"),
                param_types: &["float"],
            }),
            (Self::Modal, "onClose") => Some(EventSpec {
                method: EventMethod::Direct("on_close"),
                param_types: &[],
            }),
            (_, "onFocus") => Some(EventSpec {
                method: EventMethod::Direct("on_focus"),
                param_types: &[],
            }),
            (_, "onBlur") => Some(EventSpec {
                method: EventMethod::Direct("on_blur"),
                param_types: &[],
            }),
            (_, "onClick") => Some(EventSpec {
                method: EventMethod::GenericEvent("click"),
                param_types: &[],
            }),
            _ => None,
        }
    }

    fn two_way_kind(self, prop: &str) -> Option<TwoWayKind> {
        match (self, prop) {
            (Self::TextField, "value" | "text") => Some(TwoWayKind::TextField),
            (Self::Checkbox, "checked" | "value") => Some(TwoWayKind::Checkbox),
            (Self::Slider, "value") => Some(TwoWayKind::Slider),
            _ => None,
        }
    }
}

// =============================================================================
// Pre-Pass Analysis
// =============================================================================

#[derive(Debug)]
struct ComponentInfo {
    props: Vec<PropDecl>,
    computed_names: BTreeSet<String>,
    has_default_slot: bool,
    named_slots: Vec<String>,
}

#[derive(Debug)]
struct FileAnalysis<'a> {
    uses_reactive: bool,
    needs_cleanups_helper: bool,
    widget_aliases: BTreeMap<String, WidgetKind>,
    imported_elements: BTreeMap<String, String>,
    components: BTreeMap<String, ComponentInfo>,
    const_objects: BTreeMap<String, &'a [ObjectEntry]>,
    used_element_names: BTreeSet<String>,
}

impl<'a> FileAnalysis<'a> {
    fn analyze(file: &'a LiuiFile) -> UiResult<Self> {
        let mut analysis = Self {
            uses_reactive: false,
            needs_cleanups_helper: false,
            widget_aliases: BTreeMap::new(),
            imported_elements: BTreeMap::new(),
            components: BTreeMap::new(),
            const_objects: BTreeMap::new(),
            used_element_names: BTreeSet::new(),
        };

        // Collect element names referenced across the file.
        if let Some(root) = &file.root {
            analysis.scan_element(root);
        }
        for comp in &file.components {
            for node in &comp.template {
                analysis.scan_node(node);
            }
        }

        // Scan scripts for reactive usage.
        for script in &file.scripts {
            if script_uses_reactive(&script.source) {
                analysis.uses_reactive = true;
            }
        }

        // Record top-level const objects for style resolution and spreads.
        for decl in &file.consts {
            if let PropertyValue::Object(entries) = &decl.value {
                analysis
                    .const_objects
                    .insert(decl.name.clone(), entries.as_slice());
            }
        }

        // Inspect imports for widget aliases and external component symbols.
        for imp in &file.imports {
            let is_gui_widgets = is_gui_widgets_import(imp);
            let is_std_reactive = is_std_reactive_import(imp);
            if is_std_reactive {
                analysis.uses_reactive = true;
            }
            if let Some(items) = &imp.items {
                for item in items {
                    let local_name = item.alias.as_deref().unwrap_or(&item.name);
                    if is_gui_widgets {
                        if let Some(kind) = WidgetKind::from_name(&item.name) {
                            if item.alias.is_some() {
                                analysis.widget_aliases.insert(local_name.to_string(), kind);
                            }
                        }
                    } else if analysis.used_element_names.contains(local_name) {
                        analysis
                            .imported_elements
                            .insert(local_name.to_string(), item.name.clone());
                    }
                }
            }
        }

        // Inspect component declarations.
        for comp in &file.components {
            if analysis.components.contains_key(&comp.name) {
                return Err(UiError::new(
                    comp.span,
                    format!("Duplicate component declaration '{}'", comp.name),
                ));
            }
            if !comp.props.is_empty() || !comp.state.is_empty() || !comp.computed.is_empty() {
                analysis.uses_reactive = true;
            }
            let mut has_default_slot = false;
            let mut named_slots_set = BTreeSet::new();
            collect_component_slots(&comp.template, &mut has_default_slot, &mut named_slots_set);
            let computed_names = comp.computed.iter().map(|c| c.name.clone()).collect();
            analysis.components.insert(
                comp.name.clone(),
                ComponentInfo {
                    props: comp.props.clone(),
                    computed_names,
                    has_default_slot,
                    named_slots: named_slots_set.into_iter().collect(),
                },
            );
        }

        Ok(analysis)
    }

    fn scan_node(&mut self, node: &Node) {
        match node {
            Node::Element(el) => self.scan_element(el),
            Node::If(dir) => {
                self.uses_reactive = true;
                self.needs_cleanups_helper = true;
                for n in &dir.then_branch {
                    self.scan_node(n);
                }
                for branch in &dir.else_if_branches {
                    for n in &branch.body {
                        self.scan_node(n);
                    }
                }
                if let Some(else_branch) = &dir.else_branch {
                    for n in else_branch {
                        self.scan_node(n);
                    }
                }
            }
            Node::For(dir) => {
                self.uses_reactive = true;
                self.needs_cleanups_helper = true;
                for n in &dir.body {
                    self.scan_node(n);
                }
            }
            Node::When(dir) => {
                self.uses_reactive = true;
                self.needs_cleanups_helper = true;
                for arm in &dir.arms {
                    self.scan_node(&arm.body);
                }
            }
            Node::Slot(dir) => {
                for n in &dir.children {
                    self.scan_node(n);
                }
            }
            Node::Fragment(dir) => {
                if let Some(key) = &dir.key {
                    self.scan_value(key);
                }
                for n in &dir.children {
                    self.scan_node(n);
                }
            }
            Node::Expr(_) => {
                self.uses_reactive = true;
            }
        }
    }

    fn scan_element(&mut self, el: &Element) {
        self.used_element_names.insert(el.name.clone());
        for prop in &el.properties {
            match &prop.kind {
                PropertyKind::Named { value, .. } => self.scan_value(value),
                PropertyKind::Spread(SpreadExpr::Binding(_)) => {
                    self.uses_reactive = true;
                }
                PropertyKind::Spread(SpreadExpr::Reference(_)) => {}
            }
        }
        for child in &el.children {
            self.scan_node(child);
        }
    }

    fn scan_value(&mut self, val: &PropertyValue) {
        match val {
            PropertyValue::Binding(_) | PropertyValue::TwoWayBinding { .. } => {
                self.uses_reactive = true;
            }
            PropertyValue::Object(entries) => {
                for entry in entries {
                    match entry {
                        ObjectEntry::Pair { value, .. } => self.scan_value(value),
                        ObjectEntry::Spread {
                            spread: SpreadExpr::Binding(_),
                            ..
                        } => {
                            self.uses_reactive = true;
                        }
                        ObjectEntry::Spread { .. } => {}
                    }
                }
            }
            PropertyValue::Array(items) => {
                for item in items {
                    self.scan_value(item);
                }
            }
            PropertyValue::Element(el) => self.scan_element(el),
            PropertyValue::String(_)
            | PropertyValue::Int(_)
            | PropertyValue::Float(_)
            | PropertyValue::Bool(_)
            | PropertyValue::Null
            | PropertyValue::Lambda(_)
            | PropertyValue::Reference(_) => {}
        }
    }

    fn resolve_const_object(&self, path: &str) -> Option<&'a [ObjectEntry]> {
        let mut segments = path.split('.');
        let first = segments.next()?;
        let mut current = *self.const_objects.get(first)?;
        for seg in segments {
            let mut found = None;
            for entry in current {
                if let ObjectEntry::Pair {
                    key,
                    value: PropertyValue::Object(nested),
                    ..
                } = entry
                {
                    if key == seg {
                        found = Some(nested.as_slice());
                    }
                }
            }
            current = found?;
        }
        Some(current)
    }
}

fn collect_component_slots(nodes: &[Node], has_default: &mut bool, named: &mut BTreeSet<String>) {
    for node in nodes {
        match node {
            Node::Slot(slot) => match &slot.name {
                Some(name) => {
                    named.insert(name.clone());
                }
                None => *has_default = true,
            },
            Node::Element(el) => {
                // Only inspect children of non-component/host elements; slot directives
                // inside a nested component invocation belong to that child invocation.
                if WidgetKind::from_name(&el.name).is_some() || el.name == "Window" {
                    collect_component_slots(&el.children, has_default, named);
                }
            }
            Node::If(dir) => {
                collect_component_slots(&dir.then_branch, has_default, named);
                for b in &dir.else_if_branches {
                    collect_component_slots(&b.body, has_default, named);
                }
                if let Some(else_branch) = &dir.else_branch {
                    collect_component_slots(else_branch, has_default, named);
                }
            }
            Node::For(dir) => collect_component_slots(&dir.body, has_default, named),
            Node::When(dir) => {
                for arm in &dir.arms {
                    collect_component_slots(core::slice::from_ref(&arm.body), has_default, named);
                }
            }
            Node::Fragment(dir) => collect_component_slots(&dir.children, has_default, named),
            Node::Expr(_) => {}
        }
    }
}

fn script_uses_reactive(source: &str) -> bool {
    source.contains("@reactive")
        || source.contains("@state")
        || source.contains("signal(")
        || source.contains("computed(")
        || source.contains("effect(")
        || source.contains("batch(")
        || source.contains("untrack(")
}

pub(crate) fn is_builtin_widget(name: &str) -> bool {
    WidgetKind::from_name(name).is_some()
}

fn is_gui_core_import(imp: &ImportDecl) -> bool {
    let p: Vec<&str> = imp.path.iter().map(String::as_str).collect();
    matches!(p.as_slice(), ["gui", "core"] | ["std", "gui", "core"])
}

pub(crate) fn is_gui_widgets_import(imp: &ImportDecl) -> bool {
    let p: Vec<&str> = imp.path.iter().map(String::as_str).collect();
    matches!(p.as_slice(), ["gui", "widgets"] | ["std", "gui", "widgets"])
}

fn is_std_reactive_import(imp: &ImportDecl) -> bool {
    let p: Vec<&str> = imp.path.iter().map(String::as_str).collect();
    matches!(p.as_slice(), ["std", "reactive"] | ["reactive"])
}

// =============================================================================
// Code Generator
// =============================================================================

struct Codegen<'a> {
    file: &'a LiuiFile,
    options: &'a LowerOptions,
    analysis: FileAnalysis<'a>,
    out: String,
    indent: usize,
    next_id: usize,
    cleanups_var: Option<String>,
    active_computed: Option<BTreeSet<String>>,
    id_scopes: Vec<BTreeSet<String>>,
}

impl<'a> Codegen<'a> {
    fn new(file: &'a LiuiFile, options: &'a LowerOptions, analysis: FileAnalysis<'a>) -> Self {
        Self {
            file,
            options,
            analysis,
            out: String::new(),
            indent: 0,
            next_id: 0,
            cleanups_var: None,
            active_computed: None,
            id_scopes: Vec::new(),
        }
    }

    fn fresh(&mut self, prefix: &str) -> String {
        self.next_id += 1;
        format!("__{prefix}_{}", self.next_id)
    }

    fn push_line(&mut self, line: &str) {
        if !line.is_empty() {
            for _ in 0..self.indent {
                self.out.push_str("    ");
            }
            self.out.push_str(line);
        }
        self.out.push('\n');
    }

    fn push_blank(&mut self) {
        if !self.out.is_empty() && !self.out.ends_with("\n\n") {
            self.out.push('\n');
        }
    }

    fn push_id_scope(&mut self) {
        self.id_scopes.push(BTreeSet::new());
    }

    fn pop_id_scope(&mut self) {
        self.id_scopes.pop();
    }

    fn try_claim_id_binding(&mut self, name: &str) -> bool {
        if !is_safe_id_binding(name) {
            return false;
        }
        if self.id_scopes.iter().any(|scope| scope.contains(name)) {
            return false;
        }
        if let Some(current) = self.id_scopes.last_mut() {
            current.insert(name.to_string());
            true
        } else {
            false
        }
    }

    fn rewrite_expr(&self, src: &str) -> String {
        match &self.active_computed {
            Some(fields) if !fields.is_empty() => rewrite_computed_refs(src, fields),
            _ => src.to_string(),
        }
    }

    // -------------------------------------------------------------------------
    // Top-level File Emission
    // -------------------------------------------------------------------------

    fn emit_file(&mut self) -> UiResult<String> {
        self.push_line("// Generated by lira-ui (.liui -> Lira)");
        self.emit_imports();

        if self.analysis.needs_cleanups_helper {
            self.push_blank();
            self.emit_cleanups_helper();
        }

        if !self.file.scripts.is_empty() {
            self.push_blank();
            for script in &self.file.scripts {
                if !script.source.is_empty() {
                    let promoted = promote_top_level_script_lets(&script.source);
                    self.out.push_str(&promoted);
                    if !promoted.ends_with('\n') {
                        self.out.push('\n');
                    }
                    self.push_blank();
                }
            }
        }

        if !self.file.consts.is_empty() {
            self.push_blank();
            for decl in &self.file.consts {
                self.emit_const_decl(decl)?;
            }
        }

        for comp in &self.file.components {
            self.push_blank();
            self.emit_component_decl(comp)?;
        }

        if let Some(root) = &self.file.root {
            self.push_blank();
            let is_window = root.name == "Window";
            self.emit_root(root)?;
            if let Some(app_name) = &self.options.emit_main_app {
                self.push_blank();
                self.emit_main_app(app_name, is_window);
            }
        }

        Ok(core::mem::take(&mut self.out))
    }

    fn emit_imports(&mut self) {
        self.push_line("import gui.core");
        self.push_line("import gui.widgets");
        if self.analysis.uses_reactive {
            self.push_line("import std.reactive");
        }

        let mut aliases: Vec<(String, String)> = Vec::new();
        for imp in &self.file.imports {
            let skip_std_gui = is_gui_core_import(imp)
                || is_gui_widgets_import(imp)
                || (self.analysis.uses_reactive && is_std_reactive_import(imp));

            if skip_std_gui {
                // Already imported in full above; only emit value aliases for non-element items.
                if let Some(items) = &imp.items {
                    for item in items {
                        if let Some(alias) = &item.alias {
                            if !self.analysis.widget_aliases.contains_key(alias)
                                && !self.analysis.used_element_names.contains(alias)
                            {
                                aliases.push((alias.clone(), item.name.clone()));
                            }
                        }
                    }
                }
                continue;
            }

            let path = imp.path.join(".");
            match &imp.items {
                None => {
                    self.push_line(&format!("import {path}"));
                }
                Some(items) => {
                    let names: Vec<&str> = items.iter().map(|i| i.name.as_str()).collect();
                    self.push_line(&format!("import {path}.{{{}}}", names.join(", ")));
                    for item in items {
                        if let Some(alias) = &item.alias {
                            if !self.analysis.used_element_names.contains(alias) {
                                aliases.push((alias.clone(), item.name.clone()));
                            }
                        }
                    }
                }
            }
        }

        if !aliases.is_empty() {
            self.push_blank();
            for (alias, original) in aliases {
                self.push_line(&format!("var {alias} = {original}"));
            }
        }
    }

    fn emit_cleanups_helper(&mut self) {
        self.push_line("fn __liui_run_cleanups(cleanups: [fn() -> void]) {");
        self.indent += 1;
        self.push_line("while cleanups.len() > 0 {");
        self.indent += 1;
        self.push_line("let cleanup = cleanups[cleanups.len() - 1]");
        self.push_line("cleanups.pop()");
        self.push_line("cleanup()");
        self.indent -= 1;
        self.push_line("}");
        self.indent -= 1;
        self.push_line("}");
    }

    // -------------------------------------------------------------------------
    // Top-level Constants
    // -------------------------------------------------------------------------

    fn emit_const_decl(&mut self, decl: &ConstDecl) -> UiResult<()> {
        let vis = if decl.exported { "pub " } else { "" };
        match &decl.value {
            PropertyValue::Object(entries) => {
                if let Some(type_name) =
                    self.try_emit_const_struct(&format!("__LiuiConst_{}", decl.name), entries)
                {
                    let init = self.format_const_struct_init(&type_name, entries)?;
                    self.push_line(&format!("{vis}var {}: {type_name} = {init}", decl.name));
                } else {
                    // Fallback: map literal with stringified entries (for hyphenated keys, etc.).
                    let map_lit = self.format_const_string_map(entries, decl.span)?;
                    self.push_line(&format!(
                        "{vis}var {}: Map<string, string> = {map_lit}",
                        decl.name
                    ));
                }
                Ok(())
            }
            PropertyValue::Null => {
                self.push_line(&format!("{vis}var {}: any? = null", decl.name));
                Ok(())
            }
            PropertyValue::String(_)
            | PropertyValue::Int(_)
            | PropertyValue::Float(_)
            | PropertyValue::Bool(_) => {
                let expr = self.format_const_scalar_or_array(&decl.value, decl.span)?;
                self.push_line(&format!("{vis}const {} = {expr}", decl.name));
                Ok(())
            }
            _ => {
                let expr = self.format_const_scalar_or_array(&decl.value, decl.span)?;
                self.push_line(&format!("{vis}var {} = {expr}", decl.name));
                Ok(())
            }
        }
    }

    fn try_emit_const_struct(
        &mut self,
        struct_name: &str,
        entries: &[ObjectEntry],
    ) -> Option<String> {
        if entries.is_empty() {
            return None;
        }
        let mut fields: Vec<(String, String)> = Vec::new();
        for entry in entries {
            let ObjectEntry::Pair { key, value, .. } = entry else {
                return None;
            };
            if !is_valid_lira_ident(key) || is_lira_keyword(key) {
                return None;
            }
            let field_ty = match value {
                PropertyValue::String(_) => String::from("string"),
                PropertyValue::Int(_) => String::from("int"),
                PropertyValue::Float(_) => String::from("float"),
                PropertyValue::Bool(_) => String::from("bool"),
                PropertyValue::Null => String::from("any?"),
                PropertyValue::Object(nested) => {
                    let nested_name = format!("{struct_name}_{key}");
                    self.try_emit_const_struct(&nested_name, nested)?
                }
                PropertyValue::Array(items) => infer_const_array_type(items)?,
                _ => return None,
            };
            fields.push((key.clone(), field_ty));
        }

        self.push_line(&format!("pub struct {struct_name} {{"));
        self.indent += 1;
        for (idx, (field_name, field_ty)) in fields.iter().enumerate() {
            let comma = if idx + 1 < fields.len() { "," } else { "" };
            self.push_line(&format!("pub {field_name}: {field_ty}{comma}"));
        }
        self.indent -= 1;
        self.push_line("}");
        Some(struct_name.to_string())
    }

    fn format_const_struct_init(
        &self,
        struct_name: &str,
        entries: &[ObjectEntry],
    ) -> UiResult<String> {
        let mut parts = Vec::with_capacity(entries.len());
        for entry in entries {
            let ObjectEntry::Pair { key, value, span } = entry else {
                return Err(UiError::new(
                    entry.span(),
                    "Spread entries are not supported inside const struct initializers",
                ));
            };
            let formatted = match value {
                PropertyValue::Object(nested) => {
                    let nested_name = format!("{struct_name}_{key}");
                    self.format_const_struct_init(&nested_name, nested)?
                }
                _ => self.format_const_scalar_or_array(value, *span)?,
            };
            parts.push(format!("{key}: {formatted}"));
        }
        Ok(format!("{struct_name} {{ {} }}", parts.join(", ")))
    }

    fn format_const_string_map(&self, entries: &[ObjectEntry], span: Span) -> UiResult<String> {
        let mut parts = Vec::new();
        for entry in entries {
            match entry {
                ObjectEntry::Pair { key, value, span } => {
                    let val_str = static_style_scalar_string(value).ok_or_else(|| {
                        UiError::new(
                            *span,
                            format!("Unsupported value for const object key '{key}'"),
                        )
                    })?;
                    parts.push(format!(
                        "{}: {}",
                        quote_lira_string(key),
                        quote_lira_string(&val_str)
                    ));
                }
                ObjectEntry::Spread { .. } => {
                    return Err(UiError::new(
                        span,
                        "Spread expressions are not supported in top-level const object declarations",
                    ));
                }
            }
        }
        Ok(format!("{{ {} }}", parts.join(", ")))
    }

    fn format_const_scalar_or_array(&self, value: &PropertyValue, span: Span) -> UiResult<String> {
        match value {
            PropertyValue::String(s) => Ok(quote_lira_string(s)),
            PropertyValue::Int(n) => Ok(format_lira_int(*n)),
            PropertyValue::Float(f) => format_lira_float(*f, span),
            PropertyValue::Bool(b) => Ok(if *b { "true" } else { "false" }.to_string()),
            PropertyValue::Null => Ok(String::from("null")),
            PropertyValue::Reference(r) => Ok(r.source.clone()),
            PropertyValue::Array(items) => {
                let mut rendered = Vec::with_capacity(items.len());
                for item in items {
                    rendered.push(self.format_const_scalar_or_array(item, span)?);
                }
                Ok(format!("[{}]", rendered.join(", ")))
            }
            _ => Err(UiError::new(
                span,
                "Unsupported value expression in top-level const declaration",
            )),
        }
    }

    // -------------------------------------------------------------------------
    // Component Definitions
    // -------------------------------------------------------------------------

    fn emit_component_decl(&mut self, comp: &ComponentDecl) -> UiResult<()> {
        let info = self.analysis.components.get(&comp.name).ok_or_else(|| {
            UiError::new(
                comp.span,
                format!(
                    "Internal error: missing component metadata for '{}'",
                    comp.name
                ),
            )
        })?;
        let has_default_slot = info.has_default_slot;
        let named_slots = info.named_slots.clone();
        let computed_names = info.computed_names.clone();

        // 1. Reactive props class (when component defines props).
        if !comp.props.is_empty() {
            self.push_line("@reactive");
            self.push_line(&format!("pub class __LiuiProps_{} {{", comp.name));
            self.indent += 1;
            for prop in &comp.props {
                self.push_line(&format!("pub var {}: {}", prop.name, prop.ty.source));
            }
            self.indent -= 1;
            self.push_line("}");
            self.push_blank();
        }

        // 2. Reactive state class (when component defines local state).
        if !comp.state.is_empty() {
            self.push_line("@reactive");
            self.push_line(&format!("pub class __LiuiState_{} {{", comp.name));
            self.indent += 1;
            for field in &comp.state {
                self.push_line(&format!("pub var {}: {}", field.name, field.ty.source));
            }
            self.indent -= 1;
            self.push_line("}");
            self.push_blank();
        }

        // 3. Component builder function signature.
        let mut params: Vec<String> = Vec::new();
        if !comp.props.is_empty() {
            params.push(format!("props: __LiuiProps_{}", comp.name));
        }
        if has_default_slot {
            params.push(String::from("__slot_default: [Widget]"));
        }
        for slot_name in &named_slots {
            params.push(format!("__slot_{}: [Widget]", sanitize_ident(slot_name)));
        }
        params.push(String::from("__cleanups: [fn() -> void]"));

        self.push_line(&format!(
            "pub fn __liui_component_{}({}) -> Widget {{",
            comp.name,
            params.join(", ")
        ));
        self.indent += 1;
        self.push_id_scope();

        let prev_cleanups = self.cleanups_var.replace(String::from("__cleanups"));
        let prev_computed = self.active_computed.replace(computed_names);

        // Initialize local reactive state.
        if !comp.state.is_empty() {
            let mut inits = Vec::with_capacity(comp.state.len());
            for field in &comp.state {
                inits.push(format!("{}: ({})", field.name, field.initial.source));
            }
            self.push_line(&format!(
                "let state = __LiuiState_{} {{ {} }}",
                comp.name,
                inits.join(", ")
            ));
        }

        // Initialize lazy memoized computed values.
        for c in &comp.computed {
            let rewritten = self.rewrite_expr(&c.expr.source);
            let trimmed = rewritten.trim();
            let comp_var = format!("__liui_c_{}", c.name);
            if trimmed.starts_with('{') && trimmed.ends_with('}') {
                self.push_line(&format!("let {comp_var} = computed(|| {trimmed})"));
            } else {
                self.push_line(&format!("let {comp_var} = computed(|| ({trimmed}))"));
            }
            self.push_line(&format!("__cleanups.push(|| {{ {comp_var}.dispose() }})"));
        }

        // Lower component methods as local closures (Lira forbids nested `fn` inside blocks).
        for method in &comp.methods {
            let body = self.rewrite_expr(&method.body.source);
            let params_str = method.params.source.trim();
            if params_str.is_empty() {
                self.push_line(&format!("let {} = || {body}", method.name));
            } else {
                self.push_line(&format!("let {} = |{params_str}| {body}", method.name));
            }
        }

        // Register onUnmount lifecycle hooks with component cleanups.
        for hook in &comp.lifecycle {
            if hook.kind == LifecycleKind::OnUnmount {
                let body = self.rewrite_expr(&hook.body.source);
                self.push_line(&format!("__cleanups.push(|| {body})"));
            }
        }

        // Lower component template.
        let root_var = match comp.template.as_slice() {
            [] => {
                let frag = self.fresh("comp_root");
                self.push_line(&format!("let {frag} = fragment()"));
                frag
            }
            [Node::Element(el)] => self.emit_element_expr(el)?,
            nodes => {
                let frag = self.fresh("comp_root");
                self.push_line(&format!("let {frag} = fragment()"));
                for node in nodes {
                    self.emit_node(node, &frag)?;
                }
                frag
            }
        };

        // Run onMount lifecycle hooks after template construction.
        for hook in &comp.lifecycle {
            if hook.kind == LifecycleKind::OnMount {
                let body = self.rewrite_expr(&hook.body.source);
                self.push_line(&body);
            }
        }

        // Wire onUpdate lifecycle hooks to prop changes (skipping initial mount).
        for hook in &comp.lifecycle {
            if hook.kind == LifecycleKind::OnUpdate && !comp.props.is_empty() {
                let mounted = self.fresh("mounted");
                let body = self.rewrite_expr(&hook.body.source);
                self.push_line(&format!("let {mounted}: [bool] = [false]"));
                if let Some(prev_name) = &hook.param {
                    let prev_cell = self.fresh("prev_props");
                    let init_fields: Vec<String> = comp
                        .props
                        .iter()
                        .map(|p| format!("{}: props.{}", p.name, p.name))
                        .collect();
                    self.push_line(&format!(
                        "let {prev_cell}: [__LiuiProps_{}] = [untrack(|| __LiuiProps_{} {{ {} }})]",
                        comp.name,
                        comp.name,
                        init_fields.join(", ")
                    ));
                    self.emit_effect(|cg| {
                        for p in &comp.props {
                            cg.push_line(&format!("let __track_{} = props.{}", p.name, p.name));
                        }
                        cg.push_line(&format!("if {mounted}[0] {{"));
                        cg.indent += 1;
                        cg.push_line(&format!("let {prev_name} = {prev_cell}[0]"));
                        cg.push_line(&body);
                        let next_fields: Vec<String> = comp
                            .props
                            .iter()
                            .map(|p| format!("{}: __track_{}", p.name, p.name))
                            .collect();
                        cg.push_line(&format!(
                            "{prev_cell}[0] = __LiuiProps_{} {{ {} }}",
                            comp.name,
                            next_fields.join(", ")
                        ));
                        cg.indent -= 1;
                        cg.push_line("} else {");
                        cg.indent += 1;
                        cg.push_line(&format!("{mounted}[0] = true"));
                        cg.indent -= 1;
                        cg.push_line("}");
                        Ok(())
                    })?;
                } else {
                    self.emit_effect(|cg| {
                        for p in &comp.props {
                            cg.push_line(&format!("let _ = props.{}", p.name));
                        }
                        cg.push_line(&format!("if {mounted}[0] {{"));
                        cg.indent += 1;
                        cg.push_line(&body);
                        cg.indent -= 1;
                        cg.push_line("} else {");
                        cg.indent += 1;
                        cg.push_line(&format!("{mounted}[0] = true"));
                        cg.indent -= 1;
                        cg.push_line("}");
                        Ok(())
                    })?;
                }
            }
        }

        self.push_line(&format!("return {root_var}"));

        self.active_computed = prev_computed;
        self.cleanups_var = prev_cleanups;
        self.pop_id_scope();
        self.indent -= 1;
        self.push_line("}");

        Ok(())
    }

    // -------------------------------------------------------------------------
    // Root Entry Function & Optional `main()`
    // -------------------------------------------------------------------------

    fn emit_root(&mut self, root: &Element) -> UiResult<()> {
        if root.name == "Window" {
            self.emit_window_root(root)
        } else {
            let entry = self.options.entry_fn.clone();
            self.push_line(&format!("pub fn {entry}() -> Widget {{"));
            self.indent += 1;
            self.push_id_scope();
            let root_var = self.emit_element_expr(root)?;
            self.push_line(&format!("return {root_var}"));
            self.pop_id_scope();
            self.indent -= 1;
            self.push_line("}");
            Ok(())
        }
    }

    fn emit_window_root(&mut self, win: &Element) -> UiResult<()> {
        let entry = self.options.entry_fn.clone();
        self.push_line(&format!("pub fn {entry}() -> Window {{"));
        self.indent += 1;
        self.push_id_scope();

        let mut init_title = quote_lira_string("Lira App");
        let mut reactive_title: Option<String> = None;
        let mut init_width = String::from("800");
        let mut init_height = String::from("600");
        let mut reactive_width: Option<String> = None;
        let mut reactive_height: Option<String> = None;
        let mut deferred_props: Vec<&Property> = Vec::new();

        for prop in &win.properties {
            let Some((name, _mods, value)) = prop.as_named() else {
                return Err(UiError::new(
                    prop.span,
                    "Spread attributes are not supported on 'Window'",
                ));
            };
            match name {
                "title" => match value {
                    PropertyValue::String(s) => init_title = quote_lira_string(s),
                    PropertyValue::Binding(expr) => {
                        init_title = quote_lira_string("");
                        reactive_title = Some(self.rewrite_expr(&expr.source));
                    }
                    PropertyValue::Reference(r) => {
                        init_title = format!("\"\" + ({})", self.rewrite_expr(&r.source));
                    }
                    _ => {
                        return Err(UiError::new(
                            prop.span,
                            "Window 'title' expects a string or reactive '${...}' binding",
                        ));
                    }
                },
                "width" => match value {
                    PropertyValue::Int(n) => init_width = format_lira_int(*n),
                    PropertyValue::Binding(expr) => {
                        reactive_width = Some(self.rewrite_expr(&expr.source));
                    }
                    PropertyValue::Reference(r) => {
                        init_width = self.rewrite_expr(&r.source);
                    }
                    _ => {
                        return Err(UiError::new(
                            prop.span,
                            "Window 'width' expects an integer or reactive '${...}' binding",
                        ));
                    }
                },
                "height" => match value {
                    PropertyValue::Int(n) => init_height = format_lira_int(*n),
                    PropertyValue::Binding(expr) => {
                        reactive_height = Some(self.rewrite_expr(&expr.source));
                    }
                    PropertyValue::Reference(r) => {
                        init_height = self.rewrite_expr(&r.source);
                    }
                    _ => {
                        return Err(UiError::new(
                            prop.span,
                            "Window 'height' expects an integer or reactive '${...}' binding",
                        ));
                    }
                },
                _ => deferred_props.push(prop),
            }
        }

        let win_var = self.fresh("win");
        self.push_line(&format!(
            "let {win_var} = Window.new({init_title}, {init_width}, {init_height})"
        ));

        if let Some(title_expr) = reactive_title {
            self.emit_effect(|cg| {
                cg.push_line(&format!("{win_var}.set_title(\"\" + ({title_expr}))"));
                Ok(())
            })?;
        }

        if reactive_width.is_some() || reactive_height.is_some() {
            let w_expr = reactive_width.unwrap_or_else(|| init_width.clone());
            let h_expr = reactive_height.unwrap_or_else(|| init_height.clone());
            self.emit_effect(|cg| {
                cg.push_line(&format!("{win_var}.set_size(({w_expr}), ({h_expr}))"));
                Ok(())
            })?;
        }

        let mut explicit_children: Vec<&Element> = Vec::new();
        for prop in deferred_props {
            let Some((name, modifiers, value)) = prop.as_named() else {
                continue;
            };
            match name {
                "onClose" => {
                    let handler =
                        self.format_event_handler_value(value, &[], prop.span, "Window.onClose")?;
                    self.emit_event_registration(
                        &win_var,
                        EventMethod::Direct("on_close"),
                        &[],
                        modifiers,
                        &handler,
                    );
                }
                "onResize" => {
                    let handler = self.format_event_handler_value(
                        value,
                        &["int", "int"],
                        prop.span,
                        "Window.onResize",
                    )?;
                    self.emit_event_registration(
                        &win_var,
                        EventMethod::Direct("on_resize"),
                        &["int", "int"],
                        modifiers,
                        &handler,
                    );
                }
                "visible" => match value {
                    PropertyValue::Bool(true) => self.push_line(&format!("{win_var}.show()")),
                    PropertyValue::Bool(false) => self.push_line(&format!("{win_var}.hide()")),
                    PropertyValue::Binding(expr) => {
                        let e = self.rewrite_expr(&expr.source);
                        self.emit_effect(|cg| {
                            cg.push_line(&format!(
                                "if ({e}) {{ {win_var}.show() }} else {{ {win_var}.hide() }}"
                            ));
                            Ok(())
                        })?;
                    }
                    PropertyValue::Reference(r) => {
                        let e = self.rewrite_expr(&r.source);
                        self.push_line(&format!(
                            "if ({e}) {{ {win_var}.show() }} else {{ {win_var}.hide() }}"
                        ));
                    }
                    _ => {
                        return Err(UiError::new(
                            prop.span,
                            "Window 'visible' expects a bool or reactive '${...}' binding",
                        ));
                    }
                },
                "children" => {
                    if let PropertyValue::Array(items) = value {
                        for item in items {
                            if let PropertyValue::Element(el) = item {
                                explicit_children.push(el);
                            } else {
                                return Err(UiError::new(
                                    prop.span,
                                    "Window 'children' array entries must be UI elements",
                                ));
                            }
                        }
                    } else {
                        return Err(UiError::new(
                            prop.span,
                            "Window 'children' expects an array of elements",
                        ));
                    }
                }
                _ => {
                    if matches!(value, PropertyValue::TwoWayBinding { .. }) {
                        return Err(UiError::new(
                            prop.span,
                            format!("Two-way binding '<=>' is not supported on 'Window.{name}'"),
                        ));
                    }
                    // Ignore benign declarative metadata like `resizable` on Window
                    // only? No — be honest if an unknown event handler is given.
                    if name.starts_with("on")
                        && name.len() > 2
                        && name.as_bytes()[2].is_ascii_uppercase()
                    {
                        return Err(UiError::new(
                            prop.span,
                            format!(
                                "Unsupported event '{name}' on 'Window' (supported: onClose, onResize)"
                            ),
                        ));
                    }
                }
            }
        }

        // Mount Window content widget(s).
        let total_children = win.children.len() + explicit_children.len();
        if total_children == 1 && explicit_children.is_empty() {
            if let [Node::Element(only_child)] = win.children.as_slice() {
                let child_var = self.emit_element_expr(only_child)?;
                self.push_line(&format!("{win_var}.set_content_widget({child_var})"));
            } else {
                let wrapper = self.fresh("win_content");
                self.push_line(&format!("let {wrapper} = vbox()"));
                for node in &win.children {
                    self.emit_node(node, &wrapper)?;
                }
                self.push_line(&format!("{win_var}.set_content_widget({wrapper})"));
            }
        } else if total_children == 1 && win.children.is_empty() {
            let child_var = self.emit_element_expr(explicit_children[0])?;
            self.push_line(&format!("{win_var}.set_content_widget({child_var})"));
        } else if total_children > 1 {
            let wrapper = self.fresh("win_content");
            self.push_line(&format!("let {wrapper} = vbox()"));
            for el in explicit_children {
                let child_var = self.emit_element_expr(el)?;
                self.push_line(&format!("{wrapper}.add_child({child_var})"));
            }
            for node in &win.children {
                self.emit_node(node, &wrapper)?;
            }
            self.push_line(&format!("{win_var}.set_content_widget({wrapper})"));
        }

        self.push_line(&format!("return {win_var}"));
        self.pop_id_scope();
        self.indent -= 1;
        self.push_line("}");
        Ok(())
    }

    fn emit_main_app(&mut self, app_name: &str, is_window_root: bool) {
        let entry = self.options.entry_fn.clone();
        self.push_line("fn main() {");
        self.indent += 1;
        self.push_line(&format!(
            "let __app = App.new({})",
            quote_lira_string(app_name)
        ));
        if is_window_root {
            self.push_line(&format!("let __win = {entry}()"));
        } else {
            self.push_line(&format!(
                "let __win = Window.new({}, 800, 600)",
                quote_lira_string(app_name)
            ));
            self.push_line(&format!("__win.set_content_widget({entry}())"));
        }
        self.push_line("__win.show()");
        self.push_line("__app.run()");
        self.indent -= 1;
        self.push_line("}");
    }

    // -------------------------------------------------------------------------
    // Template Nodes & Control-Flow Directives
    // -------------------------------------------------------------------------

    fn emit_node(&mut self, node: &Node, parent: &str) -> UiResult<()> {
        match node {
            Node::Element(el) => {
                let child_var = self.emit_element_expr(el)?;
                self.push_line(&format!("{parent}.add_child({child_var})"));
                Ok(())
            }
            Node::If(dir) => self.emit_if_directive(dir, parent),
            Node::For(dir) => self.emit_for_directive(dir, parent),
            Node::When(dir) => self.emit_when_directive(dir, parent),
            Node::Slot(dir) => self.emit_slot_directive(dir, parent),
            Node::Fragment(dir) => self.emit_fragment_directive(dir, parent),
            Node::Expr(raw) => {
                let expr = self.rewrite_expr(&raw.source);
                let var = self.fresh("expr_w");
                self.push_line(&format!("let {var}: Widget = ({expr})"));
                self.push_line(&format!("{parent}.add_child({var})"));
                Ok(())
            }
        }
    }

    fn emit_if_directive(&mut self, dir: &IfDirective, parent: &str) -> UiResult<()> {
        let slot_var = self.fresh("if");
        let cleanups_var = self.fresh("cleanups");
        let eff_var = self.fresh("eff");
        let outer_cleanups = self.cleanups_var.clone();

        self.push_line(&format!("let {slot_var} = fragment()"));
        self.push_line(&format!("{parent}.add_child({slot_var})"));
        self.push_line(&format!("let {cleanups_var}: [fn() -> void] = []"));
        self.push_line(&format!("let {eff_var} = effect(|| {{"));
        self.indent += 1;
        self.push_line(&format!("__liui_run_cleanups({cleanups_var})"));
        self.push_line(&format!("{slot_var}.clear_children()"));

        let prev_cleanups = self.cleanups_var.replace(cleanups_var.clone());

        let cond = self.rewrite_expr(&dir.condition.source);
        self.push_line(&format!("if ({cond}) {{"));
        self.emit_untracked_branch(&dir.then_branch, &slot_var)?;
        self.push_line("}");

        for branch in &dir.else_if_branches {
            let c = self.rewrite_expr(&branch.condition.source);
            // Replace trailing "}\n" with "} else if (...) {" cleanly.
            self.replace_last_closing_brace(&format!("}} else if ({c}) {{"));
            self.emit_untracked_branch(&branch.body, &slot_var)?;
            self.push_line("}");
        }

        if let Some(else_branch) = &dir.else_branch {
            self.replace_last_closing_brace("} else {");
            self.emit_untracked_branch(else_branch, &slot_var)?;
            self.push_line("}");
        }

        self.cleanups_var = prev_cleanups;
        self.indent -= 1;
        self.push_line("})");

        if let Some(outer) = outer_cleanups {
            self.push_line(&format!("{outer}.push(|| {{"));
            self.indent += 1;
            self.push_line(&format!("{eff_var}.dispose()"));
            self.push_line(&format!("__liui_run_cleanups({cleanups_var})"));
            self.indent -= 1;
            self.push_line("})");
        }
        Ok(())
    }

    fn emit_for_directive(&mut self, dir: &ForDirective, parent: &str) -> UiResult<()> {
        let slot_var = self.fresh("for");
        let cleanups_var = self.fresh("cleanups");
        let eff_var = self.fresh("eff");
        let items_var = self.fresh("items");
        let outer_cleanups = self.cleanups_var.clone();

        self.push_line(&format!("let {slot_var} = fragment()"));
        self.push_line(&format!("{parent}.add_child({slot_var})"));
        self.push_line(&format!("let {cleanups_var}: [fn() -> void] = []"));
        self.push_line(&format!("let {eff_var} = effect(|| {{"));
        self.indent += 1;
        self.push_line(&format!("__liui_run_cleanups({cleanups_var})"));
        self.push_line(&format!("{slot_var}.clear_children()"));

        let iterable = self.rewrite_expr(&dir.iterable.source);
        self.push_line(&format!("let {items_var} = ({iterable})"));
        self.push_line("let _ = untrack(|| {");
        self.indent += 1;
        self.push_id_scope();

        let prev_cleanups = self.cleanups_var.replace(cleanups_var.clone());

        let idx_counter = if dir.index.is_some() {
            let c = self.fresh("idx");
            self.push_line(&format!("var {c} = 0"));
            Some(c)
        } else {
            None
        };

        self.push_line(&format!("for {} in {items_var} {{", dir.item));
        self.indent += 1;
        self.push_id_scope();
        if let (Some(idx_name), Some(counter)) = (&dir.index, &idx_counter) {
            self.push_line(&format!("let {idx_name} = {counter}"));
        }
        for node in &dir.body {
            self.emit_node(node, &slot_var)?;
        }
        if let Some(counter) = &idx_counter {
            self.push_line(&format!("{counter} += 1"));
        }
        self.pop_id_scope();
        self.indent -= 1;
        self.push_line("}");

        self.cleanups_var = prev_cleanups;
        self.pop_id_scope();
        self.push_line("0");
        self.indent -= 1;
        self.push_line("})");

        self.indent -= 1;
        self.push_line("})");

        if let Some(outer) = outer_cleanups {
            self.push_line(&format!("{outer}.push(|| {{"));
            self.indent += 1;
            self.push_line(&format!("{eff_var}.dispose()"));
            self.push_line(&format!("__liui_run_cleanups({cleanups_var})"));
            self.indent -= 1;
            self.push_line("})");
        }
        Ok(())
    }

    fn emit_when_directive(&mut self, dir: &WhenDirective, parent: &str) -> UiResult<()> {
        if dir.arms.is_empty() {
            return Err(UiError::new(
                dir.span,
                "'@when' directive must contain at least one arm",
            ));
        }
        let slot_var = self.fresh("when");
        let cleanups_var = self.fresh("cleanups");
        let eff_var = self.fresh("eff");
        let subj_var = self.fresh("subj");
        let outer_cleanups = self.cleanups_var.clone();

        self.push_line(&format!("let {slot_var} = fragment()"));
        self.push_line(&format!("{parent}.add_child({slot_var})"));
        self.push_line(&format!("let {cleanups_var}: [fn() -> void] = []"));
        self.push_line(&format!("let {eff_var} = effect(|| {{"));
        self.indent += 1;
        self.push_line(&format!("__liui_run_cleanups({cleanups_var})"));
        self.push_line(&format!("{slot_var}.clear_children()"));

        let subj = self.rewrite_expr(&dir.subject.source);
        self.push_line(&format!("let {subj_var} = ({subj})"));
        self.push_line(&format!("match {subj_var} {{"));
        self.indent += 1;

        let prev_cleanups = self.cleanups_var.replace(cleanups_var.clone());

        for arm in &dir.arms {
            let pat = arm.pattern.source.trim();
            if let Some(guard) = &arm.guard {
                let g = self.rewrite_expr(&guard.source);
                self.push_line(&format!("{pat} if {g} => {{"));
            } else {
                self.push_line(&format!("{pat} => {{"));
            }
            self.emit_untracked_branch(core::slice::from_ref(&arm.body), &slot_var)?;
            self.push_line("}");
        }

        self.cleanups_var = prev_cleanups;
        self.indent -= 1;
        self.push_line("}");

        self.indent -= 1;
        self.push_line("})");

        if let Some(outer) = outer_cleanups {
            self.push_line(&format!("{outer}.push(|| {{"));
            self.indent += 1;
            self.push_line(&format!("{eff_var}.dispose()"));
            self.push_line(&format!("__liui_run_cleanups({cleanups_var})"));
            self.indent -= 1;
            self.push_line("})");
        }
        Ok(())
    }

    fn emit_slot_directive(&mut self, dir: &SlotDirective, parent: &str) -> UiResult<()> {
        if self.active_computed.is_none() {
            return Err(UiError::new(
                dir.span,
                "'@slot' directive can only be used inside a 'component' template or component invocation",
            ));
        }
        let param_name = match &dir.name {
            Some(name) => format!("__slot_{}", sanitize_ident(name)),
            None => String::from("__slot_default"),
        };

        if dir.children.is_empty() {
            let item = self.fresh("slot_child");
            self.push_line(&format!("for {item} in {param_name} {{"));
            self.indent += 1;
            self.push_line(&format!("{parent}.add_child({item})"));
            self.indent -= 1;
            self.push_line("}");
        } else {
            let item = self.fresh("slot_child");
            self.push_line(&format!("if {param_name}.len() > 0 {{"));
            self.indent += 1;
            self.push_line(&format!("for {item} in {param_name} {{"));
            self.indent += 1;
            self.push_line(&format!("{parent}.add_child({item})"));
            self.indent -= 1;
            self.push_line("}");
            self.indent -= 1;
            self.push_line("} else {");
            self.indent += 1;
            self.push_id_scope();
            for fallback in &dir.children {
                self.emit_node(fallback, parent)?;
            }
            self.pop_id_scope();
            self.indent -= 1;
            self.push_line("}");
        }
        Ok(())
    }

    fn emit_fragment_directive(&mut self, dir: &FragmentDirective, parent: &str) -> UiResult<()> {
        if let Some(key_val) = &dir.key {
            let frag = self.fresh("frag");
            self.push_line(&format!("let {frag} = fragment()"));
            self.emit_typed_prop(
                &frag,
                &PropTarget::Generic {
                    key: String::from("key"),
                    ty: PropType::String,
                },
                key_val,
                dir.span,
                "Fragment.key",
            )?;
            for child in &dir.children {
                self.emit_node(child, &frag)?;
            }
            self.push_line(&format!("{parent}.add_child({frag})"));
        } else {
            for child in &dir.children {
                self.emit_node(child, parent)?;
            }
        }
        Ok(())
    }

    fn emit_untracked_branch(&mut self, nodes: &[Node], slot_var: &str) -> UiResult<()> {
        self.indent += 1;
        self.push_line("let _ = untrack(|| {");
        self.indent += 1;
        self.push_id_scope();
        for node in nodes {
            self.emit_node(node, slot_var)?;
        }
        self.pop_id_scope();
        self.push_line("0");
        self.indent -= 1;
        self.push_line("})");
        self.indent -= 1;
        Ok(())
    }

    fn replace_last_closing_brace(&mut self, replacement: &str) {
        if let Some(pos) = self.out.rfind('}') {
            let line_start = self.out[..pos].rfind('\n').map_or(0, |i| i + 1);
            self.out.truncate(line_start);
            self.push_line(replacement);
        }
    }

    // -------------------------------------------------------------------------
    // Elements: Built-in Widgets, Declared Components, Imported Elements
    // -------------------------------------------------------------------------

    fn emit_element_expr(&mut self, elem: &Element) -> UiResult<String> {
        if elem.name == "Window" {
            return Err(UiError::new(
                elem.span,
                "'Window' can only appear as the root element of a .liui file",
            ));
        }

        if let Some(&aliased_kind) = self.analysis.widget_aliases.get(&elem.name) {
            return self.emit_builtin_widget(elem, aliased_kind);
        }

        if let Some(kind) = WidgetKind::from_name(&elem.name) {
            return self.emit_builtin_widget(elem, kind);
        }

        if self.analysis.components.contains_key(&elem.name) {
            return self.emit_component_call(elem);
        }

        if let Some(target_fn) = self.analysis.imported_elements.get(&elem.name).cloned() {
            return self.emit_imported_element(elem, &target_fn);
        }

        Err(UiError::new(
            elem.span,
            format!(
                "Unsupported widget or component '{}' (not a built-in gui.widgets element, declared component, or imported symbol)",
                elem.name
            ),
        ))
    }

    fn emit_builtin_widget(&mut self, elem: &Element, kind: WidgetKind) -> UiResult<String> {
        // Check leaf widgets do not have direct children.
        if !kind.is_container() && !elem.children.is_empty() {
            return Err(UiError::new(
                elem.children[0].span(),
                format!(
                    "Widget '{}' is not a container and cannot have child elements",
                    kind.display_name()
                ),
            ));
        }

        // Determine constructor arguments and which static property indices are consumed.
        let mut consumed_prop_indices: BTreeSet<usize> = BTreeSet::new();
        let ctor = self.build_widget_constructor(elem, kind, &mut consumed_prop_indices)?;

        let var = self.fresh("w");
        self.push_line(&format!("let {var} = {ctor}"));

        let mut explicit_children: Vec<&Element> = Vec::new();

        for (idx, prop) in elem.properties.iter().enumerate() {
            if consumed_prop_indices.contains(&idx) {
                continue;
            }
            match &prop.kind {
                PropertyKind::Spread(spread) => {
                    self.emit_element_spread(&var, kind, spread, prop.span)?;
                }
                PropertyKind::Named {
                    name,
                    modifiers,
                    value,
                } => {
                    if name == "style" {
                        self.emit_style_property(&var, value, prop.span)?;
                        continue;
                    }
                    if name == "children" {
                        if !kind.is_container() {
                            return Err(UiError::new(
                                prop.span,
                                format!(
                                    "Widget '{}' is not a container and cannot have 'children'",
                                    kind.display_name()
                                ),
                            ));
                        }
                        if let PropertyValue::Array(items) = value {
                            for item in items {
                                if let PropertyValue::Element(child_el) = item {
                                    explicit_children.push(child_el);
                                } else {
                                    return Err(UiError::new(
                                        prop.span,
                                        "'children' array entries must be UI elements",
                                    ));
                                }
                            }
                        } else {
                            return Err(UiError::new(
                                prop.span,
                                "'children' property expects an array of UI elements",
                            ));
                        }
                        continue;
                    }

                    // Two-way bindings `<=>`.
                    if let PropertyValue::TwoWayBinding {
                        target,
                        modifiers: bind_mods,
                    } = value
                    {
                        self.emit_two_way_binding(
                            &var,
                            kind,
                            name,
                            &target.source,
                            bind_mods,
                            prop.span,
                        )?;
                        continue;
                    }

                    // Event handlers.
                    if let Some(event_spec) = kind.lookup_event(name) {
                        let context = format!("{}.{name}", kind.display_name());
                        let handler = self.format_event_handler_value(
                            value,
                            event_spec.param_types,
                            prop.span,
                            &context,
                        )?;
                        self.emit_event_registration(
                            &var,
                            event_spec.method,
                            event_spec.param_types,
                            modifiers,
                            &handler,
                        );
                        continue;
                    }
                    if is_event_prop_name(name)
                        && matches!(
                            value,
                            PropertyValue::Lambda(_) | PropertyValue::Reference(_)
                        )
                    {
                        let event_name = camel_to_snake(&name[2..]);
                        let context = format!("{}.{name}", kind.display_name());
                        let handler =
                            self.format_event_handler_value(value, &[], prop.span, &context)?;
                        self.emit_generic_event_registration(
                            &var,
                            &event_name,
                            modifiers,
                            &handler,
                        );
                        continue;
                    }

                    // Known typed widget properties.
                    if let Some(target) = kind.lookup_prop(name) {
                        let context = format!("{}.{name}", kind.display_name());
                        self.emit_typed_prop(&var, &target, value, prop.span, &context)?;
                        if name == "id" {
                            if let PropertyValue::String(id_str) = value {
                                if self.try_claim_id_binding(id_str) {
                                    self.push_line(&format!("let {id_str} = {var}"));
                                }
                            }
                        }
                        continue;
                    }

                    // Fallback generic property setter on BaseWidget.
                    self.emit_fallback_prop(&var, name, value, prop.span)?;
                }
            }
        }

        // Mount explicit `children: [...]` followed by nested template children.
        for child_el in explicit_children {
            let child_var = self.emit_element_expr(child_el)?;
            self.push_line(&format!("{var}.add_child({child_var})"));
        }
        for child in &elem.children {
            self.emit_node(child, &var)?;
        }

        Ok(var)
    }

    fn build_widget_constructor(
        &self,
        elem: &Element,
        kind: WidgetKind,
        consumed: &mut BTreeSet<usize>,
    ) -> UiResult<String> {
        let find_ctor_str = |names: &[&str], consumed: &mut BTreeSet<usize>| -> Option<String> {
            for (idx, prop) in elem.properties.iter().enumerate() {
                if let Some((pname, _, val)) = prop.as_named() {
                    if names.contains(&pname) {
                        return match val {
                            PropertyValue::String(s) => {
                                consumed.insert(idx);
                                Some(quote_lira_string(s))
                            }
                            PropertyValue::Binding(_) => None,
                            _ => Some(quote_lira_string("")),
                        };
                    }
                }
            }
            Some(quote_lira_string(""))
        };

        let find_static_float =
            |name: &str, consumed: &mut BTreeSet<usize>| -> UiResult<Option<String>> {
                for (idx, prop) in elem.properties.iter().enumerate() {
                    if let Some((pname, _, val)) = prop.as_named() {
                        if pname == name {
                            match val {
                                PropertyValue::Float(f) => {
                                    consumed.insert(idx);
                                    return Ok(Some(format_lira_float(*f, prop.span)?));
                                }
                                PropertyValue::Int(n) => {
                                    consumed.insert(idx);
                                    return Ok(Some(format!("{n}.0")));
                                }
                                _ => {}
                            }
                        }
                    }
                }
                Ok(None)
            };

        let ctor = match kind {
            WidgetKind::VBox => String::from("vbox()"),
            WidgetKind::HBox => String::from("hbox()"),
            WidgetKind::Grid => {
                let mut cols = String::from("2");
                for (idx, prop) in elem.properties.iter().enumerate() {
                    if let Some(("columns", _, PropertyValue::Int(n))) = prop.as_named() {
                        consumed.insert(idx);
                        cols = format_lira_int(*n);
                        break;
                    }
                }
                format!("grid({cols})")
            }
            WidgetKind::ScrollView => String::from("scroll_view()"),
            WidgetKind::Panel => String::from("panel()"),
            WidgetKind::Card => String::from("card()"),
            WidgetKind::Spacer => String::from("spacer()"),
            WidgetKind::Divider => String::from("divider()"),
            WidgetKind::Overlay => String::from("overlay()"),
            WidgetKind::Modal => String::from("modal()"),
            WidgetKind::Fragment => String::from("fragment()"),
            WidgetKind::Label => match find_ctor_str(&["text", "content"], consumed) {
                Some(text) => format!("label({text})"),
                // Avoid a redundant initial `set_str_prop("text", "")` host call
                // when a reactive `${...}` effect immediately sets the text.
                None => String::from("Label { raw_handle: gui_widget_create(\"label\") }"),
            },
            WidgetKind::Image => match find_ctor_str(&["src", "source"], consumed) {
                Some(src) => format!("image({src})"),
                None => String::from("Image { raw_handle: gui_widget_create(\"image\") }"),
            },
            WidgetKind::ProgressBar => String::from("progress_bar()"),
            WidgetKind::Button => match find_ctor_str(&["text", "label"], consumed) {
                Some(text) => format!("button({text})"),
                None => String::from("Button { raw_handle: gui_widget_create(\"button\") }"),
            },
            WidgetKind::TextField => String::from("text_field()"),
            WidgetKind::Checkbox => {
                let lbl = find_ctor_str(&["label", "text"], consumed)
                    .unwrap_or_else(|| quote_lira_string(""));
                format!("checkbox({lbl})")
            }
            WidgetKind::Slider => {
                let min =
                    find_static_float("min", consumed)?.unwrap_or_else(|| String::from("0.0"));
                let max =
                    find_static_float("max", consumed)?.unwrap_or_else(|| String::from("100.0"));
                format!("slider({min}, {max})")
            }
        };
        Ok(ctor)
    }

    fn emit_element_spread(
        &mut self,
        var: &str,
        kind: WidgetKind,
        spread: &SpreadExpr,
        span: Span,
    ) -> UiResult<()> {
        let SpreadExpr::Reference(r) = spread else {
            return Err(UiError::new(
                span,
                "Reactive spread attributes are not supported on built-in widgets",
            ));
        };
        let Some(entries) = self.analysis.resolve_const_object(&r.source) else {
            return Err(UiError::new(
                span,
                format!(
                    "Cannot statically expand spread '...{}': only top-level const objects are supported",
                    r.source
                ),
            ));
        };
        for entry in entries {
            if let ObjectEntry::Pair { key, value, span } = entry {
                if let Some(target) = kind.lookup_prop(key) {
                    self.emit_typed_prop(var, &target, value, *span, key)?;
                } else {
                    self.emit_fallback_prop(var, key, value, *span)?;
                }
            }
        }
        Ok(())
    }

    fn emit_typed_prop(
        &mut self,
        var: &str,
        target: &PropTarget,
        value: &PropertyValue,
        span: Span,
        context: &str,
    ) -> UiResult<()> {
        let (ty, setter_call) = match target {
            PropTarget::Method { name, ty } => (*ty, format!("{var}.{name}")),
            PropTarget::Generic { key, ty } => {
                let setter = match ty {
                    PropType::String => "set_str_prop",
                    PropType::Int => "set_int_prop",
                    PropType::Float => "set_float_prop",
                    PropType::Bool => "set_bool_prop",
                };
                (*ty, format!("{var}.{setter}({}, ", quote_lira_string(key)))
            }
        };

        let make_call = |arg: &str| -> String {
            if matches!(target, PropTarget::Method { .. }) {
                format!("{setter_call}({arg})")
            } else {
                format!("{setter_call}{arg})")
            }
        };

        match value {
            PropertyValue::Binding(raw) => {
                let expr = self.rewrite_expr(&raw.source);
                let arg = match ty {
                    PropType::String => format!("\"\" + ({expr})"),
                    PropType::Int | PropType::Float | PropType::Bool => format!("({expr})"),
                };
                let stmt = make_call(&arg);
                self.emit_effect(|cg| {
                    cg.push_line(&stmt);
                    Ok(())
                })
            }
            PropertyValue::Reference(raw) => {
                let expr = self.rewrite_expr(&raw.source);
                let arg = match ty {
                    PropType::String => format!("\"\" + ({expr})"),
                    PropType::Int | PropType::Float | PropType::Bool => format!("({expr})"),
                };
                self.push_line(&make_call(&arg));
                Ok(())
            }
            _ => {
                let literal = format_static_typed_value(value, ty, span, context)?;
                self.push_line(&make_call(&literal));
                Ok(())
            }
        }
    }

    fn emit_fallback_prop(
        &mut self,
        var: &str,
        key: &str,
        value: &PropertyValue,
        span: Span,
    ) -> UiResult<()> {
        let quoted_key = quote_lira_string(key);
        match value {
            PropertyValue::String(s) => {
                self.push_line(&format!(
                    "{var}.set_str_prop({quoted_key}, {})",
                    quote_lira_string(s)
                ));
            }
            PropertyValue::Int(n) => {
                self.push_line(&format!(
                    "{var}.set_int_prop({quoted_key}, {})",
                    format_lira_int(*n)
                ));
            }
            PropertyValue::Float(f) => {
                let lit = format_lira_float(*f, span)?;
                self.push_line(&format!("{var}.set_float_prop({quoted_key}, {lit})"));
            }
            PropertyValue::Bool(b) => {
                self.push_line(&format!(
                    "{var}.set_bool_prop({quoted_key}, {})",
                    if *b { "true" } else { "false" }
                ));
            }
            PropertyValue::Binding(raw) => {
                let expr = self.rewrite_expr(&raw.source);
                self.emit_effect(|cg| {
                    cg.push_line(&format!(
                        "{var}.set_str_prop({quoted_key}, \"\" + ({expr}))"
                    ));
                    Ok(())
                })?;
            }
            PropertyValue::Reference(raw) => {
                let expr = self.rewrite_expr(&raw.source);
                self.push_line(&format!(
                    "{var}.set_str_prop({quoted_key}, \"\" + ({expr}))"
                ));
            }
            PropertyValue::Null => {
                self.push_line(&format!("{var}.set_str_prop({quoted_key}, \"\")"));
            }
            _ => {
                return Err(UiError::new(
                    span,
                    format!("Unsupported value for widget property '{key}'"),
                ));
            }
        }
        Ok(())
    }

    // -------------------------------------------------------------------------
    // Style Objects
    // -------------------------------------------------------------------------

    fn emit_style_property(
        &mut self,
        var: &str,
        value: &PropertyValue,
        span: Span,
    ) -> UiResult<()> {
        match value {
            PropertyValue::Object(entries) => self.emit_style_entries(var, None, entries),
            PropertyValue::Reference(r) => {
                if let Some(entries) = self.analysis.resolve_const_object(&r.source) {
                    self.emit_style_entries(var, None, entries)
                } else {
                    Err(UiError::new(
                        span,
                        format!(
                            "Style reference '{}' does not resolve to a known const style object",
                            r.source
                        ),
                    ))
                }
            }
            _ => Err(UiError::new(
                span,
                "'style' property expects an object literal or const style object reference",
            )),
        }
    }

    fn emit_style_entries(
        &mut self,
        var: &str,
        prefix: Option<&str>,
        entries: &[ObjectEntry],
    ) -> UiResult<()> {
        for entry in entries {
            match entry {
                ObjectEntry::Pair { key, value, span } => {
                    let full_key = match prefix {
                        Some(p) => format!("{p}-{key}"),
                        None => key.clone(),
                    };
                    match value {
                        PropertyValue::Object(nested) => {
                            self.emit_style_entries(var, Some(&full_key), nested)?;
                        }
                        PropertyValue::Binding(raw) => {
                            let expr = self.rewrite_expr(&raw.source);
                            let qkey = quote_lira_string(&full_key);
                            self.emit_effect(|cg| {
                                cg.push_line(&format!("{var}.set_style({qkey}, \"\" + ({expr}))"));
                                Ok(())
                            })?;
                        }
                        PropertyValue::Reference(raw) => {
                            let expr = self.rewrite_expr(&raw.source);
                            self.push_line(&format!(
                                "{var}.set_style({}, \"\" + ({expr}))",
                                quote_lira_string(&full_key)
                            ));
                        }
                        _ => {
                            let val_str = static_style_scalar_string(value).ok_or_else(|| {
                                UiError::new(
                                    *span,
                                    format!("Unsupported style value for '{full_key}'"),
                                )
                            })?;
                            self.push_line(&format!(
                                "{var}.set_style({}, {})",
                                quote_lira_string(&full_key),
                                quote_lira_string(&val_str)
                            ));
                        }
                    }
                }
                ObjectEntry::Spread { spread, span } => match spread {
                    SpreadExpr::Reference(r) => {
                        let Some(const_entries) = self.analysis.resolve_const_object(&r.source)
                        else {
                            return Err(UiError::new(
                                *span,
                                format!(
                                    "Cannot expand style spread '...{}': expected a top-level const style object",
                                    r.source
                                ),
                            ));
                        };
                        self.emit_style_entries(var, prefix, const_entries)?;
                    }
                    SpreadExpr::Binding(_) => {
                        return Err(UiError::new(
                            *span,
                            "Reactive style object spreads are not supported; bind individual style properties with '${...}' instead",
                        ));
                    }
                },
            }
        }
        Ok(())
    }

    // -------------------------------------------------------------------------
    // Two-Way Bindings (`<=>`)
    // -------------------------------------------------------------------------

    fn emit_two_way_binding(
        &mut self,
        var: &str,
        kind: WidgetKind,
        prop_name: &str,
        target_src: &str,
        modifiers: &[BindingModifier],
        span: Span,
    ) -> UiResult<()> {
        let Some(tw_kind) = kind.two_way_kind(prop_name) else {
            return Err(UiError::new(
                span,
                format!(
                    "Two-way binding '<=>' is not supported on '{}.{}' (supported: TextField.value/text, Checkbox.checked/value, Slider.value)",
                    kind.display_name(),
                    prop_name
                ),
            ));
        };

        let target = self.rewrite_expr(target_src);

        match tw_kind {
            TwoWayKind::TextField => {
                // Validate modifiers and build value transformation pipeline.
                let mut is_lazy = false;
                let mut transforms: Vec<&str> = Vec::new();
                for m in modifiers {
                    match m.name.as_str() {
                        "lazy" => is_lazy = true,
                        "trim" => transforms.push("str_trim"),
                        "trim_start" | "trimStart" => transforms.push("str_trim_start"),
                        "trim_end" | "trimEnd" => transforms.push("str_trim_end"),
                        "lower" | "lowercase" => transforms.push("str_to_lower"),
                        "upper" | "uppercase" => transforms.push("str_to_upper"),
                        other => {
                            return Err(UiError::new(
                                m.span,
                                format!(
                                    "Unsupported two-way binding modifier '{other}' on TextField"
                                ),
                            ));
                        }
                    }
                }

                // State -> Widget reactive effect.
                self.emit_effect(|cg| {
                    cg.push_line(&format!("let __val = \"\" + ({target})"));
                    cg.push_line(&format!("if {var}.text() != __val {{"));
                    cg.indent += 1;
                    cg.push_line(&format!("{var}.set_text(__val)"));
                    cg.indent -= 1;
                    cg.push_line("}");
                    Ok(())
                })?;

                // Widget -> State event handler.
                let mut rhs = String::from("__v");
                for func in transforms {
                    rhs = format!("{func}({rhs})");
                }
                if is_lazy {
                    self.push_line(&format!("{var}.on_submit(|| {{"));
                    self.indent += 1;
                    self.push_line(&format!("let __v = {var}.text()"));
                    self.push_line(&format!("{target} = {rhs}"));
                    self.indent -= 1;
                    self.push_line("})");

                    self.push_line(&format!("{var}.on_blur(|| {{"));
                    self.indent += 1;
                    self.push_line(&format!("let __v = {var}.text()"));
                    self.push_line(&format!("{target} = {rhs}"));
                    self.indent -= 1;
                    self.push_line("})");
                } else {
                    self.push_line(&format!("{var}.on_change(|__v: string| {{"));
                    self.indent += 1;
                    self.push_line(&format!("{target} = {rhs}"));
                    self.indent -= 1;
                    self.push_line("})");
                }
            }
            TwoWayKind::Checkbox => {
                if let Some(m) = modifiers.first() {
                    return Err(UiError::new(
                        m.span,
                        format!(
                            "Unsupported two-way binding modifier '{}' on Checkbox",
                            m.name
                        ),
                    ));
                }

                self.emit_effect(|cg| {
                    cg.push_line(&format!("let __val = ({target})"));
                    cg.push_line(&format!("if {var}.checked() != __val {{"));
                    cg.indent += 1;
                    cg.push_line(&format!("{var}.set_checked(__val)"));
                    cg.indent -= 1;
                    cg.push_line("}");
                    Ok(())
                })?;

                self.push_line(&format!("{var}.on_change(|__v: bool| {{"));
                self.indent += 1;
                self.push_line(&format!("{target} = __v"));
                self.indent -= 1;
                self.push_line("})");
            }
            TwoWayKind::Slider => {
                let mut clamp_bounds: Option<(String, String)> = None;
                for m in modifiers {
                    match m.name.as_str() {
                        "clamp" => {
                            if m.args.len() != 2 {
                                return Err(UiError::new(
                                    m.span,
                                    "'clamp' modifier expects exactly 2 arguments: clamp(min, max)",
                                ));
                            }
                            clamp_bounds = Some((
                                self.rewrite_expr(&m.args[0].source),
                                self.rewrite_expr(&m.args[1].source),
                            ));
                        }
                        other => {
                            return Err(UiError::new(
                                m.span,
                                format!("Unsupported two-way binding modifier '{other}' on Slider"),
                            ));
                        }
                    }
                }

                self.emit_effect(|cg| {
                    cg.push_line(&format!("let __val = ({target})"));
                    cg.push_line(&format!("if {var}.value() != __val {{"));
                    cg.indent += 1;
                    cg.push_line(&format!("{var}.set_value(__val)"));
                    cg.indent -= 1;
                    cg.push_line("}");
                    Ok(())
                })?;

                if let Some((lo, hi)) = clamp_bounds {
                    self.push_line(&format!("{var}.on_change(|__raw: float| {{"));
                    self.indent += 1;
                    self.push_line("var __v = __raw");
                    self.push_line(&format!("if __v < ({lo}) {{ __v = ({lo}) }}"));
                    self.push_line(&format!("if __v > ({hi}) {{ __v = ({hi}) }}"));
                    self.push_line(&format!("{target} = __v"));
                    self.indent -= 1;
                    self.push_line("})");
                } else {
                    self.push_line(&format!("{var}.on_change(|__v: float| {{"));
                    self.indent += 1;
                    self.push_line(&format!("{target} = __v"));
                    self.indent -= 1;
                    self.push_line("})");
                }
            }
        }

        Ok(())
    }

    // -------------------------------------------------------------------------
    // Event Handlers
    // -------------------------------------------------------------------------

    fn format_event_handler_value(
        &self,
        value: &PropertyValue,
        expected_params: &[&str],
        span: Span,
        context: &str,
    ) -> UiResult<String> {
        match value {
            PropertyValue::Lambda(raw) => Ok(lower_event_lambda(
                &raw.source,
                expected_params,
                self.active_computed.as_ref(),
            )),
            PropertyValue::Reference(raw) => Ok(self.rewrite_expr(&raw.source)),
            PropertyValue::Binding(raw) => Ok(self.rewrite_expr(&raw.source)),
            _ => Err(UiError::new(
                span,
                format!("Event handler '{context}' expects a lambda or function reference"),
            )),
        }
    }

    fn emit_event_registration(
        &mut self,
        var: &str,
        method: EventMethod,
        param_types: &[&str],
        modifiers: &[String],
        handler: &str,
    ) {
        let is_once = modifiers.iter().any(|m| m == "once");
        let final_handler = if is_once {
            self.wrap_once_handler(param_types, handler)
        } else {
            handler.to_string()
        };

        match method {
            EventMethod::Direct(m) => {
                self.push_line(&format!("{var}.{m}({final_handler})"));
            }
            EventMethod::GenericEvent(ev) => {
                self.push_line(&format!(
                    "{var}.on_event({}, {final_handler})",
                    quote_lira_string(ev)
                ));
            }
        }
    }

    fn emit_generic_event_registration(
        &mut self,
        var: &str,
        event_name: &str,
        modifiers: &[String],
        handler: &str,
    ) {
        let is_once = modifiers.iter().any(|m| m == "once");
        let final_handler = if is_once {
            self.wrap_once_handler(&[], handler)
        } else {
            handler.to_string()
        };
        self.push_line(&format!(
            "{var}.on_event({}, {final_handler})",
            quote_lira_string(event_name)
        ));
    }

    fn wrap_once_handler(&mut self, param_types: &[&str], handler: &str) -> String {
        let flag = self.fresh("once");
        let cb = self.fresh("cb");
        self.push_line(&format!("let {flag}: [bool] = [false]"));
        self.push_line(&format!("let {cb} = {handler}"));
        let mut param_list = Vec::with_capacity(param_types.len());
        let mut arg_list = Vec::with_capacity(param_types.len());
        for (i, ty) in param_types.iter().enumerate() {
            param_list.push(format!("__a{i}: {ty}"));
            arg_list.push(format!("__a{i}"));
        }
        let header = if param_list.is_empty() {
            String::from("||")
        } else {
            format!("|{}|", param_list.join(", "))
        };
        format!(
            "{header} {{ if !{flag}[0] {{\n{flag}[0] = true\n{cb}({})\n}} }}",
            arg_list.join(", ")
        )
    }

    // -------------------------------------------------------------------------
    // Component Invocations & Imported Elements
    // -------------------------------------------------------------------------

    fn emit_component_call(&mut self, elem: &Element) -> UiResult<String> {
        let info =
            self.analysis.components.get(&elem.name).ok_or_else(|| {
                UiError::new(elem.span, format!("Unknown component '{}'", elem.name))
            })?;
        let declared_props = info.props.clone();
        let has_default_slot = info.has_default_slot;
        let named_slots = info.named_slots.clone();

        // Map supplied named properties.
        let mut supplied: BTreeMap<&str, (&PropertyValue, Span)> = BTreeMap::new();
        let mut widget_passthrough_props: Vec<(&str, &PropertyValue, Span)> = Vec::new();
        let declared_names: BTreeSet<&str> =
            declared_props.iter().map(|p| p.name.as_str()).collect();

        for prop in &elem.properties {
            let Some((name, _mods, value)) = prop.as_named() else {
                return Err(UiError::new(
                    prop.span,
                    format!(
                        "Spread attributes are not supported on component invocation '{}'",
                        elem.name
                    ),
                ));
            };
            if declared_names.contains(name) {
                supplied.insert(name, (value, prop.span));
            } else if matches!(name, "id" | "visible" | "enabled" | "key") {
                widget_passthrough_props.push((name, value, prop.span));
            } else {
                return Err(UiError::new(
                    prop.span,
                    format!("Unknown prop '{name}' for component '{}'", elem.name),
                ));
            }
        }

        let mut call_args: Vec<String> = Vec::new();

        // 1. Construct `@reactive` props instance and sync reactive prop bindings.
        if !declared_props.is_empty() {
            let props_var = self.fresh("props");
            let mut field_inits: Vec<String> = Vec::with_capacity(declared_props.len());
            let mut reactive_updates: Vec<(String, String)> = Vec::new();

            for prop_decl in &declared_props {
                if let Some((val, span)) = supplied.get(prop_decl.name.as_str()) {
                    match val {
                        PropertyValue::Binding(raw) => {
                            let expr = self.rewrite_expr(&raw.source);
                            field_inits.push(format!("{}: ({expr})", prop_decl.name));
                            reactive_updates.push((prop_decl.name.clone(), expr));
                        }
                        _ => {
                            let expr = self.format_component_prop_static(
                                val,
                                &prop_decl.ty.source,
                                *span,
                                &format!("{}.{}", elem.name, prop_decl.name),
                            )?;
                            field_inits.push(format!("{}: {expr}", prop_decl.name));
                        }
                    }
                } else if let Some(default) = &prop_decl.default {
                    field_inits.push(format!("{}: ({})", prop_decl.name, default.source));
                } else if prop_decl.ty.source.trim().ends_with('?') {
                    field_inits.push(format!("{}: null", prop_decl.name));
                } else {
                    return Err(UiError::new(
                        elem.span,
                        format!(
                            "Missing required prop '{}' for component '{}'",
                            prop_decl.name, elem.name
                        ),
                    ));
                }
            }

            self.push_line(&format!(
                "let {props_var} = __LiuiProps_{} {{ {} }}",
                elem.name,
                field_inits.join(", ")
            ));

            for (field_name, expr) in reactive_updates {
                self.emit_effect(|cg| {
                    cg.push_line(&format!("{props_var}.{field_name} = ({expr})"));
                    Ok(())
                })?;
            }

            call_args.push(props_var);
        }

        // 2. Partition children into default slot vs named slots.
        let mut default_nodes: Vec<&Node> = Vec::new();
        let mut named_node_map: BTreeMap<String, Vec<&Node>> = BTreeMap::new();
        for child in &elem.children {
            if let Node::Slot(slot) = child {
                match &slot.name {
                    Some(name) => {
                        named_node_map
                            .entry(name.clone())
                            .or_default()
                            .extend(slot.children.iter());
                    }
                    None => {
                        default_nodes.extend(slot.children.iter());
                    }
                }
            } else {
                default_nodes.push(child);
            }
        }

        if has_default_slot {
            let slot_arg = self.emit_slot_children_array(&default_nodes)?;
            call_args.push(slot_arg);
        }
        for slot_name in &named_slots {
            let nodes = named_node_map
                .get(slot_name)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let slot_arg = self.emit_slot_children_array(nodes)?;
            call_args.push(slot_arg);
        }

        // 3. Pass active cleanup list (or create a fresh one for static mounts).
        let cleanups_arg = if let Some(active) = &self.cleanups_var {
            active.clone()
        } else {
            let c = self.fresh("comp_cleanups");
            self.push_line(&format!("let {c}: [fn() -> void] = []"));
            c
        };
        call_args.push(cleanups_arg);

        let res_var = self.fresh("comp");
        self.push_line(&format!(
            "let {res_var} = __liui_component_{}({})",
            elem.name,
            call_args.join(", ")
        ));

        // Apply any passthrough `Widget` interface props (`id`, `visible`, `enabled`).
        for (name, val, span) in widget_passthrough_props {
            match name {
                "id" => {
                    self.emit_typed_prop(
                        &res_var,
                        &PropTarget::Method {
                            name: "set_id",
                            ty: PropType::String,
                        },
                        val,
                        span,
                        "Widget.id",
                    )?;
                    if let PropertyValue::String(id_str) = val {
                        if self.try_claim_id_binding(id_str) {
                            self.push_line(&format!("let {id_str} = {res_var}"));
                        }
                    }
                }
                "visible" => {
                    self.emit_typed_prop(
                        &res_var,
                        &PropTarget::Method {
                            name: "set_visible",
                            ty: PropType::Bool,
                        },
                        val,
                        span,
                        "Widget.visible",
                    )?;
                }
                "enabled" => {
                    self.emit_typed_prop(
                        &res_var,
                        &PropTarget::Method {
                            name: "set_enabled",
                            ty: PropType::Bool,
                        },
                        val,
                        span,
                        "Widget.enabled",
                    )?;
                }
                _ => {}
            }
        }

        Ok(res_var)
    }

    fn emit_slot_children_array(&mut self, nodes: &[&Node]) -> UiResult<String> {
        let arr_var = self.fresh("slot_args");
        if nodes.is_empty() {
            self.push_line(&format!("let {arr_var}: [Widget] = []"));
            return Ok(arr_var);
        }

        let all_plain_elements = nodes.iter().all(|n| matches!(n, Node::Element(_)));
        if all_plain_elements {
            let mut child_vars = Vec::with_capacity(nodes.len());
            for node in nodes {
                if let Node::Element(el) = node {
                    child_vars.push(self.emit_element_expr(el)?);
                }
            }
            self.push_line(&format!(
                "let {arr_var}: [Widget] = [{}]",
                child_vars.join(", ")
            ));
        } else {
            let frag = self.fresh("slot_frag");
            self.push_line(&format!("let {frag} = fragment()"));
            for node in nodes {
                self.emit_node(node, &frag)?;
            }
            self.push_line(&format!("let {arr_var}: [Widget] = [{frag}]"));
        }
        Ok(arr_var)
    }

    fn format_component_prop_static(
        &self,
        val: &PropertyValue,
        ty_src: &str,
        span: Span,
        context: &str,
    ) -> UiResult<String> {
        match val {
            PropertyValue::String(s) => Ok(quote_lira_string(s)),
            PropertyValue::Int(n) => {
                if ty_src.trim() == "float" {
                    Ok(format!("{n}.0"))
                } else {
                    Ok(format_lira_int(*n))
                }
            }
            PropertyValue::Float(f) => format_lira_float(*f, span),
            PropertyValue::Bool(b) => Ok(if *b { "true" } else { "false" }.to_string()),
            PropertyValue::Null => Ok(String::from("null")),
            PropertyValue::Lambda(raw) => Ok(self.rewrite_expr(&raw.source)),
            PropertyValue::Reference(raw) => Ok(self.rewrite_expr(&raw.source)),
            PropertyValue::Array(items) => {
                let mut rendered = Vec::with_capacity(items.len());
                for item in items {
                    rendered.push(self.format_component_prop_static(item, "", span, context)?);
                }
                Ok(format!("[{}]", rendered.join(", ")))
            }
            _ => Err(UiError::new(
                span,
                format!("Unsupported value for component prop '{context}'"),
            )),
        }
    }

    fn emit_imported_element(&mut self, elem: &Element, target_fn: &str) -> UiResult<String> {
        let mut args = Vec::new();
        for prop in &elem.properties {
            let Some((_name, _mods, value)) = prop.as_named() else {
                return Err(UiError::new(
                    prop.span,
                    format!("Spread attributes are not supported on '{}'", elem.name),
                ));
            };
            let arg = match value {
                PropertyValue::Binding(raw) => format!("({})", self.rewrite_expr(&raw.source)),
                _ => self.format_component_prop_static(value, "", prop.span, &elem.name)?,
            };
            args.push(arg);
        }
        let var = self.fresh("ext");
        self.push_line(&format!("let {var} = {target_fn}({})", args.join(", ")));
        Ok(var)
    }

    // -------------------------------------------------------------------------
    // Reactive Effect Emission (with automatic cleanup registration)
    // -------------------------------------------------------------------------

    fn emit_effect<F>(&mut self, body: F) -> UiResult<()>
    where
        F: FnOnce(&mut Self) -> UiResult<()>,
    {
        if let Some(cleanups) = self.cleanups_var.clone() {
            let eff_var = self.fresh("eff");
            self.push_line(&format!("let {eff_var} = effect(|| {{"));
            self.indent += 1;
            body(self)?;
            self.indent -= 1;
            self.push_line("})");
            self.push_line(&format!("{cleanups}.push(|| {{ {eff_var}.dispose() }})"));
        } else {
            self.push_line("effect(|| {");
            self.indent += 1;
            body(self)?;
            self.indent -= 1;
            self.push_line("})");
        }
        Ok(())
    }
}

// =============================================================================
// Formatting, Rewriting, and Validation Helpers
// =============================================================================

fn format_static_typed_value(
    value: &PropertyValue,
    ty: PropType,
    span: Span,
    context: &str,
) -> UiResult<String> {
    match (ty, value) {
        (PropType::String, PropertyValue::String(s)) => Ok(quote_lira_string(s)),
        (PropType::String, PropertyValue::Int(n)) => Ok(quote_lira_string(&n.to_string())),
        (PropType::String, PropertyValue::Float(f)) => {
            Ok(quote_lira_string(&format_lira_float(*f, span)?))
        }
        (PropType::String, PropertyValue::Bool(b)) => {
            Ok(quote_lira_string(if *b { "true" } else { "false" }))
        }
        (PropType::Int, PropertyValue::Int(n)) => Ok(format_lira_int(*n)),
        (PropType::Float, PropertyValue::Float(f)) => format_lira_float(*f, span),
        (PropType::Float, PropertyValue::Int(n)) => Ok(format!("{n}.0")),
        (PropType::Bool, PropertyValue::Bool(b)) => {
            Ok(if *b { "true" } else { "false" }.to_string())
        }
        _ => Err(UiError::new(
            span,
            format!("Type mismatch for '{context}': expected {ty:?} value"),
        )),
    }
}

fn static_style_scalar_string(value: &PropertyValue) -> Option<String> {
    match value {
        PropertyValue::String(s) => Some(s.clone()),
        PropertyValue::Int(n) => Some(n.to_string()),
        PropertyValue::Float(f) if f.is_finite() => Some(f.to_string()),
        PropertyValue::Bool(b) => Some(if *b { "true" } else { "false" }.to_string()),
        PropertyValue::Null => Some(String::new()),
        _ => None,
    }
}

fn infer_const_array_type(items: &[PropertyValue]) -> Option<String> {
    let first = items.first()?;
    let elem_ty = match first {
        PropertyValue::String(_) => "string",
        PropertyValue::Int(_) => "int",
        PropertyValue::Float(_) => "float",
        PropertyValue::Bool(_) => "bool",
        _ => return None,
    };
    let homogeneous = items.iter().all(|item| {
        matches!(
            (elem_ty, item),
            ("string", PropertyValue::String(_))
                | ("int", PropertyValue::Int(_))
                | ("float", PropertyValue::Float(_))
                | ("bool", PropertyValue::Bool(_))
        )
    });
    if homogeneous {
        Some(format!("[{elem_ty}]"))
    } else {
        None
    }
}

fn quote_lira_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\0' => out.push_str("\\0"),
            '$' => out.push_str("\\$"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn format_lira_int(v: i64) -> String {
    if v == i64::MIN {
        String::from("(-9223372036854775807 - 1)")
    } else {
        v.to_string()
    }
}

fn format_lira_float(v: f64, span: Span) -> UiResult<String> {
    if !v.is_finite() {
        return Err(UiError::new(
            span,
            "Non-finite floating-point literal is not supported in Lira codegen",
        ));
    }
    let mut s = String::new();
    let _ = write!(s, "{v}");
    if !s.contains('.') && !s.contains('e') && !s.contains('E') {
        s.push_str(".0");
    }
    Ok(s)
}

pub(crate) fn is_valid_lira_ident(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_') {
        return false;
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

pub(crate) fn is_lira_keyword(s: &str) -> bool {
    matches!(
        s,
        "let"
            | "var"
            | "fn"
            | "if"
            | "else"
            | "for"
            | "while"
            | "loop"
            | "match"
            | "return"
            | "break"
            | "continue"
            | "class"
            | "struct"
            | "enum"
            | "interface"
            | "trait"
            | "impl"
            | "import"
            | "pub"
            | "const"
            | "true"
            | "false"
            | "null"
            | "self"
            | "super"
            | "in"
            | "as"
            | "is"
            | "spawn"
            | "select"
            | "extern"
            | "type"
            | "override"
            | "extends"
            | "and"
            | "or"
            | "not"
            | "where"
            | "async"
            | "await"
            | "try"
            | "catch"
    )
}

fn is_safe_id_binding(name: &str) -> bool {
    if !is_valid_lira_ident(name) || is_lira_keyword(name) || name.starts_with("__") {
        return false;
    }
    !matches!(
        name,
        "state"
            | "props"
            | "computed"
            | "vbox"
            | "hbox"
            | "grid"
            | "scroll_view"
            | "panel"
            | "card"
            | "spacer"
            | "divider"
            | "overlay"
            | "modal"
            | "fragment"
            | "label"
            | "image"
            | "progress_bar"
            | "button"
            | "text_field"
            | "checkbox"
            | "slider"
            | "effect"
            | "signal"
            | "batch"
            | "untrack"
            | "App"
            | "Window"
            | "Widget"
    )
}

fn is_event_prop_name(name: &str) -> bool {
    name.starts_with("on") && name.len() > 2 && name.as_bytes()[2].is_ascii_uppercase()
}

fn camel_to_snake(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 4);
    for (i, ch) in s.chars().enumerate() {
        if ch.is_ascii_uppercase() {
            if i > 0 {
                out.push('_');
            }
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push(ch);
        }
    }
    out
}

fn sanitize_ident(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() {
        out.push('x');
    }
    out
}

/// Normalize a `.liui` pipe lambda (`|| expr`, `|v| expr`, `|v: T| { ... }`) for
/// a `fn(...) -> void` GUI event callback:
/// - Annotates untyped parameters using `expected_params` when available.
/// - Rewrites `computed.<field>` references inside component bodies.
/// - Wraps non-block expression bodies in `{ <body>\n return }` so even value-returning
///   expressions cleanly satisfy `fn(...) -> void` in `lirac`.
fn lower_event_lambda(
    raw: &str,
    expected_params: &[&str],
    computed_fields: Option<&BTreeSet<String>>,
) -> String {
    let trimmed = raw.trim();
    let rewrite = |s: &str| -> String {
        match computed_fields {
            Some(fields) if !fields.is_empty() => rewrite_computed_refs(s, fields),
            _ => s.to_string(),
        }
    };

    let Some((raw_params, raw_body)) = split_lambda_header_and_body(trimmed) else {
        return rewrite(trimmed);
    };

    let header = if raw_params.is_empty() {
        String::from("||")
    } else {
        let mut annotated = Vec::new();
        for (idx, param) in split_top_level_commas(raw_params).into_iter().enumerate() {
            let p = param.trim();
            if p.is_empty() {
                continue;
            }
            if p.contains(':') {
                annotated.push(p.to_string());
            } else if let Some(expected_ty) = expected_params.get(idx) {
                annotated.push(format!("{p}: {expected_ty}"));
            } else {
                annotated.push(p.to_string());
            }
        }
        format!("|{}|", annotated.join(", "))
    };

    let body = rewrite(raw_body.trim());
    if body.starts_with('{') && body.ends_with('}') {
        format!("{header} {body}")
    } else {
        format!("{header} {{ {body}\nlet _ = 0 }}")
    }
}

/// Promote top-level `let <ident>` bindings in a `script { ... }` block (brace
/// depth 0) to `var <ident>` so `lirac` registers them as global capture cells
/// accessible from the generated `build_ui()` and component builder functions.
/// Nested `let` bindings inside classes, functions, blocks, strings, and
/// comments are preserved verbatim.
fn promote_top_level_script_lets(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut brace_depth = 0usize;
    let mut paren_depth = 0usize;
    let mut bracket_depth = 0usize;
    let mut interp_brace_depths: Vec<usize> = Vec::new();
    let mut at_stmt_start = true;
    let mut saw_pub = false;

    while i < len {
        // Handle braces inside `${...}` template string interpolations cleanly.
        if !interp_brace_depths.is_empty() {
            if bytes[i] == b'}' {
                if let Some(depth) = interp_brace_depths.last_mut() {
                    if *depth == 0 {
                        interp_brace_depths.pop();
                        out.push('}');
                        i += 1;
                        i = scan_string_segment(src, i, &mut out, &mut interp_brace_depths);
                        continue;
                    }
                    *depth -= 1;
                }
                out.push('}');
                i += 1;
                continue;
            }
            if bytes[i] == b'{' {
                if let Some(depth) = interp_brace_depths.last_mut() {
                    *depth += 1;
                }
                out.push('{');
                i += 1;
                continue;
            }
        }

        // Line comment
        if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            let start = i;
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            out.push_str(&src[start..i]);
            continue;
        }
        // Block comment
        if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            let start = i;
            i += 2;
            while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(len);
            out.push_str(&src[start..i]);
            continue;
        }
        // String literal (interpolation-aware so nested `"..."` inside `${...}` stays balanced)
        if bytes[i] == b'"' {
            out.push('"');
            i += 1;
            i = scan_string_segment(src, i, &mut out, &mut interp_brace_depths);
            at_stmt_start = false;
            saw_pub = false;
            continue;
        }
        // Char literal
        if bytes[i] == b'\'' {
            let start = i;
            i += 1;
            while i < len {
                if bytes[i] == b'\\' && i + 1 < len {
                    i += 2;
                } else if bytes[i] == b'\'' {
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
            out.push_str(&src[start..i]);
            at_stmt_start = false;
            saw_pub = false;
            continue;
        }

        if !interp_brace_depths.is_empty() {
            let ch = src[i..].chars().next().unwrap_or('\0');
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }

        match bytes[i] {
            b'\n' | b';' => {
                out.push(bytes[i] as char);
                i += 1;
                if brace_depth == 0 && paren_depth == 0 && bracket_depth == 0 {
                    at_stmt_start = true;
                    saw_pub = false;
                }
                continue;
            }
            b' ' | b'\t' | b'\r' => {
                out.push(bytes[i] as char);
                i += 1;
                continue;
            }
            b'{' => {
                brace_depth += 1;
                at_stmt_start = false;
                saw_pub = false;
                out.push('{');
                i += 1;
                continue;
            }
            b'}' => {
                brace_depth = brace_depth.saturating_sub(1);
                if brace_depth == 0 && paren_depth == 0 && bracket_depth == 0 {
                    at_stmt_start = true;
                    saw_pub = false;
                }
                out.push('}');
                i += 1;
                continue;
            }
            b'(' => {
                paren_depth += 1;
                at_stmt_start = false;
                saw_pub = false;
                out.push('(');
                i += 1;
                continue;
            }
            b')' => {
                paren_depth = paren_depth.saturating_sub(1);
                out.push(')');
                i += 1;
                continue;
            }
            b'[' => {
                bracket_depth += 1;
                at_stmt_start = false;
                saw_pub = false;
                out.push('[');
                i += 1;
                continue;
            }
            b']' => {
                bracket_depth = bracket_depth.saturating_sub(1);
                out.push(']');
                i += 1;
                continue;
            }
            _ => {}
        }

        if is_ident_start(bytes[i]) {
            let start = i;
            i += 1;
            while i < len && is_ident_continue(bytes[i]) {
                i += 1;
            }
            let ident = &src[start..i];
            let at_top = brace_depth == 0 && paren_depth == 0 && bracket_depth == 0;
            if at_top && at_stmt_start && ident == "pub" {
                out.push_str(ident);
                saw_pub = true;
                continue;
            }
            if at_top && (at_stmt_start || saw_pub) && ident == "let" {
                // Only promote plain variable declarations (`let name ...`),
                // not destructuring patterns like `let (a, b) = ...`.
                let mut j = i;
                while j < len && matches!(bytes[j], b' ' | b'\t') {
                    j += 1;
                }
                if j < len && is_ident_start(bytes[j]) {
                    out.push_str("var");
                    at_stmt_start = false;
                    saw_pub = false;
                    continue;
                }
            }
            out.push_str(ident);
            at_stmt_start = false;
            saw_pub = false;
            continue;
        }

        let ch = src[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
        at_stmt_start = false;
        saw_pub = false;
    }

    out
}

pub(crate) fn split_lambda_header_and_body(src: &str) -> Option<(&str, &str)> {
    if let Some(rest) = src.strip_prefix("||") {
        return Some(("", rest));
    }
    let rest = src.strip_prefix('|')?;
    let bytes = rest.as_bytes();
    let mut depth = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'(' | b'[' | b'<' | b'{' => depth += 1,
            b')' | b']' | b'>' | b'}' => depth = depth.saturating_sub(1),
            b'|' if depth == 0 => {
                return Some((&rest[..i], &rest[i + 1..]));
            }
            _ => {}
        }
        i += 1;
    }
    None
}

pub(crate) fn split_top_level_commas(src: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let bytes = src.as_bytes();
    let mut depth = 0usize;
    let mut start = 0usize;
    for (i, &b) in bytes.iter().enumerate() {
        match b {
            b'(' | b'[' | b'<' | b'{' => depth += 1,
            b')' | b']' | b'>' | b'}' => depth = depth.saturating_sub(1),
            b',' if depth == 0 => {
                parts.push(&src[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&src[start..]);
    parts
}

/// Token-aware rewrite of `computed.<field>` -> `__liui_c_<field>.get()` for
/// declared component computed properties. Preserves comments, char literals,
/// and plain string literal text while still rewriting inside `${...}` template
/// string interpolations.
fn rewrite_computed_refs(src: &str, fields: &BTreeSet<String>) -> String {
    let mut out = String::with_capacity(src.len());
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    // Track brace depths when scanning inside `${...}` string interpolations.
    let mut interp_brace_depths: Vec<usize> = Vec::new();

    while i < len {
        // Closing brace of an active string interpolation resumes string mode.
        if bytes[i] == b'}' && !interp_brace_depths.is_empty() {
            if let Some(depth) = interp_brace_depths.last_mut() {
                if *depth == 0 {
                    interp_brace_depths.pop();
                    out.push('}');
                    i += 1;
                    // Resume scanning the outer template string literal.
                    i = scan_string_segment(src, i, &mut out, &mut interp_brace_depths);
                    continue;
                }
                *depth -= 1;
            }
            out.push('}');
            i += 1;
            continue;
        }
        if bytes[i] == b'{' && !interp_brace_depths.is_empty() {
            if let Some(depth) = interp_brace_depths.last_mut() {
                *depth += 1;
            }
            out.push('{');
            i += 1;
            continue;
        }

        // Line comment `// ...`
        if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            let start = i;
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            out.push_str(&src[start..i]);
            continue;
        }

        // Block comment `/* ... */`
        if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            let start = i;
            i += 2;
            while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(len);
            out.push_str(&src[start..i]);
            continue;
        }

        // Char literal `'...'`
        if bytes[i] == b'\'' {
            let start = i;
            i += 1;
            while i < len {
                if bytes[i] == b'\\' && i + 1 < len {
                    i += 2;
                } else if bytes[i] == b'\'' {
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
            out.push_str(&src[start..i]);
            continue;
        }

        // String literal `"..."` (may contain `${...}` interpolations).
        if bytes[i] == b'"' {
            out.push('"');
            i += 1;
            i = scan_string_segment(src, i, &mut out, &mut interp_brace_depths);
            continue;
        }

        // Identifier check for `computed.<field>`.
        if is_ident_start(bytes[i]) {
            let prev_is_dot = out.trim_end().ends_with('.');
            let start = i;
            i += 1;
            while i < len && is_ident_continue(bytes[i]) {
                i += 1;
            }
            let ident = &src[start..i];
            if ident == "computed" && !prev_is_dot {
                // Peek past optional whitespace for `.` + `<field>`.
                let mut j = i;
                while j < len && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j < len && bytes[j] == b'.' {
                    j += 1;
                    while j < len && bytes[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    let field_start = j;
                    if j < len && is_ident_start(bytes[j]) {
                        j += 1;
                        while j < len && is_ident_continue(bytes[j]) {
                            j += 1;
                        }
                        let field = &src[field_start..j];
                        if fields.contains(field) {
                            let _ = write!(out, "__liui_c_{field}.get()");
                            i = j;
                            continue;
                        }
                    }
                }
            }
            out.push_str(ident);
            continue;
        }

        // Copy UTF-8 scalar intact.
        let ch = src[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

pub(crate) fn scan_string_segment(
    src: &str,
    mut i: usize,
    out: &mut String,
    interp_brace_depths: &mut Vec<usize>,
) -> usize {
    let bytes = src.as_bytes();
    let len = bytes.len();
    while i < len {
        if bytes[i] == b'\\' && i + 1 < len {
            out.push('\\');
            let next_ch = src[i + 1..].chars().next().unwrap_or('\0');
            out.push(next_ch);
            i += 1 + next_ch.len_utf8();
        } else if bytes[i] == b'"' {
            out.push('"');
            return i + 1;
        } else if bytes[i] == b'$' && i + 1 < len && bytes[i + 1] == b'{' {
            out.push_str("${");
            interp_brace_depths.push(0);
            return i + 2;
        } else {
            let ch = src[i..].chars().next().unwrap_or('\0');
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    i
}

pub(crate) const fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

pub(crate) const fn is_ident_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lowers_static_window_and_omits_reactive_import() {
        let src = r#"
Window {
    title: "Static App"
    width: 400
    height: 300

    VBox {
        spacing: 8
        Label { text: "Hello \$world" }
    }
}
"#;
        let lira = compile_to_lira(src).expect("should lower static UI");
        assert!(lira.contains("import gui.core"));
        assert!(lira.contains("import gui.widgets"));
        assert!(!lira.contains("import std.reactive"));
        assert!(lira.contains("pub fn build_ui() -> Window"));
        assert!(lira.contains("Window.new(\"Static App\", 400, 300)"));
        assert!(lira.contains("label(\"Hello \\$world\")"));
    }

    #[test]
    fn lowers_with_custom_entry_and_main_app() {
        let src = r#"
Window {
    title: "Demo"
    Label { text: "Hi" }
}
"#;
        let opts = LowerOptions {
            entry_fn: String::from("create_main_window"),
            emit_main_app: Some(String::from("DemoApp")),
        };
        let lira = compile_to_lira_with_options(src, &opts).expect("should lower with options");
        assert!(lira.contains("pub fn create_main_window() -> Window"));
        assert!(lira.contains("fn main()"));
        assert!(lira.contains("App.new(\"DemoApp\")"));
        assert!(lira.contains("let __win = create_main_window()"));
        assert!(lira.contains("__app.run()"));
    }

    #[test]
    fn rejects_unsupported_widget_with_accurate_span() {
        let src = "VBox {\n    UnknownWidget { text: \"hi\" }\n}\n";
        let err = compile_to_lira(src).unwrap_err();
        assert_eq!(err.span(), Span::new(2, 5));
        assert!(err.message.contains("UnknownWidget"));
    }

    #[test]
    fn rejects_invalid_two_way_binding_with_span() {
        let src = "VBox {\n    Label {\n        text: <=> state.name\n    }\n}\n";
        let err = compile_to_lira(src).unwrap_err();
        assert_eq!(err.span(), Span::new(3, 9));
        assert!(err.message.contains("Two-way binding"));
        assert!(err.message.contains("Label.text"));
    }

    #[test]
    fn rewrites_computed_refs_preserving_strings_and_comments() {
        let mut fields = BTreeSet::new();
        fields.insert(String::from("doubled"));
        fields.insert(String::from("isEmpty"));

        let input = r#"// computed.doubled in comment
let s = "literal computed.doubled and ${computed.doubled}"
if computed.isEmpty { other.computed.doubled } else { computed.doubled + 1 }"#;
        let output = rewrite_computed_refs(input, &fields);
        assert!(output.contains("// computed.doubled in comment"));
        assert!(output.contains("\"literal computed.doubled and ${__liui_c_doubled.get()}\""));
        assert!(output.contains("if __liui_c_isEmpty.get()"));
        assert!(output.contains("other.computed.doubled"));
        assert!(output.contains("__liui_c_doubled.get() + 1"));
    }

    #[test]
    fn promotes_only_top_level_script_lets_across_interpolated_strings() {
        let src = r#"
@reactive
class S {
    pub var count: int
    pub fn describe(self) -> string {
        let local = "Count: ${if self.count > 0 { "pos" } else { "neg" }}"
        return local
    }
}
let state = S { count: 1 }
pub let exported = 42
"#;
        let promoted = promote_top_level_script_lets(src);
        assert!(promoted.contains("let local = \"Count:"));
        assert!(promoted.contains("var state = S { count: 1 }"));
        assert!(promoted.contains("pub var exported = 42"));
    }
}

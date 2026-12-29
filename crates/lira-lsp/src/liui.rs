//! Full `.liui` declarative UI language support for `lira-lsp`.
//!
//! Provides diagnostics, context-aware completions, rich Markdown hover,
//! hierarchical document symbols, same-file and cross-file go-to-definition,
//! clickable document links, and folding ranges for `.liui` documents.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use lira_ui::{
    ComponentDecl, ComputedDecl, ConstDecl, Element, ImportDecl, LifecycleKind, LiuiFile,
    LowerOptions, Node, ObjectEntry, PropDecl, PropertyKind, PropertyValue, RawExpr, Span,
    SpreadExpr, StateDecl, UiError,
};
use tower_lsp::lsp_types::*;

use crate::utils;

/// Return `true` if `uri` points to a `.liui` UI document.
pub fn is_liui_uri(uri: &Url) -> bool {
    uri.path().ends_with(".liui")
}

// =============================================================================
// Built-in Widget, Directive, and Section Metadata
// =============================================================================

#[derive(Debug, Clone, Copy)]
struct PropSpec {
    name: &'static str,
    ty: &'static str,
    description: &'static str,
}

#[derive(Debug, Clone, Copy)]
struct EventSpec {
    name: &'static str,
    signature: &'static str,
    description: &'static str,
}

#[derive(Debug, Clone, Copy)]
struct WidgetDoc {
    name: &'static str,
    role: &'static str,
    is_container: bool,
    is_window: bool,
    two_way: Option<&'static str>,
    props: &'static [PropSpec],
    events: &'static [EventSpec],
}

#[derive(Debug, Clone, Copy)]
struct DirectiveDoc {
    name: &'static str,
    syntax: &'static str,
    description: &'static str,
    example: &'static str,
}

#[derive(Debug, Clone, Copy)]
struct SectionDoc {
    name: &'static str,
    detail: &'static str,
    description: &'static str,
}

const COMMON_WIDGET_PROPS: &[PropSpec] = &[
    PropSpec {
        name: "id",
        ty: "string",
        description: "Unique widget identifier.",
    },
    PropSpec {
        name: "visible",
        ty: "bool",
        description: "Whether the widget is visible.",
    },
    PropSpec {
        name: "enabled",
        ty: "bool",
        description: "Whether user interaction is enabled.",
    },
    PropSpec {
        name: "width",
        ty: "int",
        description: "Explicit width in pixels.",
    },
    PropSpec {
        name: "height",
        ty: "int",
        description: "Explicit height in pixels.",
    },
    PropSpec {
        name: "opacity",
        ty: "float",
        description: "Opacity in the range `0.0..=1.0`.",
    },
    PropSpec {
        name: "style",
        ty: "object",
        description: "Inline style properties (`color`, `fontSize`, `fontWeight`, etc.).",
    },
    PropSpec {
        name: "key",
        ty: "string",
        description: "Stable reconciliation key for dynamic lists.",
    },
];

const CONTAINER_WIDGET_PROPS: &[PropSpec] = &[PropSpec {
    name: "padding",
    ty: "int",
    description: "Inner padding around child widgets in pixels.",
}];

const COMMON_WIDGET_EVENTS: &[EventSpec] = &[
    EventSpec {
        name: "onClick",
        signature: "|| -> void",
        description: "Invoked when the widget is clicked.",
    },
    EventSpec {
        name: "onFocus",
        signature: "|| -> void",
        description: "Invoked when the widget gains keyboard focus.",
    },
    EventSpec {
        name: "onBlur",
        signature: "|| -> void",
        description: "Invoked when the widget loses keyboard focus.",
    },
];

const WIDGETS: &[WidgetDoc] = &[
    WidgetDoc {
        name: "Window",
        role: "Top-level native application window (valid only as the root element of a `.liui` file).",
        is_container: true,
        is_window: true,
        two_way: None,
        props: &[
            PropSpec {
                name: "title",
                ty: "string",
                description: "Window title shown in the title bar.",
            },
            PropSpec {
                name: "width",
                ty: "int",
                description: "Initial or reactive window width in pixels.",
            },
            PropSpec {
                name: "height",
                ty: "int",
                description: "Initial or reactive window height in pixels.",
            },
            PropSpec {
                name: "visible",
                ty: "bool",
                description: "Controls window visibility.",
            },
            PropSpec {
                name: "resizable",
                ty: "bool",
                description: "Whether the user can resize the window.",
            },
        ],
        events: &[
            EventSpec {
                name: "onClose",
                signature: "|| -> void",
                description: "Invoked when the window close button is triggered.",
            },
            EventSpec {
                name: "onResize",
                signature: "|width: int, height: int| -> void",
                description: "Invoked when the window dimensions change.",
            },
        ],
    },
    WidgetDoc {
        name: "VBox",
        role: "Vertical flex layout container that stacks children top-to-bottom.",
        is_container: true,
        is_window: false,
        two_way: None,
        props: &[
            PropSpec {
                name: "spacing",
                ty: "int",
                description: "Vertical gap between children in pixels.",
            },
            PropSpec {
                name: "align",
                ty: "string",
                description: "Cross-axis alignment (`\"start\"`, `\"center\"`, `\"end\"`, `\"stretch\"`).",
            },
            PropSpec {
                name: "justify",
                ty: "string",
                description: "Main-axis distribution (`\"start\"`, `\"center\"`, `\"end\"`, `\"space-between\"`).",
            },
        ],
        events: &[],
    },
    WidgetDoc {
        name: "HBox",
        role: "Horizontal flex layout container that arranges children left-to-right.",
        is_container: true,
        is_window: false,
        two_way: None,
        props: &[
            PropSpec {
                name: "spacing",
                ty: "int",
                description: "Horizontal gap between children in pixels.",
            },
            PropSpec {
                name: "align",
                ty: "string",
                description: "Cross-axis alignment (`\"start\"`, `\"center\"`, `\"end\"`, `\"stretch\"`).",
            },
            PropSpec {
                name: "justify",
                ty: "string",
                description: "Main-axis distribution (`\"start\"`, `\"center\"`, `\"end\"`, `\"space-between\"`).",
            },
        ],
        events: &[],
    },
    WidgetDoc {
        name: "Grid",
        role: "Multi-column grid layout container.",
        is_container: true,
        is_window: false,
        two_way: None,
        props: &[
            PropSpec {
                name: "columns",
                ty: "int",
                description: "Number of equal-width grid columns.",
            },
            PropSpec {
                name: "rowGap",
                ty: "int",
                description: "Gap between grid rows in pixels.",
            },
            PropSpec {
                name: "columnGap",
                ty: "int",
                description: "Gap between grid columns in pixels.",
            },
        ],
        events: &[],
    },
    WidgetDoc {
        name: "ScrollView",
        role: "Scrollable viewport container for overflowing content.",
        is_container: true,
        is_window: false,
        two_way: None,
        props: &[PropSpec {
            name: "direction",
            ty: "string",
            description: "Scroll axis (`\"vertical\"`, `\"horizontal\"`, or `\"both\"`).",
        }],
        events: &[],
    },
    WidgetDoc {
        name: "Panel",
        role: "Titled container surface grouping related widgets.",
        is_container: true,
        is_window: false,
        two_way: None,
        props: &[PropSpec {
            name: "title",
            ty: "string",
            description: "Heading title displayed for the panel.",
        }],
        events: &[],
    },
    WidgetDoc {
        name: "Card",
        role: "Elevated card container with optional title and elevation shadow.",
        is_container: true,
        is_window: false,
        two_way: None,
        props: &[
            PropSpec {
                name: "title",
                ty: "string",
                description: "Card header title.",
            },
            PropSpec {
                name: "elevation",
                ty: "int",
                description: "Shadow elevation level.",
            },
        ],
        events: &[],
    },
    WidgetDoc {
        name: "Spacer",
        role: "Empty spacing element used to separate siblings or push items apart.",
        is_container: false,
        is_window: false,
        two_way: None,
        props: &[PropSpec {
            name: "size",
            ty: "int",
            description: "Fixed spacer length in pixels.",
        }],
        events: &[],
    },
    WidgetDoc {
        name: "Divider",
        role: "Visual horizontal or vertical separator rule.",
        is_container: false,
        is_window: false,
        two_way: None,
        props: &[
            PropSpec {
                name: "orientation",
                ty: "string",
                description: "Rule orientation (`\"horizontal\"` or `\"vertical\"`).",
            },
            PropSpec {
                name: "thickness",
                ty: "int",
                description: "Line thickness in pixels.",
            },
        ],
        events: &[],
    },
    WidgetDoc {
        name: "Overlay",
        role: "Layered container positioning children on top of underlying content.",
        is_container: true,
        is_window: false,
        two_way: None,
        props: &[PropSpec {
            name: "alignment",
            ty: "string",
            description: "Overlay content alignment (`\"center\"`, `\"top-right\"`, etc.).",
        }],
        events: &[],
    },
    WidgetDoc {
        name: "Modal",
        role: "Modal dialog overlay container.",
        is_container: true,
        is_window: false,
        two_way: None,
        props: &[
            PropSpec {
                name: "title",
                ty: "string",
                description: "Modal dialog title.",
            },
            PropSpec {
                name: "open",
                ty: "bool",
                description: "Controls whether the modal dialog is open.",
            },
        ],
        events: &[EventSpec {
            name: "onClose",
            signature: "|| -> void",
            description: "Invoked when the modal requests dismissal.",
        }],
    },
    WidgetDoc {
        name: "Fragment",
        role: "Wrapperless grouping node that mounts children without an extra layout container.",
        is_container: true,
        is_window: false,
        two_way: None,
        props: &[],
        events: &[],
    },
    WidgetDoc {
        name: "Label",
        role: "Static or reactive text display widget.",
        is_container: false,
        is_window: false,
        two_way: None,
        props: &[
            PropSpec {
                name: "text",
                ty: "string",
                description: "Text content displayed by the label.",
            },
            PropSpec {
                name: "content",
                ty: "string",
                description: "Alias for `text`.",
            },
            PropSpec {
                name: "fontSize",
                ty: "int",
                description: "Font size in pixels.",
            },
            PropSpec {
                name: "color",
                ty: "string",
                description: "Text color (hex or named color).",
            },
        ],
        events: &[],
    },
    WidgetDoc {
        name: "Image",
        role: "Image display widget for local or remote assets.",
        is_container: false,
        is_window: false,
        two_way: None,
        props: &[
            PropSpec {
                name: "src",
                ty: "string",
                description: "Image asset path or URI.",
            },
            PropSpec {
                name: "source",
                ty: "string",
                description: "Alias for `src`.",
            },
            PropSpec {
                name: "alt",
                ty: "string",
                description: "Accessible alternate text description.",
            },
            PropSpec {
                name: "fit",
                ty: "string",
                description: "Image scaling mode (`\"contain\"`, `\"cover\"`, `\"fill\"`).",
            },
        ],
        events: &[],
    },
    WidgetDoc {
        name: "ProgressBar",
        role: "Determinate or indeterminate progress indicator widget.",
        is_container: false,
        is_window: false,
        two_way: None,
        props: &[
            PropSpec {
                name: "value",
                ty: "float",
                description: "Current progress value between `min` and `max`.",
            },
            PropSpec {
                name: "min",
                ty: "float",
                description: "Minimum progress bound (default `0.0`).",
            },
            PropSpec {
                name: "max",
                ty: "float",
                description: "Maximum progress bound (default `1.0`).",
            },
            PropSpec {
                name: "indeterminate",
                ty: "bool",
                description: "Display an indeterminate loading animation.",
            },
        ],
        events: &[],
    },
    WidgetDoc {
        name: "Button",
        role: "Interactive push button triggering an action on click.",
        is_container: false,
        is_window: false,
        two_way: None,
        props: &[
            PropSpec {
                name: "text",
                ty: "string",
                description: "Button label text.",
            },
            PropSpec {
                name: "label",
                ty: "string",
                description: "Alias for `text`.",
            },
            PropSpec {
                name: "primary",
                ty: "bool",
                description: "Render with primary action emphasis.",
            },
            PropSpec {
                name: "variant",
                ty: "string",
                description: "Visual button style variant (`\"primary\"`, `\"secondary\"`, `\"ghost\"`).",
            },
        ],
        events: &[EventSpec {
            name: "onClick",
            signature: "|| -> void",
            description: "Invoked when the button is clicked.",
        }],
    },
    WidgetDoc {
        name: "TextField",
        role: "Single-line editable text input widget.",
        is_container: false,
        is_window: false,
        two_way: Some("Supports `<=>` two-way binding on `value` / `text`."),
        props: &[
            PropSpec {
                name: "value",
                ty: "string",
                description: "Current text value (supports `<=>` two-way binding).",
            },
            PropSpec {
                name: "text",
                ty: "string",
                description: "Alias for `value`.",
            },
            PropSpec {
                name: "placeholder",
                ty: "string",
                description: "Placeholder hint shown when empty.",
            },
            PropSpec {
                name: "readonly",
                ty: "bool",
                description: "Prevent user edits while remaining selectable.",
            },
        ],
        events: &[
            EventSpec {
                name: "onChange",
                signature: "|value: string| -> void",
                description: "Invoked whenever the input text changes.",
            },
            EventSpec {
                name: "onInput",
                signature: "|value: string| -> void",
                description: "Alias for `onChange`.",
            },
            EventSpec {
                name: "onSubmit",
                signature: "|| -> void",
                description: "Invoked when the user presses Enter.",
            },
        ],
    },
    WidgetDoc {
        name: "Checkbox",
        role: "Boolean toggle checkbox widget.",
        is_container: false,
        is_window: false,
        two_way: Some("Supports `<=>` two-way binding on `checked` / `value`."),
        props: &[
            PropSpec {
                name: "checked",
                ty: "bool",
                description: "Whether the checkbox is checked (supports `<=>` two-way binding).",
            },
            PropSpec {
                name: "label",
                ty: "string",
                description: "Label text displayed beside the checkbox.",
            },
            PropSpec {
                name: "text",
                ty: "string",
                description: "Alias for `label`.",
            },
        ],
        events: &[EventSpec {
            name: "onChange",
            signature: "|checked: bool| -> void",
            description: "Invoked when the checked state toggles.",
        }],
    },
    WidgetDoc {
        name: "Slider",
        role: "Interactive numeric range slider widget.",
        is_container: false,
        is_window: false,
        two_way: Some("Supports `<=>` two-way binding on `value`."),
        props: &[
            PropSpec {
                name: "min",
                ty: "float",
                description: "Minimum selectable value.",
            },
            PropSpec {
                name: "max",
                ty: "float",
                description: "Maximum selectable value.",
            },
            PropSpec {
                name: "value",
                ty: "float",
                description: "Current slider value (supports `<=>` two-way binding).",
            },
            PropSpec {
                name: "step",
                ty: "float",
                description: "Increment step size.",
            },
        ],
        events: &[
            EventSpec {
                name: "onChange",
                signature: "|value: float| -> void",
                description: "Invoked when the slider value changes.",
            },
            EventSpec {
                name: "onInput",
                signature: "|value: float| -> void",
                description: "Alias for `onChange`.",
            },
        ],
    },
];

const DIRECTIVES: &[DirectiveDoc] = &[
    DirectiveDoc {
        name: "@if",
        syntax: "@if (condition) { ... }",
        description: "Conditionally mounts UI nodes when `condition` evaluates to `true`. May be followed by `@else if (...)` and `@else` branches.",
        example: "@if (state.count > 0) {\n    Label { text: \"Positive\" }\n} @else {\n    Label { text: \"Zero or negative\" }\n}",
    },
    DirectiveDoc {
        name: "@else",
        syntax: "@else { ... } | @else if (condition) { ... }",
        description: "Fallback or chained branch following an `@if` directive.",
        example: "@if (props.ready) {\n    Label { text: \"Ready\" }\n} @else {\n    Label { text: \"Loading...\" }\n}",
    },
    DirectiveDoc {
        name: "@for",
        syntax: "@for (item[, index] in iterable) { ... }",
        description: "Reactively renders a template body for each item in an iterable collection.",
        example: "@for (item, idx in state.items) {\n    Label { text: ${idx + \": \" + item} }\n}",
    },
    DirectiveDoc {
        name: "@when",
        syntax: "@when (subject) { Pattern [if guard] => Node }",
        description: "Pattern-matching directive that mounts the UI node of the first matching arm.",
        example: "@when (state.status) {\n    \"ok\" => Label { text: \"Connected\" }\n    _ => Label { text: \"Offline\" }\n}",
    },
    DirectiveDoc {
        name: "@slot",
        syntax: "@slot [(name: \"header\")] [{ fallback }]",
        description: "Declares a default or named content projection slot inside a reusable `component`, or projects content into a named slot.",
        example: "@slot(name: \"header\") {\n    Label { text: \"Default Header\" }\n}",
    },
    DirectiveDoc {
        name: "@fragment",
        syntax: "@fragment [(key: value)] { ... }",
        description: "Groups multiple sibling UI nodes without introducing an extra layout container.",
        example: "@fragment(key: \"group\") {\n    Label { text: \"One\" }\n    Label { text: \"Two\" }\n}",
    },
    DirectiveDoc {
        name: "@enter",
        syntax: "@enter { duration: 200, easing: \"ease-out\" }",
        description: "Configures an element's enter transition animation when mounted.",
        example: "@enter { duration: 200, easing: \"ease-out\" }",
    },
    DirectiveDoc {
        name: "@exit",
        syntax: "@exit { duration: 150, easing: \"ease-in\" }",
        description: "Configures an element's exit transition animation when unmounted.",
        example: "@exit { duration: 150, easing: \"ease-in\" }",
    },
];

const COMPONENT_SECTIONS: &[SectionDoc] = &[
    SectionDoc {
        name: "props",
        detail: "props { name: Type [= default] }",
        description: "Declares input properties accepted by this component.",
    },
    SectionDoc {
        name: "state",
        detail: "state { name: Type = initial }",
        description: "Declares local reactive state fields for this component.",
    },
    SectionDoc {
        name: "computed",
        detail: "computed { name: Type = expr }",
        description:
            "Declares derived reactive values automatically recomputed on dependency changes.",
    },
    SectionDoc {
        name: "fn",
        detail: "fn name(params) [-> ReturnType] { ... }",
        description: "Declares a helper method callable from event handlers and expressions.",
    },
    SectionDoc {
        name: "onMount",
        detail: "onMount { ... }",
        description: "Lifecycle hook invoked once after the component is mounted.",
    },
    SectionDoc {
        name: "onUpdate",
        detail: "onUpdate(prev) { ... }",
        description: "Lifecycle hook invoked when reactive component dependencies update.",
    },
    SectionDoc {
        name: "onUnmount",
        detail: "onUnmount { ... }",
        description: "Lifecycle hook invoked before the component is torn down.",
    },
];

const LIRA_EXPR_KEYWORDS: &[(&str, &str)] = &[
    ("if", "Conditional expression"),
    ("else", "Fallback branch of `if`"),
    ("match", "Pattern matching expression"),
    ("true", "Boolean literal `true`"),
    ("false", "Boolean literal `false`"),
    ("null", "Null literal"),
    ("let", "Immutable binding"),
    ("var", "Mutable binding"),
    ("fn", "Function or closure declaration"),
    ("return", "Return from function"),
];

const LIRA_EXPR_BUILTINS: &[(&str, &str)] = &[
    ("println", "fn println(value: any) -> void"),
    ("print", "fn print(value: any) -> void"),
    ("len", "fn len(collection: any) -> int"),
    ("str", "fn str(value: any) -> string"),
    ("int", "fn int(value: any) -> int"),
    ("float", "fn float(value: any) -> float"),
    ("bool", "fn bool(value: any) -> bool"),
    ("abs", "fn abs(x: int | float) -> int | float"),
    ("min", "fn min(a, b) -> T"),
    ("max", "fn max(a, b) -> T"),
    ("format", "fn format(template: string, ...) -> string"),
];

fn find_widget_doc(name: &str) -> Option<&'static WidgetDoc> {
    WIDGETS.iter().find(|w| w.name == name)
}

fn find_directive_doc(name: &str) -> Option<&'static DirectiveDoc> {
    DIRECTIVES.iter().find(|d| d.name == name)
}

fn widget_all_props(widget: &WidgetDoc) -> Vec<PropSpec> {
    let mut props = Vec::new();
    props.extend_from_slice(widget.props);
    if !widget.is_window {
        if widget.is_container {
            props.extend_from_slice(CONTAINER_WIDGET_PROPS);
        }
        for common in COMMON_WIDGET_PROPS {
            if !props.iter().any(|p| p.name == common.name) {
                props.push(*common);
            }
        }
    }
    props
}

fn widget_all_events(widget: &WidgetDoc) -> Vec<EventSpec> {
    let mut events = Vec::new();
    events.extend_from_slice(widget.events);
    if !widget.is_window {
        for common in COMMON_WIDGET_EVENTS {
            if !events.iter().any(|e| e.name == common.name) {
                events.push(*common);
            }
        }
    }
    events
}

// =============================================================================
// Position, UTF-8 / UTF-16, and Path Helpers
// =============================================================================

fn split_lines(content: &str) -> Vec<&str> {
    content
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect()
}

fn uri_to_file_path(uri: &Url) -> String {
    uri.to_file_path()
        .ok()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| uri.path().to_string())
}

fn char_col_to_utf16_col(line: &str, char_col_0: usize) -> u32 {
    line.chars()
        .take(char_col_0)
        .map(|c| c.len_utf16() as u32)
        .sum()
}

fn byte_offset_to_utf16_col(line: &str, byte_offset: usize) -> u32 {
    let safe = utils::floor_char_boundary(line, byte_offset);
    line[..safe].encode_utf16().count() as u32
}

fn span_to_lsp_position(lines: &[&str], span: Span) -> Position {
    if lines.is_empty() {
        return Position::new(0, 0);
    }
    let line_idx = span.line.saturating_sub(1).min(lines.len() - 1);
    let line = lines[line_idx];
    let char_col_0 = span.column.saturating_sub(1);
    let character = char_col_to_utf16_col(line, char_col_0);
    Position::new(line_idx as u32, character)
}

fn span_to_word_range(lines: &[&str], span: Span, len_chars: usize) -> Range {
    if lines.is_empty() {
        return Range::new(Position::new(0, 0), Position::new(0, 0));
    }
    let line_idx = span.line.saturating_sub(1).min(lines.len() - 1);
    let line = lines[line_idx];
    let start_char = span.column.saturating_sub(1);
    let end_char = start_char.saturating_add(len_chars);
    let start_u16 = char_col_to_utf16_col(line, start_char);
    let end_u16 = char_col_to_utf16_col(line, end_char).max(start_u16);
    Range::new(
        Position::new(line_idx as u32, start_u16),
        Position::new(line_idx as u32, end_u16),
    )
}

fn span_to_line_range(lines: &[&str], span: Span) -> Range {
    if lines.is_empty() {
        return Range::new(Position::new(0, 0), Position::new(0, 0));
    }
    let line_idx = span.line.saturating_sub(1).min(lines.len() - 1);
    let line = lines[line_idx];
    let start_u16 = char_col_to_utf16_col(line, span.column.saturating_sub(1));
    let end_u16 = (utils::utf16_len(line) as u32).max(start_u16);
    Range::new(
        Position::new(line_idx as u32, start_u16),
        Position::new(line_idx as u32, end_u16),
    )
}

/// Find the exact UTF-16 range of `name` on `span.line`, searching from
/// `span.column` onward with identifier-boundary checks.
fn find_name_range_on_line(lines: &[&str], span: Span, name: &str) -> Range {
    if lines.is_empty() || name.is_empty() {
        return span_to_word_range(lines, span, name.chars().count());
    }
    let line_idx = span.line.saturating_sub(1).min(lines.len() - 1);
    let line = lines[line_idx];
    let start_byte = line
        .char_indices()
        .nth(span.column.saturating_sub(1))
        .map(|(idx, _)| idx)
        .unwrap_or(0);

    if let Some(rel) = find_word_occurrence(&line[start_byte..], name) {
        let abs_start = start_byte + rel;
        let abs_end = abs_start + name.len();
        return Range::new(
            Position::new(line_idx as u32, byte_offset_to_utf16_col(line, abs_start)),
            Position::new(line_idx as u32, byte_offset_to_utf16_col(line, abs_end)),
        );
    }

    span_to_word_range(lines, span, name.chars().count())
}

fn is_ident_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Find the first byte offset of `needle` in `haystack` bounded by non-identifier characters
/// wherever `needle` starts/ends with an identifier character.
fn find_word_occurrence(haystack: &str, needle: &str) -> Option<usize> {
    if needle.is_empty() {
        return None;
    }
    let starts_ident = needle.chars().next().is_some_and(is_ident_char);
    let ends_ident = needle.chars().last().is_some_and(is_ident_char);

    let mut search_from = 0;
    while search_from <= haystack.len() {
        let rel = haystack[search_from..].find(needle)?;
        let start = search_from + rel;
        let end = start + needle.len();

        let left_ok = !starts_ident
            || haystack[..start]
                .chars()
                .next_back()
                .is_none_or(|c| !is_ident_char(c));
        let right_ok = !ends_ident
            || haystack[end..]
                .chars()
                .next()
                .is_none_or(|c| !is_ident_char(c));

        if left_ok && right_ok {
            return Some(start);
        }

        // Advance safely by one char past `start`.
        let step = haystack[start..]
            .chars()
            .next()
            .map(|c| c.len_utf8())
            .unwrap_or(1);
        search_from = start + step;
    }
    None
}

/// Scan from `start_span` to the opening `{` and its matching closing `}`,
/// returning the full multi-line LSP `Range` covering the block.
fn find_block_range(lines: &[&str], start_span: Span) -> Range {
    if lines.is_empty() {
        return Range::new(Position::new(0, 0), Position::new(0, 0));
    }
    let start_line_idx = start_span.line.saturating_sub(1).min(lines.len() - 1);
    let start_pos = span_to_lsp_position(lines, start_span);

    let mut depth: usize = 0;
    let mut seen_open = false;
    let mut in_block_comment = false;

    for (line_idx, &line) in lines.iter().enumerate().skip(start_line_idx) {
        let start_char = if line_idx == start_line_idx {
            start_span.column.saturating_sub(1)
        } else {
            0
        };
        let chars: Vec<(usize, char)> = line.char_indices().collect();
        let mut i = start_char.min(chars.len());
        let mut in_string = false;
        let mut in_char = false;
        let mut escaped = false;

        while i < chars.len() {
            let (byte_idx, c) = chars[i];
            let next_c = chars.get(i + 1).map(|&(_, ch)| ch);

            if in_block_comment {
                if c == '*' && next_c == Some('/') {
                    in_block_comment = false;
                    i += 2;
                    continue;
                }
                i += 1;
                continue;
            }

            if in_string {
                if escaped {
                    escaped = false;
                } else if c == '\\' {
                    escaped = true;
                } else if c == '"' {
                    in_string = false;
                }
                i += 1;
                continue;
            }

            if in_char {
                if escaped {
                    escaped = false;
                } else if c == '\\' {
                    escaped = true;
                } else if c == '\'' {
                    in_char = false;
                }
                i += 1;
                continue;
            }

            if c == '/' && next_c == Some('/') {
                break;
            }
            if c == '/' && next_c == Some('*') {
                in_block_comment = true;
                i += 2;
                continue;
            }
            if c == '"' {
                in_string = true;
                i += 1;
                continue;
            }
            if c == '\'' {
                in_char = true;
                i += 1;
                continue;
            }

            if c == '{' {
                seen_open = true;
                depth += 1;
            } else if c == '}' && seen_open {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    let end_u16 = byte_offset_to_utf16_col(line, byte_idx + c.len_utf8());
                    return Range::new(start_pos, Position::new(line_idx as u32, end_u16));
                }
            }

            i += 1;
        }
    }

    span_to_line_range(lines, start_span)
}

fn ensure_range_contains(outer: Range, inner: Range) -> Range {
    let start =
        if (outer.start.line, outer.start.character) <= (inner.start.line, inner.start.character) {
            outer.start
        } else {
            inner.start
        };
    let end = if (outer.end.line, outer.end.character) >= (inner.end.line, inner.end.character) {
        outer.end
    } else {
        inner.end
    };
    Range::new(start, end)
}

/// Find the Lira `stdlib/` directory by walking up from `start_dir`, checking
/// `LIRA_STDLIB`, and finally walking up from the current working directory.
fn find_stdlib_dir(start_dir: Option<&Path>) -> Option<PathBuf> {
    fn walk_up(start: &Path) -> Option<PathBuf> {
        let mut current = start.to_path_buf();
        for _ in 0..10 {
            let stdlib = current.join("stdlib");
            if stdlib.is_dir() {
                return Some(stdlib);
            }
            if !current.pop() {
                break;
            }
        }
        None
    }

    if let Some(dir) = start_dir.and_then(walk_up) {
        return Some(dir);
    }

    if let Ok(env_path) = std::env::var("LIRA_STDLIB") {
        let candidate = PathBuf::from(env_path);
        if candidate.is_dir() {
            return Some(candidate);
        }
    }

    if let Ok(cwd) = std::env::current_dir() {
        if let Some(dir) = walk_up(&cwd) {
            return Some(dir);
        }
    }

    None
}

/// Resolve a `.liui` module path (`foo.bar`) relative to `base_dir`, matching
/// `lira-ui::loader` order (`.liui`, then `/mod.liui`).
fn resolve_liui_import_path(base_dir: &Path, segments: &[String]) -> Option<PathBuf> {
    if segments.is_empty() || matches!(segments[0].as_str(), "std" | "gui") {
        return None;
    }

    let mut path = base_dir.to_path_buf();
    for seg in segments {
        path.push(seg);
    }

    let direct = path.with_extension("liui");
    if direct.is_file() {
        return Some(direct);
    }

    let mod_file = path.join("mod.liui");
    if mod_file.is_file() {
        return Some(mod_file);
    }

    None
}

/// Resolve any `.liui` or `.li` import path (`std.*`, `gui.*`, or relative) to
/// a file path on disk.
fn resolve_any_import_path(
    base_dir: Option<&Path>,
    stdlib_dir: Option<&Path>,
    segments: &[&str],
) -> Option<PathBuf> {
    if segments.is_empty() {
        return None;
    }

    let probe_li = |dir: &Path, comps: &[&str]| -> Option<PathBuf> {
        if comps.is_empty() {
            return None;
        }
        let mut path = dir.to_path_buf();
        for c in comps {
            path.push(c);
        }
        let direct = path.with_extension("li");
        if direct.is_file() {
            return Some(direct);
        }
        let mod_file = path.join("mod.li");
        if mod_file.is_file() {
            return Some(mod_file);
        }
        None
    };

    let probe_liui_then_li = |dir: &Path, comps: &[&str]| -> Option<PathBuf> {
        if comps.is_empty() {
            return None;
        }
        let mut path = dir.to_path_buf();
        for c in comps {
            path.push(c);
        }
        let liui_direct = path.with_extension("liui");
        if liui_direct.is_file() {
            return Some(liui_direct);
        }
        let liui_mod = path.join("mod.liui");
        if liui_mod.is_file() {
            return Some(liui_mod);
        }
        let li_direct = path.with_extension("li");
        if li_direct.is_file() {
            return Some(li_direct);
        }
        let li_mod = path.join("mod.li");
        if li_mod.is_file() {
            return Some(li_mod);
        }
        None
    };

    if segments[0] == "std" {
        return stdlib_dir.and_then(|std_dir| probe_li(std_dir, &segments[1..]));
    }

    if segments[0] == "gui" {
        if let Some(found) = base_dir.and_then(|base| probe_li(base, segments)) {
            return Some(found);
        }
        return stdlib_dir.and_then(|std_dir| probe_li(std_dir, segments));
    }

    base_dir.and_then(|base| probe_liui_then_li(base, segments))
}

// =============================================================================
// Imported `.liui` Symbols & Best-Effort AST Recovery
// =============================================================================

#[derive(Debug, Clone)]
struct ImportedComponent {
    local_name: String,
    original_name: String,
    component: ComponentDecl,
    target_uri: Url,
    target_source: String,
    display_path: String,
}

#[derive(Debug, Clone)]
struct ImportedConst {
    local_name: String,
    decl: ConstDecl,
    target_uri: Url,
    target_source: String,
    display_path: String,
}

#[derive(Debug, Default)]
struct ImportedSymbols {
    components: Vec<ImportedComponent>,
    consts: Vec<ImportedConst>,
}

fn collect_imported_symbols(uri: &Url, imports: &[ImportDecl]) -> ImportedSymbols {
    let mut result = ImportedSymbols::default();
    let Some(base_dir) = uri
        .to_file_path()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
    else {
        return result;
    };

    for imp in imports {
        let Some(target_path) = resolve_liui_import_path(&base_dir, &imp.path) else {
            continue;
        };
        let Ok(target_uri) = Url::from_file_path(&target_path) else {
            continue;
        };
        let Ok(target_source) = std::fs::read_to_string(&target_path) else {
            continue;
        };
        let Ok(target_ast) = lira_ui::parse(&target_source) else {
            continue;
        };

        let display_path = target_path
            .strip_prefix(&base_dir)
            .unwrap_or(&target_path)
            .to_string_lossy()
            .replace('\\', "/");

        match &imp.items {
            None => {
                for comp in target_ast.components {
                    result.components.push(ImportedComponent {
                        local_name: comp.name.clone(),
                        original_name: comp.name.clone(),
                        component: comp,
                        target_uri: target_uri.clone(),
                        target_source: target_source.clone(),
                        display_path: display_path.clone(),
                    });
                }
                for decl in target_ast.consts {
                    result.consts.push(ImportedConst {
                        local_name: decl.name.clone(),
                        decl,
                        target_uri: target_uri.clone(),
                        target_source: target_source.clone(),
                        display_path: display_path.clone(),
                    });
                }
            }
            Some(items) => {
                for item in items {
                    let local = item.alias.as_deref().unwrap_or(&item.name);
                    if let Some(comp) = target_ast.components.iter().find(|c| c.name == item.name) {
                        result.components.push(ImportedComponent {
                            local_name: local.to_string(),
                            original_name: comp.name.clone(),
                            component: comp.clone(),
                            target_uri: target_uri.clone(),
                            target_source: target_source.clone(),
                            display_path: display_path.clone(),
                        });
                    }
                    if let Some(decl) = target_ast.consts.iter().find(|c| c.name == item.name) {
                        result.consts.push(ImportedConst {
                            local_name: local.to_string(),
                            decl: decl.clone(),
                            target_uri: target_uri.clone(),
                            target_source: target_source.clone(),
                            display_path: display_path.clone(),
                        });
                    }
                }
            }
        }
    }

    result
}

/// Parse `content` as a `LiuiFile`, falling back to blanking the cursor line
/// Parse `content` as a `LiuiFile`, falling back to blanking the cursor line
/// when the buffer is temporarily incomplete mid-edit, and finally to a
/// resilient structural scanner so completions/hover/definition keep working
/// even when multiple lines in the buffer are mid-edit.
fn parse_best_effort(content: &str, cursor_line: Option<usize>) -> Option<LiuiFile> {
    if let Ok(file) = lira_ui::parse(content) {
        return Some(file);
    }

    if let Some(line_idx) = cursor_line {
        let mut lines: Vec<String> = split_lines(content).into_iter().map(String::from).collect();
        if line_idx < lines.len() {
            lines[line_idx].clear();
            let patched = lines.join("\n");
            if let Ok(file) = lira_ui::parse(&patched) {
                return Some(file);
            }
        }
    }

    Some(scan_file_fallback(content))
}

/// Resilient structural fallback scanner used when `lira_ui::parse` fails due
/// to in-progress edits elsewhere in the file. Extracts `import`, `const`,
/// `script`, and `component` declarations (`props`, `state`, `computed`, `fn`).
fn scan_file_fallback(content: &str) -> LiuiFile {
    let lines = split_lines(content);
    let imports = scan_imports_fallback(content);
    let mut consts = Vec::new();
    let mut components = Vec::new();
    let mut scripts = Vec::new();
    let mut pending_doc: Vec<String> = Vec::new();

    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();

        if let Some(doc_line) = trimmed.strip_prefix("///") {
            pending_doc.push(doc_line.trim().to_string());
            i += 1;
            continue;
        }
        if trimmed.is_empty() || trimmed.starts_with("//") {
            if trimmed.is_empty() {
                pending_doc.clear();
            }
            i += 1;
            continue;
        }

        let col_1 = line.chars().take_while(|c| c.is_whitespace()).count() + 1;
        let span = Span::new(i + 1, col_1);

        // Top-level `[export] const name = ...`
        let (exported, const_rest) = if let Some(rest) = trimmed.strip_prefix("export const ") {
            (true, Some(rest))
        } else if let Some(rest) = trimmed.strip_prefix("const ") {
            (false, Some(rest))
        } else {
            (false, None)
        };
        if let Some(rest) = const_rest {
            let name: String = rest
                .trim()
                .chars()
                .take_while(|c| is_ident_char(*c))
                .collect();
            if !name.is_empty() {
                let doc = (!pending_doc.is_empty()).then(|| pending_doc.join("\n"));
                consts.push(ConstDecl {
                    doc,
                    exported,
                    name,
                    value: PropertyValue::Null,
                    span,
                });
            }
            pending_doc.clear();
            i += 1;
            continue;
        }

        // Top-level `script { ... }`
        if trimmed == "script" || trimmed.starts_with("script ") || trimmed.starts_with("script{") {
            let block = find_block_range(&lines, span);
            let end_line = (block.end.line as usize).min(lines.len().saturating_sub(1));
            if end_line > i {
                let body = lines[(i + 1)..end_line].join("\n");
                scripts.push(RawExpr::new(body, Span::new(i + 2, 1)));
                i = end_line + 1;
            } else {
                i += 1;
            }
            pending_doc.clear();
            continue;
        }

        // Top-level `component Name { ... }`
        if let Some(rest) = trimmed.strip_prefix("component ") {
            let name: String = rest
                .trim()
                .chars()
                .take_while(|c| is_ident_char(*c))
                .collect();
            if !name.is_empty() {
                let doc = (!pending_doc.is_empty()).then(|| pending_doc.join("\n"));
                let block = find_block_range(&lines, span);
                let end_line = (block.end.line as usize).min(lines.len().saturating_sub(1));
                let comp = scan_component_fallback(&lines, i, end_line, name, doc, span);
                components.push(comp);
                pending_doc.clear();
                i = (end_line + 1).max(i + 1);
                continue;
            }
        }

        pending_doc.clear();
        i += 1;
    }

    LiuiFile {
        imports,
        scripts,
        consts,
        components,
        root: None,
    }
}

fn scan_component_fallback(
    lines: &[&str],
    start_line: usize,
    end_line: usize,
    name: String,
    doc: Option<String>,
    span: Span,
) -> ComponentDecl {
    let mut props = Vec::new();
    let mut state = Vec::new();
    let mut computed = Vec::new();
    let mut methods = Vec::new();

    let mut i = start_line + 1;
    while i <= end_line && i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();
        let col_1 = line.chars().take_while(|c| c.is_whitespace()).count() + 1;
        let line_span = Span::new(i + 1, col_1);

        if is_section_header(trimmed, "props") {
            let block = find_block_range(lines, line_span);
            let sec_end = (block.end.line as usize).min(end_line);
            for (rel_idx, &sec_line) in lines.iter().enumerate().take(sec_end).skip(i + 1) {
                if let Some((field_name, field_col, ty, opt_val)) =
                    parse_member_decl_line(sec_line, rel_idx + 1)
                {
                    let f_span = Span::new(rel_idx + 1, field_col);
                    props.push(PropDecl {
                        name: field_name,
                        ty: RawExpr::new(ty, f_span),
                        default: opt_val.map(|v| RawExpr::new(v, f_span)),
                        span: f_span,
                    });
                }
            }
            i = (sec_end + 1).max(i + 1);
            continue;
        }

        if is_section_header(trimmed, "state") {
            let block = find_block_range(lines, line_span);
            let sec_end = (block.end.line as usize).min(end_line);
            for (rel_idx, &sec_line) in lines.iter().enumerate().take(sec_end).skip(i + 1) {
                if let Some((field_name, field_col, ty, opt_val)) =
                    parse_member_decl_line(sec_line, rel_idx + 1)
                {
                    let f_span = Span::new(rel_idx + 1, field_col);
                    state.push(StateDecl {
                        name: field_name,
                        ty: RawExpr::new(ty, f_span),
                        initial: RawExpr::new(opt_val.unwrap_or_default(), f_span),
                        span: f_span,
                    });
                }
            }
            i = (sec_end + 1).max(i + 1);
            continue;
        }

        if is_section_header(trimmed, "computed") {
            let block = find_block_range(lines, line_span);
            let sec_end = (block.end.line as usize).min(end_line);
            for (rel_idx, &sec_line) in lines.iter().enumerate().take(sec_end).skip(i + 1) {
                if let Some((field_name, field_col, ty, opt_val)) =
                    parse_member_decl_line(sec_line, rel_idx + 1)
                {
                    let f_span = Span::new(rel_idx + 1, field_col);
                    computed.push(ComputedDecl {
                        name: field_name,
                        ty: RawExpr::new(ty, f_span),
                        expr: RawExpr::new(opt_val.unwrap_or_default(), f_span),
                        span: f_span,
                    });
                }
            }
            i = (sec_end + 1).max(i + 1);
            continue;
        }

        if let Some(rest) = trimmed.strip_prefix("fn ") {
            let method_name: String = rest.chars().take_while(|c| is_ident_char(*c)).collect();
            if !method_name.is_empty() {
                let params = rest
                    .find('(')
                    .and_then(|lp| {
                        let after = &rest[lp + 1..];
                        after.find(')').map(|rp| after[..rp].trim().to_string())
                    })
                    .unwrap_or_default();
                let return_type = rest.find("->").map(|arrow| {
                    let after = &rest[arrow + 2..];
                    let ret = after.split('{').next().unwrap_or(after).trim();
                    RawExpr::new(ret, line_span)
                });
                methods.push(lira_ui::MethodDecl {
                    name: method_name,
                    params: RawExpr::new(params, line_span),
                    return_type,
                    body: RawExpr::new("", line_span),
                    span: line_span,
                });
            }
        }

        i += 1;
    }

    ComponentDecl {
        doc,
        name,
        props,
        state,
        computed,
        methods,
        lifecycle: Vec::new(),
        template: Vec::new(),
        span,
    }
}

fn is_section_header(trimmed: &str, keyword: &str) -> bool {
    let Some(rest) = trimmed.strip_prefix(keyword) else {
        return false;
    };
    let rest = rest.trim_start();
    rest.is_empty() || rest.starts_with('{')
}

/// Parse a `name: Type [= expr]` line inside `props`, `state`, or `computed`.
fn parse_member_decl_line(
    line: &str,
    _line_1based: usize,
) -> Option<(String, usize, String, Option<String>)> {
    let trimmed = line.trim();
    if trimmed.is_empty()
        || trimmed.starts_with("//")
        || trimmed.starts_with("/*")
        || trimmed.starts_with('}')
    {
        return None;
    }
    let colon = trimmed.find(':')?;
    let name = trimmed[..colon].trim();
    if name.is_empty() || !name.chars().all(is_ident_char) {
        return None;
    }
    let after_colon = trimmed[colon + 1..].trim().trim_end_matches([',', ';']);
    let (ty, val) = match after_colon.find('=') {
        Some(eq) => (
            after_colon[..eq].trim().to_string(),
            Some(after_colon[eq + 1..].trim().to_string()),
        ),
        None => (after_colon.trim().to_string(), None),
    };
    let col_1 = line.chars().take_while(|c| c.is_whitespace()).count() + 1;
    Some((name.to_string(), col_1, ty, val))
}

/// Lightweight import line extractor used when full AST parsing fails mid-edit.
fn scan_imports_fallback(content: &str) -> Vec<ImportDecl> {
    let mut imports = Vec::new();
    for (idx, line) in split_lines(content).into_iter().enumerate() {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix("import ") else {
            continue;
        };
        let rest = rest.trim();
        if rest.is_empty() {
            continue;
        }
        // Strip optional trailing `.{ ... }`
        let (path_part, items_part) = match rest.find(".{") {
            Some(pos) => (&rest[..pos], Some(&rest[pos + 2..])),
            None => (rest.trim_end_matches(';').trim(), None),
        };
        let path: Vec<String> = path_part
            .split('.')
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.chars().all(is_ident_char))
            .map(String::from)
            .collect();
        if path.is_empty() {
            continue;
        }
        let span = Span::new(idx + 1, 1);
        let items = items_part.and_then(|s| {
            let inner = s.split('}').next()?;
            let mut list = Vec::new();
            for raw in inner.split(',') {
                let raw = raw.trim();
                if raw.is_empty() {
                    continue;
                }
                let mut parts = raw.split_whitespace();
                let name = parts.next()?.to_string();
                let alias = match (parts.next(), parts.next()) {
                    (Some("as"), Some(al)) => Some(al.to_string()),
                    _ => None,
                };
                list.push(lira_ui::ImportItem { name, alias, span });
            }
            Some(list)
        });
        imports.push(ImportDecl { path, items, span });
    }
    imports
}

// =============================================================================
// Diagnostics (`check_liui_document`)
// =============================================================================

/// Validate a `.liui` document through all three stages:
/// 1. `lira_ui::parse` (syntax & lexical diagnostics)
/// 2. `lira_ui::compile_file_to_lira` (multi-file import resolution & lowering)
/// 3. `lirac::check_with_imports_diagnostics` (embedded Lira type checking)
pub fn check_liui_document(uri: &Url, content: &str) -> Vec<Diagnostic> {
    let file_path = uri_to_file_path(uri);

    // Stage 1: Parse `.liui` syntax.
    let parsed = match lira_ui::parse(content) {
        Ok(file) => file,
        Err(err) => return vec![ui_error_to_diagnostic(&err, content, None)],
    };

    // Stage 2: Resolve `.liui` imports and lower to Lira source.
    let lowered = match lira_ui::compile_file_to_lira(&file_path, content, &LowerOptions::default())
    {
        Ok(code) => code,
        Err(err) => return vec![ui_error_to_diagnostic(&err, content, Some(&parsed))],
    };

    // Stage 3: Type-check the lowered Lira source.
    let mut lira_diags = lirac::check_with_imports_diagnostics(&file_path, &lowered);

    // If `lirac`'s built-in 2-level stdlib probe missed `stdlib/` (e.g. a deeply
    // nested project or temp directory), retry with our deeper `stdlib/` lookup.
    let missing_stdlib = lira_diags.iter().any(|d| {
        d.message.contains("Module not found: gui.") || d.message.contains("Module not found: std.")
    });
    if missing_stdlib {
        let base_dir = Path::new(&file_path).parent();
        if let Some(stdlib_dir) = find_stdlib_dir(base_dir) {
            let stdlib_str = stdlib_dir.to_string_lossy().into_owned();
            lira_diags = match lirac::analyze_with_loader(
                &file_path,
                &lowered,
                &stdlib_str,
                Box::new(lirac::FsSourceLoader),
            ) {
                Ok(analysis) => analysis.diagnostics,
                Err(diag) => vec![diag],
            };
        }
    }

    if lira_diags.is_empty() {
        return Vec::new();
    }

    let liui_lines = split_lines(content);
    let lowered_lines = split_lines(&lowered);
    let expr_spans = collect_raw_exprs(&parsed);

    lira_diags
        .into_iter()
        .map(|diag| {
            map_lira_diagnostic_to_liui(&diag, &parsed, &liui_lines, &lowered_lines, &expr_spans)
        })
        .collect()
}

fn ui_error_to_diagnostic(err: &UiError, content: &str, parsed: Option<&LiuiFile>) -> Diagnostic {
    let lines = split_lines(content);

    // If the error originated in an imported `.liui` file (`In '<path>': ...`),
    // anchor it on the offending `import` declaration when possible rather than
    // clamping a foreign file's line number onto the current buffer.
    let range = if err.message.starts_with("In '") {
        find_import_for_foreign_error(err, parsed, &lines)
            .unwrap_or_else(|| span_to_line_range(&lines, Span::new(1, 1)))
    } else {
        span_to_line_range(&lines, err.span())
    };

    Diagnostic {
        range,
        severity: Some(DiagnosticSeverity::ERROR),
        source: Some("lira-ui".to_string()),
        message: err.message.clone(),
        ..Default::default()
    }
}

fn find_import_for_foreign_error(
    err: &UiError,
    parsed: Option<&LiuiFile>,
    lines: &[&str],
) -> Option<Range> {
    let file = parsed?;
    let rest = err.message.strip_prefix("In '")?;
    let end_quote = rest.find('\'')?;
    let foreign_path = &rest[..end_quote];
    let normalized = foreign_path.replace('\\', "/");

    for imp in &file.imports {
        let rel = imp.path.join("/");
        if normalized.ends_with(&format!("{rel}.liui"))
            || normalized.ends_with(&format!("{rel}/mod.liui"))
        {
            return Some(span_to_line_range(lines, imp.span));
        }
    }
    None
}

#[derive(Debug, Clone)]
struct ExprEntry {
    source: String,
    span: Span,
}

fn collect_raw_exprs(file: &LiuiFile) -> Vec<ExprEntry> {
    let mut entries = Vec::new();

    for script in &file.scripts {
        entries.push(ExprEntry {
            source: script.source.clone(),
            span: script.span,
        });
    }

    for decl in &file.consts {
        collect_prop_value_exprs(&decl.value, &mut entries);
    }

    for comp in &file.components {
        for prop in &comp.props {
            entries.push(ExprEntry {
                source: prop.ty.source.clone(),
                span: prop.ty.span,
            });
            if let Some(default) = &prop.default {
                entries.push(ExprEntry {
                    source: default.source.clone(),
                    span: default.span,
                });
            }
        }
        for st in &comp.state {
            entries.push(ExprEntry {
                source: st.ty.source.clone(),
                span: st.ty.span,
            });
            entries.push(ExprEntry {
                source: st.initial.source.clone(),
                span: st.initial.span,
            });
        }
        for comp_prop in &comp.computed {
            entries.push(ExprEntry {
                source: comp_prop.ty.source.clone(),
                span: comp_prop.ty.span,
            });
            entries.push(ExprEntry {
                source: comp_prop.expr.source.clone(),
                span: comp_prop.expr.span,
            });
        }
        for method in &comp.methods {
            entries.push(ExprEntry {
                source: method.params.source.clone(),
                span: method.params.span,
            });
            if let Some(ret) = &method.return_type {
                entries.push(ExprEntry {
                    source: ret.source.clone(),
                    span: ret.span,
                });
            }
            entries.push(ExprEntry {
                source: method.body.source.clone(),
                span: method.body.span,
            });
        }
        for hook in &comp.lifecycle {
            entries.push(ExprEntry {
                source: hook.body.source.clone(),
                span: hook.body.span,
            });
        }
        for node in &comp.template {
            collect_node_exprs(node, &mut entries);
        }
    }

    if let Some(root) = &file.root {
        collect_element_exprs(root, &mut entries);
    }

    entries
}

fn collect_element_exprs(elem: &Element, out: &mut Vec<ExprEntry>) {
    for prop in &elem.properties {
        match &prop.kind {
            PropertyKind::Named { value, .. } => collect_prop_value_exprs(value, out),
            PropertyKind::Spread(spread) => collect_spread_expr(spread, out),
        }
    }
    for anim in &elem.animations {
        collect_prop_value_exprs(&anim.config, out);
    }
    for child in &elem.children {
        collect_node_exprs(child, out);
    }
}

fn collect_node_exprs(node: &Node, out: &mut Vec<ExprEntry>) {
    match node {
        Node::Element(el) => collect_element_exprs(el, out),
        Node::If(dir) => {
            out.push(ExprEntry {
                source: dir.condition.source.clone(),
                span: dir.condition.span,
            });
            for n in &dir.then_branch {
                collect_node_exprs(n, out);
            }
            for branch in &dir.else_if_branches {
                out.push(ExprEntry {
                    source: branch.condition.source.clone(),
                    span: branch.condition.span,
                });
                for n in &branch.body {
                    collect_node_exprs(n, out);
                }
            }
            if let Some(else_branch) = &dir.else_branch {
                for n in else_branch {
                    collect_node_exprs(n, out);
                }
            }
        }
        Node::For(dir) => {
            out.push(ExprEntry {
                source: dir.iterable.source.clone(),
                span: dir.iterable.span,
            });
            for n in &dir.body {
                collect_node_exprs(n, out);
            }
        }
        Node::When(dir) => {
            out.push(ExprEntry {
                source: dir.subject.source.clone(),
                span: dir.subject.span,
            });
            for arm in &dir.arms {
                out.push(ExprEntry {
                    source: arm.pattern.source.clone(),
                    span: arm.pattern.span,
                });
                if let Some(guard) = &arm.guard {
                    out.push(ExprEntry {
                        source: guard.source.clone(),
                        span: guard.span,
                    });
                }
                collect_node_exprs(&arm.body, out);
            }
        }
        Node::Slot(dir) => {
            for n in &dir.children {
                collect_node_exprs(n, out);
            }
        }
        Node::Fragment(dir) => {
            if let Some(key) = &dir.key {
                collect_prop_value_exprs(key, out);
            }
            for n in &dir.children {
                collect_node_exprs(n, out);
            }
        }
        Node::Expr(expr) => out.push(ExprEntry {
            source: expr.source.clone(),
            span: expr.span,
        }),
    }
}

fn collect_prop_value_exprs(val: &PropertyValue, out: &mut Vec<ExprEntry>) {
    match val {
        PropertyValue::Binding(expr)
        | PropertyValue::Lambda(expr)
        | PropertyValue::Reference(expr) => out.push(ExprEntry {
            source: expr.source.clone(),
            span: expr.span,
        }),
        PropertyValue::TwoWayBinding { target, modifiers } => {
            out.push(ExprEntry {
                source: target.source.clone(),
                span: target.span,
            });
            for m in modifiers {
                for arg in &m.args {
                    out.push(ExprEntry {
                        source: arg.source.clone(),
                        span: arg.span,
                    });
                }
            }
        }
        PropertyValue::Object(entries) => {
            for entry in entries {
                match entry {
                    ObjectEntry::Pair { value, .. } => collect_prop_value_exprs(value, out),
                    ObjectEntry::Spread { spread, .. } => collect_spread_expr(spread, out),
                }
            }
        }
        PropertyValue::Array(items) => {
            for item in items {
                collect_prop_value_exprs(item, out);
            }
        }
        PropertyValue::Element(el) => collect_element_exprs(el, out),
        PropertyValue::String(_)
        | PropertyValue::Int(_)
        | PropertyValue::Float(_)
        | PropertyValue::Bool(_)
        | PropertyValue::Null => {}
    }
}

fn collect_spread_expr(spread: &SpreadExpr, out: &mut Vec<ExprEntry>) {
    let expr = spread.expr();
    out.push(ExprEntry {
        source: expr.source.clone(),
        span: expr.span,
    });
}

fn map_lira_diagnostic_to_liui(
    diag: &lirac::Diagnostic,
    parsed: &LiuiFile,
    liui_lines: &[&str],
    lowered_lines: &[&str],
    expr_spans: &[ExprEntry],
) -> Diagnostic {
    let range = resolve_lira_diag_range(diag, parsed, liui_lines, lowered_lines, expr_spans);

    Diagnostic {
        range,
        severity: Some(DiagnosticSeverity::ERROR),
        source: Some("lira".to_string()),
        message: diag.message.clone(),
        ..Default::default()
    }
}

fn resolve_lira_diag_range(
    diag: &lirac::Diagnostic,
    parsed: &LiuiFile,
    liui_lines: &[&str],
    lowered_lines: &[&str],
    expr_spans: &[ExprEntry],
) -> Range {
    // 1. Missing module diagnostic -> anchor directly on the matching `import` statement.
    if let Some(mod_name) = diag.message.strip_prefix("Module not found: ") {
        let mod_name = mod_name.trim();
        for imp in &parsed.imports {
            if imp.path.join(".") == mod_name {
                return span_to_line_range(liui_lines, imp.span);
            }
        }
    }

    let hint_ident = extract_symbol_hint(&diag.message);

    // 2. Locate the offending lowered line text and match against embedded `RawExpr`s.
    let lowered_line = diag
        .line
        .checked_sub(1)
        .and_then(|idx| lowered_lines.get(idx))
        .copied()
        .unwrap_or("");
    let lowered_trimmed = lowered_line.trim();
    let normalized_lowered = normalize_lowered_line(lowered_trimmed);

    // 2a. Check multiline blocks (`script { ... }`, method bodies, lifecycle hooks) line-by-line.
    for entry in expr_spans {
        if entry.source.contains('\n') && !lowered_trimmed.is_empty() {
            for (offset, src_line) in entry.source.lines().enumerate() {
                let src_trimmed = src_line.trim();
                if src_trimmed.is_empty() {
                    continue;
                }
                let promoted_match = src_trimmed
                    .strip_prefix("let ")
                    .is_some_and(|rest| lowered_trimmed == format!("var {rest}"));
                if src_trimmed == lowered_trimmed
                    || src_trimmed == normalized_lowered
                    || promoted_match
                {
                    let liui_line = entry.span.line + offset;
                    return highlight_hint_or_line(liui_lines, liui_line, hint_ident.as_deref());
                }
            }
        }
    }

    // 2b. Match single-line `RawExpr` snippets inside `lowered_line` (longest match wins).
    if !lowered_trimmed.is_empty() {
        let mut best: Option<(usize, usize, Span)> = None;
        for entry in expr_spans {
            if entry.source.contains('\n') {
                continue;
            }
            let snippet = entry.source.trim();
            if snippet.is_empty() {
                continue;
            }
            let matched = find_word_occurrence(lowered_trimmed, snippet).is_some()
                || find_word_occurrence(&normalized_lowered, snippet).is_some();
            if !matched {
                continue;
            }

            let hint_bonus = hint_ident
                .as_deref()
                .map(|ident| usize::from(find_word_occurrence(snippet, ident).is_some()))
                .unwrap_or(0);
            let score = (hint_bonus, snippet.len());
            if best.is_none_or(|(b_hint, b_len, _)| score > (b_hint, b_len)) {
                best = Some((hint_bonus, snippet.len(), entry.span));
            }
        }

        if let Some((_, _, span)) = best {
            if let Some(ident) = hint_ident.as_deref() {
                let line_idx = span.line.saturating_sub(1);
                if let Some(&line) = liui_lines.get(line_idx) {
                    if let Some(pos) = find_word_occurrence(line, ident) {
                        return Range::new(
                            Position::new(line_idx as u32, byte_offset_to_utf16_col(line, pos)),
                            Position::new(
                                line_idx as u32,
                                byte_offset_to_utf16_col(line, pos + ident.len()),
                            ),
                        );
                    }
                }
            }
            return span_to_line_range(liui_lines, span);
        }
    }

    // 3. Fallback: search for a mentioned identifier in `.liui` source lines outside comments.
    if let Some(ident) = hint_ident.as_deref() {
        for (line_idx, &line) in liui_lines.iter().enumerate() {
            if let Some(byte_pos) = find_word_occurrence(line, ident) {
                if !utils::is_in_string_or_comment(line, byte_pos) {
                    return Range::new(
                        Position::new(line_idx as u32, byte_offset_to_utf16_col(line, byte_pos)),
                        Position::new(
                            line_idx as u32,
                            byte_offset_to_utf16_col(line, byte_pos + ident.len()),
                        ),
                    );
                }
            }
        }
    }

    // 4. Safe top-of-file fallback (never panics or goes out of bounds).
    span_to_line_range(liui_lines, Span::new(1, 1))
}

fn highlight_hint_or_line(lines: &[&str], line_1based: usize, hint: Option<&str>) -> Range {
    let line_idx = line_1based
        .saturating_sub(1)
        .min(lines.len().saturating_sub(1));
    if let (Some(ident), Some(&line)) = (hint, lines.get(line_idx)) {
        if let Some(pos) = find_word_occurrence(line, ident) {
            return Range::new(
                Position::new(line_idx as u32, byte_offset_to_utf16_col(line, pos)),
                Position::new(
                    line_idx as u32,
                    byte_offset_to_utf16_col(line, pos + ident.len()),
                ),
            );
        }
    }
    span_to_line_range(lines, Span::new(line_1based, 1))
}

fn normalize_lowered_line(line: &str) -> String {
    line.replace("__props.", "props.")
        .replace("__state.", "state.")
        .replace(".get()", "")
}

/// Extract an identifier hint from common `lirac` diagnostic messages (e.g.,
/// `"Undefined variable: foo"`, `"Unknown field 'bar' on type ..."`).
fn extract_symbol_hint(message: &str) -> Option<String> {
    for prefix in [
        "Undefined variable: ",
        "Undefined function: ",
        "Unknown type: ",
        "Cannot assign to immutable variable: ",
    ] {
        if let Some(rest) = message.strip_prefix(prefix) {
            let ident: String = rest.chars().take_while(|c| is_ident_char(*c)).collect();
            if !ident.is_empty() {
                return Some(ident);
            }
        }
    }

    if let Some(start) = message.find('\'') {
        let rest = &message[start + 1..];
        if let Some(end) = rest.find('\'') {
            let candidate = &rest[..end];
            if !candidate.is_empty() && candidate.chars().all(is_ident_char) {
                return Some(candidate.to_string());
            }
        }
    }

    None
}

// =============================================================================
// Context Scanner (Brace & Interpolation Nesting up to Cursor)
// =============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
enum BlockKind {
    Root,
    Script,
    Component(String),
    ComponentSection(String),
    Element(String),
    Directive(String),
    ObjectLiteral,
    Interpolation,
    LiraBrace,
}

#[derive(Debug, Clone)]
struct CursorContext {
    stack: Vec<BlockKind>,
}

impl CursorContext {
    fn in_interpolation(&self) -> bool {
        self.stack
            .iter()
            .any(|b| matches!(b, BlockKind::Interpolation))
    }

    fn in_script(&self) -> bool {
        self.stack.iter().any(|b| matches!(b, BlockKind::Script))
    }

    fn enclosing_component(&self) -> Option<&str> {
        self.stack.iter().rev().find_map(|b| match b {
            BlockKind::Component(name) => Some(name.as_str()),
            _ => None,
        })
    }

    fn enclosing_element(&self) -> Option<&str> {
        self.stack.iter().rev().find_map(|b| match b {
            BlockKind::Element(name) => Some(name.as_str()),
            _ => None,
        })
    }

    fn immediate_block(&self) -> &BlockKind {
        self.stack.last().unwrap_or(&BlockKind::Root)
    }
}

/// Scan the document from start to `position` (in UTF-16 LSP coordinates),
/// building the stack of enclosing `.liui` blocks. Resilient to syntax errors
/// mid-edit and safe on all UTF-8 / emoji inputs.
fn scan_context_at(content: &str, position: Position) -> CursorContext {
    let lines = split_lines(content);
    let target_line = position.line as usize;

    let mut stack = vec![BlockKind::Root];
    let mut header_buf = String::new();
    let mut in_block_comment = false;

    for (line_idx, &line) in lines.iter().enumerate() {
        if line_idx > target_line {
            break;
        }
        let end_byte = if line_idx == target_line {
            utils::utf16_col_to_byte_offset(line, position.character as usize)
        } else {
            line.len()
        };
        let slice = &line[..end_byte];
        let chars: Vec<char> = slice.chars().collect();

        let mut i = 0;
        let mut in_string = false;
        let mut in_char = false;
        let mut escaped = false;

        while i < chars.len() {
            let c = chars[i];
            let next_c = chars.get(i + 1).copied();

            if in_block_comment {
                if c == '*' && next_c == Some('/') {
                    in_block_comment = false;
                    i += 2;
                    continue;
                }
                i += 1;
                continue;
            }

            if in_string {
                if escaped {
                    escaped = false;
                } else if c == '\\' {
                    escaped = true;
                } else if c == '"' {
                    in_string = false;
                }
                i += 1;
                continue;
            }

            if in_char {
                if escaped {
                    escaped = false;
                } else if c == '\\' {
                    escaped = true;
                } else if c == '\'' {
                    in_char = false;
                }
                i += 1;
                continue;
            }

            if c == '/' && next_c == Some('/') {
                break;
            }
            if c == '/' && next_c == Some('*') {
                in_block_comment = true;
                i += 2;
                continue;
            }
            if c == '"' {
                in_string = true;
                i += 1;
                continue;
            }
            if c == '\'' {
                in_char = true;
                i += 1;
                continue;
            }

            if c == '$' && next_c == Some('{') {
                stack.push(BlockKind::Interpolation);
                header_buf.clear();
                i += 2;
                continue;
            }

            if c == '{' {
                let block = classify_opening_brace(&header_buf, &stack);
                stack.push(block);
                header_buf.clear();
                i += 1;
                continue;
            }

            if c == '}' {
                if stack.len() > 1 {
                    stack.pop();
                }
                header_buf.clear();
                i += 1;
                continue;
            }

            if c == ';' {
                header_buf.clear();
            } else {
                header_buf.push(c);
            }
            i += 1;
        }

        if line_idx < target_line {
            header_buf.push('\n');
        }
    }

    CursorContext { stack }
}

fn classify_opening_brace(header_buf: &str, stack: &[BlockKind]) -> BlockKind {
    // Inside `${...}`, `script { ... }`, or component method/lifecycle code,
    // braces are ordinary Lira code blocks.
    if stack.iter().any(|b| {
        matches!(
            b,
            BlockKind::Interpolation | BlockKind::Script | BlockKind::LiraBrace
        )
    }) {
        return BlockKind::LiraBrace;
    }

    // Use the last non-empty statement line(s) of the header buffer.
    let header = header_buf
        .rsplit('\n')
        .find(|s| !s.trim().is_empty())
        .unwrap_or("")
        .trim();

    if header.is_empty() {
        return BlockKind::LiraBrace;
    }

    if header == "script" {
        return BlockKind::Script;
    }

    if let Some(rest) = header.strip_prefix("component ") {
        let name: String = rest
            .trim()
            .chars()
            .take_while(|c| is_ident_char(*c))
            .collect();
        if !name.is_empty() {
            return BlockKind::Component(name);
        }
    }

    if header.starts_with('@') {
        let dir: String = header
            .chars()
            .take_while(|c| *c == '@' || is_ident_char(*c))
            .collect();
        return BlockKind::Directive(dir);
    }

    if matches!(stack.last(), Some(BlockKind::Component(_))) {
        let first_word: String = header.chars().take_while(|c| is_ident_char(*c)).collect();
        if matches!(
            first_word.as_str(),
            "props" | "state" | "computed" | "fn" | "onMount" | "onUpdate" | "onUnmount"
        ) {
            return BlockKind::ComponentSection(first_word);
        }
    }

    // Property object literal (`style: { ... }`) or `const theme = { ... }`
    if header.ends_with(':') || header.ends_with('=') {
        return BlockKind::ObjectLiteral;
    }

    // Handle `=> ElementName {` in `@when` arms.
    let effective = header.rsplit("=>").next().unwrap_or(header).trim();

    // Handle `prop: ElementName {`
    let effective = if let Some(after_colon) = effective.rsplit(':').next() {
        let trimmed = after_colon.trim();
        if !trimmed.is_empty() && trimmed.chars().all(is_ident_char) {
            trimmed
        } else {
            effective
        }
    } else {
        effective
    };

    if !effective.is_empty() && effective.chars().all(is_ident_char) {
        return BlockKind::Element(effective.to_string());
    }

    BlockKind::LiraBrace
}

// =============================================================================
// Completions (`get_completions`)
// =============================================================================

/// Compute context-aware completions for a `.liui` document at `position`.
pub fn get_completions(uri: &Url, content: &str, position: Position) -> Vec<CompletionItem> {
    let lines = split_lines(content);
    let line_idx = position.line as usize;
    let line = lines.get(line_idx).copied().unwrap_or("");
    let byte_col = utils::utf16_col_to_byte_offset(line, position.character as usize);
    let before_cursor = &line[..byte_col];

    let ctx = scan_context_at(content, position);
    let parsed = parse_best_effort(content, Some(line_idx));
    let imports = parsed
        .as_ref()
        .map(|f| f.imports.clone())
        .unwrap_or_else(|| scan_imports_fallback(content));
    let imported = collect_imported_symbols(uri, &imports);

    let enclosing_comp = ctx
        .enclosing_component()
        .and_then(|name| parsed.as_ref()?.components.iter().find(|c| c.name == name));

    // 1. Inside `${...}` reactive expressions.
    if ctx.in_interpolation() {
        return interpolation_completions(
            before_cursor,
            enclosing_comp,
            parsed.as_ref(),
            &imported,
        );
    }

    // 2. Inside `script { ... }` blocks -> offer Lira keywords, builtins, and script symbols.
    if ctx.in_script() {
        let prefix = word_prefix_before(before_cursor);
        return lira_expr_completions(prefix, None, parsed.as_ref(), &imported);
    }

    // 3. Typing a `@` directive trigger (e.g. `@`, `@i`, `@for`), outside strings/comments.
    if !utils::is_in_string_or_comment(line, byte_col) {
        if let Some((at_byte_offset, dir_prefix)) = directive_prefix_before(before_cursor) {
            return directive_completions(
                line,
                line_idx as u32,
                at_byte_offset,
                byte_col,
                dir_prefix,
            );
        }
    }

    let prefix = word_prefix_before(before_cursor);
    let mut items = Vec::new();
    let mut seen = HashSet::new();

    match ctx.immediate_block() {
        BlockKind::Component(_) => {
            // Component body: sections first, then template widgets/components/directives.
            for sec in COMPONENT_SECTIONS {
                if matches_prefix(sec.name, prefix) && seen.insert(sec.name.to_string()) {
                    items.push(CompletionItem {
                        label: sec.name.to_string(),
                        kind: Some(CompletionItemKind::KEYWORD),
                        detail: Some(sec.detail.to_string()),
                        documentation: Some(Documentation::String(sec.description.to_string())),
                        sort_text: Some(format!("0_{}", sec.name)),
                        ..Default::default()
                    });
                }
            }
            push_element_and_directive_completions(
                &mut items,
                &mut seen,
                prefix,
                parsed.as_ref(),
                &imported,
                "1",
            );
        }
        BlockKind::Element(elem_name) => {
            // Property value position (`prop: <cursor>`) vs property/child position.
            if is_after_colon_on_line(before_cursor) {
                items.extend(property_value_completions(
                    prefix,
                    enclosing_comp,
                    parsed.as_ref(),
                    &imported,
                ));
            } else {
                // Enclosing widget or component properties & events first.
                push_enclosing_element_props(
                    &mut items,
                    &mut seen,
                    elem_name,
                    prefix,
                    parsed.as_ref(),
                    &imported,
                );
                // Built-in widgets, local & imported components, and directives.
                push_element_and_directive_completions(
                    &mut items,
                    &mut seen,
                    prefix,
                    parsed.as_ref(),
                    &imported,
                    "2",
                );
            }
        }
        BlockKind::Directive(_) => {
            // Inside `@if { ... }`, `@for { ... }`, `@fragment { ... }`, etc.:
            // offer child widgets, components, directives, plus enclosing element props if any.
            if let Some(elem_name) = ctx.enclosing_element() {
                push_enclosing_element_props(
                    &mut items,
                    &mut seen,
                    elem_name,
                    prefix,
                    parsed.as_ref(),
                    &imported,
                );
            }
            push_element_and_directive_completions(
                &mut items,
                &mut seen,
                prefix,
                parsed.as_ref(),
                &imported,
                "2",
            );
        }
        BlockKind::Root => {
            for (kw, detail) in [
                ("import", "Import a `.liui` or Lira module"),
                ("script", "Inline Lira code block"),
                ("component", "Declare a reusable UI component"),
                ("const", "Declare a top-level constant"),
                ("export const", "Declare an exported constant"),
            ] {
                if matches_prefix(kw, prefix) && seen.insert(kw.to_string()) {
                    items.push(CompletionItem {
                        label: kw.to_string(),
                        kind: Some(CompletionItemKind::KEYWORD),
                        detail: Some(detail.to_string()),
                        sort_text: Some(format!("0_{kw}")),
                        ..Default::default()
                    });
                }
            }
            push_element_and_directive_completions(
                &mut items,
                &mut seen,
                prefix,
                parsed.as_ref(),
                &imported,
                "1",
            );
        }
        BlockKind::ComponentSection(sec)
            if matches!(sec.as_str(), "props" | "state" | "computed") =>
        {
            for ty in ["string", "int", "float", "bool", "any", "[string]", "[int]"] {
                if matches_prefix(ty, prefix) && seen.insert(ty.to_string()) {
                    items.push(CompletionItem {
                        label: ty.to_string(),
                        kind: Some(CompletionItemKind::TYPE_PARAMETER),
                        detail: Some("Built-in type".to_string()),
                        ..Default::default()
                    });
                }
            }
        }
        BlockKind::ComponentSection(_) | BlockKind::LiraBrace => {
            return lira_expr_completions(prefix, enclosing_comp, parsed.as_ref(), &imported);
        }
        BlockKind::ObjectLiteral => {
            for (style_prop, ty) in [
                ("color", "string"),
                ("background", "string"),
                ("fontSize", "int"),
                ("fontWeight", "string"),
                ("padding", "int"),
                ("margin", "int"),
                ("borderRadius", "int"),
                ("border", "string"),
            ] {
                if matches_prefix(style_prop, prefix) && seen.insert(style_prop.to_string()) {
                    items.push(CompletionItem {
                        label: style_prop.to_string(),
                        kind: Some(CompletionItemKind::PROPERTY),
                        detail: Some(ty.to_string()),
                        ..Default::default()
                    });
                }
            }
        }
        BlockKind::Script | BlockKind::Interpolation => {}
    }

    items
}

fn push_enclosing_element_props(
    items: &mut Vec<CompletionItem>,
    seen: &mut HashSet<String>,
    elem_name: &str,
    prefix: &str,
    parsed: Option<&LiuiFile>,
    imported: &ImportedSymbols,
) {
    if let Some(widget) = find_widget_doc(elem_name) {
        for (idx, prop) in widget_all_props(widget).into_iter().enumerate() {
            if matches_prefix(prop.name, prefix) && seen.insert(prop.name.to_string()) {
                let tier = if idx < widget.props.len() { "0" } else { "1" };
                items.push(CompletionItem {
                    label: prop.name.to_string(),
                    kind: Some(CompletionItemKind::PROPERTY),
                    detail: Some(format!("{elem_name}.{}: {}", prop.name, prop.ty)),
                    documentation: Some(Documentation::String(prop.description.to_string())),
                    sort_text: Some(format!("{tier}_{}", prop.name)),
                    ..Default::default()
                });
            }
        }
        for (idx, ev) in widget_all_events(widget).into_iter().enumerate() {
            if matches_prefix(ev.name, prefix) && seen.insert(ev.name.to_string()) {
                let tier = if idx < widget.events.len() { "0" } else { "1" };
                items.push(CompletionItem {
                    label: ev.name.to_string(),
                    kind: Some(CompletionItemKind::EVENT),
                    detail: Some(format!("{elem_name}.{}: {}", ev.name, ev.signature)),
                    documentation: Some(Documentation::String(ev.description.to_string())),
                    sort_text: Some(format!("{tier}_{}", ev.name)),
                    ..Default::default()
                });
            }
        }
        return;
    }

    // User-defined or imported component props.
    let comp = parsed
        .and_then(|f| f.components.iter().find(|c| c.name == elem_name))
        .or_else(|| {
            imported
                .components
                .iter()
                .find(|ic| ic.local_name == elem_name)
                .map(|ic| &ic.component)
        });

    if let Some(comp) = comp {
        for prop in &comp.props {
            if matches_prefix(&prop.name, prefix) && seen.insert(prop.name.clone()) {
                let detail = match &prop.default {
                    Some(def) => format!("{}: {} = {}", prop.name, prop.ty.source, def.source),
                    None => format!("{}: {}", prop.name, prop.ty.source),
                };
                items.push(CompletionItem {
                    label: prop.name.clone(),
                    kind: Some(CompletionItemKind::PROPERTY),
                    detail: Some(detail),
                    documentation: Some(Documentation::String(format!(
                        "Prop of component `{elem_name}`."
                    ))),
                    sort_text: Some(format!("0_{}", prop.name)),
                    ..Default::default()
                });
            }
        }
    }
}

fn push_element_and_directive_completions(
    items: &mut Vec<CompletionItem>,
    seen: &mut HashSet<String>,
    prefix: &str,
    parsed: Option<&LiuiFile>,
    imported: &ImportedSymbols,
    tier: &str,
) {
    // Local components
    if let Some(file) = parsed {
        for comp in &file.components {
            if matches_prefix(&comp.name, prefix) && seen.insert(comp.name.clone()) {
                items.push(CompletionItem {
                    label: comp.name.clone(),
                    kind: Some(CompletionItemKind::CLASS),
                    detail: Some(format!("component {}", comp.name)),
                    documentation: comp.doc.as_ref().map(|d| Documentation::String(d.clone())),
                    sort_text: Some(format!("{tier}_0_{}", comp.name)),
                    ..Default::default()
                });
            }
        }
    }

    // Imported components
    for ic in &imported.components {
        if matches_prefix(&ic.local_name, prefix) && seen.insert(ic.local_name.clone()) {
            items.push(CompletionItem {
                label: ic.local_name.clone(),
                kind: Some(CompletionItemKind::CLASS),
                detail: Some(format!(
                    "component {} (from {})",
                    ic.original_name, ic.display_path
                )),
                documentation: ic
                    .component
                    .doc
                    .as_ref()
                    .map(|d| Documentation::String(d.clone())),
                sort_text: Some(format!("{tier}_0_{}", ic.local_name)),
                ..Default::default()
            });
        }
    }

    // All built-in widgets (`Window` + 18 widgets)
    for widget in WIDGETS {
        if matches_prefix(widget.name, prefix) && seen.insert(widget.name.to_string()) {
            items.push(CompletionItem {
                label: widget.name.to_string(),
                kind: Some(CompletionItemKind::STRUCT),
                detail: Some("Built-in widget".to_string()),
                documentation: Some(Documentation::String(widget.role.to_string())),
                sort_text: Some(format!("{tier}_1_{}", widget.name)),
                ..Default::default()
            });
        }
    }

    // Directives (`@if`, `@else`, `@for`, `@when`, `@slot`, `@fragment`, `@enter`, `@exit`)
    for dir in DIRECTIVES {
        if matches_prefix(dir.name, prefix) && seen.insert(dir.name.to_string()) {
            items.push(CompletionItem {
                label: dir.name.to_string(),
                kind: Some(CompletionItemKind::KEYWORD),
                detail: Some(dir.syntax.to_string()),
                documentation: Some(Documentation::String(dir.description.to_string())),
                sort_text: Some(format!("3_{}", dir.name)),
                ..Default::default()
            });
        }
    }
}

fn directive_completions(
    line: &str,
    line_num: u32,
    at_byte_offset: usize,
    cursor_byte_offset: usize,
    prefix_with_at: &str,
) -> Vec<CompletionItem> {
    let replace_range = Range::new(
        Position::new(line_num, byte_offset_to_utf16_col(line, at_byte_offset)),
        Position::new(line_num, byte_offset_to_utf16_col(line, cursor_byte_offset)),
    );

    DIRECTIVES
        .iter()
        .filter(|d| matches_prefix(d.name, prefix_with_at))
        .map(|d| CompletionItem {
            label: d.name.to_string(),
            kind: Some(CompletionItemKind::KEYWORD),
            detail: Some(d.syntax.to_string()),
            documentation: Some(Documentation::MarkupContent(MarkupContent {
                kind: MarkupKind::Markdown,
                value: format!("{}\n\n```liui\n{}\n```", d.description, d.example),
            })),
            filter_text: Some(d.name.to_string()),
            text_edit: Some(CompletionTextEdit::Edit(TextEdit {
                range: replace_range,
                new_text: d.name.to_string(),
            })),
            ..Default::default()
        })
        .collect()
}

fn interpolation_completions(
    before_cursor: &str,
    enclosing_comp: Option<&ComponentDecl>,
    parsed: Option<&LiuiFile>,
    imported: &ImportedSymbols,
) -> Vec<CompletionItem> {
    // Member access inside `${...}`: `props.<prefix>`, `state.<prefix>`, `computed.<prefix>`.
    if let Some((qualifier, member_prefix)) = dot_member_before(before_cursor) {
        if let Some(comp) = enclosing_comp {
            match qualifier {
                "props" => {
                    return comp
                        .props
                        .iter()
                        .filter(|p| matches_prefix(&p.name, member_prefix))
                        .map(|p| CompletionItem {
                            label: p.name.clone(),
                            kind: Some(CompletionItemKind::PROPERTY),
                            detail: Some(format_prop_sig(p)),
                            ..Default::default()
                        })
                        .collect();
                }
                "state" => {
                    return comp
                        .state
                        .iter()
                        .filter(|s| matches_prefix(&s.name, member_prefix))
                        .map(|s| CompletionItem {
                            label: s.name.clone(),
                            kind: Some(CompletionItemKind::FIELD),
                            detail: Some(format_state_sig(s)),
                            ..Default::default()
                        })
                        .collect();
                }
                "computed" => {
                    return comp
                        .computed
                        .iter()
                        .filter(|c| matches_prefix(&c.name, member_prefix))
                        .map(|c| CompletionItem {
                            label: c.name.clone(),
                            kind: Some(CompletionItemKind::PROPERTY),
                            detail: Some(format_computed_sig(c)),
                            ..Default::default()
                        })
                        .collect();
                }
                _ => {}
            }
        }
    }

    let prefix = word_prefix_before(before_cursor);
    lira_expr_completions(prefix, enclosing_comp, parsed, imported)
}

fn lira_expr_completions(
    prefix: &str,
    enclosing_comp: Option<&ComponentDecl>,
    parsed: Option<&LiuiFile>,
    imported: &ImportedSymbols,
) -> Vec<CompletionItem> {
    let mut items = Vec::new();
    let mut seen = HashSet::new();

    // Enclosing component `props.<name>`, `state.<name>`, `computed.<name>`, and `fn` methods.
    if let Some(comp) = enclosing_comp {
        for prop in &comp.props {
            let label = format!("props.{}", prop.name);
            if matches_prefix(&label, prefix) && seen.insert(label.clone()) {
                items.push(CompletionItem {
                    label,
                    kind: Some(CompletionItemKind::PROPERTY),
                    detail: Some(format_prop_sig(prop)),
                    sort_text: Some(format!("0_0_{}", prop.name)),
                    ..Default::default()
                });
            }
        }
        for st in &comp.state {
            let label = format!("state.{}", st.name);
            if matches_prefix(&label, prefix) && seen.insert(label.clone()) {
                items.push(CompletionItem {
                    label,
                    kind: Some(CompletionItemKind::FIELD),
                    detail: Some(format_state_sig(st)),
                    sort_text: Some(format!("0_1_{}", st.name)),
                    ..Default::default()
                });
            }
        }
        for c in &comp.computed {
            let label = format!("computed.{}", c.name);
            if matches_prefix(&label, prefix) && seen.insert(label.clone()) {
                items.push(CompletionItem {
                    label,
                    kind: Some(CompletionItemKind::PROPERTY),
                    detail: Some(format_computed_sig(c)),
                    sort_text: Some(format!("0_2_{}", c.name)),
                    ..Default::default()
                });
            }
        }
        for method in &comp.methods {
            if matches_prefix(&method.name, prefix) && seen.insert(method.name.clone()) {
                items.push(CompletionItem {
                    label: method.name.clone(),
                    kind: Some(CompletionItemKind::METHOD),
                    detail: Some(format_method_sig(method)),
                    sort_text: Some(format!("0_3_{}", method.name)),
                    ..Default::default()
                });
            }
        }
        for kw in ["props", "state", "computed"] {
            if matches_prefix(kw, prefix) && seen.insert(kw.to_string()) {
                items.push(CompletionItem {
                    label: kw.to_string(),
                    kind: Some(CompletionItemKind::VARIABLE),
                    detail: Some(format!("Component `{}` {kw}", comp.name)),
                    sort_text: Some(format!("0_4_{kw}")),
                    ..Default::default()
                });
            }
        }
    }

    // Local & imported `const`s
    if let Some(file) = parsed {
        for decl in &file.consts {
            if matches_prefix(&decl.name, prefix) && seen.insert(decl.name.clone()) {
                items.push(CompletionItem {
                    label: decl.name.clone(),
                    kind: Some(CompletionItemKind::CONSTANT),
                    detail: Some(format!("const {}", decl.name)),
                    sort_text: Some(format!("1_0_{}", decl.name)),
                    ..Default::default()
                });
            }
        }

        // Script top-level bindings (`let`/`var`/`fn`)
        for script in &file.scripts {
            for (name, kind, detail) in extract_script_symbols(&script.source) {
                if matches_prefix(&name, prefix) && seen.insert(name.clone()) {
                    items.push(CompletionItem {
                        label: name.clone(),
                        kind: Some(kind),
                        detail: Some(detail),
                        sort_text: Some(format!("1_1_{name}")),
                        ..Default::default()
                    });
                }
            }
        }
    }

    for ic in &imported.consts {
        if matches_prefix(&ic.local_name, prefix) && seen.insert(ic.local_name.clone()) {
            items.push(CompletionItem {
                label: ic.local_name.clone(),
                kind: Some(CompletionItemKind::CONSTANT),
                detail: Some(format!(
                    "const {} (from {})",
                    ic.local_name, ic.display_path
                )),
                sort_text: Some(format!("1_2_{}", ic.local_name)),
                ..Default::default()
            });
        }
    }

    // Lira keywords
    for &(kw, detail) in LIRA_EXPR_KEYWORDS {
        if matches_prefix(kw, prefix) && seen.insert(kw.to_string()) {
            items.push(CompletionItem {
                label: kw.to_string(),
                kind: Some(CompletionItemKind::KEYWORD),
                detail: Some(detail.to_string()),
                sort_text: Some(format!("2_{kw}")),
                ..Default::default()
            });
        }
    }

    // Lira built-in functions
    for &(name, sig) in LIRA_EXPR_BUILTINS {
        if matches_prefix(name, prefix) && seen.insert(name.to_string()) {
            items.push(CompletionItem {
                label: name.to_string(),
                kind: Some(CompletionItemKind::FUNCTION),
                detail: Some(sig.to_string()),
                sort_text: Some(format!("3_{name}")),
                ..Default::default()
            });
        }
    }

    items
}

fn property_value_completions(
    prefix: &str,
    enclosing_comp: Option<&ComponentDecl>,
    parsed: Option<&LiuiFile>,
    imported: &ImportedSymbols,
) -> Vec<CompletionItem> {
    lira_expr_completions(prefix, enclosing_comp, parsed, imported)
}

fn extract_script_symbols(script: &str) -> Vec<(String, CompletionItemKind, String)> {
    let mut out = Vec::new();
    for line in script.lines() {
        let trimmed = line.trim();
        for (kw, kind) in [
            ("let ", CompletionItemKind::VARIABLE),
            ("var ", CompletionItemKind::VARIABLE),
            ("const ", CompletionItemKind::CONSTANT),
            ("fn ", CompletionItemKind::FUNCTION),
            ("pub fn ", CompletionItemKind::FUNCTION),
            ("class ", CompletionItemKind::CLASS),
            ("struct ", CompletionItemKind::STRUCT),
        ] {
            if let Some(rest) = trimmed.strip_prefix(kw) {
                let name: String = rest.chars().take_while(|c| is_ident_char(*c)).collect();
                if !name.is_empty() {
                    out.push((name, kind, trimmed.to_string()));
                }
            }
        }
    }
    out
}

fn word_prefix_before(before_cursor: &str) -> &str {
    let start = before_cursor
        .char_indices()
        .rev()
        .find(|&(_, c)| !is_ident_char(c))
        .map(|(i, c)| i + c.len_utf8())
        .unwrap_or(0);
    &before_cursor[start..]
}

fn directive_prefix_before(before_cursor: &str) -> Option<(usize, &str)> {
    let start = before_cursor
        .char_indices()
        .rev()
        .find(|&(_, c)| !is_ident_char(c))
        .and_then(|(i, c)| (c == '@').then_some(i))?;
    Some((start, &before_cursor[start..]))
}

fn dot_member_before(before_cursor: &str) -> Option<(&str, &str)> {
    let member = word_prefix_before(before_cursor);
    let before_member = &before_cursor[..before_cursor.len() - member.len()];
    let before_dot = before_member.strip_suffix('.')?;
    let qualifier = word_prefix_before(before_dot);
    if qualifier.is_empty() {
        None
    } else {
        Some((qualifier, member))
    }
}

fn is_after_colon_on_line(before_cursor: &str) -> bool {
    let mut in_string = false;
    let mut escaped = false;
    for c in before_cursor.chars() {
        if in_string {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_string = false;
            }
            continue;
        }
        if c == '"' {
            in_string = true;
        } else if c == ':' {
            return true;
        }
    }
    false
}

fn matches_prefix(label: &str, prefix: &str) -> bool {
    if prefix.is_empty() {
        return true;
    }
    label.to_lowercase().starts_with(&prefix.to_lowercase())
}

// =============================================================================
// Hover (`get_hover`)
// =============================================================================

/// Compute rich Markdown hover information at `position` in a `.liui` document.
pub fn get_hover(uri: &Url, content: &str, position: Position) -> Option<Hover> {
    let lines = split_lines(content);
    let line_idx = position.line as usize;
    let line = *lines.get(line_idx)?;
    let byte_col = utils::utf16_col_to_byte_offset(line, position.character as usize);

    // Extract token at cursor (supporting `@directive` and identifiers).
    let (token, token_start_byte, token_end_byte) = token_at_byte_offset(line, byte_col)?;
    if utils::is_in_string_or_comment(line, token_start_byte) {
        return None;
    }
    let range = Range::new(
        Position::new(
            position.line,
            byte_offset_to_utf16_col(line, token_start_byte),
        ),
        Position::new(
            position.line,
            byte_offset_to_utf16_col(line, token_end_byte),
        ),
    );

    // 1. `.liui` directive (`@if`, `@else`, `@for`, `@when`, `@slot`, `@fragment`, `@enter`, `@exit`).
    if token.starts_with('@') {
        if let Some(dir) = find_directive_doc(token) {
            let markdown = format!(
                "### `{}` (`.liui` Directive)\n\n{}\n\n**Syntax:** `{}`\n\n```liui\n{}\n```",
                dir.name, dir.description, dir.syntax, dir.example
            );
            return Some(markdown_hover(markdown, range));
        }
    }

    let ctx = scan_context_at(content, position);
    let parsed = parse_best_effort(content, Some(line_idx));
    let imports = parsed
        .as_ref()
        .map(|f| f.imports.clone())
        .unwrap_or_else(|| scan_imports_fallback(content));
    let imported = collect_imported_symbols(uri, &imports);

    // 2. Dotted component access: `props.x`, `state.x`, `computed.x`.
    if let Some((qualifier, full_start)) = qualifier_before_token(line, token_start_byte) {
        if let Some(comp) = find_enclosing_component(&lines, parsed.as_ref(), position, &ctx) {
            let full_range = Range::new(
                Position::new(position.line, byte_offset_to_utf16_col(line, full_start)),
                Position::new(
                    position.line,
                    byte_offset_to_utf16_col(line, token_end_byte),
                ),
            );
            if let Some(md) = hover_for_component_member(comp, qualifier, token) {
                return Some(markdown_hover(md, full_range));
            }
        }
    }

    // 3. Hovering a prop/state/computed field at its declaration inside `props { }`/`state { }`/`computed { }`.
    if let BlockKind::ComponentSection(sec) = ctx.immediate_block() {
        if matches!(sec.as_str(), "props" | "state" | "computed") {
            if let Some(comp) = find_enclosing_component(&lines, parsed.as_ref(), position, &ctx) {
                if let Some(md) = hover_for_component_member(comp, sec, token) {
                    return Some(markdown_hover(md, range));
                }
            }
        }
    }

    // 4. Local user-defined `component` declaration or usage.
    if let Some(comp) = parsed
        .as_ref()
        .and_then(|f| f.components.iter().find(|c| c.name == token))
    {
        let markdown = format_component_hover(comp, None);
        return Some(markdown_hover(markdown, range));
    }

    // 5. Imported `.liui` `component` usage or import item.
    if let Some(ic) = imported
        .components
        .iter()
        .find(|ic| ic.local_name == token || ic.original_name == token)
    {
        let markdown = format_component_hover(&ic.component, Some(&ic.display_path));
        return Some(markdown_hover(markdown, range));
    }

    // 6. Built-in widget (`Window`, `VBox`, `Button`, `Label`, `TextField`, etc.).
    if let Some(widget) = find_widget_doc(token) {
        let markdown = format_widget_hover(widget);
        return Some(markdown_hover(markdown, range));
    }

    // 7. Property or event name inside an enclosing built-in widget.
    if let Some(elem_name) = ctx.enclosing_element() {
        if let Some(widget) = find_widget_doc(elem_name) {
            if let Some(prop) = widget_all_props(widget)
                .into_iter()
                .find(|p| p.name == token)
            {
                let markdown = format!(
                    "```lira\n{}.{}: {}\n```\n\n{}",
                    widget.name, prop.name, prop.ty, prop.description
                );
                return Some(markdown_hover(markdown, range));
            }
            if let Some(ev) = widget_all_events(widget)
                .into_iter()
                .find(|e| e.name == token)
            {
                let markdown = format!(
                    "```lira\n{}.{}: {}\n```\n\n{}",
                    widget.name, ev.name, ev.signature, ev.description
                );
                return Some(markdown_hover(markdown, range));
            }
        }
    }

    // 8. Local or imported `const`.
    if let Some(decl) = parsed
        .as_ref()
        .and_then(|f| f.consts.iter().find(|c| c.name == token))
    {
        let markdown = format_const_hover(decl, None);
        return Some(markdown_hover(markdown, range));
    }
    if let Some(ic) = imported.consts.iter().find(|c| c.local_name == token) {
        let markdown = format_const_hover(&ic.decl, Some(&ic.display_path));
        return Some(markdown_hover(markdown, range));
    }

    None
}

fn markdown_hover(value: String, range: Range) -> Hover {
    Hover {
        contents: HoverContents::Markup(MarkupContent {
            kind: MarkupKind::Markdown,
            value,
        }),
        range: Some(range),
    }
}

fn hover_for_component_member(
    comp: &ComponentDecl,
    qualifier: &str,
    member: &str,
) -> Option<String> {
    match qualifier {
        "props" => {
            let prop = comp.props.iter().find(|p| p.name == member)?;
            let sig = match &prop.default {
                Some(def) => format!("props.{}: {} = {}", prop.name, prop.ty.source, def.source),
                None => format!("props.{}: {}", prop.name, prop.ty.source),
            };
            Some(format!(
                "```lira\n{sig}\n```\n\nInput property of component `{}`.",
                comp.name
            ))
        }
        "state" => {
            let st = comp.state.iter().find(|s| s.name == member)?;
            Some(format!(
                "```lira\nstate.{}: {} = {}\n```\n\nReactive state field of component `{}`.",
                st.name, st.ty.source, st.initial.source, comp.name
            ))
        }
        "computed" => {
            let c = comp.computed.iter().find(|c| c.name == member)?;
            Some(format!(
                "```lira\ncomputed.{}: {} = {}\n```\n\nDerived reactive property of component `{}`.",
                c.name, c.ty.source, c.expr.source, comp.name
            ))
        }
        _ => None,
    }
}

fn format_widget_hover(widget: &WidgetDoc) -> String {
    let mut md = format!(
        "### `{}` (Built-in Widget)\n\n{}\n",
        widget.name, widget.role
    );

    if let Some(two_way) = widget.two_way {
        md.push_str(&format!("\n{two_way}\n"));
    }

    let props = widget_all_props(widget);
    if !props.is_empty() {
        md.push_str("\n**Properties:**\n");
        for prop in props {
            md.push_str(&format!(
                "- `{}`: `{}` — {}\n",
                prop.name, prop.ty, prop.description
            ));
        }
    }

    let events = widget_all_events(widget);
    if !events.is_empty() {
        md.push_str("\n**Events:**\n");
        for ev in events {
            md.push_str(&format!(
                "- `{}`: `{}` — {}\n",
                ev.name, ev.signature, ev.description
            ));
        }
    }

    md
}

fn format_component_hover(comp: &ComponentDecl, imported_from: Option<&str>) -> String {
    let mut md = format!("```liui\ncomponent {}\n```\n", comp.name);

    if let Some(doc) = &comp.doc {
        md.push_str(&format!("\n{doc}\n"));
    }

    if let Some(path) = imported_from {
        md.push_str(&format!("\n_Imported from `{path}`_\n"));
    }

    if !comp.props.is_empty() {
        md.push_str("\n**Props:**\n");
        for p in &comp.props {
            md.push_str(&format!("- `{}`\n", format_prop_sig(p)));
        }
    }

    if !comp.state.is_empty() {
        md.push_str("\n**State:**\n");
        for s in &comp.state {
            md.push_str(&format!("- `{}`\n", format_state_sig(s)));
        }
    }

    if !comp.computed.is_empty() {
        md.push_str("\n**Computed:**\n");
        for c in &comp.computed {
            md.push_str(&format!("- `{}`\n", format_computed_sig(c)));
        }
    }

    if !comp.methods.is_empty() {
        md.push_str("\n**Methods:**\n");
        for m in &comp.methods {
            md.push_str(&format!("- `{}`\n", format_method_sig(m)));
        }
    }

    md
}

fn format_const_hover(decl: &ConstDecl, imported_from: Option<&str>) -> String {
    let vis = if decl.exported { "export " } else { "" };
    let mut md = format!("```liui\n{vis}const {}\n```\n", decl.name);
    if let Some(doc) = &decl.doc {
        md.push_str(&format!("\n{doc}\n"));
    }
    if let Some(path) = imported_from {
        md.push_str(&format!("\n_Imported from `{path}`_\n"));
    }
    md
}

fn format_prop_sig(prop: &PropDecl) -> String {
    match &prop.default {
        Some(def) => format!("{}: {} = {}", prop.name, prop.ty.source, def.source),
        None => format!("{}: {}", prop.name, prop.ty.source),
    }
}

fn format_state_sig(state: &StateDecl) -> String {
    format!(
        "{}: {} = {}",
        state.name, state.ty.source, state.initial.source
    )
}

fn format_computed_sig(comp: &ComputedDecl) -> String {
    format!("{}: {}", comp.name, comp.ty.source)
}

fn format_method_sig(method: &lira_ui::MethodDecl) -> String {
    match &method.return_type {
        Some(ret) => format!(
            "fn {}({}) -> {}",
            method.name, method.params.source, ret.source
        ),
        None => format!("fn {}({})", method.name, method.params.source),
    }
}

/// Extract the identifier or `@directive` token under `byte_col` in `line`,
/// returning `(slice, start_byte, end_byte)`.
fn token_at_byte_offset(line: &str, byte_col: usize) -> Option<(&str, usize, usize)> {
    if line.is_empty() {
        return None;
    }

    let safe = utils::floor_char_boundary(line, byte_col);
    let chars: Vec<(usize, char)> = line.char_indices().collect();
    if chars.is_empty() {
        return None;
    }

    // Find char index at or immediately before `safe` (handles cursor at end of word).
    let mut idx = chars
        .iter()
        .position(|&(b, _)| b == safe)
        .unwrap_or(chars.len());
    if idx == chars.len() || (!is_ident_char(chars[idx].1) && chars[idx].1 != '@') {
        if idx > 0 && (is_ident_char(chars[idx - 1].1) || chars[idx - 1].1 == '@') {
            idx -= 1;
        } else {
            return None;
        }
    }

    // Special case: cursor directly on `@` followed by identifier chars.
    if chars[idx].1 == '@' {
        let start_byte = chars[idx].0;
        let mut end_idx = idx + 1;
        while end_idx < chars.len() && is_ident_char(chars[end_idx].1) {
            end_idx += 1;
        }
        if end_idx == idx + 1 {
            return None;
        }
        let end_byte = if end_idx < chars.len() {
            chars[end_idx].0
        } else {
            line.len()
        };
        return Some((&line[start_byte..end_byte], start_byte, end_byte));
    }

    // Scan left over identifier chars.
    let mut start_idx = idx;
    while start_idx > 0 && is_ident_char(chars[start_idx - 1].1) {
        start_idx -= 1;
    }
    // Include leading `@` if this identifier is a directive.
    if start_idx > 0 && chars[start_idx - 1].1 == '@' {
        start_idx -= 1;
    }

    // Scan right over identifier chars.
    let mut end_idx = idx + 1;
    while end_idx < chars.len() && is_ident_char(chars[end_idx].1) {
        end_idx += 1;
    }

    let start_byte = chars[start_idx].0;
    let end_byte = if end_idx < chars.len() {
        chars[end_idx].0
    } else {
        line.len()
    };

    Some((&line[start_byte..end_byte], start_byte, end_byte))
}

/// If `token_start_byte` is immediately preceded by `<qualifier>.`, return
/// `(qualifier, qualifier_start_byte)`.
fn qualifier_before_token(line: &str, token_start_byte: usize) -> Option<(&str, usize)> {
    let before = line.get(..token_start_byte)?;
    let before_dot = before.strip_suffix('.')?;
    let qual = word_prefix_before(before_dot);
    if qual.is_empty() {
        None
    } else {
        Some((qual, before_dot.len() - qual.len()))
    }
}

fn find_enclosing_component<'a>(
    lines: &[&str],
    parsed: Option<&'a LiuiFile>,
    position: Position,
    ctx: &CursorContext,
) -> Option<&'a ComponentDecl> {
    let file = parsed?;

    if let Some(name) = ctx.enclosing_component() {
        if let Some(comp) = file.components.iter().find(|c| c.name == name) {
            return Some(comp);
        }
    }

    // Fallback: locate by block range containing `position`.
    for comp in &file.components {
        let range = find_block_range(lines, comp.span);
        let pos_key = (position.line, position.character);
        let start_key = (range.start.line, range.start.character);
        let end_key = (range.end.line, range.end.character);
        if start_key <= pos_key && pos_key <= end_key {
            return Some(comp);
        }
    }

    None
}

// =============================================================================
// Document Symbols (`get_document_symbols`)
// =============================================================================

/// Build a hierarchical LSP document symbol outline for a `.liui` document.
pub fn get_document_symbols(content: &str) -> Vec<DocumentSymbol> {
    let Ok(file) = lira_ui::parse(content) else {
        return Vec::new();
    };
    let lines = split_lines(content);
    let mut symbols = Vec::new();

    for decl in &file.consts {
        let sel = find_name_range_on_line(&lines, decl.span, &decl.name);
        let range = ensure_range_contains(span_to_line_range(&lines, decl.span), sel);
        #[allow(deprecated)]
        symbols.push(DocumentSymbol {
            name: decl.name.clone(),
            detail: Some(if decl.exported {
                "export const".to_string()
            } else {
                "const".to_string()
            }),
            kind: SymbolKind::CONSTANT,
            tags: None,
            deprecated: None,
            range,
            selection_range: sel,
            children: None,
        });
    }

    for comp in &file.components {
        symbols.push(component_to_document_symbol(comp, &lines));
    }

    if let Some(root) = &file.root {
        symbols.push(element_to_document_symbol(root, &lines));
    }

    symbols
}

fn component_to_document_symbol(comp: &ComponentDecl, lines: &[&str]) -> DocumentSymbol {
    let block_range = find_block_range(lines, comp.span);
    let selection_range = find_name_range_on_line(lines, comp.span, &comp.name);
    let range = ensure_range_contains(block_range, selection_range);

    let mut children = Vec::new();

    if !comp.props.is_empty() {
        let prop_children: Vec<DocumentSymbol> = comp
            .props
            .iter()
            .map(|p| {
                let sel = span_to_word_range(lines, p.span, p.name.chars().count());
                let rng = ensure_range_contains(span_to_line_range(lines, p.span), sel);
                #[allow(deprecated)]
                DocumentSymbol {
                    name: p.name.clone(),
                    detail: Some(match &p.default {
                        Some(d) => format!("{} = {}", p.ty.source, d.source),
                        None => p.ty.source.clone(),
                    }),
                    kind: SymbolKind::PROPERTY,
                    tags: None,
                    deprecated: None,
                    range: rng,
                    selection_range: sel,
                    children: None,
                }
            })
            .collect();
        children.push(section_group_symbol(
            "props",
            SymbolKind::STRUCT,
            lines,
            block_range,
            prop_children,
        ));
    }

    if !comp.state.is_empty() {
        let state_children: Vec<DocumentSymbol> = comp
            .state
            .iter()
            .map(|s| {
                let sel = span_to_word_range(lines, s.span, s.name.chars().count());
                let rng = ensure_range_contains(span_to_line_range(lines, s.span), sel);
                #[allow(deprecated)]
                DocumentSymbol {
                    name: s.name.clone(),
                    detail: Some(format!("{} = {}", s.ty.source, s.initial.source)),
                    kind: SymbolKind::FIELD,
                    tags: None,
                    deprecated: None,
                    range: rng,
                    selection_range: sel,
                    children: None,
                }
            })
            .collect();
        children.push(section_group_symbol(
            "state",
            SymbolKind::STRUCT,
            lines,
            block_range,
            state_children,
        ));
    }

    if !comp.computed.is_empty() {
        let computed_children: Vec<DocumentSymbol> = comp
            .computed
            .iter()
            .map(|c| {
                let sel = span_to_word_range(lines, c.span, c.name.chars().count());
                let rng = ensure_range_contains(span_to_line_range(lines, c.span), sel);
                #[allow(deprecated)]
                DocumentSymbol {
                    name: c.name.clone(),
                    detail: Some(c.ty.source.clone()),
                    kind: SymbolKind::PROPERTY,
                    tags: None,
                    deprecated: None,
                    range: rng,
                    selection_range: sel,
                    children: None,
                }
            })
            .collect();
        children.push(section_group_symbol(
            "computed",
            SymbolKind::STRUCT,
            lines,
            block_range,
            computed_children,
        ));
    }

    for method in &comp.methods {
        let m_block = find_block_range(lines, method.span);
        let m_sel = find_name_range_on_line(lines, method.span, &method.name);
        let m_range = ensure_range_contains(m_block, m_sel);
        #[allow(deprecated)]
        children.push(DocumentSymbol {
            name: method.name.clone(),
            detail: Some(format_method_sig(method)),
            kind: SymbolKind::METHOD,
            tags: None,
            deprecated: None,
            range: m_range,
            selection_range: m_sel,
            children: None,
        });
    }

    for hook in &comp.lifecycle {
        let hook_name = match hook.kind {
            LifecycleKind::OnMount => "onMount",
            LifecycleKind::OnUpdate => "onUpdate",
            LifecycleKind::OnUnmount => "onUnmount",
        };
        let h_block = find_block_range(lines, hook.span);
        let h_sel = span_to_word_range(lines, hook.span, hook_name.len());
        let h_range = ensure_range_contains(h_block, h_sel);
        #[allow(deprecated)]
        children.push(DocumentSymbol {
            name: hook_name.to_string(),
            detail: hook.param.as_ref().map(|p| format!("({p})")),
            kind: SymbolKind::EVENT,
            tags: None,
            deprecated: None,
            range: h_range,
            selection_range: h_sel,
            children: None,
        });
    }

    for node in &comp.template {
        if let Some(sym) = node_to_document_symbol(node, lines) {
            children.push(sym);
        }
    }

    #[allow(deprecated)]
    DocumentSymbol {
        name: comp.name.clone(),
        detail: Some("component".to_string()),
        kind: SymbolKind::CLASS,
        tags: None,
        deprecated: None,
        range,
        selection_range,
        children: if children.is_empty() {
            None
        } else {
            Some(children)
        },
    }
}

fn section_group_symbol(
    section_name: &str,
    kind: SymbolKind,
    lines: &[&str],
    component_range: Range,
    children: Vec<DocumentSymbol>,
) -> DocumentSymbol {
    let start_line = component_range.start.line as usize;
    let end_line = (component_range.end.line as usize).min(lines.len().saturating_sub(1));

    // Locate the `<section_name> {` header line within the component range.
    let mut header_span = None;
    for (idx, &line) in lines.iter().enumerate().take(end_line + 1).skip(start_line) {
        let trimmed = line.trim_start();
        if let Some(after) = trimmed.strip_prefix(section_name) {
            let after = after.trim_start();
            if after.is_empty() || after.starts_with('{') {
                let col_1 = line.chars().take_while(|c| c.is_whitespace()).count() + 1;
                header_span = Some(Span::new(idx + 1, col_1));
                break;
            }
        }
    }

    let (range, selection_range) = if let Some(span) = header_span {
        let block = find_block_range(lines, span);
        let sel = span_to_word_range(lines, span, section_name.len());
        (ensure_range_contains(block, sel), sel)
    } else {
        let first = children
            .first()
            .map(|c| c.range.start)
            .unwrap_or(component_range.start);
        let last = children
            .last()
            .map(|c| c.range.end)
            .unwrap_or(component_range.end);
        let r = Range::new(first, last);
        (r, r)
    };

    #[allow(deprecated)]
    DocumentSymbol {
        name: section_name.to_string(),
        detail: Some(format!("{} item(s)", children.len())),
        kind,
        tags: None,
        deprecated: None,
        range,
        selection_range,
        children: Some(children),
    }
}

fn element_to_document_symbol(elem: &Element, lines: &[&str]) -> DocumentSymbol {
    let block_range = find_block_range(lines, elem.span);
    let selection_range = span_to_word_range(lines, elem.span, elem.name.chars().count());
    let range = ensure_range_contains(block_range, selection_range);

    let id_val = elem.properties.iter().find_map(|p| match p.as_named() {
        Some(("id", _, PropertyValue::String(s))) => Some(s.as_str()),
        _ => None,
    });
    let title_or_text = elem.properties.iter().find_map(|p| match p.as_named() {
        Some(("title" | "text" | "label", _, PropertyValue::String(s))) => Some(s.as_str()),
        _ => None,
    });

    let display_name = match id_val {
        Some(id) => format!("{} #{id}", elem.name),
        None => elem.name.clone(),
    };

    let children: Vec<DocumentSymbol> = elem
        .children
        .iter()
        .filter_map(|child| node_to_document_symbol(child, lines))
        .collect();

    #[allow(deprecated)]
    DocumentSymbol {
        name: display_name,
        detail: title_or_text.map(String::from),
        kind: SymbolKind::OBJECT,
        tags: None,
        deprecated: None,
        range,
        selection_range,
        children: if children.is_empty() {
            None
        } else {
            Some(children)
        },
    }
}

fn node_to_document_symbol(node: &Node, lines: &[&str]) -> Option<DocumentSymbol> {
    match node {
        Node::Element(el) => Some(element_to_document_symbol(el, lines)),
        Node::If(dir) => {
            let block_range = find_block_range(lines, dir.span);
            let sel = span_to_word_range(lines, dir.span, 3); // "@if"
            let mut children: Vec<DocumentSymbol> = dir
                .then_branch
                .iter()
                .filter_map(|n| node_to_document_symbol(n, lines))
                .collect();
            for branch in &dir.else_if_branches {
                let b_range = find_block_range(lines, branch.span);
                let b_sel = span_to_word_range(lines, branch.span, 8);
                let b_children: Vec<DocumentSymbol> = branch
                    .body
                    .iter()
                    .filter_map(|n| node_to_document_symbol(n, lines))
                    .collect();
                #[allow(deprecated)]
                children.push(DocumentSymbol {
                    name: format!("@else if ({})", branch.condition.source),
                    detail: None,
                    kind: SymbolKind::NAMESPACE,
                    tags: None,
                    deprecated: None,
                    range: ensure_range_contains(b_range, b_sel),
                    selection_range: b_sel,
                    children: if b_children.is_empty() {
                        None
                    } else {
                        Some(b_children)
                    },
                });
            }
            if let Some(else_nodes) = &dir.else_branch {
                let e_children: Vec<DocumentSymbol> = else_nodes
                    .iter()
                    .filter_map(|n| node_to_document_symbol(n, lines))
                    .collect();
                if !e_children.is_empty() {
                    let e_start = e_children
                        .first()
                        .map(|c| c.range.start)
                        .unwrap_or(block_range.end);
                    let e_end = e_children
                        .last()
                        .map(|c| c.range.end)
                        .unwrap_or(block_range.end);
                    #[allow(deprecated)]
                    children.push(DocumentSymbol {
                        name: "@else".to_string(),
                        detail: None,
                        kind: SymbolKind::NAMESPACE,
                        tags: None,
                        deprecated: None,
                        range: Range::new(e_start, e_end),
                        selection_range: Range::new(e_start, e_start),
                        children: Some(e_children),
                    });
                }
            }
            let full_end =
                children
                    .iter()
                    .map(|c| c.range.end)
                    .fold(block_range.end, |acc, pos| {
                        if (pos.line, pos.character) > (acc.line, acc.character) {
                            pos
                        } else {
                            acc
                        }
                    });
            let range = ensure_range_contains(Range::new(block_range.start, full_end), sel);
            #[allow(deprecated)]
            Some(DocumentSymbol {
                name: format!("@if ({})", dir.condition.source),
                detail: None,
                kind: SymbolKind::NAMESPACE,
                tags: None,
                deprecated: None,
                range,
                selection_range: sel,
                children: if children.is_empty() {
                    None
                } else {
                    Some(children)
                },
            })
        }
        Node::For(dir) => {
            let block_range = find_block_range(lines, dir.span);
            let sel = span_to_word_range(lines, dir.span, 4); // "@for"
            let children: Vec<DocumentSymbol> = dir
                .body
                .iter()
                .filter_map(|n| node_to_document_symbol(n, lines))
                .collect();
            #[allow(deprecated)]
            Some(DocumentSymbol {
                name: format!("@for ({} in {})", dir.item, dir.iterable.source),
                detail: None,
                kind: SymbolKind::NAMESPACE,
                tags: None,
                deprecated: None,
                range: ensure_range_contains(block_range, sel),
                selection_range: sel,
                children: if children.is_empty() {
                    None
                } else {
                    Some(children)
                },
            })
        }
        Node::When(dir) => {
            let block_range = find_block_range(lines, dir.span);
            let sel = span_to_word_range(lines, dir.span, 5); // "@when"
            let children: Vec<DocumentSymbol> = dir
                .arms
                .iter()
                .filter_map(|arm| node_to_document_symbol(&arm.body, lines))
                .collect();
            #[allow(deprecated)]
            Some(DocumentSymbol {
                name: format!("@when ({})", dir.subject.source),
                detail: None,
                kind: SymbolKind::NAMESPACE,
                tags: None,
                deprecated: None,
                range: ensure_range_contains(block_range, sel),
                selection_range: sel,
                children: if children.is_empty() {
                    None
                } else {
                    Some(children)
                },
            })
        }
        Node::Slot(dir) => {
            let block_range = find_block_range(lines, dir.span);
            let sel = span_to_word_range(lines, dir.span, 5); // "@slot"
            let children: Vec<DocumentSymbol> = dir
                .children
                .iter()
                .filter_map(|n| node_to_document_symbol(n, lines))
                .collect();
            let name = match &dir.name {
                Some(n) => format!("@slot({n})"),
                None => "@slot".to_string(),
            };
            #[allow(deprecated)]
            Some(DocumentSymbol {
                name,
                detail: None,
                kind: SymbolKind::INTERFACE,
                tags: None,
                deprecated: None,
                range: ensure_range_contains(block_range, sel),
                selection_range: sel,
                children: if children.is_empty() {
                    None
                } else {
                    Some(children)
                },
            })
        }
        Node::Fragment(dir) => {
            let block_range = find_block_range(lines, dir.span);
            let sel = span_to_word_range(lines, dir.span, 9); // "@fragment"
            let children: Vec<DocumentSymbol> = dir
                .children
                .iter()
                .filter_map(|n| node_to_document_symbol(n, lines))
                .collect();
            #[allow(deprecated)]
            Some(DocumentSymbol {
                name: "@fragment".to_string(),
                detail: None,
                kind: SymbolKind::NAMESPACE,
                tags: None,
                deprecated: None,
                range: ensure_range_contains(block_range, sel),
                selection_range: sel,
                children: if children.is_empty() {
                    None
                } else {
                    Some(children)
                },
            })
        }
        Node::Expr(_) => None,
    }
}

// =============================================================================
// Go-to-Definition (`get_definition`)
// =============================================================================

/// Resolve go-to-definition for `.liui` component usages (same-file or
/// imported `.liui` files), `props.x` / `state.x` / `computed.x` members,
/// component methods, and `const`s.
pub fn get_definition(uri: &Url, content: &str, position: Position) -> Option<Location> {
    let lines = split_lines(content);
    let line_idx = position.line as usize;
    let line = *lines.get(line_idx)?;
    let byte_col = utils::utf16_col_to_byte_offset(line, position.character as usize);

    let (token, token_start_byte, _) = token_at_byte_offset(line, byte_col)?;
    if token.starts_with('@') || utils::is_in_string_or_comment(line, token_start_byte) {
        return None;
    }

    let ctx = scan_context_at(content, position);
    let parsed = parse_best_effort(content, Some(line_idx));
    let imports = parsed
        .as_ref()
        .map(|f| f.imports.clone())
        .unwrap_or_else(|| scan_imports_fallback(content));
    let imported = collect_imported_symbols(uri, &imports);

    // 1. `props.foo` / `state.bar` / `computed.baz` -> jump to declaration inside enclosing component.
    if let Some((qualifier, _)) = qualifier_before_token(line, token_start_byte) {
        if let Some(comp) = find_enclosing_component(&lines, parsed.as_ref(), position, &ctx) {
            if let Some(span) = match qualifier {
                "props" => comp
                    .props
                    .iter()
                    .find(|p| p.name == token)
                    .map(|p| (p.span, p.name.chars().count())),
                "state" => comp
                    .state
                    .iter()
                    .find(|s| s.name == token)
                    .map(|s| (s.span, s.name.chars().count())),
                "computed" => comp
                    .computed
                    .iter()
                    .find(|c| c.name == token)
                    .map(|c| (c.span, c.name.chars().count())),
                _ => None,
            } {
                return Some(Location {
                    uri: uri.clone(),
                    range: span_to_word_range(&lines, span.0, span.1),
                });
            }
        }
    }

    // 2. Local `component` declaration in the same file.
    if let Some(comp) = parsed
        .as_ref()
        .and_then(|f| f.components.iter().find(|c| c.name == token))
    {
        return Some(Location {
            uri: uri.clone(),
            range: find_name_range_on_line(&lines, comp.span, &comp.name),
        });
    }

    // 3. Imported `.liui` `component` declaration on disk (supports aliases & import items).
    if let Some(ic) = imported
        .components
        .iter()
        .find(|ic| ic.local_name == token || ic.original_name == token)
    {
        let target_lines = split_lines(&ic.target_source);
        return Some(Location {
            uri: ic.target_uri.clone(),
            range: find_name_range_on_line(&target_lines, ic.component.span, &ic.component.name),
        });
    }

    // 4. Method inside enclosing `component`.
    if let Some(comp) = find_enclosing_component(&lines, parsed.as_ref(), position, &ctx) {
        if let Some(method) = comp.methods.iter().find(|m| m.name == token) {
            return Some(Location {
                uri: uri.clone(),
                range: find_name_range_on_line(&lines, method.span, &method.name),
            });
        }
    }

    // 5. Local `const` declaration.
    if let Some(decl) = parsed
        .as_ref()
        .and_then(|f| f.consts.iter().find(|c| c.name == token))
    {
        return Some(Location {
            uri: uri.clone(),
            range: find_name_range_on_line(&lines, decl.span, &decl.name),
        });
    }

    // 6. Imported `.liui` `const` declaration on disk.
    if let Some(ic) = imported.consts.iter().find(|c| c.local_name == token) {
        let target_lines = split_lines(&ic.target_source);
        return Some(Location {
            uri: ic.target_uri.clone(),
            range: find_name_range_on_line(&target_lines, ic.decl.span, &ic.decl.name),
        });
    }

    // 7. Inline `script { ... }` declarations (`fn`, `class`, `struct`, `let`, `var`, `const`).
    if let Some(file) = &parsed {
        for script in &file.scripts {
            if let Some(loc) = find_script_definition(uri, &lines, script, token) {
                return Some(loc);
            }
        }
    }

    None
}

fn find_script_definition(
    uri: &Url,
    liui_lines: &[&str],
    script: &RawExpr,
    symbol: &str,
) -> Option<Location> {
    let decl_prefixes = [
        "fn ",
        "pub fn ",
        "class ",
        "pub class ",
        "struct ",
        "pub struct ",
        "enum ",
        "pub enum ",
        "let ",
        "var ",
        "pub var ",
        "const ",
        "pub const ",
    ];

    for (offset, src_line) in script.source.lines().enumerate() {
        let trimmed = src_line.trim_start();
        for prefix in decl_prefixes {
            if let Some(rest) = trimmed.strip_prefix(prefix) {
                let ident: String = rest.chars().take_while(|c| is_ident_char(*c)).collect();
                if ident == symbol {
                    let line_idx = (script.span.line + offset).saturating_sub(1);
                    if let Some(&line) = liui_lines.get(line_idx) {
                        if let Some(byte_pos) = find_word_occurrence(line, symbol) {
                            return Some(Location {
                                uri: uri.clone(),
                                range: Range::new(
                                    Position::new(
                                        line_idx as u32,
                                        byte_offset_to_utf16_col(line, byte_pos),
                                    ),
                                    Position::new(
                                        line_idx as u32,
                                        byte_offset_to_utf16_col(line, byte_pos + symbol.len()),
                                    ),
                                ),
                            });
                        }
                    }
                }
            }
        }
    }
    None
}

// =============================================================================
// Document Links (`get_document_links`)
// =============================================================================

/// Produce clickable [`DocumentLink`]s for `import path.to.mod` statements in a
/// `.liui` file, resolving `.liui`, `/mod.liui`, `.li`, `/mod.li`, and `stdlib/`
/// targets.
pub fn get_document_links(uri: &Url, content: &str) -> Vec<DocumentLink> {
    let file_path = uri.to_file_path().ok();
    let base_dir = file_path.as_deref().and_then(Path::parent);
    let stdlib_dir = find_stdlib_dir(base_dir);

    let mut links = Vec::new();
    let mut in_block_comment = false;

    for (line_idx, line) in split_lines(content).into_iter().enumerate() {
        let trimmed = line.trim_start();

        if in_block_comment {
            if trimmed.contains("*/") {
                in_block_comment = false;
            }
            continue;
        }
        if trimmed.starts_with("/*") {
            if !trimmed.contains("*/") {
                in_block_comment = true;
            }
            continue;
        }
        if trimmed.starts_with("//") {
            continue;
        }

        let Some(after_import) = trimmed.strip_prefix("import") else {
            continue;
        };
        if !after_import.starts_with(char::is_whitespace) {
            continue;
        }

        let leading_ws = line.len() - trimmed.len();
        let after_ws_trim = after_import.trim_start();
        let path_start_byte =
            leading_ws + "import".len() + (after_import.len() - after_ws_trim.len());

        // Scan dotted module path (`ident(.ident)*`), stopping before `.{`.
        let mut path_end_byte = path_start_byte;
        let bytes = line.as_bytes();
        let mut cursor = path_start_byte;
        loop {
            let seg_start = cursor;
            while cursor < line.len() {
                let ch = line[cursor..].chars().next().unwrap_or('\0');
                if is_ident_char(ch) {
                    cursor += ch.len_utf8();
                } else {
                    break;
                }
            }
            if cursor == seg_start {
                break;
            }
            path_end_byte = cursor;
            if bytes.get(cursor) == Some(&b'.') && bytes.get(cursor + 1) != Some(&b'{') {
                cursor += 1;
            } else {
                break;
            }
        }

        if path_end_byte <= path_start_byte {
            continue;
        }

        let path_str = &line[path_start_byte..path_end_byte];
        let segments: Vec<&str> = path_str.split('.').collect();

        let Some(resolved) = resolve_any_import_path(base_dir, stdlib_dir.as_deref(), &segments)
        else {
            continue;
        };
        let Ok(target_uri) = Url::from_file_path(&resolved) else {
            continue;
        };

        let line_num = line_idx as u32;
        links.push(DocumentLink {
            range: Range::new(
                Position::new(line_num, byte_offset_to_utf16_col(line, path_start_byte)),
                Position::new(line_num, byte_offset_to_utf16_col(line, path_end_byte)),
            ),
            target: Some(target_uri),
            tooltip: Some(format!("Open {}", resolved.display())),
            data: None,
        });
    }

    links
}

// =============================================================================
// Folding Ranges (`get_folding_ranges`)
// =============================================================================

/// Compute folding ranges for `.liui` files: `component { ... }`,
/// `script { ... }`, element blocks (`Window { ... }`, `VBox { ... }`, etc.),
/// directive blocks, multi-line comments, and consecutive import groups.
pub fn get_folding_ranges(content: &str) -> Vec<FoldingRange> {
    let lines = split_lines(content);
    let mut ranges = Vec::new();

    // 1. Brace-delimited blocks AND multi-line `/* ... */` comments in one
    //    comment/string-aware pass so braces inside comments never corrupt folds.
    let mut brace_stack: Vec<(u32, Option<FoldingRangeKind>)> = Vec::new();
    let mut in_block_comment = false;
    let mut comment_start: u32 = 0;

    for (line_idx, &line) in lines.iter().enumerate() {
        let line_num = line_idx as u32;
        let trimmed = line.trim();
        let kind = classify_fold_kind(trimmed);

        let chars: Vec<char> = line.chars().collect();
        let mut i = 0;
        let mut in_string = false;
        let mut in_char = false;
        let mut escaped = false;

        while i < chars.len() {
            let c = chars[i];
            let next_c = chars.get(i + 1).copied();

            if in_block_comment {
                if c == '*' && next_c == Some('/') {
                    in_block_comment = false;
                    if line_num > comment_start {
                        ranges.push(FoldingRange {
                            start_line: comment_start,
                            start_character: None,
                            end_line: line_num,
                            end_character: None,
                            kind: Some(FoldingRangeKind::Comment),
                            collapsed_text: None,
                        });
                    }
                    i += 2;
                    continue;
                }
                i += 1;
                continue;
            }

            if in_string {
                if escaped {
                    escaped = false;
                } else if c == '\\' {
                    escaped = true;
                } else if c == '"' {
                    in_string = false;
                }
                i += 1;
                continue;
            }

            if in_char {
                if escaped {
                    escaped = false;
                } else if c == '\\' {
                    escaped = true;
                } else if c == '\'' {
                    in_char = false;
                }
                i += 1;
                continue;
            }

            if c == '/' && next_c == Some('/') {
                break;
            }
            if c == '/' && next_c == Some('*') {
                in_block_comment = true;
                comment_start = line_num;
                i += 2;
                continue;
            }
            if c == '"' {
                in_string = true;
                i += 1;
                continue;
            }
            if c == '\'' {
                in_char = true;
                i += 1;
                continue;
            }

            if c == '{' {
                brace_stack.push((line_num, kind.clone()));
            } else if c == '}' {
                if let Some((start_line, block_kind)) = brace_stack.pop() {
                    if line_num > start_line {
                        ranges.push(FoldingRange {
                            start_line,
                            start_character: None,
                            end_line: line_num,
                            end_character: None,
                            kind: block_kind,
                            collapsed_text: None,
                        });
                    }
                }
            }

            i += 1;
        }
    }

    // 2. Consecutive `//` or `///` line comment groups (2+ lines).
    let mut line_comment_start: Option<u32> = None;
    let mut last_line_comment: u32 = 0;
    for (line_idx, &line) in lines.iter().enumerate() {
        let line_num = line_idx as u32;
        if line.trim_start().starts_with("//") {
            if line_comment_start.is_none() {
                line_comment_start = Some(line_num);
            }
            last_line_comment = line_num;
        } else if let Some(start) = line_comment_start.take() {
            if last_line_comment > start {
                ranges.push(FoldingRange {
                    start_line: start,
                    start_character: None,
                    end_line: last_line_comment,
                    end_character: None,
                    kind: Some(FoldingRangeKind::Comment),
                    collapsed_text: None,
                });
            }
        }
    }
    if let Some(start) = line_comment_start {
        if last_line_comment > start {
            ranges.push(FoldingRange {
                start_line: start,
                start_character: None,
                end_line: last_line_comment,
                end_character: None,
                kind: Some(FoldingRangeKind::Comment),
                collapsed_text: None,
            });
        }
    }

    // 3. Consecutive `import` groups (2+ lines).
    let mut import_start: Option<u32> = None;
    let mut last_import: u32 = 0;
    for (line_idx, &line) in lines.iter().enumerate() {
        let line_num = line_idx as u32;
        let trimmed = line.trim();
        if trimmed.starts_with("import ") {
            if import_start.is_none() {
                import_start = Some(line_num);
            }
            last_import = line_num;
        } else if !trimmed.is_empty() {
            if let Some(start) = import_start.take() {
                if last_import > start {
                    ranges.push(FoldingRange {
                        start_line: start,
                        start_character: None,
                        end_line: last_import,
                        end_character: None,
                        kind: Some(FoldingRangeKind::Imports),
                        collapsed_text: None,
                    });
                }
            }
        }
    }
    if let Some(start) = import_start {
        if last_import > start {
            ranges.push(FoldingRange {
                start_line: start,
                start_character: None,
                end_line: last_import,
                end_character: None,
                kind: Some(FoldingRangeKind::Imports),
                collapsed_text: None,
            });
        }
    }

    ranges
}

fn classify_fold_kind(trimmed: &str) -> Option<FoldingRangeKind> {
    if trimmed.starts_with("component ")
        || trimmed.starts_with("script")
        || trimmed.starts_with("props")
        || trimmed.starts_with("state")
        || trimmed.starts_with("computed")
        || trimmed.starts_with("fn ")
        || trimmed.starts_with("pub fn ")
        || trimmed.starts_with("onMount")
        || trimmed.starts_with("onUpdate")
        || trimmed.starts_with("onUnmount")
        || trimmed.starts_with('@')
        || trimmed
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_uppercase())
    {
        Some(FoldingRangeKind::Region)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEMP_COUNTER: AtomicU64 = AtomicU64::new(1);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(prefix: &str) -> Self {
            let id = TEMP_COUNTER.fetch_add(1, Ordering::SeqCst);
            let pid = std::process::id();
            let path = std::env::temp_dir().join(format!("lira_lsp_liui_{prefix}_{pid}_{id}"));
            fs::create_dir_all(&path).expect("create temp dir");
            Self { path }
        }

        fn write(&self, rel: &str, content: &str) -> PathBuf {
            let full = self.path.join(rel);
            if let Some(parent) = full.parent() {
                fs::create_dir_all(parent).expect("create parent dirs");
            }
            fs::write(&full, content).expect("write temp file");
            full
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn hover_text(hover: Option<Hover>) -> String {
        match hover.expect("expected hover").contents {
            HoverContents::Markup(m) => m.value,
            HoverContents::Scalar(MarkedString::String(s)) => s,
            HoverContents::Scalar(MarkedString::LanguageString(ls)) => ls.value,
            HoverContents::Array(items) => items
                .into_iter()
                .map(|m| match m {
                    MarkedString::String(s) => s,
                    MarkedString::LanguageString(ls) => ls.value,
                })
                .collect::<Vec<_>>()
                .join("\n"),
        }
    }

    fn flatten_symbol_names(symbols: &[DocumentSymbol]) -> Vec<String> {
        let mut out = Vec::new();
        for sym in symbols {
            out.push(sym.name.clone());
            if let Some(children) = &sym.children {
                out.extend(flatten_symbol_names(children));
            }
        }
        out
    }

    #[test]
    fn counter_example_produces_zero_diagnostics() {
        let counter_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../examples/counter.liui")
            .canonicalize()
            .expect("examples/counter.liui exists");
        let content = fs::read_to_string(&counter_path).expect("read counter.liui");
        let uri = Url::from_file_path(&counter_path).expect("valid file url");

        let diags = check_liui_document(&uri, &content);
        assert!(
            diags.is_empty(),
            "examples/counter.liui should have 0 diagnostics, got: {diags:#?}"
        );
    }

    #[test]
    fn parse_error_emits_exact_span_lira_ui_diagnostic() {
        let uri = Url::parse("file:///broken.liui").unwrap();
        let src = "Window {\n    title: \"ok\"\n    VBox {\n        Label { text: }\n    }\n}\n";
        let diags = check_liui_document(&uri, src);

        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].source.as_deref(), Some("lira-ui"));
        assert_eq!(diags[0].severity, Some(DiagnosticSeverity::ERROR));
        assert_eq!(diags[0].range.start.line, 3);
    }

    #[test]
    fn missing_imported_symbol_emits_lira_ui_diagnostic() {
        let tmp = TempDir::new("missing_sym");
        tmp.write(
            "components/card.liui",
            "component UserCard {\n    props {\n        name: string\n    }\n    Label { text: ${props.name} }\n}\n",
        );
        let app_src = "import components.card.{MissingWidget}\n\nWindow {\n    title: \"App\"\n    VBox {}\n}\n";
        let app_path = tmp.write("app.liui", app_src);
        let uri = Url::from_file_path(&app_path).unwrap();

        let diags = check_liui_document(&uri, app_src);
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].source.as_deref(), Some("lira-ui"));
        assert_eq!(diags[0].range.start.line, 0);
        assert!(
            diags[0].message.contains("MissingWidget"),
            "unexpected message: {}",
            diags[0].message
        );
    }

    #[test]
    fn embedded_lira_type_error_inside_interpolation_maps_to_liui_line() {
        let tmp = TempDir::new("type_err");
        let src = "\
Window {
    title: \"Demo\"
    VBox {
        Label {
            text: ${undefined_counter + 1}
        }
    }
}
";
        let path = tmp.write("app.liui", src);
        let uri = Url::from_file_path(&path).unwrap();

        let diags = check_liui_document(&uri, src);
        assert!(
            !diags.is_empty(),
            "expected diagnostic for undefined variable inside interpolation"
        );
        assert_eq!(diags[0].source.as_deref(), Some("lira"));
        assert_eq!(diags[0].range.start.line, 4);
        assert!(
            diags[0].message.contains("undefined_counter"),
            "unexpected message: {}",
            diags[0].message
        );
    }

    #[test]
    fn context_aware_completions_in_button_window_directive_and_interpolation() {
        let uri = Url::parse("file:///comp_test.liui").unwrap();

        // Inside Button
        let button_src =
            "Window {\n    VBox {\n        Button {\n            \n        }\n    }\n}\n";
        let items = get_completions(&uri, button_src, Position::new(3, 12));
        let labels: Vec<&str> = items.iter().map(|i| i.label.as_str()).collect();
        for expected in ["text", "onClick", "primary", "VBox", "Label", "@if", "@for"] {
            assert!(
                labels.contains(&expected),
                "expected '{expected}' in Button completions, got: {labels:?}"
            );
        }

        // Inside Window
        let window_src = "Window {\n    \n}\n";
        let win_items = get_completions(&uri, window_src, Position::new(1, 4));
        let win_labels: Vec<&str> = win_items.iter().map(|i| i.label.as_str()).collect();
        for expected in [
            "title", "width", "height", "onClose", "onResize", "VBox", "Button",
        ] {
            assert!(
                win_labels.contains(&expected),
                "expected '{expected}' in Window completions, got: {win_labels:?}"
            );
        }

        // After `@` trigger
        let at_src = "Window {\n    VBox {\n        @\n    }\n}\n";
        let at_items = get_completions(&uri, at_src, Position::new(2, 9));
        let at_labels: Vec<&str> = at_items.iter().map(|i| i.label.as_str()).collect();
        for expected in [
            "@if",
            "@else",
            "@for",
            "@when",
            "@slot",
            "@fragment",
            "@enter",
            "@exit",
        ] {
            assert!(
                at_labels.contains(&expected),
                "expected '{expected}' after '@', got: {at_labels:?}"
            );
        }

        // Inside component body
        let comp_body_src = "component Counter {\n    \n}\n";
        let comp_items = get_completions(&uri, comp_body_src, Position::new(1, 4));
        let comp_labels: Vec<&str> = comp_items.iter().map(|i| i.label.as_str()).collect();
        for expected in [
            "props",
            "state",
            "computed",
            "fn",
            "onMount",
            "onUpdate",
            "onUnmount",
        ] {
            assert!(
                comp_labels.contains(&expected),
                "expected '{expected}' inside component body, got: {comp_labels:?}"
            );
        }

        // Inside `${...}` in a component
        let interp_src = "\
const APP_TITLE = \"Lira\"

component Counter {
    props {
        title: string = \"Hi\"
    }
    state {
        count: int = 0
    }
    computed {
        doubled: int = state.count * 2
    }
    Label {
        text: ${}
    }
}
";
        let interp_items = get_completions(&uri, interp_src, Position::new(13, 16));
        let interp_labels: Vec<&str> = interp_items.iter().map(|i| i.label.as_str()).collect();
        for expected in [
            "props.title",
            "state.count",
            "computed.doubled",
            "APP_TITLE",
            "if",
            "println",
        ] {
            assert!(
                interp_labels.contains(&expected),
                "expected '{expected}' inside ${{...}}, got: {interp_labels:?}"
            );
        }

        // After `props.` inside `${...}`
        let dot_src = interp_src.replace("text: ${}", "text: ${props.}");
        let dot_items = get_completions(&uri, &dot_src, Position::new(13, 22));
        let dot_labels: Vec<&str> = dot_items.iter().map(|i| i.label.as_str()).collect();
        assert_eq!(dot_labels, vec!["title"]);
    }

    #[test]
    fn hover_on_widget_directive_component_and_members() {
        let uri = Url::parse("file:///hover.liui").unwrap();
        let src = "\
/// Displays a user profile summary.
component UserCard {
    props {
        name: string = \"Anonymous\"
    }
    state {
        likes: int = 0
    }
    computed {
        summary: string = props.name
    }
    VBox {
        @if (state.likes > 0) {
            Label { text: ${props.name} }
        }
        Button {
            text: \"Like\"
        }
    }
}

Window {
    UserCard { name: \"Ada\" }
}
";
        // Built-in widget hover (`Button`)
        let btn_hover = hover_text(get_hover(&uri, src, Position::new(15, 10)));
        assert!(btn_hover.contains("Button"));
        assert!(btn_hover.contains("onClick"));
        assert!(btn_hover.contains("primary"));

        // Directive hover (`@if`)
        let dir_hover = hover_text(get_hover(&uri, src, Position::new(12, 9)));
        assert!(dir_hover.contains("@if"));
        assert!(dir_hover.contains("Conditionally"));

        // User-defined component hover (`UserCard` usage on line 22)
        let comp_hover = hover_text(get_hover(&uri, src, Position::new(22, 6)));
        assert!(comp_hover.contains("component UserCard"));
        assert!(comp_hover.contains("Displays a user profile summary."));
        assert!(comp_hover.contains("name: string = \"Anonymous\""));
        assert!(comp_hover.contains("likes: int = 0"));
        assert!(comp_hover.contains("summary: string"));

        // `props.name` hover (line 13, cursor on `name`)
        let prop_hover = hover_text(get_hover(&uri, src, Position::new(13, 35)));
        assert!(prop_hover.contains("props.name: string = \"Anonymous\""));

        // `state.likes` hover (line 12, cursor on `likes`)
        let state_hover = hover_text(get_hover(&uri, src, Position::new(12, 20)));
        assert!(state_hover.contains("state.likes: int = 0"));
    }

    #[test]
    fn multi_file_import_hover_definition_and_document_links() {
        let tmp = TempDir::new("multi_file");
        let card_src = "\
/// Reusable profile card.
component UserCard {
    props {
        username: string
    }
    Label { text: ${props.username} }
}
";
        let card_path = tmp.write("components/user_card.liui", card_src);
        let theme_path = tmp.write("theme/mod.liui", "export const PRIMARY = \"#2563eb\"\n");
        let state_path = tmp.write("app_state.li", "let count = 0\n");
        let sub_li_path = tmp.write("helpers/mod.li", "fn ok() -> int { return 1 }\n");

        let app_src = "\
import components.user_card.{UserCard}
import theme
import app_state
import helpers
import std.reactive

Window {
    title: \"Multi\"
    VBox {
        UserCard { username: \"Ada\" }
    }
}
";
        let app_path = tmp.write("app.liui", app_src);
        let app_uri = Url::from_file_path(&app_path).unwrap();

        // 1. Cross-file hover on `UserCard`
        let h = hover_text(get_hover(&app_uri, app_src, Position::new(9, 10)));
        assert!(h.contains("component UserCard"));
        assert!(h.contains("Reusable profile card."));
        assert!(h.contains("username: string"));

        // 2. Cross-file go-to-definition from `UserCard` usage -> `components/user_card.liui`
        let loc =
            get_definition(&app_uri, app_src, Position::new(9, 10)).expect("cross-file definition");
        assert_eq!(loc.uri, Url::from_file_path(&card_path).unwrap());
        assert_eq!(loc.range.start.line, 1);

        // 3. Document links for `.liui`, `mod.liui`, `.li`, `mod.li`, and `std.*`
        let links = get_document_links(&app_uri, app_src);
        assert_eq!(links.len(), 5, "expected 5 resolved links, got: {links:#?}");
        assert_eq!(
            links[0].target,
            Some(Url::from_file_path(&card_path).unwrap())
        );
        assert_eq!(
            links[1].target,
            Some(Url::from_file_path(&theme_path).unwrap())
        );
        assert_eq!(
            links[2].target,
            Some(Url::from_file_path(&state_path).unwrap())
        );
        assert_eq!(
            links[3].target,
            Some(Url::from_file_path(&sub_li_path).unwrap())
        );
        assert!(
            links[4]
                .target
                .as_ref()
                .expect("stdlib link")
                .path()
                .ends_with("stdlib/reactive.li"),
            "unexpected stdlib target: {:?}",
            links[4].target
        );

        // 4. Imported component appears in completions inside `VBox`
        let comp_src = app_src.replace("UserCard { username: \"Ada\" }", "User");
        let items = get_completions(&app_uri, &comp_src, Position::new(9, 12));
        assert!(items.iter().any(|i| i.label == "UserCard"));
    }

    #[test]
    fn definition_jumps_to_props_state_and_computed_declarations() {
        let uri = Url::parse("file:///def.liui").unwrap();
        let src = "\
component Counter {
    props {
        step: int = 1
    }
    state {
        count: int = 0
    }
    computed {
        doubled: int = state.count * 2
    }
    Label {
        text: ${props.step + state.count + computed.doubled}
    }
}
";
        // `props.step` -> line 2
        let prop_loc = get_definition(&uri, src, Position::new(11, 24)).expect("props.step def");
        assert_eq!(prop_loc.range.start.line, 2);

        // `state.count` -> line 5
        let state_loc = get_definition(&uri, src, Position::new(11, 36)).expect("state.count def");
        assert_eq!(state_loc.range.start.line, 5);

        // `computed.doubled` -> line 8
        let comp_loc =
            get_definition(&uri, src, Position::new(11, 53)).expect("computed.doubled def");
        assert_eq!(comp_loc.range.start.line, 8);
    }

    #[test]
    fn hierarchical_document_symbols_for_counter_and_component() {
        let counter_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../examples/counter.liui")
            .canonicalize()
            .unwrap();
        let counter_src = fs::read_to_string(&counter_path).unwrap();
        let syms = get_document_symbols(&counter_src);
        assert_eq!(syms.len(), 1);
        assert_eq!(syms[0].name, "Window");
        let flat = flatten_symbol_names(&syms);
        for expected in [
            "Window",
            "VBox #root",
            "Label #count_label",
            "HBox #controls",
            "Button #dec_btn",
            "Button #reset_btn",
            "Button #inc_btn",
        ] {
            assert!(
                flat.iter().any(|n| n == expected),
                "expected symbol '{expected}', got: {flat:?}"
            );
        }

        let comp_src = "\
component PanelBox {
    props {
        heading: string
    }
    state {
        expanded: bool = true
    }
    computed {
        label: string = props.heading
    }
    fn toggle() {
        state.expanded = !state.expanded
    }
    onMount {
        println(\"mounted\")
    }
    VBox {
        id: \"body\"
        Label { text: ${computed.label} }
    }
}
";
        let comp_syms = get_document_symbols(comp_src);
        assert_eq!(comp_syms.len(), 1);
        assert_eq!(comp_syms[0].name, "PanelBox");
        let child_names: Vec<&str> = comp_syms[0]
            .children
            .as_ref()
            .expect("component children")
            .iter()
            .map(|c| c.name.as_str())
            .collect();
        for expected in [
            "props",
            "state",
            "computed",
            "toggle",
            "onMount",
            "VBox #body",
        ] {
            assert!(
                child_names.contains(&expected),
                "expected '{expected}' in component children, got: {child_names:?}"
            );
        }
    }

    #[test]
    fn folding_ranges_and_utf8_emoji_safety() {
        let src = "\
/*
 * Multi-line header comment with emoji 🚀🎉
 * containing { ignored braces }
 */
import std.reactive
import gui.widgets

script {
    let greeting = \"Hello 🌍✨\"
}

component EmojiCard {
    props {
        title: string = \"🎉 Party\"
    }
    VBox {
        Label {
            text: ${\"🚀 \" + props.title}
        }
    }
}
";
        let folds = get_folding_ranges(src);
        assert!(
            folds
                .iter()
                .any(|f| f.kind == Some(FoldingRangeKind::Comment)
                    && f.start_line == 0
                    && f.end_line == 3),
            "expected multi-line comment fold, got: {folds:#?}"
        );
        assert!(
            folds
                .iter()
                .any(|f| f.kind == Some(FoldingRangeKind::Imports)
                    && f.start_line == 4
                    && f.end_line == 5),
            "expected import group fold, got: {folds:#?}"
        );
        assert!(
            folds.iter().any(|f| f.start_line == 7 && f.end_line == 9),
            "expected script block fold, got: {folds:#?}"
        );
        assert!(
            folds.iter().any(|f| f.start_line == 11 && f.end_line == 20),
            "expected component block fold, got: {folds:#?}"
        );
        assert!(
            folds.iter().any(|f| f.start_line == 15 && f.end_line == 19),
            "expected VBox element fold, got: {folds:#?}"
        );

        // Exercise every LSP operation at emoji / surrogate-pair / out-of-bounds positions (zero panics!)
        let uri = Url::parse("file:///emoji.liui").unwrap();
        for line in 0..=25 {
            for col in [0, 1, 5, 10, 15, 20, 25, 30, 50, 999] {
                let pos = Position::new(line, col);
                let _ = get_completions(&uri, src, pos);
                let _ = get_hover(&uri, src, pos);
                let _ = get_definition(&uri, src, pos);
            }
        }
        let _ = get_document_symbols(src);
        let _ = get_document_links(&uri, src);
        let _ = check_liui_document(&uri, src);

        // Verify exact UTF-16 column math after multi-byte emojis (`🚀 ` is 3 UTF-16 code units).
        // Line 17: `            text: ${"🚀 " + props.title}`
        let line17 = split_lines(src)[17];
        let title_byte = line17.find("title").expect("title on line 17");
        let title_u16 = byte_offset_to_utf16_col(line17, title_byte);
        let h = hover_text(get_hover(&uri, src, Position::new(17, title_u16)));
        assert!(h.contains("props.title: string = \"🎉 Party\""));
        let def = get_definition(&uri, src, Position::new(17, title_u16))
            .expect("definition after emoji");
        assert_eq!(def.range.start.line, 13);

        // Negative check: hovering a widget name inside a string literal must return None.
        let str_src = "Window {\n    Label { text: \"Button\" }\n}\n";
        let btn_in_str = "    Label { text: \"Button\" }".find("Button").unwrap() as u32;
        assert!(get_hover(&uri, str_src, Position::new(1, btn_in_str)).is_none());
    }

    #[test]
    fn aliased_component_import_hover_definition_and_type_mismatch_diag() {
        let tmp = TempDir::new("alias_and_mismatch");
        let card_path = tmp.write(
            "ui/card.liui",
            "/// Profile badge.\ncomponent UserCard {\n    props { name: string }\n    Label { text: ${props.name} }\n}\n",
        );

        let app_src = "\
import ui.card.{UserCard as ProfileCard}

Window {
    width: ${\"not_an_int\"}
    VBox {
        ProfileCard { name: \"Ada\" }
    }
}
";
        let app_path = tmp.write("app.liui", app_src);
        let app_uri = Url::from_file_path(&app_path).unwrap();

        // Embedded type mismatch (`string` where `int` expected for `Window.width`) maps to line 3.
        let diags = check_liui_document(&app_uri, app_src);
        assert!(!diags.is_empty(), "expected type mismatch diagnostic");
        assert_eq!(diags[0].source.as_deref(), Some("lira"));
        assert_eq!(diags[0].range.start.line, 3);

        // Hover and cross-file go-to-definition work through the alias `ProfileCard`.
        let h = hover_text(get_hover(&app_uri, app_src, Position::new(5, 10)));
        assert!(h.contains("component UserCard"));
        assert!(h.contains("Profile badge."));

        let def = get_definition(&app_uri, app_src, Position::new(5, 10))
            .expect("aliased cross-file definition");
        assert_eq!(def.uri, Url::from_file_path(&card_path).unwrap());
        assert_eq!(def.range.start.line, 1);
    }
}

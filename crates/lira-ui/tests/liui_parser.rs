//! Comprehensive positive, negative, edge-case, and spec-conformance tests
//! for the `lira-ui` `.liui` lexer, AST, and parser.

use lira_ui::{
    parse, AnimationKind, BindingModifier, LifecycleKind, Node, ObjectEntry, PropertyKind,
    PropertyValue, RawExpr, Span, SpreadExpr,
};

#[test]
fn parses_counter_app_from_spec() {
    let source = r#"
// ui/counter.liui
import counter_state.{state}

Window {
    title: "Counter"
    width: 300
    height: 200

    VBox {
        spacing: 16
        padding: 24
        align: "center"

        Label {
            text: ${"Count: " + state.count}
            style: {
                fontSize: 24
                fontWeight: "bold"
            }
        }

        HBox {
            spacing: 8

            Button {
                text: "-"
                onClick: || state.count -= 1
            }

            Button {
                text: "+"
                primary: true
                onClick: || state.count += 1
            }
        }
    }
}
"#;

    let file = parse(source).expect("counter app should parse");
    assert_eq!(file.imports.len(), 1);
    assert_eq!(file.imports[0].path, vec!["counter_state"]);
    let items = file.imports[0].items.as_ref().expect("named import items");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].name, "state");
    assert_eq!(items[0].alias, None);
    assert_eq!(file.imports[0].span, Span::new(3, 1));

    let root = file.root.expect("root Window element");
    assert_eq!(root.name, "Window");
    assert_eq!(root.span, Span::new(5, 1));
    assert_eq!(root.properties.len(), 3);
    assert_eq!(
        root.properties[0].as_named(),
        Some(("title", &[][..], &PropertyValue::String("Counter".into())))
    );
    assert_eq!(
        root.properties[1].as_named(),
        Some(("width", &[][..], &PropertyValue::Int(300)))
    );
    assert_eq!(
        root.properties[2].as_named(),
        Some(("height", &[][..], &PropertyValue::Int(200)))
    );

    assert_eq!(root.children.len(), 1);
    let Node::Element(vbox) = &root.children[0] else {
        panic!("expected VBox child");
    };
    assert_eq!(vbox.name, "VBox");
    assert_eq!(vbox.children.len(), 2);

    let Node::Element(label) = &vbox.children[0] else {
        panic!("expected Label child");
    };
    assert_eq!(label.name, "Label");
    assert_eq!(
        label.properties[0].as_named(),
        Some((
            "text",
            &[][..],
            &PropertyValue::Binding(RawExpr::new("\"Count: \" + state.count", Span::new(16, 21)))
        ))
    );

    let Node::Element(hbox) = &vbox.children[1] else {
        panic!("expected HBox child");
    };
    assert_eq!(hbox.children.len(), 2);

    let Node::Element(dec_btn) = &hbox.children[0] else {
        panic!("expected decrement Button");
    };
    assert_eq!(
        dec_btn.properties[1].as_named(),
        Some((
            "onClick",
            &[][..],
            &PropertyValue::Lambda(RawExpr::new("|| state.count -= 1", Span::new(28, 26)))
        ))
    );

    let Node::Element(inc_btn) = &hbox.children[1] else {
        panic!("expected increment Button");
    };
    assert_eq!(
        inc_btn.properties[1].as_named(),
        Some(("primary", &[][..], &PropertyValue::Bool(true)))
    );
    assert_eq!(
        inc_btn.properties[2].as_named(),
        Some((
            "onClick",
            &[][..],
            &PropertyValue::Lambda(RawExpr::new("|| state.count += 1", Span::new(34, 26)))
        ))
    );
}

#[test]
fn parses_imports_with_aliases_and_contextual_paths() {
    let source = r#"
import my_module
import state.{counter as myCounter, increment,}
import components.buttons.{Button as PrimaryButton, IconButton}
import gui.widgets.{VBox, HBox, Label}
"#;

    let file = parse(source).expect("imports should parse");
    assert!(file.root.is_none());
    assert_eq!(file.imports.len(), 4);

    assert_eq!(file.imports[0].path, vec!["my_module"]);
    assert!(file.imports[0].items.is_none());

    assert_eq!(file.imports[1].path, vec!["state"]);
    let state_items = file.imports[1].items.as_ref().unwrap();
    assert_eq!(state_items.len(), 2);
    assert_eq!(state_items[0].name, "counter");
    assert_eq!(state_items[0].alias.as_deref(), Some("myCounter"));
    assert_eq!(state_items[1].name, "increment");
    assert_eq!(state_items[1].alias, None);

    assert_eq!(file.imports[2].path, vec!["components", "buttons"]);
    let btn_items = file.imports[2].items.as_ref().unwrap();
    assert_eq!(btn_items[0].name, "Button");
    assert_eq!(btn_items[0].alias.as_deref(), Some("PrimaryButton"));
    assert_eq!(btn_items[1].name, "IconButton");
    assert_eq!(btn_items[1].alias, None);

    assert_eq!(file.imports[3].path, vec!["gui", "widgets"]);
    assert_eq!(file.imports[3].items.as_ref().unwrap().len(), 3);
}

#[test]
fn parses_nested_objects_arrays_spreads_numbers_and_multiline_strings() {
    let source = r##"
/// App theme definitions
export const theme = {
    primary: "#007AFF"
    spacing: { sm: 8, md: 16 }
}

const baseStyle = { opacity: 0.95, offset: -12, minInt: -9223372036854775808, nothing: null }

VBox {
    ...buttonProps
    style: {
        ...baseStyle
        ...${if state.isHighlighted { highlightStyle } else { {} }}
        padding: { top: 4, bottom: 4, left: 8, right: 8 }
        "custom-key": -0.5
    }
    options: [
        { value: "a", label: "Option A" }
        { value: "b", label: "Option B" }
    ]
    children: [
        Label {
            content: """
                Hello
                World\u{21}
            """
        }
        Canvas {
            component: ChartComponent {
                data: ${state.chartData}
            }
        }
    ]
}
"##;

    let file = parse(source).expect("complex values should parse");
    assert_eq!(file.consts.len(), 2);
    assert!(file.consts[0].exported);
    assert_eq!(file.consts[0].doc.as_deref(), Some("App theme definitions"));
    assert!(!file.consts[1].exported);

    if let PropertyValue::Object(entries) = &file.consts[1].value {
        assert_eq!(entries.len(), 4);
        assert!(matches!(
            &entries[1],
            ObjectEntry::Pair { key, value: PropertyValue::Int(-12), .. } if key == "offset"
        ));
        assert!(matches!(
            &entries[2],
            ObjectEntry::Pair { key, value: PropertyValue::Int(i64::MIN), .. } if key == "minInt"
        ));
        assert!(matches!(
            &entries[3],
            ObjectEntry::Pair { key, value: PropertyValue::Null, .. } if key == "nothing"
        ));
    } else {
        panic!("expected const baseStyle object");
    }

    let root = file.root.expect("root VBox");
    assert_eq!(root.properties.len(), 4);
    assert!(root.properties[0].is_spread());
    assert_eq!(
        root.properties[0].kind,
        PropertyKind::Spread(SpreadExpr::Reference(RawExpr::new(
            "buttonProps",
            Span::new(11, 8)
        )))
    );

    let (_, _, PropertyValue::Object(style_entries)) =
        root.properties[1].as_named().expect("style prop")
    else {
        panic!("expected style object");
    };
    assert_eq!(style_entries.len(), 4);
    assert!(matches!(
        &style_entries[0],
        ObjectEntry::Spread { spread: SpreadExpr::Reference(r), .. } if r.source == "baseStyle"
    ));
    assert!(matches!(
        &style_entries[1],
        ObjectEntry::Spread { spread: SpreadExpr::Binding(b), .. }
            if b.source == "if state.isHighlighted { highlightStyle } else { {} }"
    ));
    assert!(matches!(
        &style_entries[3],
        ObjectEntry::Pair { key, value: PropertyValue::Float(v), .. }
            if key == "custom-key" && (*v - -0.5).abs() < f64::EPSILON
    ));

    let (_, _, PropertyValue::Array(children_arr)) =
        root.properties[3].as_named().expect("children prop")
    else {
        panic!("expected children array");
    };
    assert_eq!(children_arr.len(), 2);
    let PropertyValue::Element(label) = &children_arr[0] else {
        panic!("expected Label element in children array");
    };
    assert_eq!(
        label.properties[0].as_named(),
        Some((
            "content",
            &[][..],
            &PropertyValue::String("Hello\nWorld!".into())
        ))
    );

    let PropertyValue::Element(canvas) = &children_arr[1] else {
        panic!("expected Canvas element in children array");
    };
    assert!(matches!(
        canvas.properties[0].as_named(),
        Some(("component", &[], PropertyValue::Element(chart))) if chart.name == "ChartComponent"
    ));
}

#[test]
fn parses_complex_nested_one_way_bindings() {
    let source = r#"
VBox {
    Label {
        text: ${"${index + 1}. ${item.name}"}
    }
    Label {
        text: ${"scale(${if state.isPressed { 0.95 } else { 1.0 }})"}
    }
    Label {
        text: ${"nested: ${if ok { "yes" } else { "no" }}"}
    }
    Label {
        text: ${
            // Leading comment and char literal containing closing brace
            if ch == '}' { state.items.filter(|i| i.active).len() } else { 0 }
        }
    }
}
"#;

    let file = parse(source).expect("complex bindings should parse");
    let root = file.root.unwrap();
    assert_eq!(root.children.len(), 4);

    let expected = [
        "\"${index + 1}. ${item.name}\"",
        "\"scale(${if state.isPressed { 0.95 } else { 1.0 }})\"",
        "\"nested: ${if ok { \"yes\" } else { \"no\" }}\"",
        "// Leading comment and char literal containing closing brace\n            if ch == '}' { state.items.filter(|i| i.active).len() } else { 0 }",
    ];

    for (idx, exp) in expected.iter().enumerate() {
        let Node::Element(el) = &root.children[idx] else {
            panic!("expected element {idx}");
        };
        let (_, _, PropertyValue::Binding(raw)) = el.properties[0].as_named().unwrap() else {
            panic!("expected binding on element {idx}");
        };
        assert_eq!(raw.source, *exp);
    }
}

#[test]
fn parses_two_way_bindings_with_and_without_modifiers() {
    let source = r#"
VBox {
    TextField { value: <=> state.inputText }
    Slider { value: <=> state.items[0].volume }
    TextField { value: <=> state.query | debounce(300) | lazy, placeholder: "Search" }
    Slider { value: <=> state.ratio | clamp(0, 100) | number }
}
"#;

    let file = parse(source).expect("two-way bindings should parse");
    let root = file.root.unwrap();
    assert_eq!(root.children.len(), 4);

    // 1. Plain two-way binding
    let Node::Element(tf1) = &root.children[0] else {
        panic!()
    };
    assert_eq!(
        tf1.properties[0].as_named(),
        Some((
            "value",
            &[][..],
            &PropertyValue::TwoWayBinding {
                target: RawExpr::new("state.inputText", Span::new(3, 28)),
                modifiers: vec![],
            }
        ))
    );

    // 2. Indexed nested target
    let Node::Element(sl1) = &root.children[1] else {
        panic!()
    };
    assert_eq!(
        sl1.properties[0].as_named(),
        Some((
            "value",
            &[][..],
            &PropertyValue::TwoWayBinding {
                target: RawExpr::new("state.items[0].volume", Span::new(4, 25)),
                modifiers: vec![],
            }
        ))
    );

    // 3. Chained modifiers + trailing inline property after comma
    let Node::Element(tf2) = &root.children[2] else {
        panic!()
    };
    assert_eq!(tf2.properties.len(), 2);
    assert_eq!(
        tf2.properties[0].as_named(),
        Some((
            "value",
            &[][..],
            &PropertyValue::TwoWayBinding {
                target: RawExpr::new("state.query", Span::new(5, 28)),
                modifiers: vec![
                    BindingModifier {
                        name: "debounce".into(),
                        args: vec![RawExpr::new("300", Span::new(5, 51))],
                        span: Span::new(5, 42),
                    },
                    BindingModifier {
                        name: "lazy".into(),
                        args: vec![],
                        span: Span::new(5, 58),
                    },
                ],
            }
        ))
    );
    assert_eq!(
        tf2.properties[1].as_named(),
        Some((
            "placeholder",
            &[][..],
            &PropertyValue::String("Search".into())
        ))
    );

    // 4. Multi-arg modifier + second modifier
    let Node::Element(sl2) = &root.children[3] else {
        panic!()
    };
    let (_, _, PropertyValue::TwoWayBinding { target, modifiers }) =
        sl2.properties[0].as_named().unwrap()
    else {
        panic!()
    };
    assert_eq!(target.source, "state.ratio");
    assert_eq!(modifiers.len(), 2);
    assert_eq!(modifiers[0].name, "clamp");
    assert_eq!(modifiers[0].args.len(), 2);
    assert_eq!(modifiers[0].args[0].source, "0");
    assert_eq!(modifiers[0].args[1].source, "100");
    assert_eq!(modifiers[1].name, "number");
    assert!(modifiers[1].args.is_empty());
}

#[test]
fn parses_event_handlers_lambdas_references_and_modifiers() {
    let source = r#"
VBox {
    Button {
        onClick: || state.count += 1 // inline comment
        onDoubleClick: || {}
        onLongPress: handleLongPress
        onHover: state.on_hover
    }
    Link {
        onClick.stop.prevent: |event| {
            println("Clicked at ${event.x}, ${event.y}")
            doSomething()
        }
        onKeyDown.ctrl.s: || save(1, 2), text: "Save"
    }
    Window {
        onResize: |w: int, h: int| { resize(w, h) }
        onKeyDown.shift.tab: || if state.ok { prev() } else { stay() }
    }
}
"#;

    let file = parse(source).expect("event handlers should parse");
    let root = file.root.unwrap();

    let Node::Element(btn) = &root.children[0] else {
        panic!()
    };
    assert_eq!(
        btn.properties[0].as_named(),
        Some((
            "onClick",
            &[][..],
            &PropertyValue::Lambda(RawExpr::new("|| state.count += 1", Span::new(4, 18)))
        ))
    );
    assert_eq!(
        btn.properties[1].as_named(),
        Some((
            "onDoubleClick",
            &[][..],
            &PropertyValue::Lambda(RawExpr::new("|| {}", Span::new(5, 24)))
        ))
    );
    assert_eq!(
        btn.properties[2].as_named(),
        Some((
            "onLongPress",
            &[][..],
            &PropertyValue::Reference(RawExpr::new("handleLongPress", Span::new(6, 22)))
        ))
    );
    assert_eq!(
        btn.properties[3].as_named(),
        Some((
            "onHover",
            &[][..],
            &PropertyValue::Reference(RawExpr::new("state.on_hover", Span::new(7, 18)))
        ))
    );

    let Node::Element(link) = &root.children[1] else {
        panic!()
    };
    let (name, mods, val) = link.properties[0].as_named().unwrap();
    assert_eq!(name, "onClick");
    assert_eq!(mods, &["stop".to_string(), "prevent".to_string()]);
    assert!(
        matches!(val, PropertyValue::Lambda(raw) if raw.source.starts_with("|event| {") && raw.source.ends_with('}'))
    );

    let (name2, mods2, val2) = link.properties[1].as_named().unwrap();
    assert_eq!(name2, "onKeyDown");
    assert_eq!(mods2, &["ctrl".to_string(), "s".to_string()]);
    assert!(matches!(val2, PropertyValue::Lambda(raw) if raw.source == "|| save(1, 2)"));
    assert_eq!(
        link.properties[2].as_named(),
        Some(("text", &[][..], &PropertyValue::String("Save".into())))
    );

    let Node::Element(win) = &root.children[2] else {
        panic!()
    };
    assert!(matches!(
        win.properties[0].as_named(),
        Some(("onResize", &[], PropertyValue::Lambda(raw)))
            if raw.source == "|w: int, h: int| { resize(w, h) }"
    ));
    assert!(matches!(
        win.properties[1].as_named(),
        Some(("onKeyDown", mods, PropertyValue::Lambda(raw)))
            if mods == ["shift", "tab"] && raw.source == "|| if state.ok { prev() } else { stay() }"
    ));
}

#[test]
fn parses_all_directives_if_for_when_slot_fragment_and_animations() {
    let source = r#"
VBox {
    @if (state.status == "loading") {
        Spinner { }
    } @else if (state.status == "error") {
        ErrorMessage { text: ${state.error} }
    } @else {
        @for (item, index in state.items
            .filter(|i| i.category == state.filter)
            .sortBy(|i| i.date)) {
            @fragment (key: ${item.id}) {
                ListItem {
                    text: ${"${index + 1}. ${item.name}"}
                    @enter: { from: { opacity: 0 }, duration: 200 }
                    @exit: { to: { opacity: 0 }, duration: 150 }
                }
            }
        }
    }

    @when (state.count) {
        0 => Label { text: "None" }
        "if" => Label { text: "Keyword string pattern" }
        n if n < 10 => Label { text: ${"${n} items"} }
        _ => @fragment {
            Label { text: "Many" }
        }
    }

    @slot
    @slot (name: "footer") {
        Button { text: "Close" }
    }
}
"#;

    let file = parse(source).expect("all directives should parse");
    let root = file.root.unwrap();
    assert_eq!(root.children.len(), 4);

    // @if / @else if / @else
    let Node::If(if_dir) = &root.children[0] else {
        panic!("expected IfDirective");
    };
    assert_eq!(if_dir.condition.source, "state.status == \"loading\"");
    assert_eq!(if_dir.then_branch.len(), 1);
    assert_eq!(if_dir.else_if_branches.len(), 1);
    assert_eq!(
        if_dir.else_if_branches[0].condition.source,
        "state.status == \"error\""
    );
    let else_branch = if_dir.else_branch.as_ref().expect("else branch");
    assert_eq!(else_branch.len(), 1);

    // @for -> @fragment -> ListItem with @enter & @exit
    let Node::For(for_dir) = &else_branch[0] else {
        panic!("expected ForDirective");
    };
    assert_eq!(for_dir.item, "item");
    assert_eq!(for_dir.index.as_deref(), Some("index"));
    assert!(for_dir
        .iterable
        .source
        .contains(".filter(|i| i.category == state.filter)"));

    let Node::Fragment(frag) = &for_dir.body[0] else {
        panic!("expected FragmentDirective");
    };
    assert!(matches!(
        &frag.key,
        Some(PropertyValue::Binding(r)) if r.source == "item.id"
    ));

    let Node::Element(list_item) = &frag.children[0] else {
        panic!("expected ListItem");
    };
    assert_eq!(list_item.animations.len(), 2);
    assert_eq!(list_item.animations[0].kind, AnimationKind::Enter);
    assert_eq!(list_item.animations[1].kind, AnimationKind::Exit);

    // @when with literal, `"if"` string literal, guard, wildcard
    let Node::When(when_dir) = &root.children[1] else {
        panic!("expected WhenDirective");
    };
    assert_eq!(when_dir.subject.source, "state.count");
    assert_eq!(when_dir.arms.len(), 4);
    assert_eq!(when_dir.arms[0].pattern.source, "0");
    assert!(when_dir.arms[0].guard.is_none());
    assert_eq!(when_dir.arms[1].pattern.source, "\"if\"");
    assert!(when_dir.arms[1].guard.is_none());
    assert_eq!(when_dir.arms[2].pattern.source, "n");
    assert_eq!(
        when_dir.arms[2].guard.as_ref().map(|g| g.source.as_str()),
        Some("n < 10")
    );
    assert_eq!(when_dir.arms[3].pattern.source, "_");
    assert!(matches!(when_dir.arms[3].body, Node::Fragment(_)));

    // @slot default + named
    let Node::Slot(default_slot) = &root.children[2] else {
        panic!("expected default SlotDirective");
    };
    assert_eq!(default_slot.name, None);
    assert!(default_slot.children.is_empty());

    let Node::Slot(footer_slot) = &root.children[3] else {
        panic!("expected named SlotDirective");
    };
    assert_eq!(footer_slot.name.as_deref(), Some("footer"));
    assert_eq!(footer_slot.children.len(), 1);
}

#[test]
fn parses_full_component_with_props_state_computed_methods_lifecycle_and_slots() {
    let source = r#"
/// Reusable shopping cart component
/// Displays items and reactive totals.
component ShoppingCart {
    props {
        items: [CartItem]
        title: string = "Cart"
        renderItem: fn(CartItem, int) -> Element
        meta: Map<string, List<int>>?
    }

    state {
        discount: float = 0.0
        loading: bool = false
    }

    computed {
        total: float = {
            props.items.sum(|item| item.price * item.quantity)
        }
        isEmpty: bool = props.items.len() == 0
    }

    onMount {
        loadDiscounts()
    }

    onUpdate(prev) {
        if prev.items != props.items {
            recalc()
        }
    }

    onUnmount {
        cleanup()
    }

    fn applyCoupon(code: string) -> bool {
        if code == "SAVE10" {
            state.discount = 0.10
            return true
        }
        return false
    }

    @if (computed.isEmpty) {
        @slot (name: "empty") {
            Label { text: "Empty" }
        }
    } @else {
        VBox {
            @for (item, index in props.items) {
                ${props.renderItem(item, index)}
            }
            @slot
        }
    }
}
"#;

    let file = parse(source).expect("full component should parse");
    assert!(file.root.is_none());
    assert_eq!(file.components.len(), 1);

    let comp = &file.components[0];
    assert_eq!(comp.name, "ShoppingCart");
    assert_eq!(
        comp.doc.as_deref(),
        Some("Reusable shopping cart component\nDisplays items and reactive totals.")
    );

    // Props
    assert_eq!(comp.props.len(), 4);
    assert_eq!(comp.props[0].name, "items");
    assert_eq!(comp.props[0].ty.source, "[CartItem]");
    assert!(comp.props[0].default.is_none());

    assert_eq!(comp.props[1].name, "title");
    assert_eq!(comp.props[1].ty.source, "string");
    assert_eq!(
        comp.props[1].default.as_ref().map(|d| d.source.as_str()),
        Some("\"Cart\"")
    );

    assert_eq!(comp.props[2].name, "renderItem");
    assert_eq!(comp.props[2].ty.source, "fn(CartItem, int) -> Element");

    assert_eq!(comp.props[3].name, "meta");
    assert_eq!(comp.props[3].ty.source, "Map<string, List<int>>?");

    // State
    assert_eq!(comp.state.len(), 2);
    assert_eq!(comp.state[0].name, "discount");
    assert_eq!(comp.state[0].ty.source, "float");
    assert_eq!(comp.state[0].initial.source, "0.0");

    // Computed
    assert_eq!(comp.computed.len(), 2);
    assert_eq!(comp.computed[0].name, "total");
    assert_eq!(comp.computed[0].ty.source, "float");
    assert!(comp.computed[0]
        .expr
        .source
        .contains("props.items.sum(|item| item.price * item.quantity)"));
    assert_eq!(comp.computed[1].name, "isEmpty");
    assert_eq!(comp.computed[1].expr.source, "props.items.len() == 0");

    // Lifecycle
    assert_eq!(comp.lifecycle.len(), 3);
    assert_eq!(comp.lifecycle[0].kind, LifecycleKind::OnMount);
    assert_eq!(comp.lifecycle[0].param, None);
    assert_eq!(comp.lifecycle[1].kind, LifecycleKind::OnUpdate);
    assert_eq!(comp.lifecycle[1].param.as_deref(), Some("prev"));
    assert_eq!(comp.lifecycle[2].kind, LifecycleKind::OnUnmount);
    assert_eq!(comp.lifecycle[2].param, None);

    // Methods
    assert_eq!(comp.methods.len(), 1);
    assert_eq!(comp.methods[0].name, "applyCoupon");
    assert_eq!(comp.methods[0].params.source, "code: string");
    assert_eq!(
        comp.methods[0]
            .return_type
            .as_ref()
            .map(|r| r.source.as_str()),
        Some("bool")
    );
    assert!(comp.methods[0]
        .body
        .source
        .contains("state.discount = 0.10"));

    // Template root is an @if directive with ${props.renderItem(item, index)} inside @else -> VBox -> @for
    assert_eq!(comp.template.len(), 1);
    let Node::If(if_dir) = &comp.template[0] else {
        panic!("expected @if template");
    };
    let else_nodes = if_dir.else_branch.as_ref().unwrap();
    let Node::Element(vbox) = &else_nodes[0] else {
        panic!()
    };
    let Node::For(for_dir) = &vbox.children[0] else {
        panic!()
    };
    assert!(matches!(
        &for_dir.body[0],
        Node::Expr(raw) if raw.source == "props.renderItem(item, index)"
    ));
}

#[test]
fn rejects_malformed_inputs_with_specific_messages_and_spans() {
    // 1. Unclosed element brace
    let err = parse("Window {\n    Label {\n        text: \"Hi\"\n").unwrap_err();
    assert_eq!(err.span(), Span::new(2, 11));
    assert!(err.message.contains("Unterminated element 'Label'"));

    // 2. Invalid directive
    let err = parse("VBox {\n    @bogus { }\n}").unwrap_err();
    assert_eq!(err.span(), Span::new(2, 5));
    assert!(err.message.contains("Unknown directive '@bogus'"));

    // 3. Missing property value
    let err = parse("Label {\n    text:\n}").unwrap_err();
    assert_eq!(err.span(), Span::new(3, 1));
    assert!(err.message.contains("Expected property value"));

    // 4. Malformed two-way binding (missing target)
    let err = parse("TextField {\n    value: <=>\n}").unwrap_err();
    assert_eq!(err.span(), Span::new(2, 12));
    assert!(err
        .message
        .contains("Expected target expression after '<=>'"));

    // 5. Malformed two-way binding (empty target before modifier)
    let err = parse("TextField {\n    value: <=> | lazy\n}").unwrap_err();
    assert_eq!(err.span(), Span::new(2, 12));
    assert!(err
        .message
        .contains("Expected target expression after '<=>'"));

    // 6. Malformed two-way binding (dangling modifier pipe)
    let err = parse("TextField {\n    value: <=> state.x |\n}").unwrap_err();
    assert_eq!(err.span(), Span::new(3, 1));
    assert!(err.message.contains("Expected binding modifier name"));

    // 7. Malformed two-way binding (unclosed modifier parens)
    let err = parse("TextField {\n    value: <=> state.x | debounce(300\n}").unwrap_err();
    assert_eq!(err.span(), Span::new(2, 34));
    assert!(err.message.contains("Unterminated argument list"));

    // 8. JS-style import with braces
    let err = parse("import { Button } from \"./btn.liui\"").unwrap_err();
    assert_eq!(err.span(), Span::new(1, 8));
    assert!(err.message.contains("import path.to.module.{Item}"));

    // 9. JS-style import with `from`
    let err = parse("import state from \"../src/state.li\"").unwrap_err();
    assert_eq!(err.span(), Span::new(1, 14));
    assert!(err.message.contains("Unexpected 'from'"));

    // 10. Empty import braces
    let err = parse("import ui_kit.{}").unwrap_err();
    assert_eq!(err.span(), Span::new(1, 15));
    assert!(err.message.contains("at least one import item"));

    // 11. Stray @else
    let err = parse("VBox {\n    @else { }\n}").unwrap_err();
    assert_eq!(err.span(), Span::new(2, 5));
    assert!(err.message.contains("without matching '@if'"));

    // 12. Old `=>` arrow in computed block
    let err =
        parse("component C {\n    computed {\n        x: int => { 1 }\n    }\n}").unwrap_err();
    assert_eq!(err.span(), Span::new(3, 16));
    assert!(err.message.contains("use '=' instead of '=>'"));

    // 13. Missing lambda body
    let err = parse("Button {\n    onClick: ||\n}").unwrap_err();
    assert_eq!(err.span(), Span::new(2, 16));
    assert!(err.message.contains("Expected lambda body"));

    // 14. Unterminated lambda param list
    let err = parse("Button {\n    onClick: |event\n}").unwrap_err();
    assert_eq!(err.span(), Span::new(2, 14));
    assert!(err.message.contains("Unterminated lambda parameter list"));

    // 15. Empty binding `${}`
    let err = parse("Label {\n    text: ${}\n}").unwrap_err();
    assert_eq!(err.span(), Span::new(2, 11));
    assert!(err.message.contains("Expected expression inside '${...}'"));

    // 16. Two root elements
    let err = parse("Window { }\nWindow { }").unwrap_err();
    assert_eq!(err.span(), Span::new(2, 1));
    assert!(err.message.contains("Only one root element"));

    // 17. Missing comma between same-line properties / array items / object entries
    let err = parse("Label { text: \"A\" fontSize: 12 }").unwrap_err();
    assert_eq!(err.span(), Span::new(1, 19));
    assert!(err.message.contains("Expected ',' or newline"));

    let err = parse("Tabs { items: [\"A\" \"B\"] }").unwrap_err();
    assert_eq!(err.span(), Span::new(1, 20));
    assert!(err.message.contains("Expected ',' or newline"));

    let err = parse("Label { style: { a: 1 b: 2 } }").unwrap_err();
    assert_eq!(err.span(), Span::new(1, 23));
    assert!(err.message.contains("Expected ',' or newline"));

    // 18. Missing `=>` in `@when`
    let err = parse("VBox {\n    @when (x) {\n        0 Label {}\n    }\n}").unwrap_err();
    assert_eq!(err.span(), Span::new(4, 5));
    assert!(err.message.contains("Expected '=>'"));

    // 19. Missing `=` in state field
    let err = parse("component C {\n    state {\n        count: int\n    }\n}").unwrap_err();
    assert_eq!(err.span(), Span::new(4, 5));
    assert!(err.message.contains("Expected '=' and initial value"));

    // 20. Invalid slot argument
    let err = parse("VBox {\n    @slot (id: \"x\")\n}").unwrap_err();
    assert_eq!(err.span(), Span::new(2, 12));
    assert!(err.message.contains("Unknown '@slot' argument 'id'"));

    // 21. Invalid negative non-numeric
    let err = parse("Label {\n    width: -true\n}").unwrap_err();
    assert_eq!(err.span(), Span::new(2, 13));
    assert!(err.message.contains("Expected numeric literal after '-'"));

    // 22. Unicode column tracking
    let err = parse("Label { text: \"héllo\" @bad }").unwrap_err();
    assert_eq!(err.span(), Span::new(1, 23));
    assert!(err.message.contains("Unknown directive '@bad'"));

    // 23. Mismatched closing delimiter inside `${...}` reports exact delimiter column
    let err = parse("Label {\n    text: ${foo)}\n}").unwrap_err();
    assert_eq!(err.span(), Span::new(2, 16));
    assert!(err.message.contains("Unexpected ')' while waiting for '}'"));

    // 24. Mismatched closing delimiter inside unclosed lambda call
    let err = parse("Button {\n    onClick: || foo(1, 2\n}").unwrap_err();
    assert_eq!(err.span(), Span::new(3, 1));
    assert!(err
        .message
        .contains("Unexpected '}' inside embedded expression"));
}

#[test]
fn parses_top_level_script_blocks_with_complex_lira_code() {
    let source = r#"
import std.strings

script {
    @reactive
    class CounterState {
        pub var count: int

        pub fn label(self) -> string {
            // Comment with closing brace } and char literal '}'
            let brace = '}'
            return "Count: ${if self.count > 0 { "${self.count}" } else { "zero" }} (${brace})"
        }
    }

    let state = CounterState { count: 0 }
}

script {
    fn reset() { state.count = 0 }
}

Window {
    title: "Single-File Counter"
    script: "contextual-keyword-prop-still-works"

    VBox {
        Label { text: ${state.label()} }
        Button { text: "Reset", onClick: reset }
    }
}
"#;

    let file = parse(source).expect("script blocks should parse");
    assert_eq!(file.imports.len(), 1);
    assert_eq!(file.scripts.len(), 2);

    assert_eq!(file.scripts[0].span, Span::new(5, 5));
    assert!(file.scripts[0].source.starts_with("@reactive"));
    assert!(file.scripts[0].source.contains(
        "return \"Count: ${if self.count > 0 { \"${self.count}\" } else { \"zero\" }} (${brace})\""
    ));
    assert!(file.scripts[0]
        .source
        .ends_with("let state = CounterState { count: 0 }"));

    assert_eq!(file.scripts[1].span, Span::new(20, 5));
    assert_eq!(file.scripts[1].source, "fn reset() { state.count = 0 }");

    let root = file.root.expect("root Window");
    assert_eq!(
        root.properties[1].as_named(),
        Some((
            "script",
            &[][..],
            &PropertyValue::String("contextual-keyword-prop-still-works".into())
        ))
    );
}

#[test]
fn rejects_malformed_script_blocks() {
    // Missing opening brace
    let err = parse("script\nlet x = 1").unwrap_err();
    assert_eq!(err.span(), Span::new(2, 1));
    assert!(err.message.contains("Expected '{' after 'script'"));

    // Unclosed script block
    let err = parse("script {\n    fn foo() {\n        let x = 1\n    }\n").unwrap_err();
    assert_eq!(err.span(), Span::new(1, 8));
    assert!(err.message.contains("Unterminated delimited expression"));
}

#[test]
fn enforces_nesting_depth_limit_without_stack_overflow() {
    // Deeply nested elements
    let depth = 500;
    let mut source = String::new();
    for _ in 0..depth {
        source.push_str("VBox { ");
    }
    for _ in 0..depth {
        source.push_str("} ");
    }
    let err = parse(&source).unwrap_err();
    assert!(err.message.contains("Maximum nesting depth exceeded"));

    // Deeply nested objects
    let mut obj_source = String::from("VBox { style: ");
    for _ in 0..depth {
        obj_source.push_str("{ a: ");
    }
    obj_source.push('1');
    for _ in 0..depth {
        obj_source.push_str(" }");
    }
    obj_source.push_str(" }");
    let err = parse(&obj_source).unwrap_err();
    assert!(err.message.contains("Maximum nesting depth exceeded"));

    // Deeply nested arrays
    let mut arr_source = String::from("VBox { items: ");
    for _ in 0..depth {
        arr_source.push('[');
    }
    for _ in 0..depth {
        arr_source.push(']');
    }
    arr_source.push_str(" }");
    let err = parse(&arr_source).unwrap_err();
    assert!(err.message.contains("Maximum nesting depth exceeded"));
}

#[test]
fn parses_all_liui_examples_in_spec_document() {
    let doc = include_str!("../../../docs/20-liui-format.md");
    let mut in_liui = false;
    let mut current = String::new();
    let mut block_start_line = 0usize;
    let mut parsed_count = 0usize;

    for (idx, line) in doc.lines().enumerate() {
        let line_no = idx + 1;
        if !in_liui && line.trim() == "```liui" {
            in_liui = true;
            current.clear();
            block_start_line = line_no + 1;
        } else if in_liui && line.trim() == "```" {
            in_liui = false;
            // Some spec snippets illustrate multiple standalone elements or
            // bare top-level directives (e.g. `@if`, `@for`, `@when`) without
            // an enclosing `Window { ... }` wrapper. Wrap only the element/directive
            // portion when a snippet intentionally shows multiple sibling examples.
            let first_code_line = current
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty() && !l.starts_with("//") && !l.starts_with("/*"))
                .unwrap_or("");

            let result = if first_code_line.starts_with('@') {
                parse(&format!("Container {{\n{current}\n}}"))
            } else {
                match parse(&current) {
                    Ok(file) => Ok(file),
                    Err(e) if e.message.contains("Only one root element") => {
                        // Keep leading `import` / `const` / `export const` / `component`
                        // declarations at file top level, and wrap the remaining
                        // illustrative sibling elements in a synthetic `Container { ... }`.
                        let (prefix, rest) = split_leading_decls(&current);
                        parse(&format!("{prefix}\nContainer {{\n{rest}\n}}"))
                    }
                    Err(e) => Err(e),
                }
            };

            result.unwrap_or_else(|err| {
                panic!(
                    "Failed to parse ```liui block starting at docs/20-liui-format.md:{block_start_line}: {err}\n--- snippet ---\n{current}"
                );
            });
            parsed_count += 1;
        } else if in_liui {
            current.push_str(line);
            current.push('\n');
        }
    }

    assert!(
        parsed_count >= 35,
        "expected to validate at least 35 .liui blocks in docs/20-liui-format.md, found {parsed_count}"
    );
}

/// Split leading top-level `import` / `const` / `export const` / `component`
/// declarations from trailing illustrative sibling root elements so multi-example
/// documentation snippets can be parsed cleanly.
fn split_leading_decls(snippet: &str) -> (String, String) {
    let mut prefix = String::new();
    let mut rest = String::new();
    let mut in_rest = false;
    let mut brace_depth = 0usize;

    for line in snippet.lines() {
        if !in_rest && brace_depth == 0 {
            let trimmed = line.trim();
            let starts_root_elem = trimmed
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_uppercase());
            if starts_root_elem {
                in_rest = true;
            }
        }

        if in_rest {
            rest.push_str(line);
            rest.push('\n');
        } else {
            for ch in line.chars() {
                match ch {
                    '{' => brace_depth += 1,
                    '}' => brace_depth = brace_depth.saturating_sub(1),
                    _ => {}
                }
            }
            prefix.push_str(line);
            prefix.push('\n');
        }
    }

    (prefix, rest)
}

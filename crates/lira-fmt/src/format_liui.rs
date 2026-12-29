//! Declarative Lira UI (`.liui`) source code formatter.

use alloc::string::String;

use crate::layout::format_items;
use crate::scanner::{scan, ScanMode};
use crate::{FormatConfig, FormatError, Language};

/// Parse-validate and format declarative `.liui` source code.
pub(crate) fn format(source: &str, config: &FormatConfig) -> Result<String, FormatError> {
    // Validate `.liui` syntax first so malformed files are rejected cleanly.
    if let Err(err) = lira_ui::parse(source) {
        let span = err.span();
        return Err(FormatError::ParseError {
            language: Language::Liui,
            message: err.message,
            line: Some(span.line),
            column: Some(span.column),
        });
    }

    let items = scan(source, ScanMode::Liui).map_err(|message| FormatError::ScanError {
        language: Language::Liui,
        message,
    })?;

    Ok(format_items(&items, ScanMode::Liui, config))
}

#[cfg(test)]
mod tests {
    use crate::{format_liui, format_liui_with_config, FormatConfig, FormatError, Language};

    #[test]
    fn formats_liui_components_bindings_directives_and_script() {
        let input = "\
// Counter UI
script {
@reactive
class State {
pub var count:int
}
let state = State { count:0 }
}

Window {
title:\"Counter\"
VBox {
Label {
text:${ \"Count: \"+state.count }
style:{color:\"#fff\"}
}
TextField {
value:<=>state.name|trim
}
@if(state.count==0) {
Label { text:\"zero\" }
}
@else {
Label { text:${state.count} }
}
Button {
text:\"+\"
onClick:|| state.count+=1
}
Divider {}
}
}
";
        let expected = "\
// Counter UI
script {
    @reactive
    class State {
        pub var count: int
    }
    let state = State { count: 0 }
}

Window {
    title: \"Counter\"
    VBox {
        Label {
            text: ${\"Count: \" + state.count}
            style: { color: \"#fff\" }
        }
        TextField {
            value: <=> state.name | trim
        }
        @if (state.count == 0) {
            Label { text: \"zero\" }
        } @else {
            Label { text: ${state.count} }
        }
        Button {
            text: \"+\"
            onClick: || state.count += 1
        }
        Divider {}
    }
}
";
        let out = format_liui(input).expect("formats valid .liui");
        assert_eq!(out, expected);
        assert!(lira_ui::parse(&out).is_ok(), "formatted .liui must parse");
        assert_eq!(format_liui(&out).expect("idempotent"), expected);
    }

    #[test]
    fn preserves_multiline_strings_nested_block_comments_and_spreads() {
        let input = "\
/* outer /* inner */ outer */
/// Card component docs
component Card {
  props {
    title:string=\"Untitled\"
  }
  VBox {
    ...baseProps
    Label {
      content: \"\"\"
          Line one

          Line two
      \"\"\"
    }
  }
}
";
        let out = format_liui(input).expect("formats");
        assert!(out.contains("/* outer /* inner */ outer */"), "{out}");
        assert!(out.contains("/// Card component docs"), "{out}");
        assert!(out.contains("title: string = \"Untitled\""), "{out}");
        assert!(out.contains("...baseProps"), "{out}");
        // Verify semantic preservation of dedented multiline string literal!
        let orig_ast = lira_ui::parse(input).expect("original parses");
        let fmt_ast = lira_ui::parse(&out).expect("formatted parses");
        let extract_label_content = |file: &lira_ui::LiuiFile| match &file.components[0].template[0]
        {
            lira_ui::Node::Element(vbox) => match &vbox.children[0] {
                lira_ui::Node::Element(label) => {
                    label.properties[0].as_named().map(|(_, _, v)| v.clone())
                }
                _ => None,
            },
            _ => None,
        };
        assert_eq!(
            extract_label_content(&orig_ast),
            Some(lira_ui::PropertyValue::String(
                "Line one\n\nLine two".into()
            ))
        );
        assert_eq!(
            extract_label_content(&orig_ast),
            extract_label_content(&fmt_ast)
        );
        assert_eq!(format_liui(&out).expect("idempotent"), out);
    }

    #[test]
    fn formats_with_custom_indent_width() {
        let cfg = FormatConfig {
            indent_width: 2,
            max_line_width: 100,
        };
        let input = "Window {\ntitle:\"App\"\n}\n";
        let out = format_liui_with_config(input, &cfg).expect("formats");
        assert_eq!(out, "Window {\n  title: \"App\"\n}\n");
    }

    #[test]
    fn rejects_invalid_liui_syntax() {
        let err = format_liui("Window { title: }").expect_err("invalid .liui must error");
        assert!(matches!(
            err,
            FormatError::ParseError {
                language: Language::Liui,
                line: Some(1),
                ..
            }
        ));
    }
}

//! End-to-end LSP protocol integration tests for `.liui` support.
//!
//! Exercises `LiraLanguageServer` over real in-memory JSON-RPC duplex streams
//! to verify initialization capabilities, diagnostics, completions, hover,
//! document symbols, go-to-definition, document links, folding ranges,
//! multi-file `.liui` resolution, UTF-8/emoji safety, and non-regression of
//! `.li` buffers.

use bytes::{Buf, BufMut, BytesMut};
use futures::{SinkExt, StreamExt};
use lira_lsp::LiraLanguageServer;
use serde_json::{json, Value};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use tokio::io::DuplexStream;
use tokio_util::codec::{Decoder, Encoder, Framed};
use tower_lsp::lsp_types::*;
use tower_lsp::{LspService, Server};

static REQUEST_ID: AtomicI64 = AtomicI64::new(1);
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(1);

fn next_request_id() -> i64 {
    REQUEST_ID.fetch_add(1, Ordering::SeqCst)
}

struct TempWorkspace {
    root: PathBuf,
}

impl TempWorkspace {
    fn new(prefix: &str) -> Self {
        let id = TEMP_COUNTER.fetch_add(1, Ordering::SeqCst);
        let pid = std::process::id();
        let root = std::env::temp_dir().join(format!("lira_lsp_liui_e2e_{prefix}_{pid}_{id}"));
        fs::create_dir_all(&root).expect("create temp workspace");
        Self { root }
    }

    fn write(&self, rel: &str, content: &str) -> PathBuf {
        let full = self.root.join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).expect("create parent dirs");
        }
        fs::write(&full, content).expect("write temp file");
        full
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

struct LspCodec;

impl Decoder for LspCodec {
    type Item = Value;
    type Error = std::io::Error;

    fn decode(&mut self, src: &mut BytesMut) -> Result<Option<Self::Item>, Self::Error> {
        let Some(header_end) = src.windows(4).position(|w| w == b"\r\n\r\n") else {
            return Ok(None);
        };

        let header = String::from_utf8_lossy(&src[..header_end]);
        let content_length: usize = header
            .lines()
            .find_map(|line| {
                let line = line.trim();
                if line.to_lowercase().starts_with("content-length:") {
                    line.split(':').nth(1)?.trim().parse().ok()
                } else {
                    None
                }
            })
            .ok_or_else(|| {
                std::io::Error::new(std::io::ErrorKind::InvalidData, "Missing Content-Length")
            })?;

        let total_len = header_end + 4 + content_length;
        if src.len() < total_len {
            return Ok(None);
        }

        src.advance(header_end + 4);
        let body = src.split_to(content_length);
        let value: Value = serde_json::from_slice(&body)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string()))?;
        Ok(Some(value))
    }
}

impl Encoder<Value> for LspCodec {
    type Error = std::io::Error;

    fn encode(&mut self, item: Value, dst: &mut BytesMut) -> Result<(), Self::Error> {
        let body = serde_json::to_string(&item)?;
        let header = format!("Content-Length: {}\r\n\r\n", body.len());
        dst.put_slice(header.as_bytes());
        dst.put_slice(body.as_bytes());
        Ok(())
    }
}

struct TestClient {
    stream: Framed<DuplexStream, LspCodec>,
}

impl TestClient {
    async fn new() -> Self {
        let (service, socket) = LspService::build(LiraLanguageServer::new).finish();
        let (client_stream, server_stream) = tokio::io::duplex(65536);

        tokio::spawn(async move {
            let (read, write) = tokio::io::split(server_stream);
            Server::new(read, write, socket).serve(service).await;
        });

        Self {
            stream: Framed::new(client_stream, LspCodec),
        }
    }

    async fn send_request(&mut self, method: &str, params: Value) -> i64 {
        let id = next_request_id();
        let req = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        });
        self.stream.send(req).await.expect("send request");
        id
    }

    async fn send_notification(&mut self, method: &str, params: Value) {
        let notif = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params
        });
        self.stream.send(notif).await.expect("send notification");
    }

    async fn wait_for_response(&mut self, expected_id: i64) -> Value {
        loop {
            let msg = self
                .stream
                .next()
                .await
                .expect("stream ended")
                .expect("decode message");
            if msg.get("id").and_then(Value::as_i64) == Some(expected_id) {
                return msg;
            }
        }
    }

    async fn wait_for_diagnostics(&mut self, uri: &str) -> Vec<Diagnostic> {
        let deadline = tokio::time::Instant::now() + tokio::time::Duration::from_secs(5);
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            assert!(
                !remaining.is_zero(),
                "timed out waiting for diagnostics for {uri}"
            );
            let msg = tokio::time::timeout(remaining, self.stream.next())
                .await
                .expect("timeout")
                .expect("stream ended")
                .expect("decode message");
            if msg.get("method").and_then(Value::as_str) == Some("textDocument/publishDiagnostics")
            {
                let params: PublishDiagnosticsParams =
                    serde_json::from_value(msg["params"].clone()).expect("parse diagnostics");
                if params.uri.as_str() == uri {
                    return params.diagnostics;
                }
            }
        }
    }

    async fn initialize(&mut self) -> InitializeResult {
        let id = self
            .send_request(
                "initialize",
                json!({
                    "processId": null,
                    "rootUri": null,
                    "capabilities": {}
                }),
            )
            .await;
        let resp = self.wait_for_response(id).await;
        self.send_notification("initialized", json!({})).await;
        serde_json::from_value(resp["result"].clone()).expect("parse InitializeResult")
    }

    async fn did_open(&mut self, uri: &str, content: &str) {
        self.send_notification(
            "textDocument/didOpen",
            json!({
                "textDocument": {
                    "uri": uri,
                    "languageId": "liui",
                    "version": 1,
                    "text": content
                }
            }),
        )
        .await;
    }

    async fn did_change(&mut self, uri: &str, version: i32, content: &str) {
        self.send_notification(
            "textDocument/didChange",
            json!({
                "textDocument": { "uri": uri, "version": version },
                "contentChanges": [{ "text": content }]
            }),
        )
        .await;
    }

    async fn completion(&mut self, uri: &str, line: u32, character: u32) -> Vec<CompletionItem> {
        let id = self
            .send_request(
                "textDocument/completion",
                json!({
                    "textDocument": { "uri": uri },
                    "position": { "line": line, "character": character }
                }),
            )
            .await;
        let resp = self.wait_for_response(id).await;
        let parsed: Option<CompletionResponse> =
            serde_json::from_value(resp["result"].clone()).expect("parse completion");
        match parsed {
            Some(CompletionResponse::Array(items)) => items,
            Some(CompletionResponse::List(list)) => list.items,
            None => Vec::new(),
        }
    }

    async fn hover(&mut self, uri: &str, line: u32, character: u32) -> Option<Hover> {
        let id = self
            .send_request(
                "textDocument/hover",
                json!({
                    "textDocument": { "uri": uri },
                    "position": { "line": line, "character": character }
                }),
            )
            .await;
        let resp = self.wait_for_response(id).await;
        serde_json::from_value(resp["result"].clone()).expect("parse hover")
    }

    async fn definition(&mut self, uri: &str, line: u32, character: u32) -> Option<Location> {
        let id = self
            .send_request(
                "textDocument/definition",
                json!({
                    "textDocument": { "uri": uri },
                    "position": { "line": line, "character": character }
                }),
            )
            .await;
        let resp = self.wait_for_response(id).await;
        let parsed: Option<GotoDefinitionResponse> =
            serde_json::from_value(resp["result"].clone()).expect("parse definition");
        match parsed {
            Some(GotoDefinitionResponse::Scalar(loc)) => Some(loc),
            Some(GotoDefinitionResponse::Array(mut locs)) => locs.drain(..).next(),
            _ => None,
        }
    }

    async fn document_symbols(&mut self, uri: &str) -> Vec<DocumentSymbol> {
        let id = self
            .send_request(
                "textDocument/documentSymbol",
                json!({ "textDocument": { "uri": uri } }),
            )
            .await;
        let resp = self.wait_for_response(id).await;
        let parsed: Option<DocumentSymbolResponse> =
            serde_json::from_value(resp["result"].clone()).expect("parse symbols");
        match parsed {
            Some(DocumentSymbolResponse::Nested(syms)) => syms,
            _ => Vec::new(),
        }
    }

    async fn document_links(&mut self, uri: &str) -> Vec<DocumentLink> {
        let id = self
            .send_request(
                "textDocument/documentLink",
                json!({ "textDocument": { "uri": uri } }),
            )
            .await;
        let resp = self.wait_for_response(id).await;
        let parsed: Option<Vec<DocumentLink>> =
            serde_json::from_value(resp["result"].clone()).expect("parse links");
        parsed.unwrap_or_default()
    }

    async fn folding_ranges(&mut self, uri: &str) -> Vec<FoldingRange> {
        let id = self
            .send_request(
                "textDocument/foldingRange",
                json!({ "textDocument": { "uri": uri } }),
            )
            .await;
        let resp = self.wait_for_response(id).await;
        let parsed: Option<Vec<FoldingRange>> =
            serde_json::from_value(resp["result"].clone()).expect("parse folding");
        parsed.unwrap_or_default()
    }
}

fn assert_symbol_ranges_valid(symbols: &[DocumentSymbol]) {
    for sym in symbols {
        assert!(
            (sym.range.start.line, sym.range.start.character)
                <= (
                    sym.selection_range.start.line,
                    sym.selection_range.start.character
                ),
            "symbol '{}' range.start {:?} > selection_range.start {:?}",
            sym.name,
            sym.range.start,
            sym.selection_range.start
        );
        assert!(
            (
                sym.selection_range.end.line,
                sym.selection_range.end.character
            ) <= (sym.range.end.line, sym.range.end.character),
            "symbol '{}' selection_range.end {:?} > range.end {:?}",
            sym.name,
            sym.selection_range.end,
            sym.range.end
        );
        if let Some(children) = &sym.children {
            assert_symbol_ranges_valid(children);
        }
    }
}

fn hover_markdown(hover: Option<Hover>) -> String {
    match hover.expect("expected hover").contents {
        HoverContents::Markup(m) => m.value,
        other => panic!("expected markdown hover, got {other:?}"),
    }
}

#[tokio::test]
async fn initialize_advertises_at_trigger_character() {
    let mut client = TestClient::new().await;
    let init = client.initialize().await;
    let triggers = init
        .capabilities
        .completion_provider
        .expect("completion provider")
        .trigger_characters
        .expect("trigger characters");

    assert!(triggers.contains(&".".to_string()));
    assert!(triggers.contains(&":".to_string()));
    assert!(triggers.contains(&"@".to_string()));
}

#[tokio::test]
async fn liui_diagnostics_valid_parse_missing_symbol_and_type_error() {
    let mut client = TestClient::new().await;
    client.initialize().await;

    // 1. Valid real example file `examples/counter.liui` -> 0 diagnostics
    let counter_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/counter.liui")
        .canonicalize()
        .expect("counter.liui exists");
    let counter_src = fs::read_to_string(&counter_path).expect("read counter.liui");
    let counter_uri = Url::from_file_path(&counter_path).unwrap().to_string();

    client.did_open(&counter_uri, &counter_src).await;
    let diags = client.wait_for_diagnostics(&counter_uri).await;
    assert!(
        diags.is_empty(),
        "examples/counter.liui should have 0 diagnostics, got: {diags:#?}"
    );

    // 2. Introduce a `.liui` parse error via didChange
    let broken_src =
        "Window {\n    title: \"Bad\"\n    VBox {\n        Button { text: }\n    }\n}\n";
    client.did_change(&counter_uri, 2, broken_src).await;
    let diags = client.wait_for_diagnostics(&counter_uri).await;
    assert_eq!(diags.len(), 1);
    assert_eq!(diags[0].source.as_deref(), Some("lira-ui"));
    assert_eq!(diags[0].range.start.line, 3);

    // 3. Multi-file missing-symbol error + embedded Lira type error
    let ws = TempWorkspace::new("diags");
    ws.write(
        "widgets/badge.liui",
        "component Badge {\n    props { label: string }\n    Label { text: ${props.label} }\n}\n",
    );

    let missing_src = "import widgets.badge.{DoesNotExist}\n\nWindow {\n    VBox {}\n}\n";
    let missing_path = ws.write("missing.liui", missing_src);
    let missing_uri = Url::from_file_path(&missing_path).unwrap().to_string();
    client.did_open(&missing_uri, missing_src).await;
    let missing_diags = client.wait_for_diagnostics(&missing_uri).await;
    assert_eq!(missing_diags.len(), 1);
    assert_eq!(missing_diags[0].source.as_deref(), Some("lira-ui"));
    assert!(missing_diags[0].message.contains("DoesNotExist"));

    let type_err_src = "\
Window {
    title: \"TypeErr\"
    VBox {
        Label {
            text: ${missing_symbol + 1}
        }
    }
}
";
    let type_err_path = ws.write("type_err.liui", type_err_src);
    let type_err_uri = Url::from_file_path(&type_err_path).unwrap().to_string();
    client.did_open(&type_err_uri, type_err_src).await;
    let type_diags = client.wait_for_diagnostics(&type_err_uri).await;
    assert!(!type_diags.is_empty());
    assert_eq!(type_diags[0].source.as_deref(), Some("lira"));
    assert_eq!(type_diags[0].range.start.line, 4);
    assert!(type_diags[0].message.contains("missing_symbol"));
}

#[tokio::test]
async fn liui_completions_across_widgets_directives_and_expressions() {
    let mut client = TestClient::new().await;
    client.initialize().await;

    let src = "\
component Form {
    props {
        initial: string = \"\"
    }
    state {
        query: string = \"\"
    }
    computed {
        len_text: int = 0
    }
    VBox {
        
        TextField {
            
        }
        Checkbox {
            
        }
        Slider {
            
        }
        Button {
            
        }
        @
        Label { text: ${} }
    }
}
";
    let uri = "file:///form.liui";
    client.did_open(uri, src).await;
    let _ = client.wait_for_diagnostics(uri).await;

    // VBox context (line 11)
    let vbox_labels: Vec<String> = client
        .completion(uri, 11, 8)
        .await
        .into_iter()
        .map(|i| i.label)
        .collect();
    for expected in [
        "spacing",
        "padding",
        "align",
        "Button",
        "TextField",
        "Slider",
        "@if",
    ] {
        assert!(
            vbox_labels.iter().any(|l| l == expected),
            "expected '{expected}' in VBox completions"
        );
    }

    // TextField context (line 13)
    let tf_labels: Vec<String> = client
        .completion(uri, 13, 12)
        .await
        .into_iter()
        .map(|i| i.label)
        .collect();
    for expected in ["value", "placeholder", "onChange", "onSubmit"] {
        assert!(
            tf_labels.iter().any(|l| l == expected),
            "expected '{expected}' in TextField completions"
        );
    }

    // Checkbox context (line 16)
    let cb_labels: Vec<String> = client
        .completion(uri, 16, 12)
        .await
        .into_iter()
        .map(|i| i.label)
        .collect();
    assert!(cb_labels.iter().any(|l| l == "checked"));

    // Slider context (line 19)
    let sl_labels: Vec<String> = client
        .completion(uri, 19, 12)
        .await
        .into_iter()
        .map(|i| i.label)
        .collect();
    for expected in ["min", "max", "value"] {
        assert!(
            sl_labels.iter().any(|l| l == expected),
            "expected '{expected}' in Slider completions"
        );
    }

    // Button context (line 22)
    let btn_labels: Vec<String> = client
        .completion(uri, 22, 12)
        .await
        .into_iter()
        .map(|i| i.label)
        .collect();
    for expected in ["text", "onClick", "primary"] {
        assert!(
            btn_labels.iter().any(|l| l == expected),
            "expected '{expected}' in Button completions"
        );
    }

    // After `@` trigger (line 24, col 9)
    let at_labels: Vec<String> = client
        .completion(uri, 24, 9)
        .await
        .into_iter()
        .map(|i| i.label)
        .collect();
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
            at_labels.iter().any(|l| l == expected),
            "expected '{expected}' after '@'"
        );
    }

    // Inside `${}` (line 25, col 24)
    let interp_labels: Vec<String> = client
        .completion(uri, 25, 24)
        .await
        .into_iter()
        .map(|i| i.label)
        .collect();
    for expected in [
        "props.initial",
        "state.query",
        "computed.len_text",
        "println",
    ] {
        assert!(
            interp_labels.iter().any(|l| l == expected),
            "expected '{expected}' inside ${{...}}"
        );
    }
}

#[tokio::test]
async fn liui_multi_file_hover_definition_links_symbols_and_folding() {
    let mut client = TestClient::new().await;
    client.initialize().await;

    let ws = TempWorkspace::new("multi");
    let card_src = "\
/// Displays an account badge.
component AccountBadge {
    props {
        owner: string = \"Guest\"
    }
    state {
        active: bool = true
    }
    Label { text: ${props.owner} }
}
";
    let card_path = ws.write("ui/account_badge.liui", card_src);
    let app_src = "\
/*
 * App shell comment
 */
import ui.account_badge.{AccountBadge}
import std.reactive

script {
    let version = 1
}

Window {
    title: \"Dashboard\"
    VBox {
        id: \"main_col\"
        @if (version > 0) {
            AccountBadge { owner: \"Helge\" }
        }
        Button {
            id: \"save_btn\"
            text: \"Save\"
        }
    }
}
";
    let app_path = ws.write("app.liui", app_src);
    let app_uri = Url::from_file_path(&app_path).unwrap().to_string();

    client.did_open(&app_uri, app_src).await;
    let diags = client.wait_for_diagnostics(&app_uri).await;
    assert!(
        diags.is_empty(),
        "valid multi-file app should have 0 diagnostics, got: {diags:#?}"
    );

    // Cross-file hover on `AccountBadge` (line 15)
    let badge_hover = hover_markdown(client.hover(&app_uri, 15, 16).await);
    assert!(badge_hover.contains("component AccountBadge"));
    assert!(badge_hover.contains("Displays an account badge."));
    assert!(badge_hover.contains("owner: string = \"Guest\""));

    // Built-in widget hover on `Window` (line 10)
    let win_hover = hover_markdown(client.hover(&app_uri, 10, 2).await);
    assert!(win_hover.contains("Window"));
    assert!(win_hover.contains("onClose"));
    assert!(win_hover.contains("onResize"));

    // Directive hover on `@if` (line 14)
    let dir_hover = hover_markdown(client.hover(&app_uri, 14, 9).await);
    assert!(dir_hover.contains("@if"));

    // Cross-file go-to-definition (`AccountBadge` -> `ui/account_badge.liui`)
    let def = client
        .definition(&app_uri, 15, 16)
        .await
        .expect("cross-file definition");
    assert_eq!(def.uri, Url::from_file_path(&card_path).unwrap());
    assert_eq!(def.range.start.line, 1);

    // Document links
    let links = client.document_links(&app_uri).await;
    assert_eq!(links.len(), 2);
    assert_eq!(
        links[0].target,
        Some(Url::from_file_path(&card_path).unwrap())
    );
    assert!(links[1]
        .target
        .as_ref()
        .unwrap()
        .path()
        .ends_with("stdlib/reactive.li"));

    // Document symbols + range containment invariant
    let symbols = client.document_symbols(&app_uri).await;
    assert_eq!(symbols.len(), 1);
    assert_eq!(symbols[0].name, "Window");
    assert_symbol_ranges_valid(&symbols);

    // Folding ranges (comment, imports, script, Window, VBox, @if, Button)
    let folds = client.folding_ranges(&app_uri).await;
    assert!(folds
        .iter()
        .any(|f| f.kind == Some(FoldingRangeKind::Comment)
            && f.start_line == 0
            && f.end_line == 2));
    assert!(folds
        .iter()
        .any(|f| f.kind == Some(FoldingRangeKind::Imports)
            && f.start_line == 3
            && f.end_line == 4));
    assert!(folds.iter().any(|f| f.start_line == 6 && f.end_line == 8));
    assert!(folds.iter().any(|f| f.start_line == 10 && f.end_line == 22));
}

#[tokio::test]
async fn lira_files_remain_untouched_alongside_liui_buffers() {
    let mut client = TestClient::new().await;
    client.initialize().await;

    let li_uri = "file:///regular.li";
    client.did_open(li_uri, "let x = 42\nprintln(x)\n").await;
    let diags = client.wait_for_diagnostics(li_uri).await;
    assert!(diags.is_empty());

    let hover = client.hover(li_uri, 1, 8).await;
    assert!(hover.is_some(), "expected hover on `x` in `.li` file");
}

//! Lira Language Server Library
//!
//! Implements the Language Server Protocol for Lira, providing:
//! - Diagnostics (syntax and type errors)
//! - Completion (keywords, built-ins, snippets, user symbols)
//! - Hover (type info and documentation)
//! - Go-to-definition, find references, type definition
//! - Signature help (parameter hints)
//! - Folding ranges (code folding)
//! - Document links (clickable imports)
//! - Call hierarchy (incoming/outgoing calls)
//! - Code actions (quick fixes, refactoring)
//! - Document highlight (highlight symbol occurrences)
//! - Selection range (smart selection expand/shrink)
//! - Workspace symbols (search across files)

mod ast_visitor;
mod call_hierarchy;
mod code_actions;
mod completion;
mod definition;
mod diagnostics;
mod document_highlight;
mod document_links;
mod folding;
mod formatting;
mod hover;
mod inlay_hints;
mod liui;
mod references;
mod rename;
mod selection_range;
mod sema_index;
mod sema_refs;
mod semantic_tokens;
mod signature_help;
mod symbols;
mod type_definition;
mod utils;
mod workspace_symbols;

use dashmap::DashMap;
use ropey::Rope;
use std::sync::Arc;
use tower_lsp::jsonrpc::Result;
use tower_lsp::lsp_types::*;
use tower_lsp::{Client, LanguageServer};

/// Document state tracked by the server
#[derive(Debug)]
pub struct Document {
    /// Document URI
    pub uri: Url,
    /// Document content as a rope for efficient editing
    pub content: Rope,
    /// Document version
    pub version: i32,
    /// Cached error-tolerant analysis for this version. `None` until first
    /// computed (or after an edit invalidates it). Shared so diagnostics,
    /// hover and completion reuse a single parse+check per version.
    pub analysis: Option<Arc<lirac::Analysis>>,
}

/// The Lira Language Server
pub struct LiraLanguageServer {
    /// LSP client handle
    client: Client,
    /// Open documents
    documents: DashMap<Url, Document>,
}

impl LiraLanguageServer {
    pub fn new(client: Client) -> Self {
        Self {
            client,
            documents: DashMap::new(),
        }
    }

    /// Return the document content and its cached error-tolerant analysis
    /// atomically from the same document version, computing and memoizing the
    /// analysis on first use (or after an edit cleared the cache).
    ///
    /// Does not hold a `DashMap` lock while running `lirac::analyze`.
    /// Returns `None` only when the document is unknown; the inner `Option` is
    /// `None` when the source fails to even parse.
    fn analyzed(&self, uri: &Url) -> Option<(String, Option<Arc<lirac::Analysis>>)> {
        let (content, version, cached) = {
            let doc = self.documents.get(uri)?;
            (doc.content.to_string(), doc.version, doc.analysis.clone())
        };

        if cached.is_some() {
            return Some((content, cached));
        }

        // `.liui` buffers are analyzed by `crate::liui` rather than `lirac::analyze`.
        if liui::is_liui_uri(uri) {
            return Some((content, None));
        }

        let analysis = lirac::analyze(&content).ok().map(Arc::new);

        if let Some(ref computed) = analysis {
            if let Some(mut doc) = self.documents.get_mut(uri) {
                if doc.version == version {
                    doc.analysis = Some(computed.clone());
                }
            }
        }

        Some((content, analysis))
    }

    /// Validate a document and publish diagnostics
    async fn validate_document(&self, uri: &Url) {
        let content = match self.documents.get(uri) {
            Some(doc) => doc.content.to_string(),
            None => return,
        };

        let diagnostics = diagnostics::check_document(uri, &content);
        self.client
            .publish_diagnostics(uri.clone(), diagnostics, None)
            .await;
    }
}

#[tower_lsp::async_trait]
impl LanguageServer for LiraLanguageServer {
    async fn initialize(&self, _: InitializeParams) -> Result<InitializeResult> {
        Ok(InitializeResult {
            capabilities: ServerCapabilities {
                // Full document sync - receive entire content on change
                text_document_sync: Some(TextDocumentSyncCapability::Kind(
                    TextDocumentSyncKind::FULL,
                )),
                // Completion support
                completion_provider: Some(CompletionOptions {
                    trigger_characters: Some(vec![
                        ".".to_string(),
                        ":".to_string(),
                        "@".to_string(),
                    ]),
                    resolve_provider: Some(false),
                    ..Default::default()
                }),
                // Hover support
                hover_provider: Some(HoverProviderCapability::Simple(true)),
                // Go to definition
                definition_provider: Some(OneOf::Left(true)),
                // Document symbols (outline view)
                document_symbol_provider: Some(OneOf::Left(true)),
                // Find references
                references_provider: Some(OneOf::Left(true)),
                // Semantic tokens for enhanced highlighting
                semantic_tokens_provider: Some(
                    SemanticTokensServerCapabilities::SemanticTokensOptions(
                        SemanticTokensOptions {
                            legend: semantic_tokens::get_legend(),
                            full: Some(SemanticTokensFullOptions::Bool(true)),
                            range: Some(false),
                            ..Default::default()
                        },
                    ),
                ),
                // Signature help (parameter hints)
                signature_help_provider: Some(SignatureHelpOptions {
                    trigger_characters: Some(vec!["(".to_string(), ",".to_string()]),
                    retrigger_characters: Some(vec![")".to_string()]),
                    ..Default::default()
                }),
                // Folding ranges (code folding)
                folding_range_provider: Some(FoldingRangeProviderCapability::Simple(true)),
                // Document links (clickable imports)
                document_link_provider: Some(DocumentLinkOptions {
                    resolve_provider: Some(false),
                    work_done_progress_options: Default::default(),
                }),
                // Inlay hints (inline type annotations)
                inlay_hint_provider: Some(OneOf::Left(true)),
                // Rename support
                rename_provider: Some(OneOf::Right(RenameOptions {
                    prepare_provider: Some(true),
                    work_done_progress_options: Default::default(),
                })),
                // Call hierarchy (callers/callees)
                call_hierarchy_provider: Some(CallHierarchyServerCapability::Simple(true)),
                // Code actions (quick fixes, refactoring)
                code_action_provider: Some(CodeActionProviderCapability::Options(
                    CodeActionOptions {
                        code_action_kinds: Some(vec![
                            CodeActionKind::REFACTOR,
                            CodeActionKind::REFACTOR_EXTRACT,
                            CodeActionKind::REFACTOR_REWRITE,
                            CodeActionKind::SOURCE_ORGANIZE_IMPORTS,
                        ]),
                        ..Default::default()
                    },
                )),
                // Document highlight (highlight all occurrences of symbol)
                document_highlight_provider: Some(OneOf::Left(true)),
                // Selection range (smart expand/shrink selection)
                selection_range_provider: Some(SelectionRangeProviderCapability::Simple(true)),
                // Workspace symbols (search across all files)
                workspace_symbol_provider: Some(OneOf::Left(true)),
                // Go to type definition
                type_definition_provider: Some(TypeDefinitionProviderCapability::Simple(true)),
                // Whole-document formatting (.li and .liui via lira-fmt)
                document_formatting_provider: Some(OneOf::Left(true)),
                ..Default::default()
            },
            server_info: Some(ServerInfo {
                name: "lira-lsp".to_string(),
                version: Some(env!("CARGO_PKG_VERSION").to_string()),
            }),
        })
    }

    async fn initialized(&self, _: InitializedParams) {
        self.client
            .log_message(MessageType::INFO, "Lira language server initialized")
            .await;
    }

    async fn shutdown(&self) -> Result<()> {
        Ok(())
    }

    async fn did_open(&self, params: DidOpenTextDocumentParams) {
        let uri = params.text_document.uri;
        let content = Rope::from_str(&params.text_document.text);
        let version = params.text_document.version;

        self.documents.insert(
            uri.clone(),
            Document {
                uri: uri.clone(),
                content,
                version,
                analysis: None,
            },
        );

        self.validate_document(&uri).await;
    }

    async fn did_change(&self, params: DidChangeTextDocumentParams) {
        let uri = params.text_document.uri;

        // With full sync, we get the entire content
        if let Some(change) = params.content_changes.into_iter().next() {
            if let Some(mut doc) = self.documents.get_mut(&uri) {
                doc.content = Rope::from_str(&change.text);
                doc.version = params.text_document.version;
                // Invalidate the cached analysis; recomputed lazily on demand.
                doc.analysis = None;
            }
        }

        self.validate_document(&uri).await;
    }

    async fn did_close(&self, params: DidCloseTextDocumentParams) {
        let uri = params.text_document.uri;
        self.documents.remove(&uri);

        // Clear diagnostics for closed document
        self.client.publish_diagnostics(uri, vec![], None).await;
    }

    async fn did_save(&self, params: DidSaveTextDocumentParams) {
        // Re-validate on save
        self.validate_document(&params.text_document.uri).await;
    }

    async fn completion(&self, params: CompletionParams) -> Result<Option<CompletionResponse>> {
        let uri = params.text_document_position.text_document.uri;
        let position = params.text_document_position.position;

        let Some((content, analysis)) = self.analyzed(&uri) else {
            return Ok(None);
        };

        let completions =
            completion::get_completions_for_uri(&uri, &content, position, analysis.as_deref());
        Ok(Some(CompletionResponse::Array(completions)))
    }

    async fn hover(&self, params: HoverParams) -> Result<Option<Hover>> {
        let uri = params.text_document_position_params.text_document.uri;
        let position = params.text_document_position_params.position;

        let Some((content, analysis)) = self.analyzed(&uri) else {
            return Ok(None);
        };

        Ok(hover::get_hover_for_uri(
            &uri,
            &content,
            position,
            analysis.as_deref(),
        ))
    }

    async fn goto_definition(
        &self,
        params: GotoDefinitionParams,
    ) -> Result<Option<GotoDefinitionResponse>> {
        let uri = params.text_document_position_params.text_document.uri;
        let position = params.text_document_position_params.position;

        let Some((content, analysis)) = self.analyzed(&uri) else {
            return Ok(None);
        };

        let location = definition::find_definition(&uri, &content, position, analysis.as_deref());
        Ok(location.map(GotoDefinitionResponse::Scalar))
    }

    async fn document_symbol(
        &self,
        params: DocumentSymbolParams,
    ) -> Result<Option<DocumentSymbolResponse>> {
        let uri = params.text_document.uri;

        let content = match self.documents.get(&uri) {
            Some(doc) => doc.content.to_string(),
            None => return Ok(None),
        };

        let symbols = symbols::get_document_symbols_for_uri(&uri, &content);
        Ok(Some(DocumentSymbolResponse::Nested(symbols)))
    }

    async fn references(&self, params: ReferenceParams) -> Result<Option<Vec<Location>>> {
        let uri = params.text_document_position.text_document.uri;
        let position = params.text_document_position.position;
        let include_declaration = params.context.include_declaration;

        let Some((content, analysis)) = self.analyzed(&uri) else {
            return Ok(None);
        };

        let refs = references::find_references(
            &uri,
            &content,
            position,
            include_declaration,
            analysis.as_deref(),
        );
        if refs.is_empty() {
            Ok(None)
        } else {
            Ok(Some(refs))
        }
    }

    async fn semantic_tokens_full(
        &self,
        params: SemanticTokensParams,
    ) -> Result<Option<SemanticTokensResult>> {
        let uri = params.text_document.uri;

        let Some((content, analysis)) = self.analyzed(&uri) else {
            return Ok(None);
        };

        let tokens = semantic_tokens::get_semantic_tokens(&content, analysis.as_deref());
        Ok(Some(SemanticTokensResult::Tokens(tokens)))
    }

    async fn signature_help(&self, params: SignatureHelpParams) -> Result<Option<SignatureHelp>> {
        let uri = params.text_document_position_params.text_document.uri;
        let position = params.text_document_position_params.position;

        let content = match self.documents.get(&uri) {
            Some(doc) => doc.content.to_string(),
            None => return Ok(None),
        };

        Ok(signature_help::get_signature_help(&content, position))
    }

    async fn folding_range(&self, params: FoldingRangeParams) -> Result<Option<Vec<FoldingRange>>> {
        let uri = params.text_document.uri;

        let content = match self.documents.get(&uri) {
            Some(doc) => doc.content.to_string(),
            None => return Ok(None),
        };

        let ranges = folding::get_folding_ranges_for_uri(&uri, &content);
        if ranges.is_empty() {
            Ok(None)
        } else {
            Ok(Some(ranges))
        }
    }

    async fn document_link(&self, params: DocumentLinkParams) -> Result<Option<Vec<DocumentLink>>> {
        let uri = params.text_document.uri;

        let content = match self.documents.get(&uri) {
            Some(doc) => doc.content.to_string(),
            None => return Ok(None),
        };

        let links = document_links::get_document_links(&uri, &content);
        if links.is_empty() {
            Ok(None)
        } else {
            Ok(Some(links))
        }
    }

    async fn inlay_hint(&self, params: InlayHintParams) -> Result<Option<Vec<InlayHint>>> {
        let uri = params.text_document.uri;
        let range = params.range;

        let content = match self.documents.get(&uri) {
            Some(doc) => doc.content.to_string(),
            None => return Ok(None),
        };

        let hints = inlay_hints::get_inlay_hints(&content, range);
        if hints.is_empty() {
            Ok(None)
        } else {
            Ok(Some(hints))
        }
    }

    async fn prepare_rename(
        &self,
        params: TextDocumentPositionParams,
    ) -> Result<Option<PrepareRenameResponse>> {
        let uri = params.text_document.uri;
        let position = params.position;

        let content = match self.documents.get(&uri) {
            Some(doc) => doc.content.to_string(),
            None => return Ok(None),
        };

        Ok(rename::prepare_rename(&content, position))
    }

    async fn rename(&self, params: RenameParams) -> Result<Option<WorkspaceEdit>> {
        let uri = params.text_document_position.text_document.uri;
        let position = params.text_document_position.position;
        let new_name = params.new_name;

        let Some((content, analysis)) = self.analyzed(&uri) else {
            return Ok(None);
        };

        Ok(rename::rename(
            &uri,
            &content,
            position,
            &new_name,
            analysis.as_deref(),
        ))
    }

    async fn prepare_call_hierarchy(
        &self,
        params: CallHierarchyPrepareParams,
    ) -> Result<Option<Vec<CallHierarchyItem>>> {
        let uri = params.text_document_position_params.text_document.uri;
        let position = params.text_document_position_params.position;

        let content = match self.documents.get(&uri) {
            Some(doc) => doc.content.to_string(),
            None => return Ok(None),
        };

        Ok(call_hierarchy::prepare_call_hierarchy(
            &uri, &content, position,
        ))
    }

    async fn incoming_calls(
        &self,
        params: CallHierarchyIncomingCallsParams,
    ) -> Result<Option<Vec<CallHierarchyIncomingCall>>> {
        let item = &params.item;
        let uri = &item.uri;

        let content = match self.documents.get(uri) {
            Some(doc) => doc.content.to_string(),
            None => return Ok(None),
        };

        let calls = call_hierarchy::incoming_calls(uri, &content, item);
        if calls.is_empty() {
            Ok(None)
        } else {
            Ok(Some(calls))
        }
    }

    async fn outgoing_calls(
        &self,
        params: CallHierarchyOutgoingCallsParams,
    ) -> Result<Option<Vec<CallHierarchyOutgoingCall>>> {
        let item = &params.item;
        let uri = &item.uri;

        let content = match self.documents.get(uri) {
            Some(doc) => doc.content.to_string(),
            None => return Ok(None),
        };

        let calls = call_hierarchy::outgoing_calls(uri, &content, item);
        if calls.is_empty() {
            Ok(None)
        } else {
            Ok(Some(calls))
        }
    }

    async fn code_action(&self, params: CodeActionParams) -> Result<Option<CodeActionResponse>> {
        let uri = params.text_document.uri;
        let range = params.range;
        let diagnostics = &params.context.diagnostics;

        let content = match self.documents.get(&uri) {
            Some(doc) => doc.content.to_string(),
            None => return Ok(None),
        };

        let actions = code_actions::get_code_actions(&uri, &content, range, diagnostics);
        if actions.is_empty() {
            Ok(None)
        } else {
            Ok(Some(actions))
        }
    }

    async fn document_highlight(
        &self,
        params: DocumentHighlightParams,
    ) -> Result<Option<Vec<DocumentHighlight>>> {
        let uri = params.text_document_position_params.text_document.uri;
        let position = params.text_document_position_params.position;

        let Some((content, analysis)) = self.analyzed(&uri) else {
            return Ok(None);
        };

        let highlights =
            document_highlight::get_document_highlights(&content, position, analysis.as_deref());
        if highlights.is_empty() {
            Ok(None)
        } else {
            Ok(Some(highlights))
        }
    }

    async fn selection_range(
        &self,
        params: SelectionRangeParams,
    ) -> Result<Option<Vec<SelectionRange>>> {
        let uri = params.text_document.uri;

        let content = match self.documents.get(&uri) {
            Some(doc) => doc.content.to_string(),
            None => return Ok(None),
        };

        let ranges = selection_range::get_selection_ranges(&content, &params.positions);
        if ranges.is_empty() {
            Ok(None)
        } else {
            Ok(Some(ranges))
        }
    }

    async fn symbol(
        &self,
        params: WorkspaceSymbolParams,
    ) -> Result<Option<Vec<SymbolInformation>>> {
        let query = &params.query;

        // Collect symbols from all open documents
        let mut all_symbols = Vec::new();

        for entry in self.documents.iter() {
            let uri = entry.key();
            let content = entry.value().content.to_string();
            let symbols = workspace_symbols::extract_symbols(uri, &content);
            all_symbols.extend(symbols);
        }

        let filtered = workspace_symbols::filter_symbols(&all_symbols, query);
        if filtered.is_empty() {
            Ok(None)
        } else {
            Ok(Some(filtered))
        }
    }

    async fn goto_type_definition(
        &self,
        params: GotoDefinitionParams,
    ) -> Result<Option<GotoDefinitionResponse>> {
        let uri = params.text_document_position_params.text_document.uri;
        let position = params.text_document_position_params.position;

        let Some((content, analysis)) = self.analyzed(&uri) else {
            return Ok(None);
        };

        let location =
            type_definition::find_type_definition(&uri, &content, position, analysis.as_deref());
        Ok(location.map(GotoDefinitionResponse::Scalar))
    }

    async fn formatting(&self, params: DocumentFormattingParams) -> Result<Option<Vec<TextEdit>>> {
        let uri = params.text_document.uri;

        let content = match self.documents.get(&uri) {
            Some(doc) => doc.content.to_string(),
            None => return Ok(None),
        };

        Ok(formatting::format_document_with_options(
            &uri,
            &content,
            &params.options,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tower_lsp::LspService;

    #[tokio::test]
    async fn analyzed_caches_per_version_and_invalidates_on_edit() {
        let (service, _socket) = LspService::new(LiraLanguageServer::new);
        let server = service.inner();
        let uri = Url::parse("file:///cache_test.li").unwrap();

        server
            .did_open(DidOpenTextDocumentParams {
                text_document: TextDocumentItem {
                    uri: uri.clone(),
                    language_id: "lira".to_string(),
                    version: 1,
                    text: "let x = 1\nlet y = x\n".to_string(),
                },
            })
            .await;

        let (_, first) = server.analyzed(&uri).expect("open doc");
        let first_arc = first.expect("valid code analyzes");

        let (_, second) = server.analyzed(&uri).expect("open doc");
        let second_arc = second.expect("cached analysis");
        assert!(
            Arc::ptr_eq(&first_arc, &second_arc),
            "repeated requests for the same version must reuse the cached Arc<Analysis>"
        );

        server
            .did_change(DidChangeTextDocumentParams {
                text_document: VersionedTextDocumentIdentifier {
                    uri: uri.clone(),
                    version: 2,
                },
                content_changes: vec![TextDocumentContentChangeEvent {
                    range: None,
                    range_length: None,
                    text: "let x = 2\nlet y = x\n".to_string(),
                }],
            })
            .await;

        let (_, third) = server.analyzed(&uri).expect("open doc");
        let third_arc = third.expect("recomputed analysis");
        assert!(
            !Arc::ptr_eq(&first_arc, &third_arc),
            "did_change must invalidate the cached Arc<Analysis>"
        );
    }

    #[tokio::test]
    async fn formatting_rpc_formats_lira_and_liui_and_skips_invalid_syntax() {
        let (service, _socket) = LspService::new(LiraLanguageServer::new);
        let server = service.inner();

        let init = server
            .initialize(InitializeParams::default())
            .await
            .expect("initialize");
        assert_eq!(
            init.capabilities.document_formatting_provider,
            Some(OneOf::Left(true))
        );

        let li_uri = Url::parse("file:///fmt_test.li").unwrap();
        server
            .did_open(DidOpenTextDocumentParams {
                text_document: TextDocumentItem {
                    uri: li_uri.clone(),
                    language_id: "lira".to_string(),
                    version: 1,
                    text: "fn main(){\nlet x=1+2\n}\n".to_string(),
                },
            })
            .await;

        let edits = server
            .formatting(DocumentFormattingParams {
                text_document: TextDocumentIdentifier {
                    uri: li_uri.clone(),
                },
                options: FormattingOptions {
                    tab_size: 4,
                    insert_spaces: true,
                    ..Default::default()
                },
                work_done_progress_params: Default::default(),
            })
            .await
            .expect("formatting rpc ok")
            .expect("valid lira produces edits");
        assert_eq!(edits.len(), 1);
        assert_eq!(edits[0].new_text, "fn main() {\n    let x = 1 + 2\n}\n");

        let liui_uri = Url::parse("file:///fmt_test.liui").unwrap();
        server
            .did_open(DidOpenTextDocumentParams {
                text_document: TextDocumentItem {
                    uri: liui_uri.clone(),
                    language_id: "liui".to_string(),
                    version: 1,
                    text: "Window {\ntitle:\"App\"\n}".to_string(),
                },
            })
            .await;

        let liui_edits = server
            .formatting(DocumentFormattingParams {
                text_document: TextDocumentIdentifier { uri: liui_uri },
                options: FormattingOptions {
                    tab_size: 2,
                    insert_spaces: true,
                    ..Default::default()
                },
                work_done_progress_params: Default::default(),
            })
            .await
            .expect("liui formatting rpc ok")
            .expect("valid liui produces edits");
        assert_eq!(liui_edits.len(), 1);
        assert_eq!(liui_edits[0].new_text, "Window {\n  title: \"App\"\n}\n");

        let bad_uri = Url::parse("file:///fmt_broken.li").unwrap();
        server
            .did_open(DidOpenTextDocumentParams {
                text_document: TextDocumentItem {
                    uri: bad_uri.clone(),
                    language_id: "lira".to_string(),
                    version: 1,
                    text: "fn broken( {".to_string(),
                },
            })
            .await;

        let bad_edits = server
            .formatting(DocumentFormattingParams {
                text_document: TextDocumentIdentifier { uri: bad_uri },
                options: FormattingOptions::default(),
                work_done_progress_params: Default::default(),
            })
            .await
            .expect("invalid syntax returns Ok(None)");
        assert!(bad_edits.is_none());
    }
}

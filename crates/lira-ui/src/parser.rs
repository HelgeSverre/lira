//! Recursive-descent parser for `.liui` declarative UI files.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use crate::ast::{
    AnimationDirective, AnimationKind, BindingModifier, ComponentDecl, ComputedDecl, ConstDecl,
    Element, ElseIfBranch, ForDirective, FragmentDirective, IfDirective, ImportDecl, ImportItem,
    LifecycleHook, LifecycleKind, LiuiFile, MethodDecl, Node, ObjectEntry, PropDecl, Property,
    PropertyValue, RawExpr, SlotDirective, Span, SpreadExpr, StateDecl, WhenArm, WhenDirective,
};
use crate::error::{UiError, UiResult};
use crate::lexer::{DirectiveKind, Keyword, Lexer, Token, TokenKind};

/// Maximum structural nesting depth to protect against stack overflow on
/// pathological inputs (kept conservative so debug builds with smaller test
/// thread stacks never overflow).
const MAX_PARSE_DEPTH: usize = 64;

/// Parse a `.liui` source string into a typed [`LiuiFile`] AST.
pub fn parse(source: &str) -> UiResult<LiuiFile> {
    Parser::new(source).parse_file()
}

/// Recursive-descent parser for `.liui` source text.
pub struct Parser<'a> {
    lexer: Lexer<'a>,
    depth: usize,
}

impl<'a> Parser<'a> {
    /// Construct a new parser over `source`.
    pub const fn new(source: &'a str) -> Self {
        Self {
            lexer: Lexer::new(source),
            depth: 0,
        }
    }

    /// Parse the entire `.liui` file.
    pub fn parse_file(&mut self) -> UiResult<LiuiFile> {
        let mut imports = Vec::new();
        let mut scripts = Vec::new();
        let mut consts = Vec::new();
        let mut components = Vec::new();
        let mut root: Option<Element> = None;

        loop {
            let doc = self.collect_doc_comments()?;
            let next = self.lexer.peek_token()?;

            match next.kind {
                TokenKind::Eof => break,
                TokenKind::Keyword(Keyword::Import) => {
                    imports.push(self.parse_import()?);
                }
                TokenKind::Keyword(Keyword::Script) => {
                    scripts.push(self.parse_script_block()?);
                }
                TokenKind::Keyword(Keyword::Export) => {
                    consts.push(self.parse_const(true, doc)?);
                }
                TokenKind::Keyword(Keyword::Const) => {
                    consts.push(self.parse_const(false, doc)?);
                }
                TokenKind::Keyword(Keyword::Component) => {
                    components.push(self.parse_component(doc)?);
                }
                TokenKind::Ident(_) => {
                    if root.is_some() {
                        return Err(UiError::new(
                            next.span,
                            "Only one root element is allowed per .liui file",
                        ));
                    }
                    root = Some(self.parse_element()?);
                }
                TokenKind::UnknownDirective(name) => {
                    return Err(UiError::new(
                        next.span,
                        format!("Unknown directive '@{name}'"),
                    ));
                }
                _ => {
                    return Err(UiError::new(
                        next.span,
                        format!("Unexpected {} at top level", next.kind.describe()),
                    ));
                }
            }
        }

        Ok(LiuiFile {
            imports,
            scripts,
            consts,
            components,
            root,
        })
    }

    fn parse_script_block(&mut self) -> UiResult<RawExpr> {
        self.expect_keyword(Keyword::Script)?;
        let open = self.expect_token(TokenKind::LBrace, "Expected '{' after 'script'")?;
        self.lexer.scan_balanced_until(open.span, '}')
    }

    // -------------------------------------------------------------------------
    // Top-level declarations
    // -------------------------------------------------------------------------

    fn parse_import(&mut self) -> UiResult<ImportDecl> {
        let import_tok = self.expect_keyword(Keyword::Import)?;
        let span = import_tok.span;

        let first = self.lexer.peek_token()?;
        if matches!(first.kind, TokenKind::LBrace) {
            return Err(UiError::new(
                first.span,
                "Expected module path after 'import' (use Lira syntax: 'import path.to.module.{Item}')",
            ));
        }

        let mut path = vec![
            self.expect_ident_or_contextual("Expected module name after 'import'")?
                .0,
        ];

        while matches!(self.lexer.peek_token()?.kind, TokenKind::Dot) {
            self.lexer.next_token()?; // consume '.'
            if matches!(self.lexer.peek_token()?.kind, TokenKind::LBrace) {
                let lbrace = self.lexer.next_token()?; // consume '{'
                let mut items = Vec::new();
                loop {
                    self.skip_doc_comments()?;
                    if matches!(self.lexer.peek_token()?.kind, TokenKind::RBrace) {
                        break;
                    }
                    let (name, item_span) =
                        self.expect_ident_or_contextual("Expected import item name")?;
                    let alias = if matches!(
                        self.lexer.peek_token()?.kind,
                        TokenKind::Keyword(Keyword::As)
                    ) {
                        self.lexer.next_token()?; // consume 'as'
                        Some(
                            self.expect_ident_or_contextual("Expected alias name after 'as'")?
                                .0,
                        )
                    } else {
                        None
                    };
                    items.push(ImportItem {
                        name,
                        alias,
                        span: item_span,
                    });

                    if matches!(self.lexer.peek_token()?.kind, TokenKind::Comma) {
                        self.lexer.next_token()?;
                    } else {
                        break;
                    }
                }
                self.expect_token(TokenKind::RBrace, "Expected '}' after import items")?;
                if items.is_empty() {
                    return Err(UiError::new(
                        lbrace.span,
                        "Expected at least one import item inside '{...}'",
                    ));
                }
                self.consume_optional_semicolon()?;
                return Ok(ImportDecl {
                    path,
                    items: Some(items),
                    span,
                });
            }

            let (segment, _) = self
                .expect_ident_or_contextual("Expected module segment or '{' after '.' in import")?;
            path.push(segment);
        }

        if let TokenKind::Ident(ref kw) = self.lexer.peek_token()?.kind {
            if kw == "from" {
                let from_tok = self.lexer.peek_token()?;
                return Err(UiError::new(
                    from_tok.span,
                    "Unexpected 'from' in import (Lira uses dotted paths: 'import counter_state.{state}')",
                ));
            }
        }

        self.consume_optional_semicolon()?;
        Ok(ImportDecl {
            path,
            items: None,
            span,
        })
    }

    fn parse_const(&mut self, exported: bool, doc: Option<String>) -> UiResult<ConstDecl> {
        let start_span = if exported {
            let exp = self.expect_keyword(Keyword::Export)?;
            self.expect_keyword(Keyword::Const)?;
            exp.span
        } else {
            self.expect_keyword(Keyword::Const)?.span
        };

        let (name, _) = self.expect_ident_or_contextual("Expected constant name after 'const'")?;
        self.expect_token(TokenKind::Eq, "Expected '=' after constant name")?;
        let value = self.parse_property_value()?;
        self.consume_optional_semicolon()?;

        Ok(ConstDecl {
            doc,
            exported,
            name,
            value,
            span: start_span,
        })
    }

    fn parse_component(&mut self, doc: Option<String>) -> UiResult<ComponentDecl> {
        let comp_tok = self.expect_keyword(Keyword::Component)?;
        let (name, _) = self.expect_ident("Expected component name after 'component'")?;
        let open = self.expect_token(TokenKind::LBrace, "Expected '{' after component name")?;

        let mut props = Vec::new();
        let mut state = Vec::new();
        let mut computed = Vec::new();
        let mut methods = Vec::new();
        let mut lifecycle = Vec::new();
        let mut template = Vec::new();

        loop {
            self.skip_doc_comments()?;
            let next = self.lexer.peek_token()?;
            match next.kind {
                TokenKind::RBrace => {
                    self.lexer.next_token()?;
                    break;
                }
                TokenKind::Eof => {
                    return Err(UiError::new(
                        open.span,
                        format!("Unterminated component '{name}': expected '}}'"),
                    ));
                }
                TokenKind::Keyword(Keyword::Props) => {
                    props.extend(self.parse_props_block()?);
                }
                TokenKind::Keyword(Keyword::State) => {
                    state.extend(self.parse_state_block()?);
                }
                TokenKind::Keyword(Keyword::Computed) => {
                    computed.extend(self.parse_computed_block()?);
                }
                TokenKind::Keyword(Keyword::Fn) => {
                    methods.push(self.parse_method_decl()?);
                }
                TokenKind::Keyword(Keyword::OnMount) => {
                    lifecycle.push(self.parse_lifecycle_hook(LifecycleKind::OnMount)?);
                }
                TokenKind::Keyword(Keyword::OnUpdate) => {
                    lifecycle.push(self.parse_lifecycle_hook(LifecycleKind::OnUpdate)?);
                }
                TokenKind::Keyword(Keyword::OnUnmount) => {
                    lifecycle.push(self.parse_lifecycle_hook(LifecycleKind::OnUnmount)?);
                }
                _ => {
                    template.push(self.parse_node()?);
                }
            }
        }

        Ok(ComponentDecl {
            doc,
            name,
            props,
            state,
            computed,
            methods,
            lifecycle,
            template,
            span: comp_tok.span,
        })
    }

    fn parse_props_block(&mut self) -> UiResult<Vec<PropDecl>> {
        self.expect_keyword(Keyword::Props)?;
        let open = self.expect_token(TokenKind::LBrace, "Expected '{' after 'props'")?;
        let mut decls = Vec::new();

        loop {
            self.skip_doc_comments()?;
            let next = self.lexer.peek_token()?;
            match next.kind {
                TokenKind::RBrace => {
                    self.lexer.next_token()?;
                    break;
                }
                TokenKind::Eof => {
                    return Err(UiError::new(
                        open.span,
                        "Unterminated 'props' block: expected '}'",
                    ));
                }
                _ => {
                    let (name, span) = self.expect_ident_or_contextual("Expected prop name")?;
                    self.expect_token(TokenKind::Colon, "Expected ':' after prop name")?;
                    let ty = self.lexer.scan_type_expr()?;
                    let default = if matches!(self.lexer.peek_token()?.kind, TokenKind::Eq) {
                        let eq = self.lexer.next_token()?;
                        Some(self.lexer.scan_initializer_expr(eq.span)?)
                    } else {
                        None
                    };
                    self.consume_optional_entry_sep()?;
                    decls.push(PropDecl {
                        name,
                        ty,
                        default,
                        span,
                    });
                }
            }
        }

        Ok(decls)
    }

    fn parse_state_block(&mut self) -> UiResult<Vec<StateDecl>> {
        self.expect_keyword(Keyword::State)?;
        let open = self.expect_token(TokenKind::LBrace, "Expected '{' after 'state'")?;
        let mut decls = Vec::new();

        loop {
            self.skip_doc_comments()?;
            let next = self.lexer.peek_token()?;
            match next.kind {
                TokenKind::RBrace => {
                    self.lexer.next_token()?;
                    break;
                }
                TokenKind::Eof => {
                    return Err(UiError::new(
                        open.span,
                        "Unterminated 'state' block: expected '}'",
                    ));
                }
                _ => {
                    let (name, span) =
                        self.expect_ident_or_contextual("Expected state field name")?;
                    self.expect_token(TokenKind::Colon, "Expected ':' after state field name")?;
                    let ty = self.lexer.scan_type_expr()?;
                    let eq = self.expect_token(
                        TokenKind::Eq,
                        "Expected '=' and initial value for state field",
                    )?;
                    let initial = self.lexer.scan_initializer_expr(eq.span)?;
                    self.consume_optional_entry_sep()?;
                    decls.push(StateDecl {
                        name,
                        ty,
                        initial,
                        span,
                    });
                }
            }
        }

        Ok(decls)
    }

    fn parse_computed_block(&mut self) -> UiResult<Vec<ComputedDecl>> {
        self.expect_keyword(Keyword::Computed)?;
        let open = self.expect_token(TokenKind::LBrace, "Expected '{' after 'computed'")?;
        let mut decls = Vec::new();

        loop {
            self.skip_doc_comments()?;
            let next = self.lexer.peek_token()?;
            match next.kind {
                TokenKind::RBrace => {
                    self.lexer.next_token()?;
                    break;
                }
                TokenKind::Eof => {
                    return Err(UiError::new(
                        open.span,
                        "Unterminated 'computed' block: expected '}'",
                    ));
                }
                _ => {
                    let (name, span) =
                        self.expect_ident_or_contextual("Expected computed property name")?;
                    self.expect_token(
                        TokenKind::Colon,
                        "Expected ':' after computed property name",
                    )?;
                    let ty = self.lexer.scan_type_expr()?;

                    let after_ty = self.lexer.peek_token()?;
                    if matches!(after_ty.kind, TokenKind::FatArrow) {
                        return Err(UiError::new(
                            after_ty.span,
                            "Expected '=' after computed property type (use '=' instead of '=>')",
                        ));
                    }

                    let eq = self
                        .expect_token(TokenKind::Eq, "Expected '=' after computed property type")?;
                    let expr = self.lexer.scan_initializer_expr(eq.span)?;
                    self.consume_optional_entry_sep()?;
                    decls.push(ComputedDecl {
                        name,
                        ty,
                        expr,
                        span,
                    });
                }
            }
        }

        Ok(decls)
    }

    fn parse_method_decl(&mut self) -> UiResult<MethodDecl> {
        let fn_tok = self.expect_keyword(Keyword::Fn)?;
        let (name, _) = self.expect_ident_or_contextual("Expected method name after 'fn'")?;
        let lparen = self.expect_token(TokenKind::LParen, "Expected '(' after method name")?;
        let params = self.lexer.scan_balanced_until(lparen.span, ')')?;

        let return_type = if matches!(self.lexer.peek_token()?.kind, TokenKind::Arrow) {
            self.lexer.next_token()?; // consume '->'
            Some(self.lexer.scan_type_expr()?)
        } else {
            None
        };

        let body = self.lexer.scan_balanced_block()?;
        Ok(MethodDecl {
            name,
            params,
            return_type,
            body,
            span: fn_tok.span,
        })
    }

    fn parse_lifecycle_hook(&mut self, kind: LifecycleKind) -> UiResult<LifecycleHook> {
        let kw = match kind {
            LifecycleKind::OnMount => Keyword::OnMount,
            LifecycleKind::OnUpdate => Keyword::OnUpdate,
            LifecycleKind::OnUnmount => Keyword::OnUnmount,
        };
        let hook_tok = self.expect_keyword(kw)?;

        let param = if matches!(self.lexer.peek_token()?.kind, TokenKind::LParen) {
            if kind != LifecycleKind::OnUpdate {
                return Err(UiError::new(
                    self.lexer.peek_token()?.span,
                    format!("Lifecycle hook '{}' does not take parameters", kw.as_str()),
                ));
            }
            self.lexer.next_token()?; // '('
            let (param_name, _) =
                self.expect_ident_or_contextual("Expected parameter name inside 'onUpdate(...)'")?;
            self.expect_token(TokenKind::RParen, "Expected ')' after 'onUpdate' parameter")?;
            Some(param_name)
        } else {
            None
        };

        let body = self.lexer.scan_balanced_block()?;
        Ok(LifecycleHook {
            kind,
            param,
            body,
            span: hook_tok.span,
        })
    }

    // -------------------------------------------------------------------------
    // Elements, Nodes, and Directives
    // -------------------------------------------------------------------------

    fn parse_node(&mut self) -> UiResult<Node> {
        self.enter_depth()?;
        let result = self.parse_node_inner();
        self.depth -= 1;
        result
    }

    fn parse_node_inner(&mut self) -> UiResult<Node> {
        self.skip_doc_comments()?;
        let next = self.lexer.peek_token()?;
        match next.kind {
            TokenKind::Ident(_) => Ok(Node::Element(self.parse_element()?)),
            TokenKind::Directive(DirectiveKind::If) => Ok(Node::If(self.parse_if_directive()?)),
            TokenKind::Directive(DirectiveKind::For) => Ok(Node::For(self.parse_for_directive()?)),
            TokenKind::Directive(DirectiveKind::When) => {
                Ok(Node::When(self.parse_when_directive()?))
            }
            TokenKind::Directive(DirectiveKind::Slot) => {
                Ok(Node::Slot(self.parse_slot_directive()?))
            }
            TokenKind::Directive(DirectiveKind::Fragment) => {
                Ok(Node::Fragment(self.parse_fragment_directive()?))
            }
            TokenKind::Directive(DirectiveKind::Else) => {
                Err(UiError::new(next.span, "'@else' without matching '@if'"))
            }
            TokenKind::Directive(dir @ (DirectiveKind::Enter | DirectiveKind::Exit)) => {
                Err(UiError::new(
                    next.span,
                    format!(
                        "'@{}' animation directive is only valid directly inside an element body",
                        dir.as_str()
                    ),
                ))
            }
            TokenKind::UnknownDirective(name) => Err(UiError::new(
                next.span,
                format!("Unknown directive '@{name}'"),
            )),
            TokenKind::DollarLBrace => {
                let open = self.lexer.next_token()?;
                let expr = self.lexer.scan_balanced_until(open.span, '}')?;
                if expr.source.is_empty() {
                    return Err(UiError::new(
                        open.span,
                        "Expected expression inside '${...}'",
                    ));
                }
                Ok(Node::Expr(expr))
            }
            _ => Err(UiError::new(
                next.span,
                format!(
                    "Expected element, directive, or '${{...}}' expression, found {}",
                    next.kind.describe()
                ),
            )),
        }
    }

    fn parse_element(&mut self) -> UiResult<Element> {
        self.enter_depth()?;
        let result = self.parse_element_inner();
        self.depth -= 1;
        result
    }

    fn parse_element_inner(&mut self) -> UiResult<Element> {
        let (name, span) = self.expect_ident("Expected element name")?;
        let open = self.expect_token(TokenKind::LBrace, "Expected '{' after element name")?;

        let mut properties = Vec::new();
        let mut children = Vec::new();
        let mut animations = Vec::new();
        // Track line where an unseparated property/spread ended so two
        // properties on the same line require a `,`.
        let mut unseparated_prop_line: Option<usize> = None;

        loop {
            self.skip_doc_comments()?;
            let next = self.lexer.peek_token()?;

            match next.kind {
                TokenKind::RBrace => {
                    self.lexer.next_token()?;
                    break;
                }
                TokenKind::Eof => {
                    return Err(UiError::new(
                        open.span,
                        format!("Unterminated element '{name}': expected '}}'"),
                    ));
                }
                TokenKind::Directive(DirectiveKind::Enter) => {
                    let dir_tok = self.lexer.next_token()?;
                    self.expect_token(TokenKind::Colon, "Expected ':' after '@enter'")?;
                    let config = self.parse_property_value()?;
                    animations.push(AnimationDirective {
                        kind: AnimationKind::Enter,
                        config,
                        span: dir_tok.span,
                    });
                    unseparated_prop_line = self.consume_prop_separator()?;
                }
                TokenKind::Directive(DirectiveKind::Exit) => {
                    let dir_tok = self.lexer.next_token()?;
                    self.expect_token(TokenKind::Colon, "Expected ':' after '@exit'")?;
                    let config = self.parse_property_value()?;
                    animations.push(AnimationDirective {
                        kind: AnimationKind::Exit,
                        config,
                        span: dir_tok.span,
                    });
                    unseparated_prop_line = self.consume_prop_separator()?;
                }
                TokenKind::Directive(_)
                | TokenKind::UnknownDirective(_)
                | TokenKind::DollarLBrace => {
                    children.push(self.parse_node()?);
                    unseparated_prop_line = None;
                }
                TokenKind::DotDotDot => {
                    if unseparated_prop_line == Some(next.span.line) {
                        return Err(UiError::new(
                            next.span,
                            "Expected ',' or newline before spread attribute",
                        ));
                    }
                    let dots = self.lexer.next_token()?;
                    let spread = self.parse_spread_expr()?;
                    properties.push(Property::spread(spread, dots.span));
                    unseparated_prop_line = self.consume_prop_separator()?;
                }
                TokenKind::Ident(_) => {
                    let saved = self.lexer.cursor();
                    let ident_tok = self.lexer.next_token()?;
                    let after = self.lexer.peek_token()?;

                    if matches!(after.kind, TokenKind::LBrace) {
                        // Child element: `ChildName { ... }`
                        self.lexer.restore(saved);
                        children.push(Node::Element(self.parse_element()?));
                        unseparated_prop_line = None;
                    } else if matches!(after.kind, TokenKind::Colon | TokenKind::Dot) {
                        if unseparated_prop_line == Some(ident_tok.span.line) {
                            return Err(UiError::new(
                                ident_tok.span,
                                "Expected ',' or newline between properties",
                            ));
                        }
                        let TokenKind::Ident(prop_name) = ident_tok.kind else {
                            unreachable!("matched TokenKind::Ident above");
                        };
                        let prop = self.finish_named_property(prop_name, ident_tok.span)?;
                        properties.push(prop);
                        unseparated_prop_line = self.consume_prop_separator()?;
                    } else {
                        return Err(UiError::new(
                            after.span,
                            format!(
                                "Expected ':', '.', or '{{' after {}, found {}",
                                ident_tok.kind.describe(),
                                after.kind.describe()
                            ),
                        ));
                    }
                }
                TokenKind::Keyword(kw) if kw.is_contextual_ident() => {
                    if unseparated_prop_line == Some(next.span.line) {
                        return Err(UiError::new(
                            next.span,
                            "Expected ',' or newline between properties",
                        ));
                    }
                    let kw_tok = self.lexer.next_token()?;
                    let prop = self.finish_named_property(kw.as_str().to_string(), kw_tok.span)?;
                    properties.push(prop);
                    unseparated_prop_line = self.consume_prop_separator()?;
                }
                _ => {
                    return Err(UiError::new(
                        next.span,
                        format!(
                            "Unexpected {} inside element '{name}'",
                            next.kind.describe()
                        ),
                    ));
                }
            }
        }

        Ok(Element {
            name,
            properties,
            children,
            animations,
            span,
        })
    }

    fn finish_named_property(&mut self, name: String, span: Span) -> UiResult<Property> {
        let mut modifiers = Vec::new();
        while matches!(self.lexer.peek_token()?.kind, TokenKind::Dot) {
            self.lexer.next_token()?; // consume '.'
            let (modifier, _) =
                self.expect_ident_or_contextual("Expected event modifier name after '.'")?;
            modifiers.push(modifier);
        }

        self.expect_token(TokenKind::Colon, "Expected ':' after property name")?;
        let value = self.parse_property_value()?;
        Ok(Property::named(name, modifiers, value, span))
    }

    /// Consume an optional `,` after a property/spread. Returns `None` if a
    /// comma was consumed (allowing another property on the same line), or
    /// `Some(current_line)` otherwise.
    fn consume_prop_separator(&mut self) -> UiResult<Option<usize>> {
        if matches!(self.lexer.peek_token()?.kind, TokenKind::Comma) {
            self.lexer.next_token()?;
            Ok(None)
        } else {
            Ok(Some(self.lexer.span().line))
        }
    }

    fn parse_if_directive(&mut self) -> UiResult<IfDirective> {
        let if_tok = self.expect_directive(DirectiveKind::If)?;
        let lparen = self.expect_token(TokenKind::LParen, "Expected '(' after '@if'")?;
        let condition = self.lexer.scan_balanced_until(lparen.span, ')')?;
        if condition.source.is_empty() {
            return Err(UiError::new(
                lparen.span,
                "Expected condition expression inside '@if (...)'",
            ));
        }
        let then_branch = self.parse_node_block("'@if'")?;

        let mut else_if_branches = Vec::new();
        let mut else_branch = None;

        while matches!(
            self.lexer.peek_token()?.kind,
            TokenKind::Directive(DirectiveKind::Else)
        ) {
            let else_tok = self.lexer.next_token()?;
            if matches!(
                self.lexer.peek_token()?.kind,
                TokenKind::Keyword(Keyword::If)
            ) {
                self.lexer.next_token()?; // consume 'if'
                let lp = self.expect_token(TokenKind::LParen, "Expected '(' after '@else if'")?;
                let cond = self.lexer.scan_balanced_until(lp.span, ')')?;
                if cond.source.is_empty() {
                    return Err(UiError::new(
                        lp.span,
                        "Expected condition expression inside '@else if (...)'",
                    ));
                }
                let body = self.parse_node_block("'@else if'")?;
                else_if_branches.push(ElseIfBranch {
                    condition: cond,
                    body,
                    span: else_tok.span,
                });
            } else {
                else_branch = Some(self.parse_node_block("'@else'")?);
                break;
            }
        }

        Ok(IfDirective {
            condition,
            then_branch,
            else_if_branches,
            else_branch,
            span: if_tok.span,
        })
    }

    fn parse_for_directive(&mut self) -> UiResult<ForDirective> {
        let for_tok = self.expect_directive(DirectiveKind::For)?;
        let lparen = self.expect_token(TokenKind::LParen, "Expected '(' after '@for'")?;

        let (item, _) = self.expect_ident_or_contextual("Expected loop item variable in '@for'")?;

        let index = if matches!(self.lexer.peek_token()?.kind, TokenKind::Comma) {
            self.lexer.next_token()?; // consume ','
            Some(
                self.expect_ident_or_contextual("Expected index variable after ',' in '@for'")?
                    .0,
            )
        } else {
            None
        };

        self.expect_keyword(Keyword::In)?;
        let iterable = self.lexer.scan_balanced_until(lparen.span, ')')?;
        if iterable.source.is_empty() {
            return Err(UiError::new(
                lparen.span,
                "Expected iterable expression after 'in' in '@for'",
            ));
        }

        let body = self.parse_node_block("'@for'")?;
        Ok(ForDirective {
            item,
            index,
            iterable,
            body,
            span: for_tok.span,
        })
    }

    fn parse_when_directive(&mut self) -> UiResult<WhenDirective> {
        let when_tok = self.expect_directive(DirectiveKind::When)?;
        let lparen = self.expect_token(TokenKind::LParen, "Expected '(' after '@when'")?;
        let subject = self.lexer.scan_balanced_until(lparen.span, ')')?;
        if subject.source.is_empty() {
            return Err(UiError::new(
                lparen.span,
                "Expected subject expression inside '@when (...)'",
            ));
        }

        let open = self.expect_token(TokenKind::LBrace, "Expected '{' after '@when (...)'")?;
        let mut arms = Vec::new();

        loop {
            self.skip_doc_comments()?;
            let next = self.lexer.peek_token()?;
            match next.kind {
                TokenKind::RBrace => {
                    self.lexer.next_token()?;
                    break;
                }
                TokenKind::Eof => {
                    return Err(UiError::new(
                        open.span,
                        "Unterminated '@when' block: expected '}'",
                    ));
                }
                _ => {
                    let (pattern, guard, arm_span) = self.lexer.scan_when_arm_header()?;
                    let body = self.parse_node()?;
                    if matches!(self.lexer.peek_token()?.kind, TokenKind::Comma) {
                        self.lexer.next_token()?;
                    }
                    arms.push(WhenArm {
                        pattern,
                        guard,
                        body,
                        span: arm_span,
                    });
                }
            }
        }

        Ok(WhenDirective {
            subject,
            arms,
            span: when_tok.span,
        })
    }

    fn parse_slot_directive(&mut self) -> UiResult<SlotDirective> {
        let slot_tok = self.expect_directive(DirectiveKind::Slot)?;

        let name = if matches!(self.lexer.peek_token()?.kind, TokenKind::LParen) {
            let lparen = self.lexer.next_token()?;
            let (arg_name, arg_span) =
                self.expect_ident_or_contextual("Expected 'name' argument inside '@slot (...)'")?;
            if arg_name != "name" {
                return Err(UiError::new(
                    arg_span,
                    format!("Unknown '@slot' argument '{arg_name}' (expected 'name')"),
                ));
            }
            self.expect_token(TokenKind::Colon, "Expected ':' after 'name' in '@slot'")?;
            let val_tok = self.lexer.next_token()?;
            let slot_name = match val_tok.kind {
                TokenKind::String(s) => s,
                other => {
                    return Err(UiError::new(
                        val_tok.span,
                        format!(
                            "Expected string literal for '@slot' name, found {}",
                            other.describe()
                        ),
                    ));
                }
            };
            if matches!(self.lexer.peek_token()?.kind, TokenKind::Comma) {
                self.lexer.next_token()?;
            }
            self.expect_token(
                TokenKind::RParen,
                &format!(
                    "Expected ')' to close '@slot' arguments opened at {}:{}",
                    lparen.span.line, lparen.span.column
                ),
            )?;
            Some(slot_name)
        } else {
            None
        };

        let children = if matches!(self.lexer.peek_token()?.kind, TokenKind::LBrace) {
            self.parse_node_block("'@slot'")?
        } else {
            Vec::new()
        };

        Ok(SlotDirective {
            name,
            children,
            span: slot_tok.span,
        })
    }

    fn parse_fragment_directive(&mut self) -> UiResult<FragmentDirective> {
        let frag_tok = self.expect_directive(DirectiveKind::Fragment)?;

        let key = if matches!(self.lexer.peek_token()?.kind, TokenKind::LParen) {
            self.lexer.next_token()?; // '('
            let (arg_name, arg_span) = self
                .expect_ident_or_contextual("Expected 'key' argument inside '@fragment (...)'")?;
            if arg_name != "key" {
                return Err(UiError::new(
                    arg_span,
                    format!("Unknown '@fragment' argument '{arg_name}' (expected 'key')"),
                ));
            }
            self.expect_token(TokenKind::Colon, "Expected ':' after 'key' in '@fragment'")?;
            let key_val = self.parse_property_value()?;
            if matches!(self.lexer.peek_token()?.kind, TokenKind::Comma) {
                self.lexer.next_token()?;
            }
            self.expect_token(TokenKind::RParen, "Expected ')' after '@fragment' key")?;
            Some(key_val)
        } else {
            None
        };

        let children = self.parse_node_block("'@fragment'")?;
        Ok(FragmentDirective {
            key,
            children,
            span: frag_tok.span,
        })
    }

    fn parse_node_block(&mut self, context: &str) -> UiResult<Vec<Node>> {
        let open = self.expect_token(
            TokenKind::LBrace,
            &format!("Expected '{{' to open {context} body"),
        )?;
        let mut nodes = Vec::new();
        loop {
            self.skip_doc_comments()?;
            let next = self.lexer.peek_token()?;
            match next.kind {
                TokenKind::RBrace => {
                    self.lexer.next_token()?;
                    break;
                }
                TokenKind::Eof => {
                    return Err(UiError::new(
                        open.span,
                        format!("Unterminated {context} body: expected '}}'"),
                    ));
                }
                _ => {
                    nodes.push(self.parse_node()?);
                }
            }
        }
        Ok(nodes)
    }

    // -------------------------------------------------------------------------
    // Property Values, Objects, Arrays, Spreads, Bindings, and Lambdas
    // -------------------------------------------------------------------------

    fn parse_property_value(&mut self) -> UiResult<PropertyValue> {
        self.enter_depth()?;
        let result = self.parse_property_value_inner();
        self.depth -= 1;
        result
    }

    fn parse_property_value_inner(&mut self) -> UiResult<PropertyValue> {
        self.skip_doc_comments()?;
        let next = self.lexer.peek_token()?;

        match next.kind {
            TokenKind::String(_) => {
                let TokenKind::String(s) = self.lexer.next_token()?.kind else {
                    unreachable!("peeked String");
                };
                Ok(PropertyValue::String(s))
            }
            TokenKind::Int(_) => {
                let TokenKind::Int(n) = self.lexer.next_token()?.kind else {
                    unreachable!("peeked Int");
                };
                Ok(PropertyValue::Int(n))
            }
            TokenKind::BigInt(mag) => Err(UiError::new(
                next.span,
                format!("Integer literal {mag} out of range for 64-bit signed int"),
            )),
            TokenKind::Float(_) => {
                let TokenKind::Float(f) = self.lexer.next_token()?.kind else {
                    unreachable!("peeked Float");
                };
                Ok(PropertyValue::Float(f))
            }
            TokenKind::Minus => {
                let minus = self.lexer.next_token()?;
                let num = self.lexer.next_token()?;
                match num.kind {
                    TokenKind::Int(n) => Ok(PropertyValue::Int(-n)),
                    TokenKind::BigInt(mag) if mag == (i64::MAX as u64) + 1 => {
                        Ok(PropertyValue::Int(i64::MIN))
                    }
                    TokenKind::BigInt(mag) => Err(UiError::new(
                        minus.span,
                        format!("Integer literal -{mag} out of range for 64-bit signed int"),
                    )),
                    TokenKind::Float(f) => Ok(PropertyValue::Float(-f)),
                    other => Err(UiError::new(
                        num.span,
                        format!(
                            "Expected numeric literal after '-', found {}",
                            other.describe()
                        ),
                    )),
                }
            }
            TokenKind::Keyword(Keyword::True) => {
                self.lexer.next_token()?;
                Ok(PropertyValue::Bool(true))
            }
            TokenKind::Keyword(Keyword::False) => {
                self.lexer.next_token()?;
                Ok(PropertyValue::Bool(false))
            }
            TokenKind::Keyword(Keyword::Null) => {
                self.lexer.next_token()?;
                Ok(PropertyValue::Null)
            }
            TokenKind::LBrace => self.parse_object_literal(),
            TokenKind::LBracket => self.parse_array_literal(),
            TokenKind::DollarLBrace => {
                let open = self.lexer.next_token()?;
                let raw = self.lexer.scan_balanced_until(open.span, '}')?;
                if raw.source.is_empty() {
                    return Err(UiError::new(
                        open.span,
                        "Expected expression inside '${...}' binding",
                    ));
                }
                Ok(PropertyValue::Binding(raw))
            }
            TokenKind::TwoWay => {
                let arrow = self.lexer.next_token()?;
                let target = self.lexer.scan_two_way_target(arrow.span)?;
                let mut modifiers = Vec::new();
                while matches!(self.lexer.peek_token()?.kind, TokenKind::Pipe) {
                    self.lexer.next_token()?; // consume '|'
                    let (mod_name, mod_span) = self
                        .expect_ident_or_contextual("Expected binding modifier name after '|'")?;
                    let args = if matches!(self.lexer.peek_token()?.kind, TokenKind::LParen) {
                        let lparen = self.lexer.next_token()?;
                        self.lexer.scan_modifier_args(lparen.span)?
                    } else {
                        Vec::new()
                    };
                    modifiers.push(BindingModifier {
                        name: mod_name,
                        args,
                        span: mod_span,
                    });
                }
                Ok(PropertyValue::TwoWayBinding { target, modifiers })
            }
            TokenKind::Pipe | TokenKind::PipePipe => {
                let raw = self.lexer.scan_lambda_at_next_token()?;
                Ok(PropertyValue::Lambda(raw))
            }
            TokenKind::Ident(_) => {
                let saved = self.lexer.cursor();
                let first = self.lexer.next_token()?;
                if matches!(self.lexer.peek_token()?.kind, TokenKind::LBrace) {
                    self.lexer.restore(saved);
                    let elem = self.parse_element()?;
                    Ok(PropertyValue::Element(Box::new(elem)))
                } else {
                    let TokenKind::Ident(first_name) = first.kind else {
                        unreachable!("matched Ident");
                    };
                    let reference = self.finish_dotted_reference(first_name, first.span)?;
                    Ok(PropertyValue::Reference(reference))
                }
            }
            TokenKind::Keyword(kw) if kw.is_contextual_ident() => {
                let tok = self.lexer.next_token()?;
                let reference = self.finish_dotted_reference(kw.as_str().to_string(), tok.span)?;
                Ok(PropertyValue::Reference(reference))
            }
            _ => Err(UiError::new(
                next.span,
                format!("Expected property value, found {}", next.kind.describe()),
            )),
        }
    }

    fn finish_dotted_reference(&mut self, first: String, span: Span) -> UiResult<RawExpr> {
        let mut path = first;
        while matches!(self.lexer.peek_token()?.kind, TokenKind::Dot) {
            self.lexer.next_token()?; // consume '.'
            let (seg, _) =
                self.expect_ident_or_contextual("Expected member name after '.' in reference")?;
            path.push('.');
            path.push_str(&seg);
        }
        Ok(RawExpr::new(path, span))
    }

    fn parse_spread_expr(&mut self) -> UiResult<SpreadExpr> {
        let next = self.lexer.peek_token()?;
        match next.kind {
            TokenKind::DollarLBrace => {
                let open = self.lexer.next_token()?;
                let raw = self.lexer.scan_balanced_until(open.span, '}')?;
                if raw.source.is_empty() {
                    return Err(UiError::new(
                        open.span,
                        "Expected expression inside '...${...}' spread",
                    ));
                }
                Ok(SpreadExpr::Binding(raw))
            }
            TokenKind::Ident(_) => {
                let tok = self.lexer.next_token()?;
                let TokenKind::Ident(first) = tok.kind else {
                    unreachable!("matched Ident");
                };
                Ok(SpreadExpr::Reference(
                    self.finish_dotted_reference(first, tok.span)?,
                ))
            }
            TokenKind::Keyword(kw) if kw.is_contextual_ident() => {
                let tok = self.lexer.next_token()?;
                Ok(SpreadExpr::Reference(self.finish_dotted_reference(
                    kw.as_str().to_string(),
                    tok.span,
                )?))
            }
            _ => Err(UiError::new(
                next.span,
                format!(
                    "Expected identifier or '${{...}}' after '...', found {}",
                    next.kind.describe()
                ),
            )),
        }
    }

    fn parse_object_literal(&mut self) -> UiResult<PropertyValue> {
        let open = self.expect_token(TokenKind::LBrace, "Expected '{'")?;
        let mut entries = Vec::new();
        let mut unseparated_line: Option<usize> = None;

        loop {
            self.skip_doc_comments()?;
            let next = self.lexer.peek_token()?;
            match next.kind {
                TokenKind::RBrace => {
                    self.lexer.next_token()?;
                    break;
                }
                TokenKind::Eof => {
                    return Err(UiError::new(
                        open.span,
                        "Unterminated object literal: expected '}'",
                    ));
                }
                TokenKind::DotDotDot => {
                    if unseparated_line == Some(next.span.line) {
                        return Err(UiError::new(
                            next.span,
                            "Expected ',' or newline before spread entry in object literal",
                        ));
                    }
                    let dots = self.lexer.next_token()?;
                    let spread = self.parse_spread_expr()?;
                    entries.push(ObjectEntry::Spread {
                        spread,
                        span: dots.span,
                    });
                    unseparated_line = self.consume_prop_separator()?;
                }
                TokenKind::Ident(_) | TokenKind::String(_) => {
                    if unseparated_line == Some(next.span.line) {
                        return Err(UiError::new(
                            next.span,
                            "Expected ',' or newline between object entries",
                        ));
                    }
                    let key_tok = self.lexer.next_token()?;
                    let key = match key_tok.kind {
                        TokenKind::Ident(s) | TokenKind::String(s) => s,
                        _ => unreachable!("matched Ident or String"),
                    };
                    self.expect_token(TokenKind::Colon, "Expected ':' after object key")?;
                    let value = self.parse_property_value()?;
                    entries.push(ObjectEntry::Pair {
                        key,
                        value,
                        span: key_tok.span,
                    });
                    unseparated_line = self.consume_prop_separator()?;
                }
                TokenKind::Keyword(kw) if kw.is_contextual_ident() => {
                    if unseparated_line == Some(next.span.line) {
                        return Err(UiError::new(
                            next.span,
                            "Expected ',' or newline between object entries",
                        ));
                    }
                    let key_tok = self.lexer.next_token()?;
                    self.expect_token(TokenKind::Colon, "Expected ':' after object key")?;
                    let value = self.parse_property_value()?;
                    entries.push(ObjectEntry::Pair {
                        key: kw.as_str().to_string(),
                        value,
                        span: key_tok.span,
                    });
                    unseparated_line = self.consume_prop_separator()?;
                }
                _ => {
                    return Err(UiError::new(
                        next.span,
                        format!(
                            "Expected object key, '...', or '}}', found {}",
                            next.kind.describe()
                        ),
                    ));
                }
            }
        }

        Ok(PropertyValue::Object(entries))
    }

    fn parse_array_literal(&mut self) -> UiResult<PropertyValue> {
        let open = self.expect_token(TokenKind::LBracket, "Expected '['")?;
        let mut items = Vec::new();
        let mut unseparated_line: Option<usize> = None;

        loop {
            self.skip_doc_comments()?;
            let next = self.lexer.peek_token()?;
            match next.kind {
                TokenKind::RBracket => {
                    self.lexer.next_token()?;
                    break;
                }
                TokenKind::Eof => {
                    return Err(UiError::new(
                        open.span,
                        "Unterminated array literal: expected ']'",
                    ));
                }
                _ => {
                    if unseparated_line == Some(next.span.line) {
                        return Err(UiError::new(
                            next.span,
                            "Expected ',' or newline between array elements",
                        ));
                    }
                    items.push(self.parse_property_value()?);
                    unseparated_line = self.consume_prop_separator()?;
                }
            }
        }

        Ok(PropertyValue::Array(items))
    }

    // -------------------------------------------------------------------------
    // Helpers
    // -------------------------------------------------------------------------

    fn enter_depth(&mut self) -> UiResult<()> {
        if self.depth >= MAX_PARSE_DEPTH {
            return Err(UiError::new(
                self.lexer.span(),
                "Maximum nesting depth exceeded",
            ));
        }
        self.depth += 1;
        Ok(())
    }

    fn collect_doc_comments(&mut self) -> UiResult<Option<String>> {
        let mut lines = Vec::new();
        while matches!(self.lexer.peek_token()?.kind, TokenKind::DocComment(_)) {
            let tok = self.lexer.next_token()?;
            if let TokenKind::DocComment(line) = tok.kind {
                lines.push(line);
            }
        }
        if lines.is_empty() {
            Ok(None)
        } else {
            Ok(Some(lines.join("\n")))
        }
    }

    fn skip_doc_comments(&mut self) -> UiResult<()> {
        while matches!(self.lexer.peek_token()?.kind, TokenKind::DocComment(_)) {
            self.lexer.next_token()?;
        }
        Ok(())
    }

    fn consume_optional_semicolon(&mut self) -> UiResult<()> {
        if matches!(self.lexer.peek_token()?.kind, TokenKind::Semicolon) {
            self.lexer.next_token()?;
        }
        Ok(())
    }

    fn consume_optional_entry_sep(&mut self) -> UiResult<()> {
        if matches!(
            self.lexer.peek_token()?.kind,
            TokenKind::Comma | TokenKind::Semicolon
        ) {
            self.lexer.next_token()?;
        }
        Ok(())
    }

    fn expect_token(&mut self, expected: TokenKind, message: &str) -> UiResult<Token> {
        self.skip_doc_comments()?;
        let tok = self.lexer.next_token()?;
        if tok.kind == expected {
            Ok(tok)
        } else {
            Err(UiError::new(
                tok.span,
                format!("{message}, found {}", tok.kind.describe()),
            ))
        }
    }

    fn expect_keyword(&mut self, expected: Keyword) -> UiResult<Token> {
        self.skip_doc_comments()?;
        let tok = self.lexer.next_token()?;
        if tok.kind == TokenKind::Keyword(expected) {
            Ok(tok)
        } else {
            Err(UiError::new(
                tok.span,
                format!(
                    "Expected keyword '{}', found {}",
                    expected.as_str(),
                    tok.kind.describe()
                ),
            ))
        }
    }

    fn expect_directive(&mut self, expected: DirectiveKind) -> UiResult<Token> {
        self.skip_doc_comments()?;
        let tok = self.lexer.next_token()?;
        if tok.kind == TokenKind::Directive(expected) {
            Ok(tok)
        } else {
            Err(UiError::new(
                tok.span,
                format!(
                    "Expected directive '@{}', found {}",
                    expected.as_str(),
                    tok.kind.describe()
                ),
            ))
        }
    }

    fn expect_ident(&mut self, message: &str) -> UiResult<(String, Span)> {
        self.skip_doc_comments()?;
        let tok = self.lexer.next_token()?;
        match tok.kind {
            TokenKind::Ident(name) => Ok((name, tok.span)),
            other => Err(UiError::new(
                tok.span,
                format!("{message}, found {}", other.describe()),
            )),
        }
    }

    fn expect_ident_or_contextual(&mut self, message: &str) -> UiResult<(String, Span)> {
        self.skip_doc_comments()?;
        let tok = self.lexer.next_token()?;
        match tok.kind {
            TokenKind::Ident(name) => Ok((name, tok.span)),
            TokenKind::Keyword(kw) if kw.is_contextual_ident() => {
                Ok((kw.as_str().to_string(), tok.span))
            }
            other => Err(UiError::new(
                tok.span,
                format!("{message}, found {}", other.describe()),
            )),
        }
    }
}

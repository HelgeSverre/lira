//! Shared token classification, spacing, indentation, and wrapping engine for
//! `.li` and `.liui` formatting.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::scanner::{Item, ItemKind, ScanMode};
use crate::FormatConfig;

/// Disambiguated syntactic role attached to each scanned [`Item`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Role {
    Normal,
    /// `<` starting a generic parameter or type-argument list.
    GenericOpen,
    /// `>` (or `>>`/`>>>` in `.liui` nested types) closing generic args.
    GenericClose,
    /// Opening `|` of a lambda parameter list (`|x: int|`).
    LambdaPipeOpen,
    /// Closing `|` of a lambda parameter list (`|x: int|`).
    LambdaPipeClose,
    /// Prefix unary operator (`-`, `!`, `~`, `<-`, `++`, `--`).
    UnaryPrefix,
    /// Postfix operator (`++`, `--`, `?`).
    Postfix,
    /// `{` in a selective import list (`import std.core.{abs, min}`).
    ImportLBrace,
    /// `}` matching an [`Role::ImportLBrace`].
    ImportRBrace,
    /// `}` closing a `.liui` `${...}` binding expression.
    DollarRBrace,
    /// Directive name immediately after `@` in `.liui` outside `script { ... }`.
    LiuiDirective,
    /// `{` immediately followed by `}` with no intervening trivia.
    EmptyLBrace,
    /// `}` immediately preceded by `{` with no intervening trivia.
    EmptyRBrace,
    /// `@` used in a match binding pattern (`x @ 42 => ...`), taking spaces on both sides.
    PatternAt,
}

/// An item annotated with its semantic [`Role`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Annotated<'a> {
    item: Item<'a>,
    role: Role,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BraceOrigin {
    Normal,
    Import,
    Dollar,
    Script,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DelimKind {
    Brace,
    Paren,
    Bracket,
    DollarBrace,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DelimEntry {
    kind: DelimKind,
    opened_at_indent: usize,
    body_indent: usize,
}

/// Format already-scanned items according to `mode` and `config`.
pub(crate) fn format_items(items: &[Item<'_>], mode: ScanMode, config: &FormatConfig) -> String {
    if items.iter().all(|it| it.kind == ItemKind::Newline) {
        return String::new();
    }

    let annotated = classify_items(items, mode);
    let mut lines = split_into_lines(&annotated);
    cuddle_else_lines(&mut lines, mode);
    let lines = normalize_blank_lines(lines);

    render_lines(&lines, mode, config)
}

// -----------------------------------------------------------------------------
// Pass 1: Semantic token classification
// -----------------------------------------------------------------------------

fn classify_items<'a>(items: &[Item<'a>], mode: ScanMode) -> Vec<Annotated<'a>> {
    let mut out: Vec<Annotated<'a>> = items
        .iter()
        .copied()
        .map(|item| Annotated {
            item,
            role: Role::Normal,
        })
        .collect();

    // Indices of all non-trivia tokens (code tokens only).
    let code: Vec<usize> = items
        .iter()
        .enumerate()
        .filter_map(|(idx, it)| (!it.kind.is_trivia()).then_some(idx))
        .collect();

    // 1. Brace origins (`Import`, `Dollar`, `Script`), `.liui` directives, and empty `{}`.
    let mut brace_stack: Vec<BraceOrigin> = Vec::new();
    let mut in_script_depth: usize = 0;

    for (ci, &idx) in code.iter().enumerate() {
        let kind = items[idx].kind;
        let prev = ci.checked_sub(1).map(|p| items[code[p]]);

        match kind {
            ItemKind::DollarLBrace => {
                brace_stack.push(BraceOrigin::Dollar);
            }
            ItemKind::LBrace => {
                if prev.is_some_and(|p| p.kind == ItemKind::Dot) {
                    out[idx].role = Role::ImportLBrace;
                    brace_stack.push(BraceOrigin::Import);
                } else if mode == ScanMode::Liui
                    && brace_stack.is_empty()
                    && prev.is_some_and(|p| p.kind == ItemKind::Ident && p.text == "script")
                {
                    in_script_depth += 1;
                    brace_stack.push(BraceOrigin::Script);
                } else {
                    brace_stack.push(BraceOrigin::Normal);
                }
            }
            ItemKind::RBrace => match brace_stack.pop() {
                Some(BraceOrigin::Import) => out[idx].role = Role::ImportRBrace,
                Some(BraceOrigin::Dollar) => out[idx].role = Role::DollarRBrace,
                Some(BraceOrigin::Script) => {
                    in_script_depth = in_script_depth.saturating_sub(1);
                }
                Some(BraceOrigin::Normal) | None => {}
            },
            ItemKind::At => {
                if let Some(prev_idx) = ci.checked_sub(1).map(|p| code[p]) {
                    let prev_item = items[prev_idx];
                    if !has_newline_between(items, prev_idx, idx)
                        && prev_item.kind == ItemKind::Ident
                        && is_value_ending_ident(prev_item.text)
                    {
                        out[idx].role = Role::PatternAt;
                    }
                }
            }
            ItemKind::Ident
                if mode == ScanMode::Liui
                    && in_script_depth == 0
                    && prev.is_some_and(|p| p.kind == ItemKind::At)
                    && is_liui_directive_name(items[idx].text) =>
            {
                out[idx].role = Role::LiuiDirective;
            }
            _ => {}
        }
    }

    // Mark adjacent `{}` with no intervening trivia or comments.
    for idx in 0..items.len().saturating_sub(1) {
        if items[idx].kind == ItemKind::LBrace
            && items[idx + 1].kind == ItemKind::RBrace
            && out[idx].role == Role::Normal
            && out[idx + 1].role == Role::Normal
        {
            out[idx].role = Role::EmptyLBrace;
            out[idx + 1].role = Role::EmptyRBrace;
        }
    }

    // 2. Generic angle brackets (`<...>`).
    classify_generics(&code, items, &mut out, mode);

    // 3. Lambda pipe pairs (`|params|`).
    classify_lambda_pipes(&code, items, &mut out);

    // 4. Unary prefix and postfix operators (`-`, `!`, `~`, `<-`, `++`, `--`, `?`).
    classify_unary_and_postfix(&code, items, &mut out);

    out
}

fn is_liui_directive_name(name: &str) -> bool {
    matches!(
        name,
        "if" | "else" | "for" | "when" | "slot" | "fragment" | "enter" | "exit"
    )
}

fn is_decl_keyword(text: &str) -> bool {
    matches!(
        text,
        "fn" | "struct" | "class" | "enum" | "trait" | "interface" | "type"
    )
}

fn is_value_ending_ident(text: &str) -> bool {
    !matches!(
        text,
        "let"
            | "var"
            | "const"
            | "fn"
            | "extern"
            | "class"
            | "struct"
            | "enum"
            | "interface"
            | "impl"
            | "trait"
            | "import"
            | "export"
            | "mod"
            | "type"
            | "pub"
            | "priv"
            | "static"
            | "use"
            | "if"
            | "else"
            | "match"
            | "while"
            | "for"
            | "in"
            | "loop"
            | "break"
            | "continue"
            | "return"
            | "when"
            | "case"
            | "as"
            | "is"
            | "spawn"
            | "select"
            | "receive"
            | "async"
            | "await"
            | "try"
            | "catch"
            | "finally"
            | "throw"
            | "abstract"
            | "extends"
            | "mut"
            | "override"
            | "where"
    )
}

fn is_expr_ending(ann: Annotated<'_>) -> bool {
    match ann.item.kind {
        ItemKind::Number
        | ItemKind::StringLit
        | ItemKind::MultilineStringLit
        | ItemKind::CharLit
        | ItemKind::RParen
        | ItemKind::RBracket => true,
        ItemKind::Ident => is_value_ending_ident(ann.item.text),
        ItemKind::Question => true,
        ItemKind::PlusPlus | ItemKind::MinusMinus => ann.role == Role::Postfix,
        ItemKind::RBrace => ann.role == Role::DollarRBrace,
        _ => false,
    }
}

fn classify_generics(
    code: &[usize],
    items: &[Item<'_>],
    out: &mut [Annotated<'_>],
    mode: ScanMode,
) {
    let mut ci = 0;
    while ci < code.len() {
        let idx = code[ci];
        if items[idx].kind != ItemKind::Lt || out[idx].role != Role::Normal {
            ci += 1;
            continue;
        }

        let prev1 = ci.checked_sub(1).map(|p| items[code[p]]);
        let prev2 = ci.checked_sub(2).map(|p| items[code[p]]);

        let is_turbofish = prev1.is_some_and(|p| p.kind == ItemKind::ColonColon);
        let is_impl_generic = prev1.is_some_and(|p| p.kind == ItemKind::Ident && p.text == "impl");
        let is_decl_generic = prev1.is_some_and(|p| p.kind == ItemKind::Ident)
            && prev2.is_some_and(|p| p.kind == ItemKind::Ident && is_decl_keyword(p.text));
        let is_named_type_candidate = prev1.is_some_and(|p| {
            p.kind == ItemKind::Ident
                && is_value_ending_ident(p.text)
                && (p.text.chars().next().is_some_and(char::is_uppercase)
                    || prev2.is_some_and(|pp| {
                        matches!(
                            pp.kind,
                            ItemKind::Colon
                                | ItemKind::Arrow
                                | ItemKind::ColonColon
                                | ItemKind::LBracket
                                | ItemKind::Lt
                                | ItemKind::Comma
                                | ItemKind::LParen
                        ) || (pp.kind == ItemKind::Ident
                            && matches!(pp.text, "as" | "is" | "extends" | "impl" | "for"))
                    }))
        });

        let allow_bounds = is_impl_generic || is_decl_generic;
        if !(is_turbofish || is_impl_generic || is_decl_generic || is_named_type_candidate) {
            ci += 1;
            continue;
        }

        if let Some(close_ci) = match_generic_angles(
            code,
            items,
            ci,
            allow_bounds,
            is_turbofish,
            is_impl_generic || is_decl_generic,
            mode,
        ) {
            mark_generic_span(code, items, out, ci, close_ci, mode);
            ci = close_ci + 1;
        } else {
            ci += 1;
        }
    }
}

/// Check whether `code[open_ci]` (`<`) opens a syntactically valid generic
/// parameter/argument list, returning the `code` index of its closing `>` (or
/// `>>`/`>>>` in `.liui`).
fn match_generic_angles(
    code: &[usize],
    items: &[Item<'_>],
    open_ci: usize,
    allow_bounds: bool,
    is_turbofish: bool,
    is_decl: bool,
    mode: ScanMode,
) -> Option<usize> {
    let mut depth = 1usize;
    let mut paren_depth = 0usize;
    let mut bracket_depth = 0usize;
    let mut ci = open_ci + 1;
    let mut seen_any = false;

    while ci < code.len() {
        let item = items[code[ci]];
        match item.kind {
            ItemKind::Lt => {
                depth += 1;
                seen_any = true;
            }
            ItemKind::Gt => {
                depth -= 1;
                if depth == 0 {
                    if !seen_any || paren_depth != 0 || bracket_depth != 0 {
                        return None;
                    }
                    return valid_generic_follower(code, items, ci, is_turbofish, is_decl)
                        .then_some(ci);
                }
            }
            ItemKind::GtGt if mode == ScanMode::Liui && depth >= 2 => {
                depth -= 2;
                if depth == 0 {
                    if !seen_any || paren_depth != 0 || bracket_depth != 0 {
                        return None;
                    }
                    return valid_generic_follower(code, items, ci, is_turbofish, is_decl)
                        .then_some(ci);
                }
            }
            ItemKind::GtGtGt if mode == ScanMode::Liui && depth >= 3 => {
                depth -= 3;
                if depth == 0 {
                    if !seen_any || paren_depth != 0 || bracket_depth != 0 {
                        return None;
                    }
                    return valid_generic_follower(code, items, ci, is_turbofish, is_decl)
                        .then_some(ci);
                }
            }
            ItemKind::LParen => {
                paren_depth += 1;
                seen_any = true;
            }
            ItemKind::RParen => {
                if paren_depth == 0 {
                    return None;
                }
                paren_depth -= 1;
            }
            ItemKind::LBracket => {
                bracket_depth += 1;
                seen_any = true;
            }
            ItemKind::RBracket => {
                if bracket_depth == 0 {
                    return None;
                }
                bracket_depth -= 1;
            }
            ItemKind::Ident => {
                // Reject statement/expression keywords that cannot appear inside
                // a type list.
                if !is_type_compatible_ident(item.text) {
                    return None;
                }
                seen_any = true;
            }
            ItemKind::Comma
            | ItemKind::Question
            | ItemKind::Arrow
            | ItemKind::ColonColon
            | ItemKind::Dot => {
                seen_any = true;
            }
            ItemKind::Colon | ItemKind::Plus | ItemKind::Eq if allow_bounds => {
                seen_any = true;
            }
            _ => return None,
        }
        ci += 1;
    }

    None
}

fn is_type_compatible_ident(text: &str) -> bool {
    matches!(
        text,
        "int" | "float" | "bool" | "string" | "char" | "void" | "fn" | "Self" | "mut"
    ) || is_value_ending_ident(text)
}

fn valid_generic_follower(
    code: &[usize],
    items: &[Item<'_>],
    close_ci: usize,
    is_turbofish: bool,
    is_decl: bool,
) -> bool {
    let Some(&next_idx) = code.get(close_ci + 1) else {
        return true;
    };
    let next = items[next_idx];

    if is_turbofish {
        return matches!(
            next.kind,
            ItemKind::LParen | ItemKind::ColonColon | ItemKind::Dot
        );
    }

    // If there is a newline between `>` and the next token, it ended a line
    // cleanly (e.g. struct field type or `extern fn` return type).
    if has_newline_between(items, code[close_ci], next_idx) {
        return true;
    }

    if is_decl {
        return matches!(
            next.kind,
            ItemKind::LParen
                | ItemKind::LBrace
                | ItemKind::Colon
                | ItemKind::Eq
                | ItemKind::Arrow
                | ItemKind::Semicolon
                | ItemKind::Ident
        );
    }

    matches!(
        next.kind,
        ItemKind::Comma
            | ItemKind::RParen
            | ItemKind::RBracket
            | ItemKind::LBrace
            | ItemKind::RBrace
            | ItemKind::Gt
            | ItemKind::GtGt
            | ItemKind::GtGtGt
            | ItemKind::Question
            | ItemKind::Eq
            | ItemKind::Arrow
            | ItemKind::FatArrow
            | ItemKind::Semicolon
            | ItemKind::ColonColon
            | ItemKind::Colon
    ) || (next.kind == ItemKind::Ident && matches!(next.text, "where" | "for" | "extends"))
}

fn mark_generic_span(
    code: &[usize],
    items: &[Item<'_>],
    out: &mut [Annotated<'_>],
    open_ci: usize,
    close_ci: usize,
    mode: ScanMode,
) {
    for &idx in &code[open_ci..=close_ci] {
        match items[idx].kind {
            ItemKind::Lt => out[idx].role = Role::GenericOpen,
            ItemKind::Gt => out[idx].role = Role::GenericClose,
            ItemKind::GtGt | ItemKind::GtGtGt if mode == ScanMode::Liui => {
                out[idx].role = Role::GenericClose;
            }
            _ => {}
        }
    }
}

fn classify_lambda_pipes(code: &[usize], items: &[Item<'_>], out: &mut [Annotated<'_>]) {
    let mut ci = 0;
    while ci < code.len() {
        let idx = code[ci];
        if items[idx].kind != ItemKind::Pipe {
            ci += 1;
            continue;
        }

        // An opening lambda `|` cannot immediately follow an expression-ending
        // token on the same line (that's bitwise OR or a match OR-pattern).
        let preceded_by_expr = ci.checked_sub(1).is_some_and(|prev_ci| {
            let prev_idx = code[prev_ci];
            !has_newline_between(items, prev_idx, idx) && is_expr_ending(out[prev_idx])
        });
        if preceded_by_expr {
            ci += 1;
            continue;
        }

        if let Some(close_ci) = match_lambda_params(code, items, ci) {
            out[code[ci]].role = Role::LambdaPipeOpen;
            out[code[close_ci]].role = Role::LambdaPipeClose;
            ci = close_ci + 1;
        } else {
            ci += 1;
        }
    }
}

fn match_lambda_params(code: &[usize], items: &[Item<'_>], open_ci: usize) -> Option<usize> {
    let mut paren_depth = 0usize;
    let mut bracket_depth = 0usize;
    let mut angle_depth = 0usize;
    let mut ci = open_ci + 1;

    while ci < code.len() {
        let idx = code[ci];
        if has_newline_between(items, code[ci - 1], idx) {
            return None;
        }
        let item = items[idx];
        match item.kind {
            ItemKind::Pipe if paren_depth == 0 && bracket_depth == 0 && angle_depth == 0 => {
                // Ensure a lambda body (or return type `->`) follows.
                return code.get(ci + 1).is_some().then_some(ci);
            }
            ItemKind::LParen => paren_depth += 1,
            ItemKind::RParen => {
                if paren_depth == 0 {
                    return None;
                }
                paren_depth -= 1;
            }
            ItemKind::LBracket => bracket_depth += 1,
            ItemKind::RBracket => {
                if bracket_depth == 0 {
                    return None;
                }
                bracket_depth -= 1;
            }
            ItemKind::Lt => angle_depth += 1,
            ItemKind::Gt => {
                if angle_depth == 0 {
                    return None;
                }
                angle_depth -= 1;
            }
            ItemKind::Ident
            | ItemKind::Colon
            | ItemKind::Comma
            | ItemKind::Question
            | ItemKind::Arrow
            | ItemKind::ColonColon => {}
            _ => return None,
        }
        ci += 1;
    }

    None
}

fn classify_unary_and_postfix(code: &[usize], items: &[Item<'_>], out: &mut [Annotated<'_>]) {
    for (ci, &idx) in code.iter().enumerate() {
        let prev_expr_ending = ci.checked_sub(1).is_some_and(|prev_ci| {
            let prev_idx = code[prev_ci];
            let prev_ann = out[prev_idx];
            if has_newline_between(items, prev_idx, idx) && prev_ann.item.kind == ItemKind::RBrace {
                return false;
            }
            is_expr_ending(prev_ann)
        });

        match items[idx].kind {
            ItemKind::Bang | ItemKind::Tilde | ItemKind::LtMinus => {
                out[idx].role = Role::UnaryPrefix;
            }
            ItemKind::Minus => {
                if !prev_expr_ending {
                    out[idx].role = Role::UnaryPrefix;
                }
            }
            ItemKind::PlusPlus | ItemKind::MinusMinus => {
                let same_line_expr = ci.checked_sub(1).is_some_and(|prev_ci| {
                    let prev_idx = code[prev_ci];
                    !has_newline_between(items, prev_idx, idx) && is_expr_ending(out[prev_idx])
                });
                out[idx].role = if same_line_expr {
                    Role::Postfix
                } else {
                    Role::UnaryPrefix
                };
            }
            ItemKind::Question => {
                out[idx].role = Role::Postfix;
            }
            _ => {}
        }
    }
}

fn has_newline_between(items: &[Item<'_>], from_idx: usize, to_idx: usize) -> bool {
    if from_idx + 1 >= to_idx {
        return false;
    }
    items[(from_idx + 1)..to_idx]
        .iter()
        .any(|it| it.kind == ItemKind::Newline)
}

// -----------------------------------------------------------------------------
// Pass 2: Line grouping, cuddling `else`/`@else`, blank-line normalization
// -----------------------------------------------------------------------------

fn split_into_lines<'a>(items: &[Annotated<'a>]) -> Vec<Vec<Annotated<'a>>> {
    let mut lines: Vec<Vec<Annotated<'a>>> = Vec::new();
    let mut current: Vec<Annotated<'a>> = Vec::new();

    for &ann in items {
        if ann.item.kind == ItemKind::Newline {
            lines.push(core::mem::take(&mut current));
        } else {
            current.push(ann);
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }

    lines
}

/// Cuddle standalone `}` followed (with no intervening comments) by `else` /
/// `catch` / `finally` (in `.li`) or `@else` (in `.liui`) onto the same line.
fn cuddle_else_lines<'a>(lines: &mut Vec<Vec<Annotated<'a>>>, mode: ScanMode) {
    let mut i = 0;
    while i < lines.len() {
        let ends_with_rbrace = lines[i].last().is_some_and(|a| {
            a.item.kind == ItemKind::RBrace
                && !matches!(a.role, Role::ImportRBrace | Role::DollarRBrace)
        });
        if !ends_with_rbrace {
            i += 1;
            continue;
        }

        // Look ahead past empty lines (stop if a comment or other line appears).
        let mut j = i + 1;
        while j < lines.len() && lines[j].is_empty() {
            j += 1;
        }
        if j < lines.len() && starts_with_cuddled_clause(&lines[j], mode) {
            let next_line = lines.remove(j);
            // Remove any blank lines that were between `}` and `else`/`@else`.
            lines.drain((i + 1)..j);
            lines[i].extend(next_line);
            // Stay on `i` in case of chained `} else { ... }` on the same line.
            continue;
        }

        i += 1;
    }
}

fn starts_with_cuddled_clause(line: &[Annotated<'_>], mode: ScanMode) -> bool {
    match line {
        [first, ..]
            if first.item.kind == ItemKind::Ident
                && matches!(first.item.text, "else" | "catch" | "finally") =>
        {
            true
        }
        [first, second, ..]
            if mode == ScanMode::Liui
                && first.item.kind == ItemKind::At
                && second.item.kind == ItemKind::Ident
                && second.item.text == "else" =>
        {
            true
        }
        _ => false,
    }
}

/// Strip leading/trailing blank lines, collapse runs of >1 blank line to a
/// single blank line, and strip redundant blank lines immediately after `{` or
/// immediately before `}`.
fn normalize_blank_lines<'a>(lines: Vec<Vec<Annotated<'a>>>) -> Vec<Vec<Annotated<'a>>> {
    let mut out: Vec<Vec<Annotated<'a>>> = Vec::with_capacity(lines.len());

    for line in lines {
        if line.is_empty() {
            // Skip leading blank lines and consecutive blank lines.
            if out.is_empty() || out.last().is_some_and(Vec::is_empty) {
                continue;
            }
            // Skip blank line immediately after an opening block delimiter `{`.
            if out.last().is_some_and(|prev| line_opens_block_only(prev)) {
                continue;
            }
            out.push(line);
        } else {
            // Drop blank line immediately before a closing `}` line.
            if line_starts_with_rbrace(&line) && out.last().is_some_and(Vec::is_empty) {
                out.pop();
            }
            out.push(line);
        }
    }

    while out.last().is_some_and(Vec::is_empty) {
        out.pop();
    }

    out
}

fn line_opens_block_only(line: &[Annotated<'_>]) -> bool {
    let last_code = line.iter().rev().find(|a| !a.item.kind.is_trivia());
    last_code.is_some_and(|a| {
        a.item.kind == ItemKind::LBrace && !matches!(a.role, Role::EmptyLBrace | Role::ImportLBrace)
    })
}

fn line_starts_with_rbrace(line: &[Annotated<'_>]) -> bool {
    line.first().is_some_and(|a| {
        a.item.kind == ItemKind::RBrace
            && !matches!(
                a.role,
                Role::EmptyRBrace | Role::ImportRBrace | Role::DollarRBrace
            )
    })
}

// -----------------------------------------------------------------------------
// Pass 3: Indentation, inline spacing, multiline literals/comments, wrapping
// -----------------------------------------------------------------------------

fn render_lines(lines: &[Vec<Annotated<'_>>], mode: ScanMode, config: &FormatConfig) -> String {
    let mut out = String::new();
    let mut delim_stack: Vec<DelimEntry> = Vec::new();
    let mut prev_ended_continuation = false;

    for (line_idx, line) in lines.iter().enumerate() {
        if line.is_empty() {
            out.push('\n');
            continue;
        }

        // 1. Pop leading closing delimiters (`}`, `)`, `]`) before computing
        //    this line's indentation.
        let mut leading_closers = 0usize;
        let mut popped_indent: Option<usize> = None;

        for ann in line {
            let Some(close_kind) = closing_delim_kind(ann) else {
                break;
            };
            leading_closers += 1;
            if let Some(entry) = pop_matching_delim(&mut delim_stack, close_kind) {
                popped_indent = Some(entry.opened_at_indent);
            }
        }

        let base_indent = popped_indent
            .unwrap_or_else(|| delim_stack.last().map_or(0, |entry| entry.body_indent));

        let starts_continuation = leading_closers == 0 && line_starts_continuation(line);
        let is_comment_only = line.iter().all(|a| a.item.kind.is_trivia());
        let is_continuation = if leading_closers > 0 {
            false
        } else if is_comment_only {
            // Align comment with upcoming continuation line if it sits directly
            // before one.
            prev_ended_continuation
                || lines
                    .get(line_idx + 1)
                    .is_some_and(|next| !next.is_empty() && line_starts_continuation(next))
        } else {
            starts_continuation || prev_ended_continuation
        };

        let line_indent = base_indent + usize::from(is_continuation);

        // 2. Render this line (wrapping overly long comma-separated groups if
        //    needed while preserving semantics and idempotence).
        render_single_line(&mut out, line, line_indent, mode, config);
        out.push('\n');

        // 3. Update delimiter stack for the remainder of the line (after
        //    leading closers). All openers remaining unclosed at EOL share
        //    `opened_at_indent = line_indent` and `body_indent = line_indent + 1`,
        //    so `batch(|| {` indents its body by 1 level instead of 2!
        let mut opened_on_line: Vec<DelimKind> = Vec::new();
        for ann in &line[leading_closers..] {
            if let Some(open_kind) = opening_delim_kind(ann) {
                opened_on_line.push(open_kind);
            } else if let Some(close_kind) = closing_delim_kind(ann) {
                if let Some(pos) = opened_on_line.iter().rposition(|&k| k == close_kind) {
                    opened_on_line.remove(pos);
                } else {
                    let _ = pop_matching_delim(&mut delim_stack, close_kind);
                }
            }
        }
        for open_kind in opened_on_line {
            delim_stack.push(DelimEntry {
                kind: open_kind,
                opened_at_indent: line_indent,
                body_indent: line_indent + 1,
            });
        }

        // 4. Track whether this line ended with a binary/continuation operator
        //    that expects the next line to be indented as a continuation.
        if !is_comment_only {
            prev_ended_continuation = line_ends_continuation(line);
        }
    }

    out
}

fn opening_delim_kind(ann: &Annotated<'_>) -> Option<DelimKind> {
    if ann.role == Role::EmptyLBrace {
        return None;
    }
    match ann.item.kind {
        ItemKind::LBrace => Some(DelimKind::Brace),
        ItemKind::LParen => Some(DelimKind::Paren),
        ItemKind::LBracket => Some(DelimKind::Bracket),
        ItemKind::DollarLBrace => Some(DelimKind::DollarBrace),
        _ => None,
    }
}

fn closing_delim_kind(ann: &Annotated<'_>) -> Option<DelimKind> {
    if ann.role == Role::EmptyRBrace {
        return None;
    }
    match ann.item.kind {
        ItemKind::RBrace if ann.role == Role::DollarRBrace => Some(DelimKind::DollarBrace),
        ItemKind::RBrace => Some(DelimKind::Brace),
        ItemKind::RParen => Some(DelimKind::Paren),
        ItemKind::RBracket => Some(DelimKind::Bracket),
        _ => None,
    }
}

fn pop_matching_delim(stack: &mut Vec<DelimEntry>, close_kind: DelimKind) -> Option<DelimEntry> {
    let pos = stack.iter().rposition(|entry| entry.kind == close_kind)?;
    let entry = stack[pos];
    stack.truncate(pos);
    Some(entry)
}

fn line_starts_continuation(line: &[Annotated<'_>]) -> bool {
    let Some(first) = line.iter().find(|a| !a.item.kind.is_trivia()) else {
        return false;
    };
    if first.role == Role::UnaryPrefix || first.role == Role::LambdaPipeOpen {
        return false;
    }
    match first.item.kind {
        ItemKind::Dot
        | ItemKind::QuestionDot
        | ItemKind::Plus
        | ItemKind::Minus
        | ItemKind::Star
        | ItemKind::Slash
        | ItemKind::Percent
        | ItemKind::StarStar
        | ItemKind::EqEq
        | ItemKind::BangEq
        | ItemKind::Lt
        | ItemKind::Le
        | ItemKind::Gt
        | ItemKind::Ge
        | ItemKind::AmpAmp
        | ItemKind::PipePipe
        | ItemKind::Amp
        | ItemKind::Pipe
        | ItemKind::Caret
        | ItemKind::LtLt
        | ItemKind::GtGt
        | ItemKind::GtGtGt
        | ItemKind::QuestionQuestion => true,
        ItemKind::Ident => matches!(first.item.text, "as" | "is" | "where"),
        _ => false,
    }
}

fn line_ends_continuation(line: &[Annotated<'_>]) -> bool {
    let Some(last) = line.iter().rev().find(|a| !a.item.kind.is_trivia()) else {
        return false;
    };
    if matches!(
        last.role,
        Role::GenericClose | Role::LambdaPipeClose | Role::Postfix | Role::EmptyRBrace
    ) {
        return false;
    }
    match last.item.kind {
        ItemKind::Eq
        | ItemKind::PlusEq
        | ItemKind::MinusEq
        | ItemKind::StarEq
        | ItemKind::SlashEq
        | ItemKind::PercentEq
        | ItemKind::AmpEq
        | ItemKind::PipeEq
        | ItemKind::CaretEq
        | ItemKind::LtLtEq
        | ItemKind::GtGtEq
        | ItemKind::Plus
        | ItemKind::Minus
        | ItemKind::Star
        | ItemKind::Slash
        | ItemKind::Percent
        | ItemKind::StarStar
        | ItemKind::EqEq
        | ItemKind::BangEq
        | ItemKind::Lt
        | ItemKind::Le
        | ItemKind::Gt
        | ItemKind::Ge
        | ItemKind::AmpAmp
        | ItemKind::PipePipe
        | ItemKind::Amp
        | ItemKind::Pipe
        | ItemKind::Caret
        | ItemKind::LtLt
        | ItemKind::GtGt
        | ItemKind::GtGtGt
        | ItemKind::QuestionQuestion
        | ItemKind::Arrow
        | ItemKind::FatArrow
        | ItemKind::TwoWay
        | ItemKind::Dot
        | ItemKind::QuestionDot
        | ItemKind::Colon => true,
        ItemKind::Ident => matches!(last.item.text, "as" | "is" | "in" | "where"),
        _ => false,
    }
}

fn render_single_line(
    out: &mut String,
    line: &[Annotated<'_>],
    indent: usize,
    mode: ScanMode,
    config: &FormatConfig,
) {
    let rendered = render_tokens_flat(line, indent, config);

    // If the rendered line fits within `max_line_width`, or contains multi-line
    // tokens (multiline strings / block comments) or inline comments inside a
    // splittable group, emit it directly.
    if config.max_line_width == 0
        || rendered.contains('\n')
        || rendered.chars().count() <= config.max_line_width
    {
        out.push_str(&rendered);
        return;
    }

    // Attempt to wrap the outermost single-line comma-separated delimiter group
    // (`(...)`, `[...]`, or `{...}`) onto multiple lines.
    if let Some(wrapped) = try_wrap_comma_group(line, indent, mode, config) {
        out.push_str(&wrapped);
    } else {
        out.push_str(&rendered);
    }
}

fn push_indent(buf: &mut String, indent: usize, indent_width: usize) {
    for _ in 0..(indent * indent_width) {
        buf.push(' ');
    }
}

fn render_tokens_flat(line: &[Annotated<'_>], indent: usize, config: &FormatConfig) -> String {
    let mut buf = String::new();
    let indent_cols = indent * config.indent_width;
    push_indent(&mut buf, indent, config.indent_width);

    let mut prev: Option<Annotated<'_>> = None;
    for &ann in line {
        if let Some(p) = prev {
            if needs_space(p, ann) {
                buf.push(' ');
            }
        }
        match ann.item.kind {
            ItemKind::BlockComment if ann.item.text.contains('\n') => {
                let current_col = current_line_char_len(&buf);
                write_multiline_block_comment(
                    &mut buf,
                    ann.item.text,
                    ann.item.original_col,
                    current_col,
                );
            }
            ItemKind::MultilineStringLit if ann.item.text.contains('\n') => {
                write_multiline_string(&mut buf, ann.item.text, indent_cols, config.indent_width);
            }
            _ => {
                buf.push_str(ann.item.text);
            }
        }
        prev = Some(ann);
    }

    // Ensure no stray trailing spaces on single-line output.
    while buf.ends_with(' ') || buf.ends_with('\t') {
        buf.pop();
    }
    buf
}

fn current_line_char_len(buf: &str) -> usize {
    match buf.rfind('\n') {
        Some(pos) => buf[(pos + 1)..].chars().count(),
        None => buf.chars().count(),
    }
}

/// Preserve internal alignment of a multi-line `/* ... */` block comment while
/// shifting continuation lines by the exact delta between its original column
/// and its new column (strictly idempotent: delta is 0 on subsequent passes).
fn write_multiline_block_comment(
    buf: &mut String,
    text: &str,
    original_col: usize,
    new_col: usize,
) {
    let mut lines_iter = text.split('\n');
    if let Some(first) = lines_iter.next() {
        buf.push_str(first.trim_end_matches([' ', '\t', '\r']));
    }
    for raw_line in lines_iter {
        buf.push('\n');
        let cleaned = raw_line.trim_end_matches([' ', '\t', '\r']);
        if cleaned.is_empty() {
            continue;
        }
        let leading_spaces = cleaned.bytes().take_while(|&b| b == b' ').count();
        let rest = &cleaned[leading_spaces..];
        let adjusted_spaces = if new_col >= original_col {
            leading_spaces + (new_col - original_col)
        } else {
            leading_spaces.saturating_sub(original_col - new_col)
        };
        for _ in 0..adjusted_spaces {
            buf.push(' ');
        }
        buf.push_str(rest);
    }
}

/// Format a triple-quoted multiline string `"""..."""` while preserving the
/// exact dedented string value produced by `lira-ui::lexer::dedent_multiline`.
fn write_multiline_string(buf: &mut String, text: &str, indent_cols: usize, indent_width: usize) {
    // Only re-indent when opening `"""` is immediately followed by a newline
    // and closing `"""` sits on its own line (the standard dedented form).
    let inner = &text[3..(text.len() - 3)];
    let after_open = inner
        .strip_prefix("\r\n")
        .or_else(|| inner.strip_prefix('\n'));
    let Some(body) = after_open else {
        // Non-dedented first-line form: normalize CRLF only so runtime string
        // value cannot change.
        buf.push_str("\"\"\"");
        for (idx, part) in inner.split('\n').enumerate() {
            if idx > 0 {
                buf.push('\n');
            }
            buf.push_str(part.strip_suffix('\r').unwrap_or(part));
        }
        buf.push_str("\"\"\"");
        return;
    };

    let mut raw_lines: Vec<&str> = body
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect();

    let closing_on_own_line = raw_lines.len() > 1
        && raw_lines
            .last()
            .is_some_and(|l| l.chars().all(|c| c == ' ' || c == '\t'));
    if !closing_on_own_line {
        buf.push_str("\"\"\"\n");
        for (idx, part) in raw_lines.iter().enumerate() {
            if idx > 0 {
                buf.push('\n');
            }
            buf.push_str(part);
        }
        buf.push_str("\"\"\"");
        return;
    }

    raw_lines.pop(); // remove closing indent line

    let min_indent = raw_lines
        .iter()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.bytes().take_while(|&b| b == b' ' || b == b'\t').count())
        .min()
        .unwrap_or(0);

    let content_indent = indent_cols + indent_width;
    buf.push_str("\"\"\"");
    for line in raw_lines {
        buf.push('\n');
        if line.trim().is_empty() {
            continue;
        }
        let stripped = if line.len() >= min_indent
            && line.as_bytes()[..min_indent]
                .iter()
                .all(|&b| b == b' ' || b == b'\t')
        {
            &line[min_indent..]
        } else {
            line.trim_start_matches([' ', '\t'])
        };
        for _ in 0..content_indent {
            buf.push(' ');
        }
        buf.push_str(stripped);
    }
    buf.push('\n');
    for _ in 0..indent_cols {
        buf.push(' ');
    }
    buf.push_str("\"\"\"");
}

/// Attempt to wrap the outermost single-line comma-separated delimiter group
/// (`(...)`, `[...]`, or `{...}`) into multi-line form.
fn try_wrap_comma_group(
    line: &[Annotated<'_>],
    indent: usize,
    mode: ScanMode,
    config: &FormatConfig,
) -> Option<String> {
    // Separate optional trailing line comment so it remains attached to the
    // closing line.
    let (code_slice, trailing_comment) = match line.last() {
        Some(last) if last.item.kind == ItemKind::LineComment => {
            (&line[..(line.len() - 1)], Some(*last))
        }
        _ => (line, None),
    };

    // Do not split lines containing inline block comments inside the group.
    if code_slice
        .iter()
        .any(|a| a.item.kind == ItemKind::BlockComment)
    {
        return None;
    }

    // Find the first single-line balanced delimiter group that contains at least
    // one top-level comma (meaning >= 2 comma-separated items).
    let (open_idx, close_idx, comma_positions) = find_splittable_group(code_slice, mode)?;

    let prefix = &code_slice[..=open_idx];
    let suffix = &code_slice[close_idx..];

    // Partition items between `open_idx + 1` and `close_idx` on `comma_positions`.
    let mut segments: Vec<&[Annotated<'_>]> = Vec::new();
    let mut seg_start = open_idx + 1;
    for &comma_idx in &comma_positions {
        segments.push(&code_slice[seg_start..=comma_idx]);
        seg_start = comma_idx + 1;
    }
    if seg_start < close_idx {
        segments.push(&code_slice[seg_start..close_idx]);
    }

    let mut result = String::new();
    result.push_str(&render_tokens_flat(prefix, indent, config));
    for seg in segments {
        result.push('\n');
        let item_line = render_tokens_flat(seg, indent + 1, config);
        if item_line.chars().count() > config.max_line_width {
            if let Some(nested) = try_wrap_comma_group(seg, indent + 1, mode, config) {
                result.push_str(&nested);
                continue;
            }
        }
        result.push_str(&item_line);
    }
    result.push('\n');
    let mut closing_tokens = suffix.to_vec();
    if let Some(comment) = trailing_comment {
        closing_tokens.push(comment);
    }
    let closing_line = render_tokens_flat(&closing_tokens, indent, config);
    if closing_line.chars().count() > config.max_line_width {
        if let Some(nested_closing) = try_wrap_comma_group(&closing_tokens, indent, mode, config) {
            result.push_str(&nested_closing);
            return Some(result);
        }
    }
    result.push_str(&closing_line);
    Some(result)
}

fn find_splittable_group(
    tokens: &[Annotated<'_>],
    mode: ScanMode,
) -> Option<(usize, usize, Vec<usize>)> {
    for (open_idx, ann) in tokens.iter().enumerate() {
        let Some(open_kind) = opening_delim_kind(ann) else {
            continue;
        };
        // Never wrap `${...}` bindings on commas — those are expressions, not
        // parameter/argument lists.
        if open_kind == DelimKind::DollarBrace {
            continue;
        }
        // In `.liui`, avoid splitting `@for (item, idx in items)` headers.
        if mode == ScanMode::Liui
            && open_kind == DelimKind::Paren
            && open_idx > 0
            && tokens[open_idx - 1].role == Role::LiuiDirective
        {
            continue;
        }

        let mut stack = vec![open_kind];
        let mut commas = Vec::new();
        let mut found_close = None;

        for (i, tok) in tokens.iter().enumerate().skip(open_idx + 1) {
            if let Some(inner_open) = opening_delim_kind(tok) {
                stack.push(inner_open);
            } else if let Some(inner_close) = closing_delim_kind(tok) {
                if stack.last() == Some(&inner_close) {
                    stack.pop();
                    if stack.is_empty() {
                        found_close = Some(i);
                        break;
                    }
                } else {
                    break;
                }
            } else if stack.len() == 1 && tok.item.kind == ItemKind::Comma {
                commas.push(i);
            }
        }

        if let Some(close_idx) = found_close {
            // Only wrap when there are at least 2 items (at least one comma
            // followed by another item before the closing delimiter).
            let has_item_after_first_comma = commas
                .first()
                .is_some_and(|&first_comma| first_comma + 1 < close_idx);
            if !commas.is_empty() && has_item_after_first_comma {
                return Some((open_idx, close_idx, commas));
            }
        }
    }
    None
}

// -----------------------------------------------------------------------------
// Canonical spacing rules
// -----------------------------------------------------------------------------

fn needs_space(prev: Annotated<'_>, curr: Annotated<'_>) -> bool {
    // Hard safety guard: never let two adjacent tokens merge into a different
    // lexical token upon re-lexing (e.g. `> >` -> `>>`, `- -` -> `--`, `? .` -> `?.`).
    if would_merge_tokens(prev, curr) {
        return true;
    }

    // Comments
    if curr.item.kind == ItemKind::LineComment {
        return true;
    }
    if curr.item.kind == ItemKind::BlockComment {
        return !matches!(
            prev.item.kind,
            ItemKind::LParen | ItemKind::LBracket | ItemKind::DollarLBrace
        ) && prev.role != Role::ImportLBrace;
    }
    if prev.item.kind == ItemKind::BlockComment {
        return !matches!(
            curr.item.kind,
            ItemKind::RParen
                | ItemKind::RBracket
                | ItemKind::Comma
                | ItemKind::Semicolon
                | ItemKind::Dot
                | ItemKind::QuestionDot
        ) && !matches!(curr.role, Role::ImportRBrace | Role::DollarRBrace);
    }

    // Rule A: tokens that NEVER take a trailing space.
    if matches!(
        prev.role,
        Role::GenericOpen
            | Role::LambdaPipeOpen
            | Role::UnaryPrefix
            | Role::ImportLBrace
            | Role::EmptyLBrace
    ) {
        return false;
    }
    if matches!(
        prev.item.kind,
        ItemKind::LParen
            | ItemKind::LBracket
            | ItemKind::Dot
            | ItemKind::QuestionDot
            | ItemKind::ColonColon
            | ItemKind::DotDot
            | ItemKind::DotDotEq
            | ItemKind::DotDotDot
            | ItemKind::DollarLBrace
    ) || (prev.item.kind == ItemKind::At && prev.role != Role::PatternAt)
    {
        return false;
    }

    // Rule B: tokens that NEVER take a leading space.
    if matches!(
        curr.role,
        Role::GenericOpen
            | Role::GenericClose
            | Role::LambdaPipeClose
            | Role::Postfix
            | Role::ImportLBrace
            | Role::ImportRBrace
            | Role::DollarRBrace
            | Role::EmptyRBrace
    ) {
        return false;
    }
    if matches!(
        curr.item.kind,
        ItemKind::RParen
            | ItemKind::RBracket
            | ItemKind::Comma
            | ItemKind::Semicolon
            | ItemKind::Colon
            | ItemKind::ColonColon
            | ItemKind::Dot
            | ItemKind::QuestionDot
            | ItemKind::DotDot
            | ItemKind::DotDotEq
    ) {
        return false;
    }

    // Opening `(`: space after control/statement keywords, `.liui` directives,
    // operators, punctuation, and `{`; NO space after function/method/attr
    // names, `fn`, `>`, `)`, `]`.
    if curr.item.kind == ItemKind::LParen {
        if prev.role == Role::LiuiDirective {
            return true;
        }
        if prev.role == Role::GenericClose {
            return false;
        }
        return match prev.item.kind {
            ItemKind::Ident => is_space_before_lparen_keyword(prev.item.text),
            ItemKind::RParen | ItemKind::RBracket | ItemKind::Number | ItemKind::StringLit => false,
            _ => true,
        };
    }

    // Opening `[`: no space for indexing (`arr[i]`, `m["k"]`, `f()[0]`), space
    // after keywords, `:`, `=`, `,`, operators, etc.
    if curr.item.kind == ItemKind::LBracket {
        return !is_expr_ending(prev);
    }

    // Opening `{` (non-import): space before `{` unless preceded by `(` or `[`
    // (handled by Rule A).
    if curr.item.kind == ItemKind::LBrace {
        return true;
    }

    // Everything else takes a single space (including single-line `{ x }`,
    // binary/assignment operators, arrows, keywords, identifiers, literals, `||`).
    true
}

fn is_space_before_lparen_keyword(text: &str) -> bool {
    matches!(
        text,
        "if" | "else"
            | "while"
            | "for"
            | "match"
            | "return"
            | "in"
            | "as"
            | "is"
            | "when"
            | "case"
            | "catch"
            | "throw"
            | "spawn"
            | "let"
            | "var"
            | "const"
            | "select"
    )
}

fn would_merge_tokens(prev: Annotated<'_>, curr: Annotated<'_>) -> bool {
    matches!(
        (prev.item.kind, curr.item.kind),
        (ItemKind::Gt, ItemKind::Gt | ItemKind::GtGt | ItemKind::Eq)
            | (
                ItemKind::Minus,
                ItemKind::Minus | ItemKind::MinusMinus | ItemKind::Eq | ItemKind::Gt
            )
            | (
                ItemKind::Plus,
                ItemKind::Plus | ItemKind::PlusPlus | ItemKind::Eq
            )
            | (
                ItemKind::Question,
                ItemKind::Dot
                    | ItemKind::Question
                    | ItemKind::QuestionDot
                    | ItemKind::QuestionQuestion
            )
            | (
                ItemKind::Pipe,
                ItemKind::Pipe | ItemKind::PipePipe | ItemKind::Eq
            )
            | (ItemKind::Lt, ItemKind::Lt | ItemKind::Minus | ItemKind::Eq)
            | (
                ItemKind::Dot,
                ItemKind::Dot | ItemKind::DotDot | ItemKind::DotDotEq | ItemKind::DotDotDot
            )
            | (
                ItemKind::Slash,
                ItemKind::Slash | ItemKind::Star | ItemKind::Eq
            )
            | (ItemKind::Colon, ItemKind::Colon | ItemKind::ColonColon)
            | (ItemKind::Bang, ItemKind::Eq | ItemKind::EqEq)
            | (ItemKind::Eq, ItemKind::Eq | ItemKind::Gt)
    )
}

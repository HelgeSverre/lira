//! Conservative Imported-Module Dead-Code Elimination (DCE)
//!
//! `ModuleLoader` merges imported stdlib and library modules into a single AST
//! alongside the root source file. This pass prunes unreachable imported
//! declarations (`file_index > 0`) before bytecode emission using a worklist
//! fixed-point rooted at:
//!
//! 1. **All statements in the root file** (`file_index == 0`), unconditionally.
//!    Embedders rely on `VM::lookup_function` and `VM::lookup_global` to call
//!    top-level user functions and inspect top-level globals even when they are
//!    not directly invoked from top-level code.
//! 2. Any non-declaration imported statement or imported binding whose
//!    initializer may have observable side effects.
//!
//! Soundness invariants:
//! - Transitive dependencies across functions, extern functions, constants,
//!   variables, structs, classes (including inheritance chains and interfaces),
//!   enums, interfaces, traits, type aliases, impl blocks, default parameter
//!   expressions, and `SemanticTables` resolved types are preserved.
//! - Built-in / primitive / array / tuple / channel `impl` blocks are retained
//!   whenever any method name they define appears in a reachable `FieldAccess`,
//!   `OptionalAccess`, `MethodCall`, `InterfaceDecl`, `TraitDecl`, or resolved
//!   call/field entry.
//! - Whenever any reachable class is `@reactive` (directly or inherited) or any
//!   reachable code references a `std.reactive` symbol, all internal reactive
//!   runtime declarations (`__rx_*`, `__RX_*`, `__lira_reactive_*`) are marked
//!   reachable so compiler-injected reactive hooks always remain intact.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use crate::ast::*;
use crate::checker::Type;
use crate::collections::{HashMap, HashSet};
use crate::ids::NodeId;
use crate::sema::{CallResolution, SemanticTables};

/// Extract the compilation-unit file index from a `NodeId` (`0` = root file,
/// `1+` = imported module).
#[inline]
fn file_index(id: NodeId) -> u32 {
    (id.0 >> 32) as u32
}

#[inline]
fn is_root_statement(stmt: &Statement) -> bool {
    file_index(stmt.id) == 0
}

#[inline]
fn is_reactive_internal_name(name: &str) -> bool {
    name.starts_with("__rx_") || name.starts_with("__RX_") || name.starts_with("__lira_reactive_")
}

#[inline]
fn is_reactive_trigger_symbol(name: &str) -> bool {
    is_reactive_internal_name(name)
        || matches!(
            name,
            "signal"
                | "computed"
                | "effect"
                | "batch"
                | "untrack"
                | "reactive_version"
                | "on_reactive_dirty"
                | "off_reactive_dirty"
                | "Signal"
                | "Computed"
                | "Effect"
        )
}

fn is_builtin_impl_type(canonical_owner: &str) -> bool {
    if canonical_owner.starts_with('[')
        || canonical_owner.starts_with('(')
        || canonical_owner.ends_with('?')
        || canonical_owner.starts_with("fn(")
    {
        return true;
    }
    matches!(
        canonical_owner,
        "int"
            | "int8"
            | "int16"
            | "int32"
            | "int64"
            | "uint8"
            | "uint16"
            | "uint32"
            | "uint64"
            | "byte"
            | "float"
            | "bool"
            | "string"
            | "char"
            | "null"
            | "void"
            | "any"
            | "array"
            | "Array"
            | "List"
            | "Channel"
            | "Result"
            | "Map"
    )
}

fn type_expr_to_name_string(type_expr: &TypeExpr) -> String {
    match &type_expr.kind {
        TypeExprKind::Named(name) => name.clone(),
        TypeExprKind::Generic { name, .. } => name.clone(),
        TypeExprKind::Optional(inner) => format!("{}?", type_expr_to_name_string(inner)),
        TypeExprKind::Array(inner) => format!("[{}]", type_expr_to_name_string(inner)),
        TypeExprKind::Tuple(types) => {
            let parts: Vec<String> = types.iter().map(type_expr_to_name_string).collect();
            format!("({})", parts.join(", "))
        }
        TypeExprKind::Function {
            params,
            return_type,
        } => {
            let param_strs: Vec<String> = params.iter().map(type_expr_to_name_string).collect();
            format!(
                "fn({}) -> {}",
                param_strs.join(", "),
                type_expr_to_name_string(return_type)
            )
        }
        TypeExprKind::Result { ok_type, err_type } => {
            format!(
                "Result<{}, {}>",
                type_expr_to_name_string(ok_type),
                type_expr_to_name_string(err_type)
            )
        }
        TypeExprKind::Path(parts) => parts.join("::"),
        TypeExprKind::Infer => "any".to_string(),
    }
}

fn canonical_owner(aliases: &HashMap<String, String>, type_name: &str, depth: usize) -> String {
    if depth >= 32 {
        return type_name.to_string();
    }
    if let (Some(inner), true) = (type_name.strip_prefix('['), type_name.ends_with(']')) {
        return format!(
            "[{}]",
            canonical_owner(aliases, &inner[..inner.len() - 1], depth + 1)
        );
    }
    if let Some(target) = aliases.get(type_name) {
        return canonical_owner(aliases, target, depth + 1);
    }
    match type_name {
        "byte" => "uint8".to_string(),
        _ => type_name.to_string(),
    }
}

fn collect_pattern_binding_names(pattern: &Pattern, out: &mut Vec<String>) {
    match &pattern.kind {
        PatternKind::Variable(name) => out.push(name.clone()),
        PatternKind::Binding { name, pattern } => {
            out.push(name.clone());
            collect_pattern_binding_names(pattern, out);
        }
        PatternKind::Tuple(elements) => {
            for element in elements {
                collect_pattern_binding_names(element, out);
            }
        }
        PatternKind::Struct { fields, .. } => {
            for (_, field_pat) in fields {
                collect_pattern_binding_names(field_pat, out);
            }
        }
        PatternKind::Constructor { fields, .. } => {
            for field in fields {
                collect_pattern_binding_names(field, out);
            }
        }
        PatternKind::Or(alternatives) => {
            if let Some(first) = alternatives.first() {
                collect_pattern_binding_names(first, out);
            }
        }
        PatternKind::Wildcard | PatternKind::Literal(_) | PatternKind::Range { .. } => {}
    }
}

/// Conservative purity check for imported `VarDecl` / `ConstDecl` initializers.
///
/// Pure initializers (literals, identifiers, arrays/tuples/maps/non-reactive
/// struct literals of pure subexpressions, pure unary/binary ops, ranges, and
/// lambdas) have no module-load side effects and are pruned unless referenced.
/// Any initializer that invokes a function/method, mutates state, or spawns a
/// fiber is treated as side-effecting and kept conservatively.
fn initializer_is_pure(expr: &Expression, sema: &SemanticTables) -> bool {
    match &expr.kind {
        ExpressionKind::IntLiteral(_)
        | ExpressionKind::FloatLiteral(_)
        | ExpressionKind::StringLiteral(_)
        | ExpressionKind::CharLiteral(_)
        | ExpressionKind::BoolLiteral(_)
        | ExpressionKind::Null
        | ExpressionKind::Identifier(_)
        | ExpressionKind::EnumVariant { .. }
        | ExpressionKind::Path { .. }
        | ExpressionKind::Lambda { .. } => true,
        ExpressionKind::Unary { op, operand } => {
            matches!(op, UnaryOp::Neg | UnaryOp::Not | UnaryOp::BitNot)
                && initializer_is_pure(operand, sema)
        }
        ExpressionKind::Binary { left, right, .. } => {
            initializer_is_pure(left, sema) && initializer_is_pure(right, sema)
        }
        ExpressionKind::Array(elements) | ExpressionKind::Tuple(elements) => {
            elements.iter().all(|e| initializer_is_pure(e, sema))
        }
        ExpressionKind::Map(entries) => entries
            .iter()
            .all(|(k, v)| initializer_is_pure(k, sema) && initializer_is_pure(v, sema)),
        ExpressionKind::StructLiteral { name, fields } => {
            // Constructing a `@reactive` class allocates a reactive ID in the
            // runtime table, which mutates global state.
            let is_reactive = name
                .as_deref()
                .is_some_and(|n| sema.reactive_classes.contains(n));
            !is_reactive && fields.iter().all(|(_, v)| initializer_is_pure(v, sema))
        }
        ExpressionKind::Range { start, end, .. } => {
            start.as_ref().is_none_or(|s| initializer_is_pure(s, sema))
                && end.as_ref().is_none_or(|e| initializer_is_pure(e, sema))
        }
        ExpressionKind::FieldAccess { object, .. }
        | ExpressionKind::OptionalAccess { object, .. } => initializer_is_pure(object, sema),
        ExpressionKind::Index { object, index } => {
            initializer_is_pure(object, sema) && initializer_is_pure(index, sema)
        }
        ExpressionKind::Cast { expr, .. } | ExpressionKind::TypeCheck { expr, .. } => {
            initializer_is_pure(expr, sema)
        }
        ExpressionKind::Call { .. }
        | ExpressionKind::MethodCall { .. }
        | ExpressionKind::Assign { .. }
        | ExpressionKind::CompoundAssign { .. }
        | ExpressionKind::Block(_)
        | ExpressionKind::IfExpr { .. }
        | ExpressionKind::Match { .. }
        | ExpressionKind::Spawn(_)
        | ExpressionKind::Select(_)
        | ExpressionKind::Try(_) => false,
    }
}

/// Filter `statements` to keep every root-file statement unconditionally plus
/// all imported declarations transitively reachable from them.
///
/// Preserves the exact relative order of retained statements.
pub(super) fn eliminate_dead_imports<'a>(
    statements: &'a [Statement],
    sema: &'a SemanticTables,
) -> Vec<&'a Statement> {
    // Fast path: single-file programs have no imported statements to prune.
    if statements.iter().all(is_root_statement) {
        return statements.iter().collect();
    }

    let mut state = ReachabilityState::new(statements, sema);
    state.run();
    statements
        .iter()
        .enumerate()
        .filter_map(|(idx, stmt)| state.kept[idx].then_some(stmt))
        .collect()
}

struct ReachabilityState<'a> {
    statements: &'a [Statement],
    sema: &'a SemanticTables,
    kept: Vec<bool>,
    worklist: Vec<usize>,
    type_aliases: HashMap<String, String>,
    /// Imported declaration indices keyed by declared symbol name.
    decl_by_name: HashMap<String, Vec<usize>>,
    /// Imported `ImplDecl` indices keyed by both raw and canonical owner name.
    impls_by_owner: HashMap<String, Vec<usize>>,
    /// Imported built-in/primitive/array/tuple/channel `ImplDecl` indices
    /// keyed by each method name defined inside the `impl` block.
    builtin_impls_by_method: HashMap<String, Vec<usize>>,
    /// Imported declarations belonging to the internal `std.reactive` runtime
    /// (`__rx_*`, `__RX_*`, `__lira_reactive_*`).
    reactive_internal_decls: Vec<usize>,
    /// Names already processed so repeated references are O(1).
    seen_symbols: HashSet<String>,
    seen_methods: HashSet<String>,
    reactive_activated: bool,
}

impl<'a> ReachabilityState<'a> {
    fn new(statements: &'a [Statement], sema: &'a SemanticTables) -> Self {
        let mut type_aliases = HashMap::new();
        for stmt in statements {
            if let StatementKind::TypeAlias { name, type_expr } = &stmt.kind {
                type_aliases.insert(name.clone(), type_expr_to_name_string(type_expr));
            }
        }

        let mut kept = vec![false; statements.len()];
        let mut worklist = Vec::new();
        let mut decl_by_name: HashMap<String, Vec<usize>> = HashMap::new();
        let mut impls_by_owner: HashMap<String, Vec<usize>> = HashMap::new();
        let mut builtin_impls_by_method: HashMap<String, Vec<usize>> = HashMap::new();
        let mut reactive_internal_decls = Vec::new();

        for (idx, stmt) in statements.iter().enumerate() {
            if is_root_statement(stmt) {
                kept[idx] = true;
                worklist.push(idx);
                continue;
            }

            match &stmt.kind {
                StatementKind::FnDecl { name, .. }
                | StatementKind::ExternFn { name, .. }
                | StatementKind::StructDecl { name, .. }
                | StatementKind::ClassDecl { name, .. }
                | StatementKind::EnumDecl { name, .. }
                | StatementKind::InterfaceDecl { name, .. }
                | StatementKind::TraitDecl { name, .. }
                | StatementKind::TypeAlias { name, .. } => {
                    decl_by_name.entry(name.clone()).or_default().push(idx);
                    if is_reactive_internal_name(name) {
                        reactive_internal_decls.push(idx);
                    }
                }
                StatementKind::ConstDecl {
                    name, initializer, ..
                } => {
                    decl_by_name.entry(name.clone()).or_default().push(idx);
                    if is_reactive_internal_name(name) {
                        reactive_internal_decls.push(idx);
                    }
                    if !initializer_is_pure(initializer, sema) {
                        kept[idx] = true;
                        worklist.push(idx);
                    }
                }
                StatementKind::VarDecl {
                    pattern,
                    initializer,
                    ..
                } => {
                    let mut names = Vec::new();
                    collect_pattern_binding_names(pattern, &mut names);
                    let mut is_internal = false;
                    for name in names {
                        if is_reactive_internal_name(&name) {
                            is_internal = true;
                        }
                        decl_by_name.entry(name).or_default().push(idx);
                    }
                    if is_internal {
                        reactive_internal_decls.push(idx);
                    }
                    if initializer
                        .as_ref()
                        .is_some_and(|init| !initializer_is_pure(init, sema))
                    {
                        kept[idx] = true;
                        worklist.push(idx);
                    }
                }
                StatementKind::ImplDecl {
                    type_name, methods, ..
                } => {
                    let canon = canonical_owner(&type_aliases, type_name, 0);
                    impls_by_owner
                        .entry(type_name.clone())
                        .or_default()
                        .push(idx);
                    if canon != *type_name {
                        impls_by_owner.entry(canon.clone()).or_default().push(idx);
                    }
                    if is_builtin_impl_type(&canon) {
                        for method in methods {
                            if let StatementKind::FnDecl { name, .. } = &method.kind {
                                builtin_impls_by_method
                                    .entry(name.clone())
                                    .or_default()
                                    .push(idx);
                            }
                        }
                    }
                }
                // Any non-declaration imported statement is retained conservatively.
                StatementKind::Expression(_)
                | StatementKind::Return(_)
                | StatementKind::If { .. }
                | StatementKind::While { .. }
                | StatementKind::For { .. }
                | StatementKind::Loop { .. }
                | StatementKind::Break(_)
                | StatementKind::Continue
                | StatementKind::Block(_) => {
                    kept[idx] = true;
                    worklist.push(idx);
                }
                StatementKind::Import { .. } | StatementKind::Use { .. } => {}
            }
        }

        Self {
            statements,
            sema,
            kept,
            worklist,
            type_aliases,
            decl_by_name,
            impls_by_owner,
            builtin_impls_by_method,
            reactive_internal_decls,
            seen_symbols: HashSet::new(),
            seen_methods: HashSet::new(),
            reactive_activated: false,
        }
    }

    fn run(&mut self) {
        while let Some(idx) = self.worklist.pop() {
            let stmt = &self.statements[idx];
            self.visit_statement(stmt);
        }
    }

    fn mark_stmt(&mut self, idx: usize) {
        if !self.kept[idx] {
            self.kept[idx] = true;
            self.worklist.push(idx);
        }
    }

    fn activate_reactive_runtime(&mut self) {
        if self.reactive_activated {
            return;
        }
        self.reactive_activated = true;
        let indices = self.reactive_internal_decls.clone();
        for idx in indices {
            self.mark_stmt(idx);
        }
    }

    fn mark_symbol(&mut self, name: &str) {
        if is_reactive_trigger_symbol(name) {
            self.activate_reactive_runtime();
        }

        if !self.seen_symbols.insert(name.to_string()) {
            return;
        }

        // If the name is wrapped in array brackets (e.g. `[MyStruct]`), mark
        // the element type name as well.
        if let (Some(inner), true) = (name.strip_prefix('['), name.ends_with(']')) {
            self.mark_symbol(&inner[..inner.len() - 1]);
        }
        // Strip generic arguments if a display name such as `List<int>` appears.
        if let Some(base) = name.split('<').next() {
            if base != name && !base.is_empty() {
                self.mark_symbol(base);
            }
        }
        // Split qualified names such as `Option::Some` or `mod::fn`.
        if name.contains("::") {
            for part in name.split("::") {
                if !part.is_empty() {
                    self.mark_symbol(part);
                }
            }
        }

        if let Some(indices) = self.decl_by_name.get(name).cloned() {
            for idx in indices {
                self.mark_stmt(idx);
            }
        }
        if let Some(indices) = self.impls_by_owner.get(name).cloned() {
            for idx in indices {
                self.mark_stmt(idx);
            }
        }

        let canon = canonical_owner(&self.type_aliases, name, 0);
        if canon != name {
            self.mark_symbol(&canon);
        }
    }

    fn mark_method_name(&mut self, method: &str) {
        if !self.seen_methods.insert(method.to_string()) {
            return;
        }
        if let Some(indices) = self.builtin_impls_by_method.get(method).cloned() {
            for idx in indices {
                self.mark_stmt(idx);
            }
        }
    }

    fn visit_resolved_type(&mut self, ty: &Type) {
        match ty {
            Type::Class(name) | Type::Struct(name) | Type::Enum(name) | Type::Interface(name) => {
                if self.sema.reactive_classes.contains(name) {
                    self.activate_reactive_runtime();
                }
                self.mark_symbol(name);
            }
            Type::Array(inner) | Type::Optional(inner) | Type::Channel(inner) => {
                self.visit_resolved_type(inner);
            }
            Type::Tuple(elements) => {
                for elem in elements {
                    self.visit_resolved_type(elem);
                }
            }
            Type::Map(key, value) => {
                self.visit_resolved_type(key);
                self.visit_resolved_type(value);
            }
            Type::Result { ok_type, err_type } => {
                self.visit_resolved_type(ok_type);
                self.visit_resolved_type(err_type);
            }
            Type::Function {
                params,
                return_type,
                required_params: _,
            } => {
                for param in params {
                    self.visit_resolved_type(param);
                }
                self.visit_resolved_type(return_type);
            }
            Type::Int
            | Type::Int8
            | Type::Int16
            | Type::Int32
            | Type::Int64
            | Type::UInt8
            | Type::UInt16
            | Type::UInt32
            | Type::UInt64
            | Type::Float
            | Type::Bool
            | Type::String
            | Type::Char
            | Type::Void
            | Type::Null
            | Type::TypeVar(_)
            | Type::TypeParam(_)
            | Type::Unknown
            | Type::Any => {}
        }
    }

    fn visit_type_expr(&mut self, type_expr: &TypeExpr) {
        match &type_expr.kind {
            TypeExprKind::Named(name) => self.mark_symbol(name),
            TypeExprKind::Generic { name, args } => {
                self.mark_symbol(name);
                for arg in args {
                    self.visit_type_expr(arg);
                }
            }
            TypeExprKind::Optional(inner) | TypeExprKind::Array(inner) => {
                self.visit_type_expr(inner);
            }
            TypeExprKind::Tuple(elements) => {
                for elem in elements {
                    self.visit_type_expr(elem);
                }
            }
            TypeExprKind::Function {
                params,
                return_type,
            } => {
                for param in params {
                    self.visit_type_expr(param);
                }
                self.visit_type_expr(return_type);
            }
            TypeExprKind::Result { ok_type, err_type } => {
                self.visit_type_expr(ok_type);
                self.visit_type_expr(err_type);
            }
            TypeExprKind::Path(segments) => {
                for segment in segments {
                    self.mark_symbol(segment);
                }
            }
            TypeExprKind::Infer => {}
        }
    }

    fn visit_type_params(&mut self, type_params: &[TypeParam]) {
        for param in type_params {
            for bound in &param.bounds {
                self.mark_symbol(bound);
            }
        }
    }

    fn visit_params(&mut self, params: &[Parameter]) {
        for param in params {
            self.visit_type_expr(&param.type_ann);
            if let Some(default) = &param.default {
                self.visit_expr(default);
            }
        }
    }

    fn visit_pattern(&mut self, pattern: &Pattern) {
        if let Some(ty) = self.sema.pattern_types.get(&pattern.id) {
            self.visit_resolved_type(ty);
        }
        match &pattern.kind {
            PatternKind::Literal(expr) => self.visit_expr(expr),
            PatternKind::Tuple(patterns) | PatternKind::Or(patterns) => {
                for pat in patterns {
                    self.visit_pattern(pat);
                }
            }
            PatternKind::Struct { name, fields, .. } => {
                self.mark_symbol(name);
                for (_, pat) in fields {
                    self.visit_pattern(pat);
                }
            }
            PatternKind::Constructor { name, fields } => {
                self.mark_symbol(name);
                for pat in fields {
                    self.visit_pattern(pat);
                }
            }
            PatternKind::Range { start, end, .. } => {
                self.visit_pattern(start);
                self.visit_pattern(end);
            }
            PatternKind::Binding { pattern, .. } => self.visit_pattern(pattern),
            PatternKind::Wildcard | PatternKind::Variable(_) => {}
        }
    }

    fn visit_block(&mut self, block: &Block) {
        for stmt in &block.statements {
            self.visit_statement(stmt);
        }
    }

    fn visit_statement(&mut self, stmt: &Statement) {
        if let Some(ty) = self.sema.stmt_types.get(&stmt.id) {
            self.visit_resolved_type(ty);
        }
        match &stmt.kind {
            StatementKind::VarDecl {
                pattern,
                type_ann,
                initializer,
                ..
            } => {
                self.visit_pattern(pattern);
                if let Some(ty) = type_ann {
                    self.visit_type_expr(ty);
                }
                if let Some(init) = initializer {
                    self.visit_expr(init);
                }
            }
            StatementKind::ConstDecl {
                type_ann,
                initializer,
                ..
            } => {
                if let Some(ty) = type_ann {
                    self.visit_type_expr(ty);
                }
                self.visit_expr(initializer);
            }
            StatementKind::FnDecl {
                type_params,
                params,
                return_type,
                body,
                ..
            } => {
                self.visit_type_params(type_params);
                self.visit_params(params);
                if let Some(ret) = return_type {
                    self.visit_type_expr(ret);
                }
                self.visit_block(body);
            }
            StatementKind::ExternFn {
                params,
                return_type,
                ..
            } => {
                self.visit_params(params);
                if let Some(ret) = return_type {
                    self.visit_type_expr(ret);
                }
            }
            StatementKind::ClassDecl {
                name,
                parent,
                interfaces,
                fields,
                methods,
                is_reactive,
            } => {
                if *is_reactive || self.sema.reactive_classes.contains(name) {
                    self.activate_reactive_runtime();
                }
                self.mark_symbol(name);
                if let Some(parent_name) = parent {
                    self.mark_symbol(parent_name);
                }
                for iface in interfaces {
                    self.mark_symbol(iface);
                }
                for field in fields {
                    self.visit_type_expr(&field.type_ann);
                }
                for method in methods {
                    self.visit_statement(method);
                }
            }
            StatementKind::StructDecl {
                name,
                type_params,
                fields,
                methods,
            } => {
                self.mark_symbol(name);
                self.visit_type_params(type_params);
                for field in fields {
                    self.visit_type_expr(&field.type_ann);
                }
                for method in methods {
                    self.visit_statement(method);
                }
            }
            StatementKind::EnumDecl {
                type_params,
                variants,
                ..
            } => {
                self.visit_type_params(type_params);
                for variant in variants {
                    for ty in &variant.fields {
                        self.visit_type_expr(ty);
                    }
                }
            }
            StatementKind::InterfaceDecl { methods, .. } => {
                for method in methods {
                    // Boxing a primitive/array value into this interface looks
                    // up impl methods matching each interface method name.
                    self.mark_method_name(&method.name);
                    self.visit_params(&method.params);
                    if let Some(ret) = &method.return_type {
                        self.visit_type_expr(ret);
                    }
                }
            }
            StatementKind::TraitDecl {
                type_params,
                supertraits,
                methods,
                ..
            } => {
                self.visit_type_params(type_params);
                for st in supertraits {
                    self.mark_symbol(st);
                }
                for method in methods {
                    self.mark_method_name(&method.name);
                    self.visit_params(&method.params);
                    if let Some(ret) = &method.return_type {
                        self.visit_type_expr(ret);
                    }
                    if let Some(default_body) = &method.default_impl {
                        self.visit_block(default_body);
                    }
                }
            }
            StatementKind::ImplDecl {
                trait_name,
                type_name,
                type_params,
                methods,
            } => {
                if let Some(tr) = trait_name {
                    self.mark_symbol(tr);
                }
                self.mark_symbol(type_name);
                self.visit_type_params(type_params);
                for method in methods {
                    self.visit_statement(method);
                }
            }
            StatementKind::TypeAlias { type_expr, .. } => {
                self.visit_type_expr(type_expr);
            }
            StatementKind::Expression(expr) => self.visit_expr(expr),
            StatementKind::Return(opt) | StatementKind::Break(opt) => {
                if let Some(expr) = opt {
                    self.visit_expr(expr);
                }
            }
            StatementKind::If {
                condition,
                then_branch,
                else_branch,
            } => {
                self.visit_expr(condition);
                self.visit_block(then_branch);
                if let Some(eb) = else_branch {
                    self.visit_block(eb);
                }
            }
            StatementKind::While { condition, body } => {
                self.visit_expr(condition);
                self.visit_block(body);
            }
            StatementKind::For { iterable, body, .. } => {
                self.visit_expr(iterable);
                self.visit_block(body);
            }
            StatementKind::Loop { body } | StatementKind::Block(body) => {
                self.visit_block(body);
            }
            StatementKind::Continue | StatementKind::Import { .. } | StatementKind::Use { .. } => {}
        }
    }

    fn visit_expr(&mut self, expr: &Expression) {
        if let Some(ty) = self.sema.expr_types.get(&expr.id) {
            self.visit_resolved_type(ty);
        }
        if let Some(target_ty) = self.sema.type_check_targets.get(&expr.id) {
            self.visit_resolved_type(target_ty);
        }
        if let Some(res) = self.sema.call_resolution.get(&expr.id) {
            match res {
                CallResolution::Function { name } => self.mark_symbol(name),
                CallResolution::Method {
                    type_name,
                    method_name,
                }
                | CallResolution::StaticMethod {
                    type_name,
                    method_name,
                } => {
                    self.mark_symbol(type_name);
                    self.mark_method_name(method_name);
                }
            }
        }
        if let Some(field_res) = self.sema.field_resolution.get(&expr.id) {
            self.visit_resolved_type(&field_res.owner_type);
            self.visit_resolved_type(&field_res.resolved_type);
            if field_res.is_method {
                self.mark_method_name(&field_res.field_name);
            }
        }

        match &expr.kind {
            ExpressionKind::Identifier(name) => self.mark_symbol(name),
            ExpressionKind::Path { segments } => {
                for segment in segments {
                    self.mark_symbol(segment);
                }
            }
            ExpressionKind::EnumVariant { enum_name, .. } => self.mark_symbol(enum_name),
            ExpressionKind::StructLiteral { name, fields } => {
                if let Some(struct_name) = name {
                    if self.sema.reactive_classes.contains(struct_name) {
                        self.activate_reactive_runtime();
                    }
                    self.mark_symbol(struct_name);
                }
                for (_, value) in fields {
                    self.visit_expr(value);
                }
            }
            ExpressionKind::FieldAccess { object, field }
            | ExpressionKind::OptionalAccess { object, field } => {
                self.visit_expr(object);
                self.mark_method_name(field);
            }
            ExpressionKind::MethodCall {
                receiver,
                method,
                type_args,
                args,
            } => {
                self.visit_expr(receiver);
                self.mark_method_name(method);
                for ty in type_args {
                    self.visit_type_expr(ty);
                }
                for arg in args {
                    self.visit_expr(&arg.value);
                }
            }
            ExpressionKind::Call {
                callee,
                type_args,
                args,
            } => {
                self.visit_expr(callee);
                for ty in type_args {
                    self.visit_type_expr(ty);
                }
                for arg in args {
                    self.visit_expr(&arg.value);
                }
            }
            ExpressionKind::Binary { left, right, .. } => {
                self.visit_expr(left);
                self.visit_expr(right);
            }
            ExpressionKind::Unary { operand, .. } => self.visit_expr(operand),
            ExpressionKind::Index { object, index } => {
                self.visit_expr(object);
                self.visit_expr(index);
            }
            ExpressionKind::Array(elements) | ExpressionKind::Tuple(elements) => {
                for elem in elements {
                    self.visit_expr(elem);
                }
            }
            ExpressionKind::Map(entries) => {
                for (k, v) in entries {
                    self.visit_expr(k);
                    self.visit_expr(v);
                }
            }
            ExpressionKind::Lambda { params, body } => {
                self.visit_params(params);
                self.visit_expr(body);
            }
            ExpressionKind::IfExpr {
                condition,
                then_expr,
                else_expr,
            } => {
                self.visit_expr(condition);
                self.visit_expr(then_expr);
                self.visit_expr(else_expr);
            }
            ExpressionKind::Match { subject, arms } => {
                self.visit_expr(subject);
                for arm in arms {
                    self.visit_pattern(&arm.pattern);
                    if let Some(guard) = &arm.guard {
                        self.visit_expr(guard);
                    }
                    self.visit_expr(&arm.body);
                }
            }
            ExpressionKind::Range { start, end, .. } => {
                if let Some(s) = start {
                    self.visit_expr(s);
                }
                if let Some(e) = end {
                    self.visit_expr(e);
                }
            }
            ExpressionKind::Cast { expr, type_expr }
            | ExpressionKind::TypeCheck { expr, type_expr } => {
                self.visit_expr(expr);
                self.visit_type_expr(type_expr);
            }
            ExpressionKind::Assign { target, value }
            | ExpressionKind::CompoundAssign { target, value, .. } => {
                self.visit_expr(target);
                self.visit_expr(value);
            }
            ExpressionKind::Block(block) => self.visit_block(block),
            ExpressionKind::Spawn(inner) | ExpressionKind::Try(inner) => self.visit_expr(inner),
            ExpressionKind::Select(arms) => {
                for arm in arms {
                    match &arm.kind {
                        SelectArmKind::Recv { channel, .. } => self.visit_expr(channel),
                        SelectArmKind::Send { channel, value } => {
                            self.visit_expr(channel);
                            self.visit_expr(value);
                        }
                        SelectArmKind::Default => {}
                    }
                    self.visit_expr(&arm.body);
                }
            }
            ExpressionKind::IntLiteral(_)
            | ExpressionKind::FloatLiteral(_)
            | ExpressionKind::StringLiteral(_)
            | ExpressionKind::CharLiteral(_)
            | ExpressionKind::BoolLiteral(_)
            | ExpressionKind::Null => {}
        }
    }
}

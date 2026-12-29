//! Free-variable analysis, lambda closure emission, and `spawn` wrapper codegen.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use super::{
    CaptureBinding, CodeGenerator, FunctionInfo, REACTIVE_ALLOC_FN, REACTIVE_NOTIFY_FN,
    REACTIVE_TRACK_FN, SYSCALL_BUILTINS,
};
use crate::ast::*;
use crate::checker::Type;
use crate::collections::{HashMap, HashSet};
use crate::errors::CodegenError;
use crate::ids::NodeId;
use lira_core::bytecode::Constant;
use lira_core::opcode::Opcode;

fn push_unique(items: &mut Vec<String>, name: &str) {
    if !items.iter().any(|existing| existing == name) {
        items.push(name.to_string());
    }
}

enum CollectMode {
    /// Scanning a top-level `FnDecl` body before `function_global_captures`
    /// is populated: records direct `global_mutables` references in `primary`
    /// and direct unshadowed top-level function references in `secondary`.
    TopLevelFunction,
    /// Scanning a lambda (or `spawn`) body after `function_global_captures`
    /// is populated: records enclosing lexical captures in `primary` and
    /// transitive root global cells required by unshadowed top-level function
    /// references in `secondary`.
    Lambda,
}

struct LambdaCaptures {
    lexical: Vec<String>,
    fn_global_cells: Vec<String>,
}

struct FreeVarCollector<'a> {
    codegen: &'a CodeGenerator,
    mode: CollectMode,
    current_class: Option<&'a str>,
    primary: Vec<String>,
    secondary: Vec<String>,
    visited_defaults: HashSet<String>,
}

impl<'a> FreeVarCollector<'a> {
    fn new(codegen: &'a CodeGenerator, mode: CollectMode, current_class: Option<&'a str>) -> Self {
        Self {
            codegen,
            mode,
            current_class,
            primary: Vec::new(),
            secondary: Vec::new(),
            visited_defaults: HashSet::new(),
        }
    }

    fn record_fn_ref(&mut self, fn_name: &str) {
        match self.mode {
            CollectMode::TopLevelFunction => {
                if self.codegen.has_declared_function(fn_name) {
                    push_unique(&mut self.secondary, fn_name);
                }
            }
            CollectMode::Lambda => {
                if let Some(fn_captures) = self.codegen.function_global_captures.get(fn_name) {
                    for global_name in fn_captures {
                        push_unique(&mut self.secondary, global_name);
                    }
                }
            }
        }
    }

    fn visit_identifier(&mut self, name: &str, bound: &[String]) {
        if bound.iter().any(|b| b == name) {
            return;
        }
        match self.mode {
            CollectMode::TopLevelFunction => {
                if self.codegen.global_mutables.contains(name) {
                    push_unique(&mut self.primary, name);
                } else if !self.codegen.module_consts.contains_key(name)
                    && self.codegen.has_declared_function(name)
                {
                    push_unique(&mut self.secondary, name);
                }
            }
            CollectMode::Lambda => {
                if self.codegen.lookup_local(name).is_some()
                    || self.codegen.lookup_lexical_capture(name).is_some()
                {
                    push_unique(&mut self.primary, name);
                } else if !self.codegen.module_consts.contains_key(name) {
                    if let Some(fn_captures) = self.codegen.function_global_captures.get(name) {
                        for global_name in fn_captures {
                            push_unique(&mut self.secondary, global_name);
                        }
                    }
                }
            }
        }
    }

    fn visit_expr(&mut self, expr: &Expression, bound: &[String]) {
        match &expr.kind {
            ExpressionKind::Identifier(name) => self.visit_identifier(name, bound),
            ExpressionKind::Binary { left, right, .. } => {
                self.visit_expr(left, bound);
                self.visit_expr(right, bound);
            }
            ExpressionKind::Unary { operand, .. } => {
                self.visit_expr(operand, bound);
            }
            ExpressionKind::Call { callee, args, .. } => {
                if let ExpressionKind::FieldAccess { object, field } = &callee.kind {
                    self.visit_expr(object, bound);
                    if let Some(mangled) = self.codegen.resolve_static_or_impl_method_fn(
                        object,
                        field,
                        self.current_class,
                    ) {
                        self.record_fn_ref(&mangled);
                    } else if self
                        .codegen
                        .sema
                        .field_resolution
                        .get(&callee.id)
                        .is_some_and(|res| !res.is_method)
                        && self
                            .codegen
                            .is_reactive_object_expr_in(object, self.current_class)
                    {
                        self.record_fn_ref(REACTIVE_TRACK_FN);
                    }
                } else {
                    self.visit_expr(callee, bound);
                }
                for arg in args {
                    self.visit_expr(&arg.value, bound);
                }
                if let ExpressionKind::Identifier(fn_name) = &callee.kind {
                    let is_unshadowed = !bound.iter().any(|b| b == fn_name)
                        && self.codegen.lookup_local(fn_name).is_none()
                        && self.codegen.lookup_lexical_capture(fn_name).is_none()
                        && !self.codegen.module_consts.contains_key(fn_name);
                    if is_unshadowed && self.visited_defaults.insert(fn_name.clone()) {
                        if let Some(defaults) = self.codegen.function_defaults.get(fn_name) {
                            let ordered = self.codegen.order_call_args(callee, args);
                            for (param_idx, default_expr) in defaults {
                                let is_omitted =
                                    ordered.get(*param_idx).is_none_or(|slot| slot.is_none());
                                if is_omitted {
                                    self.visit_expr(default_expr, bound);
                                }
                            }
                        }
                        self.visited_defaults.remove(fn_name);
                    }
                }
            }
            ExpressionKind::FieldAccess { object, .. } => {
                self.visit_expr(object, bound);
                if self
                    .codegen
                    .is_reactive_object_expr_in(object, self.current_class)
                {
                    self.record_fn_ref(REACTIVE_TRACK_FN);
                }
            }
            ExpressionKind::OptionalAccess { object, .. } => {
                self.visit_expr(object, bound);
                if self.codegen.is_reactive_optional_expr(object) {
                    self.record_fn_ref(REACTIVE_TRACK_FN);
                }
            }
            ExpressionKind::Index { object, index } => {
                self.visit_expr(object, bound);
                self.visit_expr(index, bound);
            }
            ExpressionKind::IfExpr {
                condition,
                then_expr,
                else_expr,
            } => {
                self.visit_expr(condition, bound);
                self.visit_expr(then_expr, bound);
                self.visit_expr(else_expr, bound);
            }
            ExpressionKind::Map(entries) => {
                for (key, value) in entries {
                    self.visit_expr(key, bound);
                    self.visit_expr(value, bound);
                }
            }
            ExpressionKind::Tuple(elements) | ExpressionKind::Array(elements) => {
                for element in elements {
                    self.visit_expr(element, bound);
                }
            }
            ExpressionKind::StructLiteral { name, fields } => {
                for (_, value) in fields {
                    self.visit_expr(value, bound);
                }
                if let Some(type_name) = name {
                    if self.codegen.reactive_hooks_available()
                        && self.codegen.is_reactive_class_name(type_name)
                    {
                        self.record_fn_ref(REACTIVE_ALLOC_FN);
                    }
                    let methods = self.codegen.resolve_type_method_names(type_name);
                    let mut mangled_names: Vec<String> = methods.into_values().collect();
                    mangled_names.sort();
                    for mangled in mangled_names {
                        self.record_fn_ref(&mangled);
                    }
                }
            }
            ExpressionKind::Block(block) => {
                let mut block_bound = bound.to_vec();
                for stmt in &block.statements {
                    self.visit_stmt(stmt, &mut block_bound);
                }
            }
            ExpressionKind::Lambda { params, body } => {
                let mut inner_bound = bound.to_vec();
                for param in params {
                    inner_bound.push(param.name.clone());
                }
                self.visit_expr(body, &inner_bound);
            }
            ExpressionKind::Match { subject, arms } => {
                self.visit_expr(subject, bound);
                for arm in arms {
                    let mut arm_bound = bound.to_vec();
                    self.codegen
                        .collect_pattern_bindings(&arm.pattern, &mut arm_bound);
                    if let Some(guard) = &arm.guard {
                        self.visit_expr(guard, &arm_bound);
                    }
                    self.visit_expr(&arm.body, &arm_bound);
                }
            }
            ExpressionKind::Range { start, end, .. } => {
                if let Some(start) = start {
                    self.visit_expr(start, bound);
                }
                if let Some(end) = end {
                    self.visit_expr(end, bound);
                }
            }
            ExpressionKind::Cast { expr, .. } | ExpressionKind::TypeCheck { expr, .. } => {
                self.visit_expr(expr, bound);
            }
            ExpressionKind::Assign { target, value }
            | ExpressionKind::CompoundAssign { target, value, .. } => {
                if let ExpressionKind::FieldAccess { object, .. } = &target.kind {
                    self.visit_expr(object, bound);
                    if self
                        .codegen
                        .is_reactive_object_expr_in(object, self.current_class)
                    {
                        self.record_fn_ref(REACTIVE_NOTIFY_FN);
                    }
                } else {
                    self.visit_expr(target, bound);
                }
                self.visit_expr(value, bound);
            }
            ExpressionKind::Spawn(inner) | ExpressionKind::Try(inner) => {
                self.visit_expr(inner, bound);
            }
            ExpressionKind::Select(arms) => {
                for arm in arms {
                    match &arm.kind {
                        SelectArmKind::Recv { channel, variable } => {
                            self.visit_expr(channel, bound);
                            let mut arm_bound = bound.to_vec();
                            if let Some(variable) = variable {
                                arm_bound.push(variable.clone());
                            }
                            self.visit_expr(&arm.body, &arm_bound);
                        }
                        SelectArmKind::Send { channel, value } => {
                            self.visit_expr(channel, bound);
                            self.visit_expr(value, bound);
                            self.visit_expr(&arm.body, bound);
                        }
                        SelectArmKind::Default => {
                            self.visit_expr(&arm.body, bound);
                        }
                    }
                }
            }
            ExpressionKind::MethodCall {
                receiver,
                method,
                args,
                ..
            } => {
                self.visit_expr(receiver, bound);
                if let Some(mangled) = self.codegen.resolve_static_or_impl_method_fn(
                    receiver,
                    method,
                    self.current_class,
                ) {
                    self.record_fn_ref(&mangled);
                }
                for arg in args {
                    self.visit_expr(&arg.value, bound);
                }
            }
            ExpressionKind::IntLiteral(_)
            | ExpressionKind::FloatLiteral(_)
            | ExpressionKind::StringLiteral(_)
            | ExpressionKind::CharLiteral(_)
            | ExpressionKind::BoolLiteral(_)
            | ExpressionKind::Null
            | ExpressionKind::EnumVariant { .. }
            | ExpressionKind::Path { .. } => {}
        }
    }

    fn visit_stmt(&mut self, stmt: &Statement, bound: &mut Vec<String>) {
        match &stmt.kind {
            StatementKind::Expression(expr) => {
                self.visit_expr(expr, bound);
            }
            StatementKind::VarDecl {
                pattern,
                initializer: Some(init),
                ..
            } => {
                self.visit_expr(init, bound);
                // A declaration shadows an enclosing binding from this point
                // onward in the lexical block. Keep the initializer's lookup
                // against the enclosing scope, then add the new bindings.
                self.codegen.collect_pattern_bindings(pattern, bound);
            }
            StatementKind::VarDecl {
                pattern,
                initializer: None,
                ..
            } => {
                self.codegen.collect_pattern_bindings(pattern, bound);
            }
            StatementKind::ConstDecl {
                name, initializer, ..
            } => {
                self.visit_expr(initializer, bound);
                bound.push(name.clone());
            }
            StatementKind::Return(Some(expr)) | StatementKind::Break(Some(expr)) => {
                self.visit_expr(expr, bound);
            }
            StatementKind::If {
                condition,
                then_branch,
                else_branch,
            } => {
                self.visit_expr(condition, bound);
                let mut then_bound = bound.clone();
                for s in &then_branch.statements {
                    self.visit_stmt(s, &mut then_bound);
                }
                if let Some(eb) = else_branch {
                    let mut else_bound = bound.clone();
                    for s in &eb.statements {
                        self.visit_stmt(s, &mut else_bound);
                    }
                }
            }
            StatementKind::While { condition, body } => {
                self.visit_expr(condition, bound);
                let mut body_bound = bound.clone();
                for s in &body.statements {
                    self.visit_stmt(s, &mut body_bound);
                }
            }
            StatementKind::For {
                variable,
                iterable,
                body,
            } => {
                self.visit_expr(iterable, bound);
                let mut body_bound = bound.clone();
                body_bound.push(variable.clone());
                for s in &body.statements {
                    self.visit_stmt(s, &mut body_bound);
                }
            }
            StatementKind::Loop { body } | StatementKind::Block(body) => {
                let mut body_bound = bound.clone();
                for s in &body.statements {
                    self.visit_stmt(s, &mut body_bound);
                }
            }
            StatementKind::Return(None)
            | StatementKind::Break(None)
            | StatementKind::Continue
            | StatementKind::FnDecl { .. }
            | StatementKind::ExternFn { .. }
            | StatementKind::ClassDecl { .. }
            | StatementKind::StructDecl { .. }
            | StatementKind::EnumDecl { .. }
            | StatementKind::InterfaceDecl { .. }
            | StatementKind::TypeAlias { .. }
            | StatementKind::Import { .. }
            | StatementKind::Use { .. }
            | StatementKind::TraitDecl { .. }
            | StatementKind::ImplDecl { .. } => {}
        }
    }
}

impl CodeGenerator {
    /// Collect direct root-mutable references and unshadowed top-level function
    /// references for a `FnDecl` or method body before computing transitive captures.
    pub(super) fn collect_function_body_refs(
        &self,
        params: &[Parameter],
        body: &Block,
        current_class: Option<&str>,
    ) -> (Vec<String>, Vec<String>) {
        let mut bound: Vec<_> = params.iter().map(|param| param.name.clone()).collect();
        let mut collector =
            FreeVarCollector::new(self, CollectMode::TopLevelFunction, current_class);
        for body_stmt in &body.statements {
            collector.visit_stmt(body_stmt, &mut bound);
        }
        (collector.primary, collector.secondary)
    }

    /// Find lexical free variables and transitive function global-mutable cells
    /// required by a lambda or `spawn` expression.
    fn find_lambda_captures(&self, expr: &Expression, bound: &[String]) -> LambdaCaptures {
        let mut collector = FreeVarCollector::new(
            self,
            CollectMode::Lambda,
            self.current_class_name.as_deref(),
        );
        collector.visit_expr(expr, bound);
        LambdaCaptures {
            lexical: collector.primary,
            fn_global_cells: collector.secondary,
        }
    }

    pub(super) fn collect_pattern_bindings(&self, pattern: &Pattern, bound: &mut Vec<String>) {
        match &pattern.kind {
            PatternKind::Variable(name) => {
                bound.push(name.clone());
            }
            PatternKind::Tuple(patterns) | PatternKind::Or(patterns) => {
                for pattern in patterns {
                    self.collect_pattern_bindings(pattern, bound);
                }
            }
            PatternKind::Struct { fields, .. } => {
                for (_, pattern) in fields {
                    self.collect_pattern_bindings(pattern, bound);
                }
            }
            PatternKind::Constructor { fields, .. } => {
                for field in fields {
                    self.collect_pattern_bindings(field, bound);
                }
            }
            PatternKind::Binding { name, pattern } => {
                bound.push(name.clone());
                self.collect_pattern_bindings(pattern, bound);
            }
            _ => {}
        }
    }

    /// Emit a closure using the same capture layout as a source lambda. The
    /// helper is also used by `spawn`: its operand becomes a zero-argument
    /// closure, so all evaluation that must happen in the parent can be
    /// staged into locals before this method is called. Spawn's staged-call
    /// mode captures those locals immediately, preserving snapshot timing.
    pub(super) fn generate_lambda_closure(
        &mut self,
        params: &[Parameter],
        body: &Expression,
        copy_captures: bool,
    ) {
        let param_names: Vec<_> = params.iter().map(|param| param.name.clone()).collect();
        let LambdaCaptures {
            lexical,
            fn_global_cells,
        } = self.find_lambda_captures(body, &param_names);

        let mut lambda_captures = Vec::with_capacity(lexical.len() + fn_global_cells.len());
        for var_name in &lexical {
            let is_global_cell = if let Some(slot) = self.lookup_local(var_name) {
                self.is_global_mutable_slot(var_name, slot)
            } else {
                self.lookup_lexical_capture(var_name)
                    .is_some_and(|(_, is_cell)| is_cell)
            };
            lambda_captures.push(CaptureBinding::Lexical {
                name: var_name.clone(),
                is_global_cell,
            });
        }
        for global_name in &fn_global_cells {
            let already_captured = lambda_captures.iter().any(|binding| {
                matches!(
                    binding,
                    CaptureBinding::Lexical {
                        name,
                        is_global_cell: true,
                    }
                    | CaptureBinding::GlobalCell(name)
                        if name == global_name
                )
            });
            if !already_captured {
                lambda_captures.push(CaptureBinding::GlobalCell(global_name.clone()));
            }
        }

        if lambda_captures.len() > u8::MAX as usize {
            self.errors.push(CodegenError::GenericError {
                message: format!(
                    "Too many closure captures: {} (maximum is {})",
                    lambda_captures.len(),
                    u8::MAX
                ),
            });
            return;
        }

        // Capture values in traversal order. Root mutable cells are captured
        // as cells, not dereferenced payloads, so existing closure semantics
        // remain intact.
        for capture in &lambda_captures {
            match capture {
                CaptureBinding::Lexical { name, .. } => {
                    if let Some(slot) = self.lookup_local(name) {
                        self.emit_opcode(Opcode::LoadLocal);
                        self.emit_u16(slot);
                        if copy_captures {
                            self.emit_copy_value();
                        }
                    } else if let Some((capture_idx, _)) = self.lookup_lexical_capture(name) {
                        self.emit_opcode(Opcode::LoadCapture);
                        self.emit_u8(capture_idx);
                        if copy_captures {
                            self.emit_copy_value();
                        }
                    } else {
                        // Keep bytecode structurally valid while reporting the
                        // unresolved capture through the normal codegen error path.
                        let null_idx = self.add_constant(Constant::Null);
                        self.emit_opcode(Opcode::LoadConst);
                        self.emit_u16(null_idx);
                    }
                }
                CaptureBinding::GlobalCell(name) => {
                    if !self.emit_load_global_cell(name) {
                        self.errors
                            .push(CodegenError::UndefinedVariable { name: name.clone() });
                        let null_idx = self.add_constant(Constant::Null);
                        self.emit_opcode(Opcode::LoadConst);
                        self.emit_u16(null_idx);
                    }
                }
            }
        }

        self.emit_opcode(Opcode::Jump);
        let skip_jump = self.current_offset();
        self.emit_i32(0);
        let lambda_start = self.current_offset();

        let prev_locals = core::mem::take(&mut self.locals);
        let prev_next_local = self.next_local;
        let prev_captures = core::mem::take(&mut self.captures);
        let prev_main_scope = self.main_scope;
        self.locals = vec![HashMap::new()];
        self.next_local = 0;
        self.captures = lambda_captures.clone();
        self.main_scope = false;

        for param in params {
            self.define_local(&param.name);
        }

        self.generate_expression(body);
        self.emit_opcode(Opcode::Return);

        self.locals = prev_locals;
        self.next_local = prev_next_local;
        self.captures = prev_captures;
        self.main_scope = prev_main_scope;

        self.patch_jump(skip_jump, self.current_offset());

        if lambda_captures.is_empty() {
            let func_idx = self.add_constant(Constant::Function(lambda_start));
            self.emit_opcode(Opcode::LoadConst);
            self.emit_u16(func_idx);
        } else {
            self.emit_opcode(Opcode::MakeClosure);
            self.emit_checked_u32(lambda_start, "closure code offset");
            self.emit_u8(lambda_captures.len() as u8);
        }
    }

    pub(super) fn fresh_spawn_temp_name(&self) -> String {
        let mut candidate = self.next_local;
        loop {
            let name = format!("__lira_spawn_{}", candidate);
            if self.lookup_local(&name).is_none() {
                return name;
            }
            candidate += 1;
        }
    }

    pub(super) fn stage_spawn_value(&mut self, expression: &Expression) -> String {
        self.stage_spawn_value_as(expression, None)
    }

    pub(super) fn stage_spawn_value_as(
        &mut self,
        expression: &Expression,
        expected: Option<&Type>,
    ) -> String {
        // The closure capture below is the snapshot boundary. The ordinary
        // child-call argument path may copy once more, but retaining that
        // existing boundary keeps value/reference ABI behavior unchanged.
        self.generate_expression_as(expression, expected);
        let name = self.fresh_spawn_temp_name();
        let slot = self.define_local(&name);
        self.emit_opcode(Opcode::StoreLocal);
        self.emit_u16(slot);
        name
    }

    pub(super) fn is_codegen_builtin(&self, name: &str) -> bool {
        if self.has_declared_function(name)
            || self.lookup_local(name).is_some()
            || self.lookup_lexical_capture(name).is_some()
            || self.global_mutables.contains(name)
        {
            return false;
        }

        matches!(
            name,
            "print"
                | "println"
                | "assert"
                | "chan"
                | "send"
                | "recv"
                | "close"
                | "fiber_yield"
                | "fiber_id"
                | "len"
                | "push"
                | "pop"
                | "collect"
        ) || SYSCALL_BUILTINS
            .iter()
            .any(|(builtin, _, _)| *builtin == name)
    }

    /// Stage a direct call's operands in the parent and turn the call into a
    /// positional dynamic call inside a zero-argument closure. This preserves
    /// normal named/default argument binding while retaining direct-spawn's
    /// existing argument-evaluation timing.
    pub(super) fn generate_spawn_call_closure(
        &mut self,
        inner: &Expression,
        callee: &Expression,
        args: &[Argument],
    ) -> bool {
        if args.len() > u8::MAX as usize {
            self.errors.push(CodegenError::GenericError {
                message: format!(
                    "Too many spawn call arguments: {} (maximum is {})",
                    args.len(),
                    u8::MAX
                ),
            });
            return false;
        }

        let is_static_method = matches!(
            self.sema.call_resolution.get(&inner.id),
            Some(crate::sema::CallResolution::StaticMethod { .. })
        );
        let method_params = self.spawn_method_params(inner, callee, is_static_method);
        let method_param_names = method_params.as_ref().map(|params| {
            params
                .iter()
                .map(|param| param.name.clone())
                .collect::<Vec<_>>()
        });
        let ordered_slots = if let Some(param_names) = method_param_names.as_deref() {
            self.order_call_args_with_names(args, Some(param_names))
        } else {
            self.order_call_args(callee, args)
        };
        let defaults = method_params
            .as_ref()
            .map(|params| {
                params
                    .iter()
                    .enumerate()
                    .filter_map(|(index, param)| {
                        param.default.clone().map(|default| (index, default))
                    })
                    .collect::<Vec<_>>()
            })
            .filter(|defaults| !defaults.is_empty())
            .or_else(|| match &callee.kind {
                ExpressionKind::Identifier(name) => self.function_defaults.get(name).cloned(),
                _ => None,
            });
        let expected_params = match self.sema.expr_types.get(&callee.id) {
            Some(Type::Function { params, .. })
                if matches!(callee.kind, ExpressionKind::FieldAccess { .. })
                    && !is_static_method =>
            {
                // Method function types include their synthetic receiver in
                // slot zero. Spawn stages only the explicit arguments here;
                // the receiver is staged separately above.
                Some(params.iter().skip(1).cloned().collect())
            }
            Some(Type::Function { params, .. }) => Some(params.clone()),
            _ => None,
        };
        let mut values = Vec::with_capacity(args.len());

        // A method callee is not itself a callable field value for all Lira
        // method ABIs. Ordinary call lowering supplies the receiver as an
        // extra argument (static/impl methods) or performs virtual field
        // dispatch (classes). Stage the receiver and retain the original
        // method shape so the normal call lowering is reused in the child.
        let body_callee = if let ExpressionKind::FieldAccess { object, field } = &callee.kind {
            if is_static_method {
                callee.clone()
            } else {
                let receiver_name = self.stage_spawn_value(object);
                if let Some(receiver_type) = self.expr_type_name(object) {
                    self.define_local_type(&receiver_name, &receiver_type);
                }
                Expression {
                    id: NodeId::new(0),
                    kind: ExpressionKind::FieldAccess {
                        object: Box::new(Expression {
                            id: NodeId::new(0),
                            kind: ExpressionKind::Identifier(receiver_name),
                            span: object.span.clone(),
                        }),
                        field: field.clone(),
                    },
                    span: callee.span.clone(),
                }
            }
        } else {
            callee.clone()
        };

        for (idx, slot) in ordered_slots.iter().enumerate() {
            let expression = match slot {
                Some(argument) => argument.value.clone(),
                None => {
                    let Some(default) = defaults.as_ref().and_then(|defaults| {
                        defaults
                            .iter()
                            .find(|(default_idx, _)| *default_idx == idx)
                            .map(|(_, expression)| expression.clone())
                    }) else {
                        self.errors.push(CodegenError::GenericError {
                            message: "Missing default expression for spawn argument".to_string(),
                        });
                        return false;
                    };
                    default
                }
            };
            values.push(self.stage_spawn_value_as(
                &expression,
                expected_params.as_ref().and_then(|params| params.get(idx)),
            ));
        }

        let mut total_args = values.len();
        let expected_param_count = method_params.as_ref().map(Vec::len).or_else(|| {
            let ExpressionKind::Identifier(function_name) = &callee.kind else {
                return None;
            };
            self.functions
                .iter()
                .find(|function| function.name == *function_name)
                .map(|function| function.param_count as usize)
                .or_else(|| {
                    self.extern_fns
                        .get(function_name)
                        .map(|function| function.param_count as usize)
                })
        });
        if let (Some(defaults), Some(expected_param_count)) =
            (defaults.clone(), expected_param_count)
        {
            for (param_idx, default_expr) in defaults {
                if param_idx >= ordered_slots.len() && param_idx < expected_param_count {
                    values.push(
                        self.stage_spawn_value_as(
                            &default_expr,
                            expected_params
                                .as_ref()
                                .and_then(|params| params.get(param_idx)),
                        ),
                    );
                    total_args += 1;
                }
            }
        }

        if total_args > u8::MAX as usize {
            self.errors.push(CodegenError::GenericError {
                message: format!(
                    "Too many spawn call arguments after defaults: {} (maximum is {})",
                    total_args,
                    u8::MAX
                ),
            });
            return false;
        }

        let body_callee = if matches!(&body_callee.kind, ExpressionKind::FieldAccess { .. }) {
            body_callee
        } else {
            let use_builtin_callee = matches!(&callee.kind, ExpressionKind::Identifier(name) if self.is_codegen_builtin(name));
            if use_builtin_callee {
                callee.clone()
            } else {
                let name = self.stage_spawn_value(callee);
                Expression {
                    id: NodeId::new(0),
                    kind: ExpressionKind::Identifier(name),
                    span: callee.span.clone(),
                }
            }
        };
        let body_args = values
            .into_iter()
            .map(|name| Argument {
                name: None,
                value: Expression {
                    id: NodeId::new(0),
                    kind: ExpressionKind::Identifier(name),
                    span: inner.span.clone(),
                },
                span: inner.span.clone(),
            })
            .collect();
        let body = Expression {
            id: NodeId::new(0),
            kind: ExpressionKind::Call {
                callee: Box::new(body_callee),
                type_args: Vec::new(),
                args: body_args,
            },
            span: inner.span.clone(),
        };
        // Capture staged values at spawn time. The child call may run after
        // the parent mutates a value-semantic receiver or argument, so the
        // closure capture must take the snapshot before the Spawn opcode.
        self.generate_lambda_closure(&[], &body, true);
        true
    }

    pub(super) fn emit_spawn_wrapper(&mut self, line: usize, column: usize) -> Option<usize> {
        let wrapper_offset = self.current_offset();
        if u32::try_from(wrapper_offset).is_err() {
            self.errors.push(CodegenError::GenericError {
                message: format!(
                    "spawn wrapper code offset {} exceeds the bytecode limit of {}",
                    wrapper_offset,
                    u32::MAX
                ),
            });
            return None;
        }
        let name = format!("__spawn_wrapper_{}", wrapper_offset);
        self.functions.push(FunctionInfo {
            name: name.clone(),
            code_offset: wrapper_offset,
            param_count: 1,
            local_count: 1,
        });
        self.debug_info
            .add_function_symbol(wrapper_offset as u32, name);
        self.emit_opcode(Opcode::LoadLocal);
        self.emit_u16(0);
        self.emit_opcode(Opcode::Call);
        self.emit_u8(0);
        self.emit_opcode(Opcode::Return);
        self.record_line_info(wrapper_offset, line as u32, column as u32);
        Some(wrapper_offset)
    }

    pub(super) fn generate_spawn(&mut self, inner: &Expression) {
        let closure_generated = match &inner.kind {
            ExpressionKind::Call { callee, args, .. } => {
                self.generate_spawn_call_closure(inner, callee, args)
            }
            _ => {
                self.generate_lambda_closure(&[], inner, true);
                true
            }
        };
        if !closure_generated {
            let null_idx = self.add_constant(Constant::Null);
            self.emit_opcode(Opcode::LoadConst);
            self.emit_u16(null_idx);
            return;
        }

        // Spawn takes one argument: the closure. Its wrapper is emitted after
        // a parent jump so ordinary execution cannot fall through into either
        // synthetic body.
        // Spawn is six bytes (opcode + u32 offset + u8 arity), followed by
        // the five-byte parent jump (opcode + i32 offset).
        let wrapper_offset = self.current_offset() + 11;
        if u32::try_from(wrapper_offset).is_err() {
            self.errors.push(CodegenError::GenericError {
                message: format!(
                    "spawn wrapper code offset {} exceeds the bytecode limit of {}",
                    wrapper_offset,
                    u32::MAX
                ),
            });
            self.emit_opcode(Opcode::Pop);
            return;
        }
        self.emit_opcode(Opcode::Spawn);
        self.emit_checked_u32(wrapper_offset, "spawn code offset");
        self.emit_u8(1);

        self.emit_opcode(Opcode::Jump);
        let skip_wrapper = self.current_offset();
        self.emit_i32(0);
        let Some(actual_wrapper_offset) =
            self.emit_spawn_wrapper(inner.span.line, inner.span.column)
        else {
            return;
        };
        self.patch_jump(skip_wrapper, self.current_offset());
        debug_assert_eq!(actual_wrapper_offset, wrapper_offset);
    }
}

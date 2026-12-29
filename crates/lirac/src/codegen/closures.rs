//! Free-variable analysis, lambda closure emission, and `spawn` wrapper codegen.

use super::{CodeGenerator, FunctionInfo, SYSCALL_BUILTINS};
use crate::ast::*;
use crate::checker::Type;
use crate::errors::CodegenError;
use crate::ids::NodeId;
use lira_core::bytecode::Constant;
use lira_core::opcode::Opcode;
use std::collections::{HashMap, HashSet};

impl CodeGenerator {
    fn function_needs_closure(&self, name: &str) -> bool {
        self.function_global_captures
            .get(name)
            .is_some_and(|cells| !cells.is_empty())
    }

    /// Find free variables in an expression that need to be captured
    pub(super) fn find_free_variables(&self, expr: &Expression, bound: &[String]) -> Vec<String> {
        let mut free = Vec::new();
        self.collect_free_vars(expr, bound, &mut free);
        free
    }

    pub(super) fn collect_free_vars(
        &self,
        expr: &Expression,
        bound: &[String],
        free: &mut Vec<String>,
    ) {
        match &expr.kind {
            ExpressionKind::Identifier(name)
                // If not bound locally and not already captured, and exists in enclosing scope
                if !bound.contains(name)
                    && !free.contains(name)
                    && (self.lookup_local(name).is_some()
                        || self.lookup_capture(name).is_some()
                        || self.global_mutables.contains(name)
                        || self.function_needs_closure(name)
                        || (self.collecting_function_refs
                            && self.functions.iter().any(|function| function.name == *name)))
                => {
                free.push(name.clone());
            }
            ExpressionKind::Binary { left, right, .. } => {
                self.collect_free_vars(left, bound, free);
                self.collect_free_vars(right, bound, free);
            }
            ExpressionKind::Unary { operand, .. } => {
                self.collect_free_vars(operand, bound, free);
            }
            ExpressionKind::Call { callee, args, .. } => {
                self.collect_free_vars(callee, bound, free);
                for arg in args {
                    self.collect_free_vars(&arg.value, bound, free);
                }
            }
            ExpressionKind::FieldAccess { object, .. } => {
                self.collect_free_vars(object, bound, free);
            }
            ExpressionKind::OptionalAccess { object, .. } => {
                self.collect_free_vars(object, bound, free);
            }
            ExpressionKind::Index { object, index } => {
                self.collect_free_vars(object, bound, free);
                self.collect_free_vars(index, bound, free);
            }
            ExpressionKind::IfExpr {
                condition,
                then_expr,
                else_expr,
            } => {
                self.collect_free_vars(condition, bound, free);
                self.collect_free_vars(then_expr, bound, free);
                self.collect_free_vars(else_expr, bound, free);
            }
            ExpressionKind::Map(entries) => {
                for (key, value) in entries {
                    self.collect_free_vars(key, bound, free);
                    self.collect_free_vars(value, bound, free);
                }
            }
            ExpressionKind::Tuple(elements) => {
                for element in elements {
                    self.collect_free_vars(element, bound, free);
                }
            }
            ExpressionKind::StructLiteral { fields, .. } => {
                for (_, value) in fields {
                    self.collect_free_vars(value, bound, free);
                }
            }
            ExpressionKind::Block(block) => {
                let mut block_bound = bound.to_vec();
                for stmt in &block.statements {
                    self.collect_free_vars_stmt(stmt, &mut block_bound, free);
                }
            }
            ExpressionKind::Array(elements) => {
                for elem in elements {
                    self.collect_free_vars(elem, bound, free);
                }
            }
            ExpressionKind::Lambda { params, body } => {
                // Lambda creates new bindings
                let mut inner_bound: Vec<String> = bound.to_vec();
                for p in params {
                    inner_bound.push(p.name.clone());
                }
                self.collect_free_vars(body, &inner_bound, free);
            }
            ExpressionKind::Match { subject, arms } => {
                self.collect_free_vars(subject, bound, free);
                for arm in arms {
                    // Pattern may introduce bindings
                    let mut arm_bound = bound.to_vec();
                    self.collect_pattern_bindings(&arm.pattern, &mut arm_bound);
                    if let Some(guard) = &arm.guard {
                        self.collect_free_vars(guard, &arm_bound, free);
                    }
                    self.collect_free_vars(&arm.body, &arm_bound, free);
                }
            }
            ExpressionKind::Range { start, end, .. } => {
                if let Some(start) = start {
                    self.collect_free_vars(start, bound, free);
                }
                if let Some(end) = end {
                    self.collect_free_vars(end, bound, free);
                }
            }
            ExpressionKind::Cast { expr, .. } | ExpressionKind::TypeCheck { expr, .. } => {
                self.collect_free_vars(expr, bound, free);
            }
            ExpressionKind::Assign { target, value }
            | ExpressionKind::CompoundAssign { target, value, .. } => {
                self.collect_free_vars(target, bound, free);
                self.collect_free_vars(value, bound, free);
            }
            ExpressionKind::Spawn(inner) | ExpressionKind::Try(inner) => {
                self.collect_free_vars(inner, bound, free);
            }
            ExpressionKind::Select(arms) => {
                for arm in arms {
                    match &arm.kind {
                        SelectArmKind::Recv { channel, variable } => {
                            self.collect_free_vars(channel, bound, free);
                            let mut arm_bound = bound.to_vec();
                            if let Some(variable) = variable {
                                arm_bound.push(variable.clone());
                            }
                            self.collect_free_vars(&arm.body, &arm_bound, free);
                        }
                        SelectArmKind::Send { channel, value } => {
                            self.collect_free_vars(channel, bound, free);
                            self.collect_free_vars(value, bound, free);
                            self.collect_free_vars(&arm.body, bound, free);
                        }
                        SelectArmKind::Default => {
                            self.collect_free_vars(&arm.body, bound, free);
                        }
                    }
                }
            }
            ExpressionKind::MethodCall { receiver, args, .. } => {
                self.collect_free_vars(receiver, bound, free);
                for arg in args {
                    self.collect_free_vars(&arg.value, bound, free);
                }
            }
            // Simple expressions with no variable references
            ExpressionKind::IntLiteral(_)
            | ExpressionKind::FloatLiteral(_)
            | ExpressionKind::StringLiteral(_)
            | ExpressionKind::CharLiteral(_)
            | ExpressionKind::BoolLiteral(_)
            | ExpressionKind::Null => {}
            // Handle other cases
            _ => {}
        }
    }

    pub(super) fn collect_free_vars_stmt(
        &self,
        stmt: &Statement,
        bound: &mut Vec<String>,
        free: &mut Vec<String>,
    ) {
        match &stmt.kind {
            StatementKind::Expression(expr) => {
                self.collect_free_vars(expr, bound, free);
            }
            StatementKind::VarDecl {
                pattern,
                initializer: Some(init),
                ..
            } => {
                self.collect_free_vars(init, bound, free);
                // A declaration shadows an enclosing binding from this point
                // onward in the lexical block.  Keep the initializer's lookup
                // against the enclosing scope, then add the new bindings.
                self.collect_pattern_bindings(pattern, bound);
            }
            StatementKind::VarDecl {
                pattern,
                initializer: None,
                ..
            } => {
                self.collect_pattern_bindings(pattern, bound);
            }
            StatementKind::ConstDecl {
                name, initializer, ..
            } => {
                self.collect_free_vars(initializer, bound, free);
                bound.push(name.clone());
            }
            StatementKind::Return(Some(expr)) => {
                self.collect_free_vars(expr, bound, free);
            }
            StatementKind::Break(Some(expr)) => {
                self.collect_free_vars(expr, bound, free);
            }
            StatementKind::If {
                condition,
                then_branch,
                else_branch,
            } => {
                self.collect_free_vars(condition, bound, free);
                let mut then_bound = bound.clone();
                for s in &then_branch.statements {
                    self.collect_free_vars_stmt(s, &mut then_bound, free);
                }
                if let Some(eb) = else_branch {
                    let mut else_bound = bound.clone();
                    for s in &eb.statements {
                        self.collect_free_vars_stmt(s, &mut else_bound, free);
                    }
                }
            }
            StatementKind::While { condition, body } => {
                self.collect_free_vars(condition, bound, free);
                let mut body_bound = bound.clone();
                for s in &body.statements {
                    self.collect_free_vars_stmt(s, &mut body_bound, free);
                }
            }
            StatementKind::For {
                variable,
                iterable,
                body,
            } => {
                self.collect_free_vars(iterable, bound, free);
                let mut body_bound = bound.clone();
                body_bound.push(variable.clone());
                for s in &body.statements {
                    self.collect_free_vars_stmt(s, &mut body_bound, free);
                }
            }
            StatementKind::Loop { body } => {
                let mut body_bound = bound.clone();
                for s in &body.statements {
                    self.collect_free_vars_stmt(s, &mut body_bound, free);
                }
            }
            StatementKind::Block(block) => {
                let mut block_bound = bound.clone();
                for s in &block.statements {
                    self.collect_free_vars_stmt(s, &mut block_bound, free);
                }
            }
            _ => {}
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
        let free_vars = self.find_free_variables(body, &param_names);

        if free_vars.len() > u8::MAX as usize {
            self.errors.push(CodegenError::GenericError {
                message: format!(
                    "Too many closure captures: {} (maximum is {})",
                    free_vars.len(),
                    u8::MAX
                ),
            });
            return;
        }

        // Capture values in traversal order. Root mutable cells are captured
        // as cells, not dereferenced payloads, so existing closure semantics
        // remain intact.
        for var_name in &free_vars {
            if let Some(slot) = self.resolve_local(var_name) {
                self.emit_opcode(Opcode::LoadLocal);
                self.emit_u16(slot);
                if copy_captures {
                    self.emit_copy_value();
                }
            } else if let Some(capture_idx) = self.lookup_capture(var_name) {
                self.emit_opcode(Opcode::LoadCapture);
                self.emit_u8(capture_idx);
                if copy_captures {
                    self.emit_copy_value();
                }
            } else if self.function_needs_closure(var_name) {
                // Bind the helper while its root cells are still in scope.
                // Nested lambdas then capture the same function value.
                self.emit_function_reference(var_name);
            } else {
                // Keep bytecode structurally valid while reporting the
                // unresolved capture through the normal codegen error path.
                let null_idx = self.add_constant(Constant::Null);
                self.emit_opcode(Opcode::LoadConst);
                self.emit_u16(null_idx);
            }
        }

        self.emit_opcode(Opcode::Jump);
        let skip_jump = self.current_offset();
        self.emit_i16(0);
        let lambda_start = self.current_offset();

        let captured_global_mutables: HashSet<String> = free_vars
            .iter()
            .filter(|name| match self.resolve_local(name) {
                Some(slot) => self.is_global_mutable_slot(name, slot),
                None => self.capture_global_mutables.contains(*name),
            })
            .cloned()
            .collect();

        let prev_locals = std::mem::take(&mut self.locals);
        let prev_next_local = self.next_local;
        let prev_captures = std::mem::take(&mut self.captures);
        let prev_capture_globals = std::mem::take(&mut self.capture_global_mutables);
        let prev_main_scope = self.main_scope;
        self.locals = vec![HashMap::new()];
        self.next_local = 0;
        self.captures = free_vars.clone();
        self.capture_global_mutables = captured_global_mutables;
        self.main_scope = false;

        for param in params {
            self.define_local(&param.name);
        }

        self.generate_expression(body);
        self.emit_opcode(Opcode::Return);

        self.locals = prev_locals;
        self.next_local = prev_next_local;
        self.captures = prev_captures;
        self.capture_global_mutables = prev_capture_globals;
        self.main_scope = prev_main_scope;

        self.patch_jump(skip_jump, self.current_offset());

        if free_vars.is_empty() {
            let func_idx = self.add_constant(Constant::Function(lambda_start));
            self.emit_opcode(Opcode::LoadConst);
            self.emit_u16(func_idx);
        } else {
            self.emit_opcode(Opcode::MakeClosure);
            self.emit_checked_u16(lambda_start, "closure code offset");
            self.emit_u8(free_vars.len() as u8);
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
            || self.lookup_capture(name).is_some()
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
        if wrapper_offset > u16::MAX as usize {
            self.errors.push(CodegenError::GenericError {
                message: format!(
                    "spawn wrapper code offset {} exceeds the bytecode limit of {}",
                    wrapper_offset,
                    u16::MAX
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
        // Spawn is four bytes (opcode + u16 offset + u8 arity), followed by
        // the three-byte parent jump.
        let wrapper_offset = self.current_offset() + 7;
        if wrapper_offset > u16::MAX as usize {
            self.errors.push(CodegenError::GenericError {
                message: format!(
                    "spawn wrapper code offset {} exceeds the bytecode limit of {}",
                    wrapper_offset,
                    u16::MAX
                ),
            });
            self.emit_opcode(Opcode::Pop);
            return;
        }
        self.emit_opcode(Opcode::Spawn);
        self.emit_checked_u16(wrapper_offset, "spawn code offset");
        self.emit_u8(1);

        self.emit_opcode(Opcode::Jump);
        let skip_wrapper = self.current_offset();
        self.emit_i16(0);
        let Some(actual_wrapper_offset) =
            self.emit_spawn_wrapper(inner.span.line, inner.span.column)
        else {
            return;
        };
        self.patch_jump(skip_wrapper, self.current_offset());
        debug_assert_eq!(actual_wrapper_offset, wrapper_offset);
    }
}

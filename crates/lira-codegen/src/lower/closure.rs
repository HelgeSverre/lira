//! Free-variable analysis, lambdas, function values, and indirect calls.

use super::*;

// ====================================================================== //
// Lambdas and closures                                                    //
// ====================================================================== //

/// The names an expression reads that it does not itself bind.
///
/// A lambda captures exactly these. Scopes are tracked properly rather than
/// collecting every identifier and subtracting: a name declared partway through
/// the body shadows an outer one only from its declaration onward.
pub(super) fn free_variables(expr: &Expression, bound: &[String]) -> Vec<String> {
    let mut collector = FreeVars {
        scopes: vec![bound.to_vec()],
        found: Vec::new(),
    };
    collector.visit_expr(expr);
    collector.found
}

pub(super) struct FreeVars {
    scopes: Vec<Vec<String>>,
    found: Vec<String>,
}

impl FreeVars {
    pub(super) fn is_bound(&self, name: &str) -> bool {
        self.scopes
            .iter()
            .any(|scope| scope.iter().any(|bound| bound == name))
    }

    pub(super) fn bind(&mut self, name: &str) {
        if let Some(scope) = self.scopes.last_mut() {
            scope.push(name.to_string());
        }
    }

    pub(super) fn use_name(&mut self, name: &str) {
        if !self.is_bound(name) && !self.found.iter().any(|seen| seen == name) {
            self.found.push(name.to_string());
        }
    }

    pub(super) fn bind_pattern(&mut self, pattern: &Pattern) {
        match &pattern.kind {
            PatternKind::Variable(name) => self.bind(name),
            PatternKind::Binding { name, pattern } => {
                self.bind(name);
                self.bind_pattern(pattern);
            }
            PatternKind::Tuple(items) | PatternKind::Or(items) => {
                for item in items {
                    self.bind_pattern(item);
                }
            }
            PatternKind::Constructor { fields, .. } => {
                for field in fields {
                    self.bind_pattern(field);
                }
            }
            PatternKind::Struct { fields, .. } => {
                for (_, field) in fields {
                    self.bind_pattern(field);
                }
            }
            PatternKind::Wildcard | PatternKind::Literal(_) | PatternKind::Range { .. } => {}
        }
    }

    pub(super) fn visit_block(&mut self, block: &AstBlock) {
        self.scopes.push(Vec::new());
        for stmt in &block.statements {
            self.visit_stmt(stmt);
        }
        self.scopes.pop();
    }

    pub(super) fn visit_stmt(&mut self, stmt: &Statement) {
        match &stmt.kind {
            StatementKind::VarDecl {
                pattern,
                initializer,
                ..
            } => {
                // The initialiser is evaluated before the name comes into scope.
                if let Some(init) = initializer {
                    self.visit_expr(init);
                }
                self.bind_pattern(pattern);
            }
            StatementKind::ConstDecl {
                name, initializer, ..
            } => {
                self.visit_expr(initializer);
                self.bind(name);
            }
            StatementKind::Expression(expr) | StatementKind::Return(Some(expr)) => {
                self.visit_expr(expr)
            }
            StatementKind::Break(Some(expr)) => self.visit_expr(expr),
            StatementKind::If {
                condition,
                then_branch,
                else_branch,
            } => {
                self.visit_expr(condition);
                self.visit_block(then_branch);
                if let Some(block) = else_branch {
                    self.visit_block(block);
                }
            }
            StatementKind::While { condition, body } => {
                self.visit_expr(condition);
                self.visit_block(body);
            }
            StatementKind::Loop { body } => self.visit_block(body),
            StatementKind::For {
                variable,
                iterable,
                body,
            } => {
                self.visit_expr(iterable);
                self.scopes.push(vec![variable.clone()]);
                for stmt in &body.statements {
                    self.visit_stmt(stmt);
                }
                self.scopes.pop();
            }
            StatementKind::Block(block) => self.visit_block(block),
            _ => {}
        }
    }

    pub(super) fn visit_expr(&mut self, expr: &Expression) {
        match &expr.kind {
            ExpressionKind::Identifier(name) => self.use_name(name),

            ExpressionKind::Lambda { params, body } => {
                // A nested lambda's own parameters are bound inside it; anything
                // else it reads is free here too, and is captured twice — once
                // into this closure, once into the inner one.
                self.scopes
                    .push(params.iter().map(|p| p.name.clone()).collect());
                self.visit_expr(body);
                self.scopes.pop();
            }

            ExpressionKind::Match { subject, arms } => {
                self.visit_expr(subject);
                for arm in arms {
                    self.scopes.push(Vec::new());
                    self.bind_pattern(&arm.pattern);
                    if let Some(guard) = &arm.guard {
                        self.visit_expr(guard);
                    }
                    self.visit_expr(&arm.body);
                    self.scopes.pop();
                }
            }

            ExpressionKind::Binary { left, right, .. } => {
                self.visit_expr(left);
                self.visit_expr(right);
            }
            ExpressionKind::Unary { operand, .. } => self.visit_expr(operand),
            ExpressionKind::Call { callee, args, .. } => {
                self.visit_expr(callee);
                for arg in args {
                    self.visit_expr(&arg.value);
                }
            }
            ExpressionKind::MethodCall { receiver, args, .. } => {
                self.visit_expr(receiver);
                for arg in args {
                    self.visit_expr(&arg.value);
                }
            }
            ExpressionKind::FieldAccess { object, .. }
            | ExpressionKind::OptionalAccess { object, .. } => self.visit_expr(object),
            ExpressionKind::Index { object, index } => {
                self.visit_expr(object);
                self.visit_expr(index);
            }
            ExpressionKind::Array(items) | ExpressionKind::Tuple(items) => {
                for item in items {
                    self.visit_expr(item);
                }
            }
            ExpressionKind::Map(pairs) => {
                for (key, value) in pairs {
                    self.visit_expr(key);
                    self.visit_expr(value);
                }
            }
            ExpressionKind::StructLiteral { fields, .. } => {
                for (_, value) in fields {
                    self.visit_expr(value);
                }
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
            ExpressionKind::Range { start, end, .. } => {
                if let Some(start) = start {
                    self.visit_expr(start);
                }
                if let Some(end) = end {
                    self.visit_expr(end);
                }
            }
            ExpressionKind::Cast { expr, .. } | ExpressionKind::TypeCheck { expr, .. } => {
                self.visit_expr(expr)
            }
            ExpressionKind::Assign { target, value } => {
                self.visit_expr(target);
                self.visit_expr(value);
            }
            ExpressionKind::CompoundAssign { target, value, .. } => {
                self.visit_expr(target);
                self.visit_expr(value);
            }
            ExpressionKind::Block(block) => self.visit_block(block),
            ExpressionKind::Spawn(inner) | ExpressionKind::Try(inner) => self.visit_expr(inner),
            ExpressionKind::Select(arms) => {
                for arm in arms {
                    self.scopes.push(Vec::new());
                    match &arm.kind {
                        lirac::ast::SelectArmKind::Recv { channel, variable } => {
                            self.visit_expr(channel);
                            if let Some(variable) = variable {
                                self.bind(variable);
                            }
                        }
                        lirac::ast::SelectArmKind::Send { value, channel } => {
                            self.visit_expr(value);
                            self.visit_expr(channel);
                        }
                        lirac::ast::SelectArmKind::Default => {}
                    }
                    self.visit_expr(&arm.body);
                    self.scopes.pop();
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
}

impl<'a> Lowerer<'a> {
    /// The Cranelift signature of a callable function value.
    ///
    /// Every one takes its own closure object as the first argument, so a
    /// lambda that captures and one that does not are called identically.
    pub(super) fn closure_signature(
        &self,
        params: &[Type],
        ret: &Type,
    ) -> CodegenResult<Signature> {
        let mut sig = Signature::new(self.call_conv);
        sig.params.push(AbiParam::new(self.pointer_ty));
        for param in params {
            let clif = repr_of(param)?.clif(self.pointer_ty).ok_or_else(|| {
                CodegenError::unsupported("a function parameter cannot be `void`")
            })?;
            sig.params.push(AbiParam::new(clif));
        }
        if let Some(clif) = repr_of(ret)?.clif(self.pointer_ty) {
            sig.returns.push(AbiParam::new(clif));
        }
        Ok(sig)
    }

    /// Emit the lifted body of one lambda.
    pub(super) fn lower_lambda_body(&mut self, pending: &PendingLambda) -> CodegenResult<()> {
        let sig = self.closure_signature(
            &pending
                .params
                .iter()
                .map(|p| p.ty.clone())
                .collect::<Vec<_>>(),
            &pending.ret,
        )?;

        let frontend_config = self.module.target_config();
        let mut ctx = self.module.make_context();
        ctx.func.signature = sig;
        let mut builder_ctx = FunctionBuilderContext::new();
        {
            let mut builder = FunctionBuilder::new(&mut ctx.func, &mut builder_ctx);
            let entry = builder.create_block();
            builder.append_block_params_for_function_params(entry);
            builder.switch_to_block(entry);
            let env = builder.block_params(entry)[0];

            let ret_ty = pending.ret.clone();
            let mut gen = FuncGen::new(self, builder, ret_ty.clone());
            gen.push_scope();

            // Captures were copied into the object when the closure was built;
            // read them back into ordinary locals.
            for (index, (name, ty)) in pending.captures.iter().enumerate() {
                let offset = CLOSURE_CAPTURES_OFFSET + SLOT_SIZE * index as i32;
                let slot = gen
                    .builder
                    .ins()
                    .load(types::I64, MemFlagsData::trusted(), env, offset);
                let value = gen.slot_to_value(slot, ty)?;
                gen.declare_local(name, ty.clone(), Some(value))?;
            }
            for (index, param) in pending.params.iter().enumerate() {
                let value = gen.builder.block_params(entry)[index + 1];
                gen.declare_local(&param.name, param.ty.clone(), Some(value))?;
            }

            let value = gen.lower_expr_typed(&pending.body, &ret_ty)?;
            if !gen.terminated {
                match value {
                    Some(value) if !matches!(ret_ty, Type::Void) => {
                        gen.builder.ins().return_(&[value]);
                    }
                    _ => {
                        gen.builder.ins().return_(&[]);
                    }
                }
            }
            gen.pop_scope();
            gen.builder.seal_all_blocks();
            gen.builder.finalize(frontend_config);
        }

        self.module
            .define_function(pending.func_id, &mut ctx)
            .map_err(|e| CodegenError::internal(format!("{}: {}", pending.symbol, e)))?;
        self.module.clear_context(&mut ctx);
        Ok(())
    }

    /// Emit the `(env, args...)` wrapper that lets a named function or
    /// `extern fn` be used as a function value. The environment is ignored.
    pub(super) fn lower_fn_wrapper(&mut self, pending: &PendingFnWrapper) -> CodegenResult<()> {
        let (param_types, ret, is_extern) = {
            let info = self.funcs.get(&pending.target).ok_or_else(|| {
                CodegenError::internal(format!("`{}` is missing", pending.target))
            })?;
            (
                info.params.iter().map(|p| p.ty.clone()).collect::<Vec<_>>(),
                info.ret.clone(),
                info.is_extern(),
            )
        };
        let target_id = self.resolve_func_id(&pending.target)?;
        let sig = self.closure_signature(&param_types, &ret)?;

        let frontend_config = self.module.target_config();
        let mut ctx = self.module.make_context();
        ctx.func.signature = sig;
        let mut builder_ctx = FunctionBuilderContext::new();
        {
            let mut builder = FunctionBuilder::new(&mut ctx.func, &mut builder_ctx);
            let entry = builder.create_block();
            builder.append_block_params_for_function_params(entry);
            builder.switch_to_block(entry);
            let args: Vec<Value> = builder.block_params(entry)[1..].to_vec();

            let target_ref = self.module.declare_func_in_func(target_id, builder.func);
            let call = builder.ins().call(target_ref, &args);
            let mut results = builder.inst_results(call).to_vec();
            if is_extern && matches!(ret, Type::Bool) {
                if let Some(raw) = results.first_mut() {
                    *raw = builder.ins().icmp_imm_s(IntCC::NotEqual, *raw, 0);
                }
            }
            builder.ins().return_(&results);

            builder.seal_all_blocks();
            builder.finalize(frontend_config);
        }

        self.module
            .define_function(pending.func_id, &mut ctx)
            .map_err(|e| CodegenError::internal(format!("{}: {}", pending.symbol, e)))?;
        self.module.clear_context(&mut ctx);
        Ok(())
    }
}

impl<'a, 'b, 'c> FuncGen<'a, 'b, 'c> {
    /// Build a closure object for a lambda.
    ///
    /// Captures are copied by value at this point, matching the bytecode VM's
    /// `MakeClosure`, so a closure that outlives the frame it was built in keeps
    /// working — which is the whole point of `make_adder(5)`.
    pub(super) fn lower_lambda(
        &mut self,
        params: &[Parameter],
        body: &Expression,
        recorded: Option<&Type>,
        span: &Span,
    ) -> CodegenResult<Value> {
        let (param_types, ret) = self.lambda_signature(params, body, recorded, span)?;
        let param_infos: Vec<ParamInfo> = params
            .iter()
            .zip(param_types.iter())
            .map(|(param, ty)| ParamInfo {
                name: param.name.clone(),
                ty: ty.clone(),
                default: None,
                is_mutable: param.is_mutable,
            })
            .collect();

        // Anything the body reads that it does not bind itself, and that names a
        // local here, travels with the closure.
        let bound: Vec<String> = params.iter().map(|p| p.name.clone()).collect();
        let mut captures = Vec::new();
        for name in free_variables(body, &bound) {
            if let Some(Binding::Local { ty, .. }) = self.lookup(&name) {
                captures.push((name, ty));
            }
        }

        let symbol = format!("lira__lambda__{}", self.l.next_lambda);
        self.l.next_lambda += 1;
        let sig = self.l.closure_signature(&param_types, &ret)?;
        let func_id = self
            .l
            .module
            .declare_function(&symbol, Linkage::Local, &sig)
            .map_err(|e| CodegenError::internal(e.to_string()))?;
        self.l.lambdas.push(PendingLambda {
            symbol,
            func_id,
            params: param_infos,
            ret,
            captures: captures.clone(),
            body: body.clone(),
        });

        let size = CLOSURE_CAPTURES_OFFSET + SLOT_SIZE * captures.len() as i32;
        let closure = self.alloc_object(size, runtime::KIND_STRUCT)?;
        let code_ref = self.func_ref_by_id(func_id);
        let ptr = self.pointer_ty();
        let code = self.builder.ins().func_addr(ptr, code_ref);
        self.builder
            .ins()
            .store(MemFlagsData::trusted(), code, closure, CLOSURE_CODE_OFFSET);
        let count = self.builder.ins().iconst(types::I64, captures.len() as i64);
        self.builder.ins().store(
            MemFlagsData::trusted(),
            count,
            closure,
            CLOSURE_COUNT_OFFSET,
        );
        for (index, (name, ty)) in captures.iter().enumerate() {
            let binding = self
                .lookup(name)
                .ok_or_else(|| CodegenError::internal(format!("captured `{}` vanished", name)))?;
            let value = self.load_binding(&binding);
            let value = self.copy_value_boundary(value, ty)?;
            let slot = self.value_to_slot(value, ty)?;
            let offset = CLOSURE_CAPTURES_OFFSET + SLOT_SIZE * index as i32;
            self.builder
                .ins()
                .store(MemFlagsData::trusted(), slot, closure, offset);
        }
        Ok(closure)
    }

    /// Parameter and return types of a lambda, from the checker where it
    /// recorded them and from the annotations otherwise.
    pub(super) fn lambda_signature(
        &self,
        params: &[Parameter],
        body: &Expression,
        recorded: Option<&Type>,
        span: &Span,
    ) -> CodegenResult<(Vec<Type>, Type)> {
        let annotated: Vec<Type> = params
            .iter()
            .map(|param| self.l.normalize(layout::type_of_ann(&param.type_ann)))
            .collect();

        // Prefer the checker's type for the lambda as a whole. Inferring the
        // return from the body alone is wrong for a block body: the block
        // expression itself is recorded as `void`, while the lambda returns
        // whatever its `return` produces.
        let ret = match recorded {
            Some(Type::Function { return_type, .. }) => self.l.normalize((**return_type).clone()),
            _ => self
                .infer_or_checked(body)
                .and_then(concrete)
                .unwrap_or(Type::Void),
        };

        for (param, ty) in params.iter().zip(annotated.iter()) {
            if matches!(ty, Type::Any | Type::Unknown) {
                return Err(CodegenError::unsupported_at(
                    format!(
                        "the native backend needs a type annotation on lambda parameter `{}`",
                        param.name
                    ),
                    span,
                ));
            }
        }
        Ok((annotated, ret))
    }

    /// A named function used as a value: a closure object with no captures,
    /// pointing at a wrapper that ignores the environment.
    ///
    /// The object is emitted into read-only data with a relocation, so taking a
    /// function's value costs nothing at run time.
    pub(super) fn function_value(&mut self, key: &str) -> CodegenResult<Value> {
        let data_id = match self.l.fn_values.get(key) {
            Some(id) => *id,
            None => {
                let symbol = format!("lira__fnval__{}", self.l.next_lambda);
                self.l.next_lambda += 1;
                let info =
                    self.l.funcs.get(key).ok_or_else(|| {
                        CodegenError::internal(format!("unknown function `{}`", key))
                    })?;
                let param_types: Vec<Type> = info.params.iter().map(|p| p.ty.clone()).collect();
                let ret = info.ret.clone();
                let sig = self.l.closure_signature(&param_types, &ret)?;
                let wrapper_id = self
                    .l
                    .module
                    .declare_function(&symbol, Linkage::Local, &sig)
                    .map_err(|e| CodegenError::internal(e.to_string()))?;
                self.l.fn_wrappers.push(PendingFnWrapper {
                    symbol: symbol.clone(),
                    func_id: wrapper_id,
                    target: key.to_string(),
                });

                // header, code pointer (relocated), capture count
                let mut image = Vec::with_capacity(CLOSURE_CAPTURES_OFFSET as usize);
                image.extend_from_slice(&(runtime::KIND_STRUCT as u32).to_le_bytes());
                image.extend_from_slice(&0u32.to_le_bytes());
                image.extend_from_slice(&(-1i64).to_le_bytes()); // static, never freed
                image.extend_from_slice(&0i64.to_le_bytes()); // code, filled by the reloc
                image.extend_from_slice(&0i64.to_le_bytes()); // no captures

                let mut description = DataDescription::new();
                description.define(image.into_boxed_slice());
                description.set_align(8);
                let code_ref = self
                    .l
                    .module
                    .declare_func_in_data(wrapper_id, &mut description);
                description.write_function_addr(CLOSURE_CODE_OFFSET as u32, code_ref);

                let data_symbol = format!("{}__value", symbol);
                let id = self
                    .l
                    .module
                    .declare_data(&data_symbol, Linkage::Local, false, false)
                    .map_err(|e| CodegenError::internal(e.to_string()))?;
                self.l
                    .module
                    .define_data(id, &description)
                    .map_err(|e| CodegenError::internal(e.to_string()))?;
                self.l.fn_values.insert(key.to_string(), id);
                id
            }
        };
        let gv = self.global_value(data_id);
        let ptr = self.pointer_ty();
        Ok(self.builder.ins().symbol_value(ptr, gv))
    }

    /// Call a function value: load its code pointer and call through it.
    pub(super) fn lower_indirect_call(
        &mut self,
        callee: &Expression,
        fn_ty: &Type,
        args: &[Argument],
        span: &Span,
    ) -> CodegenResult<Option<Value>> {
        let Type::Function {
            params,
            return_type,
            ..
        } = fn_ty
        else {
            return Err(CodegenError::unsupported_at(
                format!("`{}` is not callable", fn_ty.display_name()),
                span,
            ));
        };
        let params: Vec<Type> = params.iter().map(|t| self.l.normalize(t.clone())).collect();
        let ret = self.l.normalize((**return_type).clone());
        if args.len() != params.len() {
            return Err(CodegenError::unsupported_at(
                format!("this function takes {} argument(s)", params.len()),
                span,
            ));
        }

        let closure = self.lower_expr_value(callee, fn_ty)?;
        let sig = self.l.closure_signature(&params, &ret)?;
        let sig_ref = self.builder.import_signature(sig);
        let ptr = self.pointer_ty();
        let code =
            self.builder
                .ins()
                .load(ptr, MemFlagsData::trusted(), closure, CLOSURE_CODE_OFFSET);

        let mut call_args = Vec::with_capacity(args.len() + 1);
        call_args.push(closure);
        for (arg, ty) in args.iter().zip(params.iter()) {
            call_args.push(self.lower_expr_value(&arg.value, ty)?);
        }
        let call = self.builder.ins().call_indirect(sig_ref, code, &call_args);
        let results = self.builder.inst_results(call);
        let result = results.first().copied();
        Ok(if matches!(ret, Type::Void) {
            None
        } else {
            result
        })
    }
}

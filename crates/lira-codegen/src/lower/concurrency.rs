//! Fiber `spawn` thunks and `select` lowering.

use super::*;

impl<'a> Lowerer<'a> {
    /// Emit the `LiraFiberEntry` thunk for one `spawn` site.
    ///
    /// Native code cannot hand the scheduler a partially applied call, so the
    /// arguments are boxed into a heap cell at the spawn site and unpacked here.
    pub(super) fn lower_spawn_thunk(&mut self, pending: &PendingSpawn) -> CodegenResult<()> {
        let mut sig = Signature::new(self.call_conv);
        sig.params.push(AbiParam::new(self.pointer_ty));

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
            let pointer_ty = self.pointer_ty;

            let mut gen = FuncGen::new(self, builder, Type::Void);
            let mut captured = Vec::with_capacity(pending.env_types.len());
            for (index, ty) in pending.env_types.iter().enumerate() {
                let offset = HEADER_SIZE + SLOT_SIZE * index as i32;
                let slot = gen
                    .builder
                    .ins()
                    .load(types::I64, MemFlagsData::trusted(), env, offset);
                captured.push(gen.slot_to_value(slot, ty)?);
            }

            match &pending.target {
                SpawnTarget::Direct { key } => {
                    let func_id = gen
                        .l
                        .funcs
                        .get(key)
                        .ok_or_else(|| {
                            CodegenError::internal(format!("spawn target `{}` is missing", key))
                        })?
                        .func_id;
                    let func_ref = gen.func_ref_by_id(func_id);
                    let call = gen.builder.ins().call(func_ref, &captured);
                    let _ = gen.builder.inst_results(call);
                }
                SpawnTarget::Indirect { params, ret } => {
                    let closure = captured.first().copied().ok_or_else(|| {
                        CodegenError::internal("indirect spawn has no closure slot")
                    })?;
                    let call_args = &captured[1..];
                    if call_args.len() != params.len() {
                        return Err(CodegenError::internal(
                            "indirect spawn argument count changed after lowering",
                        ));
                    }
                    let sig = gen.l.closure_signature(params, ret)?;
                    let sig_ref = gen.builder.import_signature(sig);
                    let code = gen.builder.ins().load(
                        pointer_ty,
                        MemFlagsData::trusted(),
                        closure,
                        CLOSURE_CODE_OFFSET,
                    );
                    let mut invoke_args = Vec::with_capacity(call_args.len() + 1);
                    invoke_args.push(closure);
                    invoke_args.extend_from_slice(call_args);
                    let call = gen.builder.ins().call_indirect(sig_ref, code, &invoke_args);
                    let _ = gen.builder.inst_results(call);
                }
                SpawnTarget::Virtual { class, method, key } => {
                    let receiver = captured.first().copied().ok_or_else(|| {
                        CodegenError::internal("virtual spawn has no receiver slot")
                    })?;
                    let layout = gen.l.layouts.structs.get(class).ok_or_else(|| {
                        CodegenError::internal(format!("unknown class `{}`", class))
                    })?;
                    let slot = layout.vtable_slot(method).ok_or_else(|| {
                        CodegenError::internal(format!("`{}` has no method `{}`", class, method))
                    })?;
                    let info = gen.l.funcs.get(key).ok_or_else(|| {
                        CodegenError::internal(format!("spawn method `{}` is missing", key))
                    })?;
                    let params = info.params.clone();
                    let ret = info.ret.clone();
                    let call_sig =
                        gen.l
                            .signature_for_types(params.iter().map(|p| &p.ty), &ret, || {
                                CodegenError::internal("a method parameter cannot be void")
                            })?;
                    let sig_ref = gen.builder.import_signature(call_sig);
                    let vtable = gen.builder.ins().load(
                        pointer_ty,
                        MemFlagsData::trusted(),
                        receiver,
                        CLASS_VTABLE_OFFSET,
                    );
                    let code = gen.builder.ins().load(
                        pointer_ty,
                        MemFlagsData::trusted(),
                        vtable,
                        slot as i32 * SLOT_SIZE,
                    );
                    let call = gen.builder.ins().call_indirect(sig_ref, code, &captured);
                    let _ = gen.builder.inst_results(call);
                }
                SpawnTarget::Interface {
                    interface,
                    method,
                    slot,
                    params,
                    ret,
                } => {
                    let receiver = captured.first().copied().ok_or_else(|| {
                        CodegenError::internal("interface spawn has no receiver slot")
                    })?;
                    if captured.len() != params.len() {
                        return Err(CodegenError::internal(format!(
                            "spawned interface method `{interface}.{method}` argument count changed after lowering"
                        )));
                    }
                    let call_sig = gen.l.signature_for_types(params, ret, || {
                        CodegenError::internal("an interface method parameter cannot be void")
                    })?;
                    let sig_ref = gen.builder.import_signature(call_sig);
                    let method_index = gen.builder.ins().iconst(types::I32, *slot as i64);
                    let code = gen.call_rt_value(
                        "lira_rt_interface_method_slot",
                        &[receiver, method_index],
                    )?;
                    let call = gen.builder.ins().call_indirect(sig_ref, code, &captured);
                    let _ = gen.builder.inst_results(call);
                }
            }
            gen.builder.ins().return_(&[]);
            gen.builder.seal_all_blocks();
            gen.builder.finalize(frontend_config);
        }

        self.module
            .define_function(pending.func_id, &mut ctx)
            .map_err(|e| CodegenError::internal(format!("{}: {}", pending.symbol, e)))?;
        self.module.clear_context(&mut ctx);
        Ok(())
    }
}

// ====================================================================== //
// spawn                                                                   //
// ====================================================================== //

impl<'a, 'b, 'c> FuncGen<'a, 'b, 'c> {
    /// Lower `spawn f(a, b)`.
    ///
    /// The scheduler can only start a fiber from a `void(*)(void*)`, so the
    /// arguments are evaluated now, boxed into a heap cell, and unpacked by a
    /// thunk generated for this call site (see `Lowerer::lower_spawn_thunk`).
    pub(super) fn lower_spawn(&mut self, call: &Expression, span: &Span) -> CodegenResult<Value> {
        let (target, values, env_types) = match &call.kind {
            ExpressionKind::Call {
                callee,
                args,
                type_args,
            } if !self.is_spawn_builtin_call(callee) => {
                self.lower_spawn_call(callee, args, type_args, span)?
            }
            ExpressionKind::Call { .. } => self.lower_spawn_body(call, span)?,
            ExpressionKind::MethodCall {
                receiver,
                method,
                args,
                type_args,
            } => self.lower_spawn_method(receiver, method, args, type_args, span)?,
            _ => self.lower_spawn_body(call, span)?,
        };

        let env_size = HEADER_SIZE + SLOT_SIZE * values.len() as i32;
        let env = self.alloc_object(env_size, runtime::KIND_STRUCT)?;
        for (index, (value, ty)) in values.iter().zip(env_types.iter()).enumerate() {
            let slot = self.value_to_slot(*value, ty)?;
            let offset = HEADER_SIZE + SLOT_SIZE * index as i32;
            self.builder
                .ins()
                .store(MemFlagsData::trusted(), slot, env, offset);
        }

        let symbol = format!("lira__spawn__{}", self.l.next_spawn);
        self.l.next_spawn += 1;
        let mut sig = Signature::new(self.l.call_conv);
        sig.params.push(AbiParam::new(self.l.pointer_ty));
        let func_id = self
            .l
            .module
            .declare_function(&symbol, Linkage::Local, &sig)
            .map_err(|e| CodegenError::internal(e.to_string()))?;
        self.l.spawns.push(PendingSpawn {
            symbol,
            func_id,
            target,
            env_types,
        });

        let thunk = self.func_ref_by_id(func_id);
        let ptr = self.pointer_ty();
        let thunk_addr = self.builder.ins().func_addr(ptr, thunk);
        let fiber_id = self.call_rt_value("lira_rt_spawn", &[thunk_addr, env])?;
        self.call_rt_value("lira_rt_any_box_fiber", &[fiber_id])
    }

    /// Builtin calls and non-call expressions run in a zero-argument child
    /// closure. Call operands are lowered into parent locals first, matching
    /// direct spawn's eager, exactly-once argument evaluation while allowing
    /// the builtin itself to execute on the child fiber.
    pub(super) fn lower_spawn_body(
        &mut self,
        expression: &Expression,
        span: &Span,
    ) -> CodegenResult<(SpawnTarget, Vec<Value>, Vec<Type>)> {
        let mut body = expression.clone();
        if let ExpressionKind::Call { callee, args, .. } = &expression.kind {
            if matches!(&callee.kind, ExpressionKind::Identifier(_)) {
                let mut staged = Vec::with_capacity(args.len());
                for argument in args {
                    let ty = self.ty_of(&argument.value)?;
                    let value = self.lower_expr_value(&argument.value, &ty)?;
                    let temp = self.fresh_spawn_temp_name();
                    self.declare_local(&temp, ty, Some(value))?;
                    staged.push(Argument {
                        name: None,
                        value: Expression {
                            id: NodeId::new(0),
                            kind: ExpressionKind::Identifier(temp),
                            span: argument.value.span.clone(),
                        },
                        span: argument.span.clone(),
                    });
                }
                body = Expression {
                    id: NodeId::new(0),
                    kind: ExpressionKind::Call {
                        callee: Box::new((**callee).clone()),
                        type_args: Vec::new(),
                        args: staged,
                    },
                    span: expression.span.clone(),
                };
            }
        }

        let closure_ty = Type::Function {
            params: Vec::new(),
            return_type: Box::new(Type::Void),
            required_params: 0,
        };
        let closure = self.lower_lambda(&[], &body, Some(&closure_ty), span)?;
        Ok((
            SpawnTarget::Indirect {
                params: Vec::new(),
                ret: Type::Void,
            },
            vec![closure],
            vec![closure_ty],
        ))
    }

    pub(super) fn fresh_spawn_temp_name(&mut self) -> String {
        loop {
            let candidate = self.l.next_spawn_temp;
            self.l.next_spawn_temp += 1;
            let name = format!("__lira_native_spawn_{candidate}");
            if self.lookup(&name).is_none() {
                return name;
            }
        }
    }

    pub(super) fn is_spawn_builtin_call(&self, callee: &Expression) -> bool {
        let ExpressionKind::Identifier(name) = &callee.kind else {
            return false;
        };
        if self.l.funcs.contains_key(name) {
            return false;
        }
        matches!(
            name.as_str(),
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
                | "sqrt"
                | "abs"
                | "floor"
                | "ceil"
                | "trunc"
                | "is_nan"
                | "is_infinite"
                | "is_finite"
        ) || runtime::builtin(name).is_some()
    }

    /// Prepare a spawn whose callee is represented by a normal call AST node.
    pub(super) fn lower_spawn_call(
        &mut self,
        callee: &Expression,
        args: &[Argument],
        type_args: &[lirac::ast::TypeExpr],
        span: &Span,
    ) -> CodegenResult<(SpawnTarget, Vec<Value>, Vec<Type>)> {
        match &callee.kind {
            ExpressionKind::Identifier(name) => {
                if let Some(binding) = self.lookup(name) {
                    let fn_ty = match &binding {
                        Binding::Local { ty, .. } => ty.clone(),
                        Binding::Global(global) => global.ty.clone(),
                    };
                    if let Type::Function {
                        ref params,
                        ref return_type,
                        ..
                    } = fn_ty
                    {
                        let params: Vec<Type> = params
                            .iter()
                            .map(|ty| self.l.normalize(ty.clone()))
                            .collect();
                        if args.len() != params.len() {
                            return Err(CodegenError::unsupported_at(
                                format!("this function takes {} argument(s)", params.len()),
                                span,
                            ));
                        }
                        let closure = self.lower_expr_value(callee, &fn_ty)?;
                        let mut values = vec![closure];
                        for (arg, ty) in args.iter().zip(params.iter()) {
                            values.push(self.lower_expr_value(&arg.value, ty)?);
                        }
                        let mut env_types = vec![fn_ty.clone()];
                        env_types.extend(params.iter().cloned());
                        return Ok((
                            SpawnTarget::Indirect {
                                params,
                                ret: self.l.normalize((**return_type).clone()),
                            },
                            values,
                            env_types,
                        ));
                    }
                }
                if self.l.generic_index.contains_key(name) {
                    let explicit: Vec<Type> = type_args
                        .iter()
                        .map(|ty| self.l.resolve_ann(ty, &HashSet::new()))
                        .collect::<CodegenResult<_>>()?;
                    let call_arg_types: Vec<Type> = args
                        .iter()
                        .map(|arg| self.ty_of(&arg.value))
                        .collect::<CodegenResult<_>>()?;
                    let inferred = self
                        .l
                        .infer_type_args(name, &call_arg_types, &explicit, None, None)
                        .ok_or_else(|| {
                            CodegenError::unsupported_at(
                                format!("cannot work out the type arguments for `{}`", name),
                                span,
                            )
                        })?;
                    let key = self.l.instantiate_fn(name, &inferred, span)?;
                    let info =
                        self.l.funcs.get(&key).ok_or_else(|| {
                            CodegenError::internal(format!("`{}` disappeared", key))
                        })?;
                    let arg_types: Vec<Type> = info.params.iter().map(|p| p.ty.clone()).collect();
                    let (values, _) = self.build_user_call_args(&key, None, args, span)?;
                    return Ok((SpawnTarget::Direct { key }, values, arg_types));
                }
                if self.l.funcs.contains_key(name) {
                    let info =
                        self.l.funcs.get(name).ok_or_else(|| {
                            CodegenError::internal(format!("`{}` disappeared", name))
                        })?;
                    let arg_types: Vec<Type> = info.params.iter().map(|p| p.ty.clone()).collect();
                    let (values, _) = self.build_user_call_args(name, None, args, span)?;
                    return Ok((SpawnTarget::Direct { key: name.clone() }, values, arg_types));
                }
                if let Some(first) = args.first() {
                    let receiver_ty = self.ty_of(&first.value)?;
                    if let Some(key) = self.impl_key_for(&receiver_ty, name) {
                        let receiver =
                            self.method_receiver_value(&first.value, &receiver_ty, &key)?;
                        let info = self.l.funcs.get(&key).ok_or_else(|| {
                            CodegenError::internal(format!("`{}` disappeared", key))
                        })?;
                        let arg_types: Vec<Type> =
                            info.params.iter().map(|p| p.ty.clone()).collect();
                        let (values, _) =
                            self.build_user_call_args(&key, Some(receiver), &args[1..], span)?;
                        return Ok((SpawnTarget::Direct { key }, values, arg_types));
                    }
                }
                Err(CodegenError::unsupported_at(
                    format!("unknown function `{}`", name),
                    span,
                ))
            }
            ExpressionKind::Path { segments } => {
                let [type_name, member] = segments.as_slice() else {
                    return Err(CodegenError::unsupported_at(
                        "only `Type::member` paths are callable in native spawn",
                        span,
                    ));
                };
                let key = fn_key(Some(type_name), member);
                if self.l.generic_index.contains_key(&key) {
                    let explicit: Vec<Type> = type_args
                        .iter()
                        .map(|ty| self.l.resolve_ann(ty, &HashSet::new()))
                        .collect::<CodegenResult<_>>()?;
                    let call_arg_types: Vec<Type> = args
                        .iter()
                        .map(|arg| self.ty_of(&arg.value))
                        .collect::<CodegenResult<_>>()?;
                    let inferred = self
                        .l
                        .infer_type_args(&key, &call_arg_types, &explicit, None, None)
                        .ok_or_else(|| {
                            CodegenError::unsupported_at(
                                format!("cannot work out the type arguments for `{}`", key),
                                span,
                            )
                        })?;
                    let instance = self.l.instantiate_fn(&key, &inferred, span)?;
                    let info = self.l.funcs.get(&instance).ok_or_else(|| {
                        CodegenError::internal(format!("`{}` disappeared", instance))
                    })?;
                    let arg_types: Vec<Type> = info.params.iter().map(|p| p.ty.clone()).collect();
                    let (values, _) = self.build_user_call_args(&instance, None, args, span)?;
                    return Ok((SpawnTarget::Direct { key: instance }, values, arg_types));
                }
                let info = self.l.funcs.get(&key).ok_or_else(|| {
                    CodegenError::unsupported_at(format!("unknown method `{}`", key), span)
                })?;
                let arg_types: Vec<Type> = info.params.iter().map(|p| p.ty.clone()).collect();
                let (values, _) = self.build_user_call_args(&key, None, args, span)?;
                Ok((SpawnTarget::Direct { key }, values, arg_types))
            }
            ExpressionKind::FieldAccess { object, field } => {
                if let ExpressionKind::Identifier(type_name) = &object.kind {
                    if self.lookup(type_name).is_none()
                        && (self.l.layouts.is_aggregate(type_name)
                            || self.l.layouts.generics.contains_key(type_name))
                    {
                        let key = fn_key(Some(type_name), field);
                        if self.l.generic_index.contains_key(&key) {
                            let explicit: Vec<Type> = type_args
                                .iter()
                                .map(|ty| self.l.resolve_ann(ty, &HashSet::new()))
                                .collect::<CodegenResult<_>>()?;
                            let call_arg_types: Vec<Type> = args
                                .iter()
                                .map(|arg| self.ty_of(&arg.value))
                                .collect::<CodegenResult<_>>()?;
                            let inferred = self
                                .l
                                .infer_type_args(&key, &call_arg_types, &explicit, None, None)
                                .ok_or_else(|| {
                                    CodegenError::unsupported_at(
                                        format!("cannot work out the type arguments for `{}`", key),
                                        span,
                                    )
                                })?;
                            let instance = self.l.instantiate_fn(&key, &inferred, span)?;
                            let info = self.l.funcs.get(&instance).ok_or_else(|| {
                                CodegenError::internal(format!("`{}` disappeared", instance))
                            })?;
                            let arg_types: Vec<Type> =
                                info.params.iter().map(|p| p.ty.clone()).collect();
                            let (values, _) =
                                self.build_user_call_args(&instance, None, args, span)?;
                            return Ok((SpawnTarget::Direct { key: instance }, values, arg_types));
                        }
                        let info = self.l.funcs.get(&key).ok_or_else(|| {
                            CodegenError::unsupported_at(
                                format!("unknown static method `{}`", field),
                                span,
                            )
                        })?;
                        let arg_types: Vec<Type> =
                            info.params.iter().map(|p| p.ty.clone()).collect();
                        let (values, _) = self.build_user_call_args(&key, None, args, span)?;
                        return Ok((SpawnTarget::Direct { key }, values, arg_types));
                    }
                }
                self.lower_spawn_method(object, field, args, type_args, span)
            }
            _ => {
                let fn_ty = self.ty_of(callee)?;
                let Type::Function {
                    params,
                    return_type,
                    ..
                } = fn_ty.clone()
                else {
                    return Err(CodegenError::unsupported_at(
                        format!("`{}` is not callable", fn_ty.display_name()),
                        span,
                    ));
                };
                let params: Vec<Type> = params
                    .iter()
                    .map(|ty| self.l.normalize(ty.clone()))
                    .collect();
                if args.len() != params.len() {
                    return Err(CodegenError::unsupported_at(
                        format!("this function takes {} argument(s)", params.len()),
                        span,
                    ));
                }
                let closure = self.lower_expr_value(callee, &fn_ty)?;
                let mut values = vec![closure];
                for (arg, ty) in args.iter().zip(params.iter()) {
                    values.push(self.lower_expr_value(&arg.value, ty)?);
                }
                let mut env_types = vec![fn_ty];
                env_types.extend(params.iter().cloned());
                Ok((
                    SpawnTarget::Indirect {
                        params: params.clone(),
                        ret: self.l.normalize(*return_type),
                    },
                    values,
                    env_types,
                ))
            }
        }
    }

    /// Prepare a spawn of an instance method, including class vtable dispatch.
    pub(super) fn lower_spawn_method(
        &mut self,
        receiver: &Expression,
        method: &str,
        args: &[Argument],
        type_args: &[lirac::ast::TypeExpr],
        span: &Span,
    ) -> CodegenResult<(SpawnTarget, Vec<Value>, Vec<Type>)> {
        let receiver_ty = self.ty_of(receiver)?;
        if let Type::Interface(interface_name) = &receiver_ty {
            if !type_args.is_empty() {
                return Err(CodegenError::unsupported_at(
                    "generic methods on interfaces are not lowered yet",
                    span,
                ));
            }
            let method_layout = self
                .l
                .layouts
                .interface_method(interface_name, method)
                .cloned()
                .ok_or_else(|| {
                    CodegenError::unsupported_at(
                        format!("interface `{interface_name}` has no method `{method}`"),
                        span,
                    )
                })?;
            let receiver_value = self.lower_expr_value(receiver, &receiver_ty)?;
            let explicit = &method_layout.params[1..];
            let mut slots: Vec<Option<Value>> = vec![None; explicit.len()];
            let mut positional = 0usize;
            for arg in args {
                let index = match &arg.name {
                    Some(name) => explicit
                        .iter()
                        .position(|param| param.name == *name)
                        .ok_or_else(|| {
                            CodegenError::unsupported_at(
                                format!("`{method}` has no parameter named `{name}`"),
                                &arg.span,
                            )
                        })?,
                    None => {
                        let index = positional;
                        positional += 1;
                        if index >= explicit.len() {
                            return Err(CodegenError::unsupported_at(
                                format!("too many arguments for `{method}`"),
                                &arg.span,
                            ));
                        }
                        index
                    }
                };
                if slots[index].is_some() {
                    return Err(CodegenError::unsupported_at(
                        format!(
                            "argument `{}` was provided more than once",
                            explicit[index].name
                        ),
                        &arg.span,
                    ));
                }
                slots[index] =
                    Some(self.lower_call_argument_value(&arg.value, &explicit[index].ty)?);
            }
            let mut values = Vec::with_capacity(method_layout.params.len());
            values.push(receiver_value);
            for (index, param) in explicit.iter().enumerate() {
                values.push(match slots[index] {
                    Some(value) => value,
                    None => match &param.default {
                        Some(default) => self.lower_expr_value(default, &param.ty)?,
                        None => {
                            return Err(CodegenError::unsupported_at(
                                format!("missing argument `{}` for `{method}`", param.name),
                                span,
                            ));
                        }
                    },
                });
            }
            let params: Vec<Type> = method_layout
                .params
                .iter()
                .map(|param| param.ty.clone())
                .collect();
            let ret = method_return(&method_layout.signature);
            let target = SpawnTarget::Interface {
                interface: interface_name.clone(),
                method: method.to_owned(),
                slot: method_layout.slot,
                params: params.clone(),
                ret,
            };
            return Ok((target, values, params));
        }
        let (class, key, virtual_call) = match &receiver_ty {
            Type::Struct(name) | Type::Class(name) | Type::Enum(name) => {
                let key = if let Some(key) = self.resolve_method(name, method) {
                    key
                } else if let Some(template_name) = self.l.generic_template_name(name) {
                    let template_key = fn_key(Some(template_name), method);
                    let explicit: Vec<Type> = type_args
                        .iter()
                        .map(|ty| self.l.resolve_ann(ty, &HashSet::new()))
                        .collect::<CodegenResult<_>>()?;
                    let call_arg_types: Vec<Type> = args
                        .iter()
                        .map(|arg| self.ty_of(&arg.value))
                        .collect::<CodegenResult<_>>()?;
                    let inferred = self
                        .l
                        .infer_type_args(
                            &template_key,
                            &call_arg_types,
                            &explicit,
                            Some(&receiver_ty),
                            None,
                        )
                        .ok_or_else(|| {
                            CodegenError::unsupported_at(
                                format!(
                                    "cannot work out the type arguments for `{}`",
                                    template_key
                                ),
                                span,
                            )
                        })?;
                    self.l.instantiate_fn(&template_key, &inferred, span)?
                } else {
                    return Err(CodegenError::unsupported_at(
                        format!("`{}` has no method `{}`", name, method),
                        span,
                    ));
                };
                let virtual_call = self
                    .l
                    .layouts
                    .structs
                    .get(name)
                    .is_some_and(|layout| layout.is_class);
                (Some(name.clone()), key, virtual_call)
            }
            other => {
                let key = self.impl_key_for(other, method).ok_or_else(|| {
                    CodegenError::unsupported_at(
                        format!("`{}` has no method `{}`", other.display_name(), method),
                        span,
                    )
                })?;
                (None, key, false)
            }
        };
        let receiver_value = self.method_receiver_value(receiver, &receiver_ty, &key)?;
        let info = self
            .l
            .funcs
            .get(&key)
            .ok_or_else(|| CodegenError::internal(format!("`{}` disappeared", key)))?;
        let arg_types: Vec<Type> = info.params.iter().map(|p| p.ty.clone()).collect();
        let (values, _) = self.build_user_call_args(&key, Some(receiver_value), args, span)?;
        let target = if virtual_call {
            let class = class.ok_or_else(|| {
                CodegenError::internal("virtual method was resolved without a class")
            })?;
            SpawnTarget::Virtual {
                class,
                method: method.to_string(),
                key,
            }
        } else {
            SpawnTarget::Direct { key }
        };
        Ok((target, values, arg_types))
    }
}

// ====================================================================== //
// select                                                                  //
// ====================================================================== //

impl<'a, 'b, 'c> FuncGen<'a, 'b, 'c> {
    /// Lower `select { ... }`.
    ///
    /// Materialize every channel and send value once, then ask the runtime to
    /// arbitrate all communication arms in one cooperative operation. The
    /// descriptor's ordinal is the original source-arm ordinal, so a default
    /// arm between two communication arms does not renumber their scores.
    pub(super) fn lower_select(
        &mut self,
        arms: &[SelectArm],
        result_ty: &Type,
        span: &Span,
    ) -> CodegenResult<Option<Value>> {
        let default_arm = arms
            .iter()
            .find(|arm| matches!(arm.kind, SelectArmKind::Default));
        let channel_arms: Vec<&SelectArm> = arms
            .iter()
            .filter(|arm| !matches!(arm.kind, SelectArmKind::Default))
            .collect();

        if channel_arms.is_empty() {
            if let Some(arm) = default_arm {
                self.push_scope();
                let value = self.lower_expr_typed(&arm.body, result_ty)?;
                self.pop_scope();
                return Ok(value);
            }
            return Err(CodegenError::unsupported_at(
                "`select` needs at least one arm",
                span,
            ));
        }

        enum NativeArm<'x> {
            Recv {
                arm: &'x SelectArm,
                variable: Option<&'x str>,
                element_ty: Type,
            },
            Send {
                arm: &'x SelectArm,
            },
        }

        // The C ABI is { pointer, i64, u64, u8 + 7 bytes padding }, 32 bytes
        // per descriptor and 8-byte aligned. The stack slot itself is a GC
        // root while this select can yield; no descriptor probing allocates.
        let descriptor_size = channel_arms
            .len()
            .checked_mul(32)
            .ok_or_else(|| CodegenError::internal("select descriptor storage is too large"))?;
        let descriptors = self.builder.create_sized_stack_slot(StackSlotData::new(
            StackSlotKind::ExplicitSlot,
            descriptor_size as u32,
            3,
        ));

        // `lira_rt_select` writes a received slot only after it has selected a
        // receive arm. Keep that slot live across the retry loop.
        let received = self.builder.create_sized_stack_slot(StackSlotData::new(
            StackSlotKind::ExplicitSlot,
            SLOT_SIZE as u32,
            3,
        ));

        let pointer_ty = self.pointer_ty();
        let mut native_arms = Vec::with_capacity(channel_arms.len());
        for (descriptor_index, arm) in channel_arms.iter().enumerate() {
            let offset = (descriptor_index * 32) as i32;
            let channel = match &arm.kind {
                SelectArmKind::Recv { variable, channel } => {
                    let channel_ty = self.ty_of(channel)?;
                    let Type::Channel(element_ty) = &channel_ty else {
                        return Err(CodegenError::unsupported_at(
                            "a receive arm expects a channel",
                            &arm.span,
                        ));
                    };
                    let channel_value = self.lower_expr_value(channel, &channel_ty)?;
                    self.builder
                        .ins()
                        .stack_store(pointer_ty, channel_value, descriptors, offset);
                    // The value field is ignored by receives, but initializing
                    // it makes the descriptor fully defined for C sanitizers.
                    let zero = self.builder.ins().iconst(types::I64, 0);
                    self.builder
                        .ins()
                        .stack_store(pointer_ty, zero, descriptors, offset + 8);
                    let ty = if matches!(element_ty.as_ref(), Type::Unknown | Type::TypeVar(_)) {
                        // An erased `chan()` stores a real LiraAny pointer in
                        // its slot. Keep the receive dynamic as well; reading
                        // that pointer as a scalar would expose the address.
                        Type::Any
                    } else {
                        element_ty.as_ref().clone()
                    };
                    native_arms.push(NativeArm::Recv {
                        arm,
                        variable: variable.as_deref(),
                        element_ty: ty,
                    });
                    0u8
                }
                SelectArmKind::Send { value, channel } => {
                    let channel_ty = self.ty_of(channel)?;
                    let Type::Channel(channel_element_ty) = &channel_ty else {
                        return Err(CodegenError::unsupported_at(
                            "a send arm expects a channel",
                            &arm.span,
                        ));
                    };
                    // `chan()` starts as `Channel<unknown>`. The checker
                    // refines direct bindings, but method bodies are checked
                    // without expression tables, so native lowering must use
                    // the concrete value type at this boundary as well.
                    let element_ty = if matches!(
                        channel_element_ty.as_ref(),
                        Type::Unknown | Type::TypeVar(_)
                    ) {
                        infer_or_checked_with(self.l, &|name| self.binding_type(name), value)
                            .or_else(|| self.infer_or_checked(value))
                            .unwrap_or(Type::Any)
                    } else {
                        channel_element_ty.as_ref().clone()
                    };
                    let channel_value = self.lower_expr_value(channel, &channel_ty)?;
                    self.builder
                        .ins()
                        .stack_store(pointer_ty, channel_value, descriptors, offset);
                    let sent = self.lower_channel_payload(value, &element_ty)?;
                    let slot = self.value_to_slot(sent, &element_ty)?;
                    self.builder
                        .ins()
                        .stack_store(pointer_ty, slot, descriptors, offset + 8);
                    native_arms.push(NativeArm::Send { arm });
                    1u8
                }
                SelectArmKind::Default => unreachable!("filtered out above"),
            };
            let ordinal = arms
                .iter()
                .position(|candidate| std::ptr::eq(candidate, *arm))
                .ok_or_else(|| CodegenError::internal("select arm disappeared during lowering"))?;
            let ordinal_value = self.builder.ins().iconst(types::I64, ordinal as i64);
            self.builder
                .ins()
                .stack_store(pointer_ty, ordinal_value, descriptors, offset + 16);
            let operation = self.builder.ins().iconst(types::I8, i64::from(channel));
            self.builder
                .ins()
                .stack_store(pointer_ty, operation, descriptors, offset + 24);
        }

        let retry = self.builder.create_block();
        let no_ready = self.builder.create_block();
        let dispatch = self.builder.create_block();
        let merge = self.builder.create_block();
        let result_clif = repr_of(result_ty)?.clif(self.pointer_ty());
        if let Some(clif) = result_clif {
            self.builder.append_block_param(merge, clif);
        }
        self.jump_to(retry, &[]);
        self.goto(retry);

        let descriptor_ptr = self.builder.ins().stack_addr(pointer_ty, descriptors, 0);
        let received_ptr = self.builder.ins().stack_addr(pointer_ty, received, 0);
        let count = self
            .builder
            .ins()
            .iconst(types::I64, channel_arms.len() as i64);
        let selected =
            self.call_rt_value("lira_rt_select", &[descriptor_ptr, count, received_ptr])?;
        let no_arm = self.builder.ins().icmp_imm_s(IntCC::Equal, selected, -1);
        self.builder
            .ins()
            .brif(no_arm, no_ready, &[], dispatch, &[]);
        self.terminated = true;

        let body_blocks: Vec<Block> = native_arms
            .iter()
            .map(|_| self.builder.create_block())
            .collect();
        let invalid_dispatch = self.builder.create_block();
        self.goto(dispatch);
        for (index, body_block) in body_blocks.iter().enumerate() {
            let next = if index + 1 == body_blocks.len() {
                invalid_dispatch
            } else {
                self.builder.create_block()
            };
            let arm_index = self
                .builder
                .ins()
                .icmp_imm_s(IntCC::Equal, selected, index as i64);
            self.builder
                .ins()
                .brif(arm_index, *body_block, &[], next, &[]);
            self.terminated = true;
            self.goto(next);
        }
        self.builder.ins().trap(unreachable_trap());
        self.terminated = true;

        let mut merge_reached = false;
        for (native_arm, body_block) in native_arms.iter().zip(body_blocks.iter()) {
            self.goto(*body_block);
            match native_arm {
                NativeArm::Recv {
                    arm,
                    variable,
                    element_ty,
                } => {
                    self.push_scope();
                    if let Some(variable) = variable {
                        let ptr = self.pointer_ty();
                        let slot = self.builder.ins().stack_load(ptr, types::I64, received, 0);
                        let value = if matches!(element_ty, Type::Any) {
                            self.call_rt_value("lira_rt_any_from_slot", &[slot])?
                        } else {
                            self.slot_to_value(slot, element_ty)?
                        };
                        let value = self.copy_value_boundary(value, element_ty)?;
                        self.declare_local(variable, element_ty.clone(), Some(value))?;
                    }
                    let value = self.lower_expr_typed(&arm.body, result_ty)?;
                    if !self.terminated {
                        merge_reached = true;
                        self.jump_expression_result(merge, value, result_ty, &arm.body.span)?;
                    }
                    self.pop_scope();
                }
                NativeArm::Send { arm } => {
                    self.push_scope();
                    let value = self.lower_expr_typed(&arm.body, result_ty)?;
                    if !self.terminated {
                        merge_reached = true;
                        self.jump_expression_result(merge, value, result_ty, &arm.body.span)?;
                    }
                    self.pop_scope();
                }
            }
        }

        // Nothing was ready: use the default, or park and retry with the same
        // descriptor values (so channel/value side effects happen once).
        self.goto(no_ready);
        match default_arm {
            Some(arm) => {
                self.push_scope();
                let value = self.lower_expr_typed(&arm.body, result_ty)?;
                if !self.terminated {
                    merge_reached = true;
                    self.jump_expression_result(merge, value, result_ty, &arm.body.span)?;
                }
                self.pop_scope();
            }
            None => {
                self.call_rt("lira_rt_select_block", &[])?;
                self.jump_to(retry, &[]);
            }
        }

        self.goto(merge);
        if !merge_reached {
            // Every arm returned or broke out.
            self.builder.ins().trap(unreachable_trap());
            self.terminated = true;
        }
        Ok(result_clif.map(|_| self.builder.block_params(merge)[0]))
    }
}

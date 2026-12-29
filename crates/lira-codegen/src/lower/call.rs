//! Direct calls, method dispatch, and built-in lowering.

use super::*;

// ====================================================================== //
// Calls                                                                   //
// ====================================================================== //

impl<'a, 'b, 'c> FuncGen<'a, 'b, 'c> {
    pub(super) fn lower_call(
        &mut self,
        callee: &Expression,
        args: &[Argument],
        span: &Span,
    ) -> CodegenResult<Option<Value>> {
        match &callee.kind {
            ExpressionKind::Identifier(name) => {
                // A local or parameter holding a function value shadows
                // everything else and is called through its code pointer.
                if let Some(binding) = self.lookup(name) {
                    let ty = match &binding {
                        Binding::Local { ty, .. } => ty.clone(),
                        Binding::Global(global) => global.ty.clone(),
                    };
                    if matches!(ty, Type::Function { .. }) {
                        return self.lower_indirect_call(callee, &ty, args, span);
                    }
                }
                if let Some(result) = self.lower_builtin(name, args, span)? {
                    return Ok(result.into_value());
                }
                if self.l.funcs.contains_key(name.as_str()) {
                    return self.lower_user_call(&name.clone(), None, args, span);
                }
                if let Some(result) =
                    self.lower_generic_call(&name.clone(), None, None, args, &[], span)?
                {
                    return Ok(result);
                }
                // The checker lets `impl int { fn abs(self) }` be called as
                // `abs(-5)`, with the receiver as the first argument. The
                // standard library leans on this throughout.
                if let Some(first) = args.first() {
                    let receiver_ty = self.ty_of(&first.value)?;
                    if let Some(key) = self.impl_key_for(&receiver_ty, name) {
                        let self_value = self.lower_expr_value(&first.value, &receiver_ty)?;
                        return self.lower_user_call(&key, Some(self_value), &args[1..], span);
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
                        "only `Type::member` paths are lowered by the native backend",
                        span,
                    ));
                };
                if self.l.layouts.enums.contains_key(type_name) {
                    return self
                        .lower_enum_construction(type_name, member, args, span)
                        .map(Some);
                }
                let key = fn_key(Some(type_name), member);
                self.lower_user_call(&key, None, args, span)
            }
            ExpressionKind::EnumVariant {
                enum_name,
                variant_name,
            } => self
                .lower_enum_construction(enum_name, variant_name, args, span)
                .map(Some),
            ExpressionKind::FieldAccess { object, field } => {
                self.lower_method_call(object, field, args, span)
            }
            // `(|x: int| x * x)(4)` and any other expression that evaluates to
            // a function value.
            _ => {
                let ty = self.ty_of(callee)?;
                if matches!(ty, Type::Function { .. }) {
                    return self.lower_indirect_call(callee, &ty, args, span);
                }
                Err(CodegenError::unsupported_at(
                    format!("`{}` is not callable", ty.display_name()),
                    span,
                ))
            }
        }
    }

    pub(super) fn lower_method_call(
        &mut self,
        receiver: &Expression,
        method: &str,
        args: &[Argument],
        span: &Span,
    ) -> CodegenResult<Option<Value>> {
        self.lower_method_call_with_type_args(receiver, method, args, &[], span)
    }

    pub(super) fn lower_method_call_with_type_args(
        &mut self,
        receiver: &Expression,
        method: &str,
        args: &[Argument],
        type_args: &[Type],
        span: &Span,
    ) -> CodegenResult<Option<Value>> {
        // `super.method()` is a direct call to the parent's implementation, not
        // a dispatch — that is the whole point of writing it.
        if matches!(&receiver.kind, ExpressionKind::Identifier(name) if name == "super") {
            if !type_args.is_empty() {
                return Err(CodegenError::unsupported_at(
                    "explicit type arguments on `super` are not supported",
                    span,
                ));
            }
            return self.lower_super_call(method, args, span);
        }

        // `Counter.new()` and `Counter::new()` both reach here as a call on a
        // bare type name. A local variable of the same name wins.
        if let ExpressionKind::Identifier(name) = &receiver.kind {
            let owner = self.l.layouts.canonical_impl_owner(name);
            if self.lookup(name).is_none()
                && (self.l.layouts.is_aggregate(&owner)
                    || self.l.layouts.generics.contains_key(&owner)
                    || self.l.funcs.contains_key(&fn_key(Some(&owner), method)))
            {
                if self.l.layouts.enums.contains_key(&owner) {
                    return self
                        .lower_enum_construction(&owner, method, args, span)
                        .map(Some);
                }
                let key = fn_key(Some(&owner), method);
                if self.l.generic_index.contains_key(&key) {
                    return match self.lower_generic_call(&key, None, None, args, type_args, span)? {
                        Some(result) => Ok(result),
                        None => Err(CodegenError::unsupported_at(
                            format!("unknown static method `{}`", method),
                            span,
                        )),
                    };
                }
                return self.lower_user_call(&key, None, args, span);
            }
        }

        let receiver_ty = self.ty_of(receiver)?;
        match &receiver_ty {
            Type::Interface(interface_name) => {
                if !type_args.is_empty() {
                    return Err(CodegenError::unsupported_at(
                        "generic methods on interfaces are not lowered yet",
                        span,
                    ));
                }
                let interface = self
                    .l
                    .layouts
                    .interfaces
                    .get(interface_name)
                    .cloned()
                    .ok_or_else(|| {
                        CodegenError::unsupported_at(
                            format!("unknown interface `{interface_name}`"),
                            span,
                        )
                    })?;
                let method_layout = interface.method(method).cloned().ok_or_else(|| {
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
                let mut call_args = Vec::with_capacity(method_layout.params.len());
                call_args.push(receiver_value);
                for (index, param) in explicit.iter().enumerate() {
                    call_args.push(match slots[index] {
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
                let ret = method_return(&method_layout.signature);
                let sig = self.l.signature_for_types(
                    method_layout.params.iter().map(|p| &p.ty),
                    &ret,
                    || {
                        CodegenError::unsupported_at(
                            format!("interface method `{method}` has a void parameter"),
                            span,
                        )
                    },
                )?;
                let sig_ref = self.builder.import_signature(sig);
                let method_index = self
                    .builder
                    .ins()
                    .iconst(types::I32, method_layout.slot as i64);
                let slot = self.call_rt_value(
                    "lira_rt_interface_method_slot",
                    &[receiver_value, method_index],
                )?;
                let call = self.builder.ins().call_indirect(sig_ref, slot, &call_args);
                let result = self.builder.inst_results(call).first().copied();
                return Ok(if matches!(ret, Type::Void) {
                    None
                } else {
                    result
                });
            }
            Type::Array(element_ty) => {
                let element_ty = (**element_ty).clone();
                // A user `impl [int]` / `impl array` method wins over nothing;
                // the three built-in operations stay built in.
                if let Some(key) = self.builtin_impl_key(&receiver_ty, method) {
                    let self_value = self.method_receiver_for_key(receiver, &receiver_ty, &key)?;
                    return self.lower_user_call(&key, self_value, args, span);
                }
                let array = self.lower_expr_value(receiver, &receiver_ty)?;
                return self.lower_array_method(array, &element_ty, method, args, span);
            }
            Type::String
            | Type::Int
            | Type::Float
            | Type::Bool
            | Type::Char
            | Type::Int8
            | Type::Int16
            | Type::Int32
            | Type::Int64
            | Type::UInt8
            | Type::UInt16
            | Type::UInt32
            | Type::UInt64 => {
                if let Some(key) = self.builtin_impl_key(&receiver_ty, method) {
                    let self_value = self.method_receiver_for_key(receiver, &receiver_ty, &key)?;
                    return self.lower_user_call(&key, self_value, args, span);
                }
                if matches!(receiver_ty, Type::String) && method == "len" && args.is_empty() {
                    let value = self.lower_expr_value(receiver, &Type::String)?;
                    return Ok(Some(self.call_rt_value("lira_rt_str_len", &[value])?));
                }
                return Err(CodegenError::unsupported_at(
                    format!(
                        "`{}.{}` is not lowered by the native backend yet",
                        receiver_ty.display_name(),
                        method
                    ),
                    span,
                ));
            }
            Type::Struct(name) | Type::Class(name) | Type::Enum(name) => {
                let name = name.clone();
                // A class dispatches through its table; a struct calls directly.
                if self
                    .l
                    .layouts
                    .structs
                    .get(&name)
                    .is_some_and(|layout| layout.is_class)
                {
                    let self_value = self.lower_expr_value(receiver, &receiver_ty)?;
                    return self.lower_virtual_call(&name, method, self_value, args, span);
                }
                if let Some(key) = self.resolve_method(&name, method) {
                    let self_value = self.method_receiver_for_key(receiver, &receiver_ty, &key)?;
                    return self.lower_user_call(&key, self_value, args, span);
                }
                if let Some(template_name) = self.l.generic_template_name(&name) {
                    let key = fn_key(Some(template_name), method);
                    let self_value = self.method_receiver_value(receiver, &receiver_ty, &key)?;
                    if let Some(result) = self.lower_generic_call(
                        &key,
                        Some(self_value),
                        Some(&receiver_ty),
                        args,
                        type_args,
                        span,
                    )? {
                        return Ok(result);
                    }
                }
                return Err(CodegenError::unsupported_at(
                    format!("`{}` has no method `{}`", name, method),
                    span,
                ));
            }
            Type::Any => {
                let receiver = self.lower_expr_value(receiver, &Type::Any)?;
                return match (method, args) {
                    ("len", []) => Ok(Some(self.call_rt_value("lira_rt_any_len", &[receiver])?)),
                    ("push", [arg]) => {
                        let value = self.lower_expr_value(&arg.value, &Type::Any)?;
                        self.call_rt("lira_rt_any_push", &[receiver, value])?;
                        Ok(None)
                    }
                    ("pop", []) => Ok(Some(self.call_rt_value("lira_rt_any_pop", &[receiver])?)),
                    _ => Err(CodegenError::unsupported_at(
                        format!("`any.{}` is not lowered by the native backend yet", method),
                        span,
                    )),
                };
            }
            _ => {}
        }

        Err(CodegenError::unsupported_at(
            format!(
                "calling `{}` on a `{}` is not lowered by the native backend yet",
                method,
                receiver_ty.display_name()
            ),
            span,
        ))
    }

    /// The registered key of a user `impl` method on a built-in type, if there
    /// is one. `impl [int]` and `impl array` are both accepted for arrays,
    /// matching how the checker resolves them.
    pub(super) fn builtin_impl_key(&self, receiver_ty: &Type, method: &str) -> Option<String> {
        for type_name in builtin_impl_names(receiver_ty) {
            let key = fn_key(Some(&type_name), method);
            if self.l.funcs.contains_key(&key) {
                return Some(key);
            }
        }
        None
    }

    /// The key of an instance method callable on `receiver_ty`, whether the
    /// receiver is a built-in type or a user aggregate.
    pub(super) fn impl_key_for(&self, receiver_ty: &Type, method: &str) -> Option<String> {
        let key = match receiver_ty {
            Type::Struct(name) | Type::Enum(name) | Type::Class(name) => fn_key(Some(name), method),
            other => return self.builtin_impl_key(other, method),
        };
        self.l.funcs.contains_key(&key).then_some(key)
    }

    pub(super) fn lower_array_method(
        &mut self,
        array: Value,
        element_ty: &Type,
        method: &str,
        args: &[Argument],
        span: &Span,
    ) -> CodegenResult<Option<Value>> {
        match (method, args.len()) {
            ("len", 0) => Ok(Some(self.call_rt_value("lira_rt_array_len", &[array])?)),
            ("push", 1) => {
                let value = self.lower_expr_value(&args[0].value, element_ty)?;
                let slot = self.value_to_slot(value, element_ty)?;
                self.call_rt("lira_rt_array_push", &[array, slot])?;
                Ok(None)
            }
            ("pop", 0) => Ok(Some(self.lower_array_pop(array, element_ty, span)?)),
            _ => Err(CodegenError::unsupported_at(
                format!(
                    "`array.{}` is not lowered by the native backend yet",
                    method
                ),
                span,
            )),
        }
    }

    /// Pop from a statically typed array while preserving the `T?` contract.
    ///
    /// The raw array helper intentionally rejects an empty array, so the
    /// length check must happen in generated code before calling it.  Present
    /// values pass through `wrap_optional`, which boxes scalars and leaves
    /// references nullable; its coercion boundary also performs the semantic
    /// copy required for value structs without copying class identity.
    pub(super) fn lower_array_pop(
        &mut self,
        array: Value,
        element_ty: &Type,
        span: &Span,
    ) -> CodegenResult<Value> {
        let empty = self.builder.create_block();
        let present = self.builder.create_block();
        let merge = self.builder.create_block();
        let ptr = self.pointer_ty();
        self.builder.append_block_param(merge, ptr);

        let len = self.call_rt_value("lira_rt_array_len", &[array])?;
        let is_empty = self.builder.ins().icmp_imm_s(IntCC::Equal, len, 0);
        self.builder.ins().brif(is_empty, empty, &[], present, &[]);
        self.terminated = true;

        self.goto(empty);
        let null = self.zero_of(Repr::Ref);
        self.jump_to(merge, &[null]);

        self.goto(present);
        let slot = self.call_rt_value("lira_rt_array_pop", &[array])?;
        let value = self.slot_to_value(slot, element_ty)?;
        let wrapped = self.wrap_optional(value, element_ty, element_ty, span)?;
        self.jump_to(merge, &[wrapped]);

        self.goto(merge);
        Ok(self.builder.block_params(merge)[0])
    }

    /// Call a user function or method, filling in defaults and reordering
    /// named arguments to match the declaration.
    pub(super) fn build_user_call_args(
        &mut self,
        key: &str,
        self_value: Option<Value>,
        args: &[Argument],
        span: &Span,
    ) -> CodegenResult<(Vec<Value>, Type)> {
        let info = self.l.funcs.get(key).ok_or_else(|| {
            CodegenError::unsupported_at(format!("unknown function `{}`", key), span)
        })?;
        let ret = info.ret.clone();
        let takes_self =
            info.owner.is_some() && info.params.first().is_some_and(|p| is_receiver(&p.name));
        let params: Vec<(String, Type, Option<Expression>)> = info
            .params
            .iter()
            .map(|p| (p.name.clone(), p.ty.clone(), p.default.clone()))
            .collect();

        let explicit = if takes_self {
            &params[1..]
        } else {
            &params[..]
        };
        if takes_self && self_value.is_none() {
            return Err(CodegenError::unsupported_at(
                format!("`{}` is an instance method and needs a receiver", key),
                span,
            ));
        }
        if !takes_self && self_value.is_some() {
            return Err(CodegenError::unsupported_at(
                format!("`{}` is a static method and takes no receiver", key),
                span,
            ));
        }

        let mut slots: Vec<Option<Value>> = vec![None; explicit.len()];
        let mut positional = 0usize;
        for arg in args {
            let index = match &arg.name {
                Some(name) => explicit
                    .iter()
                    .position(|(param, _, _)| param == name)
                    .ok_or_else(|| {
                        CodegenError::unsupported_at(
                            format!("`{}` has no parameter named `{}`", key, name),
                            &arg.span,
                        )
                    })?,
                None => {
                    let index = positional;
                    positional += 1;
                    if index >= explicit.len() {
                        return Err(CodegenError::unsupported_at(
                            format!("too many arguments for `{}`", key),
                            &arg.span,
                        ));
                    }
                    index
                }
            };
            let expected_ty = &explicit[index].1;
            slots[index] = Some(self.lower_call_argument_value(&arg.value, expected_ty)?);
        }

        let mut call_args = Vec::with_capacity(params.len());
        if let Some(value) = self_value {
            call_args.push(value);
        }
        for (index, (name, ty, default)) in explicit.iter().enumerate() {
            let value = match slots[index] {
                Some(value) => value,
                None => match default {
                    Some(default) => self.lower_expr_value(default, ty)?,
                    None => {
                        return Err(CodegenError::unsupported_at(
                            format!("missing argument `{}` for `{}`", name, key),
                            span,
                        ))
                    }
                },
            };
            call_args.push(value);
        }
        Ok((call_args, ret))
    }

    /// Lower one explicit source argument across a call boundary.
    ///
    /// Concrete values headed for `Any` must retain their concrete type until
    /// boxing so the runtime descriptor remains precise. An already-erased
    /// value receives an independent `Any` wrapper at every language-level
    /// call boundary; reference payloads inside that wrapper intentionally
    /// remain shared.
    pub(super) fn lower_call_argument_value(
        &mut self,
        expression: &Expression,
        expected_ty: &Type,
    ) -> CodegenResult<Value> {
        let source_ty = self.ty_of(expression)?;
        let mut value = if matches!(expected_ty, Type::Any) && !matches!(source_ty, Type::Any) {
            let value = self.lower_expr_value(expression, &source_ty)?;
            self.coerce(value, &source_ty, expected_ty, &expression.span)?
        } else {
            self.lower_expr_value(expression, expected_ty)?
        };
        if matches!(expected_ty, Type::Any) && matches!(source_ty, Type::Any) {
            value = self.copy_any_boundary(value)?;
        }
        Ok(value)
    }

    pub(super) fn lower_user_call(
        &mut self,
        key: &str,
        self_value: Option<Value>,
        args: &[Argument],
        span: &Span,
    ) -> CodegenResult<Option<Value>> {
        let (call_args, ret) = self.build_user_call_args(key, self_value, args, span)?;
        let is_extern = self.l.funcs.get(key).is_some_and(FnInfo::is_extern);
        let func_ref = self.func_ref(key)?;
        let call = self.builder.ins().call(func_ref, &call_args);
        let results = self.builder.inst_results(call);
        let result = results.first().copied().map(|value| {
            if is_extern && matches!(ret, Type::Bool) {
                self.builder.ins().icmp_imm_s(IntCC::NotEqual, value, 0)
            } else {
                value
            }
        });
        Ok(if matches!(ret, Type::Void) {
            None
        } else {
            result
        })
    }

    /// Lower a value crossing a channel boundary.
    ///
    /// Typed structs are copied by `coerce`, while a freshly boxed concrete
    /// value is copied by `box_any`. The remaining case is an already-erased
    /// `Any`: its box may contain a value struct, so it needs the same semantic
    /// copy used by other `Any -> Any` boundaries before the channel retains
    /// the slot. Reference payloads remain aliases inside `copy_any_boundary`.
    pub(super) fn lower_channel_payload(
        &mut self,
        expr: &Expression,
        element_ty: &Type,
    ) -> CodegenResult<Value> {
        let source_ty = self.ty_of(expr)?;
        let mut value = self.lower_expr_value(expr, element_ty)?;
        if matches!(source_ty, Type::Any) && matches!(element_ty, Type::Any) {
            value = self.copy_any_boundary(value)?;
        }
        Ok(value)
    }

    /// Lower a call to one of the language's built-in functions.
    ///
    /// Returns `None` when `name` is not a builtin, so the caller can fall back
    /// to user functions.
    pub(super) fn lower_builtin(
        &mut self,
        name: &str,
        args: &[Argument],
        span: &Span,
    ) -> CodegenResult<Option<BuiltinResult>> {
        // A program may define a function whose name matches a built-in —
        // `examples/stdlib_demo.li` writes its own `abs` — and the checker
        // resolves the call to that one. The backend has to agree, or it would
        // produce a value of the built-in's type where the rest of the program
        // expects the user function's.
        if self.l.funcs.contains_key(name) {
            return Ok(None);
        }

        let arity_error = |expected: usize| {
            CodegenError::unsupported_at(format!("`{}` takes {} argument(s)", name, expected), span)
        };

        let result = match name {
            "assert" => {
                if args.len() != 1 {
                    return Err(arity_error(1));
                }
                let condition = self.lower_expr_value(&args[0].value, &Type::Bool)?;
                let passed = self.builder.create_block();
                let failed = self.builder.create_block();
                self.builder.ins().brif(condition, passed, &[], failed, &[]);
                self.terminated = true;

                self.goto(failed);
                let message = self.string_constant("assertion failed")?;
                self.call_rt("lira_rt_abort", &[message])?;
                self.builder.ins().trap(unreachable_trap());
                self.terminated = true;

                self.goto(passed);
                BuiltinResult::Void
            }
            "print" | "println" => {
                if args.len() != 1 {
                    return Err(arity_error(1));
                }
                let arg = &args[0].value;
                let arg_ty = self.ty_of(arg)?;
                let value = self.lower_expr_value(arg, &arg_ty)?;
                // Reference aggregates need their complete descriptor to
                // render fields/elements safely. Route every supported static
                // aggregate (including optionals, functions and channels)
                // through the same bounded Any renderer used by dynamic code.
                let (arg_ty, value) = if matches!(
                    &arg_ty,
                    Type::Array(_)
                        | Type::Tuple(_)
                        | Type::Map(_, _)
                        | Type::Struct(_)
                        | Type::Class(_)
                        | Type::Enum(_)
                        | Type::Result { .. }
                        | Type::Function { .. }
                        | Type::Channel(_)
                        | Type::Optional(_)
                ) {
                    (Type::Any, self.box_any(value, &arg_ty, span)?)
                } else {
                    (arg_ty, value)
                };
                // A nullable reference prints like the reference it wraps.
                let ty = strip_optional(&arg_ty).clone();
                // The argument's static type picks the runtime entry point, so
                // there is no dispatch at run time. Core `print` is
                // newline-free; `println` selects the corresponding newline
                // entry point.
                let prefix = if name == "print" {
                    "lira_rt_print"
                } else {
                    "lira_rt_println"
                };
                let (symbol, value) = match repr_of(&ty)? {
                    _ if matches!(ty, Type::Any) => (
                        format!("{prefix}_str"),
                        self.call_rt_value("lira_rt_any_to_string", &[value])?,
                    ),
                    _ if matches!(ty, Type::String | Type::Null) => {
                        (format!("{prefix}_str"), value)
                    }
                    Repr::Int => (format!("{prefix}_int"), value),
                    Repr::Float => (format!("{prefix}_float"), value),
                    Repr::Bool => (format!("{prefix}_bool"), value),
                    // An optional renders through the string path, which knows
                    // how to say "null".
                    _ if matches!(arg_ty, Type::Optional(_)) => (
                        format!("{prefix}_str"),
                        self.value_to_string(value, &arg_ty, span)?,
                    ),
                    _ => {
                        return Err(CodegenError::unsupported_at(
                            format!(
                                "the native backend cannot print a `{}` yet",
                                ty.display_name()
                            ),
                            span,
                        ))
                    }
                };
                self.call_rt(&symbol, &[value])?;
                BuiltinResult::Void
            }

            "len" => {
                if args.len() != 1 {
                    return Err(arity_error(1));
                }
                let arg = &args[0].value;
                let declared = self.ty_of(arg)?;
                let value = self.lower_expr_value(arg, &declared)?;
                // `string?` measures like the `string` it wraps.
                let ty = strip_optional(&declared).clone();
                let symbol = match ty {
                    Type::Any => "lira_rt_any_len",
                    Type::String => "lira_rt_str_len",
                    Type::Array(_) | Type::Tuple(_) => "lira_rt_array_len",
                    Type::Map(_, _) => "lira_rt_map_len",
                    other => {
                        return Err(CodegenError::unsupported_at(
                            format!("`len` is not defined on `{}`", other.display_name()),
                            span,
                        ))
                    }
                };
                BuiltinResult::Value(self.call_rt_value(symbol, &[value])?)
            }

            "push" | "pop" => {
                let receiver = args.first().ok_or_else(|| arity_error(1))?;
                let receiver_ty = self.ty_of(&receiver.value)?;
                if matches!(receiver_ty, Type::Any) {
                    let array = self.lower_expr_value(&receiver.value, &Type::Any)?;
                    return match (name, &args[1..]) {
                        ("push", [arg]) => {
                            let value = self.lower_expr_value(&arg.value, &Type::Any)?;
                            self.call_rt("lira_rt_any_push", &[array, value])?;
                            Ok(Some(BuiltinResult::Void))
                        }
                        ("pop", []) => Ok(Some(BuiltinResult::Value(
                            self.call_rt_value("lira_rt_any_pop", &[array])?,
                        ))),
                        ("push", _) => Err(arity_error(2)),
                        ("pop", _) => Err(arity_error(1)),
                        _ => unreachable!("matched only push/pop"),
                    };
                }
                let Type::Array(element_ty) = receiver_ty.clone() else {
                    return Err(CodegenError::unsupported_at(
                        format!("`{}` expects an array", name),
                        span,
                    ));
                };
                let array = self.lower_expr_value(&receiver.value, &receiver_ty)?;
                let rest = &args[1..];
                match self.lower_array_method(array, &element_ty, name, rest, span)? {
                    Some(value) => BuiltinResult::Value(value),
                    None => BuiltinResult::Void,
                }
            }

            "chan" => {
                if args.len() > 1 {
                    return Err(arity_error(1));
                }
                let capacity = match args.first() {
                    Some(arg) => self.lower_expr_value(&arg.value, &Type::Int)?,
                    None => self.builder.ins().iconst(types::I64, 0),
                };
                BuiltinResult::Value(self.call_rt_value("lira_rt_chan_new", &[capacity])?)
            }

            "send" => {
                if args.len() != 2 {
                    return Err(arity_error(2));
                }
                let channel_ty = self.ty_of(&args[0].value)?;
                let (channel, element_ty) = match &channel_ty {
                    Type::Channel(element)
                        if matches!(element.as_ref(), Type::Unknown | Type::TypeVar(_)) =>
                    {
                        (
                            self.lower_expr_value(&args[0].value, &channel_ty)?,
                            Type::Any,
                        )
                    }
                    Type::Channel(element) => (
                        self.lower_expr_value(&args[0].value, &channel_ty)?,
                        element.as_ref().clone(),
                    ),
                    Type::Any => {
                        let boxed = self.lower_expr_value(&args[0].value, &Type::Any)?;
                        (
                            self.call_rt_value("lira_rt_any_unbox_channel", &[boxed])?,
                            Type::Any,
                        )
                    }
                    _ => {
                        return Err(CodegenError::unsupported_at(
                            "`send` expects a channel",
                            span,
                        ))
                    }
                };
                let value = self.lower_channel_payload(&args[1].value, &element_ty)?;
                let slot = self.value_to_slot(value, &element_ty)?;
                self.call_rt("lira_rt_chan_send", &[channel, slot])?;
                BuiltinResult::Void
            }

            "recv" => {
                if args.len() != 1 {
                    return Err(arity_error(1));
                }
                let channel_ty = self.ty_of(&args[0].value)?;
                let (channel, element_ty) = match &channel_ty {
                    Type::Channel(element)
                        if matches!(element.as_ref(), Type::Unknown | Type::TypeVar(_)) =>
                    {
                        (
                            self.lower_expr_value(&args[0].value, &channel_ty)?,
                            Type::Any,
                        )
                    }
                    Type::Channel(element) => (
                        self.lower_expr_value(&args[0].value, &channel_ty)?,
                        element.as_ref().clone(),
                    ),
                    Type::Any => {
                        let boxed = self.lower_expr_value(&args[0].value, &Type::Any)?;
                        (
                            self.call_rt_value("lira_rt_any_unbox_channel", &[boxed])?,
                            Type::Any,
                        )
                    }
                    _ => {
                        return Err(CodegenError::unsupported_at(
                            "`recv` expects a channel",
                            span,
                        ))
                    }
                };
                let slot = self.call_rt_value("lira_rt_chan_recv", &[channel])?;
                let value = if matches!(element_ty, Type::Any) {
                    self.call_rt_value("lira_rt_any_from_slot", &[slot])?
                } else {
                    self.slot_to_value(slot, &element_ty)?
                };
                BuiltinResult::Value(value)
            }

            "close" => {
                if args.len() != 1 {
                    return Err(arity_error(1));
                }
                let channel_ty = self.ty_of(&args[0].value)?;
                let channel = match &channel_ty {
                    Type::Channel(_) => self.lower_expr_value(&args[0].value, &channel_ty)?,
                    Type::Any => {
                        let boxed = self.lower_expr_value(&args[0].value, &Type::Any)?;
                        self.call_rt_value("lira_rt_any_unbox_channel", &[boxed])?
                    }
                    _ => {
                        return Err(CodegenError::unsupported_at(
                            "`close` expects a channel",
                            span,
                        ))
                    }
                };
                self.call_rt("lira_rt_chan_close", &[channel])?;
                BuiltinResult::Void
            }

            "fiber_yield" => {
                self.call_rt("lira_rt_yield", &[])?;
                BuiltinResult::Void
            }
            "fiber_id" => BuiltinResult::Value(self.call_rt_value("lira_rt_fiber_id", &[])?),

            "collect" => {
                if !args.is_empty() {
                    return Err(arity_error(0));
                }
                self.call_rt("lira_rt_collect", &[])?;
                BuiltinResult::Void
            }

            _ => {
                if let Some(value) = self.lower_math_builtin(name, args, span)? {
                    return Ok(Some(BuiltinResult::Value(value)));
                }
                let Some(builtin) = runtime::builtin(name) else {
                    return Ok(None);
                };
                if args.len() != builtin.params.len() {
                    return Err(arity_error(builtin.params.len()));
                }
                let mut values = Vec::with_capacity(args.len());
                for (arg, param) in args.iter().zip(builtin.params) {
                    values.push(self.lower_expr_value(&arg.value, &param.lira_type())?);
                }
                match self.call_rt(builtin.symbol, &values)? {
                    Some(value) => BuiltinResult::Value(value),
                    None => BuiltinResult::Void,
                }
            }
        };
        Ok(Some(result))
    }

    /// Math built-ins that lower to a single machine instruction rather than a
    /// runtime call.
    ///
    /// Returns `Ok(None)` when `name` is not one of them.
    pub(super) fn lower_math_builtin(
        &mut self,
        name: &str,
        args: &[Argument],
        span: &Span,
    ) -> CodegenResult<Option<Value>> {
        if !matches!(
            name,
            "sqrt" | "abs" | "floor" | "ceil" | "trunc" | "is_nan" | "is_infinite" | "is_finite"
        ) {
            return Ok(None);
        }
        let Some(arg) = args.first() else {
            return Ok(None);
        };
        if args.len() != 1 {
            return Ok(None);
        }
        let arg_ty = self.ty_of(&arg.value)?;

        // Every one of these is `(float) -> float` or `(float) -> bool` in the
        // checker, `abs` included. The standard library also declares
        // `impl int { fn abs(self) -> int }`, but a bare `abs(-5)` resolves to
        // the built-in, so an integer argument widens rather than taking an
        // integer path: the value produced here must have the type the rest of
        // the program was told to expect.
        let _ = arg_ty;
        let value = self.lower_expr_value(&arg.value, &Type::Float)?;
        let _ = span;
        Ok(Some(match name {
            "sqrt" => self.builder.ins().sqrt(value),
            "abs" => self.builder.ins().fabs(value),
            "floor" => self.builder.ins().floor(value),
            "ceil" => self.builder.ins().ceil(value),
            "trunc" => self.builder.ins().trunc(value),
            // NaN is the only value that compares unordered with itself.
            "is_nan" => self.builder.ins().fcmp(FloatCC::NotEqual, value, value),
            "is_infinite" | "is_finite" => {
                let magnitude = self.builder.ins().fabs(value);
                let infinity = self.builder.ins().f64const(f64::INFINITY);
                let cc = if name == "is_infinite" {
                    FloatCC::Equal
                } else {
                    FloatCC::LessThan
                };
                self.builder.ins().fcmp(cc, magnitude, infinity)
            }
            _ => unreachable!("guarded by the match above"),
        }))
    }
}

/// What a builtin produced: either a value or nothing at all.
pub(super) enum BuiltinResult {
    Value(Value),
    Void,
}

impl BuiltinResult {
    pub(super) fn into_value(self) -> Option<Value> {
        match self {
            BuiltinResult::Value(value) => Some(value),
            BuiltinResult::Void => None,
        }
    }
}

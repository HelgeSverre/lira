//! Expression dispatch, operators, optionals, and `Result` construction.

use super::*;

// ====================================================================== //
// Expressions                                                             //
// ====================================================================== //

impl<'a, 'b, 'c> FuncGen<'a, 'b, 'c> {
    /// The type of an expression, preferring what the backend recorded for a
    /// name it bound itself.
    ///
    /// The checker erases some types the backend has to keep: an enum payload
    /// bound by `Option::Some(x)` is `any` in `expr_types`, but the variant's
    /// declaration says `int`, and native code needs the `int`.
    pub(super) fn ty_of(&self, expr: &Expression) -> CodegenResult<Type> {
        let inferred = self.infer_or_checked(expr);
        if self.dynamic_any_expression(expr) {
            return Ok(Type::Any);
        }
        inferred.map(Ok).unwrap_or_else(|| {
            // Fall through to the shared path so the error carries a span and
            // the literal special cases still apply.
            self.l.ty_of(expr)
        })
    }

    /// Whether an expression's result is a boxed dynamic value even when the
    /// checker's structural inference has guessed a concrete scalar. The
    /// checker intentionally permits an unannotated function to return an
    /// erased index result, but that result must stay `Any` when it feeds a
    /// later operation; treating its pointer as an `int` is type confusion.
    pub(super) fn dynamic_any_expression(&self, expr: &Expression) -> bool {
        dynamic_any_expression_with(self.l, &|name| self.binding_type(name), expr)
    }

    /// Lower an expression and coerce the result to `expected`.
    pub(super) fn lower_expr_typed(
        &mut self,
        expr: &Expression,
        expected: &Type,
    ) -> CodegenResult<Option<Value>> {
        if let ExpressionKind::Select(arms) = &expr.kind {
            return self.lower_select(arms, expected, &expr.span);
        }

        // In statement position the value is thrown away, and a `match` whose
        // arms are statements has none to give.
        if matches!(expected, Type::Void) {
            self.lower_expr_discard(expr)?;
            return Ok(None);
        }

        // The declaration of an initially homogeneous array may be widened to
        // `[any]` by a later dynamic `push`.  Lower its literal using that final
        // element type so every slot is boxed consistently; lowering it first
        // as `[int]` and merely reinterpreting the array pointer would leave a
        // mixture of raw integers and `LiraAny*` values in one array.
        if let (ExpressionKind::Array(elements), Type::Array(element_ty)) = (&expr.kind, expected) {
            return self.lower_array_literal(elements, element_ty).map(Some);
        }

        // An erased function return is a real `LiraAny*`, even when the
        // checker's first branch happens to be a concrete scalar. Lower
        // conditional, match, and block expressions against the dynamic
        // result type so every arm boxes its own representation; otherwise a
        // mixed `if`/`match` can either reject a valid source or reinterpret a
        // string/reference arm as the first arm's integer register.
        match &expr.kind {
            ExpressionKind::IfExpr {
                condition,
                then_expr,
                else_expr,
            } if matches!(expected, Type::Any) => {
                return self.lower_if_expr(condition, then_expr, else_expr, expected);
            }
            ExpressionKind::Match { subject, arms } if matches!(expected, Type::Any) => {
                return self.lower_match(subject, arms, expected, &expr.span);
            }
            ExpressionKind::Block(block) if !matches!(expected, Type::Unknown) => {
                let (value, terminated) = self.lower_block_value(block, Some(expected))?;
                self.terminated = terminated;
                return Ok(value);
            }
            _ => {}
        }

        // `match` and `if` in value position build a merge block whose parameter
        // has to be the type the context wants. The checker often records `any`
        // for them, so push the expected type down rather than lowering to a
        // pointer and failing to convert it back.
        if !matches!(expected, Type::Any | Type::Unknown) {
            match &expr.kind {
                // `return Result::Ok(x)` — the variant's payload type comes from
                // the `Result<T, E>` the context expects, not from the call.
                ExpressionKind::Call { callee, args, .. } => {
                    if let Some(value) = self.lower_result_construction(callee, args, expected)? {
                        return Ok(Some(value));
                    }
                    if let ExpressionKind::EnumVariant {
                        enum_name,
                        variant_name,
                    } = &callee.kind
                    {
                        if let Some(value) = self.lower_expected_enum_construction(
                            enum_name,
                            variant_name,
                            args,
                            expected,
                            &expr.span,
                        )? {
                            return Ok(Some(value));
                        }
                    }
                }
                ExpressionKind::EnumVariant {
                    enum_name,
                    variant_name,
                } if enum_name == layout::RESULT_TYPE => {
                    return self
                        .lower_result_variant(variant_name, None, expected, &expr.span)
                        .map(Some)
                }
                ExpressionKind::EnumVariant {
                    enum_name,
                    variant_name,
                } => {
                    if let Some(value) = self.lower_expected_enum_construction(
                        enum_name,
                        variant_name,
                        &[],
                        expected,
                        &expr.span,
                    )? {
                        return Ok(Some(value));
                    }
                }
                ExpressionKind::Match { subject, arms } => {
                    return self.lower_match(subject, arms, expected, &expr.span)
                }
                ExpressionKind::IfExpr {
                    condition,
                    then_expr,
                    else_expr,
                } => return self.lower_if_expr(condition, then_expr, else_expr, expected),
                _ => {}
            }
        }

        let actual = if matches!(expected, Type::Any) && self.lowers_dynamic_any(expr)? {
            // The checker sometimes infers a concrete result for an operation
            // whose operands are erased. The lowering path still returns a
            // real `LiraAny*`; treating that pointer as an `int` and boxing it
            // again would expose the pointer address to user code.
            Type::Any
        } else {
            self.ty_of(expr)?
        };
        let Some(value) = self.lower_expr(expr)? else {
            return Ok(None);
        };
        // Effect-only expressions whose checker type is `void` (such as
        // `clicks += 1` at the end of an unannotated `fn bump()`) produce an
        // unused intermediate value in `lower_expr`. Discard it so `coerce`
        // does not attempt to box `void` as `any`, allowing the enclosing
        // unannotated function to fall through to its implicit `null` return
        // just like the bytecode VM.
        if matches!(actual, Type::Void) {
            return Ok(None);
        }
        self.check_value_type(value, &actual, &expr.span)?;
        Ok(Some(self.coerce(value, &actual, expected, &expr.span)?))
    }

    pub(super) fn lowers_dynamic_any(&self, expr: &Expression) -> CodegenResult<bool> {
        match &expr.kind {
            ExpressionKind::Binary { left, op, right } => {
                if is_comparison(*op) || matches!(op, BinaryOp::And | BinaryOp::Or) {
                    return Ok(false);
                }
                let left_ty = self.ty_of(left)?;
                let right_ty = self.ty_of(right)?;
                Ok(
                    (matches!(left_ty, Type::Any) || matches!(right_ty, Type::Any))
                        && !(matches!(op, BinaryOp::Add)
                            && (matches!(left_ty, Type::String)
                                || matches!(right_ty, Type::String))),
                )
            }
            ExpressionKind::Index { object, .. } | ExpressionKind::FieldAccess { object, .. } => {
                Ok(matches!(self.ty_of(object)?, Type::Any))
            }
            ExpressionKind::Call { callee, .. } => {
                if let ExpressionKind::Identifier(name) = &callee.kind {
                    return Ok(self
                        .l
                        .funcs
                        .get(name)
                        .is_some_and(|info| matches!(info.ret, Type::Any)));
                }
                Ok(false)
            }
            ExpressionKind::MethodCall {
                receiver, method, ..
            } => Ok(matches!(self.ty_of(receiver)?, Type::Any) && method == "pop"),
            _ => Ok(false),
        }
    }

    /// Assert that a lowered value really has the machine type its Lira type
    /// implies.
    ///
    /// `coerce` and every store downstream trust this correspondence. When a
    /// built-in and the checker disagree about a call's result type, the
    /// mismatch would otherwise reinterpret the bits — an `i64` read as an
    /// `f64` — and produce a wrong answer with no diagnostic anywhere. Catching
    /// it here turns that into a loud internal error instead.
    pub(super) fn check_value_type(
        &self,
        value: Value,
        ty: &Type,
        span: &Span,
    ) -> CodegenResult<()> {
        let Some(expected) = repr_of(ty)?.clif(self.pointer_ty()) else {
            return Ok(());
        };
        let actual = self.builder.func.dfg.value_type(value);
        if actual != expected {
            return Err(CodegenError::internal(format!(
                "{}:{}: lowered a `{}` as {} but the program expects {}",
                span.line,
                span.column,
                ty.display_name(),
                actual,
                expected
            )));
        }
        Ok(())
    }

    /// Lower an expression for its effects, discarding any value.
    pub(super) fn lower_expr_discard(&mut self, expr: &Expression) -> CodegenResult<()> {
        match &expr.kind {
            ExpressionKind::Select(arms) => {
                self.lower_select(arms, &Type::Void, &expr.span)?;
            }
            ExpressionKind::Match { subject, arms } => {
                self.lower_match(subject, arms, &Type::Void, &expr.span)?;
            }
            ExpressionKind::IfExpr {
                condition,
                then_expr,
                else_expr,
            } => {
                self.lower_if_expr(condition, then_expr, else_expr, &Type::Void)?;
            }
            _ => {
                self.lower_expr(expr)?;
            }
        }
        Ok(())
    }

    pub(super) fn lower_expr_value(
        &mut self,
        expr: &Expression,
        expected: &Type,
    ) -> CodegenResult<Value> {
        self.lower_expr_typed(expr, expected)?.ok_or_else(|| {
            CodegenError::unsupported_at("expected a value, found `void`", &expr.span)
        })
    }

    /// Widen or convert between representations where Lira allows it silently.
    pub(super) fn coerce(
        &mut self,
        value: Value,
        from: &Type,
        to: &Type,
        span: &Span,
    ) -> CodegenResult<Value> {
        if let (Type::Optional(inner), Type::Interface(_)) = (from, to) {
            let unwrapped = self.unwrap_optional(value, inner)?;
            return self.coerce(unwrapped, inner, to, span);
        }
        if let Type::Interface(target) = to {
            if from == to {
                return Ok(value);
            }
            if matches!(from, Type::Any) {
                return self.unbox_any(value, to, span);
            }
            let source = self.l.normalize(from.clone());
            let witness = self.l.ensure_interface_witness(&source, target)?;
            let value = if self.is_copyable_value_type(&source) {
                self.copy_value_boundary(value, &source)?
            } else {
                value
            };
            let payload = self.value_to_slot(value, &source)?;
            let pointer_ty = self.pointer_ty();
            let witness_global = self.global_value(witness);
            let witness = self.builder.ins().symbol_value(pointer_ty, witness_global);
            return self.call_rt_value("lira_rt_interface_new", &[payload, witness]);
        }

        // `Any` has a real, tagged representation.  Conversions at a typed /
        // dynamic boundary must box or validate the payload before the generic
        // representation check below: both a string and an Any are pointers,
        // but they are emphatically not interchangeable pointers.
        if matches!(to, Type::Any) && !matches!(from, Type::Any) {
            return self.box_any(value, from, span);
        }
        if matches!(from, Type::Any) && !matches!(to, Type::Any) {
            return self.unbox_any(value, to, span);
        }

        // Both sides use the pointer ABI, but a non-class struct is still a
        // value. `lower_expr_typed` is the common path for declarations,
        // assignments, returns, field reads, and collection extraction, so
        // copying here gives those boundaries one consistent rule. Lvalue
        // address computation deliberately bypasses this path.
        if self.is_copyable_value_type(from) && self.is_copyable_value_type(to) {
            return self.copy_value_boundary(value, from);
        }

        if let (Type::Optional(from_inner), Type::Optional(to_inner)) = (from, to) {
            if from_inner == to_inner {
                return Ok(value);
            }
            return self.coerce_optional(value, from_inner, to_inner, span);
        }

        // `T` flows into `T?` implicitly, and back out where the checker has
        // already established the value is present.
        if let Type::Optional(inner) = to {
            if !matches!(from, Type::Optional(_) | Type::Null) {
                return self.wrap_optional(value, from, inner, span);
            }
        }
        if let Type::Optional(inner) = from {
            if !matches!(to, Type::Optional(_)) {
                let unwrapped = self.unwrap_optional(value, inner)?;
                return self.coerce(unwrapped, inner, to, span);
            }
        }

        let from_repr = repr_of(from)?;
        let to_repr = repr_of(to)?;
        if from_repr == to_repr {
            return Ok(value);
        }
        Ok(match (from_repr, to_repr) {
            // `1 + 2.5` and `let x: float = 1` both rely on this.
            (Repr::Int, Repr::Float) => {
                if is_unsigned(from) {
                    self.builder.ins().fcvt_from_uint(types::F64, value)
                } else {
                    self.builder.ins().fcvt_from_sint(types::F64, value)
                }
            }
            (Repr::Bool, Repr::Int) => self.builder.ins().uextend(types::I64, value),
            _ => {
                return Err(CodegenError::unsupported_at(
                    format!(
                        "cannot convert `{}` to `{}` here",
                        from.display_name(),
                        to.display_name()
                    ),
                    span,
                ))
            }
        })
    }

    pub(super) fn lower_expr(&mut self, expr: &Expression) -> CodegenResult<Option<Value>> {
        match &expr.kind {
            ExpressionKind::IntLiteral(v) => Ok(Some(self.builder.ins().iconst(types::I64, *v))),
            ExpressionKind::FloatLiteral(v) => Ok(Some(self.builder.ins().f64const(*v))),
            ExpressionKind::BoolLiteral(v) => {
                Ok(Some(self.builder.ins().iconst(types::I8, i64::from(*v))))
            }
            ExpressionKind::CharLiteral(v) => Ok(Some(
                self.builder.ins().iconst(types::I64, i64::from(*v as u32)),
            )),
            ExpressionKind::StringLiteral(s) => Ok(Some(self.string_constant(s)?)),
            ExpressionKind::Null => {
                let ptr = self.pointer_ty();
                Ok(Some(self.builder.ins().iconst(ptr, 0)))
            }

            ExpressionKind::Identifier(name) => {
                if let Some(binding) = self.lookup(name) {
                    return Ok(Some(self.load_binding(&binding)));
                }
                // A bare function name in value position — `apply(double, 3)` —
                // becomes a closure object wrapping it.
                if self.l.funcs.contains_key(name.as_str()) {
                    return self.function_value(&name.clone()).map(Some);
                }
                Err(CodegenError::unsupported_at(
                    format!("unknown name `{}`", name),
                    &expr.span,
                ))
            }

            ExpressionKind::Binary { left, op, right } => {
                self.lower_binary(left, *op, right, &expr.span)
            }
            ExpressionKind::Unary { op, operand } => self.lower_unary(*op, operand, &expr.span),

            ExpressionKind::Call {
                callee,
                args,
                type_args,
            } => {
                if !type_args.is_empty() {
                    let explicit: Vec<Type> = type_args
                        .iter()
                        .map(|t| self.l.resolve_ann(t, &HashSet::new()))
                        .collect::<CodegenResult<_>>()?;
                    match &callee.kind {
                        // `foo::<int>(...)` names its instantiation directly.
                        ExpressionKind::Identifier(name) => {
                            if let Some(result) = self
                                .lower_generic_call(name, None, None, args, &explicit, &expr.span)?
                            {
                                return Ok(result);
                            }
                        }
                        // The parser represents `object.method::<T>(...)` as
                        // a Call whose callee is a FieldAccess. Keep this path
                        // equivalent to the dedicated MethodCall AST variant.
                        ExpressionKind::FieldAccess { object, field } => {
                            return self.lower_method_call_with_type_args(
                                object, field, args, &explicit, &expr.span,
                            )
                        }
                        _ => {
                            return Err(CodegenError::unsupported_at(
                                "explicit type arguments need a named function or method",
                                &expr.span,
                            ));
                        }
                    }
                    // Not generic after all: the arguments were redundant.
                    return self.lower_call(callee, args, &expr.span);
                }
                self.lower_call(callee, args, &expr.span)
            }

            ExpressionKind::MethodCall {
                receiver,
                method,
                args,
                type_args,
            } => {
                let explicit: Vec<Type> = type_args
                    .iter()
                    .map(|t| self.l.resolve_ann(t, &HashSet::new()))
                    .collect::<CodegenResult<_>>()?;
                self.lower_method_call_with_type_args(receiver, method, args, &explicit, &expr.span)
            }

            ExpressionKind::FieldAccess { object, field } => {
                if let Some(value) = self.lower_enum_reflection(object, field)? {
                    return Ok(Some(value));
                }
                if matches!(self.ty_of(object)?, Type::Any) {
                    let object = self.lower_expr_value(object, &Type::Any)?;
                    let key = self.string_constant(field)?;
                    let key = self.call_rt_value("lira_rt_any_box_string", &[key])?;
                    return self
                        .call_rt_value("lira_rt_any_index", &[object, key])
                        .map(Some);
                }
                let target = self.field_address_with_layout(object, field, &expr.span)?;
                if target.layout.is_reactive
                    && field != REACTIVE_ID_FIELD
                    && self.reactive_hooks_available()
                {
                    self.emit_reactive_hook(target.base, &target.layout, field, REACTIVE_TRACK_FN)?;
                }
                Ok(Some(self.load_at(
                    target.base,
                    target.offset,
                    &target.field_ty,
                )?))
            }

            ExpressionKind::Index { object, index } => {
                let object_ty = self.ty_of(object)?;
                match object_ty.clone() {
                    Type::Any => {
                        let object = self.lower_expr_value(object, &Type::Any)?;
                        let key_ty = self.ty_of(index)?;
                        let key = self.lower_expr_value(index, &Type::Any)?;
                        let _ = key_ty;
                        self.call_rt_value("lira_rt_any_index", &[object, key])
                            .map(Some)
                    }
                    Type::Array(element_ty) => {
                        let array = self.lower_expr_value(object, &object_ty)?;
                        let index = self.lower_expr_value(index, &Type::Int)?;
                        let slot = self.call_rt_value("lira_rt_array_get", &[array, index])?;
                        Ok(Some(self.slot_to_value(slot, &element_ty)?))
                    }
                    Type::Map(_, value_ty) => {
                        let value_ty = self.l.normalize(*value_ty);
                        let map = self.lower_expr_value(object, &object_ty)?;
                        let key = self.lower_expr_value(index, &Type::String)?;
                        let slot = self.call_rt_value("lira_rt_map_get", &[map, key])?;
                        Ok(Some(self.slot_to_value(slot, &value_ty)?))
                    }
                    Type::String => {
                        let string = self.lower_expr_value(object, &Type::String)?;
                        let index = self.lower_expr_value(index, &Type::Int)?;
                        self.call_rt_value("lira_rt_str_index", &[string, index])
                            .map(Some)
                    }
                    Type::Tuple(element_types) => {
                        // A tuple is an array underneath, so a constant index
                        // reads the slot at that position's declared type.
                        let ExpressionKind::IntLiteral(position) = index.kind else {
                            return Err(CodegenError::unsupported_at(
                                "a tuple can only be indexed by a literal position",
                                &expr.span,
                            ));
                        };
                        let element_ty = element_types
                            .get(position as usize)
                            .ok_or_else(|| {
                                CodegenError::unsupported_at(
                                    format!("this tuple has no position {}", position),
                                    &expr.span,
                                )
                            })?
                            .clone();
                        let tuple = self.lower_expr_value(object, &object_ty)?;
                        let at = self.builder.ins().iconst(types::I64, position);
                        let slot = self.call_rt_value("lira_rt_array_get", &[tuple, at])?;
                        Ok(Some(self.slot_to_value(slot, &element_ty)?))
                    }
                    other => Err(CodegenError::unsupported_at(
                        format!("cannot index a value of type `{}`", other.display_name()),
                        &expr.span,
                    )),
                }
            }

            ExpressionKind::Array(elements) => {
                let ty = self.ty_of(expr)?;
                let element_ty = match &ty {
                    Type::Array(inner) => (**inner).clone(),
                    _ => {
                        return Err(CodegenError::unsupported_at(
                            "array literal without an array type",
                            &expr.span,
                        ))
                    }
                };
                self.lower_array_literal(elements, &element_ty).map(Some)
            }

            ExpressionKind::StructLiteral { name, fields } => {
                let name = name.clone().or_else(|| match self.ty_of(expr).ok() {
                    Some(Type::Struct(n)) | Some(Type::Enum(n)) => Some(n),
                    _ => None,
                });
                let Some(name) = name else {
                    return Err(CodegenError::unsupported_at(
                        "anonymous object literals are not lowered by the native backend yet",
                        &expr.span,
                    ));
                };
                self.lower_struct_literal(&name, fields, &expr.span)
                    .map(Some)
            }

            ExpressionKind::IfExpr {
                condition,
                then_expr,
                else_expr,
            } => {
                let result_ty = self.ty_of(expr)?;
                self.lower_if_expr(condition, then_expr, else_expr, &result_ty)
            }

            ExpressionKind::Match { subject, arms } => {
                let result_ty = self.ty_of(expr)?;
                self.lower_match(subject, arms, &result_ty, &expr.span)
            }

            ExpressionKind::Assign { target, value } => {
                let target_ty = self.ty_of(target)?;
                let value = self.lower_expr_value(value, &target_ty)?;
                self.assign_to(target, value, &expr.span)?;
                Ok(Some(value))
            }

            ExpressionKind::CompoundAssign { target, op, value } => {
                // Evaluate field-access receivers ONCE (matching the bytecode VM)
                // and avoid registering a reactive read dependency on the write target.
                if let ExpressionKind::FieldAccess { object, field } = &target.kind {
                    if !matches!(self.ty_of(object)?, Type::Any) {
                        let field_target =
                            self.field_address_with_layout(object, field, &expr.span)?;
                        let current = self.load_at(
                            field_target.base,
                            field_target.offset,
                            &field_target.field_ty,
                        )?;
                        let combined = self.binary_values(
                            current,
                            &field_target.field_ty,
                            *op,
                            value,
                            &expr.span,
                        )?;
                        let combined = self.coerce(
                            combined,
                            &field_target.field_ty,
                            &field_target.field_ty,
                            &expr.span,
                        )?;
                        self.store_field_with_reactive_notify(
                            &field_target,
                            field,
                            Some(current),
                            combined,
                        )?;
                        return Ok(Some(combined));
                    }
                }
                let target_ty = self.ty_of(target)?;
                let current = self.lower_expr_value(target, &target_ty)?;
                let combined = self.binary_values(current, &target_ty, *op, value, &expr.span)?;
                self.assign_to(target, combined, &expr.span)?;
                Ok(Some(combined))
            }

            ExpressionKind::Block(block) => {
                let (value, terminated) = self.lower_block_value(block, None)?;
                self.terminated = terminated;
                Ok(value)
            }

            ExpressionKind::Spawn(call) => self.lower_spawn(call, &expr.span).map(Some),

            ExpressionKind::EnumVariant {
                enum_name,
                variant_name,
            } => self
                .lower_enum_construction(enum_name, variant_name, &[], &expr.span)
                .map(Some),

            ExpressionKind::Path { segments } => self.lower_path(segments, &expr.span).map(Some),

            ExpressionKind::Cast { expr: inner, .. } => {
                let target = self.ty_of(expr)?;
                let source = self.ty_of(inner)?;
                let value = self.lower_expr_value(inner, &source)?;
                self.lower_cast(value, &source, &target, &expr.span)
                    .map(Some)
            }

            ExpressionKind::Lambda { params, body } => {
                // The lambda's own recorded type settles the signature. Both the
                // lifted function and every indirect call site have to agree on
                // it, and an indirect call has no way to catch a mismatch.
                let recorded = self.ty_of(expr).ok();
                self.lower_lambda(params, body, recorded.as_ref(), &expr.span)
                    .map(Some)
            }
            ExpressionKind::Map(pairs) => {
                let ty = self.ty_of(expr)?;
                let Type::Map(key_ty, value_ty) = ty else {
                    return Err(CodegenError::unsupported_at(
                        "map literal without a map type",
                        &expr.span,
                    ));
                };
                if !matches!(*key_ty, Type::String) {
                    return Err(CodegenError::unsupported_at(
                        format!(
                            "the native backend keys maps by string, not by `{}`",
                            key_ty.display_name()
                        ),
                        &expr.span,
                    ));
                }
                let value_ty = self.l.normalize(*value_ty);
                let map = self.call_rt_value("lira_rt_map_new", &[])?;
                for (key, value) in pairs {
                    let key = self.lower_expr_value(key, &Type::String)?;
                    let value = self.lower_expr_value(value, &value_ty)?;
                    let slot = self.value_to_slot(value, &value_ty)?;
                    self.call_rt("lira_rt_map_set", &[map, key, slot])?;
                }
                Ok(Some(map))
            }
            ExpressionKind::Tuple(elements) => {
                let ty = self.ty_of(expr)?;
                let Type::Tuple(element_types) = ty else {
                    return Err(CodegenError::unsupported_at(
                        "tuple literal without a tuple type",
                        &expr.span,
                    ));
                };
                if element_types.len() != elements.len() {
                    return Err(CodegenError::internal(
                        "tuple literal arity does not match its type",
                    ));
                }
                let capacity = self.builder.ins().iconst(types::I64, elements.len() as i64);
                let tuple = self.call_rt_value("lira_rt_array_new", &[capacity])?;
                for (element, element_ty) in elements.iter().zip(element_types.iter()) {
                    let element_ty = self.l.normalize(element_ty.clone());
                    let value = self.lower_expr_value(element, &element_ty)?;
                    let slot = self.value_to_slot(value, &element_ty)?;
                    self.call_rt("lira_rt_array_push", &[tuple, slot])?;
                }
                Ok(Some(tuple))
            }
            ExpressionKind::Range {
                start,
                end,
                inclusive,
            } => self
                .lower_range_value(start.as_deref(), end.as_deref(), *inclusive, &expr.span)
                .map(Some),
            ExpressionKind::Try(inner) => self.lower_try(inner, &expr.span).map(Some),
            ExpressionKind::Select(arms) => {
                let result_ty = self.ty_of(expr)?;
                self.lower_select(arms, &result_ty, &expr.span)
            }
            ExpressionKind::OptionalAccess { object, field } => self
                .lower_optional_access(object, field, &expr.span)
                .map(Some),
            ExpressionKind::TypeCheck {
                expr: inner,
                type_expr: _,
            } => self.lower_type_check(inner, expr.id, &expr.span).map(Some),
        }
    }

    pub(super) fn lower_array_literal(
        &mut self,
        elements: &[Expression],
        element_ty: &Type,
    ) -> CodegenResult<Value> {
        let capacity = self.builder.ins().iconst(types::I64, elements.len() as i64);
        let array = self.call_rt_value("lira_rt_array_new", &[capacity])?;
        for element in elements {
            let value = self.lower_expr_value(element, element_ty)?;
            let slot = self.value_to_slot(value, element_ty)?;
            self.call_rt("lira_rt_array_push", &[array, slot])?;
        }
        Ok(array)
    }
}

// ====================================================================== //
// Operators                                                               //
// ====================================================================== //

pub(super) fn is_comparison(op: BinaryOp) -> bool {
    matches!(
        op,
        BinaryOp::Eq | BinaryOp::Ne | BinaryOp::Lt | BinaryOp::Le | BinaryOp::Gt | BinaryOp::Ge
    )
}

pub(super) fn vm_reference_equality_is_always_false(ty: &Type) -> bool {
    matches!(
        ty,
        Type::Array(_)
            | Type::Tuple(_)
            | Type::Map(_, _)
            | Type::Struct(_)
            | Type::Class(_)
            | Type::Enum(_)
            | Type::Result { .. }
            | Type::Function { .. }
            | Type::Channel(_)
    )
}

pub(super) fn dynamic_binary_opcode(op: BinaryOp) -> i64 {
    match op {
        BinaryOp::Add => 0,
        BinaryOp::Sub => 1,
        BinaryOp::Mul => 2,
        BinaryOp::Div => 3,
        BinaryOp::Mod => 4,
        BinaryOp::Pow => 5,
        BinaryOp::BitAnd => 6,
        BinaryOp::BitOr => 7,
        BinaryOp::BitXor => 8,
        BinaryOp::Shl => 9,
        BinaryOp::Shr => 10,
        BinaryOp::UShr => 11,
        BinaryOp::Eq => 0,
        BinaryOp::Ne => 1,
        BinaryOp::Lt => 2,
        BinaryOp::Le => 3,
        BinaryOp::Gt => 4,
        BinaryOp::Ge => 5,
        BinaryOp::And | BinaryOp::Or | BinaryOp::NullCoalesce => {
            unreachable!("control-flow operators are lowered before dynamic dispatch")
        }
    }
}

impl<'a, 'b, 'c> FuncGen<'a, 'b, 'c> {
    pub(super) fn lower_binary(
        &mut self,
        left: &Expression,
        op: BinaryOp,
        right: &Expression,
        span: &Span,
    ) -> CodegenResult<Option<Value>> {
        match op {
            // `&&` and `||` must not evaluate the right operand unless they have
            // to, so they get real control flow rather than a bitwise op.
            BinaryOp::And | BinaryOp::Or => {
                return self.lower_short_circuit(left, op, right).map(Some)
            }
            BinaryOp::NullCoalesce => return self.lower_null_coalesce(left, right, span).map(Some),
            _ => {}
        }

        let left_ty = self.ty_of(left)?;
        let right_ty = self.ty_of(right)?;

        // `"n = " + n` is the interpolation desugaring, so string `+` has to
        // accept a non-string operand and stringify it.
        if op == BinaryOp::Add
            && (matches!(left_ty, Type::String) || matches!(right_ty, Type::String))
        {
            let l = self.lower_to_string(left, &left_ty)?;
            let r = self.lower_to_string(right, &right_ty)?;
            return Ok(Some(self.call_rt_value("lira_rt_str_concat", &[l, r])?));
        }

        if matches!(left_ty, Type::String) && matches!(right_ty, Type::String) {
            let l = self.lower_expr_value(left, &Type::String)?;
            let r = self.lower_expr_value(right, &Type::String)?;
            return self.emit_string_comparison(l, r, op, span).map(Some);
        }

        if matches!(left_ty, Type::Any) || matches!(right_ty, Type::Any) {
            let l = self.lower_expr_value(left, &Type::Any)?;
            let r = self.lower_expr_value(right, &Type::Any)?;
            let opcode = self
                .builder
                .ins()
                .iconst(types::I64, dynamic_binary_opcode(op));
            let symbol = if is_comparison(op) {
                "lira_rt_any_compare"
            } else {
                "lira_rt_any_binary"
            };
            let result = self.call_rt_value(symbol, &[opcode, l, r])?;
            // The checker gives `string + any` and `any + string` the concrete
            // `string` result type because the VM's Add path stringifies the
            // other operand. The dynamic arithmetic helper still returns an
            // Any box, so unwrap it to the ABI string at this boundary.
            if op == BinaryOp::Add
                && (matches!(left_ty, Type::String) || matches!(right_ty, Type::String))
            {
                return self
                    .call_rt_value("lira_rt_any_to_string", &[result])
                    .map(Some);
            }
            return Ok(Some(result));
        }

        let common = self.common_type(&left_ty, &right_ty, op, span)?;
        let l = self.lower_expr_value(left, &common)?;
        let r = self.lower_expr_value(right, &common)?;
        self.emit_arith(l, r, &common, op, span).map(Some)
    }

    /// Shared by compound assignment, where the left value is already in hand.
    pub(super) fn binary_values(
        &mut self,
        current: Value,
        current_ty: &Type,
        op: BinaryOp,
        rhs: &Expression,
        span: &Span,
    ) -> CodegenResult<Value> {
        let rhs_ty = self.ty_of(rhs)?;
        if op == BinaryOp::Add && matches!(current_ty, Type::String) {
            let r = self.lower_to_string(rhs, &rhs_ty)?;
            return self.call_rt_value("lira_rt_str_concat", &[current, r]);
        }
        if matches!(current_ty, Type::Any) || matches!(rhs_ty, Type::Any) {
            let left = self.coerce(current, current_ty, &Type::Any, span)?;
            let right = self.lower_expr_value(rhs, &Type::Any)?;
            let opcode = self
                .builder
                .ins()
                .iconst(types::I64, dynamic_binary_opcode(op));
            return self.call_rt_value("lira_rt_any_binary", &[opcode, left, right]);
        }
        let common = self.common_type(current_ty, &rhs_ty, op, span)?;
        let l = self.coerce(current, current_ty, &common, span)?;
        let r = self.lower_expr_value(rhs, &common)?;
        self.emit_arith(l, r, &common, op, span)
    }

    pub(super) fn common_type(
        &self,
        left: &Type,
        right: &Type,
        op: BinaryOp,
        span: &Span,
    ) -> CodegenResult<Type> {
        common_type(left, right, op, span)
    }
}

/// The type both operands are converted to before the operation runs.
pub(super) fn common_type(
    left: &Type,
    right: &Type,
    op: BinaryOp,
    span: &Span,
) -> CodegenResult<Type> {
    {
        let left_repr = repr_of(left)?;
        let right_repr = repr_of(right)?;
        Ok(match (left_repr, right_repr) {
            (Repr::Float, _) | (_, Repr::Float) => Type::Float,
            (Repr::Int, Repr::Int) => {
                if matches!(op, BinaryOp::Shl | BinaryOp::Shr | BinaryOp::UShr) || left == right {
                    left.clone()
                } else if is_unsigned(left) && is_unsigned(right) {
                    Type::UInt64
                } else {
                    Type::Int
                }
            }
            (Repr::Bool, Repr::Bool) => Type::Bool,
            (Repr::Ref, Repr::Ref) if is_comparison(op) => {
                // Comparing two references compares identity; `null` on either
                // side is the common case.
                if matches!(left, Type::Null) {
                    right.clone()
                } else {
                    left.clone()
                }
            }
            _ => {
                return Err(CodegenError::unsupported_at(
                    format!(
                        "`{}` and `{}` cannot be combined by this operator in native code",
                        left.display_name(),
                        right.display_name()
                    ),
                    span,
                ))
            }
        })
    }
}

impl<'a, 'b, 'c> FuncGen<'a, 'b, 'c> {
    /// Normalize an integer shift count as the VM does: convert to `u32`,
    /// then clamp to 63. Native Cranelift shifts mask the count to the target
    /// word width instead, so passing the raw RHS would make e.g. `64` act as
    /// zero on a 64-bit target.
    pub(super) fn normalize_shift_count(&mut self, value: Value) -> Value {
        let mask = self.builder.ins().iconst(types::I64, 0xffff_ffff);
        let wrapped = self.builder.ins().band(value, mask);
        let limit = self.builder.ins().iconst(types::I64, 63);
        let over_limit = self
            .builder
            .ins()
            .icmp(IntCC::UnsignedGreaterThan, wrapped, limit);
        self.builder.ins().select(over_limit, limit, wrapped)
    }

    pub(super) fn emit_arith(
        &mut self,
        l: Value,
        r: Value,
        ty: &Type,
        op: BinaryOp,
        span: &Span,
    ) -> CodegenResult<Value> {
        let repr = repr_of(ty)?;
        let unsigned = is_unsigned(ty) || matches!(repr, Repr::Bool);

        if is_comparison(op) {
            if matches!(repr, Repr::Ref) && vm_reference_equality_is_always_false(ty) {
                let cc = if op == BinaryOp::Ne {
                    IntCC::Equal
                } else {
                    IntCC::NotEqual
                };
                return Ok(self.builder.ins().icmp(cc, l, l));
            }
            return Ok(match repr {
                Repr::Float => {
                    let cc = match op {
                        BinaryOp::Eq => FloatCC::Equal,
                        BinaryOp::Ne => FloatCC::NotEqual,
                        BinaryOp::Lt => FloatCC::LessThan,
                        BinaryOp::Le => FloatCC::LessThanOrEqual,
                        BinaryOp::Gt => FloatCC::GreaterThan,
                        _ => FloatCC::GreaterThanOrEqual,
                    };
                    self.builder.ins().fcmp(cc, l, r)
                }
                _ => {
                    let cc = match (op, unsigned) {
                        (BinaryOp::Eq, _) => IntCC::Equal,
                        (BinaryOp::Ne, _) => IntCC::NotEqual,
                        (BinaryOp::Lt, false) => IntCC::SignedLessThan,
                        (BinaryOp::Lt, true) => IntCC::UnsignedLessThan,
                        (BinaryOp::Le, false) => IntCC::SignedLessThanOrEqual,
                        (BinaryOp::Le, true) => IntCC::UnsignedLessThanOrEqual,
                        (BinaryOp::Gt, false) => IntCC::SignedGreaterThan,
                        (BinaryOp::Gt, true) => IntCC::UnsignedGreaterThan,
                        (_, false) => IntCC::SignedGreaterThanOrEqual,
                        (_, true) => IntCC::UnsignedGreaterThanOrEqual,
                    };
                    self.builder.ins().icmp(cc, l, r)
                }
            });
        }

        let r = if matches!(op, BinaryOp::Shl | BinaryOp::Shr | BinaryOp::UShr) {
            self.normalize_shift_count(r)
        } else {
            r
        };

        match repr {
            Repr::Float => Ok(match op {
                BinaryOp::Add => self.builder.ins().fadd(l, r),
                BinaryOp::Sub => self.builder.ins().fsub(l, r),
                BinaryOp::Mul => self.builder.ins().fmul(l, r),
                BinaryOp::Div => self.builder.ins().fdiv(l, r),
                // Keep floating remainder and power on the shared runtime
                // ABI.  `fmod` deliberately preserves IEEE NaN/inf behavior
                // for a zero divisor, while `pow` matches the VM's `powf`.
                BinaryOp::Mod => self.call_rt_value("lira_rt_math_fmod", &[l, r])?,
                BinaryOp::Pow => self.call_rt_value("lira_rt_math_pow", &[l, r])?,
                _ => {
                    return Err(CodegenError::unsupported_at(
                        format!(
                            "`{:?}` on floats is not lowered by the native backend yet",
                            op
                        ),
                        span,
                    ))
                }
            }),
            Repr::Int => Ok(match op {
                BinaryOp::Add => self.builder.ins().iadd(l, r),
                BinaryOp::Sub => self.builder.ins().isub(l, r),
                BinaryOp::Mul => self.builder.ins().imul(l, r),
                // Division and modulo route through the runtime so a zero
                // divisor reports a Lira error instead of raising SIGFPE.
                BinaryOp::Div => {
                    let symbol = if unsigned {
                        "lira_rt_udiv"
                    } else {
                        "lira_rt_idiv"
                    };
                    self.call_rt_value(symbol, &[l, r])?
                }
                BinaryOp::Mod => {
                    let symbol = if unsigned {
                        "lira_rt_umod"
                    } else {
                        "lira_rt_imod"
                    };
                    self.call_rt_value(symbol, &[l, r])?
                }
                BinaryOp::Pow => self.call_rt_value("lira_rt_ipow", &[l, r])?,
                BinaryOp::BitAnd => self.builder.ins().band(l, r),
                BinaryOp::BitOr => self.builder.ins().bor(l, r),
                BinaryOp::BitXor => self.builder.ins().bxor(l, r),
                BinaryOp::Shl => self.builder.ins().ishl(l, r),
                BinaryOp::Shr => {
                    if unsigned {
                        self.builder.ins().ushr(l, r)
                    } else {
                        self.builder.ins().sshr(l, r)
                    }
                }
                BinaryOp::UShr => self.builder.ins().ushr(l, r),
                _ => {
                    return Err(CodegenError::unsupported_at(
                        format!("`{:?}` is not lowered by the native backend yet", op),
                        span,
                    ))
                }
            }),
            Repr::Bool => Ok(match op {
                BinaryOp::BitAnd => self.builder.ins().band(l, r),
                BinaryOp::BitOr => self.builder.ins().bor(l, r),
                BinaryOp::BitXor => self.builder.ins().bxor(l, r),
                _ => {
                    return Err(CodegenError::unsupported_at(
                        format!("`{:?}` on booleans is not supported", op),
                        span,
                    ))
                }
            }),
            _ => Err(CodegenError::unsupported_at(
                format!(
                    "`{:?}` is not defined on `{}` in native code",
                    op,
                    ty.display_name()
                ),
                span,
            )),
        }
    }

    pub(super) fn emit_string_comparison(
        &mut self,
        l: Value,
        r: Value,
        op: BinaryOp,
        span: &Span,
    ) -> CodegenResult<Value> {
        Ok(match op {
            BinaryOp::Eq => self.call_rt_value("lira_rt_str_eq", &[l, r])?,
            BinaryOp::Ne => {
                let eq = self.call_rt_value("lira_rt_str_eq", &[l, r])?;
                self.builder.ins().icmp_imm_s(IntCC::Equal, eq, 0)
            }
            BinaryOp::Lt | BinaryOp::Le | BinaryOp::Gt | BinaryOp::Ge => {
                let order = self.call_rt_value("lira_rt_str_cmp", &[l, r])?;
                let cc = match op {
                    BinaryOp::Lt => IntCC::SignedLessThan,
                    BinaryOp::Le => IntCC::SignedLessThanOrEqual,
                    BinaryOp::Gt => IntCC::SignedGreaterThan,
                    _ => IntCC::SignedGreaterThanOrEqual,
                };
                self.builder.ins().icmp_imm_s(cc, order, 0)
            }
            _ => {
                return Err(CodegenError::unsupported_at(
                    format!("`{:?}` is not defined on strings", op),
                    span,
                ))
            }
        })
    }

    pub(super) fn lower_short_circuit(
        &mut self,
        left: &Expression,
        op: BinaryOp,
        right: &Expression,
    ) -> CodegenResult<Value> {
        let l = self.lower_condition(left)?;
        let rhs_block = self.builder.create_block();
        let merge = self.builder.create_block();
        self.builder.append_block_param(merge, types::I8);

        // `a && b` skips `b` when `a` is false; `a || b` skips it when true.
        if op == BinaryOp::And {
            self.builder
                .ins()
                .brif(l, rhs_block, &[], merge, &[l.into()]);
        } else {
            self.builder
                .ins()
                .brif(l, merge, &[l.into()], rhs_block, &[]);
        }
        self.terminated = true;

        self.goto(rhs_block);
        let r = self.lower_condition(right)?;
        self.jump_to(merge, &[r]);

        self.goto(merge);
        Ok(self.builder.block_params(merge)[0])
    }

    pub(super) fn lower_null_coalesce(
        &mut self,
        left: &Expression,
        right: &Expression,
        span: &Span,
    ) -> CodegenResult<Value> {
        let left_ty = self.ty_of(left)?;
        let _ = span;
        match left_ty.clone() {
            // The result is the unwrapped type: `get_null() ?? 0` is an `int`.
            Type::Optional(inner) => self.lower_coalesce(left, &left_ty, &inner, right),
            // A `null` literal is never present, so the right side always wins.
            Type::Null => {
                let right_ty = self.ty_of(right)?;
                self.lower_expr_value(right, &right_ty)
            }
            // A plain reference is nullable as it stands.
            ty if repr_of(&ty)?.is_ref() => self.lower_coalesce(left, &ty, &ty, right),
            // Anything else can never be null, so the left side always wins.
            ty => self.lower_expr_value(left, &ty),
        }
    }

    /// `a ?? b`, evaluating `b` only when `a` is null.
    ///
    /// `result_ty` is what the expression yields — for `int? ?? 0` that is
    /// `int`, so the present branch unwraps the box.
    pub(super) fn lower_coalesce(
        &mut self,
        left: &Expression,
        left_ty: &Type,
        result_ty: &Type,
        right: &Expression,
    ) -> CodegenResult<Value> {
        let l = self.lower_expr_value(left, left_ty)?;
        let present = self.builder.create_block();
        let rhs_block = self.builder.create_block();
        let merge = self.builder.create_block();
        let clif = repr_of(result_ty)?
            .clif(self.pointer_ty())
            .ok_or_else(|| CodegenError::internal("`??` cannot produce a `void`"))?;
        self.builder.append_block_param(merge, clif);

        let is_null = self.builder.ins().icmp_imm_s(IntCC::Equal, l, 0);
        self.builder
            .ins()
            .brif(is_null, rhs_block, &[], present, &[]);
        self.terminated = true;

        self.goto(present);
        let unwrapped = self.coerce(l, left_ty, result_ty, &left.span)?;
        self.jump_to(merge, &[unwrapped]);

        self.goto(rhs_block);
        let r = self.lower_expr_value(right, result_ty)?;
        self.jump_to(merge, &[r]);

        self.goto(merge);
        Ok(self.builder.block_params(merge)[0])
    }

    pub(super) fn lower_unary(
        &mut self,
        op: UnaryOp,
        operand: &Expression,
        span: &Span,
    ) -> CodegenResult<Option<Value>> {
        match op {
            UnaryOp::Neg => {
                let ty = self.ty_of(operand)?;
                let value = self.lower_expr_value(operand, &ty)?;
                if matches!(ty, Type::Any) {
                    return self.call_rt_value("lira_rt_any_neg", &[value]).map(Some);
                }
                Ok(Some(match repr_of(&ty)? {
                    Repr::Float => self.builder.ins().fneg(value),
                    Repr::Int => self.builder.ins().ineg(value),
                    _ => {
                        return Err(CodegenError::unsupported_at(
                            format!("cannot negate a `{}`", ty.display_name()),
                            span,
                        ))
                    }
                }))
            }
            UnaryOp::Not => {
                let value = self.lower_condition(operand)?;
                Ok(Some(self.builder.ins().icmp_imm_s(IntCC::Equal, value, 0)))
            }
            UnaryOp::BitNot => {
                if matches!(self.ty_of(operand)?, Type::Any) {
                    let value = self.lower_expr_value(operand, &Type::Any)?;
                    return self
                        .call_rt_value("lira_rt_any_bit_not", &[value])
                        .map(Some);
                }
                let value = self.lower_expr_value(operand, &Type::Int)?;
                Ok(Some(self.builder.ins().bnot(value)))
            }
            UnaryOp::PreInc | UnaryOp::PreDec | UnaryOp::PostInc | UnaryOp::PostDec => {
                let ty = self.ty_of(operand)?;
                let old = self.lower_expr_value(operand, &ty)?;
                let delta = if matches!(op, UnaryOp::PreInc | UnaryOp::PostInc) {
                    1
                } else {
                    -1
                };
                let new = match repr_of(&ty)? {
                    Repr::Int => self.builder.ins().iadd_imm_s(old, delta),
                    Repr::Float => {
                        let step = self.builder.ins().f64const(delta as f64);
                        self.builder.ins().fadd(old, step)
                    }
                    _ => {
                        return Err(CodegenError::unsupported_at(
                            format!("cannot increment a `{}`", ty.display_name()),
                            span,
                        ))
                    }
                };
                self.assign_to(operand, new, span)?;
                Ok(Some(if matches!(op, UnaryOp::PreInc | UnaryOp::PreDec) {
                    new
                } else {
                    old
                }))
            }
        }
    }

    pub(super) fn lower_to_string(&mut self, expr: &Expression, ty: &Type) -> CodegenResult<Value> {
        let value = self.lower_expr_value(expr, ty)?;
        self.value_to_string(value, ty, &expr.span)
    }

    pub(super) fn value_to_string(
        &mut self,
        value: Value,
        ty: &Type,
        span: &Span,
    ) -> CodegenResult<Value> {
        // A boxed optional renders as its payload, or as "null" when absent.
        if let Type::Optional(inner) = ty {
            if optional_is_boxed(inner) {
                return self.optional_to_string(value, inner, span);
            }
        }
        // `null` and `string?` are both the string path: the runtime renders a
        // null pointer as "null".
        let ty = strip_optional(ty);
        Ok(match repr_of(ty)? {
            _ if matches!(ty, Type::Any) => {
                self.call_rt_value("lira_rt_any_to_string", &[value])?
            }
            _ if matches!(ty, Type::String | Type::Null) => value,
            Repr::Int => self.call_rt_value("lira_rt_int_to_str", &[value])?,
            Repr::Float => self.call_rt_value("lira_rt_float_to_str", &[value])?,
            Repr::Bool => self.call_rt_value("lira_rt_bool_to_str", &[value])?,
            _ => {
                return Err(CodegenError::unsupported_at(
                    format!(
                        "the native backend cannot convert a `{}` to a string yet",
                        ty.display_name()
                    ),
                    span,
                ))
            }
        })
    }

    /// Render a boxed optional: its payload when present, "null" when not.
    pub(super) fn optional_to_string(
        &mut self,
        value: Value,
        inner: &Type,
        span: &Span,
    ) -> CodegenResult<Value> {
        let ptr = self.pointer_ty();
        let present = self.builder.create_block();
        let absent = self.builder.create_block();
        let merge = self.builder.create_block();
        self.builder.append_block_param(merge, ptr);

        let is_null = self.builder.ins().icmp_imm_s(IntCC::Equal, value, 0);
        self.builder.ins().brif(is_null, absent, &[], present, &[]);
        self.terminated = true;

        self.goto(present);
        let payload = self.unwrap_optional(value, inner)?;
        let rendered = self.value_to_string(payload, inner, span)?;
        self.jump_to(merge, &[rendered]);

        self.goto(absent);
        let null_text = self.string_constant("null")?;
        self.jump_to(merge, &[null_text]);

        self.goto(merge);
        Ok(self.builder.block_params(merge)[0])
    }

    pub(super) fn lower_cast(
        &mut self,
        value: Value,
        from: &Type,
        to: &Type,
        span: &Span,
    ) -> CodegenResult<Value> {
        if from == to {
            return Ok(value);
        }

        let source_is_dynamic = matches!(
            from,
            Type::Any | Type::Unknown | Type::TypeVar(_) | Type::TypeParam(_)
        );
        if source_is_dynamic && matches!(to, Type::Any) {
            return Ok(value);
        }
        if matches!(to, Type::Any) {
            return self.box_any(value, from, span);
        }
        if matches!(to, Type::Interface(_)) {
            return self.coerce(value, from, to, span);
        }
        if source_is_dynamic {
            return match to {
                Type::Bool => self.call_rt_value("lira_rt_any_cast_bool", &[value]),
                ty if matches!(repr_of(ty)?, Repr::Int) => {
                    let int_val = self.call_rt_value("lira_rt_any_cast_int", &[value])?;
                    Ok(self.narrow_and_extend_int(int_val, to))
                }
                Type::Float => self.call_rt_value("lira_rt_any_cast_float", &[value]),
                Type::String => self.call_rt_value("lira_rt_any_to_string", &[value]),
                Type::Function { .. } => self.unbox_any(value, to, span),
                Type::Array(_)
                | Type::Tuple(_)
                | Type::Map(_, _)
                | Type::Struct(_)
                | Type::Class(_)
                | Type::Enum(_)
                | Type::Result { .. }
                | Type::Channel(_)
                | Type::Optional(_)
                | Type::Interface(_) => self.unbox_any(value, to, span),
                _ => Err(CodegenError::unsupported_at(
                    format!(
                        "cannot cast `any` to `{}` in native code",
                        to.display_name()
                    ),
                    span,
                )),
            };
        }
        if matches!(to, Type::String) {
            if matches!(from, Type::Null) {
                return self.string_constant("null");
            }
            return match repr_of(from)? {
                Repr::Int | Repr::Float | Repr::Bool if !matches!(from, Type::Any) => {
                    self.value_to_string(value, from, span)
                }
                _ if matches!(from, Type::String) => Ok(value),
                _ => {
                    let boxed = self.box_any(value, from, span)?;
                    self.call_rt_value("lira_rt_any_to_string", &[boxed])
                }
            };
        }
        if let Type::Optional(inner) = to {
            if matches!(from, Type::Null)
                || from == inner.as_ref()
                || self.is_class_upcast(from, inner)
            {
                return self.coerce(value, from, to, span);
            }
        }
        if self.is_class_upcast(from, to) {
            return Ok(value);
        }

        let from_repr = repr_of(from)?;
        let to_repr = repr_of(to)?;
        Ok(match (from_repr, to_repr) {
            // All integer widths share the i64 register ABI; narrowing casts
            // truncate to the destination width and sign- or zero-extend back.
            (Repr::Int, Repr::Int) => self.narrow_and_extend_int(value, to),
            (Repr::Int, Repr::Float) => {
                if is_unsigned(from) {
                    self.builder.ins().fcvt_from_uint(types::F64, value)
                } else {
                    self.builder.ins().fcvt_from_sint(types::F64, value)
                }
            }
            // Saturating rather than trapping: an out-of-range cast clamps.
            (Repr::Float, Repr::Int) => {
                let int_val = if is_unsigned(to) {
                    self.builder.ins().fcvt_to_uint_sat(types::I64, value)
                } else {
                    self.builder.ins().fcvt_to_sint_sat(types::I64, value)
                };
                self.narrow_and_extend_int(int_val, to)
            }
            (Repr::Bool, Repr::Int) => self.builder.ins().uextend(types::I64, value),
            (Repr::Bool, Repr::Float) => {
                let integer = self.builder.ins().uextend(types::I64, value);
                self.builder.ins().fcvt_from_uint(types::F64, integer)
            }
            (Repr::Ref, Repr::Int) if matches!(from, Type::String) => {
                let int_val = self.call_rt_value("lira_rt_str_to_int", &[value])?;
                self.narrow_and_extend_int(int_val, to)
            }
            _ => {
                return Err(CodegenError::unsupported_at(
                    format!(
                        "cannot cast `{}` to `{}` in native code",
                        from.display_name(),
                        to.display_name()
                    ),
                    span,
                ))
            }
        })
    }

    pub(super) fn is_class_upcast(&self, from: &Type, to: &Type) -> bool {
        let (Type::Class(child), Type::Class(parent)) = (from, to) else {
            return false;
        };
        let mut current = child.as_str();
        for _ in 0..=self.l.layouts.structs.len() {
            if current == parent {
                return true;
            }
            let Some(next) = self
                .l
                .layouts
                .structs
                .get(current)
                .and_then(|layout| layout.parent.as_deref())
            else {
                return false;
            };
            current = next;
        }
        false
    }
}

impl<'a, 'b, 'c> FuncGen<'a, 'b, 'c> {
    // ------------------------------------------------------------------ //
    // Conditional expressions                                             //
    // ------------------------------------------------------------------ //

    /// Join one conditional-expression arm at its value merge.
    ///
    /// An unannotated function has the dynamic return type `any`; falling off
    /// an effect-only arm therefore contributes the canonical dynamic `null`,
    /// just as falling off the whole function does. Emitting an argument-less
    /// jump to a value-bearing merge is invalid Cranelift IR, so keep the
    /// representation invariant explicit here.
    pub(super) fn jump_expression_result(
        &mut self,
        merge: Block,
        value: Option<Value>,
        result_ty: &Type,
        span: &Span,
    ) -> CodegenResult<()> {
        if let Some(value) = value {
            self.jump_to(merge, &[value]);
            return Ok(());
        }
        if matches!(result_ty, Type::Any) {
            let null = self.call_rt_value("lira_rt_any_null", &[])?;
            self.jump_to(merge, &[null]);
            return Ok(());
        }
        if repr_of(result_ty)?.clif(self.pointer_ty()).is_none() {
            self.jump_to(merge, &[]);
            return Ok(());
        }
        Err(CodegenError::internal(format!(
            "{}:{}: a `{}` conditional arm lowered as `void`",
            span.line,
            span.column,
            result_ty.display_name()
        )))
    }

    pub(super) fn lower_if_expr(
        &mut self,
        condition: &Expression,
        then_expr: &Expression,
        else_expr: &Expression,
        result_ty: &Type,
    ) -> CodegenResult<Option<Value>> {
        let cond = self.lower_condition(condition)?;
        let then_block = self.builder.create_block();
        let else_block = self.builder.create_block();
        let merge = self.builder.create_block();
        let result_repr = repr_of(result_ty)?;
        let result_clif = result_repr.clif(self.pointer_ty());
        if let Some(clif) = result_clif {
            self.builder.append_block_param(merge, clif);
        }

        self.builder
            .ins()
            .brif(cond, then_block, &[], else_block, &[]);
        self.terminated = true;

        let mut merge_reached = false;
        for (block, expr) in [(then_block, then_expr), (else_block, else_expr)] {
            self.goto(block);
            let value = self.lower_expr_typed(expr, result_ty)?;
            if !self.terminated {
                merge_reached = true;
                self.jump_expression_result(merge, value, result_ty, &expr.span)?;
            }
        }

        self.goto(merge);
        if !merge_reached {
            self.builder.ins().trap(unreachable_trap());
            self.terminated = true;
        }
        Ok(result_clif.map(|_| self.builder.block_params(merge)[0]))
    }
}

// ====================================================================== //
// Optionals                                                               //
// ====================================================================== //

impl<'a, 'b, 'c> FuncGen<'a, 'b, 'c> {
    /// Adapt a present optional payload while preserving `null` as the empty
    /// case. Pointer equality of `T?` and `U?` is not enough when their payload
    /// ABIs differ or `U` is an interface/`Any` that needs a real wrapper.
    pub(super) fn coerce_optional(
        &mut self,
        value: Value,
        from_inner: &Type,
        to_inner: &Type,
        span: &Span,
    ) -> CodegenResult<Value> {
        let missing = self.builder.create_block();
        let present = self.builder.create_block();
        let merge = self.builder.create_block();
        let pointer_ty = self.pointer_ty();
        self.builder.append_block_param(merge, pointer_ty);

        let is_null = self.builder.ins().icmp_imm_s(IntCC::Equal, value, 0);
        self.builder.ins().brif(is_null, missing, &[], present, &[]);
        self.terminated = true;

        self.goto(missing);
        let null = self.builder.ins().iconst(pointer_ty, 0);
        self.jump_to(merge, &[null]);

        self.goto(present);
        let payload = self.unwrap_optional(value, from_inner)?;
        let payload = self.coerce(payload, from_inner, to_inner, span)?;
        let wrapped = self.wrap_optional(payload, to_inner, to_inner, span)?;
        self.jump_to(merge, &[wrapped]);

        self.goto(merge);
        Ok(self.builder.block_params(merge)[0])
    }

    /// Turn a `T` into a `T?`.
    ///
    /// A reference is already nullable and passes straight through. A scalar
    /// goes into a one-slot box, because every bit pattern of an `i64` is a
    /// valid `int` and none of them can mean "none".
    pub(super) fn wrap_optional(
        &mut self,
        value: Value,
        from: &Type,
        inner: &Type,
        span: &Span,
    ) -> CodegenResult<Value> {
        if !optional_is_boxed(inner) {
            return self.coerce(value, from, inner, span);
        }
        let payload = self.coerce(value, from, inner, span)?;
        let slot = self.value_to_slot(payload, inner)?;
        let box_object =
            self.alloc_object(OPTIONAL_SLOT_OFFSET + SLOT_SIZE, runtime::KIND_STRUCT)?;
        self.builder.ins().store(
            MemFlagsData::trusted(),
            slot,
            box_object,
            OPTIONAL_SLOT_OFFSET,
        );
        Ok(box_object)
    }

    /// Read the payload out of a `T?` that is known to be present.
    ///
    /// A null here is a bug in the program rather than in the lowering — the
    /// checker allows the conversion only where the value has been tested — so
    /// it reports rather than reading through a null pointer.
    pub(super) fn unwrap_optional(&mut self, value: Value, inner: &Type) -> CodegenResult<Value> {
        if !optional_is_boxed(inner) {
            return Ok(value);
        }
        let present = self.builder.create_block();
        let missing = self.builder.create_block();
        let is_null = self.builder.ins().icmp_imm_s(IntCC::Equal, value, 0);
        self.builder.ins().brif(is_null, missing, &[], present, &[]);
        self.terminated = true;

        self.goto(missing);
        let message = self.string_constant("unwrapped a null optional")?;
        self.call_rt("lira_rt_abort", &[message])?;
        self.builder.ins().trap(unreachable_trap());
        self.terminated = true;

        self.goto(present);
        let slot = self.builder.ins().load(
            types::I64,
            MemFlagsData::trusted(),
            value,
            OPTIONAL_SLOT_OFFSET,
        );
        self.slot_to_value(slot, inner)
    }

    /// `expr?` — return early from the enclosing function when `expr` is
    /// missing, otherwise carry on with the value it holds.
    ///
    /// Works for both `T?` and `Result`: the first propagates null, the second
    /// propagates the `Err` variant unchanged.
    pub(super) fn lower_try(
        &mut self,
        inner_expr: &Expression,
        span: &Span,
    ) -> CodegenResult<Value> {
        let subject_ty = self.ty_of(inner_expr)?;
        let subject = self.lower_expr_value(inner_expr, &subject_ty)?;

        match &subject_ty {
            Type::Optional(inner) => {
                let inner = (**inner).clone();
                let present = self.builder.create_block();
                let missing = self.builder.create_block();
                let is_null = self.builder.ins().icmp_imm_s(IntCC::Equal, subject, 0);
                self.builder.ins().brif(is_null, missing, &[], present, &[]);
                self.terminated = true;

                // Propagate the absence: the enclosing function returns null.
                self.goto(missing);
                let ret_ty = self.return_ty.clone();
                if matches!(ret_ty, Type::Void) {
                    self.builder.ins().return_(&[]);
                } else if matches!(ret_ty, Type::Any) {
                    let null = self.call_rt_value("lira_rt_any_null", &[])?;
                    self.builder.ins().return_(&[null]);
                } else {
                    let null = self.zero_of(repr_of(&ret_ty)?);
                    self.builder.ins().return_(&[null]);
                }
                self.terminated = true;

                self.goto(present);
                self.unwrap_optional(subject, &inner)
            }

            Type::Result { ok_type, .. } => {
                let ok_type = (**ok_type).clone();
                let ok_present = self.builder.create_block();
                let is_err = self.builder.create_block();
                let tag = self.builder.ins().load(
                    types::I64,
                    MemFlagsData::trusted(),
                    subject,
                    ENUM_TAG_OFFSET,
                );
                let is_ok = self.builder.ins().icmp_imm_s(IntCC::Equal, tag, 0);
                self.builder.ins().brif(is_ok, ok_present, &[], is_err, &[]);
                self.terminated = true;

                // Hand the `Err` back to the caller, adapting to `void` or `any`
                // return types when the enclosing function does not return a
                // typed `Result`.
                self.goto(is_err);
                let ret_ty = self.return_ty.clone();
                if matches!(ret_ty, Type::Void) {
                    self.builder.ins().return_(&[]);
                } else if matches!(ret_ty, Type::Any) {
                    let boxed = self.box_any(subject, &subject_ty, span)?;
                    self.builder.ins().return_(&[boxed]);
                } else {
                    self.builder.ins().return_(&[subject]);
                }
                self.terminated = true;

                self.goto(ok_present);
                let slot = self.builder.ins().load(
                    types::I64,
                    MemFlagsData::trusted(),
                    subject,
                    ENUM_PAYLOAD_OFFSET,
                );
                self.slot_to_value(slot, &ok_type)
            }

            other => Err(CodegenError::unsupported_at(
                format!(
                    "`?` needs an optional or a `Result`, not a `{}`",
                    other.display_name()
                ),
                span,
            )),
        }
    }

    /// `object?.field` — the field when `object` is present, null when it is not.
    pub(super) fn lower_optional_access(
        &mut self,
        object: &Expression,
        field: &str,
        span: &Span,
    ) -> CodegenResult<Value> {
        let object_ty = self.ty_of(object)?;
        // `null?.name` is null, whatever the field would have been.
        if matches!(object_ty, Type::Null) {
            self.lower_expr(object)?;
            return Ok(self.zero_of(Repr::Ref));
        }
        let inner = match &object_ty {
            Type::Optional(inner) => (**inner).clone(),
            // Chaining on a plain reference is allowed; it can still be null.
            other => other.clone(),
        };
        if optional_is_boxed(&inner) {
            return Err(CodegenError::unsupported_at(
                "`?.` needs something with fields on the left",
                span,
            ));
        }

        let subject = self.lower_expr_value(object, &object_ty)?;
        let (field_ty, offset, owner_layout) = {
            let (Type::Struct(name) | Type::Class(name)) = &inner else {
                return Err(CodegenError::unsupported_at(
                    format!("`{}` has no fields", inner.display_name()),
                    span,
                ));
            };
            let layout = self
                .l
                .layouts
                .structs
                .get(name)
                .ok_or_else(|| {
                    CodegenError::unsupported_at(format!("unknown type `{}`", name), span)
                })?
                .clone();
            let field_layout = layout.field(field).ok_or_else(|| {
                CodegenError::unsupported_at(format!("`{}` has no field `{}`", name, field), span)
            })?;
            (
                self.l.normalize(field_layout.ty.clone()),
                field_layout.offset,
                layout,
            )
        };

        let result_ty = Type::Optional(Box::new(field_ty.clone()));
        let clif = repr_of(&result_ty)?
            .clif(self.pointer_ty())
            .ok_or_else(|| CodegenError::internal("`?.` cannot produce a `void`"))?;
        let present = self.builder.create_block();
        let absent = self.builder.create_block();
        let merge = self.builder.create_block();
        self.builder.append_block_param(merge, clif);

        let is_null = self.builder.ins().icmp_imm_s(IntCC::Equal, subject, 0);
        self.builder.ins().brif(is_null, absent, &[], present, &[]);
        self.terminated = true;

        self.goto(present);
        if owner_layout.is_reactive && field != REACTIVE_ID_FIELD && self.reactive_hooks_available()
        {
            self.emit_reactive_hook(subject, &owner_layout, field, REACTIVE_TRACK_FN)?;
        }
        let value = self.load_at(subject, offset, &field_ty)?;
        let wrapped = self.wrap_optional(value, &field_ty, &field_ty, span)?;
        self.jump_to(merge, &[wrapped]);

        self.goto(absent);
        let null = self.zero_of(Repr::Ref);
        self.jump_to(merge, &[null]);

        self.goto(merge);
        Ok(self.builder.block_params(merge)[0])
    }
}

// ====================================================================== //
// Result                                                                  //
// ====================================================================== //

/// Discriminants of the built-in `Result`. `Ok` is 0 so a success test is a
/// comparison against zero.
pub(super) const RESULT_OK_TAG: i64 = 0;
pub(super) const RESULT_ERR_TAG: i64 = 1;

impl<'a, 'b, 'c> FuncGen<'a, 'b, 'c> {
    /// Lower `Result::Ok(x)` / `Result::Err(e)` when the expected type says what
    /// the payload is.
    ///
    /// Returns `Ok(None)` when the call is not a `Result` construction, so the
    /// caller can carry on with ordinary lowering.
    pub(super) fn lower_result_construction(
        &mut self,
        callee: &Expression,
        args: &[Argument],
        expected: &Type,
    ) -> CodegenResult<Option<Value>> {
        if !matches!(expected, Type::Result { .. }) {
            return Ok(None);
        }
        let variant = match &callee.kind {
            ExpressionKind::EnumVariant {
                enum_name,
                variant_name,
            } if enum_name == layout::RESULT_TYPE => variant_name,
            ExpressionKind::Path { segments } => match segments.as_slice() {
                [enum_name, variant_name] if enum_name == layout::RESULT_TYPE => variant_name,
                _ => return Ok(None),
            },
            _ => return Ok(None),
        };
        self.lower_result_variant(variant, args.first(), expected, &callee.span)
            .map(Some)
    }

    pub(super) fn lower_result_variant(
        &mut self,
        variant: &str,
        payload: Option<&Argument>,
        expected: &Type,
        span: &Span,
    ) -> CodegenResult<Value> {
        let Type::Result { ok_type, err_type } = expected else {
            return Err(CodegenError::unsupported_at(
                "a `Result` value needs a `Result<T, E>` context here",
                span,
            ));
        };
        let (tag, payload_ty) = match variant {
            "Ok" => (RESULT_OK_TAG, (**ok_type).clone()),
            "Err" => (RESULT_ERR_TAG, (**err_type).clone()),
            other => {
                return Err(CodegenError::unsupported_at(
                    format!("`Result` has no variant `{}`", other),
                    span,
                ))
            }
        };

        let object = self.alloc_object(ENUM_PAYLOAD_OFFSET + SLOT_SIZE, runtime::KIND_ENUM)?;
        let tag_value = self.builder.ins().iconst(types::I64, tag);
        self.builder
            .ins()
            .store(MemFlagsData::trusted(), tag_value, object, ENUM_TAG_OFFSET);
        if let Some(payload) = payload {
            let value = self.lower_expr_value(&payload.value, &payload_ty)?;
            let slot = self.value_to_slot(value, &payload_ty)?;
            self.builder
                .ins()
                .store(MemFlagsData::trusted(), slot, object, ENUM_PAYLOAD_OFFSET);
        }
        Ok(object)
    }
}

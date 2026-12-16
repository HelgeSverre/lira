//! Pattern matching and `Result` constructor patterns.

use super::*;

// ====================================================================== //
// Pattern matching                                                        //
// ====================================================================== //

impl<'a, 'b, 'c> FuncGen<'a, 'b, 'c> {
    /// Lower a `match` into a chain of tests.
    ///
    /// Each arm gets a "fail" block that the next arm starts from, so the arms
    /// are tried in source order. Enum arms compare the discriminant loaded from
    /// the object header; literal arms compare the value directly.
    pub(super) fn lower_match(
        &mut self,
        subject: &Expression,
        arms: &[MatchArm],
        result_ty: &Type,
        span: &Span,
    ) -> CodegenResult<Option<Value>> {
        let subject_ty = self.ty_of(subject)?;
        let subject_value = self.lower_expr_value(subject, &subject_ty)?;

        let merge = self.builder.create_block();
        let result_repr = repr_of(result_ty)?;
        let result_clif = result_repr.clif(self.pointer_ty());
        if let Some(clif) = result_clif {
            self.builder.append_block_param(merge, clif);
        }

        let mut merge_reached = false;
        for arm in arms {
            let fail = self.builder.create_block();
            self.push_scope();
            self.test_pattern_alternatives(&arm.pattern, subject_value, &subject_ty, fail)?;

            if let Some(guard) = &arm.guard {
                let body_block = self.builder.create_block();
                let ok = self.lower_condition(guard)?;
                self.builder.ins().brif(ok, body_block, &[], fail, &[]);
                self.terminated = true;
                self.goto(body_block);
            }

            let value = self.lower_expr_typed(&arm.body, result_ty)?;
            if !self.terminated {
                merge_reached = true;
                self.jump_expression_result(merge, value, result_ty, &arm.body.span)?;
            }
            self.pop_scope();
            self.goto(fail);
        }

        // Falling past the last arm means the checker's exhaustiveness analysis
        // was not able to prove coverage. Report it rather than continue with an
        // undefined value.
        let message = self.string_constant("no match arm matched")?;
        self.call_rt("lira_rt_abort", &[message])?;
        self.builder.ins().trap(unreachable_trap());
        self.terminated = true;

        self.goto(merge);
        if !merge_reached {
            // Every arm returned or broke out, so nothing falls through. The
            // block still needs a terminator for the builder to finalise.
            self.builder.ins().trap(unreachable_trap());
            self.terminated = true;
        }
        let _ = span;
        Ok(result_clif.map(|_| self.builder.block_params(merge)[0]))
    }

    /// Emit the tests for one pattern, branching to `fail` on any mismatch, and
    /// bind the pattern's variables into the current scope.
    ///
    /// On return the builder sits in a block reached only when the pattern
    /// matched.
    pub(super) fn test_pattern_alternatives(
        &mut self,
        pattern: &Pattern,
        subject: Value,
        subject_ty: &Type,
        fail: Block,
    ) -> CodegenResult<()> {
        let alternatives = expand_or_pattern(pattern)
            .map_err(|message| CodegenError::unsupported_at(message, &pattern.span))?;
        let Some(canonical) = alternatives.first() else {
            return Err(CodegenError::unsupported_at(
                "or-pattern has no alternatives",
                &pattern.span,
            ));
        };
        if alternatives.len() == 1 {
            return self.test_pattern(canonical, subject, subject_ty, fail);
        }

        let mut bindings = Vec::new();
        collect_pattern_binding_specs(canonical, self.l.sema, &mut bindings)?;
        let matched = self.builder.create_block();
        for (_, ty) in &bindings {
            let clif = repr_of(ty)?.clif(self.pointer_ty()).ok_or_else(|| {
                CodegenError::unsupported_at(
                    "an or-pattern cannot bind a void value",
                    &pattern.span,
                )
            })?;
            self.builder.append_block_param(matched, clif);
        }

        for alternative in alternatives {
            let next = self.builder.create_block();
            self.push_scope();
            self.test_pattern(&alternative, subject, subject_ty, next)?;
            let mut values = Vec::with_capacity(bindings.len());
            for (name, _) in &bindings {
                let binding = self.lookup(name).ok_or_else(|| {
                    CodegenError::internal(format!(
                        "validated or-pattern alternative did not bind `{name}`"
                    ))
                })?;
                values.push(self.load_binding(&binding));
            }
            self.jump_to(matched, &values);
            self.pop_scope();
            self.goto(next);
        }

        self.jump_to(fail, &[]);
        self.goto(matched);
        let values = self.builder.block_params(matched).to_vec();
        for ((name, ty), value) in bindings.into_iter().zip(values) {
            self.declare_local(&name, ty, Some(value))?;
        }
        Ok(())
    }

    pub(super) fn test_pattern(
        &mut self,
        pattern: &Pattern,
        subject: Value,
        subject_ty: &Type,
        fail: Block,
    ) -> CodegenResult<()> {
        match &pattern.kind {
            PatternKind::Wildcard => Ok(()),

            PatternKind::Variable(name) => {
                let subject = self.copy_value_boundary(subject, subject_ty)?;
                self.declare_local(name, subject_ty.clone(), Some(subject))?;
                Ok(())
            }

            PatternKind::Binding { name, pattern } => {
                let subject = self.copy_value_boundary(subject, subject_ty)?;
                self.declare_local(name, subject_ty.clone(), Some(subject))?;
                self.test_pattern(pattern, subject, subject_ty, fail)
            }

            PatternKind::Literal(expr) => {
                let matched = self.compare_with_literal(subject, subject_ty, expr)?;
                self.branch_on(matched, fail);
                Ok(())
            }

            PatternKind::Range {
                start,
                end,
                inclusive,
            } => {
                let PatternKind::Literal(start_expr) = &start.kind else {
                    return Err(CodegenError::unsupported_at(
                        "range patterns need literal bounds",
                        &pattern.span,
                    ));
                };
                let PatternKind::Literal(end_expr) = &end.kind else {
                    return Err(CodegenError::unsupported_at(
                        "range patterns need literal bounds",
                        &pattern.span,
                    ));
                };
                let low = self.lower_expr_value(start_expr, subject_ty)?;
                let high = self.lower_expr_value(end_expr, subject_ty)?;
                let unsigned = is_unsigned(subject_ty);
                let ge = self.builder.ins().icmp(
                    if unsigned {
                        IntCC::UnsignedGreaterThanOrEqual
                    } else {
                        IntCC::SignedGreaterThanOrEqual
                    },
                    subject,
                    low,
                );
                self.branch_on(ge, fail);
                let cc = match (*inclusive, unsigned) {
                    (true, false) => IntCC::SignedLessThanOrEqual,
                    (true, true) => IntCC::UnsignedLessThanOrEqual,
                    (false, false) => IntCC::SignedLessThan,
                    (false, true) => IntCC::UnsignedLessThan,
                };
                let le = self.builder.ins().icmp(cc, subject, high);
                self.branch_on(le, fail);
                Ok(())
            }

            PatternKind::Or(alternatives) => {
                // Match lowering expands nested ORs before testing. Retain a
                // binding-free fallback for defensive callers.
                if alternatives.iter().any(pattern_binds) {
                    return Err(CodegenError::internal(
                        "a binding or-pattern reached the unexpanded matcher",
                    ));
                }
                let matched = self.builder.create_block();
                for alternative in alternatives {
                    let next = self.builder.create_block();
                    self.test_pattern(alternative, subject, subject_ty, next)?;
                    self.jump_to(matched, &[]);
                    self.goto(next);
                }
                // Every alternative missed.
                self.jump_to(fail, &[]);
                self.goto(matched);
                Ok(())
            }

            PatternKind::Constructor { name, fields } => {
                // An enum is represented by a pointer, so `Enum?` uses null
                // for absence rather than an additional optional box.  A
                // constructor pattern is a presence test followed by the
                // normal tag/payload test; crucially, the null path goes to
                // the next arm before we dereference the enum header.
                if let Type::Optional(inner) = subject_ty {
                    let present = self.builder.create_block();
                    let is_null = self.builder.ins().icmp_imm_s(IntCC::Equal, subject, 0);
                    self.builder.ins().brif(is_null, fail, &[], present, &[]);
                    self.terminated = true;
                    self.goto(present);
                    self.test_constructor(name, fields, subject, inner, fail, &pattern.span)
                } else {
                    self.test_constructor(name, fields, subject, subject_ty, fail, &pattern.span)
                }
            }

            PatternKind::Struct {
                name,
                fields,
                rest: _,
            } => {
                // `let { x, y } = point` leaves the name empty: the type comes
                // from the subject rather than from the pattern.
                let type_name = if name.is_empty() {
                    match subject_ty {
                        Type::Struct(subject_name) | Type::Class(subject_name) => {
                            subject_name.as_str()
                        }
                        other => {
                            return Err(CodegenError::unsupported_at(
                                format!(
                                    "a struct pattern cannot match a `{}`",
                                    other.display_name()
                                ),
                                &pattern.span,
                            ))
                        }
                    }
                } else {
                    name.as_str()
                };
                let layout = self
                    .l
                    .layouts
                    .structs
                    .get(type_name)
                    .ok_or_else(|| {
                        CodegenError::unsupported_at(
                            format!("unknown struct `{}` in pattern", type_name),
                            &pattern.span,
                        )
                    })?
                    .clone();
                for (field_name, sub_pattern) in fields {
                    let field = layout.field(field_name).ok_or_else(|| {
                        CodegenError::unsupported_at(
                            format!("`{}` has no field `{}`", type_name, field_name),
                            &pattern.span,
                        )
                    })?;
                    let field_ty = self.l.normalize(field.ty.clone());
                    let offset = field.offset;
                    let value = self.load_at(subject, offset, &field_ty)?;
                    self.test_pattern(sub_pattern, value, &field_ty, fail)?;
                }
                Ok(())
            }

            PatternKind::Tuple(elements) => {
                let Type::Tuple(element_types) = subject_ty else {
                    return Err(CodegenError::unsupported_at(
                        format!(
                            "a tuple pattern cannot match a `{}`",
                            subject_ty.display_name()
                        ),
                        &pattern.span,
                    ));
                };
                if elements.len() != element_types.len() {
                    return Err(CodegenError::unsupported_at(
                        format!(
                            "this pattern binds {} element(s), but the tuple has {}",
                            elements.len(),
                            element_types.len()
                        ),
                        &pattern.span,
                    ));
                }
                for (index, (sub_pattern, element_ty)) in
                    elements.iter().zip(element_types.iter()).enumerate()
                {
                    let element_ty = self.l.normalize(element_ty.clone());
                    let position = self.builder.ins().iconst(types::I64, index as i64);
                    let slot = self.call_rt_value("lira_rt_array_get", &[subject, position])?;
                    let value = self.slot_to_value(slot, &element_ty)?;
                    self.test_pattern(sub_pattern, value, &element_ty, fail)?;
                }
                Ok(())
            }
        }
    }

    pub(super) fn test_constructor(
        &mut self,
        name: &str,
        fields: &[Pattern],
        subject: Value,
        subject_ty: &Type,
        fail: Block,
        span: &Span,
    ) -> CodegenResult<()> {
        // Patterns spell variants either fully (`Option::Some`) or bare
        // (`Some`); the enum comes from the subject's type either way.
        let variant_name = name.rsplit("::").next().unwrap_or(name);
        if let Type::Result { ok_type, err_type } = subject_ty {
            let (ok_type, err_type) = ((**ok_type).clone(), (**err_type).clone());
            return self.test_result_constructor(
                variant_name,
                fields,
                subject,
                (&ok_type, &err_type),
                fail,
                span,
            );
        }
        // An instantiated generic enum is named before its layout exists, so it
        // can arrive labelled as a struct; the layout settles which it is.
        let enum_name = match subject_ty {
            Type::Enum(name) => name.clone(),
            Type::Struct(name) if self.l.layouts.enums.contains_key(name) => name.clone(),
            other => {
                return Err(CodegenError::unsupported_at(
                    format!(
                        "`{}` is a variant pattern, but the subject is a `{}`",
                        name,
                        other.display_name()
                    ),
                    span,
                ))
            }
        };
        let enum_name = &enum_name;
        let layout = self
            .l
            .layouts
            .enums
            .get(enum_name)
            .ok_or_else(|| {
                CodegenError::unsupported_at(format!("unknown enum `{}`", enum_name), span)
            })?
            .clone();
        let variant = layout.variant(variant_name).ok_or_else(|| {
            CodegenError::unsupported_at(
                format!("`{}` has no variant `{}`", enum_name, variant_name),
                span,
            )
        })?;
        if !fields.is_empty() && fields.len() != variant.field_types.len() {
            return Err(CodegenError::unsupported_at(
                format!(
                    "`{}::{}` binds {} value(s)",
                    enum_name,
                    variant_name,
                    variant.field_types.len()
                ),
                span,
            ));
        }
        let tag = variant.tag;
        let field_types: Vec<Type> = variant
            .field_types
            .iter()
            .map(|ty| self.l.normalize(ty.clone()))
            .collect();

        let actual = self.builder.ins().load(
            types::I64,
            MemFlagsData::trusted(),
            subject,
            ENUM_TAG_OFFSET,
        );
        let matched = self.builder.ins().icmp_imm_s(IntCC::Equal, actual, tag);
        self.branch_on(matched, fail);

        for (index, (sub_pattern, ty)) in fields.iter().zip(field_types.iter()).enumerate() {
            let offset = ENUM_PAYLOAD_OFFSET + SLOT_SIZE * index as i32;
            let slot =
                self.builder
                    .ins()
                    .load(types::I64, MemFlagsData::trusted(), subject, offset);
            let value = self.slot_to_value(slot, ty)?;
            self.test_pattern(sub_pattern, value, ty, fail)?;
        }
        Ok(())
    }

    /// Bind a pattern that is guaranteed to match, as in `let (a, b) = pair`.
    ///
    /// The checker has already established that the shapes line up, so the
    /// mismatch path is unreachable; it still needs a block, and reporting the
    /// failure beats leaving the bindings undefined.
    pub(super) fn bind_irrefutable(
        &mut self,
        pattern: &Pattern,
        value: Value,
        ty: &Type,
    ) -> CodegenResult<()> {
        let fail = self.builder.create_block();
        self.test_pattern(pattern, value, ty, fail)?;
        let matched = self.builder.create_block();
        self.jump_to(matched, &[]);

        self.goto(fail);
        let message = self.string_constant("destructuring pattern did not match")?;
        self.call_rt("lira_rt_abort", &[message])?;
        self.builder.ins().trap(unreachable_trap());
        self.terminated = true;

        self.goto(matched);
        Ok(())
    }

    /// Continue in a fresh block when `condition` holds, jump to `fail` when it
    /// does not.
    pub(super) fn branch_on(&mut self, condition: Value, fail: Block) {
        let ok = self.builder.create_block();
        self.builder.ins().brif(condition, ok, &[], fail, &[]);
        self.terminated = true;
        self.goto(ok);
    }

    pub(super) fn compare_with_literal(
        &mut self,
        subject: Value,
        subject_ty: &Type,
        literal: &Expression,
    ) -> CodegenResult<Value> {
        if matches!(subject_ty, Type::Any) {
            let expected = self.lower_expr_value(literal, &Type::Any)?;
            let opcode = self
                .builder
                .ins()
                .iconst(types::I64, dynamic_binary_opcode(BinaryOp::Eq));
            return self.call_rt_value("lira_rt_any_compare", &[opcode, subject, expected]);
        }
        if matches!(subject_ty, Type::String) {
            let expected = self.lower_expr_value(literal, &Type::String)?;
            return self.call_rt_value("lira_rt_str_eq", &[subject, expected]);
        }
        let expected = self.lower_expr_value(literal, subject_ty)?;
        Ok(match repr_of(subject_ty)? {
            Repr::Float => self.builder.ins().fcmp(FloatCC::Equal, subject, expected),
            Repr::Void => return Err(CodegenError::internal("cannot match against `void`")),
            _ => self.builder.ins().icmp(IntCC::Equal, subject, expected),
        })
    }
}

impl<'a, 'b, 'c> FuncGen<'a, 'b, 'c> {
    /// Match `Result::Ok(x)` / `Result::Err(e)`, binding the payload at the type
    /// the `Result<T, E>` declares for that side.
    pub(super) fn test_result_constructor(
        &mut self,
        variant: &str,
        fields: &[Pattern],
        subject: Value,
        payloads: (&Type, &Type),
        fail: Block,
        span: &Span,
    ) -> CodegenResult<()> {
        let (ok_type, err_type) = payloads;
        let (tag, payload_ty) = match variant {
            "Ok" => (RESULT_OK_TAG, ok_type.clone()),
            "Err" => (RESULT_ERR_TAG, err_type.clone()),
            other => {
                return Err(CodegenError::unsupported_at(
                    format!("`Result` has no variant `{}`", other),
                    span,
                ))
            }
        };
        let actual = self.builder.ins().load(
            types::I64,
            MemFlagsData::trusted(),
            subject,
            ENUM_TAG_OFFSET,
        );
        let matched = self.builder.ins().icmp_imm_s(IntCC::Equal, actual, tag);
        self.branch_on(matched, fail);

        if let Some(sub_pattern) = fields.first() {
            let slot = self.builder.ins().load(
                types::I64,
                MemFlagsData::trusted(),
                subject,
                ENUM_PAYLOAD_OFFSET,
            );
            let value = self.slot_to_value(slot, &payload_ty)?;
            self.test_pattern(sub_pattern, value, &payload_ty, fail)?;
        }
        Ok(())
    }
}

/// Whether a pattern introduces any variable bindings.
pub(super) fn pattern_binds(pattern: &Pattern) -> bool {
    match &pattern.kind {
        PatternKind::Variable(_) | PatternKind::Binding { .. } => true,
        PatternKind::Wildcard | PatternKind::Literal(_) => false,
        PatternKind::Tuple(items) | PatternKind::Or(items) => items.iter().any(pattern_binds),
        PatternKind::Constructor { fields, .. } => fields.iter().any(pattern_binds),
        PatternKind::Struct { fields, .. } => {
            fields.iter().any(|(_, pattern)| pattern_binds(pattern))
        }
        PatternKind::Range { .. } => false,
    }
}

pub(super) fn collect_pattern_binding_specs(
    pattern: &Pattern,
    sema: &SemanticTables,
    bindings: &mut Vec<(String, Type)>,
) -> CodegenResult<()> {
    let binding_type = || {
        sema.pattern_types.get(&pattern.id).cloned().ok_or_else(|| {
            CodegenError::unsupported_at(
                "the checker did not record this pattern binding's type",
                &pattern.span,
            )
        })
    };
    match &pattern.kind {
        PatternKind::Variable(name) => bindings.push((name.clone(), binding_type()?)),
        PatternKind::Binding {
            name,
            pattern: inner,
        } => {
            bindings.push((name.clone(), binding_type()?));
            collect_pattern_binding_specs(inner, sema, bindings)?;
        }
        PatternKind::Tuple(items) | PatternKind::Or(items) => {
            for item in items {
                collect_pattern_binding_specs(item, sema, bindings)?;
            }
        }
        PatternKind::Constructor { fields, .. } => {
            for field in fields {
                collect_pattern_binding_specs(field, sema, bindings)?;
            }
        }
        PatternKind::Struct { fields, .. } => {
            for (_, field) in fields {
                collect_pattern_binding_specs(field, sema, bindings)?;
            }
        }
        PatternKind::Wildcard | PatternKind::Literal(_) | PatternKind::Range { .. } => {}
    }
    Ok(())
}

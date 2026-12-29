//! Structs, enums, classes, virtual dispatch, lvalues, and value copying.

use super::*;

/// Resolved storage location for a field access or write.
pub(super) struct FieldTarget {
    pub(super) base: Value,
    pub(super) offset: i32,
    pub(super) field_ty: Type,
    pub(super) layout: layout::StructLayout,
}

// ====================================================================== //
// Aggregates                                                              //
// ====================================================================== //

impl<'a, 'b, 'c> FuncGen<'a, 'b, 'c> {
    pub(super) fn alloc_object(&mut self, size: i32, kind: i64) -> CodegenResult<Value> {
        let size = self.builder.ins().iconst(types::I64, i64::from(size));
        let kind = self.builder.ins().iconst(types::I32, kind);
        self.call_rt_value("lira_rt_alloc", &[size, kind])
    }

    pub(super) fn lower_struct_literal(
        &mut self,
        name: &str,
        fields: &[(String, Expression)],
        span: &Span,
    ) -> CodegenResult<Value> {
        // `Box { value: 42 }` names no type arguments; they come from the
        // values the fields are given.
        let name = &self.instantiate_from_literal(name, fields, span)?;
        let layout = self
            .l
            .layouts
            .structs
            .get(name)
            .ok_or_else(|| {
                CodegenError::unsupported_at(format!("unknown struct `{}`", name), span)
            })?
            .clone();

        let object = self.alloc_object(layout.size, runtime::KIND_STRUCT)?;
        if layout.is_class {
            // Every instance points at its class's method table, which is what
            // makes an inherited method dispatch to the concrete override.
            let vtable = self.class_vtable(name)?;
            self.builder
                .ins()
                .store(MemFlagsData::trusted(), vtable, object, CLASS_VTABLE_OFFSET);
            if layout.is_reactive && self.reactive_hooks_available() {
                if let Some(id_field) = layout.field(REACTIVE_ID_FIELD) {
                    let id_offset = id_field.offset;
                    let reactive_id = self.emit_reactive_alloc_id()?;
                    self.store_at(object, id_offset, &Type::Int, reactive_id)?;
                }
            }
        }
        let mut initialised = HashSet::new();
        for (field_name, expr) in fields {
            let field = layout.field(field_name).ok_or_else(|| {
                CodegenError::unsupported_at(
                    format!("`{}` has no field `{}`", name, field_name),
                    &expr.span,
                )
            })?;
            let field_ty = self.l.normalize(field.ty.clone());
            let offset = field.offset;
            // A nested struct literal allocates a new object as part of this
            // expression, so an exact-type value-struct literal cannot alias
            // anything that existed before this field is stored. Avoid the
            // normal value-boundary copy for that one provably fresh case.
            // Identifiers, field reads, calls, and every other expression
            // retain the ordinary copy boundary below.
            let fresh_exact_value_struct = match &expr.kind {
                ExpressionKind::StructLiteral {
                    name: Some(literal_name),
                    ..
                } => {
                    let literal_ty = Type::Struct(literal_name.clone());
                    literal_ty == field_ty
                        && self
                            .l
                            .layouts
                            .structs
                            .get(literal_name)
                            .is_some_and(|literal_layout| !literal_layout.is_class)
                        && self.is_value_struct_type(&literal_ty)
                }
                _ => false,
            };
            let value = if fresh_exact_value_struct {
                self.lower_expr(expr)?.ok_or_else(|| {
                    CodegenError::unsupported_at(
                        "a fresh struct literal field needs a value",
                        &expr.span,
                    )
                })?
            } else {
                self.lower_expr_value(expr, &field_ty)?
            };
            self.store_at(object, offset, &field_ty, value)?;
            initialised.insert(field_name.clone());
        }
        // `lira_rt_alloc` zeroes, so an omitted field reads as 0/false/null
        // rather than as garbage; the checker is what rejects real omissions.
        Ok(object)
    }

    /// If `name` is a generic type, work out its arguments from the field values
    /// and instantiate it, returning the concrete name.
    pub(super) fn instantiate_from_literal(
        &mut self,
        name: &str,
        fields: &[(String, Expression)],
        span: &Span,
    ) -> CodegenResult<String> {
        let Some(template) = self.l.layouts.generics.get(name).cloned() else {
            return Ok(name.to_string());
        };
        let in_scope: HashSet<String> = template.type_params.iter().cloned().collect();
        let mut bindings = HashMap::new();
        for (field_name, declared) in &template.fields {
            let Some((_, value)) = fields.iter().find(|(given, _)| given == field_name) else {
                continue;
            };
            let resolve = |name: &str| self.binding_type(name);
            unify_declared_expression(self.l, &resolve, declared, value, &in_scope, &mut bindings)
                .ok_or_else(|| {
                    CodegenError::unsupported_at(
                        format!("cannot infer the type of field `{}`", field_name),
                        span,
                    )
                })?;
        }
        let args: Option<Vec<Type>> = template
            .type_params
            .iter()
            .map(|param| bindings.get(param).cloned())
            .collect();
        let args = args.ok_or_else(|| {
            CodegenError::unsupported_at(
                format!(
                    "cannot work out the type arguments for `{}` from these fields",
                    name
                ),
                span,
            )
        })?;
        let ty = self.l.instantiate_type(name, &args, span)?;
        match ty {
            Type::Struct(mangled) | Type::Enum(mangled) | Type::Class(mangled) => Ok(mangled),
            other => Err(CodegenError::internal(format!(
                "instantiating `{}` gave a `{}`",
                name,
                other.display_name()
            ))),
        }
    }

    /// Read an aggregate expression for lvalue traversal without crossing a
    /// semantic value boundary. This is deliberately separate from
    /// `lower_expr_value`: a write such as `tuple[0].field = value` must load
    /// the original tuple slot, while an ordinary rvalue extraction still
    /// copies the tuple and nested value structs.
    pub(super) fn lower_lvalue_value(&mut self, expr: &Expression) -> CodegenResult<Value> {
        match &expr.kind {
            ExpressionKind::Identifier(name) => {
                let binding = self.lookup(name).ok_or_else(|| {
                    CodegenError::unsupported_at(format!("unknown name `{name}`"), &expr.span)
                })?;
                Ok(self.load_binding(&binding))
            }
            ExpressionKind::FieldAccess { object, field } => {
                let object_ty = self.ty_of(object)?;
                if matches!(object_ty, Type::Any) {
                    let object = self.lower_lvalue_value(object)?;
                    let key = self.string_constant(field)?;
                    let key = self.call_rt_value("lira_rt_any_box_string", &[key])?;
                    return self.call_rt_value("lira_rt_any_index", &[object, key]);
                }
                let (Type::Struct(name) | Type::Class(name)) = object_ty else {
                    return Err(CodegenError::unsupported_at(
                        format!(
                            "cannot read field `{field}` from a `{}`",
                            object_ty.display_name()
                        ),
                        &expr.span,
                    ));
                };
                let base = self.lower_lvalue_value(object)?;
                let layout = self.l.layouts.structs.get(&name).ok_or_else(|| {
                    CodegenError::unsupported_at(format!("unknown type `{name}`"), &expr.span)
                })?;
                let field_layout = layout.field(field).ok_or_else(|| {
                    CodegenError::unsupported_at(
                        format!("`{name}` has no field `{field}`"),
                        &expr.span,
                    )
                })?;
                let field_ty = self.l.normalize(field_layout.ty.clone());
                self.load_at(base, field_layout.offset, &field_ty)
            }
            ExpressionKind::Index { object, index } => {
                let object_ty = self.ty_of(object)?;
                match object_ty {
                    Type::Any => {
                        let object = self.lower_lvalue_value(object)?;
                        let key = self.lower_expr_value(index, &Type::Any)?;
                        self.call_rt_value("lira_rt_any_index", &[object, key])
                    }
                    Type::Array(element_ty) => {
                        let array = self.lower_lvalue_value(object)?;
                        let index = self.lower_expr_value(index, &Type::Int)?;
                        let slot = self.call_rt_value("lira_rt_array_get", &[array, index])?;
                        self.slot_to_value(slot, &element_ty)
                    }
                    Type::Map(_, value_ty) => {
                        let map = self.lower_lvalue_value(object)?;
                        let key = self.lower_expr_value(index, &Type::String)?;
                        let slot = self.call_rt_value("lira_rt_map_get", &[map, key])?;
                        self.slot_to_value(slot, &value_ty)
                    }
                    Type::Tuple(element_types) => {
                        let ExpressionKind::IntLiteral(position) = index.kind else {
                            return Err(CodegenError::unsupported_at(
                                "a tuple can only be indexed by a literal position",
                                &expr.span,
                            ));
                        };
                        let element_ty = element_types.get(position as usize).ok_or_else(|| {
                            CodegenError::unsupported_at(
                                format!("this tuple has no position {position}"),
                                &expr.span,
                            )
                        })?;
                        let tuple = self.lower_lvalue_value(object)?;
                        let position = self.builder.ins().iconst(types::I64, position);
                        let slot = self.call_rt_value("lira_rt_array_get", &[tuple, position])?;
                        self.slot_to_value(slot, element_ty)
                    }
                    other => Err(CodegenError::unsupported_at(
                        format!("cannot index a value of type `{}`", other.display_name()),
                        &expr.span,
                    )),
                }
            }
            _ => self.lower_expr(expr)?.ok_or_else(|| {
                CodegenError::unsupported_at("an lvalue receiver needs a value", &expr.span)
            }),
        }
    }

    /// Resolve `object.field` to a base pointer, byte offset, field type, and
    /// owner `StructLayout` so `@reactive` reads and writes can locate
    /// `__reactive_id` without re-evaluating `object`.
    pub(super) fn field_address_with_layout(
        &mut self,
        object: &Expression,
        field: &str,
        span: &Span,
    ) -> CodegenResult<FieldTarget> {
        let object_ty = self.ty_of(object)?;
        let (Type::Struct(name) | Type::Class(name)) = object_ty.clone() else {
            return Err(CodegenError::unsupported_at(
                format!(
                    "cannot read field `{}` from a `{}`",
                    field,
                    object_ty.display_name()
                ),
                span,
            ));
        };
        // Lower the receiver before consulting its layout. A generic function
        // call can return `Box$T` whose concrete layout is created by
        // `instantiate_fn`; looking up the field first would report an
        // unknown type even though the call is fully inferable.
        // This is address computation, not a value boundary. In particular,
        // `outer.inner.x = ...` must follow the original `inner` pointer;
        // cloning `outer.inner` here would detach the write from `outer`.
        let base = self.lower_lvalue_value(object)?;
        let layout = self
            .l
            .layouts
            .structs
            .get(&name)
            .ok_or_else(|| CodegenError::unsupported_at(format!("unknown type `{}`", name), span))?
            .clone();
        let field_layout = layout.field(field).ok_or_else(|| {
            CodegenError::unsupported_at(format!("`{}` has no field `{}`", name, field), span)
        })?;
        let offset = field_layout.offset;
        let field_ty = self.l.normalize(field_layout.ty.clone());
        Ok(FieldTarget {
            base,
            offset,
            field_ty,
            layout,
        })
    }

    pub(super) fn reactive_hooks_available(&self) -> bool {
        self.l.funcs.contains_key(REACTIVE_ALLOC_FN)
            && self.l.funcs.contains_key(REACTIVE_TRACK_FN)
            && self.l.funcs.contains_key(REACTIVE_NOTIFY_FN)
    }

    pub(super) fn emit_reactive_alloc_id(&mut self) -> CodegenResult<Value> {
        let func_id = self
            .l
            .funcs
            .get(REACTIVE_ALLOC_FN)
            .ok_or_else(|| CodegenError::internal("missing reactive alloc hook"))?
            .func_id;
        let callee = self.func_ref_by_id(func_id);
        let call = self.builder.ins().call(callee, &[]);
        Ok(self.builder.inst_results(call)[0])
    }

    pub(super) fn emit_reactive_hook(
        &mut self,
        base: Value,
        layout: &layout::StructLayout,
        field: &str,
        hook_name: &str,
    ) -> CodegenResult<()> {
        let Some(id_field) = layout.field(REACTIVE_ID_FIELD) else {
            return Ok(());
        };
        let func_id = self
            .l
            .funcs
            .get(hook_name)
            .ok_or_else(|| CodegenError::internal(format!("missing reactive hook `{hook_name}`")))?
            .func_id;
        let reactive_id = self.load_at(base, id_field.offset, &Type::Int)?;
        let field_str = self.string_constant(field)?;
        let callee = self.func_ref_by_id(func_id);
        self.builder.ins().call(callee, &[reactive_id, field_str]);
        Ok(())
    }

    /// Emit an `i8` boolean (`1` if `old != new`, `0` if unchanged) matching
    /// the bytecode VM's `Opcode::Ne` semantics so reactive change detection
    /// behaves identically across both backends.
    pub(super) fn emit_reactive_value_changed(
        &mut self,
        old: Value,
        new: Value,
        ty: &Type,
    ) -> CodegenResult<Value> {
        let ty = self.l.normalize(ty.clone());
        match &ty {
            Type::String => {
                let eq = self.call_rt_value("lira_rt_str_eq", &[old, new])?;
                Ok(self.builder.ins().icmp_imm_s(IntCC::Equal, eq, 0))
            }
            Type::Any => {
                let op = self
                    .builder
                    .ins()
                    .iconst(types::I64, dynamic_binary_opcode(BinaryOp::Ne));
                self.call_rt_value("lira_rt_any_compare", &[op, old, new])
            }
            Type::Null | Type::Void => Ok(self.builder.ins().iconst(types::I8, 0)),
            Type::Optional(inner) => {
                let inner = self.l.normalize((**inner).clone());
                let old_is_null = self.builder.ins().icmp_imm_s(IntCC::Equal, old, 0);
                let new_is_null = self.builder.ins().icmp_imm_s(IntCC::Equal, new, 0);
                let both_null = self.builder.ins().band(old_is_null, new_is_null);
                let either_null = self.builder.ins().bor(old_is_null, new_is_null);

                let merge = self.builder.create_block();
                self.builder.append_block_param(merge, types::I8);
                let check_one_null = self.builder.create_block();
                let both_present = self.builder.create_block();

                let zero = self.builder.ins().iconst(types::I8, 0);
                self.builder
                    .ins()
                    .brif(both_null, merge, &[zero.into()], check_one_null, &[]);
                self.terminated = true;

                self.goto(check_one_null);
                let one = self.builder.ins().iconst(types::I8, 1);
                self.builder
                    .ins()
                    .brif(either_null, merge, &[one.into()], both_present, &[]);
                self.terminated = true;

                self.goto(both_present);
                let (old_inner, new_inner) = if optional_is_boxed(&inner) {
                    let old_slot = self.builder.ins().load(
                        types::I64,
                        MemFlagsData::trusted(),
                        old,
                        OPTIONAL_SLOT_OFFSET,
                    );
                    let new_slot = self.builder.ins().load(
                        types::I64,
                        MemFlagsData::trusted(),
                        new,
                        OPTIONAL_SLOT_OFFSET,
                    );
                    (
                        self.slot_to_value(old_slot, &inner)?,
                        self.slot_to_value(new_slot, &inner)?,
                    )
                } else {
                    (old, new)
                };
                let inner_changed =
                    self.emit_reactive_value_changed(old_inner, new_inner, &inner)?;
                self.jump_to(merge, &[inner_changed]);

                self.goto(merge);
                Ok(self.builder.block_params(merge)[0])
            }
            _ => {
                let repr = repr_of(&ty)?;
                if matches!(repr, Repr::Ref) && vm_reference_equality_is_always_false(&ty) {
                    return Ok(self.builder.ins().iconst(types::I8, 1));
                }
                Ok(match repr {
                    Repr::Float => self.builder.ins().fcmp(FloatCC::NotEqual, old, new),
                    Repr::Int | Repr::Bool | Repr::Ref => {
                        self.builder.ins().icmp(IntCC::NotEqual, old, new)
                    }
                    Repr::Void => self.builder.ins().iconst(types::I8, 0),
                })
            }
        }
    }

    /// Store `value` into `target`, applying the value-struct snapshot boundary
    /// when needed, and notify reactive subscribers if `target.layout` is
    /// reactive and the value changed.
    pub(super) fn store_field_with_reactive_notify(
        &mut self,
        target: &FieldTarget,
        field: &str,
        old_for_notify: Option<Value>,
        value: Value,
    ) -> CodegenResult<()> {
        let FieldTarget {
            base,
            offset,
            field_ty,
            layout,
        } = target;
        let base = *base;
        let offset = *offset;
        // Assignment lowering normally coerces the RHS before it reaches this
        // method. Re-apply the semantic boundary here as well: a recursive
        // field can be recorded as dynamic by the checker, but its resolved
        // layout still requires a snapshot when stored in a value-struct field.
        let value = match field_ty {
            Type::Struct(name) | Type::Class(name)
                if self
                    .l
                    .layouts
                    .structs
                    .get(name)
                    .is_some_and(|layout| !layout.is_class) =>
            {
                let helper_id = self.l.ensure_copy_helper(name)?;
                let copy_ctx = self.call_rt_value("lira_rt_copy_ctx_new", &[])?;
                let helper = self.func_ref_by_id(helper_id);
                let call = self.builder.ins().call(helper, &[value, copy_ctx]);
                let copied = self.builder.inst_results(call)[0];
                self.call_rt("lira_rt_copy_ctx_free", &[copy_ctx])?;
                copied
            }
            Type::Optional(inner) => match inner.as_ref() {
                Type::Struct(name) | Type::Class(name)
                    if self
                        .l
                        .layouts
                        .structs
                        .get(name)
                        .is_some_and(|layout| !layout.is_class) =>
                {
                    let helper_id = self.l.ensure_copy_helper(name)?;
                    let copy_ctx = self.call_rt_value("lira_rt_copy_ctx_new", &[])?;
                    let helper = self.func_ref_by_id(helper_id);
                    let call = self.builder.ins().call(helper, &[value, copy_ctx]);
                    let copied = self.builder.inst_results(call)[0];
                    self.call_rt("lira_rt_copy_ctx_free", &[copy_ctx])?;
                    copied
                }
                _ => value,
            },
            _ => value,
        };

        let should_notify =
            layout.is_reactive && field != REACTIVE_ID_FIELD && self.reactive_hooks_available();
        let old = if should_notify {
            Some(match old_for_notify {
                Some(old) => old,
                None => self.load_at(base, offset, field_ty)?,
            })
        } else {
            None
        };

        self.store_at(base, offset, field_ty, value)?;

        if let Some(old) = old {
            let changed = self.emit_reactive_value_changed(old, value, field_ty)?;
            let notify_block = self.builder.create_block();
            let done_block = self.builder.create_block();
            self.builder
                .ins()
                .brif(changed, notify_block, &[], done_block, &[]);
            self.terminated = true;

            self.goto(notify_block);
            self.emit_reactive_hook(base, layout, field, REACTIVE_NOTIFY_FN)?;
            self.jump_to(done_block, &[]);

            self.goto(done_block);
        }
        Ok(())
    }

    pub(super) fn lower_enum_construction(
        &mut self,
        enum_name: &str,
        variant_name: &str,
        args: &[Argument],
        span: &Span,
    ) -> CodegenResult<Value> {
        self.lower_enum_construction_expected(enum_name, variant_name, args, None, span)
    }

    pub(super) fn lower_expected_enum_construction(
        &mut self,
        enum_name: &str,
        variant_name: &str,
        args: &[Argument],
        expected: &Type,
        span: &Span,
    ) -> CodegenResult<Option<Value>> {
        let Some(expected_name) = (match expected {
            Type::Enum(name) | Type::Struct(name) if self.l.layouts.enums.contains_key(name) => {
                Some(name.as_str())
            }
            _ => None,
        }) else {
            return Ok(None);
        };
        let Some(template_name) = self.l.generic_template_name(expected_name) else {
            return Ok(None);
        };
        if template_name != enum_name {
            return Ok(None);
        }
        self.lower_enum_construction_expected(
            enum_name,
            variant_name,
            args,
            Some(expected_name),
            span,
        )
        .map(Some)
    }

    pub(super) fn lower_enum_construction_expected(
        &mut self,
        enum_name: &str,
        variant_name: &str,
        args: &[Argument],
        expected: Option<&str>,
        span: &Span,
    ) -> CodegenResult<Value> {
        // `Opt::Some(42)` names no type arguments; the payload supplies them.
        let enum_name = match expected {
            Some(name) => name.to_string(),
            None => self.instantiate_enum_from_args(enum_name, variant_name, args, span)?,
        };
        let layout = self
            .l
            .layouts
            .enums
            .get(&enum_name)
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
        if args.len() != variant.field_types.len() {
            return Err(CodegenError::unsupported_at(
                format!(
                    "`{}::{}` takes {} value(s)",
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

        let object = self.alloc_object(layout.size, runtime::KIND_ENUM)?;
        let tag_value = self.builder.ins().iconst(types::I64, tag);
        self.builder
            .ins()
            .store(MemFlagsData::trusted(), tag_value, object, ENUM_TAG_OFFSET);
        for (index, (arg, ty)) in args.iter().zip(field_types.iter()).enumerate() {
            let value = self.lower_expr_value(&arg.value, ty)?;
            let slot = self.value_to_slot(value, ty)?;
            let offset = ENUM_PAYLOAD_OFFSET + SLOT_SIZE * index as i32;
            self.builder
                .ins()
                .store(MemFlagsData::trusted(), slot, object, offset);
        }
        Ok(object)
    }

    /// Instantiate a generic enum from the payload a variant was given.
    ///
    /// A payload-free variant such as `Opt::None` cannot say what `T` is on its
    /// own; the type it is assigned to has to, which is why the expected type is
    /// pushed down to enum construction.
    pub(super) fn instantiate_enum_from_args(
        &mut self,
        enum_name: &str,
        variant_name: &str,
        args: &[Argument],
        span: &Span,
    ) -> CodegenResult<String> {
        let Some(template) = self.l.layouts.generics.get(enum_name).cloned() else {
            return Ok(enum_name.to_string());
        };
        let in_scope: HashSet<String> = template.type_params.iter().cloned().collect();
        let mut bindings = HashMap::new();
        if let Some((_, payloads)) = template
            .variants
            .iter()
            .find(|(name, _)| name == variant_name)
        {
            for (declared, arg) in payloads.iter().zip(args) {
                let resolve = |name: &str| self.binding_type(name);
                unify_declared_expression(
                    self.l,
                    &resolve,
                    declared,
                    &arg.value,
                    &in_scope,
                    &mut bindings,
                )
                .ok_or_else(|| {
                    CodegenError::unsupported_at("cannot infer a generic enum payload type", span)
                })?;
            }
        }
        let arguments: Vec<Type> = template
            .type_params
            .iter()
            .map(|param| {
                bindings
                    .get(param)
                    .cloned()
                    // A variant that carries nothing of this parameter leaves it
                    // free; an integer slot is as good as any and never read.
                    .unwrap_or(Type::Int)
            })
            .collect();
        let ty = self.l.instantiate_type(enum_name, &arguments, span)?;
        match ty {
            Type::Struct(mangled) | Type::Enum(mangled) | Type::Class(mangled) => Ok(mangled),
            other => Err(CodegenError::internal(format!(
                "instantiating `{}` gave a `{}`",
                enum_name,
                other.display_name()
            ))),
        }
    }

    pub(super) fn lower_path(&mut self, segments: &[String], span: &Span) -> CodegenResult<Value> {
        let [type_name, member] = segments else {
            return Err(CodegenError::unsupported_at(
                "only `Type::member` paths are lowered by the native backend",
                span,
            ));
        };
        if self.l.layouts.enums.contains_key(type_name) {
            return self.lower_enum_construction(type_name, member, &[], span);
        }
        Err(CodegenError::unsupported_at(
            format!(
                "`{}::{}` is not a value the native backend can produce",
                type_name, member
            ),
            span,
        ))
    }

    // ------------------------------------------------------------------ //
    // Assignment                                                          //
    // ------------------------------------------------------------------ //

    pub(super) fn assign_to(
        &mut self,
        target: &Expression,
        value: Value,
        span: &Span,
    ) -> CodegenResult<()> {
        match &target.kind {
            ExpressionKind::Identifier(name) => {
                let binding = self.lookup(name).ok_or_else(|| {
                    CodegenError::unsupported_at(format!("unknown name `{}`", name), span)
                })?;
                match binding {
                    Binding::Local { var, .. } => {
                        self.builder.def_var(var, value);
                        Ok(())
                    }
                    Binding::Global(global) => self.store_global(&global, value),
                }
            }
            ExpressionKind::FieldAccess { object, field } => {
                if matches!(self.ty_of(object)?, Type::Any) {
                    // This is address/lvalue traversal. Do not apply the
                    // Any semantic-copy boundary to the receiver or the
                    // assignment would mutate a detached struct snapshot.
                    let object = self.lower_lvalue_value(object)?;
                    let key = self.string_constant(field)?;
                    let key = self.call_rt_value("lira_rt_any_box_string", &[key])?;
                    self.call_rt("lira_rt_any_set", &[object, key, value])?;
                    return Ok(());
                }
                let target = self.field_address_with_layout(object, field, span)?;
                self.store_field_with_reactive_notify(&target, field, None, value)
            }
            ExpressionKind::Index { object, index } => {
                let object_ty = self.ty_of(object)?;
                match object_ty.clone() {
                    Type::Any => {
                        // Preserve the original aggregate for a write; the
                        // value boundary belongs to the RHS, not traversal.
                        let object = self.lower_lvalue_value(object)?;
                        let key = self.lower_expr_value(index, &Type::Any)?;
                        self.call_rt("lira_rt_any_set", &[object, key, value])?;
                        Ok(())
                    }
                    Type::Array(element_ty) => {
                        let array = self.lower_lvalue_value(object)?;
                        let index = self.lower_expr_value(index, &Type::Int)?;
                        let slot = self.value_to_slot(value, &element_ty)?;
                        self.call_rt("lira_rt_array_set", &[array, index, slot])?;
                        Ok(())
                    }
                    Type::Map(_, value_ty) => {
                        let value_ty = self.l.normalize(*value_ty);
                        let map = self.lower_lvalue_value(object)?;
                        let key = self.lower_expr_value(index, &Type::String)?;
                        let slot = self.value_to_slot(value, &value_ty)?;
                        self.call_rt("lira_rt_map_set", &[map, key, slot])?;
                        Ok(())
                    }
                    other => Err(CodegenError::unsupported_at(
                        format!(
                            "cannot assign through an index into a `{}`",
                            other.display_name()
                        ),
                        span,
                    )),
                }
            }
            _ => Err(CodegenError::unsupported_at(
                "this is not something the native backend can assign to",
                span,
            )),
        }
    }
}

// ====================================================================== //
// Enum reflection                                                         //
// ====================================================================== //

impl<'a, 'b, 'c> FuncGen<'a, 'b, 'c> {
    /// Lower `value.__enum` and `value.__variant`.
    ///
    /// The bytecode VM stores these as ordinary string fields on the object.
    /// Native enums carry only a discriminant, so `__enum` folds to a constant
    /// and `__variant` becomes a comparison chain over the tag — the strings
    /// themselves live in read-only data, shared across every use.
    ///
    /// Returns `Ok(None)` when this is not an enum reflection access, so the
    /// caller can fall through to ordinary field lowering.
    pub(super) fn lower_enum_reflection(
        &mut self,
        object: &Expression,
        field: &str,
    ) -> CodegenResult<Option<Value>> {
        if field != "__enum" && field != "__variant" {
            return Ok(None);
        }
        let Ok(Type::Enum(enum_name)) = self.ty_of(object) else {
            return Ok(None);
        };
        if field == "__enum" {
            return self.string_constant(&enum_name).map(Some);
        }

        let layout = self
            .l
            .layouts
            .enums
            .get(&enum_name)
            .ok_or_else(|| {
                CodegenError::unsupported_at(format!("unknown enum `{}`", enum_name), &object.span)
            })?
            .clone();
        let subject = self.lower_expr_value(object, &Type::Enum(enum_name))?;
        let tag = self.builder.ins().load(
            types::I64,
            MemFlagsData::trusted(),
            subject,
            ENUM_TAG_OFFSET,
        );

        let ptr = self.pointer_ty();
        let merge = self.builder.create_block();
        self.builder.append_block_param(merge, ptr);
        for variant in &layout.variants {
            let name = self.string_constant(&variant.name)?;
            let matches = self
                .builder
                .ins()
                .icmp_imm_s(IntCC::Equal, tag, variant.tag);
            let next = self.builder.create_block();
            self.builder
                .ins()
                .brif(matches, merge, &[name.into()], next, &[]);
            self.terminated = true;
            self.goto(next);
        }
        // Unreachable for a well-formed value, but the block still needs an edge.
        let unknown = self.string_constant("<unknown>")?;
        self.jump_to(merge, &[unknown]);

        self.goto(merge);
        Ok(Some(self.builder.block_params(merge)[0]))
    }
}

impl<'a> Lowerer<'a> {
    /// Emit one memoizing copy helper. The source layout is known to the
    /// compiler, while the runtime context only stores the source/destination
    /// mapping needed to close cycles. Reference-typed fields are copied as
    /// pointers; only non-class struct fields call another helper.
    pub(super) fn lower_copy_helper(&mut self, name: &str) -> CodegenResult<()> {
        let layout = self
            .layouts
            .structs
            .get(name)
            .cloned()
            .ok_or_else(|| CodegenError::internal(format!("missing copy layout `{name}`")))?;
        if layout.is_class {
            return Err(CodegenError::internal(format!(
                "class layout `{name}` cannot have a value-copy helper"
            )));
        }
        let func_id = self.copy_helpers.get(name).copied().ok_or_else(|| {
            CodegenError::internal(format!("copy helper `{name}` was not declared"))
        })?;
        let mut sig = Signature::new(self.call_conv);
        sig.params.push(AbiParam::new(self.pointer_ty));
        sig.params.push(AbiParam::new(self.pointer_ty));
        sig.returns.push(AbiParam::new(self.pointer_ty));

        let frontend_config = self.module.target_config();
        let mut ctx = self.module.make_context();
        ctx.func.signature = sig;
        let mut builder_ctx = FunctionBuilderContext::new();
        {
            let mut builder = FunctionBuilder::new(&mut ctx.func, &mut builder_ctx);
            let entry = builder.create_block();
            builder.append_block_params_for_function_params(entry);
            builder.switch_to_block(entry);
            let source = builder.block_params(entry)[0];
            let copy_ctx = builder.block_params(entry)[1];
            let mut gen = FuncGen::new(self, builder, Type::Struct(name.to_string()));

            let null_block = gen.builder.create_block();
            let lookup_block = gen.builder.create_block();
            let found_block = gen.builder.create_block();
            let allocate_block = gen.builder.create_block();
            let merge = gen.builder.create_block();
            gen.builder.append_block_param(merge, gen.pointer_ty());

            let is_null = gen.builder.ins().icmp_imm_s(IntCC::Equal, source, 0);
            gen.builder
                .ins()
                .brif(is_null, null_block, &[], lookup_block, &[]);
            gen.terminated = true;

            gen.goto(null_block);
            let pointer_ty = gen.pointer_ty();
            let null_value = gen.builder.ins().iconst(pointer_ty, 0);
            gen.jump_to(merge, &[null_value]);

            gen.goto(lookup_block);
            let existing = gen.call_rt_value("lira_rt_copy_ctx_lookup", &[copy_ctx, source])?;
            let has_existing = gen.builder.ins().icmp_imm_s(IntCC::NotEqual, existing, 0);
            gen.builder
                .ins()
                .brif(has_existing, found_block, &[], allocate_block, &[]);
            gen.terminated = true;

            gen.goto(found_block);
            gen.jump_to(merge, &[existing]);

            gen.goto(allocate_block);
            let copy = gen.alloc_object(layout.size, runtime::KIND_STRUCT)?;
            // Publish before descending, so a self-edge or mutually recursive
            // edge resolves to this object rather than allocating forever.
            gen.call_rt("lira_rt_copy_ctx_insert", &[copy_ctx, source, copy])?;
            for field in &layout.fields {
                let field_ty = gen.l.normalize(field.ty.clone());
                let field_value = gen.load_at(source, field.offset, &field_ty)?;
                let field_value =
                    gen.copy_value_for_type_with_context(field_value, &field_ty, copy_ctx)?;
                gen.store_at(copy, field.offset, &field_ty, field_value)?;
            }
            gen.jump_to(merge, &[copy]);

            gen.goto(merge);
            let result = gen.builder.block_params(merge)[0];
            gen.builder.ins().return_(&[result]);
            gen.builder.seal_all_blocks();
            gen.builder.finalize(frontend_config);
        }

        self.module
            .define_function(func_id, &mut ctx)
            .map_err(|e| CodegenError::internal(format!("{name} copy helper: {e}")))?;
        self.module.clear_context(&mut ctx);
        Ok(())
    }
}

impl<'a, 'b, 'c> FuncGen<'a, 'b, 'c> {
    /// Structs are value types in Lira, while classes and all other heap
    /// aggregates are references. The native ABI represents both with a
    /// pointer, so value boundaries call one reusable, layout-specific helper.
    pub(super) fn copy_value_for_type(&mut self, value: Value, ty: &Type) -> CodegenResult<Value> {
        let copy_ctx = self.call_rt_value("lira_rt_copy_ctx_new", &[])?;
        let result = self.copy_value_for_type_with_context(value, ty, copy_ctx)?;
        self.call_rt("lira_rt_copy_ctx_free", &[copy_ctx])?;
        Ok(result)
    }

    /// Copy a value while sharing the memoizing context with the enclosing
    /// aggregate copy. Tuples are arrays at run time, but they are immutable
    /// value aggregates: allocate a fresh array and recursively copy only
    /// value-semantic elements. Arrays, maps, channels, classes, and other
    /// reference-semantic values remain pointers in their tuple slots.
    pub(super) fn copy_value_for_type_with_context(
        &mut self,
        value: Value,
        ty: &Type,
        copy_ctx: Value,
    ) -> CodegenResult<Value> {
        let ty = self.l.normalize(ty.clone());
        match ty {
            Type::Tuple(element_types) => self.copy_tuple_for_type(value, &element_types, copy_ctx),
            Type::Any => self.copy_any_boundary(value),
            Type::Optional(inner) => {
                if self.is_copyable_value_type(&inner) {
                    self.copy_value_for_type_with_context(value, &inner, copy_ctx)
                } else {
                    Ok(value)
                }
            }
            Type::Struct(name) | Type::Class(name) => {
                let Some(layout) = self.l.layouts.structs.get(&name) else {
                    return Ok(value);
                };
                if layout.is_class {
                    return Ok(value);
                }
                let helper_id = self.l.ensure_copy_helper(&name)?;
                let helper = self.func_ref_by_id(helper_id);
                let call = self.builder.ins().call(helper, &[value, copy_ctx]);
                Ok(self.builder.inst_results(call)[0])
            }
            _ => Ok(value),
        }
    }

    /// Copy one tuple through the same context used by nested value structs.
    /// The null path matters for optional tuples and mirrors the null guard in
    /// generated struct copy helpers. Publishing the destination before
    /// descending makes recursive struct -> tuple -> struct edges terminate
    /// without imposing a fixed recursion depth.
    pub(super) fn copy_tuple_for_type(
        &mut self,
        source: Value,
        element_types: &[Type],
        copy_ctx: Value,
    ) -> CodegenResult<Value> {
        let null_block = self.builder.create_block();
        let lookup_block = self.builder.create_block();
        let found_block = self.builder.create_block();
        let allocate_block = self.builder.create_block();
        let merge = self.builder.create_block();
        self.builder.append_block_param(merge, self.pointer_ty());

        let is_null = self.builder.ins().icmp_imm_s(IntCC::Equal, source, 0);
        self.builder
            .ins()
            .brif(is_null, null_block, &[], lookup_block, &[]);
        self.terminated = true;

        self.goto(null_block);
        let pointer_ty = self.pointer_ty();
        let null_value = self.builder.ins().iconst(pointer_ty, 0);
        self.jump_to(merge, &[null_value]);

        self.goto(lookup_block);
        let existing = self.call_rt_value("lira_rt_copy_ctx_lookup", &[copy_ctx, source])?;
        let has_existing = self.builder.ins().icmp_imm_s(IntCC::NotEqual, existing, 0);
        self.builder
            .ins()
            .brif(has_existing, found_block, &[], allocate_block, &[]);
        self.terminated = true;

        self.goto(found_block);
        self.jump_to(merge, &[existing]);

        self.goto(allocate_block);
        let element_count = self
            .builder
            .ins()
            .iconst(types::I64, element_types.len() as i64);
        let copy = self.call_rt_value("lira_rt_array_new", &[element_count])?;
        self.call_rt("lira_rt_copy_ctx_insert", &[copy_ctx, source, copy])?;
        for (index, element_ty) in element_types.iter().enumerate() {
            let index_value = self.builder.ins().iconst(types::I64, index as i64);
            let slot = self.call_rt_value("lira_rt_array_get", &[source, index_value])?;
            let element_ty = self.l.normalize(element_ty.clone());
            let element = self.slot_to_value(slot, &element_ty)?;
            let element = self.copy_value_for_type_with_context(element, &element_ty, copy_ctx)?;
            let slot = self.value_to_slot(element, &element_ty)?;
            self.call_rt("lira_rt_array_push", &[copy, slot])?;
        }
        self.jump_to(merge, &[copy]);

        self.goto(merge);
        Ok(self.builder.block_params(merge)[0])
    }

    /// Copy a value at a semantic value boundary. This helper is intentionally
    /// separate from lvalue lowering: callers that are computing an address
    /// must use the original receiver, not a detached copy.
    pub(super) fn copy_value_boundary(&mut self, value: Value, ty: &Type) -> CodegenResult<Value> {
        if matches!(self.l.normalize(ty.clone()), Type::Any) {
            self.copy_any_boundary(value)
        } else {
            self.copy_value_for_type(value, ty)
        }
    }
}

// ====================================================================== //
// Classes and virtual dispatch                                            //
// ====================================================================== //

impl<'a, 'b, 'c> FuncGen<'a, 'b, 'c> {
    /// Find the method `name` on `type_name`, walking up the inheritance chain.
    ///
    /// A subclass that does not override a method has no entry of its own; the
    /// implementation lives on an ancestor.
    pub(super) fn resolve_method(&self, type_name: &str, method: &str) -> Option<String> {
        let mut current = Some(type_name.to_string());
        while let Some(name) = current {
            let key = fn_key(Some(&name), method);
            if self.l.funcs.contains_key(&key) {
                return Some(key);
            }
            current = self
                .l
                .layouts
                .structs
                .get(&name)
                .and_then(|layout| layout.parent.clone());
        }
        None
    }

    /// The address of a class's virtual method table.
    ///
    /// Emitted once per class into read-only data, with a descriptor relocation
    /// followed by one function relocation per slot, so building an instance is
    /// a single store rather than a loop.
    pub(super) fn class_vtable(&mut self, class: &str) -> CodegenResult<Value> {
        let data_id = match self.l.vtables.get(class) {
            Some(id) => *id,
            None => {
                let layout = self
                    .l
                    .layouts
                    .structs
                    .get(class)
                    .ok_or_else(|| CodegenError::internal(format!("unknown class `{}`", class)))?
                    .clone();

                // Keep the concrete class descriptor beside the function
                // slots. Instances point at the first function slot below;
                // the runtime walks back one slot when a class value crosses
                // an erased boundary. Interning the descriptor as a normal
                // static LiraStr gives both AOT and JIT data relocations the
                // same immutable target and keeps the descriptor grammar in
                // one place.
                let descriptor = self.any_type_descriptor(&Type::Class(class.to_owned()));
                if !self.l.strings.contains_key(&descriptor) {
                    let _ = self.string_constant(&descriptor)?;
                }
                let descriptor_id =
                    *self.l.strings.get(&descriptor).ok_or_else(|| {
                        CodegenError::internal("class descriptor was not interned")
                    })?;

                let mut description = DataDescription::new();
                description.define(
                    vec![0u8; (layout.vtable.len().max(1) + 1) * SLOT_SIZE as usize]
                        .into_boxed_slice(),
                );
                description.set_align(8);
                let descriptor_ref = self
                    .l
                    .module
                    .declare_data_in_data(descriptor_id, &mut description);
                description.write_data_addr(0, descriptor_ref, 0);
                for (slot, entry) in layout.vtable.iter().enumerate() {
                    let key = fn_key(Some(&entry.owner), &entry.method);
                    let func_id = self
                        .l
                        .funcs
                        .get(&key)
                        .ok_or_else(|| CodegenError::internal(format!("`{}` is missing", key)))?
                        .func_id;
                    let func_ref = self
                        .l
                        .module
                        .declare_func_in_data(func_id, &mut description);
                    description
                        .write_function_addr(((slot as i32 + 1) * SLOT_SIZE) as u32, func_ref);
                }

                let symbol = format!("lira__vtable__{}", class);
                let id = self
                    .l
                    .module
                    .declare_data(&symbol, Linkage::Local, false, false)
                    .map_err(|e| CodegenError::internal(e.to_string()))?;
                self.l
                    .module
                    .define_data(id, &description)
                    .map_err(|e| CodegenError::internal(e.to_string()))?;
                self.l.vtables.insert(class.to_string(), id);
                id
            }
        };
        let gv = self.global_value(data_id);
        let ptr = self.pointer_ty();
        let base = self.builder.ins().symbol_value(ptr, gv);
        Ok(self.builder.ins().iadd_imm_s(base, i64::from(SLOT_SIZE)))
    }

    /// Call a class method through the receiver's virtual method table.
    ///
    /// The static type only fixes the slot; which implementation runs comes from
    /// the instance, which is what makes an inherited `describe()` reach a
    /// subclass's `speak()` override.
    pub(super) fn lower_virtual_call(
        &mut self,
        class: &str,
        method: &str,
        self_value: Value,
        args: &[Argument],
        span: &Span,
    ) -> CodegenResult<Option<Value>> {
        let layout = self
            .l
            .layouts
            .structs
            .get(class)
            .ok_or_else(|| {
                CodegenError::unsupported_at(format!("unknown class `{}`", class), span)
            })?
            .clone();
        let Some(slot) = layout.vtable_slot(method) else {
            return Err(CodegenError::unsupported_at(
                format!("`{}` has no method `{}`", class, method),
                span,
            ));
        };

        // The signature comes from the declaration the slot currently holds;
        // an override has to match it, which the checker enforces.
        let key = fn_key(Some(&layout.vtable[slot].owner), method);
        let info = self
            .l
            .funcs
            .get(&key)
            .ok_or_else(|| CodegenError::internal(format!("`{}` is missing", key)))?;
        let ret = info.ret.clone();
        let params: Vec<(String, Type, Option<Expression>)> = info
            .params
            .iter()
            .map(|p| (p.name.clone(), p.ty.clone(), p.default.clone()))
            .collect();

        let sig = self
            .l
            .signature_for_types(params.iter().map(|(_, ty, _)| ty), &ret, || {
                CodegenError::internal("a parameter cannot be `void`")
            })?;
        let sig_ref = self.builder.import_signature(sig);

        let ptr = self.pointer_ty();
        let vtable = self.builder.ins().load(
            ptr,
            MemFlagsData::trusted(),
            self_value,
            CLASS_VTABLE_OFFSET,
        );
        let code = self.builder.ins().load(
            ptr,
            MemFlagsData::trusted(),
            vtable,
            slot as i32 * SLOT_SIZE,
        );

        let call_args = self.build_method_args(&key, &params, self_value, args, span)?;
        let call = self.builder.ins().call_indirect(sig_ref, code, &call_args);
        let results = self.builder.inst_results(call);
        let result = results.first().copied();
        Ok(if matches!(ret, Type::Void) {
            None
        } else {
            result
        })
    }

    /// `super.method(...)` — the parent's implementation, without dispatch.
    pub(super) fn lower_super_call(
        &mut self,
        method: &str,
        args: &[Argument],
        span: &Span,
    ) -> CodegenResult<Option<Value>> {
        let receiver = self
            .lookup("self")
            .or_else(|| self.lookup("this"))
            .ok_or_else(|| CodegenError::unsupported_at("`super` outside of a method", span))?;
        let receiver_ty = match &receiver {
            Binding::Local { ty, .. } => ty.clone(),
            Binding::Global(global) => global.ty.clone(),
        };
        let (Type::Struct(class) | Type::Class(class)) = receiver_ty.clone() else {
            return Err(CodegenError::unsupported_at(
                "`super` outside of a class",
                span,
            ));
        };
        let parent = self
            .l
            .layouts
            .structs
            .get(&class)
            .and_then(|layout| layout.parent.clone())
            .ok_or_else(|| {
                CodegenError::unsupported_at(format!("`{}` has no parent class", class), span)
            })?;
        let key = self.resolve_method(&parent, method).ok_or_else(|| {
            CodegenError::unsupported_at(format!("`{}` has no method `{}`", parent, method), span)
        })?;
        let self_value = self.load_binding(&receiver);
        self.lower_user_call(&key, Some(self_value), args, span)
    }

    /// Evaluate a method call's arguments into the order the declaration wants.
    pub(super) fn build_method_args(
        &mut self,
        key: &str,
        params: &[(String, Type, Option<Expression>)],
        self_value: Value,
        args: &[Argument],
        span: &Span,
    ) -> CodegenResult<Vec<Value>> {
        let explicit = &params[1..];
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
            slots[index] = Some(self.lower_expr_value(&arg.value, &explicit[index].1)?);
        }

        let mut call_args = Vec::with_capacity(params.len());
        call_args.push(self_value);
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
        Ok(call_args)
    }
}

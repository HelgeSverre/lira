//! Dynamic `Any` boxing, unboxing, and runtime `is` type checks.

use super::*;

impl<'a, 'b, 'c> FuncGen<'a, 'b, 'c> {
    pub(super) fn box_any(
        &mut self,
        value: Value,
        from: &Type,
        span: &Span,
    ) -> CodegenResult<Value> {
        let value = if self.is_copyable_value_type(from) {
            self.copy_value_boundary(value, from)?
        } else {
            value
        };
        let symbol = match from {
            Type::Null => return self.call_rt_value("lira_rt_any_null", &[]),
            Type::Bool => "lira_rt_any_box_bool",
            ty if matches!(repr_of(ty)?, Repr::Int) => "lira_rt_any_box_int",
            Type::Float => "lira_rt_any_box_float",
            Type::String => "lira_rt_any_box_string",
            Type::Array(_) | Type::Tuple(_) => "lira_rt_any_box_array_typed",
            Type::Map(_, _) => "lira_rt_any_box_map_typed",
            Type::Function { .. } => "lira_rt_any_box_function_typed",
            Type::Channel(_) => "lira_rt_any_box_channel_typed",
            Type::Interface(_) => "lira_rt_any_box_interface",
            Type::Struct(_) | Type::Class(_) => "lira_rt_any_box_object_typed",
            Type::Enum(_) | Type::Result { .. } => "lira_rt_any_box_object_typed",
            Type::Optional(_) => "lira_rt_any_box_optional",
            ty if matches!(repr_of(ty)?, Repr::Ref) => "lira_rt_any_box_ref",
            _ => {
                return Err(CodegenError::unsupported_at(
                    format!("cannot box `{}` as `any`", from.display_name()),
                    span,
                ))
            }
        };
        match from {
            Type::Array(_)
            | Type::Tuple(_)
            | Type::Map(_, _)
            | Type::Struct(_)
            | Type::Class(_)
            | Type::Enum(_)
            | Type::Result { .. }
            | Type::Optional(_) => {
                let descriptor = self.any_type_descriptor(from);
                let descriptor = self.string_constant(&descriptor)?;
                self.call_rt_value(symbol, &[value, descriptor])
            }
            Type::Function { .. } | Type::Channel(_) => {
                let descriptor = self.any_type_descriptor(from);
                let descriptor = self.string_constant(&descriptor)?;
                self.call_rt_value(symbol, &[value, descriptor])
            }
            Type::Interface(_) => self.call_rt_value(symbol, &[value]),
            _ => self.call_rt_value(symbol, &[value]),
        }
    }

    pub(super) fn copy_any_boundary(&mut self, value: Value) -> CodegenResult<Value> {
        self.call_rt_value("lira_rt_any_copy", &[value])
    }

    /// Descriptor for a typed aggregate crossing an `any` boundary. The
    /// runtime keeps this as an immutable compiler-data string and uses it to
    /// decode the existing uniform slots without cloning the aggregate.
    pub(super) fn any_type_descriptor(&self, ty: &Type) -> String {
        self.any_type_descriptor_with_stack(ty, &mut HashMap::new())
    }

    pub(super) fn any_type_descriptor_with_stack(
        &self,
        ty: &Type,
        active_aggregates: &mut HashMap<String, usize>,
    ) -> String {
        match ty {
            Type::Bool => "b".to_owned(),
            Type::Int | Type::Int8 | Type::Int16 | Type::Int32 | Type::Int64 => "i".to_owned(),
            Type::UInt8 | Type::UInt16 | Type::UInt32 | Type::UInt64 | Type::Char => "u".to_owned(),
            Type::Float => "f".to_owned(),
            Type::String => "s".to_owned(),
            Type::Array(inner) => format!(
                "a({})",
                self.any_type_descriptor_with_stack(inner, active_aggregates)
            ),
            Type::Map(key, value) => format!(
                "m({},{})",
                self.any_type_descriptor_with_stack(key, active_aggregates),
                self.any_type_descriptor_with_stack(value, active_aggregates)
            ),
            Type::Tuple(elements) => {
                let elements = elements
                    .iter()
                    .map(|element| self.any_type_descriptor_with_stack(element, active_aggregates))
                    .collect::<Vec<_>>()
                    .join(",");
                format!("t({})", elements)
            }
            Type::Function {
                params,
                return_type,
                ..
            } => {
                let params = params
                    .iter()
                    .map(|param| self.any_type_descriptor_with_stack(param, active_aggregates))
                    .collect::<Vec<_>>()
                    .join(",");
                format!(
                    "F({};{})",
                    params,
                    self.any_type_descriptor_with_stack(return_type, active_aggregates)
                )
            }
            Type::Channel(inner) => format!(
                "c({})",
                self.any_type_descriptor_with_stack(inner, active_aggregates)
            ),
            Type::Struct(name) | Type::Class(name) => {
                let object_kind = if self
                    .l
                    .layouts
                    .structs
                    .get(name)
                    .is_some_and(|layout| layout.is_class)
                {
                    'C'
                } else {
                    'S'
                };
                let active_depth = active_aggregates.get(name).copied().unwrap_or(0);
                if active_depth >= 8 {
                    // A recursive field still holds a valid object pointer,
                    // but expanding a cycle forever would make the descriptor
                    // (and every dynamic render/index operation) unbounded.
                    // Mark the finite recursive boundary separately from an
                    // opaque foreign reference so rendering can preserve the
                    // aggregate shape with `{...}`.
                    return "x".to_owned();
                }
                active_aggregates.insert(name.clone(), active_depth + 1);
                let descriptor = self
                    .l
                    .layouts
                    .structs
                    .get(name)
                    .map(|layout| {
                        let fields = layout
                            .fields
                            .iter()
                            .map(|field| {
                                let field_ty = self.l.normalize(field.ty.clone());
                                format!(
                                    "{}@{}/{}:{}",
                                    field.name,
                                    field.offset,
                                    field.size,
                                    self.any_type_descriptor_with_stack(
                                        &field_ty,
                                        active_aggregates,
                                    )
                                )
                            })
                            .collect::<Vec<_>>()
                            .join(",");
                        format!("{}({}|{})", object_kind, name, fields)
                    })
                    .unwrap_or_else(|| format!("{}({}|)", object_kind, name));
                if active_depth == 0 {
                    active_aggregates.remove(name);
                } else {
                    active_aggregates.insert(name.clone(), active_depth);
                }
                descriptor
            }
            Type::Enum(name) => {
                let active_depth = active_aggregates.get(name).copied().unwrap_or(0);
                if active_depth >= 8 {
                    return "x".to_owned();
                }
                active_aggregates.insert(name.clone(), active_depth + 1);
                let descriptor = self
                    .l
                    .layouts
                    .enums
                    .get(name)
                    .map(|layout| {
                        let variants = layout
                            .variants
                            .iter()
                            .map(|variant| {
                                let payloads = variant
                                    .field_types
                                    .iter()
                                    .map(|field| {
                                        self.any_type_descriptor_with_stack(
                                            &self.l.normalize(field.clone()),
                                            active_aggregates,
                                        )
                                    })
                                    .collect::<Vec<_>>()
                                    .join(",");
                                format!("{}@{}({})", variant.name, variant.tag, payloads)
                            })
                            .collect::<Vec<_>>()
                            .join(";");
                        format!("e({};{})", name, variants)
                    })
                    .unwrap_or_else(|| format!("e({};)", name));
                if active_depth == 0 {
                    active_aggregates.remove(name);
                } else {
                    active_aggregates.insert(name.clone(), active_depth);
                }
                descriptor
            }
            Type::Result { ok_type, err_type } => format!(
                "R({},{})",
                self.any_type_descriptor_with_stack(ok_type, active_aggregates),
                self.any_type_descriptor_with_stack(err_type, active_aggregates)
            ),
            Type::Optional(inner) => format!(
                "q({})",
                self.any_type_descriptor_with_stack(inner, active_aggregates)
            ),
            Type::Interface(name) => format!("I({name})"),
            Type::Null
            | Type::Any
            | Type::Unknown
            | Type::TypeVar(_)
            | Type::TypeParam(_)
            | Type::Void => "y".to_owned(),
        }
    }

    pub(super) fn unbox_any(
        &mut self,
        value: Value,
        to: &Type,
        span: &Span,
    ) -> CodegenResult<Value> {
        if let Type::Interface(target) = to {
            return self.unbox_any_interface(value, target, span);
        }
        let symbol = match to {
            Type::Bool => "lira_rt_any_unbox_bool",
            ty if matches!(repr_of(ty)?, Repr::Int) => "lira_rt_any_unbox_int",
            Type::Float => "lira_rt_any_unbox_float",
            Type::String => "lira_rt_any_unbox_string",
            Type::Function { .. } => "lira_rt_any_unbox_function_typed",
            Type::Channel(_) => "lira_rt_any_unbox_channel_typed",
            Type::Optional(_) => "lira_rt_any_unbox_optional",
            // Arrays, tuples, and maps carry complete descriptors in the Any
            // wrapper. Validate them before interpreting their uniform slots.
            Type::Array(_) | Type::Tuple(_) => "lira_rt_any_unbox_object_typed",
            Type::Map(_, _) => "lira_rt_any_unbox_map",
            Type::Struct(_) | Type::Class(_) | Type::Enum(_) | Type::Result { .. } => {
                "lira_rt_any_unbox_object_typed"
            }
            ty if matches!(repr_of(ty)?, Repr::Ref) => "lira_rt_any_unbox_ref",
            _ => {
                return Err(CodegenError::unsupported_at(
                    format!("cannot use an `any` value as `{}`", to.display_name()),
                    span,
                ))
            }
        };
        if matches!(
            to,
            Type::Struct(_) | Type::Class(_) | Type::Enum(_) | Type::Result { .. }
        ) {
            let descriptor = self.any_type_descriptor(to);
            let descriptor = self.string_constant(&descriptor)?;
            let value = self.call_rt_value(symbol, &[value, descriptor])?;
            return if self.is_value_struct_type(to) {
                self.copy_value_boundary(value, to)
            } else {
                Ok(value)
            };
        }
        if matches!(to, Type::Function { .. } | Type::Channel(_)) {
            let descriptor = self.any_type_descriptor(to);
            let descriptor = self.string_constant(&descriptor)?;
            return self.call_rt_value(symbol, &[value, descriptor]);
        }
        if matches!(to, Type::Array(_) | Type::Tuple(_) | Type::Map(_, _)) {
            let descriptor = self.any_type_descriptor(to);
            let descriptor = self.string_constant(&descriptor)?;
            return self.call_rt_value(symbol, &[value, descriptor]);
        }
        if matches!(to, Type::Optional(_)) {
            let descriptor = self.any_type_descriptor(to);
            let descriptor = self.string_constant(&descriptor)?;
            let value = self.call_rt_value(symbol, &[value, descriptor])?;
            return if self.is_copyable_value_type(to) {
                self.copy_value_boundary(value, to)
            } else {
                Ok(value)
            };
        }
        self.call_rt_value(symbol, &[value])
    }

    /// Lower `value is Type`. Fully concrete values need no run-time tag, but
    /// the value expression is still evaluated for its effects. A nullable
    /// value retains one dynamic bit of information, so test its null pointer
    /// when the requested kind matches the payload kind.
    pub(super) fn lower_type_check(
        &mut self,
        expr: &Expression,
        type_check_id: NodeId,
        span: &Span,
    ) -> CodegenResult<Value> {
        let actual = self.type_check_type(self.ty_of(expr)?);
        // Do not infer this from the source spelling.  In particular, generic
        // applications and aliases carry information that a runtime kind does
        // not, and nominal class checks need the actual parent relation.
        let resolved_target = self
            .l
            .sema
            .type_check_targets
            .get(&type_check_id)
            .cloned()
            .ok_or_else(|| {
                CodegenError::internal(format!(
                    "missing checker-resolved type-check target for expression {}",
                    type_check_id
                ))
            })?;
        let target = self.type_check_type(resolved_target);

        if let Type::Interface(interface_name) = &target {
            if matches!(actual, Type::Any) {
                let value = self.lower_expr_value(expr, &Type::Any)?;
                let implementations = self
                    .l
                    .sema
                    .interface_implementations
                    .get(interface_name)
                    .cloned()
                    .unwrap_or_default();
                let supports_bool = implementations
                    .iter()
                    .any(|candidate| matches!(candidate, Type::Bool));
                let integer_source_count = implementations
                    .iter()
                    .filter(|candidate| is_erased_integer_type(candidate))
                    .count();
                let supports_float = implementations
                    .iter()
                    .any(|candidate| matches!(candidate, Type::Float));
                let supports_string = implementations
                    .iter()
                    .any(|candidate| matches!(candidate, Type::String));
                let mut typed_sources: Vec<Type> = implementations
                    .iter()
                    .filter(|candidate| {
                        matches!(candidate, Type::Array(_) | Type::Struct(_) | Type::Class(_))
                    })
                    .cloned()
                    .collect();
                typed_sources.sort_by_key(Type::display_name);
                typed_sources.dedup();
                let interface_block = self.builder.create_block();
                let concrete_block = self.builder.create_block();
                let merge = self.builder.create_block();
                self.builder.append_block_param(merge, types::I8);
                let interface_kind = self.builder.ins().iconst(types::I64, 11);
                let is_interface =
                    self.call_rt_value("lira_rt_any_is", &[value, interface_kind])?;
                self.builder
                    .ins()
                    .brif(is_interface, interface_block, &[], concrete_block, &[]);
                self.terminated = true;
                self.goto(interface_block);
                let interface_value = self.call_rt_value("lira_rt_any_unbox_ref", &[value])?;
                let result = self.known_interface_implements(interface_value, interface_name)?;
                self.jump_to(merge, &[result]);
                self.goto(concrete_block);
                let mut concrete_result = None;
                for (supported, kind) in [
                    (supports_bool, 1_i64),
                    (integer_source_count == 1, 2_i64),
                    (supports_float, 3_i64),
                    (supports_string, 4_i64),
                ] {
                    if !supported {
                        continue;
                    }
                    let kind = self.builder.ins().iconst(types::I64, kind);
                    let matched = self.call_rt_value("lira_rt_any_is", &[value, kind])?;
                    concrete_result = Some(match concrete_result {
                        Some(previous) => self.builder.ins().bor(previous, matched),
                        None => matched,
                    });
                }
                for source in typed_sources {
                    let descriptor_text = self.any_type_descriptor(&source);
                    let descriptor = self.string_constant(&descriptor_text)?;
                    let matched =
                        self.call_rt_value("lira_rt_any_is_typed", &[value, descriptor])?;
                    concrete_result = Some(match concrete_result {
                        Some(previous) => self.builder.ins().bor(previous, matched),
                        None => matched,
                    });
                }
                let concrete_result =
                    concrete_result.unwrap_or_else(|| self.builder.ins().iconst(types::I8, 0));
                self.jump_to(merge, &[concrete_result]);
                self.goto(merge);
                return Ok(self.builder.block_params(merge)[0]);
            }
            if let Type::Interface(_) = &actual {
                let value = self.lower_expr_value(expr, &actual)?;
                return self.known_interface_implements(value, interface_name);
            }
            let result = self
                .l
                .sema
                .interface_implementations
                .get(interface_name)
                .is_some_and(|types| types.iter().any(|candidate| candidate == &actual));
            self.lower_expr_discard(expr)?;
            return Ok(self.builder.ins().iconst(types::I8, i64::from(result)));
        }

        if matches!(actual, Type::Any) {
            let value = self.lower_expr_value(expr, &Type::Any)?;
            if matches!(target, Type::Any) {
                return Ok(self.builder.ins().iconst(types::I8, 1));
            }
            if matches!(
                target,
                Type::Null
                    | Type::Bool
                    | Type::Int
                    | Type::Int8
                    | Type::Int16
                    | Type::Int32
                    | Type::Int64
                    | Type::UInt8
                    | Type::UInt16
                    | Type::UInt32
                    | Type::UInt64
                    | Type::Char
                    | Type::Float
                    | Type::String
            ) {
                let kind = runtime_kind_of_type(&target).ok_or_else(|| {
                    CodegenError::unsupported_at(
                        format!(
                            "type `{}` has no native runtime kind",
                            target.display_name()
                        ),
                        span,
                    )
                })?;
                let kind = self.builder.ins().iconst(types::I64, kind as i64);
                return self.call_rt_value("lira_rt_any_is", &[value, kind]);
            }
            return self.lower_any_typed_is(value, &target, span);
        }

        if let Type::Optional(inner) = &actual {
            let value = self.lower_expr_value(expr, &actual)?;
            if matches!(target, Type::Null) {
                return Ok(self.builder.ins().icmp_imm_s(IntCC::Equal, value, 0));
            }
            if let Type::Optional(target_inner) = &target {
                if self.static_is_type(inner, target_inner.as_ref()) {
                    return Ok(self.builder.ins().iconst(types::I8, 1));
                }
                return Ok(self.builder.ins().iconst(types::I8, 0));
            }
            return Ok(if self.static_is_type(inner, &target) {
                self.builder.ins().icmp_imm_s(IntCC::NotEqual, value, 0)
            } else {
                self.builder.ins().iconst(types::I8, 0)
            });
        }

        // A statically parent-typed class value can still contain a concrete
        // child. Preserve the narrowing semantics of `is` by inspecting the
        // concrete vtable, while evaluating the source exactly once. The
        // reverse relation (child is parent) is decided statically above.
        if let (Type::Class(_), Type::Class(_)) = (&actual, &target) {
            if self.is_class_upcast(&target, &actual) && !self.is_class_upcast(&actual, &target) {
                return self.lower_class_type_check(expr, &actual, &target, span);
            }
        }

        let result = self.static_is_type(&actual, &target);
        if matches!(actual, Type::Interface(_)) {
            return Err(CodegenError::unsupported_at(
                "interface type checks require an interface target",
                span,
            ));
        }
        if !result && runtime_kind_of_type(&actual).is_none() && !matches!(target, Type::Any) {
            return Err(CodegenError::unsupported_at(
                format!(
                    "a value of type `{}` needs a dynamic representation for `is`",
                    actual.display_name()
                ),
                span,
            ));
        }
        self.lower_expr_discard(expr)?;
        Ok(self.builder.ins().iconst(types::I8, i64::from(result)))
    }

    /// Restore nominal class identity after the backend's general type
    /// normalizer has resolved a user-written name to `Struct(name)`. Most
    /// native layout operations deliberately accept both spellings, but `is`
    /// needs the distinction to apply inheritance rather than exact structural
    /// identity. Recurse so descriptors inside erased containers retain the
    /// same semantic class relation.
    pub(super) fn type_check_type(&self, ty: Type) -> Type {
        match ty {
            Type::Struct(name)
                if self
                    .l
                    .layouts
                    .structs
                    .get(&name)
                    .is_some_and(|layout| layout.is_class) =>
            {
                Type::Class(name)
            }
            Type::Array(inner) => Type::Array(Box::new(self.type_check_type(*inner))),
            Type::Tuple(items) => Type::Tuple(
                items
                    .into_iter()
                    .map(|item| self.type_check_type(item))
                    .collect(),
            ),
            Type::Map(key, value) => Type::Map(
                Box::new(self.type_check_type(*key)),
                Box::new(self.type_check_type(*value)),
            ),
            Type::Function {
                params,
                return_type,
                required_params,
            } => Type::Function {
                params: params
                    .into_iter()
                    .map(|param| self.type_check_type(param))
                    .collect(),
                return_type: Box::new(self.type_check_type(*return_type)),
                required_params,
            },
            Type::Channel(inner) => Type::Channel(Box::new(self.type_check_type(*inner))),
            Type::Optional(inner) => Type::Optional(Box::new(self.type_check_type(*inner))),
            Type::Result { ok_type, err_type } => Type::Result {
                ok_type: Box::new(self.type_check_type(*ok_type)),
                err_type: Box::new(self.type_check_type(*err_type)),
            },
            other => other,
        }
    }

    /// Check a class value whose static type is an ancestor of the requested
    /// class. Every concrete descendant of the target is accepted, matching
    /// the erased descriptor path while retaining native object identity.
    pub(super) fn lower_class_type_check(
        &mut self,
        expr: &Expression,
        actual: &Type,
        target: &Type,
        span: &Span,
    ) -> CodegenResult<Value> {
        let Type::Class(target_name) = target else {
            return Err(CodegenError::internal(
                "class type check received a non-class target",
            ));
        };
        let value = self.lower_expr_value(expr, actual)?;
        let pointer_ty = self.pointer_ty();
        let actual_vtable = self.builder.ins().load(
            pointer_ty,
            MemFlagsData::trusted(),
            value,
            CLASS_VTABLE_OFFSET,
        );
        let mut candidates = vec![target_name.clone()];
        let descendants: Vec<String> = self
            .l
            .layouts
            .structs
            .iter()
            .filter(|(name, layout)| {
                layout.is_class
                    && name.as_str() != target_name.as_str()
                    && self.is_class_upcast(
                        &Type::Class((*name).clone()),
                        &Type::Class(target_name.clone()),
                    )
            })
            .map(|(name, _)| name.clone())
            .collect();
        candidates.extend(descendants);

        let mut result = None;
        for candidate in candidates {
            let expected = self.class_vtable(&candidate)?;
            let matched = self
                .builder
                .ins()
                .icmp(IntCC::Equal, actual_vtable, expected);
            result = Some(match result {
                Some(previous) => self.builder.ins().bor(previous, matched),
                None => matched,
            });
        }
        result.ok_or_else(|| {
            CodegenError::unsupported_at(
                format!("class `{}` has no native vtable descriptor", target_name),
                span,
            )
        })
    }

    /// Compare an erased value against the complete descriptor of a target.
    ///
    /// A class value erased as `Any` retains its concrete class descriptor. A
    /// declared-parent check therefore accepts the parent descriptor and every
    /// known child descriptor, while still evaluating the source expression
    /// only once before any descriptor probe.
    pub(super) fn lower_any_typed_is(
        &mut self,
        value: Value,
        target: &Type,
        span: &Span,
    ) -> CodegenResult<Value> {
        if matches!(target, Type::Interface(_)) {
            return Err(CodegenError::unsupported_at(
                "interface type checks are not represented by the native Any descriptor ABI",
                span,
            ));
        }
        let mut candidates = vec![target.clone()];
        if let Type::Class(parent) = target {
            let descendants: Vec<Type> = self
                .l
                .layouts
                .structs
                .iter()
                .filter(|(name, layout)| {
                    layout.is_class
                        && name.as_str() != parent.as_str()
                        && self.is_class_upcast(
                            &Type::Class((*name).clone()),
                            &Type::Class(parent.clone()),
                        )
                })
                .map(|(name, _)| Type::Class(name.clone()))
                .collect();
            candidates.extend(descendants);
        }

        let mut result = None;
        for candidate in candidates {
            let descriptor = self.any_type_descriptor(&candidate);
            let descriptor = self.string_constant(&descriptor)?;
            let matched = self.call_rt_value("lira_rt_any_is_typed", &[value, descriptor])?;
            result = Some(match result {
                Some(previous) => self.builder.ins().bor(previous, matched),
                None => matched,
            });
        }
        result.ok_or_else(|| {
            CodegenError::unsupported_at(
                format!(
                    "type `{}` has no native Any descriptor",
                    target.display_name()
                ),
                span,
            )
        })
    }

    /// Semantic `is` relation for values whose representation is statically
    /// known. Numeric primitives intentionally retain the VM's coarse family
    /// semantics; nominal aggregates do not.
    pub(super) fn static_is_type(&self, actual: &Type, target: &Type) -> bool {
        if matches!(target, Type::Any) {
            return true;
        }
        if actual == target {
            return true;
        }
        if matches!(actual, Type::Null) {
            return matches!(target, Type::Optional(_));
        }
        if matches!((actual, target), (Type::Class(_), Type::Class(_))) {
            return self.is_class_upcast(actual, target);
        }
        runtime_kind_of_type(actual).is_some()
            && runtime_kind_of_type(actual) == runtime_kind_of_type(target)
            && !matches!(
                (actual, target),
                (
                    Type::Array(_)
                        | Type::Tuple(_)
                        | Type::Map(_, _)
                        | Type::Function { .. }
                        | Type::Channel(_)
                        | Type::Struct(_)
                        | Type::Class(_)
                        | Type::Enum(_)
                        | Type::Result { .. },
                    _
                )
            )
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(i64)]
pub(super) enum RuntimeKind {
    Null,
    Bool,
    Int,
    Float,
    String,
    Array,
    Object,
    Function,
    Tuple,
    Channel,
}

/// The bytecode VM's run-time type tags, which define `is` semantics.
pub(super) fn runtime_kind_of_type(ty: &Type) -> Option<RuntimeKind> {
    Some(match ty {
        Type::Null => RuntimeKind::Null,
        Type::Bool => RuntimeKind::Bool,
        Type::Int
        | Type::Int8
        | Type::Int16
        | Type::Int32
        | Type::Int64
        | Type::UInt8
        | Type::UInt16
        | Type::UInt32
        | Type::UInt64
        | Type::Char => RuntimeKind::Int,
        Type::Float => RuntimeKind::Float,
        Type::String => RuntimeKind::String,
        Type::Array(_) => RuntimeKind::Array,
        Type::Tuple(_) => RuntimeKind::Tuple,
        Type::Channel(_) => RuntimeKind::Channel,
        Type::Function { .. } => RuntimeKind::Function,
        Type::Map(_, _)
        | Type::Struct(_)
        | Type::Class(_)
        | Type::Enum(_)
        | Type::Interface(_)
        | Type::Result { .. } => RuntimeKind::Object,
        Type::Optional(_) | Type::Any | Type::Unknown | Type::TypeVar(_) | Type::TypeParam(_) => {
            return None
        }
        Type::Void => return None,
    })
}

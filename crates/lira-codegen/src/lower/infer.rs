//! Fallback type inference and method return helpers.

use super::*;

/// Result type of `receiver.method(...)`.
pub(super) fn method_call_type(
    l: &Lowerer<'_>,
    resolve: &dyn Fn(&str) -> Option<Type>,
    receiver: &Expression,
    method: &str,
    type_args: &[lirac::ast::TypeExpr],
    args: &[Argument],
) -> Option<Type> {
    let explicit: Vec<Type> = type_args
        .iter()
        .map(|ty| l.normalize(layout::type_of_ann(ty)))
        .collect();
    // `super.method()` resolves against the parent of whatever class the
    // receiver belongs to.
    if matches!(&receiver.kind, ExpressionKind::Identifier(name) if name == "super") {
        let receiver_ty = resolve("self").or_else(|| resolve("this"))?;
        let (Type::Struct(class) | Type::Class(class)) = receiver_ty else {
            return None;
        };
        let mut current = l.layouts.structs.get(&class)?.parent.clone();
        while let Some(name) = current {
            if let Some(info) = l.funcs.get(&fn_key(Some(&name), method)) {
                return Some(info.ret.clone());
            }
            current = l.layouts.structs.get(&name)?.parent.clone();
        }
        return None;
    }

    // `Counter.new()` — a call on a bare type name.
    if let ExpressionKind::Identifier(name) = &receiver.kind {
        if resolve(name).is_none()
            && (l.layouts.is_aggregate(name) || l.layouts.generics.contains_key(name))
        {
            if l.layouts.enums.contains_key(name) {
                return Some(l.user_type(name));
            }
            let key = fn_key(Some(name), method);
            if let Some(info) = l.funcs.get(&key) {
                return Some(info.ret.clone());
            }
            let arg_types: Vec<Type> = args
                .iter()
                .map(|arg| infer_or_checked_with(l, resolve, &arg.value))
                .collect::<Option<_>>()?;
            return l.generic_call_type(&key, &arg_types, &explicit, None, None);
        }
    }
    let receiver_ty = infer_or_checked_with(l, resolve, receiver)?;
    if let Type::Interface(name) = &receiver_ty {
        return l
            .layouts
            .interface(name)
            .and_then(|interface| interface.method(method))
            .map(|method| method_return(&method.signature));
    }
    // A user `impl` block wins wherever one exists — including `impl int` and
    // `impl string`, which is how the standard library defines most of its
    // methods on primitive types.
    if let Some(ret) = impl_method_return(l, &receiver_ty, method) {
        return Some(ret);
    }
    if let Type::Struct(name) | Type::Enum(name) | Type::Class(name) = &receiver_ty {
        if let Some(template_name) = l.generic_template_name(name) {
            let key = fn_key(Some(template_name), method);
            if l.generic_index.contains_key(&key) {
                let arg_types: Vec<Type> = args
                    .iter()
                    .map(|arg| infer_or_checked_with(l, resolve, &arg.value))
                    .collect::<Option<_>>()?;
                let owner_args =
                    l.generic_owner_args_for_expr(template_name, &receiver_ty, receiver, resolve);
                if let Some(ret) = l.generic_call_type(
                    &key,
                    &arg_types,
                    &explicit,
                    Some(&receiver_ty),
                    owner_args.as_deref(),
                ) {
                    return Some(ret);
                }
            }
        }
    }
    // An inherited method lives on an ancestor rather than on the class itself.
    if let Type::Struct(class) | Type::Class(class) = &receiver_ty {
        let mut current = Some(class.clone());
        while let Some(name) = current {
            if let Some(info) = l.funcs.get(&fn_key(Some(&name), method)) {
                return Some(info.ret.clone());
            }
            current = l.layouts.structs.get(&name)?.parent.clone();
        }
    }
    Some(match receiver_ty {
        Type::Array(inner) => match method {
            "len" => Type::Int,
            "pop" => Type::Optional(inner),
            "push" => Type::Void,
            _ => return None,
        },
        Type::String if method == "len" => Type::Int,
        _ => return None,
    })
}

/// Return type of an instance method declared on `receiver_ty`, if one exists.
pub(super) fn impl_method_return(
    l: &Lowerer<'_>,
    receiver_ty: &Type,
    method: &str,
) -> Option<Type> {
    let names = match receiver_ty {
        Type::Struct(name) | Type::Enum(name) | Type::Class(name) => vec![name.clone()],
        other => builtin_impl_names(other),
    };
    names
        .iter()
        .find_map(|type_name| l.funcs.get(&fn_key(Some(type_name), method)))
        .map(|info| info.ret.clone())
}

pub(super) fn method_return(signature: &Type) -> Type {
    match signature {
        Type::Function { return_type, .. } => (**return_type).clone(),
        _ => Type::Any,
    }
}

/// See through `T?` when `T` is already pointer-shaped, which is the only form
/// of optional the backend represents.
pub(super) fn strip_optional(ty: &Type) -> &Type {
    match ty {
        Type::Optional(inner) if repr_of(inner).is_ok_and(|r| r.is_ref()) => inner,
        other => other,
    }
}

/// Drop the types that carry no information for code generation.
pub(super) fn concrete(ty: Type) -> Option<Type> {
    match ty {
        Type::Any | Type::Unknown | Type::TypeVar(_) | Type::Void => None,
        other => Some(other),
    }
}

// ====================================================================== //
// Fallback type inference                                                 //
// ====================================================================== //

pub(super) fn inferred_field_type(
    l: &Lowerer<'_>,
    resolve: &dyn Fn(&str) -> Option<Type>,
    object: &Expression,
    owner: Type,
    field: &str,
) -> Option<Type> {
    match owner {
        Type::Struct(name) | Type::Class(name) => {
            if let Some(layout) = l.layouts.structs.get(&name) {
                Some(l.normalize(layout.field(field)?.ty.clone()))
            } else {
                generic_field_type(l, resolve, object, &name, field)
            }
        }
        Type::Enum(_) if field == "__enum" || field == "__variant" => Some(Type::String),
        _ => None,
    }
}

/// Work out an expression's type without the checker's tables.
///
/// Type checking covers method bodies, but generic/template expressions can
/// still be intentionally erased or lack a concrete instantiation in the
/// semantic tables. Bytecode can tolerate that dynamic boundary; native code
/// needs a concrete representation. Everything needed for this fallback is
/// already in hand: the names the caller can resolve, the aggregate layouts,
/// and every declared signature.
pub(super) fn infer_with(
    l: &Lowerer<'_>,
    resolve: &dyn Fn(&str) -> Option<Type>,
    expr: &Expression,
) -> Option<Type> {
    Some(match &expr.kind {
        ExpressionKind::IntLiteral(_) => Type::Int,
        ExpressionKind::FloatLiteral(_) => Type::Float,
        ExpressionKind::StringLiteral(_) => Type::String,
        ExpressionKind::CharLiteral(_) => Type::Char,
        ExpressionKind::BoolLiteral(_) => Type::Bool,
        ExpressionKind::Null => Type::Null,

        ExpressionKind::Identifier(name) => resolve(name)?,

        // `object?.field` yields the field type made optional.
        ExpressionKind::OptionalAccess { object, field } => {
            let object_ty = infer_or_checked_with(l, resolve, object)?;
            if matches!(object_ty, Type::Null) {
                return Some(Type::Null);
            }
            let inner = match &object_ty {
                Type::Optional(inner) => (**inner).clone(),
                other => other.clone(),
            };
            let (Type::Struct(name) | Type::Class(name)) = inner else {
                return None;
            };
            let layout = l.layouts.structs.get(&name)?;
            Type::Optional(Box::new(l.normalize(layout.field(field)?.ty.clone())))
        }

        ExpressionKind::FieldAccess { object, field } => inferred_field_type(
            l,
            resolve,
            object,
            infer_or_checked_with(l, resolve, object)?,
            field,
        )?,

        ExpressionKind::Index { object, index } => {
            match infer_or_checked_with(l, resolve, object)? {
                Type::Array(inner) => *inner,
                Type::Map(_, value) => *value,
                Type::Tuple(items) => {
                    let ExpressionKind::IntLiteral(position) = index.kind else {
                        return None;
                    };
                    items.get(position as usize)?.clone()
                }
                Type::String => Type::String,
                _ => return None,
            }
        }

        ExpressionKind::Array(elements) => {
            let first = elements.first()?;
            Type::Array(Box::new(infer_or_checked_with(l, resolve, first)?))
        }

        ExpressionKind::StructLiteral {
            name: Some(name),
            fields,
        } => generic_literal_type(l, resolve, name, fields).unwrap_or_else(|| l.user_type(name)),

        ExpressionKind::EnumVariant {
            enum_name,
            variant_name,
        } => generic_variant_type(l, resolve, enum_name, variant_name, &[])
            .unwrap_or_else(|| l.user_type(enum_name)),

        ExpressionKind::Path { segments } => {
            let [type_name, _] = segments.as_slice() else {
                return None;
            };
            if !l.layouts.enums.contains_key(type_name) {
                return None;
            }
            l.user_type(type_name)
        }

        ExpressionKind::Call {
            callee,
            type_args,
            args,
        } => match &callee.kind {
            // A user function of the same name wins over a built-in, so look for
            // one before matching the built-in names.
            ExpressionKind::Identifier(name) if l.funcs.contains_key(name.as_str()) => {
                l.funcs[name.as_str()].ret.clone()
            }
            // A call through a local or parameter holding a function value
            // yields that function's return type.
            ExpressionKind::Identifier(name)
                if matches!(resolve(name), Some(Type::Function { .. })) =>
            {
                let Some(Type::Function { return_type, .. }) = resolve(name) else {
                    return None;
                };
                l.normalize(*return_type)
            }
            // A generic call's result depends on the arguments it was given.
            ExpressionKind::Identifier(name) if l.generic_index.contains_key(name.as_str()) => {
                let arg_types: Vec<Type> = args
                    .iter()
                    .map(|arg| infer_or_checked_with(l, resolve, &arg.value))
                    .collect::<Option<_>>()?;
                let explicit: Vec<Type> = type_args
                    .iter()
                    .map(|ty| l.normalize(layout::type_of_ann(ty)))
                    .collect();
                l.generic_call_type(name, &arg_types, &explicit, None, None)?
            }
            ExpressionKind::Identifier(name) => match name.as_str() {
                "print" | "println" | "assert" | "send" | "close" | "fiber_yield" | "collect" => {
                    Type::Void
                }
                "len" | "fiber_id" => Type::Int,
                "recv" => match infer_or_checked_with(l, resolve, &args.first()?.value)? {
                    Type::Channel(inner)
                        if matches!(inner.as_ref(), Type::Unknown | Type::TypeVar(_)) =>
                    {
                        Type::Any
                    }
                    Type::Channel(inner) => *inner,
                    Type::Any => Type::Any,
                    _ => return None,
                },
                "push" => Type::Void,
                // Typed arrays preserve the checker/runtime `T?` contract;
                // genuinely dynamic arrays remain `Any`.
                "pop" => match infer_or_checked_with(l, resolve, &args.first()?.value)? {
                    Type::Array(inner) => Type::Optional(inner),
                    _ => return None,
                },
                "chan" => Type::Channel(Box::new(Type::Unknown)),
                _ => match l.funcs.get(name.as_str()) {
                    Some(info) => info.ret.clone(),
                    // `abs(-5)` invokes `impl int { fn abs(self) }` with the
                    // receiver passed positionally; the checker allows it and
                    // the standard library leans on it.
                    None => match runtime::builtin(name) {
                        Some(builtin) => builtin.ret.lira_type(),
                        None => {
                            let receiver = infer_or_checked_with(l, resolve, &args.first()?.value)?;
                            impl_method_return(l, &receiver, name)?
                        }
                    },
                },
            },
            ExpressionKind::EnumVariant {
                enum_name,
                variant_name,
            } => generic_variant_type(l, resolve, enum_name, variant_name, args)
                .unwrap_or_else(|| l.user_type(enum_name)),
            ExpressionKind::Path { segments } => {
                let [type_name, member] = segments.as_slice() else {
                    return None;
                };
                if l.layouts.enums.contains_key(type_name) {
                    l.user_type(type_name)
                } else {
                    l.funcs.get(&fn_key(Some(type_name), member))?.ret.clone()
                }
            }
            // `self.sum()` parses as a call on a field access rather than as a
            // method call; the lowering treats them the same way.
            ExpressionKind::FieldAccess { object, field } => {
                method_call_type(l, resolve, object, field, type_args, args)?
            }
            _ => return None,
        },

        ExpressionKind::MethodCall {
            receiver,
            method,
            type_args,
            args,
        } => method_call_type(l, resolve, receiver, method, type_args, args)?,

        ExpressionKind::Binary { left, op, right } => {
            if is_comparison(*op) || matches!(op, BinaryOp::And | BinaryOp::Or) {
                Type::Bool
            } else {
                let left_ty = infer_or_checked_with(l, resolve, left)?;
                let right_ty = infer_or_checked_with(l, resolve, right)?;
                if *op == BinaryOp::Add
                    && (matches!(left_ty, Type::String) || matches!(right_ty, Type::String))
                {
                    Type::String
                } else {
                    common_type(&left_ty, &right_ty, *op, &expr.span).ok()?
                }
            }
        }

        ExpressionKind::Unary { op, operand } => match op {
            UnaryOp::Not => Type::Bool,
            _ => infer_or_checked_with(l, resolve, operand)?,
        },

        ExpressionKind::Assign { target, .. } | ExpressionKind::CompoundAssign { target, .. } => {
            infer_or_checked_with(l, resolve, target)?
        }

        // For a conditional the checker frequently records `any`, which is
        // no use to native code; prefer the first branch that has a real type.
        ExpressionKind::IfExpr {
            then_expr,
            else_expr,
            ..
        } => infer_or_checked_with(l, resolve, then_expr)
            .and_then(concrete)
            .or_else(|| infer_or_checked_with(l, resolve, else_expr).and_then(concrete))?,

        ExpressionKind::Match { arms, .. } => arms.iter().find_map(|arm: &MatchArm| {
            infer_or_checked_with(l, resolve, &arm.body).and_then(concrete)
        })?,

        ExpressionKind::Cast { type_expr, .. } => l.normalize(layout::type_of_ann(type_expr)),

        ExpressionKind::Range { .. } => l.user_type(layout::RANGE_TYPE),

        ExpressionKind::Lambda { params, body } => Type::Function {
            params: params
                .iter()
                .map(|param| l.normalize(layout::type_of_ann(&param.type_ann)))
                .collect(),
            return_type: Box::new(
                infer_or_checked_with(l, resolve, body)
                    .and_then(concrete)
                    .unwrap_or(Type::Void),
            ),
            required_params: params.len(),
        },

        ExpressionKind::Tuple(elements) => Type::Tuple(
            elements
                .iter()
                .map(|element| infer_or_checked_with(l, resolve, element))
                .collect::<Option<Vec<_>>>()?,
        ),

        // A spawn yields an opaque fiber handle. The native backend boxes the
        // scheduler id so printing and dynamic operations match the VM's
        // `Value::Fiber` representation without exposing the id.
        ExpressionKind::Spawn(_) => Type::Any,
        // A block's value is its trailing expression, or what it returns — the
        // second shape is how a lambda with a body block gives back a value.
        ExpressionKind::Block(block) => match block.statements.last().map(|s| &s.kind) {
            Some(StatementKind::Expression(expr)) | Some(StatementKind::Return(Some(expr))) => {
                infer_or_checked_with(l, resolve, expr)?
            }
            _ => Type::Void,
        },

        ExpressionKind::Select(arms) => arms
            .iter()
            .find_map(|arm| infer_or_checked_with(l, resolve, &arm.body))
            .filter(|ty| !matches!(ty, Type::Void))
            .unwrap_or(Type::Void),

        _ => return None,
    })
}

/// Whatever the checker recorded, falling back to [`infer_with`].
///
/// A name the caller resolved always wins: the checker erases enum payloads and
/// pattern bindings to `any`, and native code needs the real type. A recorded
/// `Any` is otherwise authoritative because it describes the boxed ABI; only
/// the few placeholder nodes listed by [`needs_structural_any`] are refined.
pub(super) fn infer_or_checked_with(
    l: &Lowerer<'_>,
    resolve: &dyn Fn(&str) -> Option<Type>,
    expr: &Expression,
) -> Option<Type> {
    if let ExpressionKind::Identifier(name) = &expr.kind {
        if let Some(ty) = resolve(name) {
            return Some(ty);
        }
    }
    match l.sema.expr_types.get(&expr.id) {
        Some(ty) if !matches!(ty, Type::Unknown | Type::TypeVar(_)) => {
            let recorded = l.normalize(ty.clone());
            // The checker records call expressions as `Any` while walking a
            // function body, even when the resolved declaration has an
            // explicit concrete return type.  The native ABI must use that
            // declaration rather than passing the raw return register to an
            // Any consumer (for example `println(area(point))`).  An
            // unannotated function still has an `Any` return in `l.funcs`, so
            // this refinement does not make dynamic calls look typed.
            let inferred_structural = match &expr.kind {
                ExpressionKind::Call { .. }
                | ExpressionKind::MethodCall { .. }
                | ExpressionKind::Binary { .. }
                | ExpressionKind::Unary { .. } => infer_with(l, resolve, expr),
                // The checker records built-in aggregate fields such as
                // `Range.inclusive` as `any`, while the native layout carries
                // their concrete representation. Refine only when the receiver
                // itself is statically known; a field read through a genuinely
                // dynamic receiver must stay boxed Any.
                ExpressionKind::FieldAccess { object, field } => {
                    let owner = infer_or_checked_with(l, resolve, object)?;
                    if matches!(owner, Type::Any) {
                        None
                    } else {
                        inferred_field_type(l, resolve, object, owner, field)
                    }
                }
                _ => None,
            };
            // The checker records a generic return such as `Pair<T>` using the
            // template spelling (`Pair$T`) even after the call arguments make
            // `T` concrete.  Prefer the native structural inference when both
            // spellings refer to the same aggregate template; otherwise a
            // field chain like `make(7).inner.value` would retain `T` all the
            // way to the load and be lowered as an unresolved type.
            let same_generic_template = match (&recorded, inferred_structural.as_ref()) {
                (Type::Struct(recorded), Some(Type::Struct(inferred)))
                | (Type::Enum(recorded), Some(Type::Enum(inferred)))
                | (Type::Class(recorded), Some(Type::Class(inferred))) => l
                    .generic_template_name(recorded)
                    .zip(l.generic_template_name(inferred))
                    .is_some_and(|(recorded, inferred)| recorded == inferred),
                _ => false,
            };
            if matches!(
                &expr.kind,
                ExpressionKind::Call { .. } | ExpressionKind::MethodCall { .. }
            ) && same_generic_template
            {
                return inferred_structural;
            }
            if matches!(recorded, Type::Any)
                && inferred_structural.as_ref().is_some_and(|inferred| {
                    !matches!(inferred, Type::Any | Type::Unknown | Type::TypeParam(_))
                })
            {
                return inferred_structural;
            }
            if matches!(recorded, Type::Any) && !needs_structural_any(expr) {
                // `Any` is an ABI-bearing semantic result, not a hint to
                // re-run inference. In particular, calls, dynamic indexes,
                // and conditional/match values must stay boxed even when a
                // first branch or argument happens to be an integer.
                Some(recorded)
            } else if is_uninformative(l, &recorded) {
                infer_with(l, resolve, expr).or(Some(recorded))
            } else {
                Some(recorded)
            }
        }
        _ => infer_with(l, resolve, expr),
    }
}

/// Whether an expression crosses the boxed `Any` ABI even when structural
/// inference can guess a concrete scalar from one operand or branch.
///
/// This shared form is used both while declaring globals and while lowering a
/// function body. Keeping the resolver explicit prevents global declarations
/// from depending on function-local binding state.
pub(super) fn dynamic_any_expression_with(
    l: &Lowerer<'_>,
    resolve: &dyn Fn(&str) -> Option<Type>,
    expr: &Expression,
) -> bool {
    let inferred_is_any =
        |value: &Expression| matches!(infer_or_checked_with(l, resolve, value), Some(Type::Any));
    match &expr.kind {
        ExpressionKind::Identifier(_) => inferred_is_any(expr),
        ExpressionKind::Call { .. } | ExpressionKind::MethodCall { .. } => inferred_is_any(expr),
        ExpressionKind::Index { object, .. } | ExpressionKind::FieldAccess { object, .. } => {
            inferred_is_any(object) || dynamic_any_expression_with(l, resolve, object)
        }
        ExpressionKind::Binary { left, op, right } => {
            if is_comparison(*op)
                || matches!(op, BinaryOp::And | BinaryOp::Or | BinaryOp::NullCoalesce)
            {
                return false;
            }
            if *op == BinaryOp::Add
                && (matches!(infer_or_checked_with(l, resolve, left), Some(Type::String))
                    || matches!(infer_or_checked_with(l, resolve, right), Some(Type::String)))
            {
                return false;
            }
            inferred_is_any(left)
                || inferred_is_any(right)
                || dynamic_any_expression_with(l, resolve, left)
                || dynamic_any_expression_with(l, resolve, right)
        }
        ExpressionKind::Unary { op, operand } => {
            !matches!(op, UnaryOp::Not) && dynamic_any_expression_with(l, resolve, operand)
        }
        ExpressionKind::IfExpr {
            then_expr,
            else_expr,
            ..
        } => {
            dynamic_any_expression_with(l, resolve, then_expr)
                || dynamic_any_expression_with(l, resolve, else_expr)
        }
        ExpressionKind::Block(block) => block
            .statements
            .last()
            .and_then(|statement| match &statement.kind {
                StatementKind::Expression(value) | StatementKind::Return(Some(value)) => {
                    Some(value)
                }
                _ => None,
            })
            .is_some_and(|value| dynamic_any_expression_with(l, resolve, value)),
        _ => false,
    }
}

/// A few checker nodes intentionally use `Any` as a placeholder for a
/// concrete native representation. Their structural forms are unambiguous:
/// ranges are native `Range` objects. Every other recorded `Any` is authoritative
/// and must remain a tagged dynamic value.
pub(super) fn needs_structural_any(expr: &Expression) -> bool {
    matches!(&expr.kind, ExpressionKind::Range { .. })
}

/// Whether a recorded type says nothing native code can act on.
///
/// `any` is the obvious one. `any?` is the same story one level in: the checker
/// records `Optional(Any)` for every `?.`, so taking it at face value would lose
/// the field's real type.
pub(super) fn is_uninformative(l: &Lowerer<'_>, ty: &Type) -> bool {
    match ty {
        Type::Any => true,
        // A bare `Box` names a template, not a type: it has no size until its
        // arguments are known, so the instantiated name has to come from
        // structural inference instead.
        Type::Struct(name) | Type::Enum(name) | Type::Class(name) => {
            l.layouts.generics.contains_key(name)
        }
        // The checker erases generics, so a call to `identity(42)` is recorded
        // as returning `T`. Native code needs the `int`, which only structural
        // inference over the call site can supply.
        Type::TypeParam(_) => true,
        Type::Optional(inner) => is_uninformative(l, inner),
        _ => false,
    }
}

impl<'a, 'b, 'c> FuncGen<'a, 'b, 'c> {
    /// Type of a name visible from this function: a local binding, else a global.
    pub(super) fn binding_type(&self, name: &str) -> Option<Type> {
        match self.lookup(name)? {
            Binding::Local { ty, .. } => Some(ty),
            Binding::Global(global) => Some(global.ty),
        }
    }

    pub(super) fn infer_or_checked(&self, expr: &Expression) -> Option<Type> {
        infer_or_checked_with(self.l, &|name| self.binding_type(name), expr)
    }
}

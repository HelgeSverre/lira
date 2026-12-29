//! Generic monomorphization and type-argument inference.

use super::*;

// ====================================================================== //
// Generics                                                                //
// ====================================================================== //

impl<'a> Lowerer<'a> {
    /// Declare an instantiation of a generic function or method, queueing its
    /// body, and return the key it is registered under.
    ///
    /// Instantiating the same bindings twice is a no-op, which is what makes a
    /// generic that calls itself terminate.
    pub(super) fn instantiate_fn(
        &mut self,
        template_key: &str,
        args: &[Type],
        span: &Span,
    ) -> CodegenResult<String> {
        let index = *self.generic_index.get(template_key).ok_or_else(|| {
            CodegenError::unsupported_at(format!("`{}` is not generic", template_key), span)
        })?;
        let template = &self.generic_fns[index];
        if template.type_params.len() != args.len() {
            return Err(CodegenError::unsupported_at(
                format!(
                    "`{}` takes {} type argument(s), not {}",
                    template_key,
                    template.type_params.len(),
                    args.len()
                ),
                span,
            ));
        }
        let key = mangle(template_key, args);
        if self.instances.contains_key(&key) {
            return Ok(key);
        }

        let bindings: HashMap<String, Type> = template
            .type_params
            .iter()
            .cloned()
            .zip(args.iter().cloned())
            .collect();
        let in_scope: HashSet<String> = template.type_params.iter().cloned().collect();
        let owner = template.owner.clone();
        let owner_param_count = template.owner_param_count;
        let params = template.params.clone();
        let return_type = template.return_type.clone();
        // The owner's arguments are the trailing ones; a method with type
        // parameters of its own puts those first.
        let owner_args: Vec<Type> = args[args.len() - owner_param_count..].to_vec();

        // Resolve the signature under the bindings, exactly as the body will be.
        let previous = std::mem::replace(&mut self.bindings, bindings.clone());
        let mut param_infos = Vec::with_capacity(params.len());
        let mut failure = None;
        for param in &params {
            let ty = if is_receiver(&param.name) {
                match &owner {
                    Some(type_name) if owner_param_count > 0 => {
                        Type::Struct(mangle(type_name, &owner_args))
                    }
                    Some(type_name) => self.user_type(type_name),
                    None => {
                        failure = Some(CodegenError::unsupported_at(
                            "`self` outside of a method",
                            &param.span,
                        ));
                        break;
                    }
                }
            } else {
                match self.resolve_ann(&param.type_ann, &in_scope) {
                    Ok(ty) => ty,
                    Err(error) => {
                        failure = Some(error);
                        break;
                    }
                }
            };
            param_infos.push(ParamInfo {
                name: param.name.clone(),
                ty,
                default: param.default.clone(),
                is_mutable: param.is_mutable,
            });
        }
        let ret = match return_type.as_ref() {
            Some(t) => match self.resolve_ann(t, &in_scope) {
                Ok(ty) => ty,
                Err(error) => {
                    self.bindings = previous;
                    return Err(error);
                }
            },
            None => Type::Any,
        };
        self.bindings = previous;
        if let Some(error) = failure {
            return Err(error);
        }

        let sig = self.signature_for(&param_infos, &ret)?;
        let symbol = format!("lira__{}", sanitise_symbol(&key));
        let func_id = self
            .module
            .declare_function(&symbol, Linkage::Local, &sig)
            .map_err(|e| CodegenError::internal(e.to_string()))?;

        self.funcs.insert(
            key.clone(),
            FnInfo {
                symbol,
                target: FnTarget::Local(func_id),
                params: param_infos,
                ret,
                owner: owner.clone(),
            },
        );
        self.instances.insert(key.clone(), index);
        self.pending_instances.push(PendingInstance {
            key: key.clone(),
            template: index,
            bindings,
        });
        Ok(key)
    }

    /// Lower one queued instantiation, with its bindings in force.
    pub(super) fn lower_instance(&mut self, pending: &PendingInstance) -> CodegenResult<()> {
        // Copy the template out first: lowering borrows `self` mutably, and the
        // body is shared by every instantiation.
        let template = &self.generic_fns[pending.template];
        let name = template.name.clone();
        let params = template.params.clone();
        let return_type = template.return_type.clone();
        let body = template.body.clone();
        let span = template.span.clone();

        let decl = FnDeclRef {
            name: &name,
            type_params: &[],
            owner_type_params: None,
            params: &params,
            return_type: return_type.as_ref(),
            body: &body,
            span: &span,
        };
        // `lower_function` looks the signature up by key, so hand it the
        // instantiated one rather than the template's name.
        let previous = std::mem::replace(&mut self.bindings, pending.bindings.clone());
        let result = self.lower_function_as(&pending.key, decl);
        self.bindings = previous;
        result
    }

    /// Resolve a type annotation, instantiating any generic type it names.
    ///
    /// This is what makes `fn describe(o: Opt<int>)` build the `Opt$int` layout
    /// at declaration time, rather than waiting for something to construct one.
    pub(super) fn resolve_ann(
        &mut self,
        ann: &lirac::ast::TypeExpr,
        in_scope: &HashSet<String>,
    ) -> CodegenResult<Type> {
        use lirac::ast::TypeExprKind;
        match &ann.kind {
            TypeExprKind::Generic { name, args } if name == "Channel" => {
                let [element] = args.as_slice() else {
                    return Err(CodegenError::unsupported_at(
                        "`Channel` takes exactly one type argument",
                        &ann.span,
                    ));
                };
                Ok(Type::Channel(Box::new(
                    self.resolve_ann(element, in_scope)?,
                )))
            }
            TypeExprKind::Generic { name, args } if self.layouts.generics.contains_key(name) => {
                let mut resolved = Vec::with_capacity(args.len());
                for arg in args {
                    resolved.push(self.resolve_ann(arg, in_scope)?);
                }
                let resolved: Vec<Type> = resolved
                    .iter()
                    .map(|ty| substitute(ty, &self.bindings))
                    .collect();
                // Still generic — this is a template's own signature, not a use.
                if resolved.iter().any(|ty| matches!(ty, Type::TypeParam(_))) {
                    return Ok(Type::Struct(mangle(name, &resolved)));
                }
                let name = name.clone();
                let span = ann.span.clone();
                self.instantiate_type(&name, &resolved, &span)
            }
            TypeExprKind::Optional(inner) => {
                Ok(Type::Optional(Box::new(self.resolve_ann(inner, in_scope)?)))
            }
            TypeExprKind::Array(inner) => {
                Ok(Type::Array(Box::new(self.resolve_ann(inner, in_scope)?)))
            }
            _ => {
                if self.bindings.is_empty() {
                    Ok(self.normalize(layout::type_of_ann_in(ann, in_scope)))
                } else {
                    let mut effective: HashSet<String> = in_scope.clone();
                    effective.extend(self.bindings.keys().cloned());
                    Ok(self.normalize(layout::type_of_ann_in(ann, &effective)))
                }
            }
        }
    }

    /// Instantiate a generic aggregate and its methods, returning the concrete
    /// type. `Box<int>` becomes `Struct("Box$int")`.
    pub(super) fn instantiate_type(
        &mut self,
        name: &str,
        args: &[Type],
        span: &Span,
    ) -> CodegenResult<Type> {
        let mangled = self.layouts.instantiate(name, args)?;
        self.type_instances
            .entry(mangled.clone())
            .or_insert_with(|| (name.to_string(), args.to_vec()));
        // Guard against re-entry: resolving a method's signature can name the
        // very type being instantiated.
        if !self.instantiated_types.insert(mangled.clone()) {
            return Ok(self.user_type(&mangled));
        }
        // The methods are registered under the mangled owner so an ordinary
        // method call finds them.
        let templates: Vec<(String, usize)> = self
            .generic_index
            .iter()
            .filter(|(key, _)| key.starts_with(&format!("{}::", name)))
            .map(|(key, index)| (key.clone(), *index))
            .collect();
        for (key, index) in templates {
            let template = &self.generic_fns[index];
            if template.type_params.len() != args.len() {
                continue;
            }
            let method = template.name.clone();
            let instance = self.instantiate_fn(&key, args, span)?;
            // Re-register under `Box$int::get` so method dispatch resolves it.
            if let Some(info) = self.funcs.get(&instance) {
                let cloned = FnInfo {
                    symbol: info.symbol.clone(),
                    target: info.target.clone(),
                    params: info.params.clone(),
                    ret: info.ret.clone(),
                    owner: Some(mangled.clone()),
                };
                self.funcs.insert(fn_key(Some(&mangled), &method), cloned);
            }
        }
        Ok(self.user_type(&mangled))
    }

    /// Recover the generic aggregate template behind a concrete mangled name.
    /// The explicit map is authoritative; the prefix fallback also lets type
    /// inference inspect a literal before its layout has been instantiated.
    pub(super) fn generic_template_name<'b>(&'b self, concrete: &str) -> Option<&'b str> {
        if let Some((name, _)) = self.type_instances.get(concrete) {
            return Some(name);
        }
        self.layouts
            .generics
            .keys()
            .find(|name| concrete.starts_with(&format!("{}$", name)))
            .map(String::as_str)
    }
}

impl ParamInfo {
    pub(super) fn clone_info(&self) -> ParamInfo {
        ParamInfo {
            name: self.name.clone(),
            ty: self.ty.clone(),
            default: self.default.clone(),
            is_mutable: self.is_mutable,
        }
    }
}

impl Clone for ParamInfo {
    fn clone(&self) -> Self {
        self.clone_info()
    }
}

/// The instantiated name of a generic struct literal, from the values its
/// fields were given. `None` when the type is not generic.
pub(super) fn generic_literal_type(
    l: &Lowerer<'_>,
    resolve: &dyn Fn(&str) -> Option<Type>,
    name: &str,
    fields: &[(String, Expression)],
) -> Option<Type> {
    let args = generic_literal_args(l, resolve, name, fields)?;
    // The template says which kind it is; the layout may not exist yet, and
    // `user_type` would guess "struct" for a name it has not seen.
    Some(Type::Struct(mangle(name, &args)))
}

pub(super) fn generic_literal_args(
    l: &Lowerer<'_>,
    resolve: &dyn Fn(&str) -> Option<Type>,
    name: &str,
    fields: &[(String, Expression)],
) -> Option<Vec<Type>> {
    let template = l.layouts.generics.get(name)?;
    let in_scope: HashSet<String> = template.type_params.iter().cloned().collect();
    let mut bindings = HashMap::new();
    for (field_name, declared) in &template.fields {
        let Some((_, value)) = fields.iter().find(|(given, _)| given == field_name) else {
            continue;
        };
        unify_declared_expression(l, resolve, declared, value, &in_scope, &mut bindings)?;
    }
    let args: Vec<Type> = template
        .type_params
        .iter()
        .map(|param| bindings.get(param).cloned())
        .collect::<Option<_>>()?;
    Some(args)
}

/// Unify a field annotation with its expression, preserving the structure of
/// nested generic aggregates. The erased checker type for `Box<T>` is the
/// opaque name `Box$T`; a nested `Box { value: 1 }` still carries the concrete
/// argument in its literal fields, so use that expression before falling back
/// to the flattened type name.
pub(super) fn unify_declared_expression(
    l: &Lowerer<'_>,
    resolve: &dyn Fn(&str) -> Option<Type>,
    declared: &lirac::ast::TypeExpr,
    value: &Expression,
    in_scope: &HashSet<String>,
    bindings: &mut HashMap<String, Type>,
) -> Option<()> {
    let actual = infer_or_checked_with(l, resolve, value)?;
    // A present value flows directly into an optional field. Peel only the
    // declared wrapper for inference so a `Maybe<T>` constructor can determine
    // the `T` in a declared `Maybe<T>?`; null itself intentionally carries no
    // type information.
    let declared = match (&declared.kind, &actual) {
        (lirac::ast::TypeExprKind::Optional(inner), actual)
            if !matches!(actual, Type::Optional(_) | Type::Null) =>
        {
            inner.as_ref()
        }
        _ => declared,
    };
    if let lirac::ast::TypeExprKind::Generic { name, args } = &declared.kind {
        if l.layouts.generics.contains_key(name) {
            let nested = match &value.kind {
                ExpressionKind::StructLiteral {
                    name: Some(literal_name),
                    fields,
                } if literal_name == name => generic_literal_args(l, resolve, name, fields),
                _ => match &actual {
                    Type::Struct(_) | Type::Enum(_) | Type::Class(_) => {
                        l.generic_owner_args(name, &actual)
                    }
                    _ => None,
                },
            };
            if let Some(nested) = nested {
                for (argument, concrete) in args.iter().zip(nested) {
                    unify(
                        &layout::type_of_ann_in(argument, in_scope),
                        &concrete,
                        bindings,
                    );
                }
                return Some(());
            }
        }
    }
    unify(
        &layout::type_of_ann_in(declared, in_scope),
        &actual,
        bindings,
    );
    Some(())
}

/// Infer a field's concrete type while its generic aggregate layout is still
/// waiting for the receiver call to be lowered. This matters for expressions
/// such as `make(42).value`: `make` supplies all arguments, but the layout is
/// only materialized by its native instantiation queue.
pub(super) fn generic_field_type(
    l: &Lowerer<'_>,
    resolve: &dyn Fn(&str) -> Option<Type>,
    receiver: &Expression,
    concrete_name: &str,
    field: &str,
) -> Option<Type> {
    let template_name = l.generic_template_name(concrete_name)?;
    let template = l.layouts.generics.get(template_name)?;
    let arguments = match &receiver.kind {
        ExpressionKind::StructLiteral {
            name: Some(name),
            fields,
        } if name == template_name => generic_literal_args(l, resolve, name, fields)?,
        ExpressionKind::Call {
            callee,
            type_args,
            args,
        } => {
            let arg_types = args
                .iter()
                .map(|arg| infer_or_checked_with(l, resolve, &arg.value))
                .collect::<Option<Vec<_>>>()?;
            let explicit = type_args
                .iter()
                .map(|arg| l.normalize(layout::type_of_ann(arg)))
                .collect::<Vec<_>>();
            let (function, receiver_ty, receiver_args) = match &callee.kind {
                ExpressionKind::Identifier(function) => (function.clone(), None, None),
                ExpressionKind::FieldAccess { object, field } => {
                    if let ExpressionKind::Identifier(type_name) = &object.kind {
                        if resolve(type_name).is_none()
                            && (l.layouts.is_aggregate(type_name)
                                || l.layouts.generics.contains_key(type_name))
                        {
                            (fn_key(Some(type_name), field), None, None)
                        } else {
                            let receiver_ty = infer_or_checked_with(l, resolve, object)?;
                            let name = match &receiver_ty {
                                Type::Struct(name) | Type::Enum(name) | Type::Class(name) => name,
                                _ => return None,
                            };
                            let template_name = l.generic_template_name(name)?;
                            let owner_args = l.generic_owner_args_for_expr(
                                template_name,
                                &receiver_ty,
                                object,
                                resolve,
                            );
                            (
                                fn_key(Some(template_name), field),
                                Some(receiver_ty),
                                owner_args,
                            )
                        }
                    } else {
                        let receiver_ty = infer_or_checked_with(l, resolve, object)?;
                        let name = match &receiver_ty {
                            Type::Struct(name) | Type::Enum(name) | Type::Class(name) => name,
                            _ => return None,
                        };
                        let template_name = l.generic_template_name(name)?;
                        let owner_args = l.generic_owner_args_for_expr(
                            template_name,
                            &receiver_ty,
                            object,
                            resolve,
                        );
                        (
                            fn_key(Some(template_name), field),
                            Some(receiver_ty),
                            owner_args,
                        )
                    }
                }
                _ => return None,
            };
            let index = *l.generic_index.get(&function)?;
            let bindings = l
                .infer_type_args(
                    &function,
                    &arg_types,
                    &explicit,
                    receiver_ty.as_ref(),
                    receiver_args.as_deref(),
                )?
                .into_iter()
                .zip(l.generic_fns[index].type_params.iter())
                .map(|(ty, name)| (name.clone(), ty))
                .collect::<HashMap<_, _>>();
            let return_type = l.generic_fns[index].return_type.as_ref()?;
            let lirac::ast::TypeExprKind::Generic { name, args } = &return_type.kind else {
                return None;
            };
            if name != template_name || args.len() != template.type_params.len() {
                return None;
            }
            args.iter()
                .map(|arg| bound_type_of_ann(l, arg, &bindings))
                .collect::<Vec<_>>()
        }
        _ => return None,
    };
    let (_, annotation) = template.fields.iter().find(|(name, _)| name == field)?;
    let bindings = template
        .type_params
        .iter()
        .cloned()
        .zip(arguments)
        .collect::<HashMap<_, _>>();
    Some(bound_type_of_ann(l, annotation, &bindings))
}

/// The instantiated name of a generic enum variant, from the payload it was
/// given. `None` when the enum is not generic.
pub(super) fn generic_variant_type(
    l: &Lowerer<'_>,
    resolve: &dyn Fn(&str) -> Option<Type>,
    enum_name: &str,
    variant_name: &str,
    args: &[Argument],
) -> Option<Type> {
    let template = l.layouts.generics.get(enum_name)?;
    let in_scope: HashSet<String> = template.type_params.iter().cloned().collect();
    let mut bindings = HashMap::new();
    if let Some((_, payloads)) = template
        .variants
        .iter()
        .find(|(name, _)| name == variant_name)
    {
        for (declared, arg) in payloads.iter().zip(args) {
            unify_declared_expression(l, resolve, declared, &arg.value, &in_scope, &mut bindings)?;
        }
    }
    let arguments: Vec<Type> = template
        .type_params
        .iter()
        .map(|param| bindings.get(param).cloned().unwrap_or(Type::Int))
        .collect();
    Some(Type::Enum(mangle(enum_name, &arguments)))
}

/// Match a declared type against an actual one, recording what each type
/// parameter must be.
///
/// This is the whole of type-argument inference: the checker erases generics
/// and records no instantiations, so `identity(42)` only says `T = int` by
/// lining the declaration up against the argument.
pub(super) fn unify(declared: &Type, actual: &Type, bindings: &mut HashMap<String, Type>) {
    match (declared, actual) {
        (Type::TypeParam(name), concrete) => {
            // First binding wins; a later conflict is the checker's business.
            bindings
                .entry(name.clone())
                .or_insert_with(|| concrete.clone());
        }
        (Type::Array(want), Type::Array(got)) => unify(want, got, bindings),
        (Type::Optional(want), Type::Optional(got)) => unify(want, got, bindings),
        (Type::Map(wk, wv), Type::Map(gk, gv)) => {
            unify(wk, gk, bindings);
            unify(wv, gv, bindings);
        }
        (Type::Tuple(want), Type::Tuple(got)) if want.len() == got.len() => {
            for (w, g) in want.iter().zip(got) {
                unify(w, g, bindings);
            }
        }
        (
            Type::Function {
                params: wp,
                return_type: wr,
                ..
            },
            Type::Function {
                params: gp,
                return_type: gr,
                ..
            },
        ) => {
            for (w, g) in wp.iter().zip(gp) {
                unify(w, g, bindings);
            }
            unify(wr, gr, bindings);
        }
        (
            Type::Result {
                ok_type: wo,
                err_type: we,
            },
            Type::Result {
                ok_type: go,
                err_type: ge,
            },
        ) => {
            unify(wo, go, bindings);
            unify(we, ge, bindings);
        }
        _ => {}
    }
}

impl<'a> Lowerer<'a> {
    /// The declared parameter and return types of a generic template, still
    /// carrying their type parameters.
    pub(super) fn template_signature(&self, key: &str) -> Option<(Vec<Type>, Type, Vec<String>)> {
        let index = *self.generic_index.get(key)?;
        let template = &self.generic_fns[index];
        let in_scope: HashSet<String> = template.type_params.iter().cloned().collect();
        let params = template
            .params
            .iter()
            .filter(|p| !is_receiver(&p.name))
            .map(|p| layout::type_of_ann_in(&p.type_ann, &in_scope))
            .collect();
        let ret = template
            .return_type
            .as_ref()
            .map(|t| layout::type_of_ann_in(t, &in_scope))
            .unwrap_or(Type::Any);
        Some((params, ret, template.type_params.clone()))
    }

    /// Work out a generic call's type arguments from the types it is given.
    pub(super) fn infer_type_args(
        &self,
        key: &str,
        arg_types: &[Type],
        explicit: &[Type],
        receiver_ty: Option<&Type>,
        receiver_args: Option<&[Type]>,
    ) -> Option<Vec<Type>> {
        let (params, _, type_params) = self.template_signature(key)?;
        let template = &self.generic_fns[*self.generic_index.get(key)?];
        let owner_count = template.owner_param_count;
        let method_count = type_params.len().saturating_sub(owner_count);
        let owner_args = receiver_args.map(|args| args.to_vec()).or_else(|| {
            template
                .owner
                .as_deref()
                .and_then(|owner| receiver_ty.and_then(|ty| self.generic_owner_args(owner, ty)))
        });

        if !explicit.is_empty() {
            if owner_count == 0 {
                return (explicit.len() == type_params.len()).then(|| explicit.to_vec());
            }
            if explicit.len() == type_params.len() {
                // Accept the fully-qualified form as well as the method-only
                // form. This is useful for static calls where no receiver can
                // provide the owner arguments.
                return Some(explicit.to_vec());
            }
            if explicit.len() != method_count {
                return None;
            }
            let owner_args = owner_args?;
            let mut args = explicit.to_vec();
            args.extend(owner_args);
            return Some(args);
        }

        let mut bindings = HashMap::new();
        if owner_count > 0 {
            let owner_args = owner_args?;
            for (name, ty) in type_params.iter().skip(method_count).zip(owner_args.iter()) {
                bindings.insert(name.clone(), ty.clone());
            }
        }
        for (declared, actual) in params.iter().zip(arg_types) {
            unify(declared, actual, &mut bindings);
        }
        type_params
            .iter()
            .map(|name| bindings.get(name).cloned())
            .collect()
    }

    /// The result type of a generic call, once its arguments are known.
    pub(super) fn generic_call_type(
        &self,
        key: &str,
        arg_types: &[Type],
        explicit: &[Type],
        receiver_ty: Option<&Type>,
        receiver_args: Option<&[Type]>,
    ) -> Option<Type> {
        let args = self.infer_type_args(key, arg_types, explicit, receiver_ty, receiver_args)?;
        let template = &self.generic_fns[*self.generic_index.get(key)?];
        let bindings: HashMap<String, Type> =
            template.type_params.iter().cloned().zip(args).collect();
        Some(match &template.return_type {
            Some(ret) => bound_type_of_ann(self, ret, &bindings),
            None => Type::Any,
        })
    }

    /// Recover the concrete arguments carried by a generic aggregate receiver.
    /// The explicit instance map handles normal lowering; matching the concrete
    /// field layout is the immutable fallback used while inferring a nested call
    /// before its receiver expression has been emitted.
    pub(super) fn generic_owner_args(&self, owner: &str, receiver_ty: &Type) -> Option<Vec<Type>> {
        let name = match receiver_ty {
            Type::Struct(name) | Type::Enum(name) | Type::Class(name) => name,
            _ => return None,
        };
        if let Some((template, args)) = self.type_instances.get(name) {
            if template == owner {
                return Some(args.clone());
            }
        }
        let template = self.layouts.generics.get(owner)?;
        let layout = self.layouts.structs.get(name)?;
        if template.fields.is_empty() {
            return None;
        }
        let in_scope: HashSet<String> = template.type_params.iter().cloned().collect();
        let mut bindings = HashMap::new();
        for (field_name, declared) in &template.fields {
            let actual = layout.field(field_name)?.ty.clone();
            unify(
                &layout::type_of_ann_in(declared, &in_scope),
                &actual,
                &mut bindings,
            );
        }
        template
            .type_params
            .iter()
            .map(|param| bindings.get(param).cloned())
            .collect()
    }

    pub(super) fn generic_owner_args_for_expr(
        &self,
        owner: &str,
        receiver_ty: &Type,
        receiver: &Expression,
        resolve: &dyn Fn(&str) -> Option<Type>,
    ) -> Option<Vec<Type>> {
        self.generic_owner_args(owner, receiver_ty).or_else(|| {
            let ExpressionKind::StructLiteral {
                name: Some(name),
                fields,
            } = &receiver.kind
            else {
                if let ExpressionKind::Call {
                    callee,
                    type_args,
                    args,
                } = &receiver.kind
                {
                    let ExpressionKind::Identifier(function) = &callee.kind else {
                        return None;
                    };
                    let index = *self.generic_index.get(function)?;
                    let arg_types = args
                        .iter()
                        .map(|arg| infer_or_checked_with(self, resolve, &arg.value))
                        .collect::<Option<Vec<_>>>()?;
                    let explicit = type_args
                        .iter()
                        .map(|arg| self.normalize(layout::type_of_ann(arg)))
                        .collect::<Vec<_>>();
                    let inferred =
                        self.infer_type_args(function, &arg_types, &explicit, None, None)?;
                    let bindings = self.generic_fns[index]
                        .type_params
                        .iter()
                        .cloned()
                        .zip(inferred)
                        .collect::<HashMap<_, _>>();
                    let return_type = self.generic_fns[index].return_type.as_ref()?;
                    let lirac::ast::TypeExprKind::Generic { name, args } = &return_type.kind else {
                        return None;
                    };
                    if name != owner
                        || args.len() != self.layouts.generics.get(owner)?.type_params.len()
                    {
                        return None;
                    }
                    return Some(
                        args.iter()
                            .map(|arg| bound_type_of_ann(self, arg, &bindings))
                            .collect(),
                    );
                }
                return None;
            };
            (name == owner).then(|| generic_literal_args(self, resolve, name, fields))?
        })
    }
}

/// Resolve a type annotation under concrete generic bindings without mutating
/// the layout map. This is used while deciding the type of a call, before the
/// actual lowering has instantiated its returned aggregate.
pub(super) fn bound_type_of_ann(
    l: &Lowerer<'_>,
    ann: &lirac::ast::TypeExpr,
    bindings: &HashMap<String, Type>,
) -> Type {
    use lirac::ast::TypeExprKind;

    let recur = |inner: &lirac::ast::TypeExpr| bound_type_of_ann(l, inner, bindings);
    match &ann.kind {
        TypeExprKind::Named(name) => bindings
            .get(name)
            .cloned()
            .unwrap_or_else(|| l.normalize(layout::type_of_ann(ann))),
        TypeExprKind::Generic { name, args } if name == "Channel" && args.len() == 1 => {
            Type::Channel(Box::new(recur(&args[0])))
        }
        TypeExprKind::Generic { name, args } if l.layouts.generics.contains_key(name) => {
            let args: Vec<Type> = args.iter().map(recur).collect();
            let mangled = mangle(name, &args);
            if l.layouts.generics[name].variants.is_empty() {
                Type::Struct(mangled)
            } else {
                Type::Enum(mangled)
            }
        }
        TypeExprKind::Generic { .. } => {
            let in_scope: HashSet<String> = bindings.keys().cloned().collect();
            l.normalize(substitute(
                &layout::type_of_ann_in(ann, &in_scope),
                bindings,
            ))
        }
        TypeExprKind::Optional(inner) => Type::Optional(Box::new(recur(inner))),
        TypeExprKind::Function {
            params,
            return_type,
        } => Type::Function {
            params: params.iter().map(recur).collect(),
            return_type: Box::new(recur(return_type)),
            required_params: params.len(),
        },
        TypeExprKind::Tuple(items) => Type::Tuple(items.iter().map(recur).collect()),
        TypeExprKind::Array(inner) => Type::Array(Box::new(recur(inner))),
        TypeExprKind::Result { ok_type, err_type } => Type::Result {
            ok_type: Box::new(recur(ok_type)),
            err_type: Box::new(recur(err_type)),
        },
        TypeExprKind::Path(_) | TypeExprKind::Infer => l.normalize(layout::type_of_ann(ann)),
    }
}

impl<'a, 'b, 'c> FuncGen<'a, 'b, 'c> {
    /// Lower a call to a generic function or method, instantiating it first.
    ///
    /// Returns `Ok(None)` when `key` names no template, so the caller can carry
    /// on with ordinary dispatch.
    pub(super) fn lower_generic_call(
        &mut self,
        key: &str,
        self_value: Option<Value>,
        receiver_ty: Option<&Type>,
        args: &[Argument],
        type_args: &[Type],
        span: &Span,
    ) -> CodegenResult<Option<Option<Value>>> {
        if !self.l.generic_index.contains_key(key) {
            return Ok(None);
        }
        let arg_types: Vec<Type> = args
            .iter()
            .map(|arg| self.ty_of(&arg.value))
            .collect::<CodegenResult<_>>()?;
        let inferred = self
            .l
            .infer_type_args(key, &arg_types, type_args, receiver_ty, None)
            .ok_or_else(|| {
                CodegenError::unsupported_at(
                    format!(
                        "cannot work out the type arguments for `{}` from this call; \
                         write them explicitly",
                        key
                    ),
                    span,
                )
            })?;
        let instance = self.l.instantiate_fn(key, &inferred, span)?;
        self.lower_user_call(&instance, self_value, args, span)
            .map(Some)
    }
}

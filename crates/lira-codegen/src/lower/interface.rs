//! Interface specifications, witness tables, and method adapter thunks.

use super::*;

impl<'a> Lowerer<'a> {
    /// Emit the immutable specification for an interface declaration.
    pub(super) fn ensure_interface_spec(&mut self, name: &str) -> CodegenResult<DataId> {
        if let Some(id) = self.interface_specs.get(name) {
            return Ok(*id);
        }
        let interface = self
            .layouts
            .interfaces
            .get(name)
            .cloned()
            .ok_or_else(|| CodegenError::unsupported(format!("unknown interface `{name}`")))?;
        let mut methods = DataDescription::new();
        methods.define(vec![0u8; interface.methods.len() * 16].into_boxed_slice());
        methods.set_align(8);
        let methods_symbol = format!("lira__interface_methods__{}", sanitise_symbol(name));
        let methods_id = self
            .module
            .declare_data(&methods_symbol, Linkage::Local, false, false)
            .map_err(|e| CodegenError::internal(e.to_string()))?;
        for (index, method) in interface.methods.iter().enumerate() {
            let method_name = self.ensure_string_data(&method.name)?;
            let signature = self.ensure_string_data(&interface_method_signature(method))?;
            let name_ref = self.module.declare_data_in_data(method_name, &mut methods);
            methods.write_data_addr((index * 16) as u32, name_ref, 0);
            let signature_ref = self.module.declare_data_in_data(signature, &mut methods);
            methods.write_data_addr((index * 16 + 8) as u32, signature_ref, 0);
        }
        self.module
            .define_data(methods_id, &methods)
            .map_err(|e| CodegenError::internal(e.to_string()))?;

        let mut spec = DataDescription::new();
        let mut spec_image = vec![0u8; 16];
        spec_image[..8].copy_from_slice(&(interface.methods.len() as u64).to_le_bytes());
        spec.define(spec_image.into_boxed_slice());
        spec.set_align(8);
        let methods_ref = self.module.declare_data_in_data(methods_id, &mut spec);
        spec.write_data_addr(8, methods_ref, 0);
        let symbol = format!("lira__interface_spec__{}", sanitise_symbol(name));
        let id = self
            .module
            .declare_data(&symbol, Linkage::Local, false, false)
            .map_err(|e| CodegenError::internal(e.to_string()))?;
        self.module
            .define_data(id, &spec)
            .map_err(|e| CodegenError::internal(e.to_string()))?;
        self.interface_specs.insert(name.to_owned(), id);
        Ok(id)
    }

    pub(super) fn interface_impl_key(&self, source: &Type, method: &str) -> Option<String> {
        let source = self.normalize(source.clone());
        match source {
            Type::Class(mut name) | Type::Struct(mut name) => loop {
                let key = fn_key(Some(&name), method);
                if self.funcs.contains_key(&key) {
                    return Some(key);
                }
                let parent = self
                    .layouts
                    .structs
                    .get(&name)
                    .and_then(|layout| layout.parent.clone())?;
                name = parent;
            },
            other => {
                self.builtin_impl_names_for(&other, method)
                    .or_else(|| match (&other, method) {
                        (Type::String, "len") => Some("@intrinsic:string.len".to_owned()),
                        (Type::Array(_), "len") => Some("@intrinsic:array.len".to_owned()),
                        (Type::Array(_), "push") => Some("@intrinsic:array.push".to_owned()),
                        (Type::Array(_), "pop") => Some("@intrinsic:array.pop".to_owned()),
                        _ => None,
                    })
            }
        }
    }

    pub(super) fn builtin_impl_names_for(&self, ty: &Type, method: &str) -> Option<String> {
        builtin_impl_names(ty).into_iter().find_map(|name| {
            let key = fn_key(Some(&name), method);
            self.funcs.contains_key(&key).then_some(key)
        })
    }

    pub(super) fn ensure_interface_witness(
        &mut self,
        source: &Type,
        target: &str,
    ) -> CodegenResult<DataId> {
        let source = self.normalize(source.clone());
        let key = format!("{}=>{}", interface_type_key(&source), target);
        if let Some(id) = self.interface_witnesses.get(&key) {
            return Ok(*id);
        }
        let interface = self
            .layouts
            .interfaces
            .get(target)
            .cloned()
            .ok_or_else(|| CodegenError::unsupported(format!("unknown interface `{target}`")))?;
        let spec_id = self.ensure_interface_spec(target)?;
        let mut thunk_ids = Vec::with_capacity(interface.methods.len());
        for method in &interface.methods {
            let impl_key = if let Type::Interface(source_name) = &source {
                let source_interface =
                    self.layouts.interfaces.get(source_name).ok_or_else(|| {
                        CodegenError::unsupported(format!("unknown interface `{source_name}`"))
                    })?;
                if source_interface.method(&method.name).is_none() {
                    return Err(CodegenError::unsupported(format!(
                        "interface `{source_name}` has no method `{}`",
                        method.name
                    )));
                }
                String::new()
            } else {
                let Some(impl_key) = self.interface_impl_key(&source, &method.name) else {
                    return Err(CodegenError::unsupported(format!(
                        "type `{}` has no implementation for interface method `{}.{}`",
                        source.display_name(),
                        target,
                        method.name
                    )));
                };
                if !impl_key.starts_with("@intrinsic:") && !self.funcs.contains_key(&impl_key) {
                    return Err(CodegenError::internal(format!(
                        "interface implementation `{impl_key}` vanished"
                    )));
                }
                impl_key
            };
            let mut sig = Signature::new(self.call_conv);
            sig.params.push(AbiParam::new(self.pointer_ty));
            for param in method.params.iter().skip(1) {
                let clif = repr_of(&param.ty)?.clif(self.pointer_ty).ok_or_else(|| {
                    CodegenError::unsupported("interface method parameter cannot be `void`")
                })?;
                sig.params.push(AbiParam::new(clif));
            }
            if let Some(clif) = repr_of(&method_return(&method.signature))?.clif(self.pointer_ty) {
                sig.returns.push(AbiParam::new(clif));
            }
            let symbol = format!(
                "lira__interface_thunk__{}__{}__{}",
                sanitise_symbol(&interface_type_key(&source)),
                sanitise_symbol(target),
                sanitise_symbol(&method.name)
            );
            let func_id = self
                .module
                .declare_function(&symbol, Linkage::Local, &sig)
                .map_err(|e| CodegenError::internal(e.to_string()))?;
            self.pending_interface_thunks.push(PendingInterfaceThunk {
                symbol,
                func_id,
                source_ty: source.clone(),
                method: method.clone(),
                impl_key,
            });
            thunk_ids.push(func_id);
        }

        let mut witness = DataDescription::new();
        let payload_kind = interface_payload_kind(&source)?;
        let mut witness_image = vec![0u8; 16 + thunk_ids.len() * 8];
        witness_image[8..12].copy_from_slice(&payload_kind.to_le_bytes());
        witness_image[12..16].copy_from_slice(&(thunk_ids.len() as u32).to_le_bytes());
        witness.define(witness_image.into_boxed_slice());
        witness.set_align(8);
        let spec_ref = self.module.declare_data_in_data(spec_id, &mut witness);
        witness.write_data_addr(0, spec_ref, 0);
        for (index, func_id) in thunk_ids.iter().enumerate() {
            let func_ref = self.module.declare_func_in_data(*func_id, &mut witness);
            witness.write_function_addr((16 + index * 8) as u32, func_ref);
        }
        let symbol = format!(
            "lira__interface_witness__{}__{}",
            sanitise_symbol(&interface_type_key(&source)),
            sanitise_symbol(target)
        );
        let id = self
            .module
            .declare_data(&symbol, Linkage::Local, false, false)
            .map_err(|e| CodegenError::internal(e.to_string()))?;
        self.module
            .define_data(id, &witness)
            .map_err(|e| CodegenError::internal(e.to_string()))?;
        self.interface_witnesses.insert(key, id);
        Ok(id)
    }

    /// Emit one interface witness adapter.  The ABI is intentionally typed at
    /// the Cranelift boundary even though the C witness stores erased function
    /// pointers: this keeps incompatible signatures a lowering error instead
    /// of an ABI reinterpretation.
    pub(super) fn lower_interface_thunk(
        &mut self,
        pending: &PendingInterfaceThunk,
    ) -> CodegenResult<()> {
        if let Type::Interface(source_name) = &pending.source_ty {
            return self.lower_interface_forward_thunk(pending, source_name);
        }
        if pending.impl_key.starts_with("@intrinsic:") {
            return self.lower_interface_intrinsic_thunk(pending);
        }
        let info = self
            .funcs
            .get(&pending.impl_key)
            .ok_or_else(|| CodegenError::internal("interface implementation disappeared"))?;
        let impl_params = info.params.clone();
        let impl_ret = info.ret.clone();
        let target_ret = method_return(&pending.method.signature);
        if impl_params.len() != pending.method.params.len() {
            return Err(CodegenError::unsupported(format!(
                "interface method `{}` and implementation `{}` have incompatible arity",
                pending.method.name, pending.impl_key
            )));
        }
        for (implementation, interface) in impl_params.iter().zip(&pending.method.params) {
            if is_receiver(&interface.name) {
                continue;
            }
            if repr_of(&implementation.ty)?.clif(self.pointer_ty).is_none()
                || repr_of(&interface.ty)?.clif(self.pointer_ty).is_none()
            {
                return Err(CodegenError::unsupported(format!(
                    "interface method `{}` contains a void parameter",
                    pending.method.name
                )));
            }
        }
        let sig = {
            let mut sig = Signature::new(self.call_conv);
            sig.params.push(AbiParam::new(self.pointer_ty));
            for param in pending.method.params.iter().skip(1) {
                sig.params.push(AbiParam::new(
                    repr_of(&param.ty)?.clif(self.pointer_ty).ok_or_else(|| {
                        CodegenError::unsupported("interface method parameter cannot be `void`")
                    })?,
                ));
            }
            if let Some(ret) = repr_of(&target_ret)?.clif(self.pointer_ty) {
                sig.returns.push(AbiParam::new(ret));
            }
            sig
        };
        let frontend_config = self.module.target_config();
        let mut ctx = self.module.make_context();
        ctx.func.signature = sig;
        let mut builder_ctx = FunctionBuilderContext::new();
        {
            let mut builder = FunctionBuilder::new(&mut ctx.func, &mut builder_ctx);
            let entry = builder.create_block();
            builder.append_block_params_for_function_params(entry);
            builder.switch_to_block(entry);
            let mut gen = FuncGen::new(self, builder, target_ret.clone());
            let interface_value = gen.builder.block_params(entry)[0];
            let payload_kind = interface_payload_kind(&pending.source_ty)?;
            let kind = gen
                .builder
                .ins()
                .iconst(types::I32, i64::from(payload_kind));
            let raw = gen.call_rt_value("lira_rt_interface_payload", &[interface_value, kind])?;
            let source_value = gen.slot_to_value(raw, &pending.source_ty)?;
            let mut call_args = Vec::with_capacity(impl_params.len());
            call_args.push(source_value);
            for (index, implementation) in impl_params.iter().enumerate().skip(1) {
                let target_param = &pending.method.params[index].ty;
                let value = gen.builder.block_params(entry)[index];
                call_args.push(gen.coerce(
                    value,
                    target_param,
                    &implementation.ty,
                    &Span { line: 0, column: 0 },
                )?);
            }

            let source_class = match &pending.source_ty {
                Type::Class(name) | Type::Struct(name)
                    if gen
                        .l
                        .layouts
                        .structs
                        .get(name)
                        .is_some_and(|layout| layout.is_class) =>
                {
                    Some(name.as_str())
                }
                _ => None,
            };
            let call =
                if let Some(class) = source_class {
                    let layout =
                        gen.l.layouts.structs.get(class).ok_or_else(|| {
                            CodegenError::internal("missing interface class layout")
                        })?;
                    let slot = layout.vtable_slot(&pending.method.name).ok_or_else(|| {
                        CodegenError::unsupported(format!(
                            "class `{class}` has no method `{}`",
                            pending.method.name
                        ))
                    })?;
                    let pointer_ty = gen.pointer_ty();
                    let vtable = gen.builder.ins().load(
                        pointer_ty,
                        MemFlagsData::trusted(),
                        source_value,
                        CLASS_VTABLE_OFFSET,
                    );
                    let code = gen.builder.ins().load(
                        pointer_ty,
                        MemFlagsData::trusted(),
                        vtable,
                        slot as i32 * SLOT_SIZE,
                    );
                    let call_sig = gen.l.signature_for_types(
                        impl_params.iter().map(|p| &p.ty),
                        &impl_ret,
                        || CodegenError::unsupported("implementation parameter cannot be `void`"),
                    )?;
                    let sig_ref = gen.builder.import_signature(call_sig);
                    gen.builder.ins().call_indirect(sig_ref, code, &call_args)
                } else {
                    let func_id = gen
                        .l
                        .funcs
                        .get(&pending.impl_key)
                        .ok_or_else(|| CodegenError::internal("interface implementation missing"))?
                        .func_id;
                    let func_ref = gen.func_ref_by_id(func_id);
                    gen.builder.ins().call(func_ref, &call_args)
                };
            let results = gen.builder.inst_results(call).to_vec();
            if matches!(target_ret, Type::Void) {
                gen.builder.ins().return_(&[]);
            } else {
                let result = results.first().copied().ok_or_else(|| {
                    CodegenError::internal("interface implementation returned no value")
                })?;
                let result =
                    gen.coerce(result, &impl_ret, &target_ret, &Span { line: 0, column: 0 })?;
                gen.builder.ins().return_(&[result]);
            }
            gen.builder.seal_all_blocks();
            gen.builder.finalize(frontend_config);
        }
        self.module
            .define_function(pending.func_id, &mut ctx)
            .map_err(|e| CodegenError::internal(format!("{}: {e}", pending.symbol)))?;
        self.module.clear_context(&mut ctx);
        Ok(())
    }

    pub(super) fn lower_interface_intrinsic_thunk(
        &mut self,
        pending: &PendingInterfaceThunk,
    ) -> CodegenResult<()> {
        let target_ret = method_return(&pending.method.signature);
        let mut sig = Signature::new(self.call_conv);
        sig.params.push(AbiParam::new(self.pointer_ty));
        for param in pending.method.params.iter().skip(1) {
            sig.params.push(AbiParam::new(
                repr_of(&param.ty)?.clif(self.pointer_ty).ok_or_else(|| {
                    CodegenError::unsupported("interface method parameter cannot be `void`")
                })?,
            ));
        }
        if let Some(ret) = repr_of(&target_ret)?.clif(self.pointer_ty) {
            sig.returns.push(AbiParam::new(ret));
        }
        let frontend_config = self.module.target_config();
        let mut ctx = self.module.make_context();
        ctx.func.signature = sig;
        let mut builder_ctx = FunctionBuilderContext::new();
        {
            let mut builder = FunctionBuilder::new(&mut ctx.func, &mut builder_ctx);
            let entry = builder.create_block();
            builder.append_block_params_for_function_params(entry);
            builder.switch_to_block(entry);
            let mut gen = FuncGen::new(self, builder, target_ret.clone());
            let receiver = gen.builder.block_params(entry)[0];
            let kind = gen.builder.ins().iconst(types::I32, 0);
            let raw = gen.call_rt_value("lira_rt_interface_payload", &[receiver, kind])?;
            let source_value = gen.slot_to_value(raw, &pending.source_ty)?;
            let intrinsic = pending.impl_key.as_str();
            let result = match intrinsic {
                "@intrinsic:string.len" => {
                    if pending.method.params.len() != 1 {
                        return Err(CodegenError::unsupported(
                            "String.len interface signature is incompatible",
                        ));
                    }
                    let value = gen.call_rt_value("lira_rt_str_len", &[source_value])?;
                    if matches!(target_ret, Type::Void) {
                        None
                    } else {
                        Some(gen.coerce(
                            value,
                            &Type::Int,
                            &target_ret,
                            &Span { line: 0, column: 0 },
                        )?)
                    }
                }
                "@intrinsic:array.len" => {
                    if pending.method.params.len() != 1 {
                        return Err(CodegenError::unsupported(
                            "Array.len interface signature is incompatible",
                        ));
                    }
                    let value = gen.call_rt_value("lira_rt_array_len", &[source_value])?;
                    if matches!(target_ret, Type::Void) {
                        None
                    } else {
                        Some(gen.coerce(
                            value,
                            &Type::Int,
                            &target_ret,
                            &Span { line: 0, column: 0 },
                        )?)
                    }
                }
                "@intrinsic:array.push" => {
                    let Type::Array(element_ty) = &pending.source_ty else {
                        return Err(CodegenError::internal(
                            "array push intrinsic has non-array source",
                        ));
                    };
                    if pending.method.params.len() != 2 || !matches!(target_ret, Type::Void) {
                        return Err(CodegenError::unsupported(
                            "Array.push interface signature is incompatible",
                        ));
                    }
                    let value = gen.builder.block_params(entry)[1];
                    let value = gen.coerce(
                        value,
                        &pending.method.params[1].ty,
                        element_ty,
                        &Span { line: 0, column: 0 },
                    )?;
                    let slot = gen.value_to_slot(value, element_ty)?;
                    gen.call_rt("lira_rt_array_push", &[source_value, slot])?;
                    None
                }
                "@intrinsic:array.pop" => {
                    let Type::Array(element_ty) = &pending.source_ty else {
                        return Err(CodegenError::internal(
                            "array pop intrinsic has non-array source",
                        ));
                    };
                    if pending.method.params.len() != 1 {
                        return Err(CodegenError::unsupported(
                            "Array.pop interface signature is incompatible",
                        ));
                    }
                    let value = gen.lower_array_pop(
                        source_value,
                        element_ty,
                        &Span { line: 0, column: 0 },
                    )?;
                    if matches!(target_ret, Type::Void) {
                        None
                    } else {
                        Some(gen.coerce(
                            value,
                            &Type::Optional(element_ty.clone()),
                            &target_ret,
                            &Span { line: 0, column: 0 },
                        )?)
                    }
                }
                _ => return Err(CodegenError::internal("unknown interface intrinsic")),
            };
            if let Some(result) = result {
                gen.builder.ins().return_(&[result]);
            } else {
                gen.builder.ins().return_(&[]);
            }
            gen.builder.seal_all_blocks();
            gen.builder.finalize(frontend_config);
        }
        self.module
            .define_function(pending.func_id, &mut ctx)
            .map_err(|e| CodegenError::internal(format!("{}: {e}", pending.symbol)))?;
        self.module.clear_context(&mut ctx);
        Ok(())
    }

    pub(super) fn lower_interface_forward_thunk(
        &mut self,
        pending: &PendingInterfaceThunk,
        source_name: &str,
    ) -> CodegenResult<()> {
        let source_method = self
            .layouts
            .interfaces
            .get(source_name)
            .and_then(|interface| interface.method(&pending.method.name))
            .cloned()
            .ok_or_else(|| {
                CodegenError::unsupported(format!(
                    "interface `{source_name}` has no method `{}`",
                    pending.method.name
                ))
            })?;
        let target_ret = method_return(&pending.method.signature);
        let source_ret = method_return(&source_method.signature);
        let mut sig = Signature::new(self.call_conv);
        sig.params.push(AbiParam::new(self.pointer_ty));
        for param in pending.method.params.iter().skip(1) {
            sig.params.push(AbiParam::new(
                repr_of(&param.ty)?.clif(self.pointer_ty).ok_or_else(|| {
                    CodegenError::unsupported("interface method parameter cannot be `void`")
                })?,
            ));
        }
        if let Some(ret) = repr_of(&target_ret)?.clif(self.pointer_ty) {
            sig.returns.push(AbiParam::new(ret));
        }
        let frontend_config = self.module.target_config();
        let mut ctx = self.module.make_context();
        ctx.func.signature = sig;
        let mut builder_ctx = FunctionBuilderContext::new();
        {
            let mut builder = FunctionBuilder::new(&mut ctx.func, &mut builder_ctx);
            let entry = builder.create_block();
            builder.append_block_params_for_function_params(entry);
            builder.switch_to_block(entry);
            let mut gen = FuncGen::new(self, builder, target_ret.clone());
            let receiver = gen.builder.block_params(entry)[0];
            let kind = gen.builder.ins().iconst(types::I32, 0);
            let source_receiver =
                gen.call_rt_value("lira_rt_interface_payload", &[receiver, kind])?;
            let source_index = gen
                .builder
                .ins()
                .iconst(types::I32, source_method.slot as i64);
            let code = gen.call_rt_value(
                "lira_rt_interface_method_slot",
                &[source_receiver, source_index],
            )?;
            let mut call_args = Vec::with_capacity(source_method.params.len());
            call_args.push(source_receiver);
            for (index, source_param) in source_method.params.iter().enumerate().skip(1) {
                let target_param = &pending.method.params[index].ty;
                let value = gen.builder.block_params(entry)[index];
                call_args.push(gen.coerce(
                    value,
                    target_param,
                    &source_param.ty,
                    &Span { line: 0, column: 0 },
                )?);
            }
            let call_sig = gen.l.signature_for_types(
                source_method.params.iter().map(|p| &p.ty),
                &source_ret,
                || CodegenError::unsupported("interface method parameter cannot be `void`"),
            )?;
            let sig_ref = gen.builder.import_signature(call_sig);
            let call = gen.builder.ins().call_indirect(sig_ref, code, &call_args);
            let results = gen.builder.inst_results(call).to_vec();
            if matches!(target_ret, Type::Void) {
                gen.builder.ins().return_(&[]);
            } else {
                let result = results.first().copied().ok_or_else(|| {
                    CodegenError::internal("forwarded interface method returned no value")
                })?;
                let result = gen.coerce(
                    result,
                    &source_ret,
                    &target_ret,
                    &Span { line: 0, column: 0 },
                )?;
                gen.builder.ins().return_(&[result]);
            }
            gen.builder.seal_all_blocks();
            gen.builder.finalize(frontend_config);
        }
        self.module
            .define_function(pending.func_id, &mut ctx)
            .map_err(|e| CodegenError::internal(format!("{}: {e}", pending.symbol)))?;
        self.module.clear_context(&mut ctx);
        Ok(())
    }
}

impl<'a, 'b, 'c> FuncGen<'a, 'b, 'c> {
    /// Recover the small set of erased concrete forms for which this target
    /// interface has a native witness.  Interface Any values use the checked
    /// runtime helper; raw string/array values are unboxed only after a tag
    /// probe, so they cannot be mistaken for an interface pointer.
    pub(super) fn compatible_interface_sources(&self, target: &str) -> Vec<String> {
        let mut sources: Vec<String> = self
            .l
            .sema
            .interface_implementations
            .get(target)
            .into_iter()
            .flatten()
            .filter_map(|ty| match ty {
                Type::Interface(name) => Some(name.clone()),
                _ => None,
            })
            .collect();
        if self.l.layouts.interfaces.contains_key(target)
            && !sources.iter().any(|source| source == target)
        {
            sources.push(target.to_owned());
        }
        sources.sort();
        sources.dedup();
        sources
    }

    /// Test an interface box against the finite, checker-approved set of
    /// source interface descriptors that satisfy `target`.
    ///
    /// Pointer identity is intentional. Runtime method-table equality cannot
    /// by itself model parameter contravariance, covariant results, or the
    /// per-position default contract enforced by the checker.
    pub(super) fn known_interface_implements(
        &mut self,
        interface_value: Value,
        target: &str,
    ) -> CodegenResult<Value> {
        let actual_spec = self.call_rt_value("lira_rt_interface_spec", &[interface_value])?;
        let sources = self.compatible_interface_sources(target);
        if sources.is_empty() {
            return Ok(self.builder.ins().iconst(types::I8, 0));
        }

        let pointer_ty = self.pointer_ty();
        let miss = self.builder.create_block();
        let merge = self.builder.create_block();
        self.builder.append_block_param(merge, types::I8);
        for (index, source) in sources.iter().enumerate() {
            let matched = self.builder.create_block();
            let next = if index + 1 == sources.len() {
                miss
            } else {
                self.builder.create_block()
            };
            let source_spec = self.l.ensure_interface_spec(source)?;
            let source_spec_global = self.global_value(source_spec);
            let source_spec = self
                .builder
                .ins()
                .symbol_value(pointer_ty, source_spec_global);
            let is_match = self
                .builder
                .ins()
                .icmp(IntCC::Equal, actual_spec, source_spec);
            self.builder.ins().brif(is_match, matched, &[], next, &[]);
            self.terminated = true;

            self.goto(matched);
            let yes = self.builder.ins().iconst(types::I8, 1);
            self.jump_to(merge, &[yes]);
            self.goto(next);
        }
        let no = self.builder.ins().iconst(types::I8, 0);
        self.jump_to(merge, &[no]);
        self.goto(merge);
        Ok(self.builder.block_params(merge)[0])
    }

    pub(super) fn unbox_any_interface(
        &mut self,
        value: Value,
        target: &str,
        span: &Span,
    ) -> CodegenResult<Value> {
        let target_spec = self.l.ensure_interface_spec(target)?;
        let pointer_ty = self.pointer_ty();
        let target_spec_global = self.global_value(target_spec);
        let target_spec_value = self
            .builder
            .ins()
            .symbol_value(pointer_ty, target_spec_global);
        let implementations = self
            .l
            .sema
            .interface_implementations
            .get(target)
            .cloned()
            .unwrap_or_default();
        let supports_bool = implementations
            .iter()
            .any(|candidate| matches!(candidate, Type::Bool));
        let mut integer_sources: Vec<Type> = implementations
            .iter()
            .filter(|candidate| is_erased_integer_type(candidate))
            .cloned()
            .collect();
        integer_sources.sort_by_key(Type::display_name);
        integer_sources.dedup();
        let integer_source = (integer_sources.len() == 1).then(|| integer_sources[0].clone());
        let supports_float = implementations
            .iter()
            .any(|candidate| matches!(candidate, Type::Float));
        let supports_string = implementations
            .iter()
            .any(|candidate| matches!(candidate, Type::String));
        let mut array_sources: Vec<Type> = implementations
            .iter()
            .filter_map(|candidate| match candidate {
                Type::Array(element) => Some(Type::Array(element.clone())),
                _ => None,
            })
            .collect();
        array_sources.sort_by_key(Type::display_name);
        array_sources.dedup();
        let mut object_sources: Vec<Type> = implementations
            .iter()
            .filter(|candidate| matches!(candidate, Type::Struct(_) | Type::Class(_)))
            .cloned()
            .collect();
        object_sources.sort_by_key(Type::display_name);
        object_sources.dedup();
        let interface_sources = self.compatible_interface_sources(target);

        let interface_block = self.builder.create_block();
        let bool_probe = self.builder.create_block();
        let bool_value = self.builder.create_block();
        let integer_probe = self.builder.create_block();
        let integer_value = self.builder.create_block();
        let float_probe = self.builder.create_block();
        let float_value = self.builder.create_block();
        let string_probe = self.builder.create_block();
        let string_value = self.builder.create_block();
        let array_probe = self.builder.create_block();
        let array_value = self.builder.create_block();
        let object_probe = self.builder.create_block();
        let object_value = self.builder.create_block();
        let error_block = self.builder.create_block();
        let merge = self.builder.create_block();
        self.builder.append_block_param(merge, pointer_ty);

        let interface_kind = self.builder.ins().iconst(types::I64, 11);
        let is_interface = self.call_rt_value("lira_rt_any_is", &[value, interface_kind])?;
        self.builder
            .ins()
            .brif(is_interface, interface_block, &[], bool_probe, &[]);
        self.terminated = true;

        self.goto(interface_block);
        let interface_value = self.call_rt_value("lira_rt_any_unbox_ref", &[value])?;
        let actual_spec = self.call_rt_value("lira_rt_interface_spec", &[interface_value])?;
        if interface_sources.is_empty() {
            self.jump_to(error_block, &[]);
        } else {
            for (index, source) in interface_sources.iter().enumerate() {
                let matched = self.builder.create_block();
                let next = if index + 1 == interface_sources.len() {
                    error_block
                } else {
                    self.builder.create_block()
                };
                let source_spec = self.l.ensure_interface_spec(source)?;
                let source_spec_global = self.global_value(source_spec);
                let source_spec = self
                    .builder
                    .ins()
                    .symbol_value(pointer_ty, source_spec_global);
                let is_match = self
                    .builder
                    .ins()
                    .icmp(IntCC::Equal, actual_spec, source_spec);
                self.builder.ins().brif(is_match, matched, &[], next, &[]);
                self.terminated = true;

                self.goto(matched);
                let adapted = self.coerce(
                    interface_value,
                    &Type::Interface(source.clone()),
                    &Type::Interface(target.to_owned()),
                    span,
                )?;
                self.jump_to(merge, &[adapted]);
                if next != error_block {
                    self.goto(next);
                }
            }
        }

        self.goto(bool_probe);
        let bool_kind = self.builder.ins().iconst(types::I64, 1);
        let is_bool = self.call_rt_value("lira_rt_any_is", &[value, bool_kind])?;
        self.builder
            .ins()
            .brif(is_bool, bool_value, &[], integer_probe, &[]);
        self.terminated = true;

        self.goto(bool_value);
        if supports_bool {
            let raw = self.call_rt_value("lira_rt_any_unbox_bool", &[value])?;
            let adapted =
                self.coerce(raw, &Type::Bool, &Type::Interface(target.to_owned()), span)?;
            self.jump_to(merge, &[adapted]);
        } else {
            self.jump_to(error_block, &[]);
        }

        self.goto(integer_probe);
        let integer_kind = self.builder.ins().iconst(types::I64, 2);
        let is_integer = self.call_rt_value("lira_rt_any_is", &[value, integer_kind])?;
        self.builder
            .ins()
            .brif(is_integer, integer_value, &[], float_probe, &[]);
        self.terminated = true;

        self.goto(integer_value);
        if let Some(integer_source) = integer_source {
            let raw = self.call_rt_value("lira_rt_any_unbox_int", &[value])?;
            let adapted = self.coerce(
                raw,
                &integer_source,
                &Type::Interface(target.to_owned()),
                span,
            )?;
            self.jump_to(merge, &[adapted]);
        } else {
            self.jump_to(error_block, &[]);
        }

        self.goto(float_probe);
        let float_kind = self.builder.ins().iconst(types::I64, 3);
        let is_float = self.call_rt_value("lira_rt_any_is", &[value, float_kind])?;
        self.builder
            .ins()
            .brif(is_float, float_value, &[], string_probe, &[]);
        self.terminated = true;

        self.goto(float_value);
        if supports_float {
            let raw = self.call_rt_value("lira_rt_any_unbox_float", &[value])?;
            let adapted =
                self.coerce(raw, &Type::Float, &Type::Interface(target.to_owned()), span)?;
            self.jump_to(merge, &[adapted]);
        } else {
            self.jump_to(error_block, &[]);
        }

        self.goto(string_probe);
        let string_kind = self.builder.ins().iconst(types::I64, 4);
        let is_string = self.call_rt_value("lira_rt_any_is", &[value, string_kind])?;
        self.builder
            .ins()
            .brif(is_string, string_value, &[], array_probe, &[]);
        self.terminated = true;

        self.goto(string_value);
        if supports_string {
            let string = self.call_rt_value("lira_rt_any_unbox_string", &[value])?;
            let string = self.coerce(
                string,
                &Type::String,
                &Type::Interface(target.to_owned()),
                span,
            )?;
            self.jump_to(merge, &[string]);
        } else {
            self.jump_to(error_block, &[]);
        }

        self.goto(array_probe);
        let array_kind = self.builder.ins().iconst(types::I64, 5);
        let is_array = self.call_rt_value("lira_rt_any_is", &[value, array_kind])?;
        self.builder
            .ins()
            .brif(is_array, array_value, &[], object_probe, &[]);
        self.terminated = true;

        self.goto(array_value);
        if array_sources.is_empty() {
            self.jump_to(error_block, &[]);
        } else {
            for (index, array_source) in array_sources.iter().enumerate() {
                let matched = self.builder.create_block();
                let next = if index + 1 == array_sources.len() {
                    error_block
                } else {
                    self.builder.create_block()
                };
                let descriptor = self.any_type_descriptor(array_source);
                let descriptor = self.string_constant(&descriptor)?;
                let is_match = self.call_rt_value("lira_rt_any_is_typed", &[value, descriptor])?;
                self.builder.ins().brif(is_match, matched, &[], next, &[]);
                self.terminated = true;

                self.goto(matched);
                let array = self.call_rt_value("lira_rt_any_unbox_array", &[value])?;
                let array = self.coerce(
                    array,
                    array_source,
                    &Type::Interface(target.to_owned()),
                    span,
                )?;
                self.jump_to(merge, &[array]);
                if next != error_block {
                    self.goto(next);
                }
            }
        }

        self.goto(object_probe);
        let object_kind = self.builder.ins().iconst(types::I64, 6);
        let is_object = self.call_rt_value("lira_rt_any_is", &[value, object_kind])?;
        self.builder
            .ins()
            .brif(is_object, object_value, &[], error_block, &[]);
        self.terminated = true;

        self.goto(object_value);
        if object_sources.is_empty() {
            self.jump_to(error_block, &[]);
        } else {
            for (index, object_source) in object_sources.iter().enumerate() {
                let matched = self.builder.create_block();
                let next = if index + 1 == object_sources.len() {
                    error_block
                } else {
                    self.builder.create_block()
                };
                let descriptor_text = self.any_type_descriptor(object_source);
                let descriptor = self.string_constant(&descriptor_text)?;
                let is_match = self.call_rt_value("lira_rt_any_is_typed", &[value, descriptor])?;
                self.builder.ins().brif(is_match, matched, &[], next, &[]);
                self.terminated = true;

                self.goto(matched);
                let object =
                    self.call_rt_value("lira_rt_any_unbox_object_typed", &[value, descriptor])?;
                let adapted = self.coerce(
                    object,
                    object_source,
                    &Type::Interface(target.to_owned()),
                    span,
                )?;
                self.jump_to(merge, &[adapted]);
                if next != error_block {
                    self.goto(next);
                }
            }
        }

        self.goto(error_block);
        let invalid =
            self.call_rt_value("lira_rt_any_unbox_interface", &[value, target_spec_value])?;
        self.jump_to(merge, &[invalid]);

        self.goto(merge);
        Ok(self.builder.block_params(merge)[0])
    }
}

/// Type names an `impl` block can use for a built-in receiver, most specific
/// first.
pub(super) fn builtin_impl_names(ty: &Type) -> Vec<String> {
    match ty {
        Type::Array(inner) => vec![format!("[{}]", inner.display_name()), "array".to_string()],
        other => vec![other.display_name()],
    }
}

pub(super) fn interface_payload_kind(ty: &Type) -> CodegenResult<u32> {
    Ok(match repr_of(ty)? {
        Repr::Ref => 0,
        Repr::Int => 1,
        Repr::Float => 2,
        Repr::Bool => 3,
        Repr::Void => {
            return Err(CodegenError::unsupported(
                "void cannot be stored in an interface payload",
            ))
        }
    })
}

/// Integer-family values share one untyped `Any` tag in the native ABI.
pub(super) fn is_erased_integer_type(ty: &Type) -> bool {
    matches!(
        ty,
        Type::Int
            | Type::Int8
            | Type::Int16
            | Type::Int32
            | Type::Int64
            | Type::UInt8
            | Type::UInt16
            | Type::UInt32
            | Type::UInt64
            | Type::Char
    )
}

/// A structural key used only for generated symbol/cache names.  It is built
/// from the type tree directly, so it cannot collide through display-string
/// parsing or source aliases.
pub(super) fn interface_type_key(ty: &Type) -> String {
    interface_signature(ty)
}

/// Canonical run-time signature for one interface method.
///
/// The synthetic receiver is deliberately excluded: `Wide.first` and
/// `Narrow.first` have the same callable contract even though their receiver
/// slots name different interfaces.  Preserve the per-position default mask,
/// because the checker permits defaults outside a simple trailing suffix.
pub(super) fn interface_method_signature(method: &layout::InterfaceMethodLayout) -> String {
    let explicit_params = method.params.iter().skip(1);
    let param_types = explicit_params
        .clone()
        .map(|param| interface_signature(&param.ty))
        .collect::<Vec<_>>()
        .join(",");
    let defaults = explicit_params
        .map(|param| if param.default.is_some() { '1' } else { '0' })
        .collect::<String>();
    format!(
        "method/{defaults}<{param_types}>->{}",
        interface_signature(&method_return(&method.signature))
    )
}

/// Canonical interface metadata signature.  Required parameter count is part
/// of every function node, including nested function types.
pub(super) fn interface_signature(ty: &Type) -> String {
    match ty {
        Type::Int => "int".to_owned(),
        Type::Float => "float".to_owned(),
        Type::Bool => "bool".to_owned(),
        Type::String => "string".to_owned(),
        Type::Char => "char".to_owned(),
        Type::Void => "void".to_owned(),
        Type::Null => "null".to_owned(),
        Type::Int8 => "int8".to_owned(),
        Type::Int16 => "int16".to_owned(),
        Type::Int32 => "int32".to_owned(),
        Type::Int64 => "int64".to_owned(),
        Type::UInt8 => "uint8".to_owned(),
        Type::UInt16 => "uint16".to_owned(),
        Type::UInt32 => "uint32".to_owned(),
        Type::UInt64 => "uint64".to_owned(),
        Type::Array(inner) => format!("array<{}>", interface_signature(inner)),
        Type::Channel(inner) => format!("channel<{}>", interface_signature(inner)),
        Type::Tuple(items) => format!(
            "tuple<{}>",
            items
                .iter()
                .map(interface_signature)
                .collect::<Vec<_>>()
                .join(",")
        ),
        Type::Map(key, value) => format!(
            "map<{},{}>",
            interface_signature(key),
            interface_signature(value)
        ),
        Type::Optional(inner) => format!("optional<{}>", interface_signature(inner)),
        Type::Result { ok_type, err_type } => format!(
            "result<{},{}>",
            interface_signature(ok_type),
            interface_signature(err_type)
        ),
        Type::Function {
            params,
            return_type,
            required_params,
        } => format!(
            "fn/{required_params}<{}>->{}",
            params
                .iter()
                .map(interface_signature)
                .collect::<Vec<_>>()
                .join(","),
            interface_signature(return_type)
        ),
        Type::Class(name) => format!("class:{name}"),
        Type::Struct(name) => format!("struct:{name}"),
        Type::Enum(name) => format!("enum:{name}"),
        Type::Interface(name) => format!("interface:{name}"),
        Type::TypeVar(id) => format!("typevar:{id}"),
        Type::Unknown => "unknown".to_owned(),
        Type::Any => "any".to_owned(),
        Type::TypeParam(name) => format!("typeparam:{name}"),
    }
}

/// The element type of an array `impl` name such as `[int]`.
///
/// Nests, so `impl [[int]]` — which the standard library uses — resolves to an
/// array of arrays rather than to a struct named `[int]`.
pub(super) fn array_impl_element(name: &str) -> Option<Type> {
    let inner = name.strip_prefix('[')?.strip_suffix(']')?;
    if let Some(element) = array_impl_element(inner) {
        return Some(Type::Array(Box::new(element)));
    }
    layout::primitive_type(inner).or_else(|| Some(Type::Struct(inner.to_string())))
}

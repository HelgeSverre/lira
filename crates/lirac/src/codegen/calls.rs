//! Call argument ordering, method dispatch, collection intrinsics, and interface calls.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use super::CodeGenerator;
use crate::ast::*;
use crate::checker::Type;
use crate::collections::HashMap;
use crate::errors::CodegenError;
use lira_core::bytecode::Constant;
use lira_core::opcode::Opcode;

impl CodeGenerator {
    /// Rearrange call arguments into the callee's declared parameter order so
    /// named arguments bind to the correct slots at runtime.
    ///
    /// Returns one slot per declared parameter: `Some(arg)` for a supplied
    /// argument, `None` for a slot the caller skipped (which the caller fills
    /// with that parameter's default — possibly in the *middle* of the list).
    /// When there are no named args the result is simply the positional args in
    /// source order, so trailing-default handling stays unchanged.
    ///
    /// The type checker has already validated names and required params, so on
    /// any structural mismatch we conservatively fall back to source order.
    pub(super) fn order_call_args<'a>(
        &self,
        callee: &Expression,
        args: &'a [Argument],
    ) -> Vec<Option<&'a Argument>> {
        let param_names = match &callee.kind {
            ExpressionKind::Identifier(name) => self.function_param_names.get(name),
            _ => None,
        };
        self.order_call_args_with_names(args, param_names.map(Vec::as_slice))
    }

    pub(super) fn order_call_args_with_names<'a>(
        &self,
        args: &'a [Argument],
        param_names: Option<&[String]>,
    ) -> Vec<Option<&'a Argument>> {
        // Nothing to reorder when there are no named arguments: keep source
        // order and let trailing-default appending handle the rest.
        if !args.iter().any(|a| a.name.is_some()) {
            return args.iter().map(Some).collect();
        }

        let fallback = || args.iter().map(Some).collect::<Vec<_>>();

        let Some(param_names) = param_names else {
            return fallback();
        };

        let mut slots: Vec<Option<&'a Argument>> = vec![None; param_names.len()];
        for (pos, arg) in args.iter().enumerate() {
            match &arg.name {
                None if pos < slots.len() => slots[pos] = Some(arg),
                None => return fallback(), // excess positional; bail
                Some(name) => match param_names.iter().position(|p| p == name) {
                    Some(idx) if slots[idx].is_none() => slots[idx] = Some(arg),
                    _ => return fallback(), // unknown/dup; bail
                },
            }
        }

        // Trim trailing empty (defaulted) slots so the trailing-default
        // appending logic at the call site fills them, keeping a single code
        // path for trailing defaults.
        while matches!(slots.last(), Some(None)) {
            slots.pop();
        }

        slots
    }

    pub(super) fn method_params_for(&self, type_name: &str, method: &str) -> Option<&[Parameter]> {
        if let Some(mangled) = self
            .impl_methods_for(type_name)
            .and_then(|methods| methods.get(method))
        {
            if let Some(params) = self.method_params.get(mangled) {
                return Some(params);
            }
        }

        let mut owner = self.canonical_impl_owner(type_name);
        for _ in 0..32 {
            let key = format!("{}_{}", owner, method);
            if let Some(params) = self.method_params.get(&key) {
                return Some(params);
            }
            let Some(parent) = self.class_parents.get(&owner).cloned().flatten() else {
                break;
            };
            owner = parent;
        }
        None
    }

    pub(super) fn spawn_method_params(
        &self,
        call: &Expression,
        callee: &Expression,
        is_static: bool,
    ) -> Option<Vec<Parameter>> {
        let ExpressionKind::FieldAccess { object, field } = &callee.kind else {
            return None;
        };

        if let Some(interface_name) = self.interface_receiver_type(object) {
            let params = self
                .interface_specs(&interface_name)?
                .iter()
                .find(|method| method.name == *field)?
                .params
                .clone();
            let skip_receiver = params
                .first()
                .is_some_and(|param| matches!(param.name.as_str(), "self" | "this"));
            return Some(
                params
                    .into_iter()
                    .skip(usize::from(skip_receiver))
                    .collect(),
            );
        }

        let resolved_type = match self.sema.call_resolution.get(&call.id) {
            Some(
                crate::sema::CallResolution::Method { type_name, .. }
                | crate::sema::CallResolution::StaticMethod { type_name, .. },
            ) => Some(type_name.clone()),
            _ => self.expr_type_name(object),
        }?;
        let params = self.method_params_for(&resolved_type, field)?.to_vec();
        Some(params.into_iter().skip(usize::from(!is_static)).collect())
    }

    /// Emit the explicit arguments of a method call in the callee's declared
    /// parameter order, reordering named arguments and filling defaulted gaps.
    /// The receiver is not emitted here; the caller pushes it separately.
    ///
    /// `declared` is the method's full declared parameter list including the
    /// implicit receiver slot (when the method has one). `is_static` selects
    /// whether to drop that receiver slot before matching argument names.
    /// Returns the number of arguments emitted.
    pub(super) fn emit_ordered_method_args(
        &mut self,
        args: &[Argument],
        declared: Option<&[Parameter]>,
        is_static: bool,
    ) -> usize {
        let Some(declared) = declared else {
            for arg in args {
                self.generate_call_argument(&arg.value);
            }
            return args.len();
        };
        // The declared list includes `self` for instance methods; the caller
        // already pushes the receiver, so the arguments line up against the
        // explicit slots only.
        let explicit: &[Parameter] = if is_static {
            declared
        } else {
            declared.get(1..).unwrap_or(&[])
        };
        let names: Vec<String> = explicit
            .iter()
            .map(|param| param.name.clone())
            .collect::<Vec<_>>();
        let ordered_slots = if args.iter().any(|arg| arg.name.is_some()) {
            self.order_call_args_with_names(args, Some(&names))
        } else {
            args.iter().map(Some).collect()
        };
        let defaults: Vec<(usize, Expression)> = explicit
            .iter()
            .enumerate()
            .filter_map(|(index, param)| param.default.clone().map(|default| (index, default)))
            .collect();

        let mut total = 0;
        for (index, slot) in ordered_slots.iter().enumerate() {
            let expected = explicit
                .get(index)
                .and_then(|param| self.interface_adapted_type_expr(Some(&param.type_ann), None));
            match slot {
                Some(argument) => {
                    self.generate_call_argument_as(&argument.value, expected.as_ref());
                    total += 1;
                }
                None => {
                    if let Some((_, default)) = defaults.iter().find(|(i, _)| *i == index) {
                        self.generate_call_argument_as(default, expected.as_ref());
                        total += 1;
                    }
                }
            }
        }
        // Trailing defaults beyond the last supplied slot, mirroring the
        // free-function call path.
        for (param_index, default_expr) in &defaults {
            if *param_index >= ordered_slots.len() && *param_index < explicit.len() {
                let expected =
                    self.interface_adapted_type_expr(Some(&explicit[*param_index].type_ann), None);
                self.generate_call_argument_as(default_expr, expected.as_ref());
                total += 1;
            }
        }
        total
    }

    /// Emit a dedicated opcode for `len`, `push`, and `pop` on a collection.
    /// Returning `false` lets user-defined impl methods and ordinary object
    /// methods continue through the normal dispatch logic.
    pub(super) fn generate_collection_method(
        &mut self,
        object: &Expression,
        field: &str,
        args: &[Argument],
    ) -> bool {
        let Some(receiver_ty) = self.sema.expr_types.get(&object.id) else {
            return false;
        };
        let is_collection = matches!(receiver_ty, Type::Array(_) | Type::Any);
        if !is_collection || !matches!(field, "len" | "push" | "pop") {
            return false;
        }

        // An explicit impl method takes precedence over the intrinsic
        // collection operation, matching checker field resolution.
        if matches!(receiver_ty, Type::Array(_)) {
            let type_name = receiver_ty.display_name();
            if self
                .impl_methods
                .get(&type_name)
                .is_some_and(|methods| methods.contains_key(field))
                || self
                    .impl_methods
                    .get("array")
                    .is_some_and(|methods| methods.contains_key(field))
            {
                return false;
            }
        }

        match field {
            "len" if args.is_empty() => {
                self.generate_expression(object);
                self.emit_opcode(Opcode::ArrayLen);
            }
            "push" if args.len() == 1 => {
                let expected_element = match receiver_ty {
                    Type::Array(inner) => Some(inner.as_ref().clone()),
                    _ => None,
                };
                self.generate_expression(object);
                self.generate_call_argument_as(&args[0].value, expected_element.as_ref());
                self.emit_opcode(Opcode::ArrayPush);
                self.emit_void_value();
            }
            "pop" if args.is_empty() => {
                self.generate_expression(object);
                self.emit_opcode(Opcode::ArrayPop);
            }
            "len" => self.errors.push(CodegenError::GenericError {
                message: "len() takes no method arguments".to_string(),
            }),
            "push" => self.errors.push(CodegenError::GenericError {
                message: "push() requires 1 method argument".to_string(),
            }),
            "pop" => self.errors.push(CodegenError::GenericError {
                message: "pop() takes no method arguments".to_string(),
            }),
            _ => unreachable!("collection method was checked above"),
        }
        true
    }

    pub(super) fn generate_interface_method_call(
        &mut self,
        object: &Expression,
        field: &str,
        args: &[Argument],
    ) -> bool {
        let Some(interface_name) = self.interface_receiver_type(object) else {
            return false;
        };
        let interface_name = self
            .canonical_interface_name(&interface_name)
            .unwrap_or(interface_name);
        let Some(spec) = self
            .interface_specs(&interface_name)
            .and_then(|methods| methods.iter().find(|method| method.name == field))
            .cloned()
        else {
            return false;
        };
        let has_self = spec
            .params
            .first()
            .is_some_and(|param| param.name == "self");
        let params = &spec.params[usize::from(has_self)..];
        let mut slots: Vec<Option<&Argument>> = vec![None; params.len()];
        for (position, arg) in args.iter().enumerate() {
            let index = arg
                .name
                .as_ref()
                .and_then(|name| params.iter().position(|param| param.name == *name))
                .unwrap_or(position);
            if index >= slots.len() || slots[index].is_some() {
                self.errors.push(CodegenError::GenericError {
                    message: format!("invalid arguments for interface method '{field}'"),
                });
                return true;
            }
            slots[index] = Some(arg);
        }
        self.generate_expression(object);
        for (index, arg) in slots.into_iter().enumerate() {
            let expected = self.interface_type_expr(Some(&params[index].type_ann));
            if let Some(arg) = arg {
                self.generate_call_argument_as(&arg.value, expected.as_ref());
            } else if let Some(default) = params[index].default.as_ref() {
                self.generate_call_argument_as(default, expected.as_ref());
            } else {
                self.errors.push(CodegenError::GenericError {
                    message: format!("missing argument for interface method '{field}'"),
                });
                return true;
            }
        }
        let method_idx = self.add_constant(Constant::String(field.to_string()));
        self.emit_opcode(Opcode::InterfaceCall);
        self.emit_u16(method_idx);
        self.emit_u8(params.len() as u8);
        if let Some(return_type) = self.interface_method_return_type(&interface_name, &spec) {
            let return_interface = match return_type {
                Type::Interface(name) => Some(name),
                Type::Optional(inner) => match *inner {
                    Type::Interface(name) => Some(name),
                    _ => None,
                },
                _ => None,
            };
            if let Some(return_interface) = return_interface {
                self.emit_interface_box(&return_interface, &Type::Unknown);
            }
        }
        true
    }

    /// The full method table to attach to an instance of `type_name`: the
    /// type's own methods plus, for a class, every method inherited from its
    /// ancestors. Ancestors are applied root-first so a subclass method
    /// overrides the inherited one of the same name (virtual dispatch). A plain
    /// struct (not in `class_parents`) just yields its own methods.
    pub(super) fn resolve_type_methods(&self, type_name: &str) -> HashMap<String, usize> {
        // Build the ancestry chain child -> ... -> root, guarding against cycles
        // (the checker rejects inheritance cycles, but never loop unboundedly).
        let mut chain = Vec::new();
        let mut current = Some(type_name.to_string());
        let mut guard = 0;
        while let Some(name) = current {
            if chain.contains(&name) {
                break;
            }
            current = self.class_parents.get(&name).cloned().flatten();
            chain.push(name);
            guard += 1;
            if guard > 1000 {
                break;
            }
        }

        // Apply from the root down so nearer (subclass) methods win.
        let mut resolved = HashMap::new();
        for name in chain.iter().rev() {
            if let Some(methods) = self.struct_methods.get(name) {
                for (method_name, offset) in methods {
                    resolved.insert(method_name.clone(), *offset);
                }
            }
        }
        resolved
    }

    /// Resolve every method attached to instances of `type_name` to its
    /// mangled bytecode function name, applying ancestors root-first so
    /// subclass overrides win. Available from Pass 1 onward.
    pub(super) fn resolve_type_method_names(&self, type_name: &str) -> HashMap<String, String> {
        let owner = self.canonical_impl_owner(type_name);
        let mut chain = Vec::new();
        let mut current = Some(owner);
        let mut guard = 0;
        while let Some(name) = current {
            if chain.contains(&name) {
                break;
            }
            current = self.class_parents.get(&name).cloned().flatten();
            chain.push(name);
            guard += 1;
            if guard > 1000 {
                break;
            }
        }

        let mut resolved = HashMap::new();
        for name in chain.iter().rev() {
            if let Some(methods) = self.type_method_fns.get(name) {
                for (method_name, mangled) in methods {
                    resolved.insert(method_name.clone(), mangled.clone());
                }
            }
        }
        resolved
    }

    /// Find the nearest ancestor class of `current_class` that defines `method`.
    pub(super) fn resolve_parent_method_owner(
        &self,
        current_class: &str,
        method: &str,
    ) -> Option<String> {
        let mut current = self.class_parents.get(current_class).cloned().flatten();
        let mut guard = 0;
        while let Some(parent_class) = current {
            if self
                .type_method_fns
                .get(&parent_class)
                .is_some_and(|methods| methods.contains_key(method))
            {
                return Some(parent_class);
            }
            current = self.class_parents.get(&parent_class).cloned().flatten();
            guard += 1;
            if guard > 1000 {
                break;
            }
        }
        None
    }

    /// Resolve a `receiver.method(...)` call to its mangled bytecode function
    /// name when dispatched statically (static method, `super.method()`,
    /// struct method, or `impl` method). Classes return `None` for virtual
    /// instance calls because those load a pre-bound closure from the instance.
    pub(super) fn resolve_static_or_impl_method_fn(
        &self,
        receiver: &Expression,
        method: &str,
        current_class: Option<&str>,
    ) -> Option<String> {
        if let ExpressionKind::Identifier(name) = &receiver.kind {
            if name == "super" {
                let class_name = current_class?;
                let parent = self.resolve_parent_method_owner(class_name, method)?;
                return Some(format!("{}_{}", parent, method));
            }
            let owner = self.canonical_impl_owner(name);
            if let Some(mangled) = self
                .type_method_fns
                .get(&owner)
                .and_then(|methods| methods.get(method))
            {
                return Some(mangled.clone());
            }
        }

        let receiver_type = self.expr_type_name(receiver)?;
        let owner = self.canonical_impl_owner(&receiver_type);
        if !self.class_parents.contains_key(&owner) {
            if let Some(mangled) = self
                .type_method_fns
                .get(&owner)
                .and_then(|methods| methods.get(method))
            {
                return Some(mangled.clone());
            }
        }
        if let Some(mangled) = self
            .impl_methods_for(&receiver_type)
            .and_then(|methods| methods.get(method))
        {
            return Some(mangled.clone());
        }
        None
    }
}

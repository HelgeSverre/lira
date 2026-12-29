//! Low-level bytecode emission, constant pool, scopes/locals/globals, and type helpers.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use super::{
    CaptureBinding, CodeGenerator, ConstantKey, FrameState, FunctionInfo, InterfaceMethodSpec,
    REACTIVE_ALLOC_FN, REACTIVE_ID_FIELD, REACTIVE_NOTIFY_FN, REACTIVE_TRACK_FN,
};
use crate::ast::*;
use crate::checker::Type;
use crate::collections::HashMap;
use crate::errors::CodegenError;
use lira_core::bytecode::Constant;
use lira_core::opcode::Opcode;
use lira_core::{BYTECODE_MAGIC, BYTECODE_VERSION};

impl CodeGenerator {
    pub(super) fn build_bytecode(&self) -> Vec<u8> {
        let mut output = Vec::new();

        // Header
        output.extend_from_slice(&BYTECODE_MAGIC.to_le_bytes());
        output.extend_from_slice(&BYTECODE_VERSION.to_le_bytes());
        output.extend_from_slice(&0u32.to_le_bytes()); // flags
        output.extend_from_slice(&0u32.to_le_bytes()); // entry_point (main function offset)
        output.extend_from_slice(&(self.constants.len() as u32).to_le_bytes());
        output.extend_from_slice(&(self.functions.len() as u32).to_le_bytes());

        // Constant pool
        for constant in &self.constants {
            match constant {
                Constant::Null => {
                    output.push(0x00);
                }
                Constant::Bool(b) => {
                    output.push(0x01);
                    output.push(if *b { 1 } else { 0 });
                }
                Constant::Int(n) => {
                    output.push(0x02);
                    output.extend_from_slice(&n.to_le_bytes());
                }
                Constant::Float(f) => {
                    output.push(0x03);
                    output.extend_from_slice(&f.to_le_bytes());
                }
                Constant::String(s) => {
                    output.push(0x04);
                    let bytes = s.as_bytes();
                    output.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
                    output.extend_from_slice(bytes);
                }
                Constant::Function(offset) => {
                    output.push(0x05);
                    output.extend_from_slice(&(*offset as u64).to_le_bytes());
                }
            }
        }

        // Code section marker and length
        output.extend_from_slice(&(self.code.len() as u32).to_le_bytes());
        output.extend_from_slice(&self.code);

        // Debug info section
        // Format: line_count (u32), then for each line: start_offset (u32), end_offset (u32), line (u32), column (u32)
        output.extend_from_slice(&(self.debug_info.line_table.len() as u32).to_le_bytes());
        for line_info in &self.debug_info.line_table {
            output.extend_from_slice(&line_info.start_offset.to_le_bytes());
            output.extend_from_slice(&line_info.end_offset.to_le_bytes());
            output.extend_from_slice(&line_info.line.to_le_bytes());
            output.extend_from_slice(&line_info.column.to_le_bytes());
        }

        // Source file name (optional)
        if let Some(ref filename) = self.debug_info.source_file {
            let bytes = filename.as_bytes();
            output.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
            output.extend_from_slice(bytes);
        } else {
            output.extend_from_slice(&0u32.to_le_bytes());
        }

        // Local symbols section
        // Format: symbol_count (u32), then for each symbol:
        //   slot (u16), scope_depth (u16), start_offset (u32), end_offset (u32), name_len (u32), name (bytes)
        output.extend_from_slice(&(self.debug_info.local_symbols.len() as u32).to_le_bytes());
        for sym in &self.debug_info.local_symbols {
            output.extend_from_slice(&sym.slot.to_le_bytes());
            output.extend_from_slice(&sym.scope_depth.to_le_bytes());
            output.extend_from_slice(&sym.start_offset.to_le_bytes());
            output.extend_from_slice(&sym.end_offset.to_le_bytes());
            let name_bytes = sym.name.as_bytes();
            output.extend_from_slice(&(name_bytes.len() as u32).to_le_bytes());
            output.extend_from_slice(name_bytes);
        }

        // Function symbols section (entry offset -> name)
        // Format: symbol_count (u32), then for each: code_offset (u32), name_len (u32), name (bytes)
        output.extend_from_slice(&(self.debug_info.function_symbols.len() as u32).to_le_bytes());
        for sym in &self.debug_info.function_symbols {
            output.extend_from_slice(&sym.code_offset.to_le_bytes());
            let name_bytes = sym.name.as_bytes();
            output.extend_from_slice(&(name_bytes.len() as u32).to_le_bytes());
            output.extend_from_slice(name_bytes);
        }

        output
    }

    pub(super) fn emit_opcode(&mut self, opcode: Opcode) {
        if opcode == Opcode::Call {
            self.trailing_call = Some(self.code.len());
        } else {
            self.trailing_call = None;
        }
        self.code.push(opcode as u8);
    }

    /// Mark a language value boundary. The VM instruction is deliberately
    /// distinct from `Dup`: it recursively copies structs and leaves all
    /// reference values shared.
    pub(super) fn emit_copy_value(&mut self) {
        self.emit_opcode(Opcode::CopyValue);
    }

    pub(super) fn interface_specs(&self, name: &str) -> Option<&[InterfaceMethodSpec]> {
        self.interface_methods.get(name).map(Vec::as_slice)
    }

    pub(super) fn canonical_interface_name(&self, name: &str) -> Option<String> {
        let mut current = name;
        for _ in 0..32 {
            if self.interface_methods.contains_key(current) {
                return Some(current.to_string());
            }
            current = self.type_aliases.get(current)?.as_str();
        }
        None
    }

    pub(super) fn interface_receiver_type(&self, expr: &Expression) -> Option<String> {
        match self.sema.expr_types.get(&expr.id) {
            Some(Type::Interface(name)) => Some(name.clone()),
            _ => match &expr.kind {
                ExpressionKind::Identifier(name) => self
                    .lookup_local_type(name)
                    .and_then(|type_name| self.canonical_interface_name(type_name)),
                _ => None,
            },
        }
    }

    /// Emit a witness descriptor after the receiver has been evaluated. The
    /// descriptor is inline in the instruction stream, keeping the existing
    /// constant pool and serialized bytecode header unchanged.
    pub(super) fn emit_interface_box(&mut self, interface_name: &str, source: &Type) {
        let interface_name = self
            .canonical_interface_name(interface_name)
            .unwrap_or_else(|| interface_name.to_string());
        let Some(specs) = self
            .interface_specs(&interface_name)
            .map(<[InterfaceMethodSpec]>::to_vec)
        else {
            self.errors.push(CodegenError::GenericError {
                message: format!("Unknown interface '{interface_name}'"),
            });
            return;
        };
        if specs.len() > u8::MAX as usize {
            self.errors.push(CodegenError::GenericError {
                message: "Interface has too many methods".to_string(),
            });
            return;
        }
        self.emit_opcode(Opcode::InterfaceBox);
        self.emit_u8(u8::from(matches!(source, Type::Struct(_))));
        self.emit_u8(specs.len() as u8);
        for spec in specs {
            let name_idx = self.add_constant(Constant::String(spec.name.clone()));
            self.emit_u16(name_idx);
            if matches!(source, Type::Interface(_)) {
                self.emit_u8(0);
                continue;
            }
            if matches!(source, Type::Any | Type::Unknown) {
                // The VM resolves this bounded witness against the erased
                // runtime representation (string/array intrinsic or a
                // callable object field). Nominal custom primitive methods
                // remain fail-closed because Any carries no nominal identity.
                self.emit_u8(3);
                continue;
            }
            let mut emitted = false;
            let is_aggregate = matches!(source, Type::Struct(_) | Type::Class(_));
            if !is_aggregate {
                if let Some(methods) = self.impl_methods_for(&source.display_name()) {
                    if let Some(mangled) = methods.get(&spec.name) {
                        if let Some(offset) = self
                            .functions
                            .iter()
                            .find(|function| function.name == *mangled)
                            .map(|function| function.code_offset)
                        {
                            self.emit_u8(1);
                            self.emit_checked_u32(offset, "interface method code offset");
                            emitted = true;
                        }
                    }
                }
            }
            if !emitted {
                let intrinsic = match (source, spec.name.as_str()) {
                    (Type::String, "len") => Some(0),
                    (Type::Array(_), "len") => Some(1),
                    (Type::Array(_), "push") => Some(2),
                    (Type::Array(_), "pop") => Some(3),
                    _ => None,
                };
                if let Some(intrinsic) = intrinsic {
                    self.emit_u8(2);
                    self.emit_u8(intrinsic);
                } else {
                    self.emit_u8(0);
                }
            }
        }
    }

    pub(super) fn emit_interface_is(&mut self, interface_name: &str, source: Option<&Type>) {
        let interface_name = self
            .canonical_interface_name(interface_name)
            .unwrap_or_else(|| interface_name.to_string());
        let Some(specs) = self
            .interface_specs(&interface_name)
            .map(<[InterfaceMethodSpec]>::to_vec)
        else {
            self.errors.push(CodegenError::GenericError {
                message: format!("Unknown interface '{interface_name}'"),
            });
            return;
        };
        if specs.len() > u8::MAX as usize {
            self.errors.push(CodegenError::GenericError {
                message: "Interface has too many methods".to_string(),
            });
            return;
        }
        self.emit_opcode(Opcode::InterfaceIs);
        let source_id = match source {
            Some(ty)
                if !matches!(ty, Type::Any | Type::Unknown | Type::Interface(_))
                    && !self
                        .sema
                        .interface_implementations
                        .get(&interface_name)
                        .is_some_and(|types| types.contains(ty)) =>
            {
                254
            }
            Some(ty) if !matches!(ty, Type::Any | Type::Unknown | Type::Interface(_)) => {
                Self::resolved_type_to_id(ty)
            }
            _ => u8::MAX,
        };
        self.emit_u8(source_id);
        self.emit_u8(specs.len() as u8);
        for spec in specs {
            let name_idx = self.add_constant(Constant::String(spec.name.clone()));
            self.emit_u16(name_idx);
            let is_aggregate =
                source.is_some_and(|ty| matches!(ty, Type::Struct(_) | Type::Class(_)));
            if source.is_some_and(|ty| matches!(ty, Type::Interface(_))) || is_aggregate {
                self.emit_u8(0);
            } else if source.is_none()
                || source.is_some_and(|ty| matches!(ty, Type::Any | Type::Unknown))
            {
                self.emit_u8(3);
            } else if source.is_some_and(|ty| {
                self.impl_methods_for(&ty.display_name())
                    .is_some_and(|methods| methods.contains_key(&spec.name))
            }) {
                self.emit_u8(1);
            } else if source.is_some_and(|ty| {
                (matches!(ty, Type::String) && spec.name == "len")
                    || (matches!(ty, Type::Array(_))
                        && matches!(spec.name.as_str(), "len" | "push" | "pop"))
            }) {
                self.emit_u8(2);
                let intrinsic = match spec.name.as_str() {
                    "len" if source.is_some_and(|ty| matches!(ty, Type::String)) => 0,
                    "len" => 1,
                    "push" => 2,
                    _ => 3,
                };
                self.emit_u8(intrinsic);
            } else {
                self.emit_u8(0);
            }
        }
    }

    pub(super) fn generate_expression_as(&mut self, expr: &Expression, expected: Option<&Type>) {
        let previous_expected = self.expected_expression_type.take();
        self.expected_expression_type = expected.cloned();
        self.generate_expression(expr);
        self.expected_expression_type = previous_expected;
        let interface_name = match expected {
            Some(Type::Interface(name)) => Some(name.clone()),
            Some(Type::Optional(inner)) => match inner.as_ref() {
                Type::Interface(name) => Some(name.clone()),
                _ => None,
            },
            _ => None,
        };
        if let Some(interface_name) = interface_name {
            let source = self
                .sema
                .expr_types
                .get(&expr.id)
                .cloned()
                .unwrap_or(Type::Unknown);
            let already_optional_interface = matches!(
                &source,
                Type::Optional(inner) if matches!(inner.as_ref(), Type::Interface(_))
            );
            if !matches!(source, Type::Null) && !already_optional_interface {
                let source_for_box = match &source {
                    Type::Optional(inner) => inner.as_ref(),
                    _ => &source,
                };
                self.emit_interface_box(&interface_name, source_for_box);
            }
        }
    }

    pub(super) fn binding_type(&self, pattern: &Pattern) -> Option<Type> {
        self.sema
            .symbol_refs
            .get(&pattern.id)
            .and_then(|symbol| self.sema.symbols.get(symbol))
            .map(|symbol| symbol.ty.clone())
    }

    pub(super) fn const_binding_type(&self, stmt: &Statement) -> Option<Type> {
        self.sema
            .symbols
            .values()
            .find(|symbol| symbol.decl_node == stmt.id)
            .map(|symbol| symbol.ty.clone())
    }

    pub(super) fn expected_field_type(&self, expr: &Expression, field: &str) -> Option<Type> {
        let inferred = self.sema.expr_types.get(&expr.id);
        let owner = match self.expected_expression_type.as_ref().or(inferred) {
            Some(Type::Struct(name) | Type::Class(name)) => name,
            _ => return None,
        };
        self.sema
            .type_members
            .get(owner)
            .and_then(|members| members.fields.iter().find(|member| member.name == field))
            .map(|member| member.ty.clone())
    }

    pub(super) fn interface_type_expr(&self, type_expr: Option<&TypeExpr>) -> Option<Type> {
        let Some(TypeExpr {
            kind: TypeExprKind::Named(name),
            ..
        }) = type_expr
        else {
            return None;
        };
        self.canonical_interface_name(name).map(Type::Interface)
    }

    /// Recover just enough of a declared type expression to preserve interface
    /// positions through aggregate/optional/result return boundaries. Other
    /// slots become `Any`, which is intentionally erased and never causes a
    /// spurious interface box.
    pub(super) fn interface_adapted_type_expr(
        &self,
        type_expr: Option<&TypeExpr>,
        owner_interface: Option<&str>,
    ) -> Option<Type> {
        let type_expr = type_expr?;
        match &type_expr.kind {
            TypeExprKind::Named(name) if name == "Self" => {
                owner_interface.map(|owner| Type::Interface(owner.to_string()))
            }
            TypeExprKind::Named(name) => self.canonical_interface_name(name).map(Type::Interface),
            TypeExprKind::Optional(inner) => self
                .interface_adapted_type_expr(Some(inner), owner_interface)
                .map(|ty| Type::Optional(Box::new(ty))),
            TypeExprKind::Array(inner) => self
                .interface_adapted_type_expr(Some(inner), owner_interface)
                .map(|ty| Type::Array(Box::new(ty))),
            TypeExprKind::Tuple(types) => {
                let mut has_interface = false;
                let adapted = types
                    .iter()
                    .map(|ty| {
                        let adapted = self.interface_adapted_type_expr(Some(ty), owner_interface);
                        has_interface |= adapted.is_some();
                        adapted.unwrap_or(Type::Any)
                    })
                    .collect::<Vec<_>>();
                has_interface.then_some(Type::Tuple(adapted))
            }
            TypeExprKind::Result { ok_type, err_type } => {
                let ok = self.interface_adapted_type_expr(Some(ok_type), owner_interface);
                let err = self.interface_adapted_type_expr(Some(err_type), owner_interface);
                (ok.is_some() || err.is_some()).then_some(Type::Result {
                    ok_type: Box::new(ok.unwrap_or(Type::Any)),
                    err_type: Box::new(err.unwrap_or(Type::Any)),
                })
            }
            _ => None,
        }
    }

    pub(super) fn generate_call_argument_as(&mut self, expr: &Expression, expected: Option<&Type>) {
        self.generate_expression_as(expr, expected);
        self.emit_copy_value();
    }

    pub(super) fn interface_method_return_type(
        &self,
        interface_name: &str,
        spec: &InterfaceMethodSpec,
    ) -> Option<Type> {
        self.interface_adapted_type_expr(spec.return_type.as_ref(), Some(interface_name))
    }

    /// Materialize the bytecode ABI value for a source expression of type
    /// `void`. Effect opcodes consume their operands and do not push a VM
    /// value themselves, but every lowered expression must leave exactly one
    /// value so it composes safely inside blocks, matches, and selects.
    pub(super) fn emit_void_value(&mut self) {
        let null_idx = self.add_constant(Constant::Null);
        self.emit_opcode(Opcode::LoadConst);
        self.emit_u16(null_idx);
    }

    /// Generate an object expression for a field lvalue without applying the
    /// value-boundary copy used by ordinary field reads. This keeps a nested
    /// mutable path (`outer.inner.field = v`) attached to its owning struct.
    pub(super) fn generate_lvalue_object(&mut self, expr: &Expression) {
        match &expr.kind {
            ExpressionKind::FieldAccess { object, field } => {
                self.generate_lvalue_object(object);
                let idx = self.add_constant(Constant::String(field.clone()));
                self.emit_opcode(Opcode::GetField);
                self.emit_u16(idx);
            }
            ExpressionKind::Index { object, index } => {
                self.generate_lvalue_object(object);
                self.generate_expression(index);
                self.emit_opcode(Opcode::ArrayGet);
            }
            _ => self.generate_expression(expr),
        }
    }

    pub(super) fn generate_call_argument(&mut self, expr: &Expression) {
        self.generate_expression(expr);
        self.emit_copy_value();
    }

    pub(super) fn emit_u8(&mut self, value: u8) {
        self.code.push(value);
    }

    /// Convert a type expression to a runtime type ID.
    /// 0=null, 1=bool, 2=int, 3=float, 4=string, 5=array, 6=object,
    /// 7=function, 8=tuple, 9=channel.
    pub(super) fn type_expr_to_id(&self, type_expr: &TypeExpr) -> u8 {
        match &type_expr.kind {
            TypeExprKind::Named(name) => match name.as_str() {
                "null" => 0,
                "bool" => 1,
                "int" => 2,
                "float" => 3,
                "string" => 4,
                "array" => 5,
                "object" => 6,
                "function" | "fn" => 7,
                _ => 6, // Default to object for user-defined types
            },
            TypeExprKind::Array(_) => 5,
            TypeExprKind::Tuple(_) => 8,
            TypeExprKind::Function { .. } => 7,
            TypeExprKind::Optional(_) => 6, // Optional is object-like
            TypeExprKind::Generic { name, .. } => match name.as_str() {
                "Array" | "List" => 5,
                "Channel" => 9,
                _ => 6,
            },
            TypeExprKind::Result { .. } => 6, // Result is object-like
            TypeExprKind::Path(_) => 6,       // Paths resolve to object types
            TypeExprKind::Infer => 6,         // Un-annotated: any/object at runtime
        }
    }

    /// Convert a checker-resolved type to its coarse VM runtime tag.
    ///
    /// The VM intentionally checks only the outer representation.  In
    /// particular, all integer widths and `char` are represented as `Int`,
    /// while aliases and nominal aggregates must use the representation of
    /// their resolved type rather than their source spelling.
    pub(super) fn resolved_type_to_id(ty: &Type) -> u8 {
        match ty {
            Type::Null => 0,
            Type::Bool => 1,
            Type::Int
            | Type::Int8
            | Type::Int16
            | Type::Int32
            | Type::Int64
            | Type::UInt8
            | Type::UInt16
            | Type::UInt32
            | Type::UInt64
            | Type::Char => 2,
            Type::Float => 3,
            Type::String => 4,
            Type::Array(_) => 5,
            Type::Function { .. } => 7,
            Type::Tuple(_) => 8,
            Type::Channel(_) => 9,
            Type::Map(_, _)
            | Type::Optional(_)
            | Type::Result { .. }
            | Type::Class(_)
            | Type::Struct(_)
            | Type::Enum(_)
            | Type::Interface(_)
            | Type::Void
            | Type::TypeVar(_)
            | Type::Unknown
            | Type::TypeParam(_)
            | Type::Any => 6,
        }
    }

    pub(super) fn emit_u16(&mut self, value: u16) {
        self.code.push((value & 0xFF) as u8);
        self.code.push((value >> 8) as u8);
    }

    pub(super) fn emit_u32(&mut self, value: u32) {
        self.code.extend_from_slice(&value.to_le_bytes());
    }

    pub(super) fn emit_i32(&mut self, value: i32) {
        self.code.extend_from_slice(&value.to_le_bytes());
    }

    pub(super) fn current_offset(&self) -> usize {
        self.code.len()
    }

    pub(super) fn compute_jump_delta(&mut self, offset: usize, target: usize) -> i32 {
        let delta = (target as i128) - (offset as i128) - 4;
        match i32::try_from(delta) {
            Ok(d) => d,
            Err(_) => {
                self.errors.push(CodegenError::GenericError {
                    message: format!(
                        "Jump offset {} exceeds i32 range ({}..={})",
                        delta,
                        i32::MIN,
                        i32::MAX
                    ),
                });
                0
            }
        }
    }

    pub(super) fn patch_jump(&mut self, offset: usize, target: usize) {
        let delta = self.compute_jump_delta(offset, target);
        self.code[offset..offset + 4].copy_from_slice(&delta.to_le_bytes());
    }

    pub(super) fn emit_jump_to(&mut self, target: usize) {
        self.emit_opcode(Opcode::Jump);
        let offset = self.current_offset();
        let delta = self.compute_jump_delta(offset, target);
        self.emit_i32(delta);
    }

    pub(super) fn enter_frame(
        &mut self,
        captures: Vec<String>,
        return_type: Option<Type>,
    ) -> FrameState {
        let captures = captures
            .into_iter()
            .map(|name| CaptureBinding::Lexical {
                name,
                is_global_cell: true,
            })
            .collect();
        let prev = FrameState {
            locals: core::mem::take(&mut self.locals),
            local_types: core::mem::take(&mut self.local_types),
            next_local: self.next_local,
            captures: core::mem::take(&mut self.captures),
            main_scope: self.main_scope,
            current_return_type: self.current_return_type.take(),
        };
        self.locals = vec![HashMap::new()];
        self.local_types = vec![HashMap::new()];
        self.next_local = 0;
        self.captures = captures;
        self.main_scope = false;
        self.current_return_type = return_type;
        prev
    }

    pub(super) fn leave_frame(&mut self, prev: FrameState) {
        self.locals = prev.locals;
        self.local_types = prev.local_types;
        self.next_local = prev.next_local;
        self.captures = prev.captures;
        self.main_scope = prev.main_scope;
        self.current_return_type = prev.current_return_type;
    }

    pub(super) fn add_constant(&mut self, constant: Constant) -> u16 {
        let key = match &constant {
            Constant::Int(n) => ConstantKey::Int(*n),
            Constant::Float(f) => ConstantKey::Float(f.to_bits()),
            Constant::String(s) => ConstantKey::String(s.clone()),
            Constant::Bool(b) => ConstantKey::Bool(*b),
            Constant::Function(offset) => ConstantKey::Function(*offset),
            Constant::Null => return self.add_constant_internal(constant),
        };

        if let Some(&index) = self.constant_map.get(&key) {
            index
        } else {
            let index = self.add_constant_internal(constant);
            self.constant_map.insert(key, index);
            index
        }
    }

    pub(super) fn add_constant_internal(&mut self, constant: Constant) -> u16 {
        let index = match u16::try_from(self.constants.len()) {
            Ok(idx) => idx,
            Err(_) => {
                self.errors.push(CodegenError::GenericError {
                    message: format!(
                        "Constant pool overflow: exceeds maximum of {} constants",
                        u16::MAX as usize + 1
                    ),
                });
                return u16::MAX;
            }
        };
        self.constants.push(constant);
        index
    }

    pub(super) fn push_scope(&mut self) {
        self.locals.push(HashMap::new());
        self.local_types.push(HashMap::new());
        self.scope_depth += 1;
    }

    pub(super) fn pop_scope(&mut self) {
        self.locals.pop();
        self.local_types.pop();
        self.scope_depth = self.scope_depth.saturating_sub(1);
    }

    pub(super) fn define_local(&mut self, name: &str) -> u16 {
        let slot = self.next_local;
        self.next_local += 1;
        if let Some(scope) = self.locals.last_mut() {
            scope.insert(name.to_string(), slot);
        }
        // Emit debug symbol for this local (skip internal/generated names).
        // Reserve `scope_depth == 0` exclusively for module top-level bindings
        // so `VM::lookup_global` never matches function/method/lambda locals.
        if !name.starts_with("__") {
            let symbol_depth = if self.main_scope {
                self.scope_depth
            } else {
                self.scope_depth.saturating_add(1)
            };
            self.debug_info.add_local_symbol(
                slot,
                name.to_string(),
                symbol_depth,
                self.current_offset() as u32,
            );
        }
        slot
    }

    pub(super) fn lookup_local(&self, name: &str) -> Option<u16> {
        for scope in self.locals.iter().rev() {
            if let Some(&slot) = scope.get(name) {
                return Some(slot);
            }
        }
        None
    }

    pub(super) fn is_global_mutable(&self, name: &str) -> bool {
        self.main_scope && self.locals.len() == 1 && self.global_mutables.contains(name)
    }

    pub(super) fn is_global_mutable_slot(&self, name: &str, slot: u16) -> bool {
        self.main_scope
            && self.global_mutables.contains(name)
            && self
                .locals
                .first()
                .and_then(|scope| scope.get(name))
                .copied()
                == Some(slot)
    }

    pub(super) fn emit_zero_index(&mut self) {
        let index = self.add_constant(Constant::Int(0));
        self.emit_opcode(Opcode::LoadConst);
        self.emit_u16(index);
    }

    pub(super) fn emit_global_cell_load(&mut self, slot: u16) {
        self.emit_opcode(Opcode::LoadLocal);
        self.emit_u16(slot);
        self.emit_zero_index();
        self.emit_opcode(Opcode::ArrayGet);
    }

    /// Replace the value on top of the stack with a one-element array cell.
    /// The cell is shared by closures that capture the root mutable binding.
    pub(super) fn emit_new_global_cell(&mut self) {
        let value_slot = self.alloc_temp();
        self.store_temp(value_slot);

        let count = self.add_constant(Constant::Int(1));
        self.emit_opcode(Opcode::LoadConst);
        self.emit_u16(count);
        self.emit_opcode(Opcode::NewArray);
        self.emit_opcode(Opcode::Dup);
        self.emit_zero_index();
        self.load_temp(value_slot);
        self.emit_opcode(Opcode::ArraySet);
    }

    pub(super) fn emit_global_cell_store(&mut self, slot: u16) {
        let value_slot = self.alloc_temp();
        self.store_temp(value_slot);
        self.emit_opcode(Opcode::LoadLocal);
        self.emit_u16(slot);
        self.emit_zero_index();
        self.load_temp(value_slot);
        self.emit_opcode(Opcode::ArraySet);
        self.load_temp(value_slot);
    }

    /// Store the value on top of the stack into a global cell while preserving
    /// the values below it. Used by postfix increment/decrement, where the old
    /// value below the computed new value is the expression result.
    pub(super) fn emit_global_cell_store_discard_result(&mut self, slot: u16) {
        let value_slot = self.alloc_temp();
        self.store_temp(value_slot);
        self.emit_opcode(Opcode::LoadLocal);
        self.emit_u16(slot);
        self.emit_zero_index();
        self.load_temp(value_slot);
        self.emit_opcode(Opcode::ArraySet);
    }

    pub(super) fn emit_capture_cell_load_at(&mut self, capture_idx: u8) {
        self.emit_opcode(Opcode::LoadCapture);
        self.emit_u8(capture_idx);
        self.emit_zero_index();
        self.emit_opcode(Opcode::ArrayGet);
    }

    pub(super) fn emit_capture_cell_store_at(&mut self, capture_idx: u8) {
        let value_slot = self.alloc_temp();
        self.store_temp(value_slot);
        self.emit_opcode(Opcode::LoadCapture);
        self.emit_u8(capture_idx);
        self.emit_zero_index();
        self.load_temp(value_slot);
        self.emit_opcode(Opcode::ArraySet);
        self.load_temp(value_slot);
    }

    /// Push the root mutable cell for `name` onto the stack without letting an
    /// inner local, parameter, or lexical shadow of the same name hijack it.
    pub(super) fn emit_load_global_cell(&mut self, name: &str) -> bool {
        if let Some(slot) = self.lookup_root_global_cell_slot(name) {
            self.emit_opcode(Opcode::LoadLocal);
            self.emit_u16(slot);
            true
        } else if let Some(capture_idx) = self.lookup_global_cell_capture(name) {
            self.emit_opcode(Opcode::LoadCapture);
            self.emit_u8(capture_idx);
            true
        } else {
            false
        }
    }

    /// Emit (or reuse) a tiny synthetic bytecode thunk wrapping `Opcode::CallHost`
    /// so an `extern fn` can be used anywhere a first-class `Value::Function` is
    /// expected (variables, higher-order functions, `spawn`, arrays, etc.).
    pub(super) fn emit_extern_fn_thunk(&mut self, name: &str) -> Option<usize> {
        let (host_name, param_count, existing_offset) = {
            let info = self.extern_fns.get(name)?;
            (info.host_name.clone(), info.param_count, info.thunk_offset)
        };
        if let Some(offset) = existing_offset {
            return Some(offset);
        }

        // Skip over the inline thunk so linear execution never falls into it.
        self.emit_opcode(Opcode::Jump);
        let skip_jump = self.current_offset();
        self.emit_i32(0);

        let thunk_offset = self.current_offset();
        if let Some(info) = self.extern_fns.get_mut(name) {
            info.thunk_offset = Some(thunk_offset);
        }

        let thunk_name = format!("__extern_thunk_{}", name);
        self.functions.push(FunctionInfo {
            name: thunk_name,
            code_offset: thunk_offset,
            param_count,
            local_count: u16::from(param_count),
        });
        self.debug_info
            .add_function_symbol(thunk_offset as u32, name.to_string());

        for slot in 0..param_count {
            self.emit_opcode(Opcode::LoadLocal);
            self.emit_u16(u16::from(slot));
        }
        let host_name_idx = self.add_constant(Constant::String(host_name));
        self.emit_opcode(Opcode::CallHost);
        self.emit_u16(host_name_idx);
        self.emit_u8(param_count);
        self.emit_opcode(Opcode::Return);

        self.patch_jump(skip_jump, self.current_offset());
        Some(thunk_offset)
    }

    pub(super) fn emit_function_reference(&mut self, name: &str) {
        if let Some(thunk_offset) = self.emit_extern_fn_thunk(name) {
            let idx = self.add_constant(Constant::Function(thunk_offset));
            self.emit_opcode(Opcode::LoadConst);
            self.emit_u16(idx);
            return;
        }
        let Some(func) = self.functions.iter().find(|function| function.name == name) else {
            self.errors.push(CodegenError::UndefinedVariable {
                name: name.to_string(),
            });
            return;
        };
        let offset = func.code_offset;
        let captures = self
            .function_global_captures
            .get(name)
            .cloned()
            .unwrap_or_default();
        if captures.is_empty() {
            let idx = if offset == 0 {
                let idx = self.add_constant_internal(Constant::Function(offset));
                self.pending_func_patches.push((idx, name.to_string()));
                idx
            } else {
                self.add_constant(Constant::Function(offset))
            };
            self.emit_opcode(Opcode::LoadConst);
            self.emit_u16(idx);
            return;
        }
        if captures.len() > u8::MAX as usize {
            self.errors.push(CodegenError::GenericError {
                message: format!(
                    "Too many function captures: {} (maximum is {})",
                    captures.len(),
                    u8::MAX
                ),
            });
            return;
        }

        for capture in &captures {
            if !self.emit_load_global_cell(capture) {
                self.errors.push(CodegenError::UndefinedVariable {
                    name: capture.clone(),
                });
                let null_idx = self.add_constant(Constant::Null);
                self.emit_opcode(Opcode::LoadConst);
                self.emit_u16(null_idx);
            }
        }
        self.emit_opcode(Opcode::MakeClosure);
        let offset_operand = self.current_offset();
        self.emit_checked_u32(offset, "function closure code offset");
        if offset == 0 {
            self.pending_closure_patches
                .push((offset_operand, name.to_string()));
        }
        self.emit_u8(captures.len() as u8);
    }

    /// True when the `std.reactive` internal compiler hooks are declared in the
    /// compiled program. When absent, `@reactive` classes compile as plain
    /// classes with zero overhead.
    pub(super) fn reactive_hooks_available(&self) -> bool {
        self.has_declared_function(REACTIVE_ALLOC_FN)
            && self.has_declared_function(REACTIVE_TRACK_FN)
            && self.has_declared_function(REACTIVE_NOTIFY_FN)
    }

    pub(super) fn is_reactive_class_name(&self, name: &str) -> bool {
        self.sema.reactive_classes.contains(name)
    }

    pub(super) fn is_reactive_object_expr(&self, expr: &Expression) -> bool {
        self.is_reactive_object_expr_in(expr, self.current_class_name.as_deref())
    }

    pub(super) fn is_reactive_object_expr_in(
        &self,
        expr: &Expression,
        current_class: Option<&str>,
    ) -> bool {
        if !self.reactive_hooks_available() {
            return false;
        }
        if let Some(Type::Class(name)) = self.sema.expr_types.get(&expr.id) {
            return self.is_reactive_class_name(name);
        }
        if let ExpressionKind::Identifier(name) = &expr.kind {
            if matches!(name.as_str(), "self" | "this") {
                if let Some(class_name) = current_class {
                    return self.is_reactive_class_name(class_name);
                }
            }
            if let Some(type_name) = self.lookup_local_type(name) {
                return self.is_reactive_class_name(type_name);
            }
        }
        false
    }

    pub(super) fn is_reactive_optional_expr(&self, expr: &Expression) -> bool {
        if !self.reactive_hooks_available() {
            return false;
        }
        if let Some(Type::Optional(inner)) = self.sema.expr_types.get(&expr.id) {
            if let Type::Class(name) = inner.as_ref() {
                return self.is_reactive_class_name(name);
            }
        }
        false
    }

    /// Emit `hook_fn(obj.__reactive_id, field)` using an already-evaluated
    /// receiver stored in `obj_slot`, discarding the void return value.
    pub(super) fn emit_reactive_hook_call(&mut self, obj_slot: u16, field: &str, hook_fn: &str) {
        self.load_temp(obj_slot);
        let id_field = self.add_constant(Constant::String(REACTIVE_ID_FIELD.to_string()));
        self.emit_opcode(Opcode::GetField);
        self.emit_u16(id_field);

        let field_str = self.add_constant(Constant::String(field.to_string()));
        self.emit_opcode(Opcode::LoadConst);
        self.emit_u16(field_str);

        self.emit_function_reference(hook_fn);
        self.emit_opcode(Opcode::Call);
        self.emit_u8(2);
        self.emit_opcode(Opcode::Pop);
    }

    /// Allocate a fresh local slot for a compiler-introduced temporary (e.g.
    /// staging the RHS of a field/element assignment). VM frames grow their
    /// locals on demand, so a temp just extends the high-water mark.
    pub(super) fn alloc_temp(&mut self) -> u16 {
        let slot = self.next_local;
        self.next_local += 1;
        slot
    }

    pub(super) fn store_temp(&mut self, slot: u16) {
        self.emit_opcode(Opcode::StoreLocal);
        self.emit_u16(slot);
    }

    pub(super) fn load_temp(&mut self, slot: u16) {
        self.emit_opcode(Opcode::LoadLocal);
        self.emit_u16(slot);
    }

    pub(super) fn define_local_type(&mut self, name: &str, type_name: &str) {
        if let Some(scope) = self.local_types.last_mut() {
            scope.insert(name.to_string(), type_name.to_string());
        }
    }

    pub(super) fn lookup_local_type(&self, name: &str) -> Option<&String> {
        for scope in self.local_types.iter().rev() {
            if let Some(type_name) = scope.get(name) {
                return Some(type_name);
            }
        }
        None
    }

    /// Convert a type expression to a simple string for method dispatch
    pub(super) fn type_expr_to_string(&self, type_expr: &TypeExpr) -> String {
        match &type_expr.kind {
            TypeExprKind::Named(name) => name.clone(),
            TypeExprKind::Generic { name, .. } => name.clone(),
            TypeExprKind::Optional(inner) => format!("{}?", self.type_expr_to_string(inner)),
            TypeExprKind::Array(inner) => format!("[{}]", self.type_expr_to_string(inner)),
            TypeExprKind::Tuple(types) => {
                let parts: Vec<String> =
                    types.iter().map(|t| self.type_expr_to_string(t)).collect();
                format!("({})", parts.join(", "))
            }
            TypeExprKind::Function {
                params,
                return_type,
            } => {
                let param_strs: Vec<String> =
                    params.iter().map(|t| self.type_expr_to_string(t)).collect();
                format!(
                    "fn({}) -> {}",
                    param_strs.join(", "),
                    self.type_expr_to_string(return_type)
                )
            }
            TypeExprKind::Result { ok_type, err_type } => {
                format!(
                    "Result<{}, {}>",
                    self.type_expr_to_string(ok_type),
                    self.type_expr_to_string(err_type)
                )
            }
            TypeExprKind::Path(parts) => parts.join("::"),
            TypeExprKind::Infer => "any".to_string(),
        }
    }

    /// Canonical owner spelling shared by impl declarations and call sites.
    /// Alias chains are bounded so malformed input cannot make codegen loop.
    pub(super) fn canonical_impl_owner(&self, type_name: &str) -> String {
        fn canonical(generator: &CodeGenerator, name: &str, depth: usize) -> String {
            if depth >= 32 {
                return name.to_string();
            }
            if let (Some(inner), true) = (name.strip_prefix('['), name.ends_with(']')) {
                return format!(
                    "[{}]",
                    canonical(generator, &inner[..inner.len() - 1], depth + 1)
                );
            }
            if let Some(alias) = generator.type_aliases.get(name) {
                return canonical(generator, alias, depth + 1);
            }
            match name {
                "byte" => "uint8".to_string(),
                _ => name.to_string(),
            }
        }
        canonical(self, type_name, 0)
    }

    pub(super) fn impl_methods_for(&self, type_name: &str) -> Option<&HashMap<String, String>> {
        let owner = self.canonical_impl_owner(type_name);
        self.impl_methods.get(&owner).or_else(|| {
            if owner.starts_with('[') {
                self.impl_methods.get("array")
            } else {
                None
            }
        })
    }

    pub(super) fn struct_methods_for(&self, type_name: &str) -> Option<&HashMap<String, usize>> {
        let owner = self.canonical_impl_owner(type_name);
        self.struct_methods.get(&owner)
    }

    /// Find the root-scope local slot holding the global mutable cell for
    /// `name`, bypassing any inner block local that shadows `name`.
    pub(super) fn lookup_root_global_cell_slot(&self, name: &str) -> Option<u16> {
        if !self.main_scope || !self.global_mutables.contains(name) {
            return None;
        }
        self.locals
            .first()
            .and_then(|root_scope| root_scope.get(name))
            .copied()
    }

    /// Find a lexically captured variable's `(capture_index, is_global_cell)`.
    /// Ignores `CaptureBinding::GlobalCell` entries so cells forwarded for
    /// top-level function references never masquerade as lexical bindings.
    pub(super) fn lookup_lexical_capture(&self, name: &str) -> Option<(u8, bool)> {
        self.captures
            .iter()
            .enumerate()
            .find_map(|(i, binding)| match binding {
                CaptureBinding::Lexical {
                    name: bound_name,
                    is_global_cell,
                } if bound_name == name => Some((i as u8, *is_global_cell)),
                _ => None,
            })
    }

    /// Find the capture slot holding the root mutable cell for `name`.
    /// Matches both an unshadowed `Lexical { is_global_cell: true }` capture
    /// and a dedicated `GlobalCell` capture.
    pub(super) fn lookup_global_cell_capture(&self, name: &str) -> Option<u8> {
        self.captures
            .iter()
            .enumerate()
            .find_map(|(i, binding)| match binding {
                CaptureBinding::Lexical {
                    name: bound_name,
                    is_global_cell: true,
                }
                | CaptureBinding::GlobalCell(bound_name)
                    if bound_name == name =>
                {
                    Some(i as u8)
                }
                _ => None,
            })
    }

    /// Evaluate a constant expression and add to constant pool
    /// Returns the constant pool index if successful, None if not a compile-time constant
    pub(super) fn eval_const_expr(&mut self, expr: &Expression) -> Option<u16> {
        match &expr.kind {
            ExpressionKind::IntLiteral(v) => Some(self.add_constant(Constant::Int(*v))),
            ExpressionKind::FloatLiteral(v) => Some(self.add_constant(Constant::Float(*v))),
            ExpressionKind::StringLiteral(v) => {
                Some(self.add_constant(Constant::String(v.clone())))
            }
            ExpressionKind::BoolLiteral(v) => Some(self.add_constant(Constant::Bool(*v))),
            ExpressionKind::CharLiteral(v) => Some(self.add_constant(Constant::Int(*v as i64))),
            ExpressionKind::Unary { op, operand } => {
                // Support negation of literals
                if let UnaryOp::Neg = op {
                    match &operand.kind {
                        ExpressionKind::IntLiteral(v) => {
                            Some(self.add_constant(Constant::Int(-*v)))
                        }
                        ExpressionKind::FloatLiteral(v) => {
                            Some(self.add_constant(Constant::Float(-*v)))
                        }
                        _ => None,
                    }
                } else {
                    None
                }
            }
            _ => None, // Complex expressions not supported as module-level consts
        }
    }

    pub(super) fn emit_checked_u32(&mut self, value: usize, description: &str) {
        match u32::try_from(value) {
            Ok(value) => self.emit_u32(value),
            Err(_) => {
                self.errors.push(CodegenError::GenericError {
                    message: format!(
                        "{} {} exceeds the bytecode limit of {}",
                        description,
                        value,
                        u32::MAX
                    ),
                });
                // Keep the instruction stream parseable; compilation returns
                // the diagnostic and never exposes this placeholder.
                self.emit_u32(0);
            }
        }
    }

    /// Check if an expression is statically known to produce an int.
    /// Queries the semantic tables (now reliable with globally-unique NodeId)
    /// and falls back to literal shape for expressions without type info.
    pub(super) fn checked_is_int(&self, expr: &Expression) -> bool {
        if let Some(ty) = self.sema.expr_types.get(&expr.id) {
            return ty.is_numeric() && !matches!(ty, Type::Float);
        }
        matches!(&expr.kind, ExpressionKind::IntLiteral(_))
    }

    /// Check if an expression is statically known to produce a float.
    pub(super) fn checked_is_float(&self, expr: &Expression) -> bool {
        if let Some(ty) = self.sema.expr_types.get(&expr.id) {
            return matches!(ty, Type::Float);
        }
        matches!(&expr.kind, ExpressionKind::FloatLiteral(_))
    }

    /// Keep tuple element assignment out of the bytecode even if a caller
    /// invokes code generation with a partially checked program. The checker
    /// is the primary diagnostic layer; this guard prevents a stale or custom
    /// semantic table from lowering an immutable tuple target to ArraySet.
    pub(super) fn reject_tuple_index_assignment(&mut self, object: &Expression) -> bool {
        if matches!(self.sema.expr_types.get(&object.id), Some(Type::Tuple(_))) {
            self.errors.push(CodegenError::GenericError {
                message: "cannot assign to tuple index: tuples are immutable".to_string(),
            });
            true
        } else {
            false
        }
    }

    /// Get the display name of an expression's type for method dispatch.
    /// Used for method dispatch (e.g., arr.sum() needs to know arr is [int]).
    pub(super) fn expr_type_name(&self, expr: &Expression) -> Option<String> {
        // Prefer the checker's recorded type — it is authoritative and covers
        // expression shapes the syntactic fallback below cannot resolve (call
        // results, field access, etc.). Unknown/Any carry no dispatch value, so
        // fall through to the heuristic for those.
        if let Some(ty) = self.sema.expr_types.get(&expr.id) {
            if !matches!(ty, Type::Unknown | Type::Any) {
                return Some(ty.display_name());
            }
        }

        match &expr.kind {
            ExpressionKind::IntLiteral(_) => Some("int".to_string()),
            ExpressionKind::FloatLiteral(_) => Some("float".to_string()),
            ExpressionKind::StringLiteral(_) => Some("string".to_string()),
            ExpressionKind::Array(elements) => {
                if let Some(first) = elements.first() {
                    if let Some(elem_type) = self.expr_type_name(first) {
                        return Some(format!("[{}]", elem_type));
                    }
                }
                None
            }
            ExpressionKind::Identifier(name) => self.lookup_local_type(name).cloned(),
            ExpressionKind::Unary { operand, op } => {
                if matches!(op, UnaryOp::Neg) {
                    self.expr_type_name(operand)
                } else {
                    None
                }
            }
            ExpressionKind::Binary {
                left,
                right,
                op: BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul | BinaryOp::Div | BinaryOp::Mod,
            } => {
                let left_type = self.expr_type_name(left);
                let right_type = self.expr_type_name(right);
                match (left_type.as_deref(), right_type.as_deref()) {
                    (Some("float"), _) | (_, Some("float")) => Some("float".to_string()),
                    (Some("int"), Some("int")) => Some("int".to_string()),
                    _ => None,
                }
            }
            _ => None,
        }
    }
}
